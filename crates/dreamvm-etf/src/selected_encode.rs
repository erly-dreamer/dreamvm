//! Bounded selected ETF encoding over canonical owned terms.

#![forbid(unsafe_code)]

use dreamvm_term::{
    DeferredMagicReferenceSave, FragmentBigIntSign, FunKind, MagicPayload, OwnedTerm,
    OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermFunHeader, OwnedTermVisitCursor,
    OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection, VmIdentityDomain,
};
use erly_etf::EncodedEtfChunk;
use erly_symbols::{Atom, Pid as ErlPid, Port as ErlPort, Ref as ErlRef};
use flate2::{Compress, Compression, FlushCompress, Status};

use crate::EtfError;

const TAG_RECORD_EXT: u8 = 67;
const TAG_NEW_FLOAT_EXT: u8 = 70;
const TAG_BIT_BINARY_EXT: u8 = 77;
const TAG_COMPRESSED: u8 = 80;
const TAG_NEW_PID_EXT: u8 = 88;
const TAG_NEWER_REFERENCE_EXT: u8 = 90;
const TAG_SMALL_INTEGER_EXT: u8 = 97;
const TAG_INTEGER_EXT: u8 = 98;
const TAG_FLOAT_EXT: u8 = 99;
const TAG_ATOM_EXT: u8 = 100;
const TAG_SMALL_TUPLE_EXT: u8 = 104;
const TAG_LARGE_TUPLE_EXT: u8 = 105;
const TAG_NIL_EXT: u8 = 106;
const TAG_STRING_EXT: u8 = 107;
const TAG_LIST_EXT: u8 = 108;
const TAG_BINARY_EXT: u8 = 109;
const TAG_SMALL_BIG_EXT: u8 = 110;
const TAG_LARGE_BIG_EXT: u8 = 111;
const TAG_NEW_FUN_EXT: u8 = 112;
const TAG_EXPORT_EXT: u8 = 113;
const TAG_MAP_EXT: u8 = 116;
const TAG_ATOM_UTF8_EXT: u8 = 118;
const TAG_SMALL_ATOM_UTF8_EXT: u8 = 119;
const TAG_V4_PORT_EXT: u8 = 120;
const TAG_LOCAL_EXT: u8 = 121;
const VERSION_BYTE: u8 = 131;

/// OTP ETF minor-version policy for a selected lexical encoder.
#[doc(hidden)]
pub use erly_etf::MinorVersion as SelectedEtfMinorVersion;

/// Normalized `{compressed, Level}` policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedEtfCompression {
    /// Do not attempt a compressed external term.
    #[default]
    Disabled,
    /// Attempt zlib compression at the OTP-supported level `0..=9`.
    Level(u8),
}

/// Invalid selected ETF option or terminal encode failure.
#[derive(Debug)]
#[doc(hidden)]
pub enum SelectedEtfEncodeFailure {
    /// A normalized option combination is not accepted by OTP.
    BadOption(&'static str),
    /// The semantic event stream or value is not ETF encodable.
    Etf(EtfError),
    /// Host storage for the bounded session could not be reserved.
    Capacity,
    /// The complete versioned result exceeds the admitted output width.
    WireLimit,
    /// The zlib stream failed before a fallback result could be formed.
    Compression,
}

impl From<EtfError> for SelectedEtfEncodeFailure {
    fn from(error: EtfError) -> Self {
        Self::Etf(error)
    }
}

/// Validated options consumed by one selected ETF encode stream.
#[doc(hidden)]
#[derive(Clone)]
pub struct SelectedEtfEncodeOptions {
    minor_version: SelectedEtfMinorVersion,
    local_domain: Option<VmIdentityDomain>,
    compression: SelectedEtfCompression,
}

impl SelectedEtfEncodeOptions {
    /// Validate one normalized OTP option set.
    ///
    /// # Errors
    ///
    /// Returns [`SelectedEtfEncodeFailure::BadOption`] for a compression level
    /// outside `0..=9` or the forbidden `deterministic` plus `local` pairing.
    /// A terminal local domain returns [`SelectedEtfEncodeFailure::Etf`].
    pub fn new(
        minor_version: SelectedEtfMinorVersion,
        deterministic: bool,
        local_domain: Option<VmIdentityDomain>,
        compression: SelectedEtfCompression,
    ) -> Result<Self, SelectedEtfEncodeFailure> {
        if matches!(compression, SelectedEtfCompression::Level(level) if level > 9) {
            return Err(SelectedEtfEncodeFailure::BadOption(
                "compression level is outside 0..=9",
            ));
        }
        if deterministic && local_domain.is_some() {
            return Err(SelectedEtfEncodeFailure::BadOption(
                "deterministic and local are mutually exclusive",
            ));
        }
        if local_domain
            .as_ref()
            .is_some_and(|domain| !domain.accepts_local_identity())
        {
            return Err(SelectedEtfEncodeFailure::Etf(
                EtfError::ForeignVmLocalIdentity,
            ));
        }
        Ok(Self {
            minor_version,
            local_domain,
            compression,
        })
    }

    /// Whether both policies describe the same uncompressed, nonlocal wire
    /// format, allowing one emission to replace size traversal and emission.
    #[doc(hidden)]
    #[must_use]
    pub fn matches_uncompressed_nonlocal(&self, other: &Self) -> bool {
        self.local_domain.is_none()
            && other.local_domain.is_none()
            && self.compression == SelectedEtfCompression::Disabled
            && other.compression == SelectedEtfCompression::Disabled
            && self.minor_version == other.minor_version
    }

    fn has_contiguous_output(&self) -> bool {
        self.local_domain.is_none()
            && matches!(
                self.compression,
                SelectedEtfCompression::Disabled | SelectedEtfCompression::Level(0)
            )
    }

    /// OTP defaults: minor version 2, no compression, deterministic, or local wrapper.
    #[must_use]
    pub fn otp_default() -> Self {
        Self {
            minor_version: SelectedEtfMinorVersion::V2,
            local_domain: None,
            compression: SelectedEtfCompression::Disabled,
        }
    }
}

/// One host-only semantic event emitted by the resident selected traversal.
///
/// Compound events are balanced by [`Self::End`]. A streaming list supplies
/// its final length at [`Self::EndStreamingList`]; byte lists use string events.
#[doc(hidden)]
pub enum SelectedEtfEncodeEvent {
    /// A small signed integer.
    Small(i64),
    /// A canonical atom.
    Atom(Atom),
    /// The empty list.
    Nil,
    /// A finite floating-point value.
    Float(f64),
    /// Begin a little-endian limb stream.
    BeginBigInt {
        /// Sign of the magnitude.
        sign: FragmentBigIntSign,
        /// Exact limb count.
        limb_count: usize,
    },
    /// One little-endian bignum limb.
    BigIntLimb(u64),
    /// End a bignum limb stream.
    EndBigInt,
    /// An ordinary reference identity.
    Reference(dreamvm_term::Ref),
    /// A reference identity plus a deferred same-VM recovery publication.
    MagicReference {
        /// Stable reference identity encoded on the wire.
        reference: dreamvm_term::Ref,
        /// Host-only opaque payload shell retained until runtime publication.
        payload: MagicPayload,
    },
    /// A port identity.
    Port(dreamvm_term::Port),
    /// A process identity.
    Pid(dreamvm_term::Pid),
    /// Begin a binary or bitstring stream.
    BeginBinary {
        /// Exact significant bit count.
        bit_len: u64,
        /// OTP iovec references the aligned whole-byte payload separately.
        iovec_scatter: bool,
    },
    /// One left-aligned bounded bit chunk.
    BinaryChunk {
        /// Chunk bits in big-endian wire order.
        bits: u64,
        /// Number of significant bits in `bits`.
        width: u8,
    },
    /// End a binary or bitstring stream.
    EndBinary,
    /// Begin a tuple with this arity.
    BeginTuple { arity: usize },
    /// Begin a flattened list with this many elements, followed by its tail.
    BeginList { length: usize },
    /// Begin a flattened list whose length is supplied when it ends.
    BeginStreamingList,
    /// End a streaming list after its elements and exactly one tail.
    EndStreamingList { length: u32 },
    /// Begin a compact proper byte list.
    BeginString { byte_len: usize },
    /// One bounded run of compact string bytes.
    StringChunk(Box<[u8]>),
    /// End a compact byte-list stream.
    EndString,
    /// Begin a map in the producer's physical or deterministic key order.
    BeginMap { pair_count: usize },
    /// Begin a local or external function.
    BeginFun(OwnedTermFunHeader),
    /// Begin a DREAM native-record extension.
    BeginNativeRecord {
        /// Record module.
        module: Atom,
        /// Record name.
        name: Atom,
        /// Whether the record type is exported.
        is_exported: bool,
        /// Definition-order field count.
        field_count: usize,
    },
    /// One definition-order native-record field name.
    NativeRecordField { atom: Atom },
    /// A marker before one native-record field value.
    NativeRecordValue,
    /// End the current compound value.
    End,
}

/// Encode one rootless scalar as a canonical, version-free ETF body.
///
/// This is the same scalar writer used by the selected semantic stream. It
/// lets an owner assemble a trace envelope around separately bounded owned
/// values without creating a raw term tree or hand-writing identity tags.
///
/// # Errors
///
/// Rejects a compound or source-bearing event and returns typed ETF capacity
/// and identity failures before any output becomes visible.
#[doc(hidden)]
pub fn selected_encode_scalar_body(
    event: SelectedEtfEncodeEvent,
) -> Result<Vec<EncodedEtfChunk>, SelectedEtfEncodeFailure> {
    if !matches!(
        &event,
        SelectedEtfEncodeEvent::Small(_)
            | SelectedEtfEncodeEvent::Atom(_)
            | SelectedEtfEncodeEvent::Nil
            | SelectedEtfEncodeEvent::Float(_)
            | SelectedEtfEncodeEvent::Reference(_)
            | SelectedEtfEncodeEvent::Port(_)
            | SelectedEtfEncodeEvent::Pid(_)
    ) {
        return Err(SelectedEtfEncodeFailure::Etf(projection(
            "scalar ETF body requires a rootless scalar event",
        )));
    }
    let mut visitor = SelectedEtfChunkVisitor::new(u32::MAX as usize);
    visitor
        .visit_selected(event)
        .map_err(SelectedEtfEncodeFailure::Etf)?;
    visitor.finish().map_err(SelectedEtfEncodeFailure::Etf)
}

struct SelectedEtfMagicSave {
    reference: dreamvm_term::Ref,
    payload: MagicPayload,
}

/// Runtime-driven cursor over deferred one-shot MagicRef publications.
#[doc(hidden)]
pub struct SelectedEtfMagicSaveCursor {
    pending: std::collections::VecDeque<SelectedEtfMagicSave>,
}

/// One cursor step that never publishes from the pure encode terminal.
#[doc(hidden)]
pub enum SelectedEtfMagicSaveStep {
    /// No publications remain.
    Complete,
    /// The runtime owns one request and the exact remaining cursor.
    Request {
        /// One irreversible publication request.
        request: SelectedEtfMagicSaveRequest,
        /// Exact requests after this one.
        remaining: SelectedEtfMagicSaveCursor,
    },
}

/// One one-shot MagicRef recovery publication.
#[doc(hidden)]
pub struct SelectedEtfMagicSaveRequest(SelectedEtfMagicSave);

impl SelectedEtfMagicSaveRequest {
    /// Consume this pure request into scheduler-owned publication inputs.
    pub fn into_parts(self) -> (dreamvm_term::Ref, MagicPayload) {
        (self.0.reference, self.0.payload)
    }
}

impl SelectedEtfMagicSaveCursor {
    /// Take one request without executing its irreversible hook.
    #[must_use]
    pub fn take_next(mut self) -> SelectedEtfMagicSaveStep {
        match self.pending.pop_front() {
            Some(save) => SelectedEtfMagicSaveStep::Request {
                request: SelectedEtfMagicSaveRequest(save),
                remaining: self,
            },
            None => SelectedEtfMagicSaveStep::Complete,
        }
    }

    /// Exact number of requests not yet taken.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.pending.len()
    }
}

fn projection(reason: &'static str) -> EtfError {
    EtfError::OwnedTermProjection { reason }
}

// The semantic writer uses the same operations for emitted bytes and size
// queries. A counted segment never reserves or retains encoded storage.
enum SelectedEtfSegment {
    Bytes(Vec<u8>),
    Size(usize),
}

impl SelectedEtfSegment {
    fn len(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Size(len) => *len,
        }
    }

    fn push(&mut self, byte: u8) {
        match self {
            Self::Bytes(bytes) => bytes.push(byte),
            Self::Size(len) => *len += 1,
        }
    }

    fn extend_from_slice(&mut self, source: &[u8]) {
        match self {
            Self::Bytes(bytes) => bytes.extend_from_slice(source),
            Self::Size(len) => *len += source.len(),
        }
    }

    fn extend(&mut self, source: impl Iterator<Item = u8>) {
        match self {
            Self::Bytes(bytes) => bytes.extend(source),
            Self::Size(len) => *len += source.count(),
        }
    }
}

fn atom_wire_len(atom: &Atom) -> Result<usize, EtfError> {
    let len = atom.as_bytes().len();
    let prefix: usize = if len <= u8::MAX as usize { 2 } else { 3 };
    u16::try_from(len).map_err(|_| EtfError::UnsupportedTermShape {
        reason: "atom exceeds the ETF u16 byte width",
    })?;
    prefix
        .checked_add(len)
        .ok_or_else(|| projection("atom wire length overflowed"))
}

fn write_atom(atom: &Atom, out: &mut SelectedEtfSegment) -> Result<(), EtfError> {
    let bytes = atom.as_bytes();
    if let Ok(len) = u8::try_from(bytes.len()) {
        out.extend_from_slice(&[TAG_SMALL_ATOM_UTF8_EXT, len]);
    } else {
        let len = u16::try_from(bytes.len()).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "atom exceeds the ETF u16 byte width",
        })?;
        out.push(TAG_ATOM_UTF8_EXT);
        out.extend_from_slice(&len.to_be_bytes());
    }
    out.extend_from_slice(bytes);
    Ok(())
}

fn atom_wire_len_for_minor(
    atom: &Atom,
    minor_version: SelectedEtfMinorVersion,
) -> Result<usize, EtfError> {
    if minor_version == SelectedEtfMinorVersion::V2 {
        return atom_wire_len(atom);
    }
    let latin1 = atom
        .as_str()
        .chars()
        .all(|character| u32::from(character) <= 0xff);
    if latin1 {
        let latin1_len = atom.as_str().chars().count();
        if latin1_len <= u8::MAX as usize {
            return 3_usize
                .checked_add(latin1_len)
                .ok_or_else(|| projection("atom wire length overflowed"));
        }
    }
    atom_wire_len(atom)
}

fn write_atom_for_minor(
    atom: &Atom,
    minor_version: SelectedEtfMinorVersion,
    out: &mut SelectedEtfSegment,
) -> Result<(), EtfError> {
    if minor_version == SelectedEtfMinorVersion::V2 {
        return write_atom(atom, out);
    }
    let text = atom.as_str();
    if text.chars().all(|character| u32::from(character) <= 0xff) {
        let latin1_len = text.chars().count();
        if latin1_len <= u8::MAX as usize {
            out.push(TAG_ATOM_EXT);
            out.extend_from_slice(&(latin1_len as u16).to_be_bytes());
            out.extend(text.chars().map(|character| character as u8));
            return Ok(());
        }
    }
    write_atom(atom, out)
}

fn write_atom_vec(atom: &Atom, out: &mut Vec<u8>) -> Result<(), EtfError> {
    let bytes = atom.as_bytes();
    if let Ok(len) = u8::try_from(bytes.len()) {
        out.extend_from_slice(&[TAG_SMALL_ATOM_UTF8_EXT, len]);
    } else {
        let len = u16::try_from(bytes.len()).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "atom exceeds the ETF u16 byte width",
        })?;
        out.push(TAG_ATOM_UTF8_EXT);
        out.extend_from_slice(&len.to_be_bytes());
    }
    out.extend_from_slice(bytes);
    Ok(())
}

fn write_atom_for_minor_vec(
    atom: &Atom,
    minor_version: SelectedEtfMinorVersion,
    out: &mut Vec<u8>,
) -> Result<(), EtfError> {
    if minor_version == SelectedEtfMinorVersion::V2 {
        return write_atom_vec(atom, out);
    }
    let text = atom.as_str();
    if text.chars().all(|character| u32::from(character) <= 0xff) {
        let latin1_len = text.chars().count();
        if latin1_len <= u8::MAX as usize {
            out.push(TAG_ATOM_EXT);
            out.extend_from_slice(&(latin1_len as u16).to_be_bytes());
            out.extend(text.chars().map(|character| character as u8));
            return Ok(());
        }
    }
    write_atom_vec(atom, out)
}

fn format_c_double_e20(value: f64) -> String {
    let rust = format!("{value:.20e}");
    let (mantissa, exponent) = rust
        .split_once('e')
        .expect("Rust scientific formatting includes an exponent");
    let (sign, digits) = match exponent.strip_prefix('-') {
        Some(rest) => ('-', rest),
        None => ('+', exponent.strip_prefix('+').unwrap_or(exponent)),
    };
    format!("{mantissa}e{sign}{digits:0>2}")
}

fn write_integer_field(value: i32, out: &mut SelectedEtfSegment) {
    if let Ok(value) = u8::try_from(value) {
        out.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, value]);
    } else {
        out.push(TAG_INTEGER_EXT);
        out.extend_from_slice(&value.to_be_bytes());
    }
}

fn integer_field_len(value: i32) -> usize {
    if u8::try_from(value).is_ok() { 2 } else { 5 }
}

fn write_nonnegative_u32_field(value: u32, out: &mut SelectedEtfSegment) {
    if let Ok(byte) = u8::try_from(value) {
        out.extend_from_slice(&[TAG_SMALL_INTEGER_EXT, byte]);
    } else if let Ok(integer) = i32::try_from(value) {
        out.push(TAG_INTEGER_EXT);
        out.extend_from_slice(&integer.to_be_bytes());
    } else {
        let bytes = value.to_le_bytes();
        let len = bytes
            .iter()
            .rposition(|byte| *byte != 0)
            .map_or(0, |index| index + 1);
        out.extend_from_slice(&[110, len as u8, 0]);
        out.extend_from_slice(&bytes[..len]);
    }
}

#[derive(Clone, Copy)]
enum SelectedEtfHeaderLocation {
    ScalarOffset(usize),
    ChunkOffset { chunk: usize, offset: usize },
}

#[derive(Clone, Copy)]
enum SelectedEtfFrame {
    Plain,
    StreamingList {
        header: SelectedEtfHeaderLocation,
    },
    LocalFun {
        header: SelectedEtfHeaderLocation,
        size_base: usize,
    },
}

#[cfg(test)]
thread_local! {
    static REFUSE_STREAMING_LIST_HEADER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

enum SelectedEtfScalar {
    BigInt {
        header_chunk: usize,
        small_header: bool,
        limb_count: usize,
        next_limb: usize,
        last_nonzero_byte: usize,
    },
    Binary {
        bit_len: u64,
        next_bit: u64,
        inline_scalar: bool,
        payload: SelectedEtfSegment,
    },
    String {
        byte_len: usize,
        next_byte: usize,
    },
}

struct SelectedEtfChunkVisitor {
    chunks: Vec<EncodedEtfChunk>,
    scalar_bytes: Vec<u8>,
    frames: Vec<SelectedEtfFrame>,
    scalar: Option<SelectedEtfScalar>,
    total_len: usize,
    max_len: usize,
    size_only: bool,
    single_buffer: bool,
    single_buffer_unsplit: bool,
    contiguous_prefix: [u8; 5],
    contiguous_prefix_len: u8,
    contiguous_prefix_written: bool,
    minor_version: SelectedEtfMinorVersion,
    local_domain: Option<VmIdentityDomain>,
}

const SINGLE_BUFFER_PREALLOC_LIMIT: usize = 16 * 1024 * 1024;

impl SelectedEtfChunkVisitor {
    fn new(max_len: usize) -> Self {
        Self::new_with_options(max_len, SelectedEtfMinorVersion::V2, None)
    }

    fn new_with_options(
        max_len: usize,
        minor_version: SelectedEtfMinorVersion,
        local_domain: Option<VmIdentityDomain>,
    ) -> Self {
        Self {
            chunks: Vec::new(),
            scalar_bytes: Vec::new(),
            frames: Vec::new(),
            scalar: None,
            total_len: 0,
            max_len: max_len.min(u32::MAX as usize),
            size_only: false,
            single_buffer: false,
            single_buffer_unsplit: false,
            contiguous_prefix: [0; 5],
            contiguous_prefix_len: 0,
            contiguous_prefix_written: false,
            minor_version,
            local_domain,
        }
    }

    fn configure_single_buffer(&mut self, options: &SelectedEtfEncodeOptions) {
        self.single_buffer = true;
        self.single_buffer_unsplit = false;
        self.contiguous_prefix_written = false;
        if options.local_domain.is_some() {
            self.contiguous_prefix = [TAG_LOCAL_EXT, 0, 0, 0, 0];
            self.contiguous_prefix_len = 5;
        } else if options.has_contiguous_output() {
            self.contiguous_prefix = [VERSION_BYTE, 0, 0, 0, 0];
            self.contiguous_prefix_len = 1;
        } else {
            self.contiguous_prefix = [0; 5];
            self.contiguous_prefix_len = 0;
        }
    }

    fn disable_single_buffer(&mut self) {
        self.single_buffer = false;
        self.single_buffer_unsplit = false;
        self.contiguous_prefix = [0; 5];
        self.contiguous_prefix_len = 0;
        self.contiguous_prefix_written = false;
    }

    #[inline]
    fn ensure_contiguous_prefix(&mut self) -> Result<(), EtfError> {
        if self.single_buffer
            && self.single_buffer_unsplit
            && !self.size_only
            && !self.contiguous_prefix_written
        {
            let prefix_len = usize::from(self.contiguous_prefix_len);
            if prefix_len > 0 {
                if self.scalar_bytes.capacity() < self.scalar_bytes.len() + prefix_len {
                    self.scalar_bytes
                        .try_reserve(1024.max(prefix_len))
                        .map_err(|_| projection("ETF scalar buffer allocation rejected"))?;
                }
                self.scalar_bytes
                    .extend_from_slice(&self.contiguous_prefix[..prefix_len]);
            }
            self.contiguous_prefix_written = true;
        }
        Ok(())
    }

    fn patch_header_u32(&mut self, location: SelectedEtfHeaderLocation, value: u32) {
        let bytes = value.to_be_bytes();
        match location {
            SelectedEtfHeaderLocation::ScalarOffset(offset) => {
                self.scalar_bytes[offset + 1..offset + 5].copy_from_slice(&bytes);
            }
            SelectedEtfHeaderLocation::ChunkOffset { chunk, offset } => {
                self.chunks[chunk]
                    .owned_bytes_mut()
                    .expect("ETF headers retain copied storage")[offset + 1..offset + 5]
                    .copy_from_slice(&bytes);
            }
        }
    }

    #[inline]
    fn admit_segment(&mut self, len: usize) -> Result<(), EtfError> {
        u32::try_from(len).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "one ETF segment exceeds the u32 wire width",
        })?;
        let total_len = self
            .total_len
            .checked_add(len)
            .ok_or(EtfError::UnsupportedTermShape {
                reason: "ETF term body exceeds the host size width",
            })?;
        if total_len > self.max_len {
            return Err(EtfError::UnsupportedTermShape {
                reason: "ETF term body exceeds the admitted wire budget",
            });
        }
        if !self.size_only && !self.single_buffer {
            self.chunks
                .try_reserve(1)
                .map_err(|_| projection("ETF segment table allocation rejected"))?;
        }
        Ok(())
    }

    fn allocate_segment(
        &self,
        capacity: usize,
        reason: &'static str,
    ) -> Result<SelectedEtfSegment, EtfError> {
        if self.size_only {
            return Ok(SelectedEtfSegment::Size(0));
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(capacity)
            .map_err(|_| projection(reason))?;
        Ok(SelectedEtfSegment::Bytes(bytes))
    }

    fn admit_container(&mut self, segment_len: usize) -> Result<(), EtfError> {
        self.admit_segment(segment_len)?;
        self.frames
            .try_reserve(1)
            .map_err(|_| projection("ETF compound stack allocation rejected"))?;
        Ok(())
    }

    fn append(&mut self, segment: SelectedEtfSegment) -> Result<(), EtfError> {
        let len = segment.len();
        if len == 0 {
            return Ok(());
        }
        let total_len = self
            .total_len
            .checked_add(len)
            .ok_or(EtfError::UnsupportedTermShape {
                reason: "ETF term body exceeds the host size width",
            })?;
        debug_assert!(total_len <= self.max_len);
        if let SelectedEtfSegment::Bytes(bytes) = segment {
            self.chunks
                .try_reserve(2)
                .map_err(|_| projection("ETF segment table allocation rejected"))?;
            self.flush_scalar_bytes()?;
            self.chunks
                .push(EncodedEtfChunk::from(bytes.into_boxed_slice()));
        }
        self.total_len = total_len;
        Ok(())
    }

    fn push_frame(&mut self, frame: SelectedEtfFrame) -> Result<(), EtfError> {
        debug_assert!(self.frames.len() < self.frames.capacity());
        self.frames.push(frame);
        Ok(())
    }

    #[inline]
    fn scalar_leaf(&mut self, bytes: &[u8]) -> Result<(), EtfError> {
        self.admit_segment(bytes.len())?;
        if !self.size_only {
            self.ensure_contiguous_prefix()?;
            if !self.single_buffer_unsplit && self.scalar_bytes.len() + bytes.len() > 262_144 {
                self.flush_scalar_bytes()?;
            }
            if self.scalar_bytes.capacity() < self.scalar_bytes.len() + bytes.len() {
                self.scalar_bytes
                    .try_reserve(1024.max(bytes.len()))
                    .map_err(|_| projection("ETF scalar buffer allocation rejected"))?;
            }
            self.scalar_bytes.extend_from_slice(bytes);
        }
        self.total_len += bytes.len();
        Ok(())
    }

    #[inline]
    fn write_scalar_with(
        &mut self,
        len: usize,
        reason: &'static str,
        write: impl FnOnce(&mut Vec<u8>) -> Result<(), EtfError>,
    ) -> Result<(), EtfError> {
        self.admit_segment(len)?;
        if !self.size_only {
            self.ensure_contiguous_prefix()?;
            if !self.single_buffer_unsplit && self.scalar_bytes.len() + len > 262_144 {
                self.flush_scalar_bytes()?;
            }
            if self.scalar_bytes.capacity() < self.scalar_bytes.len() + len {
                self.scalar_bytes
                    .try_reserve(1024.max(len))
                    .map_err(|_| projection(reason))?;
            }
            let before = self.scalar_bytes.len();
            write(&mut self.scalar_bytes)?;
            debug_assert_eq!(self.scalar_bytes.len() - before, len);
        }
        self.total_len += len;
        Ok(())
    }

    fn flush_scalar_bytes(&mut self) -> Result<(), EtfError> {
        if !self.scalar_bytes.is_empty() {
            self.chunks
                .try_reserve(1)
                .map_err(|_| projection("ETF segment table allocation rejected"))?;
            let flushed_chunk = self.chunks.len();
            for frame in &mut self.frames {
                match frame {
                    SelectedEtfFrame::StreamingList { header }
                    | SelectedEtfFrame::LocalFun { header, .. } => {
                        if let SelectedEtfHeaderLocation::ScalarOffset(offset) = *header {
                            *header = SelectedEtfHeaderLocation::ChunkOffset {
                                chunk: flushed_chunk,
                                offset,
                            };
                        }
                    }
                    SelectedEtfFrame::Plain => {}
                }
            }
            let bytes = core::mem::take(&mut self.scalar_bytes);
            self.chunks
                .push(EncodedEtfChunk::from(bytes.into_boxed_slice()));
        }
        Ok(())
    }

    // A Small's complete wire width is known before emission. It needs no
    // streamed bignum state or patchable header, even above INTEGER_EXT's range.
    fn small_integer(&mut self, value: i64) -> Result<(), EtfError> {
        if let Ok(value) = u8::try_from(value) {
            return self.scalar_leaf(&[TAG_SMALL_INTEGER_EXT, value]);
        }
        if let Ok(value) = i32::try_from(value) {
            let mut bytes = [0; 5];
            bytes[0] = TAG_INTEGER_EXT;
            bytes[1..].copy_from_slice(&value.to_be_bytes());
            return self.scalar_leaf(&bytes);
        }
        let magnitude = value.unsigned_abs();
        let digits = (64 - magnitude.leading_zeros()).div_ceil(8) as usize;
        let mut bytes = [0; 11];
        bytes[0] = TAG_SMALL_BIG_EXT;
        bytes[1] = digits as u8;
        bytes[2] = u8::from(value.is_negative());
        bytes[3..3 + digits].copy_from_slice(&magnitude.to_le_bytes()[..digits]);
        self.scalar_leaf(&bytes[..3 + digits])
    }

    fn float(&mut self, value: f64) -> Result<(), EtfError> {
        if !value.is_finite() {
            return Err(EtfError::UnsupportedTermShape {
                reason: "non-finite float cannot be encoded in ETF",
            });
        }
        if self.minor_version == SelectedEtfMinorVersion::V0 {
            if self.size_only {
                return self.scalar_leaf(&[0; 32]);
            }
            let formatted = format_c_double_e20(value);
            if formatted.len() > 31 {
                return Err(projection("legacy FLOAT_EXT field overflowed"));
            }
            let mut bytes = [0u8; 32];
            bytes[0] = TAG_FLOAT_EXT;
            bytes[1..1 + formatted.len()].copy_from_slice(formatted.as_bytes());
            return self.scalar_leaf(&bytes);
        }
        let mut bytes = [0u8; 9];
        bytes[0] = TAG_NEW_FLOAT_EXT;
        bytes[1..].copy_from_slice(&value.to_bits().to_be_bytes());
        self.scalar_leaf(&bytes)
    }

    fn atom(&mut self, atom: Atom) -> Result<(), EtfError> {
        let minor = self.minor_version;
        let len = atom_wire_len_for_minor(&atom, minor)?;
        self.write_scalar_with(len, "ETF atom allocation rejected", |out| {
            write_atom_for_minor_vec(&atom, minor, out)
        })
    }

    fn pid(&mut self, pid: dreamvm_term::Pid) -> Result<(), EtfError> {
        if let Some(domain) = self.local_domain.as_ref() {
            if let Some((id, serial)) = pid.local_parts(domain) {
                let mut bytes = [0u8; 14];
                bytes[0] = TAG_NEW_PID_EXT;
                bytes[1] = TAG_NIL_EXT;
                bytes[2..6].copy_from_slice(&id.to_be_bytes());
                bytes[6..10].copy_from_slice(&serial.to_be_bytes());
                return self.scalar_leaf(&bytes);
            }
            if pid.is_internal() {
                return Err(EtfError::ForeignVmLocalIdentity);
            }
        }
        let pid = pid.to_erly();
        let minor = self.minor_version;
        let capacity = self.identity_pid_wire_len(&pid)?;
        self.write_scalar_with(capacity, "ETF pid allocation rejected", |out| {
            out.push(TAG_NEW_PID_EXT);
            write_atom_for_minor_vec(pid.node(), minor, out)?;
            out.extend_from_slice(&pid.id().to_be_bytes());
            out.extend_from_slice(&pid.serial().to_be_bytes());
            out.extend_from_slice(&pid.creation().to_be_bytes());
            Ok(())
        })
    }

    fn port(&mut self, port: dreamvm_term::Port) -> Result<(), EtfError> {
        if let Some(domain) = self.local_domain.as_ref() {
            if let Some(id) = port.local_parts(domain) {
                let mut bytes = [0u8; 14];
                bytes[0] = TAG_V4_PORT_EXT;
                bytes[1] = TAG_NIL_EXT;
                bytes[2..10].copy_from_slice(&id.to_be_bytes());
                return self.scalar_leaf(&bytes);
            }
            if port.is_internal() {
                return Err(EtfError::ForeignVmLocalIdentity);
            }
        }
        let port = port.to_erly();
        let minor = self.minor_version;
        let capacity = self.identity_port_wire_len(&port)?;
        self.write_scalar_with(capacity, "ETF port allocation rejected", |out| {
            out.push(TAG_V4_PORT_EXT);
            write_atom_for_minor_vec(port.node(), minor, out)?;
            out.extend_from_slice(&port.id().to_be_bytes());
            out.extend_from_slice(&port.creation().to_be_bytes());
            Ok(())
        })
    }

    fn reference(&mut self, reference: dreamvm_term::Ref) -> Result<(), EtfError> {
        if let Some(domain) = self.local_domain.as_ref() {
            if let Some(ids) = reference.local_parts(domain) {
                let capacity = ids
                    .len()
                    .checked_mul(4)
                    .and_then(|len| len.checked_add(8))
                    .ok_or_else(|| projection("local reference wire length overflowed"))?;
                let count =
                    u16::try_from(ids.len()).map_err(|_| EtfError::UnsupportedTermShape {
                        reason: "reference id count exceeds the ETF u16 width",
                    })?;
                return self.write_scalar_with(
                    capacity,
                    "ETF local reference allocation rejected",
                    |out| {
                        out.push(TAG_NEWER_REFERENCE_EXT);
                        out.extend_from_slice(&count.to_be_bytes());
                        out.push(TAG_NIL_EXT);
                        out.extend_from_slice(&0_u32.to_be_bytes());
                        for word in ids {
                            out.extend_from_slice(&word.to_be_bytes());
                        }
                        Ok(())
                    },
                );
            }
            if reference.is_internal() {
                return Err(EtfError::ForeignVmLocalIdentity);
            }
        }
        let reference = reference.to_erly();
        let count =
            u16::try_from(reference.ids().len()).map_err(|_| EtfError::UnsupportedTermShape {
                reason: "reference id count exceeds the ETF u16 width",
            })?;
        let minor = self.minor_version;
        let capacity = self.identity_ref_wire_len(&reference)?;
        self.write_scalar_with(capacity, "ETF reference allocation rejected", |out| {
            out.push(TAG_NEWER_REFERENCE_EXT);
            out.extend_from_slice(&count.to_be_bytes());
            write_atom_for_minor_vec(reference.node(), minor, out)?;
            out.extend_from_slice(&reference.creation().to_be_bytes());
            for word in reference.ids() {
                out.extend_from_slice(&word.to_be_bytes());
            }
            Ok(())
        })
    }

    fn identity_pid_wire_len(&self, pid: &ErlPid) -> Result<usize, EtfError> {
        atom_wire_len_for_minor(pid.node(), self.minor_version)?
            .checked_add(13)
            .ok_or_else(|| projection("pid wire length overflowed"))
    }

    fn identity_port_wire_len(&self, port: &ErlPort) -> Result<usize, EtfError> {
        atom_wire_len_for_minor(port.node(), self.minor_version)?
            .checked_add(13)
            .ok_or_else(|| projection("port wire length overflowed"))
    }

    fn identity_ref_wire_len(&self, reference: &ErlRef) -> Result<usize, EtfError> {
        let ids = reference
            .ids()
            .len()
            .checked_mul(4)
            .ok_or_else(|| projection("reference wire length overflowed"))?;
        atom_wire_len_for_minor(reference.node(), self.minor_version)?
            .checked_add(7)
            .and_then(|len| len.checked_add(ids))
            .ok_or_else(|| projection("reference wire length overflowed"))
    }

    fn write_term_pid(
        &self,
        pid: &dreamvm_term::Pid,
        out: &mut SelectedEtfSegment,
    ) -> Result<(), EtfError> {
        out.push(TAG_NEW_PID_EXT);
        if let Some(domain) = self.local_domain.as_ref() {
            if let Some((id, serial)) = pid.local_parts(domain) {
                out.push(TAG_NIL_EXT);
                out.extend_from_slice(&id.to_be_bytes());
                out.extend_from_slice(&serial.to_be_bytes());
                out.extend_from_slice(&0_u32.to_be_bytes());
                return Ok(());
            }
            if pid.is_internal() {
                return Err(EtfError::ForeignVmLocalIdentity);
            }
        }
        let pid = pid.to_erly();
        write_atom_for_minor(pid.node(), self.minor_version, out)?;
        out.extend_from_slice(&pid.id().to_be_bytes());
        out.extend_from_slice(&pid.serial().to_be_bytes());
        out.extend_from_slice(&pid.creation().to_be_bytes());
        Ok(())
    }

    fn begin_bigint(
        &mut self,
        sign: FragmentBigIntSign,
        limb_count: usize,
    ) -> Result<(), EtfError> {
        if self.scalar.is_some() {
            return Err(projection("ETF scalar streams overlapped"));
        }
        limb_count
            .checked_mul(8)
            .and_then(|len| u32::try_from(len).ok())
            .ok_or(EtfError::UnsupportedTermShape {
                reason: "bignum magnitude exceeds the ETF u32 byte width",
            })?;
        self.flush_scalar_bytes()?;
        let header_chunk = self.chunks.len();
        let small_header = limb_count.saturating_mul(8) <= u8::MAX as usize;
        if small_header {
            self.scalar_leaf(&[
                TAG_SMALL_BIG_EXT,
                0,
                u8::from(matches!(sign, FragmentBigIntSign::Negative)),
            ])?;
        } else {
            self.scalar_leaf(&[
                TAG_LARGE_BIG_EXT,
                0,
                0,
                0,
                0,
                u8::from(matches!(sign, FragmentBigIntSign::Negative)),
            ])?;
        }
        self.flush_scalar_bytes()?;
        self.scalar = Some(SelectedEtfScalar::BigInt {
            header_chunk,
            small_header,
            limb_count,
            next_limb: 0,
            last_nonzero_byte: 0,
        });
        Ok(())
    }

    fn bigint_limb(&mut self, limb: u64) -> Result<(), EtfError> {
        let output_len = {
            let Some(SelectedEtfScalar::BigInt {
                limb_count,
                next_limb,
                last_nonzero_byte,
                ..
            }) = self.scalar.as_mut()
            else {
                return Err(projection("bignum limb arrived outside a bignum"));
            };
            if *next_limb >= *limb_count {
                return Err(projection("bignum exceeded its admitted limb count"));
            }
            let significant = usize::try_from(8_u32 - limb.leading_zeros() / 8)
                .expect("one u64 has at most eight significant bytes");
            if limb != 0 {
                *last_nonzero_byte = *next_limb * 8 + significant;
            }
            *next_limb += 1;
            if *next_limb == *limb_count {
                if limb == 0 {
                    return Err(projection("bignum retained a zero high limb"));
                }
                significant
            } else {
                8
            }
        };
        let bytes = limb.to_le_bytes();
        self.scalar_leaf(&bytes[..output_len])
    }

    fn end_bigint(&mut self) -> Result<(), EtfError> {
        let Some(SelectedEtfScalar::BigInt {
            header_chunk,
            small_header,
            limb_count,
            next_limb,
            last_nonzero_byte,
        }) = self.scalar.take()
        else {
            return Err(projection("bignum ended outside a bignum"));
        };
        if next_limb != limb_count {
            return Err(projection("bignum ended before every limb"));
        }
        let digits =
            u32::try_from(last_nonzero_byte).map_err(|_| EtfError::UnsupportedTermShape {
                reason: "bignum magnitude exceeds the ETF u32 byte width",
            })?;
        if !small_header && digits <= u32::from(u8::MAX) {
            self.total_len -= 3;
            if !self.size_only {
                let sign_byte = self.chunks[header_chunk]
                    .owned_bytes_mut()
                    .expect("ETF headers retain copied storage")[5];
                let mut header = Vec::new();
                header
                    .try_reserve_exact(3)
                    .map_err(|_| projection("ETF bignum header allocation rejected"))?;
                header.extend_from_slice(&[TAG_SMALL_BIG_EXT, digits as u8, sign_byte]);
                self.chunks[header_chunk] = EncodedEtfChunk::from(header.into_boxed_slice());
            }
        } else if !self.size_only {
            if small_header {
                self.chunks[header_chunk]
                    .owned_bytes_mut()
                    .expect("ETF headers retain copied storage")[1] = u8::try_from(digits)
                    .expect("small bignum header was selected only for a u8 digit count");
            } else {
                self.chunks[header_chunk]
                    .owned_bytes_mut()
                    .expect("ETF headers retain copied storage")[1..5]
                    .copy_from_slice(&digits.to_be_bytes());
            }
        }
        Ok(())
    }

    fn begin_binary(&mut self, bit_len: u64) -> Result<(), EtfError> {
        self.begin_binary_with_payload(bit_len, false)
    }

    fn begin_binary_with_payload(&mut self, bit_len: u64, retained: bool) -> Result<(), EtfError> {
        if self.scalar.is_some() {
            return Err(projection("ETF scalar streams overlapped"));
        }
        let byte_len = bit_len.div_ceil(8);
        let byte_len = u32::try_from(byte_len).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "binary exceeds the ETF u32 byte width",
        })?;
        let tail_bits = u8::try_from(bit_len % 8).expect("a byte remainder fits u8");
        let header_len = if tail_bits == 0 { 5 } else { 6 };
        let mut bytes = [0; 6];
        bytes[0] = if tail_bits == 0 {
            TAG_BINARY_EXT
        } else {
            TAG_BIT_BINARY_EXT
        };
        bytes[1..5].copy_from_slice(&byte_len.to_be_bytes());
        bytes[5] = tail_bits;
        self.scalar_leaf(&bytes[..header_len])?;
        let capacity = (byte_len as usize).min(self.max_len - self.total_len);
        let inline_scalar = !retained
            && !self.size_only
            && ((byte_len as usize) <= 4096
                || (self.single_buffer && (byte_len as usize) <= SINGLE_BUFFER_PREALLOC_LIMIT));
        let payload = if retained {
            self.flush_scalar_bytes()?;
            SelectedEtfSegment::Size(0)
        } else if inline_scalar {
            SelectedEtfSegment::Size(0)
        } else {
            self.flush_scalar_bytes()?;
            self.allocate_segment(capacity, "ETF binary payload allocation rejected")?
        };
        self.scalar = Some(SelectedEtfScalar::Binary {
            bit_len,
            next_bit: 0,
            inline_scalar,
            payload,
        });
        Ok(())
    }

    fn begin_string(&mut self, byte_len: usize) -> Result<(), EtfError> {
        if self.scalar.is_some() {
            return Err(projection("ETF scalar streams overlapped"));
        }
        let byte_len = u16::try_from(byte_len).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "STRING_EXT exceeds the ETF u16 byte width",
        })?;
        let mut bytes = [TAG_STRING_EXT, 0, 0];
        bytes[1..].copy_from_slice(&byte_len.to_be_bytes());
        self.scalar_leaf(&bytes)?;
        self.scalar = Some(SelectedEtfScalar::String {
            byte_len: usize::from(byte_len),
            next_byte: 0,
        });
        Ok(())
    }

    fn string_chunk(&mut self, bytes: Box<[u8]>) -> Result<(), EtfError> {
        let Some(SelectedEtfScalar::String {
            byte_len,
            next_byte,
        }) = self.scalar.as_ref()
        else {
            return Err(projection("string chunk arrived outside a string"));
        };
        let next = next_byte
            .checked_add(bytes.len())
            .filter(|next| *next <= *byte_len)
            .ok_or_else(|| projection("string chunk exceeded its declared byte count"))?;
        if bytes.len() <= 4096 {
            self.scalar_leaf(&bytes)?;
            let Some(SelectedEtfScalar::String { next_byte, .. }) = self.scalar.as_mut() else {
                unreachable!("string scalar was retained during segment admission")
            };
            *next_byte = next;
            return Ok(());
        }
        self.admit_segment(bytes.len())?;
        let Some(SelectedEtfScalar::String { next_byte, .. }) = self.scalar.as_mut() else {
            unreachable!("string scalar was retained during segment admission")
        };
        *next_byte = next;
        self.append(if self.size_only {
            SelectedEtfSegment::Size(bytes.len())
        } else {
            SelectedEtfSegment::Bytes(bytes.into_vec())
        })
    }

    fn end_string(&mut self) -> Result<(), EtfError> {
        let Some(SelectedEtfScalar::String {
            byte_len,
            next_byte,
        }) = self.scalar.take()
        else {
            return Err(projection("string ended outside a string"));
        };
        if next_byte != byte_len {
            return Err(projection("string ended before every byte"));
        }
        Ok(())
    }

    fn binary_chunk(&mut self, bits: u64, width: u8) -> Result<(), EtfError> {
        let Some(SelectedEtfScalar::Binary {
            bit_len,
            next_bit,
            inline_scalar,
            ..
        }) = self.scalar.as_ref()
        else {
            return Err(projection("binary chunk arrived outside a binary"));
        };
        if width == 0 || width > 64 || *next_bit % 8 != 0 {
            return Err(projection("binary chunk violated its bounded alignment"));
        }
        let next = next_bit
            .checked_add(u64::from(width))
            .filter(|next| *next <= *bit_len)
            .ok_or_else(|| projection("binary chunk exceeded its declared bit count"))?;
        let count = usize::from(width).div_ceil(8);
        let inline_scalar = *inline_scalar;
        if inline_scalar {
            self.scalar_leaf(&bits.to_be_bytes()[..count])?;
            let Some(SelectedEtfScalar::Binary { next_bit, .. }) = self.scalar.as_mut() else {
                unreachable!("binary scalar was retained during segment admission")
            };
            *next_bit = next;
            return Ok(());
        }
        self.admit_segment(count)?;
        let Some(SelectedEtfScalar::Binary {
            next_bit, payload, ..
        }) = self.scalar.as_mut()
        else {
            unreachable!("binary scalar was retained during segment admission")
        };
        payload.extend_from_slice(&bits.to_be_bytes()[..count]);
        *next_bit = next;
        self.total_len += count;
        Ok(())
    }

    fn end_binary(&mut self) -> Result<(), EtfError> {
        let Some(SelectedEtfScalar::Binary {
            bit_len,
            next_bit,
            payload,
            ..
        }) = self.scalar.take()
        else {
            return Err(projection("binary ended outside a binary"));
        };
        if next_bit != bit_len {
            return Err(projection("binary ended before every bit"));
        }
        if let SelectedEtfSegment::Bytes(bytes) = payload
            && !bytes.is_empty()
        {
            debug_assert!(self.chunks.len() < self.chunks.capacity());
            self.chunks
                .push(EncodedEtfChunk::from(bytes.into_boxed_slice()));
        }
        Ok(())
    }

    fn begin_tuple(&mut self, arity: usize) -> Result<(), EtfError> {
        let header_len = if u8::try_from(arity).is_ok() { 2 } else { 5 };
        self.admit_container(header_len)?;
        let mut bytes = [0; 5];
        if let Ok(arity) = u8::try_from(arity) {
            bytes[0] = TAG_SMALL_TUPLE_EXT;
            bytes[1] = arity;
        } else {
            let arity = u32::try_from(arity).map_err(|_| EtfError::UnsupportedTermShape {
                reason: "tuple arity exceeds the ETF u32 width",
            })?;
            bytes[0] = TAG_LARGE_TUPLE_EXT;
            bytes[1..].copy_from_slice(&arity.to_be_bytes());
        }
        self.scalar_leaf(&bytes[..header_len])?;
        self.push_frame(SelectedEtfFrame::Plain)
    }

    fn begin_list(&mut self, length: usize) -> Result<(), EtfError> {
        let length = u32::try_from(length).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "list length exceeds the ETF u32 width",
        })?;
        self.admit_container(5)?;
        let mut bytes = [TAG_LIST_EXT, 0, 0, 0, 0];
        bytes[1..].copy_from_slice(&length.to_be_bytes());
        self.scalar_leaf(&bytes)?;
        self.push_frame(SelectedEtfFrame::Plain)
    }

    fn begin_streaming_list(&mut self) -> Result<(), SelectedEtfEncodeFailure> {
        self.frames
            .try_reserve(1)
            .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
        if self.single_buffer && !self.size_only {
            #[cfg(test)]
            if REFUSE_STREAMING_LIST_HEADER.with(|refuse| refuse.replace(false)) {
                return Err(SelectedEtfEncodeFailure::Capacity);
            }
            self.admit_segment(5)?;
            self.ensure_contiguous_prefix()?;
            if !self.single_buffer_unsplit && self.scalar_bytes.len() + 5 > 262_144 {
                self.flush_scalar_bytes()?;
            }
            if self.scalar_bytes.capacity() < self.scalar_bytes.len() + 5 {
                self.scalar_bytes
                    .try_reserve(1024)
                    .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
            }
            let offset = self.scalar_bytes.len();
            self.scalar_bytes
                .extend_from_slice(&[TAG_LIST_EXT, 0, 0, 0, 0]);
            self.total_len += 5;
            self.push_frame(SelectedEtfFrame::StreamingList {
                header: SelectedEtfHeaderLocation::ScalarOffset(offset),
            })?;
            return Ok(());
        }
        if !self.size_only {
            self.chunks
                .try_reserve(3)
                .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
        }
        let mut header = if self.size_only {
            SelectedEtfSegment::Size(0)
        } else {
            let mut bytes = Vec::new();
            #[cfg(test)]
            if REFUSE_STREAMING_LIST_HEADER.with(|refuse| refuse.replace(false)) {
                return Err(SelectedEtfEncodeFailure::Capacity);
            }
            bytes
                .try_reserve_exact(5)
                .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
            SelectedEtfSegment::Bytes(bytes)
        };
        self.admit_segment(5)?;
        header.extend_from_slice(&[TAG_LIST_EXT, 0, 0, 0, 0]);
        self.flush_scalar_bytes()?;
        let header_chunk = self.chunks.len();
        self.append(header)?;
        self.push_frame(SelectedEtfFrame::StreamingList {
            header: SelectedEtfHeaderLocation::ChunkOffset {
                chunk: header_chunk,
                offset: 0,
            },
        })?;
        Ok(())
    }

    fn end_streaming_list(&mut self, length: u32) -> Result<(), EtfError> {
        let Some(SelectedEtfFrame::StreamingList { header }) = self.frames.last().copied() else {
            return Err(projection("streaming list ended outside a list"));
        };
        if !self.size_only {
            self.patch_header_u32(header, length);
        }
        self.frames.pop();
        Ok(())
    }

    fn begin_fun(&mut self, header: OwnedTermFunHeader) -> Result<(), EtfError> {
        if header.env_len > 255 {
            return Err(EtfError::UnsupportedTermShape {
                reason: "fun environment exceeds OTP's MAX_ARG limit",
            });
        }
        match header.kind {
            FunKind::External => {
                if header.env_len != 0 {
                    return Err(projection("external fun retained an environment"));
                }
                let capacity = atom_wire_len_for_minor(&header.module, self.minor_version)?
                    .checked_add(atom_wire_len_for_minor(
                        &header.function,
                        self.minor_version,
                    )?)
                    .and_then(|len| len.checked_add(8))
                    .ok_or_else(|| projection("external fun wire length overflowed"))?;
                if self.single_buffer && !self.size_only {
                    self.frames
                        .try_reserve(1)
                        .map_err(|_| projection("ETF compound stack allocation rejected"))?;
                    self.ensure_contiguous_prefix()?;
                    if !self.single_buffer_unsplit && self.scalar_bytes.len() + capacity > 262_144 {
                        self.flush_scalar_bytes()?;
                    }
                    if self.scalar_bytes.capacity() < self.scalar_bytes.len() + capacity {
                        self.scalar_bytes
                            .try_reserve(1024.max(capacity))
                            .map_err(|_| projection("ETF export allocation rejected"))?;
                    }
                    let offset = self.scalar_bytes.len();
                    let mut segment =
                        SelectedEtfSegment::Bytes(core::mem::take(&mut self.scalar_bytes));
                    segment.push(TAG_EXPORT_EXT);
                    let write_res = (|| -> Result<(), EtfError> {
                        write_atom_for_minor(&header.module, self.minor_version, &mut segment)?;
                        write_atom_for_minor(&header.function, self.minor_version, &mut segment)?;
                        write_nonnegative_u32_field(header.arity, &mut segment);
                        Ok(())
                    })();
                    if let SelectedEtfSegment::Bytes(buf) = segment {
                        self.scalar_bytes = buf;
                    }
                    if let Err(err) = write_res {
                        self.scalar_bytes.truncate(offset);
                        return Err(err);
                    }
                    let written = self.scalar_bytes.len() - offset;
                    if let Err(err) = self.admit_segment(written) {
                        self.scalar_bytes.truncate(offset);
                        return Err(err);
                    }
                    self.total_len += written;
                    return self.push_frame(SelectedEtfFrame::Plain);
                }
                let mut out = self.allocate_segment(capacity, "ETF export allocation rejected")?;
                out.push(TAG_EXPORT_EXT);
                write_atom_for_minor(&header.module, self.minor_version, &mut out)?;
                write_atom_for_minor(&header.function, self.minor_version, &mut out)?;
                write_nonnegative_u32_field(header.arity, &mut out);
                self.admit_container(out.len())?;
                self.append(out)?;
                self.push_frame(SelectedEtfFrame::Plain)
            }
            FunKind::Local => {
                let arity =
                    u8::try_from(header.arity).map_err(|_| EtfError::UnsupportedTermShape {
                        reason: "local fun arity exceeds the ETF u8 width",
                    })?;
                let uniq = header.new_uniq.ok_or(EtfError::UnsupportedTermShape {
                    reason: "local fun has no 16-byte ETF uniq",
                })?;
                let creator = header
                    .creator
                    .ok_or(EtfError::UnsupportedTermShape {
                        reason: "local fun has no creator pid",
                    })?
                    .init_process();
                let creator_capacity = if self
                    .local_domain
                    .as_ref()
                    .is_some_and(|domain| creator.local_parts(domain).is_some())
                {
                    14
                } else {
                    self.identity_pid_wire_len(&creator.to_erly())?
                };
                let capacity = atom_wire_len_for_minor(&header.module, self.minor_version)?
                    .checked_add(creator_capacity)
                    .and_then(|len| len.checked_add(30))
                    .and_then(|len| len.checked_add(integer_field_len(header.old_index)))
                    .and_then(|len| len.checked_add(integer_field_len(header.old_uniq as i32)))
                    .ok_or_else(|| projection("local fun header length overflowed"))?;
                if self.single_buffer && !self.size_only {
                    self.frames
                        .try_reserve(1)
                        .map_err(|_| projection("ETF compound stack allocation rejected"))?;
                    self.ensure_contiguous_prefix()?;
                    if !self.single_buffer_unsplit && self.scalar_bytes.len() + capacity > 262_144 {
                        self.flush_scalar_bytes()?;
                    }
                    if self.scalar_bytes.capacity() < self.scalar_bytes.len() + capacity {
                        self.scalar_bytes
                            .try_reserve(1024.max(capacity))
                            .map_err(|_| projection("ETF local fun header allocation rejected"))?;
                    }
                    let offset = self.scalar_bytes.len();
                    let mut segment =
                        SelectedEtfSegment::Bytes(core::mem::take(&mut self.scalar_bytes));
                    segment.push(TAG_NEW_FUN_EXT);
                    segment.extend_from_slice(&[0; 4]);
                    segment.push(arity);
                    segment.extend_from_slice(&uniq);
                    segment.extend_from_slice(&header.index.to_be_bytes());
                    let env_len = u32::try_from(header.env_len).expect("MAX_ARG fits u32");
                    segment.extend_from_slice(&env_len.to_be_bytes());
                    let write_res = (|| -> Result<(), EtfError> {
                        write_atom_for_minor(&header.module, self.minor_version, &mut segment)?;
                        write_integer_field(header.old_index, &mut segment);
                        write_integer_field(header.old_uniq as i32, &mut segment);
                        self.write_term_pid(&creator, &mut segment)?;
                        Ok(())
                    })();
                    if let SelectedEtfSegment::Bytes(buf) = segment {
                        self.scalar_bytes = buf;
                    }
                    if let Err(err) = write_res {
                        self.scalar_bytes.truncate(offset);
                        return Err(err);
                    }
                    let written = self.scalar_bytes.len() - offset;
                    let size_base =
                        self.total_len
                            .checked_add(1)
                            .ok_or(EtfError::UnsupportedTermShape {
                                reason: "local fun body exceeds the ETF u32 width",
                            })?;
                    if let Err(err) = self.admit_segment(written) {
                        self.scalar_bytes.truncate(offset);
                        return Err(err);
                    }
                    self.total_len += written;
                    return self.push_frame(SelectedEtfFrame::LocalFun {
                        header: SelectedEtfHeaderLocation::ScalarOffset(offset),
                        size_base,
                    });
                }
                self.admit_container(capacity)?;
                let mut out =
                    self.allocate_segment(capacity, "ETF local fun header allocation rejected")?;
                out.push(TAG_NEW_FUN_EXT);
                out.extend_from_slice(&[0; 4]);
                out.push(arity);
                out.extend_from_slice(&uniq);
                out.extend_from_slice(&header.index.to_be_bytes());
                let env_len = u32::try_from(header.env_len).expect("MAX_ARG fits u32");
                out.extend_from_slice(&env_len.to_be_bytes());
                write_atom_for_minor(&header.module, self.minor_version, &mut out)?;
                write_integer_field(header.old_index, &mut out);
                write_integer_field(header.old_uniq as i32, &mut out);
                self.write_term_pid(&creator, &mut out)?;
                self.flush_scalar_bytes()?;
                let header_chunk = self.chunks.len();
                let size_base =
                    self.total_len
                        .checked_add(1)
                        .ok_or(EtfError::UnsupportedTermShape {
                            reason: "local fun body exceeds the ETF u32 width",
                        })?;
                self.append(out)?;
                self.push_frame(SelectedEtfFrame::LocalFun {
                    header: SelectedEtfHeaderLocation::ChunkOffset {
                        chunk: header_chunk,
                        offset: 0,
                    },
                    size_base,
                })
            }
        }
    }

    fn begin_native_record(
        &mut self,
        module: Atom,
        name: Atom,
        is_exported: bool,
        field_count: usize,
    ) -> Result<(), EtfError> {
        let field_count =
            u32::try_from(field_count).map_err(|_| EtfError::UnsupportedTermShape {
                reason: "native record field count exceeds the ETF u32 width",
            })?;
        let capacity = atom_wire_len_for_minor(&module, self.minor_version)?
            .checked_add(atom_wire_len_for_minor(&name, self.minor_version)?)
            .and_then(|len| len.checked_add(6))
            .ok_or_else(|| projection("native record header length overflowed"))?;
        self.admit_container(capacity)?;
        if self.single_buffer {
            let minor_version = self.minor_version;
            if !self.size_only {
                self.ensure_contiguous_prefix()?;
                if !self.single_buffer_unsplit && self.scalar_bytes.len() + capacity > 262_144 {
                    self.flush_scalar_bytes()?;
                }
                if self.scalar_bytes.capacity() < self.scalar_bytes.len() + capacity {
                    self.scalar_bytes
                        .try_reserve(1024.max(capacity))
                        .map_err(|_| projection("ETF native record header allocation rejected"))?;
                }
                let offset = self.scalar_bytes.len();
                let mut segment =
                    SelectedEtfSegment::Bytes(core::mem::take(&mut self.scalar_bytes));
                segment.push(TAG_RECORD_EXT);
                segment.extend_from_slice(&field_count.to_be_bytes());
                segment.push(u8::from(is_exported));
                let write_res = (|| -> Result<(), EtfError> {
                    write_atom_for_minor(&module, minor_version, &mut segment)?;
                    write_atom_for_minor(&name, minor_version, &mut segment)?;
                    Ok(())
                })();
                if let SelectedEtfSegment::Bytes(buf) = segment {
                    self.scalar_bytes = buf;
                }
                if let Err(err) = write_res {
                    self.scalar_bytes.truncate(offset);
                    return Err(err);
                }
            }
            self.total_len += capacity;
            return self.push_frame(SelectedEtfFrame::Plain);
        }
        let mut out =
            self.allocate_segment(capacity, "ETF native record header allocation rejected")?;
        out.push(TAG_RECORD_EXT);
        out.extend_from_slice(&field_count.to_be_bytes());
        out.push(u8::from(is_exported));
        write_atom_for_minor(&module, self.minor_version, &mut out)?;
        write_atom_for_minor(&name, self.minor_version, &mut out)?;
        self.append(out)?;
        self.push_frame(SelectedEtfFrame::Plain)
    }

    fn end_frame(&mut self) -> Result<(), EtfError> {
        let frame = self
            .frames
            .pop()
            .ok_or_else(|| projection("ETF compound stream ended no container"))?;
        if let SelectedEtfFrame::LocalFun { header, size_base } = frame {
            let size = self
                .total_len
                .checked_sub(size_base)
                .ok_or_else(|| projection("local fun size base moved"))?;
            let size = u32::try_from(size).map_err(|_| EtfError::UnsupportedTermShape {
                reason: "local fun body exceeds the ETF u32 width",
            })?;
            if !self.size_only {
                self.patch_header_u32(header, size);
            }
        }
        Ok(())
    }

    fn validate_complete(&self) -> Result<(), EtfError> {
        if self.scalar.is_some() || !self.frames.is_empty() || self.total_len == 0 {
            return Err(projection(
                "ETF semantic stream did not close exactly one root",
            ));
        }
        Ok(())
    }

    fn finish(mut self) -> Result<Vec<EncodedEtfChunk>, EtfError> {
        self.validate_complete()?;
        self.flush_scalar_bytes()?;
        Ok(self.chunks)
    }
}

// The shared wire owner borrows the already qualified immutable range.
// No source projection or normalization happens during transport writes.
struct SelectedEtfRetainedBinary(dreamvm_term::RetainedBinaryRange);

impl AsRef<[u8]> for SelectedEtfRetainedBinary {
    fn as_ref(&self) -> &[u8] {
        self.0.bytes()
    }
}

impl OwnedTermBoundedVisitor for SelectedEtfChunkVisitor {
    type Error = EtfError;

    fn wants_retained_binary_with_source_geometry(&self, byte_aligned: bool, bit_len: u64) -> bool {
        byte_aligned && bit_len.is_multiple_of(8)
    }

    fn retain_binary_with_source_alignment(
        &mut self,
        range: dreamvm_term::RetainedBinaryRange,
        byte_aligned: bool,
    ) -> Result<bool, Self::Error> {
        if !byte_aligned || !range.bit_len().is_multiple_of(8) {
            return Ok(false);
        }
        if self.scalar.is_some() {
            return Err(projection("ETF scalar streams overlapped"));
        }
        let byte_len = range.bytes().len();
        let wire_len = byte_len
            .checked_add(5)
            .ok_or_else(|| projection("ETF binary wire width overflow"))?;
        u32::try_from(byte_len).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "binary exceeds the ETF u32 byte width",
        })?;
        // Admit both the original header and payload before either becomes
        // visible. A refusal leaves the cursor's complete source unadvanced.
        self.admit_segment(wire_len)?;
        if self.size_only {
            self.total_len += wire_len;
            return Ok(true);
        }
        self.chunks
            .try_reserve(if byte_len == 0 { 1 } else { 2 })
            .map_err(|_| projection("ETF binary segment table allocation rejected"))?;
        let mut header = self.allocate_segment(5, "ETF binary header allocation rejected")?;
        header.push(TAG_BINARY_EXT);
        header.extend_from_slice(&(byte_len as u32).to_be_bytes());
        // Empty binaries have only their original header. Shared frame
        // chunks are nonempty; the cursor still retains the complete source.
        let payload = if byte_len == 0 {
            None
        } else {
            Some(
                EncodedEtfChunk::try_from_owner(SelectedEtfRetainedBinary(range)).map_err(
                    |_source| projection("ETF retained binary owner allocation rejected"),
                )?,
            )
        };
        self.append(header)?;
        if let Some(payload) = payload {
            self.chunks.push(payload);
        }
        self.total_len += byte_len;
        Ok(true)
    }

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermBoundedVisitEvent::Resource => Err(EtfError::UnsupportedTermShape {
                reason: "native resources are not ETF-serialisable",
            }),
            OwnedTermBoundedVisitEvent::Small(value) => self.small_integer(value),
            OwnedTermBoundedVisitEvent::Atom(atom) => self.atom(atom),
            OwnedTermBoundedVisitEvent::Nil => self.scalar_leaf(&[TAG_NIL_EXT]),
            OwnedTermBoundedVisitEvent::Float(value) => self.float(value),
            OwnedTermBoundedVisitEvent::BeginBigInt { sign, limb_count } => {
                self.begin_bigint(sign, limb_count)
            }
            OwnedTermBoundedVisitEvent::BigIntLimb(limb) => self.bigint_limb(limb),
            OwnedTermBoundedVisitEvent::EndBigInt => self.end_bigint(),
            OwnedTermBoundedVisitEvent::Reference(reference) => self.reference(reference),
            OwnedTermBoundedVisitEvent::Port(port) => self.port(port),
            OwnedTermBoundedVisitEvent::Pid(pid) => self.pid(pid),
            OwnedTermBoundedVisitEvent::BeginBinary { bit_len, .. } => self.begin_binary(bit_len),
            OwnedTermBoundedVisitEvent::BinaryChunk { bits, width } => {
                self.binary_chunk(bits, width)
            }
            OwnedTermBoundedVisitEvent::EndBinary => self.end_binary(),
            OwnedTermBoundedVisitEvent::BeginTuple { arity } => self.begin_tuple(arity),
            OwnedTermBoundedVisitEvent::BeginCons => self.begin_list(1),
            OwnedTermBoundedVisitEvent::BeginMap { pair_count } => {
                let pair_count =
                    u32::try_from(pair_count).map_err(|_| EtfError::UnsupportedTermShape {
                        reason: "map pair count exceeds the ETF u32 width",
                    })?;
                self.admit_container(5)?;
                if self.single_buffer {
                    let mut bytes = [TAG_MAP_EXT, 0, 0, 0, 0];
                    bytes[1..].copy_from_slice(&pair_count.to_be_bytes());
                    self.scalar_leaf(&bytes)?;
                } else {
                    let mut out = self.allocate_segment(5, "ETF map header allocation rejected")?;
                    out.push(TAG_MAP_EXT);
                    out.extend_from_slice(&pair_count.to_be_bytes());
                    self.append(out)?;
                }
                self.push_frame(SelectedEtfFrame::Plain)
            }
            OwnedTermBoundedVisitEvent::BeginFun(header) => self.begin_fun(header),
            OwnedTermBoundedVisitEvent::BeginNativeRecord {
                module,
                name,
                is_exported,
                field_count,
            } => self.begin_native_record(module, name, is_exported, field_count),
            OwnedTermBoundedVisitEvent::NativeRecordField { atom, .. } => self.atom(atom),
            OwnedTermBoundedVisitEvent::NativeRecordValue { .. } => Ok(()),
            OwnedTermBoundedVisitEvent::End => self.end_frame(),
        }
    }
}

impl SelectedEtfChunkVisitor {
    fn visit_selected(&mut self, event: SelectedEtfEncodeEvent) -> Result<(), EtfError> {
        match event {
            SelectedEtfEncodeEvent::Small(value) => self.small_integer(value),
            SelectedEtfEncodeEvent::Atom(atom) => self.atom(atom),
            SelectedEtfEncodeEvent::Nil => self.scalar_leaf(&[TAG_NIL_EXT]),
            SelectedEtfEncodeEvent::Float(value) => self.float(value),
            SelectedEtfEncodeEvent::BeginBigInt { sign, limb_count } => {
                self.begin_bigint(sign, limb_count)
            }
            SelectedEtfEncodeEvent::BigIntLimb(limb) => self.bigint_limb(limb),
            SelectedEtfEncodeEvent::EndBigInt => self.end_bigint(),
            SelectedEtfEncodeEvent::Reference(reference) => self.reference(reference),
            SelectedEtfEncodeEvent::MagicReference { reference, .. } => self.reference(reference),
            SelectedEtfEncodeEvent::Port(port) => self.port(port),
            SelectedEtfEncodeEvent::Pid(pid) => self.pid(pid),
            SelectedEtfEncodeEvent::BeginBinary { bit_len, .. } => self.begin_binary(bit_len),
            SelectedEtfEncodeEvent::BinaryChunk { bits, width } => self.binary_chunk(bits, width),
            SelectedEtfEncodeEvent::EndBinary => self.end_binary(),
            SelectedEtfEncodeEvent::BeginTuple { arity } => self.begin_tuple(arity),
            SelectedEtfEncodeEvent::BeginList { length } => self.begin_list(length),
            SelectedEtfEncodeEvent::BeginStreamingList => {
                unreachable!("stream admits list before its shape")
            }
            SelectedEtfEncodeEvent::EndStreamingList { length } => self.end_streaming_list(length),
            SelectedEtfEncodeEvent::BeginString { byte_len } => self.begin_string(byte_len),
            SelectedEtfEncodeEvent::StringChunk(bytes) => self.string_chunk(bytes),
            SelectedEtfEncodeEvent::EndString => self.end_string(),
            SelectedEtfEncodeEvent::BeginMap { pair_count } => {
                let pair_count =
                    u32::try_from(pair_count).map_err(|_| EtfError::UnsupportedTermShape {
                        reason: "map pair count exceeds the ETF u32 width",
                    })?;
                self.admit_container(5)?;
                if self.single_buffer {
                    let mut bytes = [TAG_MAP_EXT, 0, 0, 0, 0];
                    bytes[1..].copy_from_slice(&pair_count.to_be_bytes());
                    self.scalar_leaf(&bytes)?;
                } else {
                    let mut out = self.allocate_segment(5, "ETF map header allocation rejected")?;
                    out.push(TAG_MAP_EXT);
                    out.extend_from_slice(&pair_count.to_be_bytes());
                    self.append(out)?;
                }
                self.push_frame(SelectedEtfFrame::Plain)
            }
            SelectedEtfEncodeEvent::BeginFun(header) => self.begin_fun(header),
            SelectedEtfEncodeEvent::BeginNativeRecord {
                module,
                name,
                is_exported,
                field_count,
            } => self.begin_native_record(module, name, is_exported, field_count),
            SelectedEtfEncodeEvent::NativeRecordField { atom } => self.atom(atom),
            SelectedEtfEncodeEvent::NativeRecordValue => Ok(()),
            SelectedEtfEncodeEvent::End => self.end_frame(),
        }
    }
}

/// One exact OTP iovec element over the completed versioned byte stream.
///
/// A scattered element retains its source through the producer's matching
/// ordinal; the ETF layer carries only byte geometry and no resident owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedEtfIovecSegment {
    /// Bytes copied from the complete versioned encoding.
    Copied { start: usize, len: usize },
    /// Aligned bytes retained from one source binary occurrence.
    Scattered {
        start: usize,
        len: usize,
        source_index: usize,
    },
}

/// Pure lower encode stream fed by a resident traversal.
#[doc(hidden)]
pub struct SelectedEtfEncodeStream {
    visitor: SelectedEtfChunkVisitor,
    options: SelectedEtfEncodeOptions,
    iovec_hash: bool,
    iovec_layout: bool,
    iovec_segments: Vec<SelectedEtfIovecSegment>,
    next_iovec_copied_start: usize,
    next_iovec_scatter_index: usize,
    last_scattered_binary: Option<(usize, usize)>,
    deferred_magic: Vec<SelectedEtfMagicSave>,
    wire_limit: usize,
    shape_frames: Vec<(Option<usize>, usize)>,
    root_values: usize,
}

impl SelectedEtfEncodeStream {
    /// Start one selected encode without retaining a VM term or heap owner.
    #[must_use]
    pub fn new(options: SelectedEtfEncodeOptions, wire_limit: usize) -> Self {
        let mut visitor = SelectedEtfChunkVisitor::new_with_options(
            u32::MAX as usize,
            options.minor_version,
            options.local_domain.clone(),
        );
        visitor.configure_single_buffer(&options);
        Self {
            visitor,
            options,
            iovec_hash: false,
            iovec_layout: false,
            iovec_segments: Vec::new(),
            next_iovec_copied_start: 0,
            next_iovec_scatter_index: 0,
            last_scattered_binary: None,
            deferred_magic: Vec::new(),
            wire_limit,
            shape_frames: Vec::new(),
            root_values: 0,
        }
    }

    /// Keep bounded contiguous output in one growing buffer without an exact
    /// size reservation. The wire limit bounds admission of each event.
    ///
    /// # Errors
    /// Rejects allocation failure while preparing the version prefix.
    #[doc(hidden)]
    pub fn keep_single_buffer(&mut self) -> Result<(), SelectedEtfEncodeFailure> {
        if !self.visitor.size_only && !self.iovec_layout && self.options.has_contiguous_output() {
            self.visitor.single_buffer_unsplit = true;
            self.visitor.max_len = self.visitor.max_len.min(self.wire_limit.saturating_sub(1));
            self.visitor.ensure_contiguous_prefix()?;
        }
        Ok(())
    }

    /// Pre-reserve single-buffer storage after an exact sizing pass.
    ///
    /// Preserves lazy capacity admission for oversized (`> 16 MiB`), counting,
    /// or uncompressed iovec streams.
    #[doc(hidden)]
    pub fn reserve_single_buffer(&mut self, exact_wire_len: usize) {
        if self.visitor.size_only || !self.visitor.single_buffer || self.iovec_layout {
            return;
        }
        let body_len = if self.options.has_contiguous_output() {
            exact_wire_len
        } else {
            exact_wire_len.saturating_sub(1)
        };
        if body_len <= SINGLE_BUFFER_PREALLOC_LIMIT {
            self.visitor.single_buffer_unsplit = true;
            if let Some(additional) = body_len.checked_sub(self.visitor.scalar_bytes.len()) {
                let _ = self.visitor.scalar_bytes.try_reserve_exact(additional);
            }
            let _ = self.visitor.ensure_contiguous_prefix();
        }
    }

    /// Measure the uncompressed versioned ETF width without retaining bytes.
    ///
    /// Validated compression options do not change the size, following OTP's
    /// `external_size/2`. Local identity validation and framing still apply,
    /// but no local hash or MagicRef recovery publication is produced.
    #[must_use]
    pub fn new_external_size(options: SelectedEtfEncodeOptions) -> Self {
        let mut stream = Self::new(options, usize::MAX);
        stream.visitor.size_only = true;
        stream.visitor.disable_single_buffer();
        stream.visitor.max_len = usize::MAX;
        stream
    }

    /// Start the selected iovec form. OTP disables iovec segmentation while
    /// applying a nonzero compression level.
    #[must_use]
    pub fn new_iovec(options: SelectedEtfEncodeOptions, wire_limit: usize) -> Self {
        let iovec_layout = matches!(
            options.compression,
            SelectedEtfCompression::Disabled | SelectedEtfCompression::Level(0)
        );
        let iovec_hash = iovec_layout && options.local_domain.is_some();
        let mut stream = Self::new(options, wire_limit);
        if iovec_layout {
            stream.visitor.disable_single_buffer();
        }
        stream.iovec_hash = iovec_hash;
        stream.iovec_layout = iovec_layout;
        stream
    }

    /// Count one aligned whole-byte `BINARY_EXT` payload without opening a
    /// streaming binary scalar.
    ///
    /// # Errors
    /// Rejects non-counting streams, active scalars, width overflow, wire limit
    /// exceedance, or enclosing container shape violations.
    #[doc(hidden)]
    #[inline]
    pub fn count_aligned_binary_bytes(
        &mut self,
        byte_len: usize,
    ) -> Result<(), SelectedEtfEncodeFailure> {
        if !self.visitor.size_only || self.visitor.scalar.is_some() {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "aligned binary counting requires an idle counting stream",
            )));
        }
        u32::try_from(byte_len).map_err(|_| EtfError::UnsupportedTermShape {
            reason: "binary exceeds the ETF u32 byte width",
        })?;
        let wire_len = byte_len
            .checked_add(5)
            .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
        let total_len = self
            .visitor
            .total_len
            .checked_add(wire_len)
            .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
        if total_len > self.visitor.max_len {
            return Err(SelectedEtfEncodeFailure::Etf(
                EtfError::UnsupportedTermShape {
                    reason: "ETF term body exceeds the admitted wire budget",
                },
            ));
        }
        self.complete_shape_value()?;
        self.visitor.total_len = total_len;
        Ok(())
    }

    /// Encode one whole-byte `BINARY_EXT` directly into the contiguous buffer
    /// without 64-bit chunk events or separate chunk allocations.
    ///
    /// # Errors
    /// Rejects counting/iovec streams, active scalars, width/limit violations,
    /// allocation failure, or enclosing container shape violations.
    #[doc(hidden)]
    #[inline]
    pub fn push_aligned_binary_bytes(
        &mut self,
        bytes: &[u8],
    ) -> Result<(), SelectedEtfEncodeFailure> {
        if self.visitor.size_only || self.iovec_layout || self.visitor.scalar.is_some() {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "aligned binary push requires an idle contiguous encoding stream",
            )));
        }
        let byte_len_u32 =
            u32::try_from(bytes.len()).map_err(|_| EtfError::UnsupportedTermShape {
                reason: "binary exceeds the ETF u32 byte width",
            })?;
        let wire_len = bytes
            .len()
            .checked_add(5)
            .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
        let total_len = self
            .visitor
            .total_len
            .checked_add(wire_len)
            .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
        if total_len > self.visitor.max_len {
            return Err(SelectedEtfEncodeFailure::Etf(
                EtfError::UnsupportedTermShape {
                    reason: "ETF term body exceeds the admitted wire budget",
                },
            ));
        }
        if let Some((expected, seen)) = self.shape_frames.last() {
            if expected.is_some_and(|expected| *seen >= expected) {
                return Err(SelectedEtfEncodeFailure::Etf(projection(
                    "ETF container received more children than declared",
                )));
            }
        } else if self.root_values != 0 {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "ETF semantic stream contained more than one root",
            )));
        }
        self.visitor.ensure_contiguous_prefix()?;
        if !self.visitor.single_buffer_unsplit
            && self.visitor.scalar_bytes.len() + wire_len > 262_144
        {
            self.visitor.flush_scalar_bytes()?;
        }
        if self.visitor.scalar_bytes.capacity() < self.visitor.scalar_bytes.len() + wire_len {
            self.visitor
                .scalar_bytes
                .try_reserve(1024.max(wire_len))
                .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
        }
        self.complete_shape_value()?;
        self.visitor.scalar_bytes.push(TAG_BINARY_EXT);
        self.visitor
            .scalar_bytes
            .extend_from_slice(&byte_len_u32.to_be_bytes());
        self.visitor.scalar_bytes.extend_from_slice(bytes);
        self.visitor.total_len = total_len;
        Ok(())
    }

    /// Complete an admitted binary in a counting stream without reading bytes.
    ///
    /// The producer must obtain the bit extent from its qualified source. The
    /// ordinary binary header, payload limit, and end validation still apply.
    ///
    /// # Errors
    ///
    /// Rejects an encoding stream, a partial scalar, or an invalid extent.
    #[doc(hidden)]
    pub fn count_binary_payload(&mut self) -> Result<(), SelectedEtfEncodeFailure> {
        let Some(SelectedEtfScalar::Binary {
            bit_len,
            next_bit: 0,
            ..
        }) = self
            .visitor
            .scalar
            .as_ref()
            .filter(|_| self.visitor.size_only)
        else {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "binary counting requires an untouched counting scalar",
            )));
        };
        let bit_len = *bit_len;
        let count = usize::try_from(bit_len.div_ceil(8))
            .map_err(|_| SelectedEtfEncodeFailure::WireLimit)?;
        self.visitor.admit_segment(count)?;
        let Some(SelectedEtfScalar::Binary {
            next_bit, payload, ..
        }) = self.visitor.scalar.as_mut()
        else {
            unreachable!("counting admission preserves the binary scalar")
        };
        *next_bit = bit_len;
        *payload = SelectedEtfSegment::Size(count);
        self.visitor.total_len += count;
        self.push(SelectedEtfEncodeEvent::EndBinary)
    }

    /// Complete an admitted string after the producer validates every source
    /// list element and its proper tail, without reading those elements again.
    ///
    /// # Errors
    ///
    /// Rejects an encoding stream, a partial scalar, or a wire limit refusal.
    #[doc(hidden)]
    pub fn count_string_payload(&mut self) -> Result<(), SelectedEtfEncodeFailure> {
        let Some(SelectedEtfScalar::String {
            byte_len,
            next_byte: 0,
        }) = self
            .visitor
            .scalar
            .as_ref()
            .filter(|_| self.visitor.size_only)
        else {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "string counting requires an untouched counting scalar",
            )));
        };
        let count = *byte_len;
        self.visitor.admit_segment(count)?;
        let Some(SelectedEtfScalar::String { next_byte, .. }) = self.visitor.scalar.as_mut() else {
            unreachable!("counting admission preserves the string scalar")
        };
        *next_byte = count;
        self.visitor.append(SelectedEtfSegment::Size(count))?;
        self.push(SelectedEtfEncodeEvent::EndString)
    }

    /// Complete an admitted normalized bignum using only its actual high limb.
    ///
    /// The producer must qualify the limb count and high limb against the same
    /// source. Interior limbs always contribute eight bytes each. The ordinary
    /// high-limb normalization, header narrowing, and end checks still apply.
    ///
    /// # Errors
    ///
    /// Rejects an encoding stream, partial or empty scalar, zero high limb, or
    /// wire limit refusal.
    #[doc(hidden)]
    pub fn count_bigint_payload(&mut self, high_limb: u64) -> Result<(), SelectedEtfEncodeFailure> {
        let Some(SelectedEtfScalar::BigInt {
            limb_count,
            next_limb: 0,
            ..
        }) = self
            .visitor
            .scalar
            .as_ref()
            .filter(|_| self.visitor.size_only)
        else {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "bignum counting requires an untouched counting scalar",
            )));
        };
        let interior = limb_count
            .checked_sub(1)
            .filter(|_| high_limb != 0)
            .ok_or_else(|| {
                SelectedEtfEncodeFailure::Etf(projection(
                    "bignum counting requires a normalized nonempty magnitude",
                ))
            })?;
        let count = interior
            .checked_mul(8)
            .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
        self.visitor.admit_segment(count)?;
        let Some(SelectedEtfScalar::BigInt { next_limb, .. }) = self.visitor.scalar.as_mut() else {
            unreachable!("counting admission preserves the bignum scalar")
        };
        *next_limb = interior;
        self.visitor.append(SelectedEtfSegment::Size(count))?;
        self.push(SelectedEtfEncodeEvent::BigIntLimb(high_limb))?;
        self.push(SelectedEtfEncodeEvent::EndBigInt)
    }

    /// Whether the caller must project OTP's source binary split.
    #[must_use]
    pub const fn uses_iovec_layout(&self) -> bool {
        self.iovec_layout
    }

    #[inline]
    fn ensure_local_iovec_prefix(&mut self) -> Result<(), SelectedEtfEncodeFailure> {
        if self.iovec_layout
            && self.options.local_domain.is_some()
            && self.next_iovec_copied_start == 0
        {
            // OTP keeps the six-byte LOCAL_EXT prefix in a separate iov
            // entry even when the body has no scattered binary. Reserve the
            // final copied body entry before publishing this prefix.
            self.iovec_segments
                .try_reserve(2)
                .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
            self.iovec_segments
                .push(SelectedEtfIovecSegment::Copied { start: 0, len: 6 });
            self.next_iovec_copied_start = 6;
        }
        Ok(())
    }

    /// Splice one complete version-free owned-term body as one semantic child.
    ///
    /// The caller retains the exact source and its deferred MagicRef saves
    /// until the complete enclosing frame is admitted. Every capacity and
    /// width check precedes stream mutation, so refusal returns the unchanged
    /// chunks for a retry of the same child.
    ///
    /// # Errors
    ///
    /// Returns the untouched chunks on capacity, width, or shape rejection.
    ///
    /// # Panics
    ///
    /// Panics if a preflighted semantic child loses its reserved shape slot.
    #[allow(
        clippy::type_complexity,
        reason = "refusal returns both the typed failure and exact unchanged encoded chunks"
    )]
    pub fn push_preencoded_owned_body(
        &mut self,
        chunks: Vec<EncodedEtfChunk>,
    ) -> Result<(), (SelectedEtfEncodeFailure, Vec<EncodedEtfChunk>)> {
        if chunks.is_empty() || self.visitor.scalar.is_some() {
            return Err((
                SelectedEtfEncodeFailure::Etf(projection(
                    "preencoded ETF child has no complete body",
                )),
                chunks,
            ));
        }
        let Some(body_len) = chunks
            .iter()
            .try_fold(0usize, |total, chunk| total.checked_add(chunk.len()))
        else {
            return Err((SelectedEtfEncodeFailure::Capacity, chunks));
        };
        let Some(total_len) = self.visitor.total_len.checked_add(body_len) else {
            return Err((SelectedEtfEncodeFailure::Capacity, chunks));
        };
        if body_len == 0 || total_len > self.visitor.max_len {
            return Err((SelectedEtfEncodeFailure::WireLimit, chunks));
        }
        if let Some((expected, seen)) = self.shape_frames.last() {
            if expected.is_some_and(|expected| *seen >= expected) {
                return Err((
                    SelectedEtfEncodeFailure::Etf(projection(
                        "preencoded ETF child exceeds its enclosing arity",
                    )),
                    chunks,
                ));
            }
        } else if self.root_values != 0 {
            return Err((
                SelectedEtfEncodeFailure::Etf(projection(
                    "preencoded ETF child would create a second root",
                )),
                chunks,
            ));
        }
        if !self.visitor.size_only && self.visitor.chunks.try_reserve(chunks.len()).is_err() {
            return Err((SelectedEtfEncodeFailure::Capacity, chunks));
        }
        if let Err(error) = self.visitor.flush_scalar_bytes() {
            return Err((error.into(), chunks));
        }
        if let Err(error) = self.ensure_local_iovec_prefix() {
            return Err((error, chunks));
        }
        self.complete_shape_value()
            .expect("a preflighted ETF child has one available shape slot");
        if !self.visitor.size_only {
            self.visitor.chunks.extend(chunks);
        }
        self.visitor.total_len = total_len;
        Ok(())
    }

    #[inline]
    fn complete_shape_value(&mut self) -> Result<(), SelectedEtfEncodeFailure> {
        if let Some((expected, seen)) = self.shape_frames.last_mut() {
            *seen = seen
                .checked_add(1)
                .ok_or(SelectedEtfEncodeFailure::Capacity)?;
            if expected.is_some_and(|expected| *seen > expected) {
                return Err(SelectedEtfEncodeFailure::Etf(projection(
                    "ETF container received more children than declared",
                )));
            }
        } else {
            self.root_values = self
                .root_values
                .checked_add(1)
                .ok_or(SelectedEtfEncodeFailure::Capacity)?;
            if self.root_values > 1 {
                return Err(SelectedEtfEncodeFailure::Etf(projection(
                    "ETF semantic stream contained more than one root",
                )));
            }
        }
        Ok(())
    }

    #[inline]
    fn begin_shape_container(&mut self, expected: usize) -> Result<(), SelectedEtfEncodeFailure> {
        self.shape_frames
            .try_reserve(1)
            .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
        self.shape_frames.push((Some(expected), 0));
        Ok(())
    }

    #[inline]
    fn end_shape_container(&mut self) -> Result<(), SelectedEtfEncodeFailure> {
        let Some((expected, seen)) = self.shape_frames.pop() else {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "ETF container ended outside a container",
            )));
        };
        if expected != Some(seen) {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "ETF container ended before every declared child",
            )));
        }
        self.complete_shape_value()
    }

    fn begin_binary_event(
        &mut self,
        bit_len: u64,
        iovec_scatter: bool,
        retained: bool,
    ) -> Result<(), SelectedEtfEncodeFailure> {
        let scattered = if self.iovec_layout && iovec_scatter {
            let header_len = if bit_len.is_multiple_of(8) { 5 } else { 6 };
            let payload_len =
                usize::try_from(bit_len / 8).map_err(|_| SelectedEtfEncodeFailure::WireLimit)?;
            let body_payload_start = self
                .visitor
                .total_len
                .checked_add(header_len)
                .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
            let body_payload_end = body_payload_start
                .checked_add(payload_len)
                .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
            let prefix_len = 1 + usize::from(self.options.local_domain.is_some()) * 5;
            let payload_start = prefix_len
                .checked_add(body_payload_start)
                .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
            let payload_end = prefix_len
                .checked_add(body_payload_end)
                .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
            self.iovec_segments
                .try_reserve(3)
                .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
            Some((body_payload_end, payload_start, payload_end, payload_len))
        } else {
            None
        };
        self.visitor.begin_binary_with_payload(bit_len, retained)?;
        if let Some((body_end, start, end, len)) = scattered {
            if start > self.next_iovec_copied_start {
                self.iovec_segments.push(SelectedEtfIovecSegment::Copied {
                    start: self.next_iovec_copied_start,
                    len: start - self.next_iovec_copied_start,
                });
            }
            self.iovec_segments
                .push(SelectedEtfIovecSegment::Scattered {
                    start,
                    len,
                    source_index: self.next_iovec_scatter_index,
                });
            self.next_iovec_copied_start = end;
            self.next_iovec_scatter_index += 1;
            if self.iovec_hash {
                self.last_scattered_binary = Some((body_end, len));
            }
        }
        Ok(())
    }

    /// Whether a true scattered binary can retain bytes instead of copying them.
    #[doc(hidden)]
    #[must_use]
    pub const fn retains_iovec_binary_payload(&self) -> bool {
        self.iovec_layout && !self.iovec_hash
    }

    /// Admit a qualified whole-byte scatter prefix and optional trailing bits.
    ///
    /// The caller first qualifies the original source's actual scatter
    /// eligibility and exact prefix extent. The writer retains that prefix
    /// without reading or copying it, then copies at most one masked byte for
    /// the optional high-aligned trailing chunk. A partial source's shrunken
    /// prefix does not establish identity with its original full descriptor.
    /// Hashing and compression keep their ordinary required byte work.
    ///
    /// # Errors
    /// Rejects an ineligible mode, scalar overlap, malformed tail or extent,
    /// wire limit or storage refusal before withdrawing a source owner.
    #[doc(hidden)]
    pub fn push_iovec_binary_range(
        &mut self,
        range: &dreamvm_term::RetainedBinaryRange,
        trailing: Option<(u64, u8)>,
    ) -> Result<(), SelectedEtfEncodeFailure> {
        let prefix_bits = range.bit_len();
        let bytes =
            usize::try_from(prefix_bits / 8).map_err(|_| SelectedEtfEncodeFailure::WireLimit)?;
        let tail_width = trailing.map_or(0, |(_, width)| width);
        if !self.retains_iovec_binary_payload()
            || self.visitor.size_only
            || !prefix_bits.is_multiple_of(8)
            || range.bytes().len() != bytes
            || self.visitor.scalar.is_some()
            || trailing.is_some_and(|(_, width)| !(1..8).contains(&width))
        {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "retained iovec payload requires a qualified whole-byte prefix and bounded tail",
            )));
        }
        let bit_len = prefix_bits
            .checked_add(u64::from(tail_width))
            .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
        let tail_len = usize::from(trailing.is_some());
        let header_len = 5 + tail_len;
        // Admit all seats, including the only copied payload byte, before any
        // semantic progress or owner withdrawal. End validation stays shared.
        self.iovec_segments
            .try_reserve(3)
            .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
        self.visitor
            .chunks
            .try_reserve(4)
            .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
        self.visitor
            .scalar_bytes
            .try_reserve(header_len)
            .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
        let prefix_end = self
            .visitor
            .total_len
            .checked_add(header_len)
            .and_then(|n| n.checked_add(bytes))
            .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
        let body_end = prefix_end
            .checked_add(tail_len)
            .filter(|n| *n <= self.visitor.max_len)
            .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
        body_end
            .checked_add(1)
            .filter(|n| *n <= self.wire_limit)
            .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
        u32::try_from(
            bytes
                .checked_add(tail_len)
                .ok_or(SelectedEtfEncodeFailure::WireLimit)?,
        )
        .map_err(|_| SelectedEtfEncodeFailure::WireLimit)?;
        let tail = if let Some((bits, width)) = trailing {
            let bits = bits & (u64::MAX << (64 - width));
            let mut copied = Vec::new();
            copied
                .try_reserve_exact(1)
                .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
            copied.push(bits.to_be_bytes()[0]);
            Some((
                bits,
                width,
                EncodedEtfChunk::from(copied.into_boxed_slice()),
            ))
        } else {
            None
        };
        let chunk = EncodedEtfChunk::try_from_owner(SelectedEtfBinaryBytes(range.clone()))
            .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
        self.begin_binary_event(bit_len, true, true)?;
        let Some(SelectedEtfScalar::Binary {
            next_bit, payload, ..
        }) = self.visitor.scalar.as_mut()
        else {
            unreachable!("the retained binary header installed its scalar")
        };
        *next_bit = prefix_bits;
        *payload = SelectedEtfSegment::Size(bytes);
        self.visitor.total_len = prefix_end;
        self.visitor.chunks.push(chunk);
        if let Some((bits, width, chunk)) = tail {
            self.push(SelectedEtfEncodeEvent::BinaryChunk { bits, width })?;
            self.visitor.chunks.push(chunk);
        }
        self.push(SelectedEtfEncodeEvent::EndBinary)
    }

    /// Admit one already-bounded semantic traversal event.
    ///
    /// # Errors
    ///
    /// Returns a typed capacity, wire, identity, or malformed-stream failure
    /// before a complete output or MagicRef publication becomes visible.
    #[inline]
    pub fn push(&mut self, event: SelectedEtfEncodeEvent) -> Result<(), SelectedEtfEncodeFailure> {
        self.ensure_local_iovec_prefix()?;
        match event {
            SelectedEtfEncodeEvent::Small(value) => {
                self.complete_shape_value()?;
                self.visitor.small_integer(value).map_err(Into::into)
            }
            SelectedEtfEncodeEvent::Float(value) => {
                self.complete_shape_value()?;
                self.visitor.float(value).map_err(Into::into)
            }
            SelectedEtfEncodeEvent::Atom(atom) => {
                self.complete_shape_value()?;
                self.visitor.atom(atom).map_err(Into::into)
            }
            SelectedEtfEncodeEvent::Nil => {
                self.complete_shape_value()?;
                self.visitor.scalar_leaf(&[TAG_NIL_EXT]).map_err(Into::into)
            }
            SelectedEtfEncodeEvent::BeginTuple { arity } => {
                self.begin_shape_container(arity)?;
                self.visitor.begin_tuple(arity).map_err(Into::into)
            }
            SelectedEtfEncodeEvent::BeginStreamingList => {
                self.shape_frames
                    .try_reserve(1)
                    .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
                self.visitor.begin_streaming_list()?;
                self.shape_frames.push((None, 0));
                Ok(())
            }
            SelectedEtfEncodeEvent::EndStreamingList { length } => {
                let expected = usize::try_from(length)
                    .ok()
                    .and_then(|n| n.checked_add(1))
                    .ok_or(SelectedEtfEncodeFailure::Capacity)?;
                if self.shape_frames.last() != Some(&(None, expected)) {
                    return Err(SelectedEtfEncodeFailure::Etf(projection(
                        "streaming list has an invalid element or tail count",
                    )));
                }
                self.visitor.end_streaming_list(length)?;
                self.shape_frames.pop();
                self.complete_shape_value()
            }
            SelectedEtfEncodeEvent::End => {
                self.end_shape_container()?;
                self.visitor.end_frame().map_err(Into::into)
            }
            cold => self.push_cold_after_prefix(cold),
        }
    }

    #[cold]
    #[inline(never)]
    fn push_cold_after_prefix(
        &mut self,
        event: SelectedEtfEncodeEvent,
    ) -> Result<(), SelectedEtfEncodeFailure> {
        match &event {
            SelectedEtfEncodeEvent::Reference(_)
            | SelectedEtfEncodeEvent::MagicReference { .. }
            | SelectedEtfEncodeEvent::Port(_)
            | SelectedEtfEncodeEvent::Pid(_) => self.complete_shape_value()?,
            SelectedEtfEncodeEvent::BeginList { length } => self.begin_shape_container(
                length
                    .checked_add(1)
                    .ok_or(SelectedEtfEncodeFailure::Capacity)?,
            )?,
            SelectedEtfEncodeEvent::BeginMap { pair_count } => self.begin_shape_container(
                pair_count
                    .checked_mul(2)
                    .ok_or(SelectedEtfEncodeFailure::Capacity)?,
            )?,
            SelectedEtfEncodeEvent::BeginFun(header) => {
                self.begin_shape_container(header.env_len)?
            }
            SelectedEtfEncodeEvent::BeginNativeRecord { field_count, .. } => {
                self.begin_shape_container(*field_count)?
            }
            SelectedEtfEncodeEvent::EndBigInt
            | SelectedEtfEncodeEvent::EndBinary
            | SelectedEtfEncodeEvent::EndString => self.complete_shape_value()?,
            SelectedEtfEncodeEvent::BeginBigInt { .. }
            | SelectedEtfEncodeEvent::BigIntLimb(_)
            | SelectedEtfEncodeEvent::BeginBinary { .. }
            | SelectedEtfEncodeEvent::BinaryChunk { .. }
            | SelectedEtfEncodeEvent::BeginString { .. }
            | SelectedEtfEncodeEvent::StringChunk(_)
            | SelectedEtfEncodeEvent::NativeRecordField { .. }
            | SelectedEtfEncodeEvent::NativeRecordValue => {}
            SelectedEtfEncodeEvent::Small(_)
            | SelectedEtfEncodeEvent::Float(_)
            | SelectedEtfEncodeEvent::Atom(_)
            | SelectedEtfEncodeEvent::Nil
            | SelectedEtfEncodeEvent::BeginTuple { .. }
            | SelectedEtfEncodeEvent::BeginStreamingList
            | SelectedEtfEncodeEvent::EndStreamingList { .. }
            | SelectedEtfEncodeEvent::End => unreachable!(),
        }
        match event {
            SelectedEtfEncodeEvent::BeginBinary {
                bit_len,
                iovec_scatter,
            } => self.begin_binary_event(bit_len, iovec_scatter, false),
            SelectedEtfEncodeEvent::MagicReference { reference, payload } => {
                if self.visitor.size_only {
                    return self.visitor.reference(reference).map_err(Into::into);
                }
                self.deferred_magic
                    .try_reserve(1)
                    .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
                self.visitor.reference(reference.clone())?;
                self.deferred_magic
                    .push(SelectedEtfMagicSave { reference, payload });
                Ok(())
            }
            event => self.visitor.visit_selected(event).map_err(Into::into),
        }
    }

    /// Complete one size query without constructing an encoded body.
    ///
    /// # Errors
    ///
    /// Rejects an encoding stream, an incomplete semantic root, or a size
    /// that exceeds the host's unsigned width.
    pub fn finish_external_size(self) -> Result<usize, SelectedEtfEncodeFailure> {
        if !self.visitor.size_only {
            return Err(SelectedEtfEncodeFailure::BadOption(
                "external size requires a counting stream",
            ));
        }
        if self.root_values != 1 || !self.shape_frames.is_empty() {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "ETF semantic stream did not close exactly one root",
            )));
        }
        self.visitor.validate_complete()?;
        self.visitor
            .total_len
            .checked_add(1 + usize::from(self.options.local_domain.is_some()) * 5)
            .ok_or(SelectedEtfEncodeFailure::WireLimit)
    }

    /// Close the semantic stream and begin bounded version framing/compression.
    ///
    /// # Errors
    ///
    /// Returns a malformed-stream or capacity failure when the supplied
    /// events did not close exactly one semantic root.
    pub fn finish(mut self) -> Result<SelectedEtfEncodeFinishSession, SelectedEtfEncodeFailure> {
        self.finish_in_place()
    }

    /// Close the same semantic writer without consuming it on refusal or panic.
    ///
    /// All fallible terminal admission precedes the move into one finalizer.
    /// The completed stream cannot encode or finish another root.
    ///
    /// # Errors
    /// Returns malformed-stream, wire or allocation failure while preserving
    /// original source chunks and deferred publications in this stream.
    pub fn finish_in_place(
        &mut self,
    ) -> Result<SelectedEtfEncodeFinishSession, SelectedEtfEncodeFailure> {
        if self.visitor.size_only {
            return Err(SelectedEtfEncodeFailure::BadOption(
                "counting stream has no encoded body",
            ));
        }
        if self.root_values != 1 || !self.shape_frames.is_empty() {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "ETF semantic stream did not close exactly one root",
            )));
        }
        // `external.c::store_in_vec` flushes one copied run before each
        // scattered payload and again at the end. Only the final iov segment
        // can change the final partial block of OTP's local iovec hash.
        let last_iov_segment_len = match self.last_scattered_binary {
            Some((end, payload_len)) => {
                let copied_tail = self.visitor.total_len.checked_sub(end).ok_or_else(|| {
                    SelectedEtfEncodeFailure::Etf(projection(
                        "scattered binary ended outside its ETF payload",
                    ))
                })?;
                Some(if copied_tail == 0 {
                    payload_len
                } else {
                    copied_tail
                })
            }
            None => None,
        };
        let mut tail = None;
        if !self.iovec_segments.is_empty() {
            let prefix_len = 1 + usize::from(self.options.local_domain.is_some()) * 5;
            let complete_len = prefix_len
                .checked_add(self.visitor.total_len)
                .ok_or(SelectedEtfEncodeFailure::WireLimit)?;
            if complete_len > self.next_iovec_copied_start {
                // Each scattered event reserves its own pair plus this final
                // copied run before publishing any segment metadata.
                self.iovec_segments
                    .try_reserve(1)
                    .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
                tail = Some(SelectedEtfIovecSegment::Copied {
                    start: self.next_iovec_copied_start,
                    len: complete_len - self.next_iovec_copied_start,
                });
            }
        }
        self.visitor.validate_complete()?;
        let state = if self.visitor.single_buffer
            && self.visitor.contiguous_prefix_written
            && self.visitor.chunks.is_empty()
        {
            let body = std::mem::take(&mut self.visitor.scalar_bytes);
            if let Some(domain) = self.options.local_domain.as_ref() {
                SelectedEtfEncodeFinishState::LocalHash {
                    hash: crate::SelectedBlockHash::new(
                        domain.local_ext_seed(),
                        body.len().saturating_sub(5),
                    ),
                    body,
                    offset: 5,
                }
            } else if self.options.has_contiguous_output() {
                SelectedEtfEncodeFinishState::Ready(SelectedEtfEncodedBytes::Buffer(body))
            } else {
                SelectedEtfEncodeFinishState::Finalize { body }
            }
        } else {
            let mut body = Vec::new();
            if !self.visitor.contiguous_prefix_written {
                if self.options.local_domain.is_some() {
                    body.try_reserve_exact(5)
                        .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
                    body.extend_from_slice(&[TAG_LOCAL_EXT, 0, 0, 0, 0]);
                } else if self.options.has_contiguous_output() {
                    body.try_reserve_exact(1)
                        .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
                    body.push(VERSION_BYTE);
                }
            }
            let direct_iovec =
                self.retains_iovec_binary_payload() && !self.iovec_segments.is_empty();
            if direct_iovec {
                // Admit both a possible scalar flush and the version prefix before
                // publishing the final copied segment. A refused finish can retry
                // without duplicating that segment or displacing a source owner.
                self.visitor
                    .chunks
                    .try_reserve(2)
                    .map_err(|_| SelectedEtfEncodeFailure::Capacity)?;
            }
            self.visitor.flush_scalar_bytes()?;
            let mut chunks = std::mem::take(&mut self.visitor.chunks);
            if direct_iovec {
                chunks.insert(0, EncodedEtfChunk::from(body.into_boxed_slice()));
                SelectedEtfEncodeFinishState::Ready(SelectedEtfEncodedBytes::Chunks(chunks))
            } else {
                SelectedEtfEncodeFinishState::Flatten {
                    chunks,
                    chunk_index: 0,
                    chunk_offset: 0,
                    body,
                }
            }
        };
        if let Some(tail) = tail {
            self.iovec_segments.push(tail);
        }
        self.root_values = 2;
        Ok(SelectedEtfEncodeFinishSession {
            state,
            last_iov_segment_len,
            iovec_segments: std::mem::take(&mut self.iovec_segments),
            options: std::mem::replace(&mut self.options, SelectedEtfEncodeOptions::otp_default()),
            deferred_magic: std::mem::take(&mut self.deferred_magic),
            retained_chunks: Vec::new(),
            retired_compressor: None,
            wire_limit: self.wire_limit,
        })
    }
}

enum SelectedEtfEncodeFinishState {
    Flatten {
        chunks: Vec<EncodedEtfChunk>,
        chunk_index: usize,
        chunk_offset: usize,
        body: Vec<u8>,
    },
    LocalHash {
        body: Vec<u8>,
        offset: usize,
        hash: crate::SelectedBlockHash,
    },
    Finalize {
        body: Vec<u8>,
    },
    Ready(SelectedEtfEncodedBytes),
    Complete,
    Compress {
        body: Vec<u8>,
        input_offset: usize,
        compressor: Compress,
        compressed: Vec<u8>,
    },
}

/// Bounded final version framing and compression session.
#[doc(hidden)]
pub struct SelectedEtfEncodeFinishSession {
    state: SelectedEtfEncodeFinishState,
    last_iov_segment_len: Option<usize>,
    iovec_segments: Vec<SelectedEtfIovecSegment>,
    options: SelectedEtfEncodeOptions,
    deferred_magic: Vec<SelectedEtfMagicSave>,
    wire_limit: usize,
    // Original generic retained byte owners have arbitrary Drop. Copied byte
    // boxes are cleared as their host copy finishes, keeping only those owners
    // and the original table capacity until the enclosing post-lease retirement.
    retained_chunks: Vec<EncodedEtfChunk>,
    retired_compressor: Option<Compress>,
}

/// Unit consumed by the next selected finalization slice.
///
/// Copies are host-only bookkeeping. Local hashes consume input bytes;
/// compression consumes produced output bytes, following OTP's output limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SelectedEtfEncodeFinishWork {
    /// Copy existing owned chunks or finish zero-work framing.
    Copy,
    /// Hash original body bytes for the local wrapper.
    LocalHash,
    /// Produce bounded compressed output from the original body.
    Compression,
}

/// One bounded selected encode-finalization outcome.
#[doc(hidden)]
pub enum SelectedEtfEncodeFinishProgress {
    /// More pure host work remains.
    Pending {
        /// Exact continuation.
        session: SelectedEtfEncodeFinishSession,
        /// Bytes processed in the phase observed before this slice.
        work_charged: usize,
    },
    /// Complete versioned bytes and deferred publications.
    Ready {
        /// Complete terminal.
        encoded: SelectedEtfEncodedTerm,
        /// Bytes processed in the phase observed before this slice.
        work_charged: usize,
    },
    /// Terminal failure before any recovery publication.
    Failed {
        /// Typed failure.
        error: SelectedEtfEncodeFailure,
        /// Bytes processed in the phase observed before this slice.
        work_charged: usize,
    },
}

/// Completed wire storage handed to the runtime without another byte copy.
#[doc(hidden)]
pub enum SelectedEtfEncodedBytes {
    /// One contiguous version-prefixed buffer.
    Buffer(Vec<u8>),
    /// Framed chunks for local or compressed output.
    Chunks(Vec<EncodedEtfChunk>),
}

impl SelectedEtfEncodedBytes {
    fn into_chunks(self) -> Vec<EncodedEtfChunk> {
        match self {
            Self::Buffer(bytes) => vec![EncodedEtfChunk::from(bytes.into_boxed_slice())],
            Self::Chunks(chunks) => chunks,
        }
    }
}

struct SelectedEtfBinaryBytes(dreamvm_term::RetainedBinaryRange);

impl AsRef<[u8]> for SelectedEtfBinaryBytes {
    fn as_ref(&self) -> &[u8] {
        self.0.bytes()
    }
}

/// Complete versioned ETF bytes plus unexecuted MagicRef publications.
#[doc(hidden)]
pub struct SelectedEtfEncodedTerm {
    bytes: SelectedEtfEncodedBytes,
    deferred_magic: SelectedEtfMagicSaveCursor,
    iovec_segments: Vec<SelectedEtfIovecSegment>,
}

impl SelectedEtfEncodedTerm {
    /// Exact versioned output width.
    #[must_use]
    pub fn wire_len(&self) -> usize {
        match &self.bytes {
            SelectedEtfEncodedBytes::Buffer(bytes) => bytes.len(),
            SelectedEtfEncodedBytes::Chunks(chunks) => chunks.iter().map(|chunk| chunk.len()).sum(),
        }
    }

    /// Consume the terminal into versioned chunks and its publication cursor.
    pub fn into_parts(self) -> (Vec<EncodedEtfChunk>, SelectedEtfMagicSaveCursor) {
        (self.bytes.into_chunks(), self.deferred_magic)
    }

    /// Move completed storage, deferred saves and iovec geometry to the runtime.
    /// A contiguous buffer can be admitted without flattening its bytes again.
    pub fn into_buffered_iovec_parts(
        self,
    ) -> (
        SelectedEtfEncodedBytes,
        SelectedEtfMagicSaveCursor,
        Vec<SelectedEtfIovecSegment>,
    ) {
        (self.bytes, self.deferred_magic, self.iovec_segments)
    }
}

impl SelectedEtfEncodeFinishSession {
    /// Keep consumed iovec chunks in this completed owner's retirement custody.
    ///
    /// The runtime has copied only the declared copied runs. Original generic
    /// byte owners and retained ranges remain here until post-lease retirement.
    ///
    /// # Errors
    /// Leaves the original chunks unchanged unless this is completed direct output.
    #[doc(hidden)]
    pub fn retain_completed_iovec_chunks(
        &mut self,
        chunks: &mut Vec<EncodedEtfChunk>,
    ) -> Result<(), SelectedEtfEncodeFailure> {
        if !matches!(self.state, SelectedEtfEncodeFinishState::Complete) {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "iovec source retirement requires completed output",
            )));
        }
        if chunks
            .iter_mut()
            .all(|chunk| chunk.owned_bytes_mut().is_some())
        {
            // Framed local output contains plain copied bytes. The host arena
            // now owns those bytes, so retain no duplicate complete body.
            chunks.clear();
            return Ok(());
        }
        if !self.retained_chunks.is_empty() {
            return Err(SelectedEtfEncodeFailure::Etf(projection(
                "direct iovec source cohort was already retained",
            )));
        }
        for chunk in chunks.iter_mut() {
            if chunk.owned_bytes_mut().is_some() {
                *chunk = EncodedEtfChunk::from(Box::<[u8]>::default());
            }
        }
        self.retained_chunks = std::mem::take(chunks);
        Ok(())
    }

    /// Observe the next work unit without advancing the owned session.
    #[must_use]
    pub const fn work_kind(&self) -> SelectedEtfEncodeFinishWork {
        match self.state {
            SelectedEtfEncodeFinishState::LocalHash { .. } => {
                SelectedEtfEncodeFinishWork::LocalHash
            }
            SelectedEtfEncodeFinishState::Compress { .. } => {
                SelectedEtfEncodeFinishWork::Compression
            }
            _ => SelectedEtfEncodeFinishWork::Copy,
        }
    }

    /// Remaining output before compression must fall back to its original body.
    #[must_use]
    pub fn compression_output_remaining(&self) -> usize {
        match &self.state {
            SelectedEtfEncodeFinishState::Compress {
                body, compressed, ..
            } => body
                .len()
                .saturating_sub(5)
                .saturating_sub(compressed.len()),
            _ => 0,
        }
    }

    fn ready_bytes(
        &mut self,
        bytes: SelectedEtfEncodedBytes,
        work: usize,
    ) -> Result<(Option<SelectedEtfEncodedTerm>, usize), (SelectedEtfEncodeFailure, usize)> {
        // Retain output before checking its terminal limit. Failure and unwind
        // leave the original owning session available for post-lease retirement.
        let previous =
            std::mem::replace(&mut self.state, SelectedEtfEncodeFinishState::Ready(bytes));
        if let SelectedEtfEncodeFinishState::Compress { compressor, .. } = previous {
            self.retired_compressor = Some(compressor);
        }
        self.admit_ready(work)
    }

    fn admit_ready(
        &mut self,
        work: usize,
    ) -> Result<(Option<SelectedEtfEncodedTerm>, usize), (SelectedEtfEncodeFailure, usize)> {
        let SelectedEtfEncodeFinishState::Ready(bytes) = &self.state else {
            unreachable!()
        };
        let wire_len = match bytes {
            SelectedEtfEncodedBytes::Buffer(bytes) => Some(bytes.len()),
            SelectedEtfEncodedBytes::Chunks(chunks) => chunks
                .iter()
                .try_fold(0usize, |total, chunk| total.checked_add(chunk.len())),
        };
        if wire_len.is_none_or(|len| len > self.wire_limit) {
            return Err((SelectedEtfEncodeFailure::WireLimit, work));
        }
        let SelectedEtfEncodeFinishState::Ready(bytes) =
            std::mem::replace(&mut self.state, SelectedEtfEncodeFinishState::Complete)
        else {
            unreachable!()
        };
        Ok((
            Some(SelectedEtfEncodedTerm {
                bytes,
                deferred_magic: SelectedEtfMagicSaveCursor {
                    pending: std::mem::take(&mut self.deferred_magic).into(),
                },
                iovec_segments: std::mem::take(&mut self.iovec_segments),
            }),
            work,
        ))
    }

    /// Advance one phase, consuming at most `byte_budget` units of its work.
    ///
    /// This ownership wrapper delegates to the same borrowed engine used by
    /// resident callers. A pending slice retains its exact original session.
    #[must_use]
    pub fn resume(mut self, byte_budget: usize) -> SelectedEtfEncodeFinishProgress {
        match self.resume_in_place(byte_budget) {
            Ok((None, work_charged)) => SelectedEtfEncodeFinishProgress::Pending {
                session: self,
                work_charged,
            },
            Ok((Some(encoded), work_charged)) => SelectedEtfEncodeFinishProgress::Ready {
                encoded,
                work_charged,
            },
            Err((error, work_charged)) => SelectedEtfEncodeFinishProgress::Failed {
                error,
                work_charged,
            },
        }
    }

    /// Advance one phase while keeping this original owner on failure or panic.
    ///
    /// `None` retains progress; `Some` transfers completed output exactly once.
    /// Work is copied input bytes, hashed input bytes, or produced compressed
    /// output bytes according to `work_kind` before the call. A phase boundary
    /// returns before consuming any work from the next phase. Copying and zero
    /// work framing imply no semantic reduction debit.
    ///
    /// # Errors
    /// Returns the typed failure and completed phase work. The same session
    /// retains its original body, compressor and any pending output.
    pub fn resume_in_place(
        &mut self,
        byte_budget: usize,
    ) -> Result<(Option<SelectedEtfEncodedTerm>, usize), (SelectedEtfEncodeFailure, usize)> {
        let mut work = 0;
        match &mut self.state {
            SelectedEtfEncodeFinishState::Flatten {
                chunks,
                chunk_index,
                chunk_offset,
                body,
            } => {
                while work < byte_budget && *chunk_index < chunks.len() {
                    let chunk = chunks[*chunk_index].as_ref();
                    let take = (chunk.len() - *chunk_offset).min(byte_budget - work);
                    body.try_reserve(take)
                        .map_err(|_| (SelectedEtfEncodeFailure::Capacity, work))?;
                    body.extend_from_slice(&chunk[*chunk_offset..*chunk_offset + take]);
                    *chunk_offset += take;
                    work += take;
                    if *chunk_offset == chunk.len() {
                        // Copied storage has only a plain byte-buffer Drop.
                        // Generic retained owners stay in this original table.
                        if chunks[*chunk_index].owned_bytes_mut().is_some() {
                            chunks[*chunk_index] = EncodedEtfChunk::from(Box::<[u8]>::default());
                        }
                        *chunk_index += 1;
                        *chunk_offset = 0;
                    }
                }
                if *chunk_index == chunks.len() {
                    self.retained_chunks = std::mem::take(chunks);
                    self.state = if let Some(domain) = self.options.local_domain.as_ref() {
                        SelectedEtfEncodeFinishState::LocalHash {
                            hash: crate::SelectedBlockHash::new(
                                domain.local_ext_seed(),
                                body.len().saturating_sub(5),
                            ),
                            body: std::mem::take(body),
                            offset: 5,
                        }
                    } else {
                        SelectedEtfEncodeFinishState::Finalize {
                            body: std::mem::take(body),
                        }
                    };
                }
                Ok((None, work))
            }
            SelectedEtfEncodeFinishState::LocalHash { body, offset, hash } => {
                let take = (body.len() - *offset).min(byte_budget);
                hash.push(&body[*offset..*offset + take]);
                *offset += take;
                work = take;
                if *offset == body.len() {
                    let result = std::mem::replace(hash, crate::SelectedBlockHash::new(0, 0))
                        .finish_with_last_iov_segment_len(self.last_iov_segment_len)
                        .ok_or((SelectedEtfEncodeFailure::Compression, work))?;
                    body[1..5].copy_from_slice(&result.to_be_bytes());
                    self.state = SelectedEtfEncodeFinishState::Finalize {
                        body: std::mem::take(body),
                    };
                }
                Ok((None, work))
            }
            SelectedEtfEncodeFinishState::Finalize { body } => {
                match self.options.compression {
                    SelectedEtfCompression::Disabled | SelectedEtfCompression::Level(0) => {
                        let bytes = if self.options.has_contiguous_output() {
                            SelectedEtfEncodedBytes::Buffer(std::mem::take(body))
                        } else {
                            SelectedEtfEncodedBytes::Chunks(vec![
                                EncodedEtfChunk::from(Box::<[u8]>::from([VERSION_BYTE])),
                                EncodedEtfChunk::from(std::mem::take(body).into_boxed_slice()),
                            ])
                        };
                        self.ready_bytes(bytes, 0)
                    }
                    SelectedEtfCompression::Level(_) if body.len() < 5 => {
                        let bytes = SelectedEtfEncodedBytes::Chunks(vec![
                            EncodedEtfChunk::from(Box::<[u8]>::from([VERSION_BYTE])),
                            EncodedEtfChunk::from(std::mem::take(body).into_boxed_slice()),
                        ]);
                        self.ready_bytes(bytes, 0)
                    }
                    SelectedEtfCompression::Level(level) => {
                        // Construct fallible host authority while the original
                        // body is still in its existing state.
                        let compressor = Compress::new(Compression::new(u32::from(level)), true);
                        self.state = SelectedEtfEncodeFinishState::Compress {
                            body: std::mem::take(body),
                            input_offset: 0,
                            compressor,
                            compressed: Vec::new(),
                        };
                        Ok((None, 0))
                    }
                }
            }
            SelectedEtfEncodeFinishState::Compress {
                body,
                input_offset,
                compressor,
                compressed,
            } => {
                // OTP reserves real_size bytes, with a six-byte compressed
                // header. Never spend another slice after that output fills.
                let left = body
                    .len()
                    .saturating_sub(5)
                    .saturating_sub(compressed.len());
                let output_len = left.min(byte_budget);
                let start = compressed.len();
                compressed
                    .try_reserve(output_len)
                    .map_err(|_| (SelectedEtfEncodeFailure::Capacity, 0))?;
                compressed.resize(start + output_len, 0);
                let before_in = compressor.total_in();
                let before_out = compressor.total_out();
                let result = compressor.compress(
                    &body[*input_offset..],
                    &mut compressed[start..],
                    FlushCompress::Finish,
                );
                let consumed = usize::try_from(compressor.total_in() - before_in)
                    .map_err(|_| (SelectedEtfEncodeFailure::Compression, 0))?;
                work = usize::try_from(compressor.total_out() - before_out)
                    .map_err(|_| (SelectedEtfEncodeFailure::Compression, 0))?;
                compressed.truncate(start + work);
                *input_offset += consumed;
                let complete = matches!(result, Ok(Status::StreamEnd));
                if !complete && result.is_ok() && compressed.len() < body.len().saturating_sub(5) {
                    return Ok((None, work));
                }
                let bytes = if complete {
                    let uncompressed_len = u32::try_from(body.len())
                        .map_err(|_| (SelectedEtfEncodeFailure::WireLimit, work))?;
                    let mut header = Vec::new();
                    header
                        .try_reserve_exact(6)
                        .map_err(|_| (SelectedEtfEncodeFailure::Capacity, work))?;
                    header.extend_from_slice(&[VERSION_BYTE, TAG_COMPRESSED]);
                    header.extend_from_slice(&uncompressed_len.to_be_bytes());
                    SelectedEtfEncodedBytes::Chunks(vec![
                        EncodedEtfChunk::from(header.into_boxed_slice()),
                        EncodedEtfChunk::from(std::mem::take(compressed).into_boxed_slice()),
                    ])
                } else {
                    // zlib errors and output growth keep the original body.
                    SelectedEtfEncodedBytes::Chunks(vec![
                        EncodedEtfChunk::from(Box::<[u8]>::from([VERSION_BYTE])),
                        EncodedEtfChunk::from(std::mem::take(body).into_boxed_slice()),
                    ])
                };
                self.ready_bytes(bytes, work)
            }
            SelectedEtfEncodeFinishState::Ready(_) => self.admit_ready(0),
            SelectedEtfEncodeFinishState::Complete => Err((
                SelectedEtfEncodeFailure::BadOption("encoded output already transferred"),
                0,
            )),
        }
    }
}

/// One complete version-free ETF body plus its exact source owner.
#[doc(hidden)]
pub struct SelectedOwnedEtfTerm {
    source: OwnedTerm,
    chunks: Vec<EncodedEtfChunk>,
    deferred_magic: Vec<DeferredMagicReferenceSave>,
}

impl SelectedOwnedEtfTerm {
    /// Borrow completed version-free segments while retaining their source
    /// and deferred MagicRef publications through destination admission.
    #[must_use]
    pub fn chunks(&self) -> &[EncodedEtfChunk] {
        &self.chunks
    }

    /// Number of already bounded version-free wire segments.
    #[must_use]
    pub fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    /// Exact version-free ETF body length admitted before any segment was
    /// allocated.
    #[must_use]
    pub fn wire_len(&self) -> usize {
        self.chunks.iter().map(|chunk| chunk.len()).sum()
    }

    /// Consume the terminal into the exact source, retained wire chunks, and
    /// still-unpublished MagicRef recovery hooks.
    pub fn into_parts(
        self,
    ) -> (
        OwnedTerm,
        Vec<EncodedEtfChunk>,
        Vec<DeferredMagicReferenceSave>,
    ) {
        (self.source, self.chunks, self.deferred_magic)
    }
}

/// Source-retaining work-bounded selected DREAM-to-ETF conversion.
#[doc(hidden)]
pub struct SelectedOwnedEtfEncodeSession {
    cursor: OwnedTermVisitCursor,
    visitor: SelectedEtfChunkVisitor,
}

/// One bounded selected ETF encode continuation outcome.
#[doc(hidden)]
pub enum SelectedOwnedEtfEncodeProgress {
    /// The exact source remains in this continuation.
    Pending {
        /// Retained conversion.
        session: SelectedOwnedEtfEncodeSession,
        /// Exact semantic work charged in this slice.
        work_charged: usize,
    },
    /// The current source task is unchanged until host-only cursor storage grows.
    NeedCapacity {
        /// Retained conversion.
        session: SelectedOwnedEtfEncodeSession,
        /// Exact semantic work charged before the capacity boundary.
        work_charged: usize,
        /// Required total cursor work capacity.
        required: usize,
    },
    /// The exact source and one complete segmented ETF body are ready.
    Ready {
        /// Source-retaining encoded body.
        encoded: SelectedOwnedEtfTerm,
        /// Exact semantic work charged in the final slice.
        work_charged: usize,
    },
    /// Conversion failed before publication and returned the exact source.
    Failed {
        /// Exact caller-supplied source.
        source: OwnedTerm,
        /// Typed ETF rejection.
        error: EtfError,
        /// Exact semantic work charged in the failing slice.
        work_charged: usize,
    },
}

impl SelectedOwnedEtfEncodeSession {
    /// Retain one exact source without projecting or allocating it.
    #[must_use]
    pub fn new(source: OwnedTerm) -> Self {
        Self::new_with_wire_limit(source, u32::MAX as usize)
    }

    /// Retain one exact source and reject the first segment which would exceed
    /// `max_wire_len` before allocating that segment.
    #[must_use]
    pub fn new_with_wire_limit(source: OwnedTerm, max_wire_len: usize) -> Self {
        Self {
            cursor: OwnedTermVisitCursor::new_with_deferred_magic(source),
            visitor: SelectedEtfChunkVisitor::new(max_wire_len),
        }
    }

    /// Grow host-only cursor storage between semantic leases.
    ///
    /// # Errors
    ///
    /// Returns [`OwnedTermVisitCursorCapacityRejection`] when the cursor cannot
    /// reserve `required` work entries. The session retains the exact source
    /// and remains available to the caller.
    pub fn reserve_work_capacity(
        &mut self,
        required: usize,
    ) -> Result<(), OwnedTermVisitCursorCapacityRejection> {
        self.cursor.reserve_work_capacity(required)
    }

    /// Recover the exact retained source before publication.
    pub fn into_source(self) -> OwnedTerm {
        self.cursor.into_source()
    }

    /// Advance at most `work_budget` scalar chunks, container edges, or flags.
    #[must_use]
    pub fn resume(mut self, work_budget: usize) -> SelectedOwnedEtfEncodeProgress {
        match self.cursor.resume(&mut self.visitor, work_budget) {
            Ok(OwnedTermVisitCursorProgress::Pending { work_charged }) => {
                SelectedOwnedEtfEncodeProgress::Pending {
                    session: self,
                    work_charged,
                }
            }
            Ok(OwnedTermVisitCursorProgress::NeedCapacity {
                work_charged,
                required,
            }) => SelectedOwnedEtfEncodeProgress::NeedCapacity {
                session: self,
                work_charged,
                required,
            },
            Ok(OwnedTermVisitCursorProgress::Ready { work_charged }) => {
                match self.visitor.finish() {
                    Ok(chunks) => {
                        let (source, deferred_magic) = self.cursor.into_source_and_deferred_magic();
                        SelectedOwnedEtfEncodeProgress::Ready {
                            encoded: SelectedOwnedEtfTerm {
                                source,
                                chunks,
                                deferred_magic,
                            },
                            work_charged,
                        }
                    }
                    Err(error) => SelectedOwnedEtfEncodeProgress::Failed {
                        source: self.cursor.into_source(),
                        error,
                        work_charged,
                    },
                }
            }
            Err(failure) => {
                let error = match failure.rejection {
                    OwnedTermVisitCursorRejection::Visitor(error) => error,
                    OwnedTermVisitCursorRejection::Resource => EtfError::UnsupportedTermShape {
                        reason: "DREAM Resource terms are not ETF-serialisable",
                    },
                    OwnedTermVisitCursorRejection::PrivateTerm => EtfError::UnsupportedTermShape {
                        reason: "private VM term cannot be encoded in ETF",
                    },
                    OwnedTermVisitCursorRejection::MagicReferenceSave(error) => {
                        EtfError::MagicReferenceSave(error)
                    }
                    OwnedTermVisitCursorRejection::Storage => EtfError::OwnedTermProjection {
                        reason: "bounded semantic cursor storage allocation rejected",
                    },
                    OwnedTermVisitCursorRejection::Projection => EtfError::OwnedTermProjection {
                        reason: "sealed owned graph projection rejected",
                    },
                    OwnedTermVisitCursorRejection::EmptyWorkBudget => {
                        EtfError::OwnedTermProjection {
                            reason: "bounded ETF encode requires a positive work budget",
                        }
                    }
                    OwnedTermVisitCursorRejection::Terminal => EtfError::OwnedTermProjection {
                        reason: "completed bounded ETF encode was resumed",
                    },
                };
                SelectedOwnedEtfEncodeProgress::Failed {
                    source: self.cursor.into_source(),
                    error,
                    work_charged: failure.work_charged,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EncodedEtfChunk, TAG_BINARY_EXT};
    use dreamvm_term::{FragmentBigIntSign, OwnedTerm, OwnedTermBoundedVisitEvent};
    use erly_etf::{BigInt, Sign, Term};
    use erly_symbols::Atom;

    use super::{
        OwnedTermBoundedVisitor, SelectedEtfChunkVisitor, SelectedEtfCompression,
        SelectedEtfEncodeEvent, SelectedEtfEncodeFinishProgress, SelectedEtfEncodeOptions,
        SelectedEtfEncodeStream, SelectedEtfIovecSegment, SelectedEtfMinorVersion,
        SelectedOwnedEtfEncodeProgress, SelectedOwnedEtfEncodeSession, TAG_ATOM_EXT,
        TAG_COMPRESSED, TAG_FLOAT_EXT, TAG_LARGE_BIG_EXT, TAG_LIST_EXT, TAG_LOCAL_EXT, TAG_NIL_EXT,
        TAG_SMALL_BIG_EXT, TAG_SMALL_INTEGER_EXT, TAG_STRING_EXT, VERSION_BYTE,
    };

    #[test]
    fn streaming_lists_patch_nested_improper_values_after_header_refusal() {
        use super::{REFUSE_STREAMING_LIST_HEADER, SelectedEtfEncodeFailure};
        use SelectedEtfEncodeEvent as Event;

        let mut stream =
            SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        stream.push(Event::BeginTuple { arity: 2 }).unwrap();
        stream.push(Event::Small(42)).unwrap();
        let original_scalar = stream.visitor.scalar_bytes.clone();
        let original_len = stream.visitor.total_len;
        REFUSE_STREAMING_LIST_HEADER.with(|refuse| refuse.set(true));
        assert!(matches!(
            stream.push(Event::BeginStreamingList),
            Err(SelectedEtfEncodeFailure::Capacity)
        ));
        assert_eq!(stream.visitor.scalar_bytes, original_scalar);
        assert_eq!(stream.visitor.total_len, original_len);
        assert_eq!(stream.shape_frames, vec![(Some(2), 1)]);

        let bytes = finish_selected(
            stream,
            vec![
                Event::BeginStreamingList,
                Event::BeginStreamingList,
                Event::Small(256),
                Event::Small(7),
                Event::EndStreamingList { length: 1 },
                Event::Atom(Atom::known("tail")),
                Event::EndStreamingList { length: 1 },
                Event::End,
            ],
        );
        let expected = Term::Tuple(vec![
            Term::SmallInteger(42),
            Term::List {
                elements: vec![Term::List {
                    elements: vec![Term::Integer(256)],
                    tail: Box::new(Term::SmallInteger(7)),
                }],
                tail: Box::new(Term::Atom(Atom::known("tail"))),
            },
        ]);
        assert_eq!(bytes, erly_etf::encode_with_prefix(&expected));
    }

    #[test]
    fn streaming_list_rejects_wrong_count_and_missing_tail() {
        use SelectedEtfEncodeEvent as Event;
        for (children, length) in [(1, 1), (2, 2), (3, 1)] {
            let mut stream =
                SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
            stream.push(Event::BeginStreamingList).unwrap();
            for _ in 0..children {
                stream.push(Event::Small(1)).unwrap();
            }
            assert!(stream.push(Event::EndStreamingList { length }).is_err());
            assert!(stream.finish_in_place().is_err());
        }
    }

    #[test]
    fn retained_iovec_scatter_finishes_without_copying_its_payload() {
        let range =
            dreamvm_term::RetainedBinaryRange::try_from_driver_copied_bytes(vec![0x5a; 1 << 20])
                .unwrap();
        let mut stream =
            SelectedEtfEncodeStream::new_iovec(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        stream.push_iovec_binary_range(&range, None).unwrap();
        assert_eq!(stream.visitor.chunks.len(), 2);
        assert_eq!(stream.visitor.chunks[0].owned_bytes_mut().unwrap().len(), 5);
        assert!(stream.visitor.chunks[1].owned_bytes_mut().is_none());
        assert!(stream.visitor.scalar.is_none());
        let mut finish = stream.finish_in_place().unwrap();
        let (output, work) = finish.resume_in_place(1).unwrap();
        assert_eq!(
            work, 0,
            "ordinary scatter does not enter the flatten engine"
        );
        let output = output.unwrap();
        assert_eq!(output.wire_len(), (1 << 20) + 6);
        let (mut chunks, _) = output.into_parts();
        let expected = erly_etf::encode_with_prefix(&Term::Binary(vec![0x5a; 1 << 20]));
        assert_eq!(
            chunks
                .iter()
                .flat_map(|chunk| chunk.as_ref().iter().copied())
                .collect::<Vec<_>>(),
            expected
        );
        finish.retain_completed_iovec_chunks(&mut chunks).unwrap();
        assert!(chunks.is_empty());
        assert_eq!(finish.retained_chunks.len(), 3);
    }

    #[test]
    fn retained_iovec_partial_prefix_copies_only_one_masked_tail_byte() {
        let range = dreamvm_term::RetainedBinaryRange::try_from_driver_copied_bytes(vec![0x5a; 65])
            .unwrap();
        let original = range.bytes().as_ptr();
        let mut stream =
            SelectedEtfEncodeStream::new_iovec(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        stream
            .push_iovec_binary_range(&range, Some((u64::MAX, 3)))
            .unwrap();
        assert_eq!(stream.visitor.chunks.len(), 3);
        assert_eq!(stream.visitor.chunks[1].as_ref().as_ptr(), original);
        assert!(stream.visitor.chunks[1].owned_bytes_mut().is_none());
        assert_eq!(stream.visitor.chunks[2].owned_bytes_mut().unwrap(), &[0xe0]);
        let mut finish = stream.finish_in_place().unwrap();
        let (output, work) = finish.resume_in_place(1).unwrap();
        assert_eq!(work, 0);
        let (bytes, _, segments) = output.unwrap().into_buffered_iovec_parts();
        assert_eq!(
            segments,
            vec![
                SelectedEtfIovecSegment::Copied { start: 0, len: 7 },
                SelectedEtfIovecSegment::Scattered {
                    start: 7,
                    len: 65,
                    source_index: 0
                },
                SelectedEtfIovecSegment::Copied { start: 72, len: 1 },
            ]
        );
        let mut expected = vec![0x5a; 65];
        expected.push(0xe0);
        let expected = erly_etf::encode_with_prefix(&Term::BitBinary(
            erly_etf::BitBinary::new(expected, 3).unwrap(),
        ));
        let chunks = bytes.into_chunks();
        let actual = chunks
            .iter()
            .flat_map(|chunk| chunk.as_ref().iter().copied())
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn retained_iovec_partial_tail_validation_precedes_writer_progress() {
        let range = dreamvm_term::RetainedBinaryRange::try_from_driver_copied_bytes(vec![0x5a; 65])
            .unwrap();
        for width in [0, 8, 64, 255] {
            let mut stream = SelectedEtfEncodeStream::new_iovec(
                SelectedEtfEncodeOptions::otp_default(),
                usize::MAX,
            );
            assert!(
                stream
                    .push_iovec_binary_range(&range, Some((u64::MAX, width)))
                    .is_err()
            );
            assert!(stream.visitor.chunks.is_empty());
            assert!(stream.visitor.scalar.is_none());
            assert_eq!(stream.visitor.total_len, 0);
            assert!(stream.iovec_segments.is_empty());
        }
        let mut stream =
            SelectedEtfEncodeStream::new_iovec(SelectedEtfEncodeOptions::otp_default(), 71);
        assert!(
            stream
                .push_iovec_binary_range(&range, Some((u64::MAX, 3)))
                .is_err()
        );
        assert!(stream.visitor.chunks.is_empty());
        assert!(stream.visitor.scalar.is_none());
    }

    #[test]
    fn retained_iovec_scatter_keeps_generic_source_retirement_in_original_session() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        let drops = Arc::new(AtomicUsize::new(0));
        let probe = RetainedDropProbe {
            bytes: vec![TAG_SMALL_INTEGER_EXT, 17],
            drops: Arc::clone(&drops),
            panic_read: Arc::new(AtomicBool::new(false)),
        };
        let range =
            dreamvm_term::RetainedBinaryRange::try_from_driver_copied_bytes(vec![0x5a; 4096])
                .unwrap();
        let mut stream =
            SelectedEtfEncodeStream::new_iovec(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        stream
            .push(SelectedEtfEncodeEvent::BeginTuple { arity: 2 })
            .unwrap();
        stream
            .push_preencoded_owned_body(vec![
                EncodedEtfChunk::try_from_owner(probe)
                    .unwrap_or_else(|_| panic!("probe owner admission")),
            ])
            .unwrap();
        stream.push_iovec_binary_range(&range, None).unwrap();
        stream.push(SelectedEtfEncodeEvent::End).unwrap();
        let mut finish = stream.finish_in_place().unwrap();
        let (output, _) = finish.resume_in_place(1).unwrap();
        let (mut chunks, _) = output.unwrap().into_parts();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        finish.retain_completed_iovec_chunks(&mut chunks).unwrap();
        drop(chunks);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(finish);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn retained_iovec_payload_refuses_hash_compression_and_contiguous_modes() {
        let range = dreamvm_term::RetainedBinaryRange::try_from_driver_copied_bytes(vec![0x5a; 65])
            .unwrap();
        let mut ordinary =
            SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        assert!(ordinary.push_iovec_binary_range(&range, None).is_err());
        assert!(ordinary.visitor.chunks.is_empty());
        let options = SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V2,
            false,
            None,
            SelectedEtfCompression::Level(6),
        )
        .unwrap();
        let mut compressed = SelectedEtfEncodeStream::new_iovec(options, usize::MAX);
        assert!(compressed.push_iovec_binary_range(&range, None).is_err());
        assert!(
            compressed
                .push_iovec_binary_range(&range, Some((u64::MAX, 3)))
                .is_err()
        );
        let options = SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V2,
            false,
            Some(dreamvm_term::VmIdentityDomain::new()),
            SelectedEtfCompression::Disabled,
        )
        .unwrap();
        let mut local = SelectedEtfEncodeStream::new_iovec(options, usize::MAX);
        assert!(local.push_iovec_binary_range(&range, None).is_err());
        assert!(
            local
                .push_iovec_binary_range(&range, Some((u64::MAX, 3)))
                .is_err()
        );
    }

    #[test]
    fn counted_scalars_complete_without_payload_events() {
        for bit_len in [0, 1, 7, 8, 9, 8 * 1_000_000 + 3] {
            let mut stream =
                SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
            stream
                .push(SelectedEtfEncodeEvent::BeginBinary {
                    bit_len,
                    iovec_scatter: false,
                })
                .unwrap();
            stream.count_binary_payload().unwrap();
            let header = if bit_len % 8 == 0 { 5 } else { 6 };
            assert_eq!(
                stream.finish_external_size().unwrap(),
                1 + header + bit_len.div_ceil(8) as usize
            );
        }
        for (limbs, high) in [(1, 1), (32, 1), (32, 1 << 56), (100_000, u64::MAX)] {
            let mut stream =
                SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
            stream
                .push(SelectedEtfEncodeEvent::BeginBigInt {
                    sign: FragmentBigIntSign::Positive,
                    limb_count: limbs,
                })
                .unwrap();
            stream.count_bigint_payload(high).unwrap();
            let digits = (limbs - 1) * 8 + (8 - high.leading_zeros() / 8) as usize;
            let header = if digits <= 255 { 3 } else { 6 };
            assert_eq!(stream.finish_external_size().unwrap(), 1 + header + digits);
        }
        let mut stream =
            SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
        stream
            .push(SelectedEtfEncodeEvent::BeginString { byte_len: 65535 })
            .unwrap();
        stream.count_string_payload().unwrap();
        assert_eq!(stream.finish_external_size().unwrap(), 1 + 3 + 65535);
    }

    #[test]
    fn counted_scalars_preserve_normalization_extent_and_limit_checks() {
        let mut encoding =
            SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        encoding
            .push(SelectedEtfEncodeEvent::BeginBinary {
                bit_len: 8,
                iovec_scatter: false,
            })
            .unwrap();
        assert!(encoding.count_binary_payload().is_err());
        let mut size =
            SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
        assert!(
            size.push(SelectedEtfEncodeEvent::BeginBinary {
                bit_len: (u64::from(u32::MAX) + 1) * 8,
                iovec_scatter: false,
            })
            .is_err()
        );
        for limbs in [0, 1, 100_000] {
            let mut size =
                SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
            size.push(SelectedEtfEncodeEvent::BeginBigInt {
                sign: FragmentBigIntSign::Positive,
                limb_count: limbs,
            })
            .unwrap();
            let before = size.visitor.total_len;
            assert!(size.count_bigint_payload(0).is_err());
            assert_eq!(size.visitor.total_len, before);
        }
        let mut size =
            SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
        assert!(
            size.push(SelectedEtfEncodeEvent::BeginString { byte_len: 65536 })
                .is_err()
        );
        let mut size =
            SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
        size.push(SelectedEtfEncodeEvent::BeginBinary {
            bit_len: 80,
            iovec_scatter: false,
        })
        .unwrap();
        size.visitor.max_len = size.visitor.total_len + 9;
        let before = size.visitor.total_len;
        assert!(size.count_binary_payload().is_err());
        assert_eq!(size.visitor.total_len, before);
        size.visitor.max_len += 1;
        size.count_binary_payload().unwrap();
        assert_eq!(size.finish_external_size().unwrap(), 16);
    }

    struct RetainedDropProbe {
        bytes: Vec<u8>,
        drops: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        panic_read: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl AsRef<[u8]> for RetainedDropProbe {
        fn as_ref(&self) -> &[u8] {
            assert!(
                !self.panic_read.load(std::sync::atomic::Ordering::SeqCst),
                "retained source read incident"
            );
            &self.bytes
        }
    }

    impl Drop for RetainedDropProbe {
        fn drop(&mut self) {
            self.drops.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn borrowed_finish_refusal_preserves_original_retained_source() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        let drops = Arc::new(AtomicUsize::new(0));
        let mut stream =
            SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        stream
            .push(SelectedEtfEncodeEvent::BeginTuple { arity: 2 })
            .unwrap();
        let source = RetainedDropProbe {
            bytes: vec![TAG_SMALL_INTEGER_EXT, 7],
            drops: drops.clone(),
            panic_read: Arc::new(AtomicBool::new(false)),
        };
        let chunk = EncodedEtfChunk::try_from_owner(source)
            .ok()
            .expect("retained source seat");
        stream.push_preencoded_owned_body(vec![chunk]).unwrap();
        assert!(stream.finish_in_place().is_err());
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(stream);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn borrowed_finalizer_keeps_retained_source_through_panic_and_output() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        let drops = Arc::new(AtomicUsize::new(0));
        let panic_read = Arc::new(AtomicBool::new(false));
        let source = RetainedDropProbe {
            bytes: vec![TAG_SMALL_INTEGER_EXT, 7],
            drops: drops.clone(),
            panic_read: panic_read.clone(),
        };
        let chunk = EncodedEtfChunk::try_from_owner(source)
            .ok()
            .expect("retained source seat");
        let mut stream =
            SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        stream.push_preencoded_owned_body(vec![chunk]).unwrap();
        let mut finish = stream.finish_in_place().unwrap();
        panic_read.store(true, Ordering::SeqCst);
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| finish.resume_in_place(1)))
                .is_err()
        );
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        panic_read.store(false, Ordering::SeqCst);
        let output = loop {
            let (output, work) = finish.resume_in_place(1).unwrap();
            assert!(work <= 1);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            if let Some(output) = output {
                break output;
            }
        };
        assert_eq!(
            finish
                .retained_chunks
                .iter()
                .map(EncodedEtfChunk::len)
                .sum::<usize>(),
            2
        );
        let (chunks, _) = output.into_parts();
        let bytes: Vec<_> = chunks
            .iter()
            .flat_map(|chunk| chunk.as_ref().iter().copied())
            .collect();
        assert_eq!(bytes, [VERSION_BYTE, TAG_SMALL_INTEGER_EXT, 7]);
        drop(chunks);
        drop(stream);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        // The runtime moves this same session into its original body, whose
        // existing post-lease receipt owns this final destruction boundary.
        drop(finish);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn borrowed_finalizer_phase_work_is_unmixed_and_copied_sources_release_early() {
        use super::SelectedEtfEncodeFinishWork as Work;
        let domain = dreamvm_term::VmIdentityDomain::new();
        let options = SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V2,
            false,
            Some(domain),
            SelectedEtfCompression::Level(6),
        )
        .unwrap();
        let mut stream = SelectedEtfEncodeStream::new(options, usize::MAX);
        stream
            .push(SelectedEtfEncodeEvent::BeginString { byte_len: 4096 })
            .unwrap();
        stream
            .push(SelectedEtfEncodeEvent::StringChunk(
                vec![0x5a; 4096].into_boxed_slice(),
            ))
            .unwrap();
        stream.push(SelectedEtfEncodeEvent::EndString).unwrap();
        let mut finish = stream.finish_in_place().unwrap();
        let mut copied = 0;
        let mut hashed = 0;
        let mut compressed = 0;
        let output = loop {
            let phase = finish.work_kind();
            let (output, work) = finish.resume_in_place(13).unwrap();
            assert!(work <= 13);
            match phase {
                Work::Copy => copied += work,
                Work::LocalHash => hashed += work,
                Work::Compression => compressed += work,
            }
            if let Some(output) = output {
                break output;
            }
        };
        assert_eq!(copied, 3 + 4096);
        assert_eq!(hashed, copied);
        assert_eq!(
            finish
                .retained_chunks
                .iter()
                .map(EncodedEtfChunk::len)
                .sum::<usize>(),
            0
        );
        assert!(finish.retired_compressor.is_some());
        let (chunks, _) = output.into_parts();
        assert_eq!(
            compressed,
            chunks.iter().map(EncodedEtfChunk::len).sum::<usize>() - 6
        );
    }

    #[test]
    fn borrowed_finalizer_terminal_refusal_retains_ready_bytes_for_retirement() {
        let mut stream =
            SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        stream.push(SelectedEtfEncodeEvent::Small(7)).unwrap();
        let mut finish = stream.finish_in_place().unwrap();
        finish.wire_limit = 0;
        loop {
            match finish.resume_in_place(1) {
                Ok((None, _)) => {}
                Ok((Some(_), _)) => panic!("terminal limit must refuse"),
                Err((super::SelectedEtfEncodeFailure::WireLimit, _)) => break,
                Err((error, _)) => panic!("unexpected refusal: {error:?}"),
            }
        }
        assert!(matches!(
            finish.state,
            super::SelectedEtfEncodeFinishState::Ready(_)
        ));
        finish.wire_limit = usize::MAX;
        assert!(matches!(finish.resume_in_place(1), Ok((Some(_), 0))));
        assert!(finish.resume_in_place(1).is_err());
    }

    fn decode_chunks(chunks: Vec<EncodedEtfChunk>) -> Term {
        let len = 1 + chunks.iter().map(|chunk| chunk.len()).sum::<usize>();
        let mut bytes = Vec::with_capacity(len);
        bytes.push(131);
        for chunk in chunks {
            bytes.extend_from_slice(chunk.as_ref());
        }
        erly_etf::decode_with_prefix(&bytes).expect("segmented ETF body decodes")
    }

    #[test]
    fn session_preserves_capacity_boundary_and_failure_source() {
        let session =
            SelectedOwnedEtfEncodeSession::new(OwnedTerm::portable_atom(Atom::known("normal")));
        let SelectedOwnedEtfEncodeProgress::NeedCapacity {
            mut session,
            work_charged,
            required,
        } = session.resume(1)
        else {
            panic!("the first source task requires cursor capacity");
        };
        assert_eq!(work_charged, 0);
        session.reserve_work_capacity(required).unwrap();
        let SelectedOwnedEtfEncodeProgress::Ready {
            encoded,
            work_charged,
        } = session.resume(1)
        else {
            panic!("one admitted immediate completes in one work unit");
        };
        assert_eq!(work_charged, 1);
        let (source, chunks, saves) = encoded.into_parts();
        assert!(saves.is_empty());
        assert_eq!(decode_chunks(chunks), Term::Atom(Atom::known("normal")));
        drop(source);

        let failed = SelectedOwnedEtfEncodeSession::new(OwnedTerm::portable_atom(Atom::known(
            "retry_source",
        )))
        .resume(0);
        let SelectedOwnedEtfEncodeProgress::Failed {
            source,
            error: crate::EtfError::OwnedTermProjection { .. },
            work_charged: 0,
        } = failed
        else {
            panic!("an empty lease returns its exact source");
        };
        let mut resumed = SelectedOwnedEtfEncodeSession::new(source);
        resumed.reserve_work_capacity(1).unwrap();
        let SelectedOwnedEtfEncodeProgress::Ready { encoded, .. } = resumed.resume(1) else {
            panic!("the recovered source remains encodable");
        };
        let (_, chunks, _) = encoded.into_parts();
        assert_eq!(
            decode_chunks(chunks),
            Term::Atom(Atom::known("retry_source"))
        );
    }

    #[test]
    fn event_stream_encodes_nested_and_chunked_values_without_tree_completion() {
        let mut visitor = SelectedEtfChunkVisitor::new(u32::MAX as usize);
        let events = [
            OwnedTermBoundedVisitEvent::BeginTuple { arity: 3 },
            OwnedTermBoundedVisitEvent::BeginCons,
            OwnedTermBoundedVisitEvent::Small(1),
            OwnedTermBoundedVisitEvent::Nil,
            OwnedTermBoundedVisitEvent::End,
            OwnedTermBoundedVisitEvent::BeginMap { pair_count: 1 },
            OwnedTermBoundedVisitEvent::Atom(Atom::known("answer")),
            OwnedTermBoundedVisitEvent::Small(42),
            OwnedTermBoundedVisitEvent::End,
            OwnedTermBoundedVisitEvent::BeginBigInt {
                sign: FragmentBigIntSign::Negative,
                limb_count: 2,
            },
            OwnedTermBoundedVisitEvent::BigIntLimb(9),
            OwnedTermBoundedVisitEvent::BigIntLimb(1),
            OwnedTermBoundedVisitEvent::EndBigInt,
            OwnedTermBoundedVisitEvent::End,
        ];
        for event in events {
            visitor.visit(event).unwrap();
        }
        assert_eq!(
            decode_chunks(visitor.finish().unwrap()),
            Term::Tuple(vec![
                Term::List {
                    elements: vec![Term::SmallInteger(1)],
                    tail: Box::new(Term::Nil),
                },
                Term::Map(vec![(
                    Term::Atom(Atom::known("answer")),
                    Term::SmallInteger(42),
                )]),
                Term::BigInt(BigInt {
                    sign: Sign::Negative,
                    digits: vec![9, 0, 0, 0, 0, 0, 0, 0, 1],
                }),
            ])
        );
    }

    #[test]
    fn retained_binary_window_preserves_backing_and_preadmits_full_wire_width() {
        let backing: std::sync::Arc<[u8]> = std::sync::Arc::from(vec![0x5a; 4096]);
        let whole = dreamvm_term::RetainedBinaryRange::try_from_shared_bytes(backing).unwrap();
        let range = whole.checked_byte_subrange(17, 1024).unwrap();
        let original = range.bytes().as_ptr();
        let mut refused = SelectedEtfChunkVisitor::new(1028);
        assert!(
            refused
                .retain_binary_with_source_alignment(range.clone(), true)
                .is_err()
        );
        assert!(refused.chunks.is_empty());
        assert_eq!(refused.total_len, 0);
        assert_eq!(range.bytes().as_ptr(), original);
        let mut visitor = SelectedEtfChunkVisitor::new(1029);
        assert!(
            visitor
                .retain_binary_with_source_alignment(range, true)
                .unwrap()
        );
        let chunks = visitor.finish().unwrap();
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[1].as_ref().as_ptr(), original);
        assert_eq!(chunks[1].len(), 1024);
        assert_eq!(decode_chunks(chunks), Term::Binary(vec![0x5a; 1024]));

        let empty = whole.checked_byte_subrange(0, 0).unwrap();
        let mut visitor = SelectedEtfChunkVisitor::new(5);
        assert!(
            visitor
                .retain_binary_with_source_alignment(empty, true)
                .unwrap()
        );
        let chunks = visitor.finish().unwrap();
        assert_eq!(chunks.len(), 1);
        assert!(chunks.iter().all(|chunk| !chunk.is_empty()));
        assert_eq!(chunks[0].as_ref(), &[TAG_BINARY_EXT, 0, 0, 0, 0]);
        assert_eq!(decode_chunks(chunks), Term::Binary(Vec::new()));
    }

    #[test]
    fn deep_event_stream_preserves_each_admitted_edge_on_the_wire() {
        const DEPTH: usize = 1_024;
        let mut visitor = SelectedEtfChunkVisitor::new(u32::MAX as usize);
        for _ in 0..DEPTH {
            visitor
                .visit(OwnedTermBoundedVisitEvent::BeginCons)
                .unwrap();
            visitor.visit(OwnedTermBoundedVisitEvent::Small(1)).unwrap();
        }
        visitor.visit(OwnedTermBoundedVisitEvent::Nil).unwrap();
        for _ in 0..DEPTH {
            visitor.visit(OwnedTermBoundedVisitEvent::End).unwrap();
        }
        let chunks = visitor.finish().unwrap();
        // Scalar buffering may join consecutive events into one wire chunk.
        // The encoded edges and their admitted total width stay unchanged.
        let mut expected = Vec::new();
        for _ in 0..DEPTH {
            expected.extend_from_slice(&[TAG_LIST_EXT, 0, 0, 0, 1, TAG_SMALL_INTEGER_EXT, 1]);
        }
        expected.push(TAG_NIL_EXT);
        let actual = chunks
            .iter()
            .flat_map(|chunk| chunk.as_ref().iter().copied())
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }

    #[test]
    fn wire_limit_rejects_before_the_crossing_segment_and_returns_source() {
        let mut session = SelectedOwnedEtfEncodeSession::new_with_wire_limit(
            OwnedTerm::portable_atom(Atom::known("normal")),
            7,
        );
        session.reserve_work_capacity(1).unwrap();
        let SelectedOwnedEtfEncodeProgress::Failed {
            source,
            error: crate::EtfError::UnsupportedTermShape { reason },
            work_charged,
        } = session.resume(1)
        else {
            panic!("the exact wire cap rejects the crossing atom segment");
        };
        assert_eq!(work_charged, 0, "a rejected segment is not committed work");
        assert_eq!(reason, "ETF term body exceeds the admitted wire budget");

        let mut session = SelectedOwnedEtfEncodeSession::new_with_wire_limit(source, 8);
        session.reserve_work_capacity(1).unwrap();
        let SelectedOwnedEtfEncodeProgress::Ready { encoded, .. } = session.resume(1) else {
            panic!("the exact returned source fits its exact wire length");
        };
        assert_eq!(encoded.wire_len(), 8);
        let (_, chunks, _) = encoded.into_parts();
        assert_eq!(decode_chunks(chunks), Term::Atom(Atom::known("normal")));
    }

    fn finish_selected(
        mut stream: SelectedEtfEncodeStream,
        events: Vec<SelectedEtfEncodeEvent>,
    ) -> Vec<u8> {
        for event in events {
            stream.push(event).unwrap();
        }
        let mut session = stream.finish().unwrap();
        loop {
            match session.resume(7) {
                SelectedEtfEncodeFinishProgress::Pending { session: next, .. } => session = next,
                SelectedEtfEncodeFinishProgress::Ready { encoded, .. } => {
                    let (chunks, saves) = encoded.into_parts();
                    assert_eq!(saves.remaining(), 0);
                    return chunks
                        .iter()
                        .flat_map(|chunk| chunk.as_ref().iter().copied())
                        .collect();
                }
                SelectedEtfEncodeFinishProgress::Failed { error, .. } => {
                    panic!("selected encode failed: {error:?}")
                }
            }
        }
    }

    #[test]
    fn selected_port_envelope_splices_one_owned_body_without_reencoding_it() {
        let mut owned =
            SelectedOwnedEtfEncodeSession::new(OwnedTerm::portable_atom(Atom::known("payload")));
        owned.reserve_work_capacity(1).unwrap();
        let SelectedOwnedEtfEncodeProgress::Ready { encoded, .. } = owned.resume(1) else {
            panic!("the portable atom fits one bounded source step");
        };
        let (source, chunks, saves) = encoded.into_parts();
        assert!(saves.is_empty());
        let mut stream = SelectedEtfEncodeStream::new(
            SelectedEtfEncodeOptions::otp_default(),
            u32::MAX as usize,
        );
        stream
            .push(SelectedEtfEncodeEvent::BeginTuple { arity: 2 })
            .unwrap();
        stream
            .push(SelectedEtfEncodeEvent::Atom(Atom::known("trace")))
            .unwrap();
        stream.push_preencoded_owned_body(chunks).unwrap();
        stream.push(SelectedEtfEncodeEvent::End).unwrap();
        let bytes = finish_selected(stream, Vec::new());
        assert_eq!(
            erly_etf::decode_with_prefix(&bytes).unwrap(),
            Term::Tuple(vec![
                Term::Atom(Atom::known("trace")),
                Term::Atom(Atom::known("payload")),
            ])
        );
        drop(source);
    }

    #[test]
    fn selected_scalar_body_uses_the_canonical_identity_writer() {
        let scalar =
            super::selected_encode_scalar_body(SelectedEtfEncodeEvent::Atom(Atom::known("trace")))
                .unwrap();
        assert_eq!(decode_chunks(scalar), Term::Atom(Atom::known("trace")));
        assert!(
            super::selected_encode_scalar_body(SelectedEtfEncodeEvent::BeginTuple { arity: 0 })
                .is_err()
        );
    }

    #[test]
    fn selected_stream_emits_exact_minor_atom_float_list_and_string_forms() {
        let options = SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V0,
            false,
            None,
            SelectedEtfCompression::Disabled,
        )
        .unwrap();
        let encoded = finish_selected(
            SelectedEtfEncodeStream::new(options, usize::MAX),
            vec![
                SelectedEtfEncodeEvent::BeginTuple { arity: 4 },
                SelectedEtfEncodeEvent::Atom(Atom::from_utf8("caf\u{e9}".as_bytes()).unwrap()),
                SelectedEtfEncodeEvent::Float(1.5),
                SelectedEtfEncodeEvent::BeginString { byte_len: 3 },
                SelectedEtfEncodeEvent::StringChunk(Box::from([1, 2, 3])),
                SelectedEtfEncodeEvent::EndString,
                SelectedEtfEncodeEvent::BeginList { length: 1 },
                SelectedEtfEncodeEvent::Small(256),
                SelectedEtfEncodeEvent::Nil,
                SelectedEtfEncodeEvent::End,
                SelectedEtfEncodeEvent::End,
            ],
        );
        assert_eq!(encoded[0], VERSION_BYTE);
        assert!(encoded.contains(&TAG_ATOM_EXT));
        assert!(encoded.contains(&TAG_FLOAT_EXT));
        assert!(encoded.contains(&TAG_STRING_EXT));
        assert!(encoded.contains(&TAG_LIST_EXT));
        assert!(erly_etf::decode_with_prefix(&encoded).is_ok());
    }

    #[test]
    fn selected_minor_zero_compound_with_map_list_and_float_finishes() {
        let options = SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V0,
            false,
            None,
            SelectedEtfCompression::Disabled,
        )
        .unwrap();
        let encoded = finish_selected(
            SelectedEtfEncodeStream::new(options, usize::MAX),
            vec![
                SelectedEtfEncodeEvent::BeginTuple { arity: 4 },
                SelectedEtfEncodeEvent::Atom(Atom::known("codec_options")),
                SelectedEtfEncodeEvent::BeginMap { pair_count: 3 },
                SelectedEtfEncodeEvent::Small(3),
                SelectedEtfEncodeEvent::Atom(Atom::known("three")),
                SelectedEtfEncodeEvent::Atom(Atom::known("a")),
                SelectedEtfEncodeEvent::Small(2),
                SelectedEtfEncodeEvent::Atom(Atom::known("z")),
                SelectedEtfEncodeEvent::Small(1),
                SelectedEtfEncodeEvent::End,
                SelectedEtfEncodeEvent::BeginList { length: 3 },
                SelectedEtfEncodeEvent::Small(1),
                SelectedEtfEncodeEvent::Small(2),
                SelectedEtfEncodeEvent::Small(3),
                SelectedEtfEncodeEvent::Nil,
                SelectedEtfEncodeEvent::End,
                SelectedEtfEncodeEvent::Float(3.5),
                SelectedEtfEncodeEvent::End,
            ],
        );
        assert!(erly_etf::decode_with_prefix(&encoded).is_ok());
    }

    #[test]
    fn external_size_retains_no_encoded_storage_or_magic_publication() {
        use std::sync::Arc;

        const WIDTH: usize = 100_000;
        let domain = dreamvm_term::VmIdentityDomain::new();
        let options = SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V2,
            false,
            Some(domain.clone()),
            SelectedEtfCompression::Level(9),
        )
        .unwrap();
        let mut stream = SelectedEtfEncodeStream::new_external_size(options);
        stream
            .push(SelectedEtfEncodeEvent::BeginTuple { arity: WIDTH + 1 })
            .unwrap();
        let shape_capacity = stream.shape_frames.capacity();
        let frame_capacity = stream.visitor.frames.capacity();
        for _ in 0..WIDTH {
            stream.push(SelectedEtfEncodeEvent::Small(17)).unwrap();
        }
        let payload = Arc::new(41_u32);
        let weak = Arc::downgrade(&payload);
        stream
            .push(SelectedEtfEncodeEvent::MagicReference {
                reference: domain.mint_ref([1, 0, 0]).unwrap(),
                payload: dreamvm_term::MagicPayload::new(payload),
            })
            .unwrap();
        assert!(
            weak.upgrade().is_none(),
            "size queries retain no recovery payload"
        );
        stream.push(SelectedEtfEncodeEvent::End).unwrap();
        assert_eq!(stream.visitor.chunks.capacity(), 0);
        assert_eq!(stream.deferred_magic.capacity(), 0);
        assert_eq!(stream.iovec_segments.capacity(), 0);
        assert_eq!(stream.shape_frames.capacity(), shape_capacity);
        assert_eq!(stream.visitor.frames.capacity(), frame_capacity);
        // Version, LOCAL_EXT wrapper, large tuple, integer leaves, local ref.
        assert_eq!(
            stream.finish_external_size().unwrap(),
            1 + 5 + 5 + WIDTH * 2 + 20
        );
    }

    #[test]
    fn external_size_matches_shared_writer_for_patched_headers_and_options() {
        fn events(domain: &dreamvm_term::VmIdentityDomain) -> Vec<SelectedEtfEncodeEvent> {
            vec![
                SelectedEtfEncodeEvent::BeginTuple { arity: 5 },
                SelectedEtfEncodeEvent::Small(-(1 << 40)),
                SelectedEtfEncodeEvent::Float(1.5),
                SelectedEtfEncodeEvent::BeginString { byte_len: 4_096 },
                SelectedEtfEncodeEvent::StringChunk(vec![b'x'; 4_096].into_boxed_slice()),
                SelectedEtfEncodeEvent::EndString,
                SelectedEtfEncodeEvent::BeginBinary {
                    bit_len: 3,
                    iovec_scatter: false,
                },
                SelectedEtfEncodeEvent::BinaryChunk {
                    bits: 0xa000_0000_0000_0000,
                    width: 3,
                },
                SelectedEtfEncodeEvent::EndBinary,
                SelectedEtfEncodeEvent::BeginFun(dreamvm_term::OwnedTermFunHeader {
                    kind: dreamvm_term::FunKind::Local,
                    module: Atom::known("external_size_fun"),
                    function: Atom::known("captured"),
                    arity: 1,
                    fun_label: 0,
                    index: 11,
                    old_index: 13,
                    old_uniq: 17,
                    new_uniq: Some([7; 16]),
                    creator: Some(domain.mint_pid(0, 0).unwrap()),
                    env_len: 1,
                }),
                SelectedEtfEncodeEvent::Atom(Atom::known("captured_value")),
                SelectedEtfEncodeEvent::End,
                SelectedEtfEncodeEvent::End,
            ]
        }
        let domain = dreamvm_term::VmIdentityDomain::new();
        for minor in [
            SelectedEtfMinorVersion::V0,
            SelectedEtfMinorVersion::V1,
            SelectedEtfMinorVersion::V2,
        ] {
            for local in [None, Some(domain.clone())] {
                let options = SelectedEtfEncodeOptions::new(
                    minor,
                    false,
                    local.clone(),
                    SelectedEtfCompression::Disabled,
                )
                .unwrap();
                let encoded = finish_selected(
                    SelectedEtfEncodeStream::new(options, usize::MAX),
                    events(&domain),
                );
                let options = SelectedEtfEncodeOptions::new(
                    minor,
                    false,
                    local,
                    SelectedEtfCompression::Level(9),
                )
                .unwrap();
                let mut size = SelectedEtfEncodeStream::new_external_size(options);
                for event in events(&domain) {
                    size.push(event).unwrap();
                }
                assert_eq!(size.finish_external_size().unwrap(), encoded.len());
            }
        }
    }

    #[test]
    fn external_size_preserves_field_and_completion_checks_without_byte_storage() {
        let mut size =
            SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
        assert!(
            size.push(SelectedEtfEncodeEvent::BeginBinary {
                bit_len: (u64::from(u32::MAX) + 1) * 8,
                iovec_scatter: false,
            })
            .is_err()
        );
        let mut size =
            SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
        size.push(SelectedEtfEncodeEvent::BeginString { byte_len: 1 })
            .unwrap();
        assert!(size.finish_external_size().is_err());

        // Exercise the aggregate arithmetic boundary without a multi-GiB body.
        // Individual ETF fields retain their own u32 limits; OTP's aggregate
        // external_size count uses Uint (external.c::erts_encode_ext_size_2).
        if usize::BITS > u32::BITS {
            let mut size =
                SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
            size.push(SelectedEtfEncodeEvent::Small(1)).unwrap();
            size.visitor.total_len = u32::MAX as usize;
            size.visitor.scalar_leaf(&[TAG_NIL_EXT]).unwrap();
            assert_eq!(size.finish_external_size().unwrap(), u32::MAX as usize + 2);
        }
        let mut size =
            SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
        size.push(SelectedEtfEncodeEvent::Small(1)).unwrap();
        size.visitor.total_len = usize::MAX;
        assert!(matches!(
            size.finish_external_size(),
            Err(super::SelectedEtfEncodeFailure::WireLimit)
        ));
    }

    #[test]
    fn selected_stream_bounds_compression_and_falls_back_only_when_not_smaller() {
        let options = SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V2,
            false,
            None,
            SelectedEtfCompression::Level(6),
        )
        .unwrap();
        let encoded = finish_selected(
            SelectedEtfEncodeStream::new(options, usize::MAX),
            vec![
                SelectedEtfEncodeEvent::BeginString { byte_len: 4_096 },
                SelectedEtfEncodeEvent::StringChunk(vec![b'x'; 4_096].into_boxed_slice()),
                SelectedEtfEncodeEvent::EndString,
            ],
        );
        assert_eq!(&encoded[..2], &[VERSION_BYTE, TAG_COMPRESSED]);
        assert!(erly_etf::decode_with_prefix(&encoded).is_ok());

        let options = SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V2,
            false,
            None,
            SelectedEtfCompression::Level(9),
        )
        .unwrap();
        let encoded = finish_selected(
            SelectedEtfEncodeStream::new(options, usize::MAX),
            vec![SelectedEtfEncodeEvent::Small(1)],
        );
        assert_eq!(&encoded, &[VERSION_BYTE, TAG_SMALL_INTEGER_EXT, 1]);
    }

    #[test]
    fn selected_local_hash_framing_and_compression_fallback_are_slice_bounded() {
        const BUDGET: usize = 13;
        let domain = dreamvm_term::VmIdentityDomain::new();
        let options = SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V2,
            false,
            Some(domain.clone()),
            SelectedEtfCompression::Disabled,
        )
        .unwrap();
        let mut stream = SelectedEtfEncodeStream::new(options, usize::MAX);
        stream
            .push(SelectedEtfEncodeEvent::BeginString { byte_len: 4096 })
            .unwrap();
        stream
            .push(SelectedEtfEncodeEvent::StringChunk(
                vec![0x5a; 4096].into_boxed_slice(),
            ))
            .unwrap();
        stream.push(SelectedEtfEncodeEvent::EndString).unwrap();
        let mut finish = stream.finish().unwrap();
        let (chunks, charges) = loop {
            match finish.resume(BUDGET) {
                SelectedEtfEncodeFinishProgress::Pending {
                    session,
                    work_charged,
                } => {
                    assert!(work_charged <= BUDGET);
                    finish = session;
                }
                SelectedEtfEncodeFinishProgress::Ready {
                    encoded,
                    work_charged,
                } => {
                    assert!(work_charged <= BUDGET);
                    break (encoded.into_parts().0, work_charged);
                }
                SelectedEtfEncodeFinishProgress::Failed { error, .. } => {
                    panic!("selected local encode failed: {error:?}")
                }
            }
        };
        assert!(charges <= BUDGET);
        assert_eq!(chunks.len(), 2);
        let encoded: Vec<u8> = chunks
            .iter()
            .flat_map(|chunk| chunk.as_ref().iter().copied())
            .collect();
        assert_eq!(encoded.get(1), Some(&TAG_LOCAL_EXT));

        let options = SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V2,
            false,
            None,
            SelectedEtfCompression::Level(9),
        )
        .unwrap();
        let mut stream = SelectedEtfEncodeStream::new(options, usize::MAX);
        stream
            .push(SelectedEtfEncodeEvent::BeginBinary {
                bit_len: 4096 * 8,
                iovec_scatter: false,
            })
            .unwrap();
        let mut state = 0x1234_5678_u32;
        for _ in 0..512 {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let upper = u64::from(state);
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            stream
                .push(SelectedEtfEncodeEvent::BinaryChunk {
                    bits: (upper << 32) | u64::from(state),
                    width: 64,
                })
                .unwrap();
        }
        stream.push(SelectedEtfEncodeEvent::EndBinary).unwrap();
        let mut finish = stream.finish().unwrap();
        let chunks = loop {
            match finish.resume(BUDGET) {
                SelectedEtfEncodeFinishProgress::Pending {
                    session,
                    work_charged,
                } => {
                    assert!(work_charged <= BUDGET);
                    finish = session;
                }
                SelectedEtfEncodeFinishProgress::Ready {
                    encoded,
                    work_charged,
                } => {
                    assert!(work_charged <= BUDGET);
                    break encoded.into_parts().0;
                }
                SelectedEtfEncodeFinishProgress::Failed { error, .. } => {
                    panic!("selected fallback encode failed: {error:?}")
                }
            }
        };
        assert_eq!(chunks.first().map(AsRef::as_ref), Some(&[VERSION_BYTE][..]));
        assert_eq!(chunks.len(), 2, "fallback frames without copying the body");
    }

    #[test]
    fn selected_local_iovec_hash_uses_the_last_scattered_payload_boundary() {
        const PAYLOAD_BYTES: usize = 4_101;
        let domain = dreamvm_term::VmIdentityDomain::new();
        let encode = |iovec: bool, scatter: bool| {
            let options = SelectedEtfEncodeOptions::new(
                SelectedEtfMinorVersion::V2,
                false,
                Some(domain.clone()),
                SelectedEtfCompression::Disabled,
            )
            .unwrap();
            let stream = if iovec {
                SelectedEtfEncodeStream::new_iovec(options, usize::MAX)
            } else {
                SelectedEtfEncodeStream::new(options, usize::MAX)
            };
            let mut events = Vec::new();
            events.push(SelectedEtfEncodeEvent::BeginTuple { arity: 2 });
            events.push(SelectedEtfEncodeEvent::BeginBinary {
                bit_len: (PAYLOAD_BYTES * 8) as u64,
                iovec_scatter: scatter,
            });
            for offset in (0..PAYLOAD_BYTES).step_by(8) {
                events.push(SelectedEtfEncodeEvent::BinaryChunk {
                    bits: u64::from_be_bytes([0x5a; 8]),
                    width: ((PAYLOAD_BYTES - offset).min(8) * 8) as u8,
                });
            }
            events.push(SelectedEtfEncodeEvent::EndBinary);
            events.push(SelectedEtfEncodeEvent::Small(1));
            events.push(SelectedEtfEncodeEvent::End);
            finish_selected(stream, events)
        };

        let flat = encode(false, false);
        let scattered = encode(true, true);
        let copied = encode(true, false);
        assert_eq!(&flat[6..], &scattered[6..]);
        assert_ne!(&flat[2..6], &scattered[2..6]);
        assert_eq!(flat, copied);
    }

    #[test]
    fn selected_local_iovec_manifest_keeps_prefix_without_scatter() {
        let options = SelectedEtfEncodeOptions::new(
            SelectedEtfMinorVersion::V2,
            false,
            Some(dreamvm_term::VmIdentityDomain::new()),
            SelectedEtfCompression::Disabled,
        )
        .unwrap();
        let mut stream = SelectedEtfEncodeStream::new_iovec(options, usize::MAX);
        stream.push(SelectedEtfEncodeEvent::Small(7)).unwrap();
        let mut finish = stream.finish().unwrap();
        let segments = loop {
            match finish.resume(2) {
                SelectedEtfEncodeFinishProgress::Pending { session, .. } => finish = session,
                SelectedEtfEncodeFinishProgress::Ready { encoded, .. } => {
                    break encoded.into_buffered_iovec_parts().2;
                }
                SelectedEtfEncodeFinishProgress::Failed { error, .. } => {
                    panic!("selected local iovec encode failed: {error:?}")
                }
            }
        };
        assert_eq!(
            segments,
            vec![
                SelectedEtfIovecSegment::Copied { start: 0, len: 6 },
                SelectedEtfIovecSegment::Copied { start: 6, len: 2 },
            ]
        );
    }

    #[test]
    fn selected_iovec_manifest_coalesces_copied_runs_around_scattered_payload() {
        let mut stream =
            SelectedEtfEncodeStream::new_iovec(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        stream
            .push(SelectedEtfEncodeEvent::BeginTuple { arity: 2 })
            .unwrap();
        stream
            .push(SelectedEtfEncodeEvent::BeginBinary {
                bit_len: 65 * 8,
                iovec_scatter: true,
            })
            .unwrap();
        for offset in (0..65).step_by(8) {
            stream
                .push(SelectedEtfEncodeEvent::BinaryChunk {
                    bits: u64::from_be_bytes([b'a'; 8]),
                    width: ((65 - offset).min(8) * 8) as u8,
                })
                .unwrap();
        }
        stream.push(SelectedEtfEncodeEvent::EndBinary).unwrap();
        stream.push(SelectedEtfEncodeEvent::Small(1)).unwrap();
        stream.push(SelectedEtfEncodeEvent::End).unwrap();
        let mut finish = stream.finish().unwrap();
        let (chunks, segments) = loop {
            match finish.resume(7) {
                SelectedEtfEncodeFinishProgress::Pending { session, .. } => finish = session,
                SelectedEtfEncodeFinishProgress::Ready { encoded, .. } => {
                    let (bytes, _, segments) = encoded.into_buffered_iovec_parts();
                    break (bytes.into_chunks(), segments);
                }
                SelectedEtfEncodeFinishProgress::Failed { error, .. } => {
                    panic!("selected iovec encode failed: {error:?}")
                }
            }
        };
        let flattened: Vec<u8> = chunks
            .iter()
            .flat_map(|chunk| chunk.as_ref().iter().copied())
            .collect();
        assert_eq!(flattened.len(), 75);
        assert_eq!(
            segments,
            vec![
                SelectedEtfIovecSegment::Copied { start: 0, len: 8 },
                SelectedEtfIovecSegment::Scattered {
                    start: 8,
                    len: 65,
                    source_index: 0,
                },
                SelectedEtfIovecSegment::Copied { start: 73, len: 2 },
            ]
        );
    }

    #[test]
    fn selected_stream_retains_magic_save_cursor_beyond_transport_cap() {
        use std::sync::Arc;

        let domain = dreamvm_term::VmIdentityDomain::new();
        let options = SelectedEtfEncodeOptions::otp_default();
        let mut stream = SelectedEtfEncodeStream::new(options, usize::MAX);
        stream
            .push(SelectedEtfEncodeEvent::BeginTuple { arity: 65 })
            .unwrap();
        for word in 0..65 {
            stream
                .push(SelectedEtfEncodeEvent::MagicReference {
                    reference: domain.mint_ref([word, 0, 0]).unwrap(),
                    payload: dreamvm_term::MagicPayload::new(Arc::new(word)),
                })
                .unwrap();
        }
        stream.push(SelectedEtfEncodeEvent::End).unwrap();
        let mut finish = stream.finish().unwrap();
        let encoded = loop {
            match finish.resume(31) {
                SelectedEtfEncodeFinishProgress::Pending { session, .. } => finish = session,
                SelectedEtfEncodeFinishProgress::Ready { encoded, .. } => break encoded,
                SelectedEtfEncodeFinishProgress::Failed { error, .. } => {
                    panic!("selected encode failed: {error:?}")
                }
            }
        };
        let (_, mut saves) = encoded.into_parts();
        assert_eq!(saves.remaining(), 65);
        let mut published = 0;
        loop {
            match saves.take_next() {
                super::SelectedEtfMagicSaveStep::Complete => break,
                super::SelectedEtfMagicSaveStep::Request { request, remaining } => {
                    let (_reference, _payload) = request.into_parts();
                    saves = remaining;
                    published += 1;
                }
            }
        }
        assert_eq!(published, 65);
    }

    #[test]
    fn bignum_header_downgrades_to_small_big_when_significant_bytes_fit_u8() {
        // Test 1: 1 << 1984 -> 32 limbs, 249 significant bytes -> SMALL_BIG_EXT (tag 110)
        let mut visitor_249 = SelectedEtfChunkVisitor::new(usize::MAX);
        visitor_249
            .begin_bigint(FragmentBigIntSign::Positive, 32)
            .unwrap();
        for _ in 0..31 {
            visitor_249.bigint_limb(0).unwrap();
        }
        visitor_249.bigint_limb(1).unwrap();
        visitor_249.end_bigint().unwrap();
        let chunks_249 = visitor_249.finish().unwrap();
        assert_eq!(chunks_249[0].as_ref(), &[TAG_SMALL_BIG_EXT, 249, 0]);

        // Test 2: (1 << 2040) - 1 -> 32 limbs, 255 significant bytes -> SMALL_BIG_EXT (tag 110)
        let mut visitor_255 = SelectedEtfChunkVisitor::new(usize::MAX);
        visitor_255
            .begin_bigint(FragmentBigIntSign::Positive, 32)
            .unwrap();
        for _ in 0..31 {
            visitor_255.bigint_limb(u64::MAX).unwrap();
        }
        visitor_255.bigint_limb(0x00ff_ffff_ffff_ffff).unwrap();
        visitor_255.end_bigint().unwrap();
        let chunks_255 = visitor_255.finish().unwrap();
        assert_eq!(chunks_255[0].as_ref(), &[TAG_SMALL_BIG_EXT, 255, 0]);

        // Test 3: 1 << 2040 -> 32 limbs, 256 significant bytes -> LARGE_BIG_EXT (tag 111)
        let mut visitor_256 = SelectedEtfChunkVisitor::new(usize::MAX);
        visitor_256
            .begin_bigint(FragmentBigIntSign::Positive, 32)
            .unwrap();
        for _ in 0..31 {
            visitor_256.bigint_limb(0).unwrap();
        }
        visitor_256.bigint_limb(1 << 56).unwrap();
        visitor_256.end_bigint().unwrap();
        let chunks_256 = visitor_256.finish().unwrap();
        assert_eq!(chunks_256[0].as_ref(), &[TAG_LARGE_BIG_EXT, 0, 0, 1, 0, 0]);

        // Also assert external_size tracking for each
        let test_size = |limb31: u64, is_all_ones: bool| -> usize {
            let options = SelectedEtfEncodeOptions::otp_default();
            let mut stream = SelectedEtfEncodeStream::new_external_size(options);
            stream
                .push(SelectedEtfEncodeEvent::BeginBigInt {
                    sign: FragmentBigIntSign::Positive,
                    limb_count: 32,
                })
                .unwrap();
            for _ in 0..31 {
                let limb = if is_all_ones { u64::MAX } else { 0 };
                stream
                    .push(SelectedEtfEncodeEvent::BigIntLimb(limb))
                    .unwrap();
            }
            stream
                .push(SelectedEtfEncodeEvent::BigIntLimb(limb31))
                .unwrap();
            stream.push(SelectedEtfEncodeEvent::EndBigInt).unwrap();
            stream.finish_external_size().unwrap()
        };

        assert_eq!(test_size(1, false), 1 + 3 + 249);
        assert_eq!(test_size(0x00ff_ffff_ffff_ffff, true), 1 + 3 + 255);
        assert_eq!(test_size(1 << 56, false), 1 + 6 + 256);
    }

    #[test]
    fn single_buffer_mode_packs_lists_maps_funs_and_aligned_binaries_without_flattening() {
        use SelectedEtfEncodeEvent as Event;

        let domain = dreamvm_term::VmIdentityDomain::new();
        let pid = domain.mint_pid(0, 0).unwrap();
        let mut size_stream =
            SelectedEtfEncodeStream::new_external_size(SelectedEtfEncodeOptions::otp_default());
        size_stream.push(Event::BeginTuple { arity: 3 }).unwrap();
        size_stream.push(Event::BeginStreamingList).unwrap();
        size_stream.push(Event::BeginMap { pair_count: 1 }).unwrap();
        size_stream
            .push(Event::Atom(Atom::from_utf8(b"k").unwrap()))
            .unwrap();
        size_stream.count_aligned_binary_bytes(70_000).unwrap();
        size_stream.push(Event::End).unwrap();
        size_stream.push(Event::Nil).unwrap();
        size_stream
            .push(Event::EndStreamingList { length: 1 })
            .unwrap();
        size_stream.push(Event::Small(9)).unwrap();
        size_stream
            .push(Event::BeginFun(dreamvm_term::OwnedTermFunHeader {
                kind: dreamvm_term::FunKind::Local,
                module: Atom::from_utf8(b"m").unwrap(),
                function: Atom::from_utf8(b"f").unwrap(),
                arity: 1,
                fun_label: 0,
                index: 1,
                old_index: 1,
                old_uniq: 2,
                new_uniq: Some([0x33; 16]),
                creator: Some(pid.clone()),
                env_len: 1,
            }))
            .unwrap();
        size_stream.push(Event::Small(5)).unwrap();
        size_stream.push(Event::End).unwrap();
        size_stream.push(Event::End).unwrap();
        let exact_wire_len = size_stream.finish_external_size().unwrap();

        let payload = vec![0x7Au8; 70_000];
        let mut stream =
            SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        stream.reserve_single_buffer(exact_wire_len);
        stream.push(Event::BeginTuple { arity: 3 }).unwrap();
        stream.push(Event::BeginStreamingList).unwrap();
        stream.push(Event::BeginMap { pair_count: 1 }).unwrap();
        stream
            .push(Event::Atom(Atom::from_utf8(b"k").unwrap()))
            .unwrap();
        stream.push_aligned_binary_bytes(&payload).unwrap();
        stream.push(Event::End).unwrap();
        stream.push(Event::Nil).unwrap();
        stream.push(Event::EndStreamingList { length: 1 }).unwrap();
        stream.push(Event::Small(9)).unwrap();
        stream
            .push(Event::BeginFun(dreamvm_term::OwnedTermFunHeader {
                kind: dreamvm_term::FunKind::Local,
                module: Atom::from_utf8(b"m").unwrap(),
                function: Atom::from_utf8(b"f").unwrap(),
                arity: 1,
                fun_label: 0,
                index: 1,
                old_index: 1,
                old_uniq: 2,
                new_uniq: Some([0x33; 16]),
                creator: Some(pid),
                env_len: 1,
            }))
            .unwrap();
        stream.push(Event::Small(5)).unwrap();
        stream.push(Event::End).unwrap();
        stream.push(Event::End).unwrap();

        assert!(stream.visitor.chunks.is_empty());
        assert_eq!(stream.visitor.scalar_bytes.len(), exact_wire_len);

        let finish = stream.finish().unwrap();
        assert!(matches!(
            finish.state,
            super::SelectedEtfEncodeFinishState::Ready(_)
        ));
        let SelectedEtfEncodeFinishProgress::Ready {
            encoded,
            work_charged,
        } = finish.resume(usize::MAX)
        else {
            panic!("single-buffer ready finish expected zero flatten work");
        };
        assert_eq!(work_charged, 0);
        let (chunks, _) = encoded.into_parts();
        let bytes: Vec<u8> = chunks
            .iter()
            .flat_map(|chunk| chunk.as_ref().iter().copied())
            .collect();
        assert_eq!(bytes.len(), exact_wire_len);
        assert_eq!(bytes[0], VERSION_BYTE);
        let (decoded, rest) = erly_etf::decode_term(&bytes[1..]).unwrap();
        assert!(rest.is_empty());
        let erly_etf::Term::Tuple(elems) = &decoded else {
            panic!("expected tuple");
        };
        assert_eq!(elems.len(), 3);
        let erly_etf::Term::List { elements, .. } = &elems[0] else {
            panic!("expected list");
        };
        assert_eq!(elements.len(), 1);
    }

    #[test]
    fn single_buffer_header_patching_survives_preencoded_flush_mid_list() {
        use SelectedEtfEncodeEvent as Event;

        let mut child_stream =
            SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        child_stream.push(Event::Small(7)).unwrap();
        let mut child_finish = child_stream.finish().unwrap();
        let child_bytes: Vec<u8> = loop {
            match child_finish.resume(usize::MAX) {
                SelectedEtfEncodeFinishProgress::Pending { session, .. } => {
                    child_finish = session;
                }
                SelectedEtfEncodeFinishProgress::Ready { encoded, .. } => {
                    break encoded
                        .into_parts()
                        .0
                        .iter()
                        .flat_map(|chunk| chunk.as_ref().iter().copied())
                        .collect();
                }
                SelectedEtfEncodeFinishProgress::Failed { error, .. } => {
                    panic!("unexpected child encode failure: {error:?}");
                }
            }
        };
        let child_body = Box::<[u8]>::from(&child_bytes[1..]);

        let mut stream =
            SelectedEtfEncodeStream::new(SelectedEtfEncodeOptions::otp_default(), usize::MAX);
        stream.push(Event::BeginStreamingList).unwrap();
        stream.push(Event::Small(1)).unwrap();
        stream
            .push_preencoded_owned_body(vec![EncodedEtfChunk::from(child_body)])
            .unwrap();
        stream.push(Event::Nil).unwrap();
        stream.push(Event::EndStreamingList { length: 2 }).unwrap();

        let mut finish = stream.finish().unwrap();
        loop {
            match finish.resume(1024) {
                SelectedEtfEncodeFinishProgress::Pending { session, .. } => finish = session,
                SelectedEtfEncodeFinishProgress::Ready { encoded, .. } => {
                    let (chunks, _) = encoded.into_parts();
                    let bytes: Vec<u8> = chunks
                        .iter()
                        .flat_map(|chunk| chunk.as_ref().iter().copied())
                        .collect();
                    assert_eq!(bytes.first().copied(), Some(VERSION_BYTE));
                    assert_eq!(
                        erly_etf::decode_term(&bytes[1..]).unwrap(),
                        (
                            erly_etf::Term::List {
                                elements: vec![
                                    erly_etf::Term::SmallInteger(1),
                                    erly_etf::Term::SmallInteger(7),
                                ],
                                tail: Box::new(erly_etf::Term::Nil),
                            },
                            &[][..]
                        )
                    );
                    break;
                }
                SelectedEtfEncodeFinishProgress::Failed { error, .. } => {
                    panic!("failed: {error:?}");
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "selected_encode_perf.rs"]
mod perf;
