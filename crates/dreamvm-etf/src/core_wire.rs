#![forbid(unsafe_code)]

//! Zero-AST `term_to_binary/1,2` and `binary_to_term/1,2` directly over
//! `dreamvm-core-heap::etf_wire` (`TurnRead` / `HeapMut` / `DetachedEtfSlab`).
//!
//! Supports OTP `compressed` (`0..=9` zlib tag `80`), `minor_version` (`0 | 1 | 2`),
//! `deterministic`, `local` (`TAG_LOCAL_EXT` `121`), `safe`, `used`, and strict
//! `MAX_DECOMPRESSED_ETF_BYTES` zip-bomb protection without allocating any
//! intermediate `erly_etf::Term` AST.

use std::borrow::Cow;
use std::io::Read;

use dreamvm_core_heap::compare::{BeamCmpCursor, MapPairsCursor, beam_cmp_in_source};
use dreamvm_core_heap::etf_wire::{
    DetachedEtfSlab, ETF_VERSION_MAGIC, EXT_KIND_PID, EXT_KIND_PORT, EXT_KIND_REF,
    EXT_REF_NODE_SLOT_MASK, EtfContext, EtfDecodeErr, EtfDecodeOpts, EtfEncodeErr, ExportEntries,
    IovecMark, LocalFunDecoder, LocalFunEncoder, LocalFunWireMeta, MAX_ATOM_CHARACTERS,
    MAX_BIGINT_BYTES, MAX_ETF_BYTES, MAX_ETF_CONTAINERS, MAX_LOCAL_EXT_NESTING, MAX_REF_IDS,
    RawWordSource, ResolveLocalFunFn, ScalarPair, TAG_ATOM_EXT, TAG_ATOM_UTF8_EXT, TAG_BINARY_EXT,
    TAG_BIT_BINARY_EXT, TAG_EXPORT_EXT, TAG_FLOAT_EXT, TAG_INTEGER_EXT, TAG_LARGE_BIG_EXT,
    TAG_LARGE_TUPLE_EXT, TAG_LIST_EXT, TAG_MAP_EXT, TAG_NEW_FLOAT_EXT, TAG_NEW_FUN_EXT,
    TAG_NEW_PID_EXT, TAG_NEW_PORT_EXT, TAG_NEW_REFERENCE_EXT, TAG_NEWER_REFERENCE_EXT, TAG_NIL_EXT,
    TAG_PID_EXT, TAG_PORT_EXT, TAG_RECORD_EXT, TAG_REFERENCE_EXT, TAG_SMALL_ATOM_EXT,
    TAG_SMALL_ATOM_UTF8_EXT, TAG_SMALL_BIG_EXT, TAG_SMALL_INTEGER_EXT, TAG_SMALL_TUPLE_EXT,
    TAG_STRING_EXT, TAG_V4_PORT_EXT, decode_etf_fast_probe, decode_etf_v131_to_detached_checked,
    decode_etf_v131_to_heap_checked, encode_etf_fast_probe, local_ext_prefix_len,
    local_ref_wire_numbers, read_bitstring,
};
use dreamvm_core_heap::region::{HeapMut, pack_bytes_le_into_proc_vec};
use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_EXT_FUN, CLOSURE_FLAG_WIRE_FUN, EMPTY_TUPLE_RAW, HDR_BIG_INT,
    HDR_CLOSURE, HDR_COLD_HANDLE, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE,
    HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_NATIVE_REC, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    HDR_TUPLE, HeaderWord, NIL_RAW, NodeSlot, RawWord, SMALL_MAX, SMALL_MIN, SPACE_DETACHED,
    TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

use crate::SelectedBlockHash;

/// ETF zlib-compressed term wrapper tag (`80`).
pub const TAG_COMPRESSED: u8 = 80;

pub use dreamvm_core_heap::etf_wire::TAG_LOCAL_EXT;

/// Default zip-bomb cap on declared and actual decompressed ETF payload size (`64 MiB`).
pub const MAX_DECOMPRESSED_ETF_BYTES: usize = 64 * 1024 * 1024;

/// Supported OTP `term_to_binary/2` minor versions for the wire encoder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoreMinorVersion {
    /// Minor version 0: as version 1, with floats as 31-byte `FLOAT_EXT` text.
    V0,
    /// Legacy minor version 1: latin-1 `ATOM_EXT` when representable, IEEE-754 `NEW_FLOAT_EXT`.
    V1,
    /// Modern default minor version 2: UTF-8 atoms and `NEW_FLOAT_EXT`.
    #[default]
    V2,
}

/// Options accepted by [`term_to_binary_with_opts`] (`erlang:term_to_binary/2`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoreTermToBinaryOpts {
    /// Optional zlib compression level (`0..=9`); `None` or `Some(0)` skips zlib framing.
    pub compressed: Option<u8>,
    /// ETF atom/float encoding minor version (`0`, `1` or `2`).
    pub minor_version: CoreMinorVersion,
    /// Sort map keys in deterministic BEAM term order.
    pub deterministic: bool,
    /// Wrap the encoded body with `TAG_LOCAL_EXT` (`121`) and a 32-bit block hash.
    pub local: bool,
    /// Incarnation seed used for `TAG_LOCAL_EXT` hashing when `local` is `true`.
    pub local_hash_seed: u32,
}

/// The `TAG_LOCAL_EXT` hash seed of a node incarnation with `creation`: what a
/// `term_to_binary(T, [local])` encoding hashes with, and what decoding it checks.
#[must_use]
pub const fn local_hash_seed(creation: u32) -> u32 {
    creation ^ 0x2905_D2EA
}

/// Options accepted by `binary_to_term/2` (`erlang:binary_to_term/2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoreBinaryToTermOpts {
    /// Reject unknown atoms and remote node identities (`badarg`).
    pub safe: bool,
    /// Return `{Term, BytesUsed}` semantics when requested by the caller.
    pub used: bool,
    /// Zip-bomb ceiling enforced on both declared and actual inflated byte counts.
    pub max_decompressed_bytes: usize,
    /// Maximum nested container count admitted during decode.
    pub max_containers: usize,
    /// Incarnation seed required to validate `TAG_LOCAL_EXT` (`121`), or `None` to reject it.
    pub local_hash_seed: Option<u32>,
}

impl Default for CoreBinaryToTermOpts {
    fn default() -> Self {
        Self {
            safe: false,
            used: false,
            max_decompressed_bytes: MAX_DECOMPRESSED_ETF_BYTES,
            max_containers: MAX_ETF_CONTAINERS,
            local_hash_seed: None,
        }
    }
}

/// Decoded heap term root and exact input byte span consumed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CoreDecodedTerm {
    /// Decoded root `RawWord` in the target heap or slab.
    pub root: RawWord,
    /// Exact number of bytes consumed from the caller's input slice.
    pub bytes_consumed: usize,
}

/// Typed failure surface for [`term_to_binary_with_opts`] and `binary_to_term`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreEtfErr {
    /// Invalid option value or forbidden option combination (e.g. `deterministic` + `local`).
    BadOption,
    /// Malformed term, invalid ETF tag, unknown safe atom, or truncated input.
    BadArg,
    /// System limit, full atom table, or zip-bomb decompression cap exceeded.
    SystemLimit,
    /// Unknown local atom index referenced during encode.
    UnknownAtom(u32),
    /// Unknown remote node slot referenced during encode.
    UnknownNode(u32),
    /// Term variant is not supported on the wire (e.g. unresolved closure).
    UnsupportedTerm,
    /// Zlib compression or decompression failed.
    ZlibError,
}

impl core::fmt::Display for CoreEtfErr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadOption => f.write_str("invalid term_to_binary/binary_to_term option"),
            Self::BadArg => f.write_str("invalid ETF term or malformed wire bytes"),
            Self::SystemLimit => f.write_str("ETF system or decompression size limit exceeded"),
            Self::UnknownAtom(id) => write!(f, "unknown atom id {id}"),
            Self::UnknownNode(slot) => write!(f, "unknown node slot {slot}"),
            Self::UnsupportedTerm => f.write_str("unsupported term shape for ETF encode"),
            Self::ZlibError => f.write_str("zlib compression or decompression failed"),
        }
    }
}

impl std::error::Error for CoreEtfErr {}

impl From<EtfEncodeErr> for CoreEtfErr {
    fn from(err: EtfEncodeErr) -> Self {
        match err {
            EtfEncodeErr::BadTerm => Self::BadArg,
            EtfEncodeErr::UnknownAtom(id) => Self::UnknownAtom(id),
            EtfEncodeErr::UnknownNode(slot) => Self::UnknownNode(slot),
            EtfEncodeErr::SystemLimit => Self::SystemLimit,
            EtfEncodeErr::UnsupportedTerm => Self::UnsupportedTerm,
        }
    }
}

impl From<EtfDecodeErr> for CoreEtfErr {
    fn from(err: EtfDecodeErr) -> Self {
        match err {
            EtfDecodeErr::SystemLimit => Self::SystemLimit,
            EtfDecodeErr::InvalidVersion(_)
            | EtfDecodeErr::Truncated
            | EtfDecodeErr::BadArg
            | EtfDecodeErr::UnsupportedTag(_)
            | EtfDecodeErr::UnknownCacheSlot(_)
            | EtfDecodeErr::BadFraming => Self::BadArg,
        }
    }
}

// ============================================================================
// 0-`sret`, 0-`panic_bounds_check` Hot Probes
// ============================================================================

/// Zero-`sret`, zero-bounds-panic fast encoder probe for immediate ETF terms (`Small`, `[]`, `{}`).
///
/// Returns `ScalarPair { lo: written_len, hi: 1 }` on hit, `{ lo: 0, hi: 0 }` on miss/overflow.
#[inline(never)]
pub fn core_term_to_binary_fast_probe(word: RawWord, out: &mut [u8]) -> ScalarPair {
    encode_etf_fast_probe(word, out)
}

/// Zero-`sret`, zero-bounds-panic fast decoder probe for immediate ETF terms (`Small`, `[]`, `{}`).
///
/// Returns `ScalarPair { lo: raw_word, hi: bytes_consumed }` on hit, `{ lo: 0, hi: 0 }` on miss.
#[inline(never)]
pub fn core_binary_to_term_fast_probe(bytes: &[u8]) -> ScalarPair {
    decode_etf_fast_probe(bytes)
}

/// Zero-`sret`, zero-bounds-panic probe for compressed `[131, 80, declared_len: u32 BE, ...]` header.
///
/// Returns `ScalarPair { lo: declared_len, hi: 1 }` when `1 <= declared_len <= max_decompressed`,
/// `ScalarPair { lo: declared_len, hi: 2 }` when `declared_len > max_decompressed`,
/// or `ScalarPair { lo: 0, hi: 0 }` when not a valid non-zero tag-80 header.
#[inline(never)]
pub fn core_compressed_header_probe(bytes: &[u8], max_decompressed: usize) -> ScalarPair {
    let Some((hdr, _)) = bytes.split_first_chunk::<6>() else {
        return ScalarPair { lo: 0, hi: 0 };
    };
    if hdr[0] != ETF_VERSION_MAGIC || hdr[1] != TAG_COMPRESSED {
        return ScalarPair { lo: 0, hi: 0 };
    }
    let declared = u32::from_be_bytes([hdr[2], hdr[3], hdr[4], hdr[5]]) as usize;
    if declared == 0 {
        ScalarPair { lo: 0, hi: 0 }
    } else if declared > max_decompressed {
        ScalarPair {
            lo: declared as u64,
            hi: 2,
        }
    } else {
        ScalarPair {
            lo: declared as u64,
            hi: 1,
        }
    }
}

// ============================================================================
// `term_to_binary/1,2` (Zero-AST over `RawWordSource`)
// ============================================================================

/// Encodes `root` from `src` (`TurnRead` or `&HeapMut`) using default OTP options (`minor_version: 2`).
///
/// # Errors
/// Returns [`CoreEtfErr`] if `root` contains invalid terms or exceeds encoding limits.
pub fn term_to_binary(
    src: &impl RawWordSource,
    root: RawWord,
    ctx: EtfContext<'_>,
) -> Result<Vec<u8>, CoreEtfErr> {
    term_to_binary_with_opts(src, root, ctx, CoreTermToBinaryOpts::default())
}

/// Encodes `root` from `src` (`TurnRead` or `&HeapMut`) with OTP `term_to_binary/2` options.
///
/// # Errors
/// Returns [`CoreEtfErr`] if options are invalid or `root` cannot be encoded.
pub fn term_to_binary_with_opts(
    src: &impl RawWordSource,
    root: RawWord,
    ctx: EtfContext<'_>,
    opts: CoreTermToBinaryOpts,
) -> Result<Vec<u8>, CoreEtfErr> {
    term_to_binary_with_funs(src, root, ctx, opts, None)
}

/// Length of the last iovec piece of a `local` body when the body's final
/// partial 12-byte block spans more than that piece, else `None` (the flat hash).
///
/// The pieces are the stretches between referenced payloads and the payloads
/// themselves, after the `LOCAL_EXT` prefix (which ends at `body_start`).
fn last_iovec_fragment(body_len: usize, body_start: usize, marks: &[IovecMark]) -> Option<usize> {
    let last_piece = marks.last().map(|mark| {
        let end = mark.start + mark.len - body_start;
        if end < body_len {
            body_len - end
        } else {
            mark.len
        }
    })?;
    let partial_block = body_len % 12;
    (partial_block > last_piece).then_some(last_piece)
}

/// A `term_to_iovec` encoding: the bytes `term_to_binary` would produce, and the
/// binary payloads inside them that an iovec references instead of copying.
#[derive(Debug)]
pub struct CoreIovecEncoding {
    /// The complete encoding.
    pub bytes: Vec<u8>,
    /// Payloads to reference from their source binaries, in encoding order.
    pub referenced: Vec<IovecMark>,
    /// Bytes that form the `LOCAL_EXT` prefix (`131, 121, Hash`): 6, or 0.
    pub prefix_len: usize,
}

/// Encodes like [`term_to_binary_with_funs`] and also reports the payloads an
/// iovec can reference. An encoding that compression shrank is one block, so none
/// are reported.
///
/// # Errors
/// Returns [`CoreEtfErr`] under the conditions of [`term_to_binary_with_funs`].
pub fn term_to_iovec_with_funs(
    src: &impl RawWordSource,
    root: RawWord,
    ctx: EtfContext<'_>,
    opts: CoreTermToBinaryOpts,
    resolve_fun: Option<ResolveLocalFunFn<'_>>,
) -> Result<CoreIovecEncoding, CoreEtfErr> {
    let mut enc = CoreTermEncoder::new(root, opts, true)?;
    let _ = enc.step_chunk(src, ctx, resolve_fun, usize::MAX, usize::MAX)?;
    enc.finish()
}

/// Encodes `root` from `src` (`TurnRead` or `&HeapMut`) with OTP `term_to_binary/2` options
/// and an optional native BEAM closure resolver (`resolve_fun`).
///
/// # Errors
/// Returns [`CoreEtfErr`] if options are invalid or `root` cannot be encoded.
pub fn term_to_binary_with_funs(
    src: &impl RawWordSource,
    root: RawWord,
    ctx: EtfContext<'_>,
    opts: CoreTermToBinaryOpts,
    resolve_fun: Option<ResolveLocalFunFn<'_>>,
) -> Result<Vec<u8>, CoreEtfErr> {
    let mut enc = CoreTermEncoder::new(root, opts, false)?;
    let _ = enc.step_chunk(src, ctx, resolve_fun, usize::MAX, usize::MAX)?;
    Ok(enc.finish()?.bytes)
}

/// Step outcome from [`CoreTermEncoder::step_chunk`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreEncodeStep {
    /// Work remains; caller may suspend and resume on a later turn.
    Paused,
    /// The encoding is complete, hashed and compressed; call [`CoreTermEncoder::finish`].
    Done,
}

/// Explicit GC-safe workstack encoder for `term_to_binary/1,2` and
/// `term_to_iovec/1,2`.
///
/// The encoder keeps its heap words itself. A collection between two
/// [`Self::step_chunk`] calls relocates them through [`Self::visit_roots`]. An error
/// is final. It drops everything the encoder holds, and every later call returns it
/// again.
pub struct CoreTermEncoder {
    opts: CoreTermToBinaryOpts,
    iovec: bool,
    body_start: usize,
    state: EncoderState,
    out: Vec<u8>,
    referenced: Vec<IovecMark>,
    work: EncodeWork,
}

/// The containers being encoded, with every heap word they hold.
#[derive(Default)]
struct EncodeWork {
    frames: Vec<EncodeFrame>,
    words: Vec<RawWord>,
    /// The pairs of each map being encoded, innermost last.
    open_maps: Vec<Vec<RawWord>>,
    /// The map whose pairs are being collected.
    collecting: Option<MapPairsCursor>,
    /// Sorts a `deterministic` map's pairs.
    sorter: BeamCmpCursor,
}

enum EncoderState {
    Encoding,
    /// Hashes the first `cursor` bytes of the body for the `LOCAL_EXT` prefix.
    Hashing {
        cursor: usize,
        hasher: SelectedBlockHash,
    },
    Compressing(Deflate),
    Completed(CoreIovecEncoding),
    Failed(CoreEtfErr),
    Consumed,
}

/// A compressed frame being written.
struct Deflate {
    compressor: Compress,
    /// The `131, 80, Size` header and the stream so far.
    frame: Vec<u8>,
    /// Length of the longest stream worth keeping.
    max_stream: usize,
    /// The last of the input is in: zlib takes nothing but `Finish` from here on.
    finishing: bool,
}

enum EncodeFrame {
    /// Pop one term from `words` and encode it.
    Term,
    /// Scan the list at `words[top - 1]` from the cell at `words[top]` on, having
    /// seen `count` cells. While all were bytes, they are in `out` as a `STRING_EXT`
    /// at `start`.
    CountList {
        start: usize,
        count: u32,
        string: bool,
    },
    /// Pop one list spine cursor from `words`.
    ListSpine,
    /// Peek top of `words` as tuple word, encode `next`, pop when finished.
    TupleElems { next: usize, arity: usize },
    /// Collect a trie node of `collecting`.
    CollectHamt,
    /// Sort the pairs in `sorter`.
    SortMap,
    /// Encode the last open map's keys and values from word `next` on.
    MapPairs { next: usize },
    /// Copy the binary at the top of `words` from payload byte `pos` to `len`.
    CopyBinary { pos: usize, len: usize },
    /// Patch the 4-byte `NEW_FUN_EXT` size at `size_offset`.
    PatchNewFunSize { size_offset: usize },
}

/// Work done against one [`CoreTermEncoder::step_chunk`] call's budget.
struct StepBudget {
    bytes: usize,
    nodes: usize,
    max_bytes: usize,
    max_nodes: usize,
    started: bool,
}

impl StepBudget {
    /// Whether to stop before the next step. A call always takes at least one.
    #[inline]
    fn pauses(&mut self) -> bool {
        core::mem::replace(&mut self.started, true) && self.is_spent(0)
    }

    /// Whether nothing is left once `bytes` more are billed.
    #[inline]
    fn is_spent(&self, bytes: usize) -> bool {
        self.nodes >= self.max_nodes || self.bytes.saturating_add(bytes) >= self.max_bytes
    }

    fn bytes_left(&self) -> usize {
        self.max_bytes.saturating_sub(self.bytes).max(1)
    }

    fn nodes_left(&self) -> usize {
        self.max_nodes.saturating_sub(self.nodes).max(1)
    }
}

/// Binaries longer than this are copied in slices and, when aligned, referenced in an
/// iovec.
const IOVEC_REF_MIN_BYTES: usize = 64;

/// List cells scanned for the price of one encoded node.
const LIST_CELLS_PER_NODE: usize = 8;

/// Pairs of a map sorted in one step when no key needs following. A flatmap's most.
const DIRECT_SORT_PAIRS: usize = 32;

/// Input and output of one zlib call. Fixed, so that how the work was sliced
/// never shows in the compressed bytes.
const DEFLATE_CHUNK_BYTES: usize = 4096;

/// Length of a compressed frame's `131, 80, Size` header.
const COMPRESSED_HEADER_BYTES: usize = 6;

impl CoreTermEncoder {
    /// Initializes a single-pass ETF encoder for `root`.
    ///
    /// # Errors
    /// Returns [`CoreEtfErr::BadOption`] for invalid compression level or
    /// incompatible option combinations (`deterministic` + `local`).
    pub fn new(root: RawWord, opts: CoreTermToBinaryOpts, iovec: bool) -> Result<Self, CoreEtfErr> {
        if let Some(level) = opts.compressed
            && level > 9
        {
            return Err(CoreEtfErr::BadOption);
        }
        if opts.deterministic && opts.local {
            return Err(CoreEtfErr::BadOption);
        }
        let mut out = Vec::with_capacity(64);
        let body_start = if opts.local {
            out.extend_from_slice(&[ETF_VERSION_MAGIC, TAG_LOCAL_EXT, 0, 0, 0, 0]);
            6usize
        } else {
            out.push(ETF_VERSION_MAGIC);
            1usize
        };
        Ok(Self {
            opts,
            iovec,
            body_start,
            state: EncoderState::Encoding,
            out,
            referenced: Vec::new(),
            work: EncodeWork {
                frames: vec![EncodeFrame::Term],
                words: vec![root],
                ..EncodeWork::default()
            },
        })
    }

    /// Visits every heap [`RawWord`] the encoder holds, for a collection to relocate.
    pub fn visit_roots(&mut self, visit: &mut dyn FnMut(&mut RawWord)) {
        let marks = match &mut self.state {
            EncoderState::Completed(encoding) => &mut encoding.referenced,
            _ => &mut self.referenced,
        };
        for mark in marks {
            visit(&mut mark.source);
        }
        for words in core::iter::once(&mut self.work.words).chain(&mut self.work.open_maps) {
            words.iter_mut().for_each(&mut *visit);
        }
        if let Some(map) = &mut self.work.collecting {
            map.visit_roots(visit);
        }
        self.work.sorter.visit_roots(visit);
    }

    /// Drops all work and makes `err` the answer to every later call.
    fn fail(&mut self, err: CoreEtfErr) {
        self.state = EncoderState::Failed(err);
        self.work = EncodeWork::default();
        self.out = Vec::new();
        self.referenced = Vec::new();
    }

    /// Works until `max_bytes` bytes or `max_nodes` nodes are spent, returning
    /// `(step, bytes_spent, nodes_spent)`.
    ///
    /// Bytes are those written, compared in binaries, hashed, and fed to or produced
    /// by zlib. Nodes are terms encoded, map nodes collected, map sort steps and
    /// groups of scanned list cells. The budget is checked between steps. The steps
    /// that can pass it are one small term (a number, atom, identity, binary of up to
    /// 64 bytes, or the head of a fun or record), one list scan and one 4 KiB zlib
    /// call.
    ///
    /// # Errors
    /// Returns [`CoreEtfErr`] on invalid terms, unknown atoms/nodes, or limits, and
    /// [`CoreEtfErr::BadArg`] after [`Self::finish`] took the encoding.
    pub fn step_chunk(
        &mut self,
        src: &impl RawWordSource,
        ctx: EtfContext<'_>,
        resolve_fun: Option<ResolveLocalFunFn<'_>>,
        max_bytes: usize,
        max_nodes: usize,
    ) -> Result<(CoreEncodeStep, usize, usize), CoreEtfErr> {
        let mut budget = StepBudget {
            bytes: 0,
            nodes: 0,
            max_bytes,
            max_nodes,
            started: false,
        };
        match self.run(src, ctx, resolve_fun, &mut budget) {
            Ok(step) => Ok((step, budget.bytes, budget.nodes)),
            Err(err) => {
                self.fail(err);
                Err(err)
            }
        }
    }

    fn run(
        &mut self,
        src: &impl RawWordSource,
        ctx: EtfContext<'_>,
        resolve_fun: Option<ResolveLocalFunFn<'_>>,
        budget: &mut StepBudget,
    ) -> Result<CoreEncodeStep, CoreEtfErr> {
        loop {
            match &self.state {
                EncoderState::Completed(_) => return Ok(CoreEncodeStep::Done),
                EncoderState::Failed(err) => return Err(*err),
                EncoderState::Consumed => return Err(CoreEtfErr::BadArg),
                EncoderState::Encoding => {
                    while !self.work.frames.is_empty() {
                        if budget.pauses() {
                            return Ok(CoreEncodeStep::Paused);
                        }
                        self.encode_step(src, ctx, resolve_fun, budget)?;
                    }
                    self.end_encoding()?;
                }
                EncoderState::Hashing { .. } => {
                    if budget.pauses() {
                        return Ok(CoreEncodeStep::Paused);
                    }
                    self.hash_step(budget)?;
                }
                EncoderState::Compressing(_) => {
                    if budget.pauses() {
                        return Ok(CoreEncodeStep::Paused);
                    }
                    self.compress_step(budget)?;
                }
            }
        }
    }

    fn end_encoding(&mut self) -> Result<(), CoreEtfErr> {
        if !self.opts.local {
            return self.start_compressing();
        }
        let body_len = self.out.len() - self.body_start;
        self.state = EncoderState::Hashing {
            cursor: 0,
            hasher: SelectedBlockHash::new(self.opts.local_hash_seed, body_len),
        };
        Ok(())
    }

    fn hash_step(&mut self, budget: &mut StepBudget) -> Result<(), CoreEtfErr> {
        let EncoderState::Hashing { cursor, hasher } = &mut self.state else {
            return Err(CoreEtfErr::BadArg);
        };
        let body = self.out.get(self.body_start..).ok_or(CoreEtfErr::BadArg)?;
        let rest = body.get(*cursor..).ok_or(CoreEtfErr::BadArg)?;
        let chunk = &rest[..rest.len().min(budget.bytes_left())];
        hasher.push(chunk);
        *cursor += chunk.len();
        budget.bytes += chunk.len();
        if *cursor < body.len() {
            return Ok(());
        }
        let digest = hasher
            .finish_with_last_iov_segment_len(last_iovec_fragment(
                body.len(),
                self.body_start,
                &self.referenced,
            ))
            .ok_or(CoreEtfErr::BadArg)?;
        self.out
            .get_mut(2..6)
            .ok_or(CoreEtfErr::BadArg)?
            .copy_from_slice(&digest.to_be_bytes());
        self.start_compressing()
    }

    fn start_compressing(&mut self) -> Result<(), CoreEtfErr> {
        let level = self.opts.compressed.unwrap_or(0);
        let body_len = self.out.len() - 1;
        if level == 0 || body_len < 5 {
            self.complete_plain();
            return Ok(());
        }
        let declared_len = u32::try_from(body_len).map_err(|_| CoreEtfErr::SystemLimit)?;
        let mut frame = vec![ETF_VERSION_MAGIC, TAG_COMPRESSED];
        frame.extend_from_slice(&declared_len.to_be_bytes());
        self.state = EncoderState::Compressing(Deflate {
            compressor: Compress::new(Compression::new(u32::from(level)), true),
            frame,
            // The frame must not outgrow the plain encoding.
            max_stream: body_len - 5,
            finishing: false,
        });
        Ok(())
    }

    fn compress_step(&mut self, budget: &mut StepBudget) -> Result<(), CoreEtfErr> {
        let EncoderState::Compressing(deflate) = &mut self.state else {
            return Err(CoreEtfErr::BadArg);
        };
        let compressor = &mut deflate.compressor;
        let (in_before, out_before) = (compressor.total_in(), compressor.total_out());
        let input = usize::try_from(in_before)
            .ok()
            .and_then(|pos| self.out.get(1 + pos..))
            .ok_or(CoreEtfErr::BadArg)?;
        let room = (COMPRESSED_HEADER_BYTES + deflate.max_stream)
            .checked_sub(deflate.frame.len())
            .ok_or(CoreEtfErr::BadArg)?;
        let mut chunk = [0u8; DEFLATE_CHUNK_BYTES];
        deflate.finishing |= input.len() <= DEFLATE_CHUNK_BYTES;
        let status = compressor.compress(
            &input[..input.len().min(DEFLATE_CHUNK_BYTES)],
            &mut chunk[..room.min(DEFLATE_CHUNK_BYTES)],
            if deflate.finishing {
                FlushCompress::Finish
            } else {
                FlushCompress::None
            },
        );
        let consumed = (compressor.total_in() - in_before) as usize;
        let produced = (compressor.total_out() - out_before) as usize;
        deflate.frame.extend_from_slice(&chunk[..produced]);
        budget.bytes += consumed.max(produced).max(1);
        match status {
            Ok(Status::StreamEnd) => {
                let bytes = core::mem::take(&mut deflate.frame);
                self.complete(CoreIovecEncoding {
                    bytes,
                    referenced: Vec::new(),
                    prefix_len: 0,
                });
            }
            Ok(_) if produced < room && consumed + produced > 0 => {}
            // Compression does not pay (or failed): keep the plain encoding.
            _ => self.complete_plain(),
        }
        Ok(())
    }

    fn complete_plain(&mut self) {
        let encoding = CoreIovecEncoding {
            bytes: core::mem::take(&mut self.out),
            referenced: core::mem::take(&mut self.referenced),
            prefix_len: if self.opts.local { 6 } else { 0 },
        };
        self.complete(encoding);
    }

    fn complete(&mut self, encoding: CoreIovecEncoding) {
        self.state = EncoderState::Completed(encoding);
        self.out = Vec::new();
        self.referenced = Vec::new();
    }

    /// Takes the encoding once [`Self::step_chunk`] has returned
    /// [`CoreEncodeStep::Done`].
    ///
    /// # Errors
    /// Returns the error the encoding failed with, or [`CoreEtfErr::BadArg`] when it is
    /// not done yet or was already taken.
    pub fn finish(&mut self) -> Result<CoreIovecEncoding, CoreEtfErr> {
        match core::mem::replace(&mut self.state, EncoderState::Consumed) {
            EncoderState::Completed(encoding) => Ok(encoding),
            state => {
                let err = match &state {
                    EncoderState::Failed(err) => *err,
                    _ => CoreEtfErr::BadArg,
                };
                self.state = state;
                Err(err)
            }
        }
    }

    /// Takes one step of the top frame.
    fn encode_step(
        &mut self,
        src: &impl RawWordSource,
        ctx: EtfContext<'_>,
        resolve_fun: Option<ResolveLocalFunFn<'_>>,
        budget: &mut StepBudget,
    ) -> Result<(), CoreEtfErr> {
        let written = self.out.len();
        let minor_version = self.opts.minor_version;
        let sort_atoms = self.sort_atoms(ctx);
        let work = &mut self.work;
        match work.frames.pop().ok_or(CoreEtfErr::BadArg)? {
            EncodeFrame::Term => {
                let w = work.words.pop().ok_or(CoreEtfErr::BadArg)?;
                self.encode_one_term(src, w, ctx, resolve_fun, budget)?;
            }
            EncodeFrame::CountList {
                start,
                count,
                string,
            } => {
                let cur = work.words.pop().ok_or(CoreEtfErr::BadArg)?;
                work.count_list(src, cur, (start, count, string), &mut self.out, budget)?;
            }
            EncodeFrame::ListSpine => {
                let mut cur = work.words.pop().ok_or(CoreEtfErr::BadArg)?;
                while is_cons_like(cur) {
                    let pair = read_cell(src, cur)?;
                    let leaf = encode_leaf(pair[0], ctx.atoms, minor_version, &mut self.out)?;
                    if leaf {
                        budget.nodes += 1;
                    }
                    if !leaf || budget.is_spent(self.out.len() - written) {
                        work.frames.push(EncodeFrame::ListSpine);
                        work.words.push(pair[1]);
                        if !leaf {
                            self.encode_one_term(src, pair[0], ctx, resolve_fun, budget)?;
                        }
                        budget.bytes += self.out.len() - written;
                        return Ok(());
                    }
                    cur = pair[1];
                }
                if cur.0 == NIL_RAW {
                    self.out.push(TAG_NIL_EXT);
                } else {
                    work.push_term(cur);
                }
            }
            EncodeFrame::TupleElems { next, arity } => {
                let tuple_word = *work.words.last().ok_or(CoreEtfErr::BadArg)?;
                let elems = src
                    .read_tail(tuple_word, TAG_TUPLE)
                    .and_then(|tail| tail.get(1..1 + arity))
                    .ok_or(CoreEtfErr::BadArg)?;
                let (at, elem) = encode_leaves(
                    elems,
                    next,
                    written,
                    (ctx.atoms, minor_version),
                    &mut self.out,
                    budget,
                )?;
                if at < arity {
                    work.frames
                        .push(EncodeFrame::TupleElems { next: at, arity });
                } else {
                    let _ = work.words.pop();
                }
                if let Some(elem) = elem {
                    self.encode_one_term(src, elem, ctx, resolve_fun, budget)?;
                }
            }
            EncodeFrame::MapPairs { next } => {
                let pairs = work.open_maps.last().ok_or(CoreEtfErr::BadArg)?;
                let (at, elem) = encode_leaves(
                    pairs,
                    next,
                    written,
                    (ctx.atoms, minor_version),
                    &mut self.out,
                    budget,
                )?;
                if at < pairs.len() {
                    work.frames.push(EncodeFrame::MapPairs { next: at });
                } else {
                    let _ = work.open_maps.pop();
                }
                if let Some(elem) = elem {
                    self.encode_one_term(src, elem, ctx, resolve_fun, budget)?;
                }
            }
            EncodeFrame::CollectHamt => {
                budget.nodes += 1;
                let mut map = work.collecting.take().ok_or(CoreEtfErr::BadArg)?;
                map.step(src).ok_or(CoreEtfErr::BadArg)?;
                work.collect_or_open(src, map, sort_atoms);
            }
            EncodeFrame::SortMap => {
                let (nodes, bytes) = (budget.nodes_left(), budget.bytes_left());
                let (mut fuel, mut byte_fuel) = (nodes, bytes);
                let sorted = work
                    .sorter
                    .step(src, Some(ctx.atoms), &mut fuel, &mut byte_fuel)
                    .is_some();
                budget.nodes += nodes - fuel;
                budget.bytes += bytes - byte_fuel;
                if sorted {
                    let pairs = work.sorter.take_sorted();
                    work.open_map(pairs);
                } else {
                    work.frames.push(EncodeFrame::SortMap);
                }
            }
            EncodeFrame::CopyBinary { pos, len } => {
                let w = *work.words.last().ok_or(CoreEtfErr::BadArg)?;
                let n = (len - pos).min(budget.bytes_left());
                BitsView::read(src, w)
                    .and_then(|bits| bits.append_bytes(pos, n, &mut self.out))
                    .ok_or(CoreEtfErr::BadArg)?;
                if pos + n < len {
                    work.frames
                        .push(EncodeFrame::CopyBinary { pos: pos + n, len });
                } else {
                    let _ = work.words.pop();
                }
            }
            EncodeFrame::PatchNewFunSize { size_offset } => {
                let byte_len = self
                    .out
                    .len()
                    .checked_sub(size_offset)
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or(CoreEtfErr::SystemLimit)?;
                let dst = self
                    .out
                    .get_mut(size_offset..size_offset + 4)
                    .ok_or(CoreEtfErr::BadArg)?;
                dst.copy_from_slice(&byte_len.to_be_bytes());
            }
        }
        // A list that turns out not to be a string takes its bytes back.
        budget.bytes += self.out.len().saturating_sub(written);
        Ok(())
    }

    /// The atom table to sort map keys with, if they are to be sorted.
    fn sort_atoms<'a>(&self, ctx: EtfContext<'a>) -> Option<&'a AtomTable> {
        self.opts.deterministic.then_some(ctx.atoms)
    }

    /// Encodes `w`, or its head with frames for the rest.
    fn encode_one_term(
        &mut self,
        src: &impl RawWordSource,
        w: RawWord,
        ctx: EtfContext<'_>,
        resolve_fun: Option<ResolveLocalFunFn<'_>>,
        budget: &mut StepBudget,
    ) -> Result<(), CoreEtfErr> {
        budget.nodes += 1;
        let sort_atoms = self.sort_atoms(ctx);
        let CoreTermToBinaryOpts {
            minor_version,
            local,
            ..
        } = self.opts;
        let out = &mut self.out;
        let work = &mut self.work;
        if encode_leaf(w, ctx.atoms, minor_version, out)? {
            return Ok(());
        }
        if w.0 == EMPTY_TUPLE_RAW {
            out.push(TAG_SMALL_TUPLE_EXT);
            out.push(0);
            return Ok(());
        }
        if let Some((local_pid_id, serial)) = w.local_pid_numbers() {
            out.push(TAG_NEW_PID_EXT);
            let creation = encode_local_node_core(ctx, local, minor_version, out)?;
            out.extend_from_slice(&local_pid_id.to_be_bytes());
            out.extend_from_slice(&serial.to_be_bytes());
            out.extend_from_slice(&creation.to_be_bytes());
            return Ok(());
        }
        if let Some(number) = w.as_port_number() {
            out.push(TAG_V4_PORT_EXT);
            let creation = encode_local_node_core(ctx, local, minor_version, out)?;
            out.extend_from_slice(&number.to_be_bytes());
            out.extend_from_slice(&creation.to_be_bytes());
            return Ok(());
        }
        if is_cons_like(w) {
            let start = out.len();
            out.extend_from_slice(&[TAG_STRING_EXT, 0, 0]);
            work.words.push(w);
            return work.count_list(src, w, (start, 0, true), out, budget);
        }
        if is_tuple_like(w) {
            let tail = src.read_tail(w, TAG_TUPLE).ok_or(CoreEtfErr::BadArg)?;
            let hdr = tail.first().ok_or(CoreEtfErr::BadArg)?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                return Err(CoreEtfErr::BadArg);
            }
            let arity = RawWord::header_payload(hdr);
            if arity == 0 {
                out.push(TAG_SMALL_TUPLE_EXT);
                out.push(0);
            } else {
                if let Ok(a8) = u8::try_from(arity) {
                    out.push(TAG_SMALL_TUPLE_EXT);
                    out.push(a8);
                } else if let Ok(a32) = u32::try_from(arity) {
                    out.push(TAG_LARGE_TUPLE_EXT);
                    out.extend_from_slice(&a32.to_be_bytes());
                } else {
                    return Err(CoreEtfErr::SystemLimit);
                }
                if tail.get(1..1 + arity).is_none() {
                    return Err(CoreEtfErr::BadArg);
                }
                work.frames.push(EncodeFrame::TupleElems { next: 0, arity });
                work.words.push(w);
            }
            return Ok(());
        }
        if is_boxed_like(w) {
            let tail = src.read_tail(w, TAG_BOXED).ok_or(CoreEtfErr::BadArg)?;
            let hdr = tail.first().ok_or(CoreEtfErr::BadArg)?.0;
            match hdr & HDR_SUBTAG_MASK {
                HDR_FLOAT => {
                    let bits = tail.get(1).ok_or(CoreEtfErr::BadArg)?.0;
                    if !f64::from_bits(bits).is_finite() {
                        return Err(CoreEtfErr::BadArg);
                    }
                    if minor_version == CoreMinorVersion::V0 {
                        out.push(TAG_FLOAT_EXT);
                        out.extend_from_slice(&float_ext_text(f64::from_bits(bits)));
                    } else {
                        out.push(TAG_NEW_FLOAT_EXT);
                        out.extend_from_slice(&bits.to_be_bytes());
                    }
                }
                HDR_BIG_INT => {
                    let limb_count = RawWord::header_payload(hdr);
                    let is_neg = ((hdr >> 7) & 1) != 0;
                    let limbs = tail.get(1..1 + limb_count).ok_or(CoreEtfErr::BadArg)?;
                    encode_bigint_v1(is_neg, limbs, out)?;
                }
                HDR_HEAP_BIN if RawWord::header_payload(hdr) <= IOVEC_REF_MIN_BYTES => {
                    let byte_len = RawWord::header_payload(hdr);
                    out.push(TAG_BINARY_EXT);
                    out.extend_from_slice(&(byte_len as u32).to_be_bytes());
                    BitsBacking::Packed(&tail[1..])
                        .append(0, byte_len, out)
                        .ok_or(CoreEtfErr::BadArg)?;
                }
                // A longer heap binary is a literal, which is one whatever its size.
                subtag @ (HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN) => {
                    let bits = BitsView::read(src, w).ok_or(CoreEtfErr::BadArg)?;
                    let len = bits.bit_len.div_ceil(8);
                    let len32 = u32::try_from(len).map_err(|_| CoreEtfErr::SystemLimit)?;
                    let tail_bits = (bits.bit_len % 8) as u8;
                    if tail_bits == 0 {
                        out.push(TAG_BINARY_EXT);
                        out.extend_from_slice(&len32.to_be_bytes());
                    } else {
                        out.push(TAG_BIT_BINARY_EXT);
                        out.extend_from_slice(&len32.to_be_bytes());
                        out.push(tail_bits);
                    }
                    if len <= IOVEC_REF_MIN_BYTES {
                        bits.append_bytes(0, len, out).ok_or(CoreEtfErr::BadArg)?;
                    } else {
                        let aligned =
                            subtag != HDR_SUB_BIN || RawWord::sub_bin_rem_bits(hdr).1 == 0;
                        if self.iovec && tail_bits == 0 && aligned {
                            self.referenced.push(IovecMark {
                                start: out.len(),
                                len,
                                source: w,
                            });
                        }
                        out.reserve(len);
                        work.frames.push(EncodeFrame::CopyBinary { pos: 0, len });
                        work.words.push(w);
                    }
                }
                HDR_FLATMAP | HDR_HAMT_NODE => {
                    let map = MapPairsCursor::new(src, w).ok_or(CoreEtfErr::BadArg)?;
                    let len32 = u32::try_from(map.size()).map_err(|_| CoreEtfErr::SystemLimit)?;
                    out.push(TAG_MAP_EXT);
                    out.extend_from_slice(&len32.to_be_bytes());
                    work.collect_or_open(src, map, sort_atoms);
                }
                HDR_COLD_HANDLE => {
                    let word1 = tail.get(1).ok_or(CoreEtfErr::BadArg)?.0;
                    let numbers = local_ref_wire_numbers(hdr, word1);
                    out.push(TAG_NEWER_REFERENCE_EXT);
                    out.extend_from_slice(&3u16.to_be_bytes());
                    let creation = encode_local_node_core(ctx, local, minor_version, out)?;
                    out.extend_from_slice(&creation.to_be_bytes());
                    for number in numbers {
                        out.extend_from_slice(&number.to_be_bytes());
                    }
                }
                HDR_LOCAL_REF => {
                    let flags = HeaderWord(hdr).flags();
                    let word1 = tail.get(1).ok_or(CoreEtfErr::BadArg)?.0;
                    let [id0, id1, id2] = dreamvm_core_word::local_ref_numbers(
                        RawWord::header_payload(hdr) as u64,
                        word1,
                    );
                    let id_len = if flags == 0 {
                        3usize
                    } else {
                        usize::from(flags)
                    };
                    if id_len == 0 || id_len > MAX_REF_IDS {
                        return Err(CoreEtfErr::BadArg);
                    }
                    let mut ids = [id0, id1, id2, 0, 0];
                    if id_len > 3 {
                        let word2 = tail.get(2).ok_or(CoreEtfErr::BadArg)?.0;
                        ids[3] = word2 as u32;
                        ids[4] = (word2 >> 32) as u32;
                    }
                    out.push(TAG_NEWER_REFERENCE_EXT);
                    out.extend_from_slice(&(id_len as u16).to_be_bytes());
                    let creation = encode_local_node_core(ctx, local, minor_version, out)?;
                    out.extend_from_slice(&creation.to_be_bytes());
                    for &id_word in ids.iter().take(id_len) {
                        out.extend_from_slice(&id_word.to_be_bytes());
                    }
                }
                HDR_EXTERNAL_ID => {
                    let flags = HeaderWord(hdr).flags();
                    let kind = flags & 0b11;
                    let word1 = tail.get(1).ok_or(CoreEtfErr::BadArg)?.0;
                    let payload = RawWord::header_payload(hdr) as u64;
                    match kind {
                        EXT_KIND_PID => {
                            let slot = NodeSlot(payload as u32);
                            let (node_name, creation) = ctx
                                .nodes
                                .resolve(slot)
                                .ok_or(CoreEtfErr::UnknownNode(slot.0))?;
                            out.push(TAG_NEW_PID_EXT);
                            encode_atom_core_str(&node_name, minor_version, out)?;
                            out.extend_from_slice(&(word1 as u32).to_be_bytes());
                            out.extend_from_slice(&((word1 >> 32) as u32).to_be_bytes());
                            out.extend_from_slice(&creation.to_be_bytes());
                        }
                        EXT_KIND_PORT => {
                            let slot = NodeSlot(payload as u32);
                            let (node_name, creation) = ctx
                                .nodes
                                .resolve(slot)
                                .ok_or(CoreEtfErr::UnknownNode(slot.0))?;
                            out.push(TAG_V4_PORT_EXT);
                            encode_atom_core_str(&node_name, minor_version, out)?;
                            out.extend_from_slice(&word1.to_be_bytes());
                            out.extend_from_slice(&creation.to_be_bytes());
                        }
                        EXT_KIND_REF => {
                            if (flags & EXT_REF_FLAG_WIDE_CORE) != 0 {
                                let id_len = usize::from(
                                    (flags >> EXT_REF_LEN_SHIFT_CORE) & EXT_REF_LEN_MASK_CORE,
                                );
                                if id_len == 0 || id_len > MAX_REF_IDS {
                                    return Err(CoreEtfErr::BadArg);
                                }
                                let slot = NodeSlot(payload as u32);
                                let (node_name, creation) = ctx
                                    .nodes
                                    .resolve(slot)
                                    .ok_or(CoreEtfErr::UnknownNode(slot.0))?;
                                let mut ids = [word1 as u32, (word1 >> 32) as u32, 0, 0, 0];
                                if id_len > 2 {
                                    let word2 = tail.get(2).ok_or(CoreEtfErr::BadArg)?.0;
                                    ids[2] = word2 as u32;
                                    ids[3] = (word2 >> 32) as u32;
                                }
                                if id_len > 4 {
                                    let word3 = tail.get(3).ok_or(CoreEtfErr::BadArg)?.0;
                                    ids[4] = word3 as u32;
                                }
                                out.push(TAG_NEWER_REFERENCE_EXT);
                                out.extend_from_slice(&(id_len as u16).to_be_bytes());
                                encode_atom_core_str(&node_name, minor_version, out)?;
                                out.extend_from_slice(&creation.to_be_bytes());
                                for &id_word in ids.iter().take(id_len) {
                                    out.extend_from_slice(&id_word.to_be_bytes());
                                }
                            } else {
                                let slot = NodeSlot((payload & EXT_REF_NODE_SLOT_MASK) as u32);
                                let (node_name, creation) = ctx
                                    .nodes
                                    .resolve(slot)
                                    .ok_or(CoreEtfErr::UnknownNode(slot.0))?;
                                let len_bits = usize::from(
                                    (flags >> EXT_REF_LEN_SHIFT_CORE) & EXT_REF_LEN_MASK_CORE,
                                );
                                let id_len = if len_bits == 0 { 3 } else { len_bits };
                                if id_len > 3 {
                                    return Err(CoreEtfErr::BadArg);
                                }
                                let ids =
                                    [word1 as u32, (word1 >> 32) as u32, (payload >> 17) as u32];
                                out.push(TAG_NEWER_REFERENCE_EXT);
                                out.extend_from_slice(&(id_len as u16).to_be_bytes());
                                encode_atom_core_str(&node_name, minor_version, out)?;
                                out.extend_from_slice(&creation.to_be_bytes());
                                for &id_word in ids.iter().take(id_len) {
                                    out.extend_from_slice(&id_word.to_be_bytes());
                                }
                            }
                        }
                        _ => return Err(CoreEtfErr::BadArg),
                    }
                }
                HDR_CLOSURE => {
                    let flags = ((hdr >> 7) & 0xFF) as u8;
                    let payload = RawWord::header_payload(hdr);
                    let packed = tail.get(1).ok_or(CoreEtfErr::BadArg)?.0;
                    if (flags & CLOSURE_FLAG_EXT_FUN) != 0 {
                        let arity_w = tail.get(2).ok_or(CoreEtfErr::BadArg)?;
                        let arity = arity_w
                            .as_small()
                            .and_then(|v| u8::try_from(v).ok())
                            .ok_or(CoreEtfErr::BadArg)?;
                        out.push(TAG_EXPORT_EXT);
                        encode_atom_core_id((packed >> 32) as u32, ctx.atoms, minor_version, out)?;
                        encode_atom_core_id(packed as u32, ctx.atoms, minor_version, out)?;
                        out.push(TAG_SMALL_INTEGER_EXT);
                        out.push(arity);
                    } else if (flags & dreamvm_core_word::CLOSURE_FLAG_NATIVE_FUN) != 0 {
                        if payload != 1 {
                            return Err(CoreEtfErr::BadArg);
                        }
                        let m_atom = (packed >> 32) as u32;
                        let arity = (packed & 0xFF) as u8;
                        let fv = *tail.get(2).ok_or(CoreEtfErr::BadArg)?;
                        let creator_w = resolve_fun
                            .and_then(LocalFunEncoder::creator)
                            .unwrap_or_else(|| RawWord::local_pid(0, 1, 0));
                        out.push(TAG_NEW_FUN_EXT);
                        let size_offset = out.len();
                        out.extend_from_slice(&[0u8; 4]);
                        out.push(arity);
                        out.extend_from_slice(&dreamvm_core_word::NATIVE_FUN_WIRE_MAGIC);
                        out.extend_from_slice(&0u32.to_be_bytes());
                        out.extend_from_slice(&1u32.to_be_bytes());
                        encode_atom_core_id(m_atom, ctx.atoms, minor_version, out)?;
                        encode_small_i64_v1(i64::from(arity), out);
                        encode_small_i64_v1(0, out);
                        work.frames
                            .push(EncodeFrame::PatchNewFunSize { size_offset });
                        work.push_term(fv);
                        work.push_term(creator_w);
                    } else if (flags & CLOSURE_FLAG_WIRE_FUN) != 0 {
                        if payload < 4 {
                            return Err(CoreEtfErr::BadArg);
                        }
                        let env_len = payload - 4;
                        let index = (packed >> 32) as u32;
                        let m_atom = packed as u32;
                        let meta0 = tail
                            .get(2)
                            .and_then(|w| w.as_small())
                            .ok_or(CoreEtfErr::BadArg)?;
                        let arity = ((meta0 >> 32) & 0xFF) as u8;
                        let old_index = (meta0 as u32) as i32;
                        let old_uniq =
                            tail.get(3)
                                .and_then(|w| w.as_small())
                                .ok_or(CoreEtfErr::BadArg)? as i32;
                        let uniq_w = *tail.get(4).ok_or(CoreEtfErr::BadArg)?;
                        let uniq = read_exact_16_bytes(src, uniq_w)?;
                        let creator_w = resolve_fun
                            .and_then(LocalFunEncoder::creator)
                            .unwrap_or(*tail.get(5).ok_or(CoreEtfErr::BadArg)?);
                        let free_vars: Vec<RawWord> =
                            tail.get(6..6 + env_len).ok_or(CoreEtfErr::BadArg)?.to_vec();
                        out.push(TAG_NEW_FUN_EXT);
                        let size_offset = out.len();
                        out.extend_from_slice(&[0u8; 4]);
                        out.push(arity);
                        out.extend_from_slice(&uniq);
                        out.extend_from_slice(&index.to_be_bytes());
                        out.extend_from_slice(&(env_len as u32).to_be_bytes());
                        encode_atom_core_id(m_atom, ctx.atoms, minor_version, out)?;
                        encode_small_i64_v1(i64::from(old_index), out);
                        encode_small_i64_v1(i64::from(old_uniq), out);
                        work.frames
                            .push(EncodeFrame::PatchNewFunSize { size_offset });
                        for &fv in free_vars.iter().rev() {
                            work.push_term(fv);
                        }
                        work.push_term(creator_w);
                    } else {
                        let (meta, creator): (LocalFunWireMeta, RawWord) = resolve_fun
                            .and_then(|r| Some((r.lambda(flags, packed)?, r.creator()?)))
                            .ok_or(CoreEtfErr::UnsupportedTerm)?;
                        let free_vars: Vec<RawWord> =
                            tail.get(2..2 + payload).ok_or(CoreEtfErr::BadArg)?.to_vec();
                        out.push(TAG_NEW_FUN_EXT);
                        let size_offset = out.len();
                        out.extend_from_slice(&[0u8; 4]);
                        out.push(meta.arity);
                        out.extend_from_slice(&meta.uniq);
                        out.extend_from_slice(&meta.index.to_be_bytes());
                        out.extend_from_slice(&(free_vars.len() as u32).to_be_bytes());
                        encode_atom_core_id(meta.mod_atom, ctx.atoms, minor_version, out)?;
                        encode_small_i64_v1(i64::from(meta.old_index), out);
                        encode_small_i64_v1(i64::from(meta.old_uniq), out);
                        work.frames
                            .push(EncodeFrame::PatchNewFunSize { size_offset });
                        for &fv in free_vars.iter().rev() {
                            work.push_term(fv);
                        }
                        work.push_term(creator);
                    }
                }
                HDR_NATIVE_REC => {
                    let len = RawWord::header_payload(hdr);
                    let field_count_u32 =
                        u32::try_from(len).map_err(|_| CoreEtfErr::SystemLimit)?;
                    let is_exp = RawWord::native_rec_is_exported(hdr);
                    let packed = tail.get(1).ok_or(CoreEtfErr::BadArg)?.0;
                    let m_atom = (packed >> 32) as u32;
                    let n_atom = packed as u32;
                    let kt_w = *tail.get(2).ok_or(CoreEtfErr::BadArg)?;
                    let vals: Vec<RawWord> =
                        tail.get(3..3 + len).ok_or(CoreEtfErr::BadArg)?.to_vec();
                    let field_atoms: Vec<u32> = if len == 0 {
                        Vec::new()
                    } else {
                        let kt_tail = src.read_tail(kt_w, TAG_TUPLE).ok_or(CoreEtfErr::BadArg)?;
                        let raw_keys = kt_tail.get(1..1 + len).ok_or(CoreEtfErr::BadArg)?;
                        let mut atoms_out = Vec::with_capacity(len);
                        for kw in raw_keys {
                            atoms_out.push(kw.as_atom().ok_or(CoreEtfErr::BadArg)?);
                        }
                        atoms_out
                    };
                    out.push(TAG_RECORD_EXT);
                    out.extend_from_slice(&field_count_u32.to_be_bytes());
                    out.push(u8::from(is_exp));
                    encode_atom_core_id(m_atom, ctx.atoms, minor_version, out)?;
                    encode_atom_core_id(n_atom, ctx.atoms, minor_version, out)?;
                    for fa in field_atoms {
                        encode_atom_core_id(fa, ctx.atoms, minor_version, out)?;
                    }
                    for &v in vals.iter().rev() {
                        work.push_term(v);
                    }
                }
                _ => return Err(CoreEtfErr::UnsupportedTerm),
            }
            return Ok(());
        }
        Err(CoreEtfErr::BadArg)
    }
}

impl EncodeWork {
    fn push_term(&mut self, w: RawWord) {
        self.frames.push(EncodeFrame::Term);
        self.words.push(w);
    }

    /// Goes on with `map`: more collecting, then sorting if given `sort_atoms`, then its
    /// keys and values.
    fn collect_or_open(
        &mut self,
        src: &impl RawWordSource,
        map: MapPairsCursor,
        sort_atoms: Option<&AtomTable>,
    ) {
        if !map.is_done() {
            self.collecting = Some(map);
            self.frames.push(EncodeFrame::CollectHamt);
            return;
        }
        if sort_atoms.is_none() || map.size() < 2 {
            return self.open_map(map.into_pairs());
        }
        if map.size() <= DIRECT_SORT_PAIRS && map.keys().all(|key| !is_pointer_like(key)) {
            let mut pairs = map.into_pairs();
            pairs
                .as_chunks_mut::<2>()
                .0
                .sort_by(|[a, _], [b, _]| beam_cmp_in_source(src, sort_atoms, *a, *b, true));
            return self.open_map(pairs);
        }
        self.sorter.start_sort(map);
        self.frames.push(EncodeFrame::SortMap);
    }

    /// Scans the list on top of `words` from `cur` on, writing it as a `STRING_EXT` for
    /// as long as it can be one. `scan` is the state an [`EncodeFrame::CountList`] keeps.
    fn count_list(
        &mut self,
        src: &impl RawWordSource,
        mut cur: RawWord,
        scan: (usize, u32, bool),
        out: &mut Vec<u8>,
        budget: &mut StepBudget,
    ) -> Result<(), CoreEtfErr> {
        let (start, seen, mut string) = scan;
        let cells = budget.nodes_left().saturating_mul(LIST_CELLS_PER_NODE);
        let mut scanned = 0usize;
        if string {
            let cells = cells.min(budget.bytes_left());
            let mut chunk = [0u8; 64];
            while string && scanned < cells && is_cons_like(cur) {
                let mut len = 0usize;
                let room = chunk.len().min(cells - scanned);
                for slot in &mut chunk[..room] {
                    if !is_cons_like(cur) {
                        break;
                    }
                    let [head, tail] = *read_cell(src, cur)?;
                    let Some(byte) = head.as_small().and_then(|n| u8::try_from(n).ok()) else {
                        string = false;
                        break;
                    };
                    *slot = byte;
                    len += 1;
                    cur = tail;
                }
                scanned += len;
                string &= seen as usize + scanned <= usize::from(u16::MAX);
                if string {
                    out.extend_from_slice(&chunk[..len]);
                } else {
                    out.truncate(start);
                }
            }
        }
        if !string {
            while scanned < cells && is_cons_like(cur) {
                cur = read_cell(src, cur)?[1];
                scanned += 1;
            }
        }
        budget.nodes += scanned / LIST_CELLS_PER_NODE;
        let count = u32::try_from(scanned)
            .ok()
            .and_then(|scanned| seen.checked_add(scanned))
            .ok_or(CoreEtfErr::SystemLimit)?;
        if is_cons_like(cur) {
            // Fewer cells than a node's worth still cost one, or they would be free.
            budget.nodes += usize::from(scanned < LIST_CELLS_PER_NODE);
            self.words.push(cur);
            self.frames.push(EncodeFrame::CountList {
                start,
                count,
                string,
            });
            return Ok(());
        }
        if string && cur.0 == NIL_RAW {
            let _ = self.words.pop();
            out.get_mut(start + 1..start + 3)
                .ok_or(CoreEtfErr::BadArg)?
                .copy_from_slice(&(count as u16).to_be_bytes());
            return Ok(());
        }
        out.truncate(start);
        out.push(TAG_LIST_EXT);
        out.extend_from_slice(&count.to_be_bytes());
        // The list's first cell is back on top of `words`.
        self.frames.push(EncodeFrame::ListSpine);
        Ok(())
    }

    fn open_map(&mut self, pairs: Vec<RawWord>) {
        self.open_maps.push(pairs);
        self.frames.push(EncodeFrame::MapPairs { next: 0 });
    }
}

// ============================================================================
// `binary_to_term/1,2` (Zero-AST, Zip-Bomb Protected)
// ============================================================================

/// Decodes ETF bytes (compressed or uncompressed) directly into `heap` (`HeapMut`) with defaults.
///
/// # Errors
/// Returns [`CoreEtfErr`] if the ETF stream is malformed, exceeds decompression caps, or fails decode validation.
pub fn binary_to_term_to_heap(
    bytes: &[u8],
    heap: &mut HeapMut<'_>,
    ctx: EtfContext<'_>,
) -> Result<CoreDecodedTerm, CoreEtfErr> {
    binary_to_term_to_heap_with_opts(
        bytes,
        heap,
        ctx,
        CoreBinaryToTermOpts::default(),
        None,
        None,
    )
}

/// Decodes ETF bytes directly into `heap` (`HeapMut`) under OTP `binary_to_term/2` options.
///
/// When `opts.used` is `true`, wraps the decoded term as `{Term, BytesUsed}` on `heap`.
/// Each fun `local_funs` resolves decodes as that local fun, so a fun read back equals the
/// fun that was written.
///
/// # Errors
/// Returns [`CoreEtfErr`] if the ETF stream is malformed, violates `safe`/`used` rules, or exceeds decompression caps.
pub fn binary_to_term_to_heap_with_opts(
    bytes: &[u8],
    heap: &mut HeapMut<'_>,
    ctx: EtfContext<'_>,
    opts: CoreBinaryToTermOpts,
    exports: Option<ExportEntries<'_>>,
    local_funs: Option<&dyn LocalFunDecoder>,
) -> Result<CoreDecodedTerm, CoreEtfErr> {
    let prepared = prepare_binary_to_term(bytes, ctx.atoms, opts)?;
    decode_prepared_to_heap(
        &prepared,
        heap,
        ctx,
        opts.local_hash_seed,
        opts.used,
        exports,
        local_funs,
    )
    .map(|(decoded, _)| decoded)
}

/// Decodes `prepared` into `heap`, as `{Term, BytesUsed}` when `used`,
/// resolving `EXPORT_EXT` funs through `exports` and local funs through
/// `local_funs`, with the work it cost in OTP's `binary_to_term` units
/// ([`PreparedBinaryToTerm::units`]). `local_hash_seed` is the decoding node's.
///
/// # Errors
/// Returns [`CoreEtfErr`] if the term is malformed, or was prepared for another atom
/// table or node ([`PreparedBinaryToTerm::validated_body_for_decode`]). `heap` is then
/// unchanged.
pub fn decode_prepared_to_heap(
    prepared: &PreparedBinaryToTerm<'_>,
    heap: &mut HeapMut<'_>,
    ctx: EtfContext<'_>,
    local_hash_seed: Option<u32>,
    used: bool,
    exports: Option<ExportEntries<'_>>,
    local_funs: Option<&dyn LocalFunDecoder>,
) -> Result<(CoreDecodedTerm, u64), CoreEtfErr> {
    prepared.validated_body_for_decode(ctx.atoms, local_hash_seed, used)?;
    let raw = decode_etf_v131_to_heap_checked(
        &prepared.v131,
        heap,
        ctx.atoms,
        ctx.nodes,
        ctx.local_id,
        ctx.cold_table,
        prepared.opts,
        exports,
        local_funs,
    )?;
    let mut decoded = prepared.finish(raw.root, raw.bytes_consumed);
    if used {
        // Validated above for the whole input, which the decoder cannot read past.
        let used_w = used_word(decoded.bytes_consumed)?;
        decoded.root = heap.alloc_tuple2(decoded.root, used_w);
    }
    Ok((decoded, prepared.units + raw.units))
}

/// The small integer `{Term, BytesUsed}` reports.
///
/// # Errors
/// [`CoreEtfErr::SystemLimit`] past the small integer range.
pub fn used_word(bytes_consumed: usize) -> Result<RawWord, CoreEtfErr> {
    i64::try_from(bytes_consumed)
        .ok()
        .and_then(RawWord::try_from_i64)
        .ok_or(CoreEtfErr::SystemLimit)
}

/// Decodes ETF bytes (compressed or uncompressed) directly into a fresh `DetachedEtfSlab`.
///
/// # Errors
/// Returns [`CoreEtfErr`] if the ETF stream is malformed or exceeds decompression caps.
pub fn binary_to_term_to_detached(
    bytes: &[u8],
    ctx: EtfContext<'_>,
) -> Result<(DetachedEtfSlab, usize), CoreEtfErr> {
    binary_to_term_to_detached_with_opts(bytes, ctx, CoreBinaryToTermOpts::default())
}

/// Decodes ETF bytes directly into a fresh `DetachedEtfSlab` under OTP `binary_to_term/2` options.
///
/// When `opts.used` is `true`, sets `slab.root` to `{Term, BytesUsed}`.
///
/// # Errors
/// Returns [`CoreEtfErr`] if the ETF stream is malformed, violates `safe`/`used` rules, or exceeds decompression caps.
pub fn binary_to_term_to_detached_with_opts(
    bytes: &[u8],
    ctx: EtfContext<'_>,
    opts: CoreBinaryToTermOpts,
) -> Result<(DetachedEtfSlab, usize), CoreEtfErr> {
    let prepared = prepare_binary_to_term(bytes, ctx.atoms, opts)?;
    decode_prepared_to_detached(&prepared, ctx, opts.local_hash_seed, opts.used, None)
}

/// Decodes the first term in ETF `bytes` into a fresh `DetachedEtfSlab` and returns it
/// with the bytes it used, resolving `EXPORT_EXT` funs through `exports` as
/// `binary_to_term/2` does. `opts.used` admits bytes after the term without wrapping
/// the result, as `enif_binary_to_term` reports the size beside the term.
///
/// # Errors
/// Returns [`CoreEtfErr`] if the ETF stream is malformed, violates `safe`/`used` rules, or exceeds decompression caps.
pub fn binary_to_term_to_detached_with_exports(
    bytes: &[u8],
    ctx: EtfContext<'_>,
    opts: CoreBinaryToTermOpts,
    exports: Option<ExportEntries<'_>>,
) -> Result<(DetachedEtfSlab, usize), CoreEtfErr> {
    let prepared = prepare_binary_to_term(bytes, ctx.atoms, opts)?;
    decode_prepared_to_detached(&prepared, ctx, opts.local_hash_seed, false, exports)
}

/// Decodes `prepared` into a fresh `DetachedEtfSlab`, as `{Term, BytesUsed}` when `used`,
/// and returns it with the input bytes the term spans. `local_hash_seed` is the decoding
/// node's.
///
/// # Errors
/// Returns [`CoreEtfErr`] under the conditions of [`decode_prepared_to_heap`].
pub fn decode_prepared_to_detached(
    prepared: &PreparedBinaryToTerm<'_>,
    ctx: EtfContext<'_>,
    local_hash_seed: Option<u32>,
    used: bool,
    exports: Option<ExportEntries<'_>>,
) -> Result<(DetachedEtfSlab, usize), CoreEtfErr> {
    prepared.validated_body_for_decode(ctx.atoms, local_hash_seed, used)?;
    let mut slab = DetachedEtfSlab::new();
    let raw = decode_etf_v131_to_detached_checked(
        &prepared.v131,
        &mut slab,
        ctx.atoms,
        ctx.nodes,
        ctx.local_id,
        ctx.cold_table,
        prepared.opts,
        exports,
    )?;
    let decoded = prepared.finish(raw.root, raw.bytes_consumed);
    slab.root = decoded.root;
    if used {
        let used_w = used_word(decoded.bytes_consumed)?;
        let idx = slab.words.len();
        slab.words
            .extend_from_slice(&[RawWord::tuple_header(2), slab.root, used_w]);
        slab.root = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx);
    }
    Ok((slab, decoded.bytes_consumed))
}

/// A `binary_to_term` input made ready to decode: the v131 bytes to decode,
/// with their options, and the input bytes the term spans.
///
/// Preparing inflates a compressed binary, hash-checks every `LOCAL_EXT` (`121`)
/// wrapper and, for `safe`, checks every atom the term names, all before anything is
/// decoded. Those checks hold for the atom table and the node incarnation they were
/// made against, so a decode under another is refused
/// ([`Self::validated_body_for_decode`]).
pub struct PreparedBinaryToTerm<'a> {
    v131: Cow<'a, [u8]>,
    opts: EtfDecodeOpts,
    units: u64,
    /// The input bytes of a compressed frame. `None` takes the decoder's count.
    span: Option<usize>,
    /// The atom table a `safe` preparation found every atom in.
    safe_atom_table_id: Option<u64>,
    /// The seed the term's `LOCAL_EXT` hashes matched.
    local_seed_bound: Option<u32>,
}

/// Prepares `bytes` for `binary_to_term` under `opts`.
///
/// Bytes after the term are ignored, inside a compressed frame as after it.
///
/// # Errors
/// Returns [`CoreEtfErr`] for a malformed header or compressed stream, a
/// `LOCAL_EXT` term without a seed or with a mismatched hash, or an unknown
/// atom under `safe`.
pub fn prepare_binary_to_term<'a>(
    bytes: &'a [u8],
    atoms: &AtomTable,
    opts: CoreBinaryToTermOpts,
) -> Result<PreparedBinaryToTerm<'a>, CoreEtfErr> {
    let Some((&ETF_VERSION_MAGIC, rest)) = bytes.split_first() else {
        return Err(CoreEtfErr::BadArg);
    };
    let (v131, inflated_len, span) = if rest.first() == Some(&TAG_COMPRESSED) {
        let Some((len_bytes, zlib_stream)) = rest.get(1..).and_then(|s| s.split_first_chunk::<4>())
        else {
            return Err(CoreEtfErr::BadArg);
        };
        let declared_len = u32::from_be_bytes(*len_bytes) as usize;
        let (inflated_v131, compressed_used) =
            decompress_etf_body_bounded(zlib_stream, declared_len, opts.max_decompressed_bytes)?;
        // `[used]` counts the whole compressed frame; the term need not fill
        // the inflated bytes.
        let span = COMPRESSED_HEADER_BYTES
            .checked_add(compressed_used)
            .ok_or(CoreEtfErr::SystemLimit)?;
        (Cow::Owned(inflated_v131), declared_len as u64, Some(span))
    } else {
        (Cow::Borrowed(bytes), 0, None)
    };

    let body = v131.get(1..).ok_or(CoreEtfErr::BadArg)?;
    let &first_tag = body.first().ok_or(CoreEtfErr::BadArg)?;
    // The byte cap is on the term, not on the `LOCAL_EXT` wrappers in front of it.
    let max_bytes = opts.max_decompressed_bytes.min(MAX_ETF_BYTES) + local_ext_prefix_len(body);

    // With `opts.safe`, every atom in the term (including `ATOM_UTF8_EXT`,
    // `SMALL_ATOM_UTF8_EXT`, `ATOM_EXT`, `SMALL_ATOM_EXT`, `EXPORT_EXT`, `NEW_FUN_EXT`,
    // `RECORD_EXT`, and external PID/Port/Ref node atoms) is checked before decoding with
    // `safe: false`, so known node atoms with previously unseen creations decode identically
    // to `erlang:binary_to_term(Bin, [safe])`.
    //
    // The term decodes from the front of the input. It is walked first when `safe` asks
    // for that, when it may hold a `LOCAL_EXT` wrapper, or when the input is longer than
    // the decoder accepts. Without a seed the walk refuses a wrapper; one further in is
    // left for the decoder to refuse.
    let walked = if opts.safe
        || body.len() > max_bytes
        || first_tag == TAG_LOCAL_EXT
        || (opts.local_hash_seed.is_some() && body.contains(&TAG_LOCAL_EXT))
    {
        Some(scan_term(
            body,
            opts.safe.then_some(atoms),
            max_bytes,
            opts.max_containers,
            opts.local_hash_seed,
        )?)
    } else {
        None
    };
    if let (true, Some(span)) = (opts.used, span) {
        let _ = used_word(span)?;
    }
    let has_local = walked.as_ref().is_some_and(|scan| scan.has_local);
    let units = inflated_len + walked.as_ref().map_or(0, |scan| scan.hashed_bytes);
    let v131 = match (walked, v131) {
        (Some(scan), Cow::Borrowed(v131)) => Cow::Borrowed(&v131[..1 + scan.len]),
        (_, v131) => v131,
    };
    Ok(PreparedBinaryToTerm {
        v131,
        opts: EtfDecodeOpts {
            safe: false,
            used: opts.used,
            max_bytes: opts.max_decompressed_bytes,
            max_containers: opts.max_containers,
            local: has_local,
        },
        units,
        span,
        safe_atom_table_id: opts.safe.then(|| atoms.table_id()),
        local_seed_bound: opts.local_hash_seed.filter(|_| has_local),
    })
}

fn verify_local_ext_hash(seed: u32, slice: &[u8], expected: u32) -> Result<(), CoreEtfErr> {
    let mut hasher = SelectedBlockHash::new(seed, slice.len());
    hasher.push(slice);
    if hasher.finish().ok_or(CoreEtfErr::BadArg)? != expected {
        return Err(CoreEtfErr::BadArg);
    }
    Ok(())
}

impl PreparedBinaryToTerm<'_> {
    /// The bytes to decode, with their version byte.
    #[must_use]
    pub fn v131(&self) -> &[u8] {
        &self.v131
    }

    /// The options to decode them under.
    #[must_use]
    pub fn opts(&self) -> EtfDecodeOpts {
        self.opts
    }

    /// The work the preparation cost: a unit an inflated or hashed byte.
    #[must_use]
    pub fn units(&self) -> u64 {
        self.units
    }

    /// The input bytes a compressed frame spans; `None` for a plain term.
    #[must_use]
    pub fn span(&self) -> Option<usize> {
        self.span
    }

    /// The atom table a `safe` preparation checked the term's atoms against.
    #[must_use]
    pub fn safe_atom_table_id(&self) -> Option<u64> {
        self.safe_atom_table_id
    }

    /// The seed the term's `LOCAL_EXT` hashes matched, if it has any.
    #[must_use]
    pub fn local_seed_bound(&self) -> Option<u32> {
        self.local_seed_bound
    }

    /// The same preparation, owning its bytes, for a decode that outlives
    /// the input.
    #[must_use]
    pub fn into_owned(self) -> PreparedBinaryToTerm<'static> {
        PreparedBinaryToTerm {
            v131: Cow::Owned(self.v131.into_owned()),
            opts: self.opts,
            units: self.units,
            span: self.span,
            safe_atom_table_id: self.safe_atom_table_id,
            local_seed_bound: self.local_seed_bound,
        }
    }

    /// The body to decode (after the version byte), once its checks are known to hold
    /// for this decode. Every decode of a prepared term asks here first.
    ///
    /// # Errors
    /// [`CoreEtfErr::BadArg`] when a `safe` preparation checked another atom table than
    /// `atoms`, or `LOCAL_EXT` hashes matched another seed than `local_hash_seed`.
    /// [`CoreEtfErr::SystemLimit`] when `used` and the byte count could not be reported.
    pub fn validated_body_for_decode(
        &self,
        atoms: &AtomTable,
        local_hash_seed: Option<u32>,
        used: bool,
    ) -> Result<&[u8], CoreEtfErr> {
        let Some((&ETF_VERSION_MAGIC, body)) = self.v131.split_first() else {
            return Err(CoreEtfErr::BadArg);
        };
        let atoms_match = self
            .safe_atom_table_id
            .is_none_or(|id| id == atoms.table_id());
        let seed_matches =
            self.local_seed_bound.is_none() || self.local_seed_bound == local_hash_seed;
        if !atoms_match || !seed_matches {
            return Err(CoreEtfErr::BadArg);
        }
        if used {
            let _ = used_word(self.span.unwrap_or(self.v131.len()))?;
        }
        Ok(body)
    }

    /// The term decoded at `root` from the first `used` bytes of
    /// [`Self::v131`], with the input bytes it spans.
    #[must_use]
    pub fn finish(&self, root: RawWord, used: usize) -> CoreDecodedTerm {
        CoreDecodedTerm {
            root,
            bytes_consumed: self.span.unwrap_or(used),
        }
    }
}

struct ZlibStreamReader<'a> {
    stream: &'a [u8],
    inflater: Decompress,
    done: bool,
}

impl Read for ZlibStreamReader<'_> {
    fn read(&mut self, dst: &mut [u8]) -> std::io::Result<usize> {
        if self.done || dst.is_empty() {
            return Ok(0);
        }
        loop {
            let in_pos = usize::try_from(self.inflater.total_in())
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
            let remaining = self.stream.get(in_pos..).unwrap_or(&[]);
            let before_in = self.inflater.total_in();
            let before_out = self.inflater.total_out();
            let status = self
                .inflater
                .decompress(remaining, dst, FlushDecompress::None)
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
            let produced = usize::try_from(self.inflater.total_out() - before_out)
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidData))?;
            let consumed = self.inflater.total_in() - before_in;
            if status == Status::StreamEnd {
                self.done = true;
                return Ok(produced);
            }
            if produced > 0 {
                return Ok(produced);
            }
            if consumed == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
            }
        }
    }
}

/// Decompresses zlib `stream` into `[ETF_VERSION_MAGIC, body...]` while strictly enforcing
/// `max_decompressed` via `Read::take` even when `declared_len` lies (zip-bomb protection)
/// and preserving exact compressed byte consumption (`inflater.total_in()`) for `[used]`.
fn decompress_etf_body_bounded(
    stream: &[u8],
    declared_len: usize,
    max_decompressed: usize,
) -> Result<(Vec<u8>, usize), CoreEtfErr> {
    if declared_len == 0 {
        return Err(CoreEtfErr::BadArg);
    }
    let eff_max = max_decompressed.min(MAX_ETF_BYTES);

    // Prepend `ETF_VERSION_MAGIC` at byte 0 so callers decode zero-copy with `decode_etf_v131_*`.
    let initial_cap = declared_len.min(eff_max).min(64 * 1024).saturating_add(1);
    let mut out = Vec::with_capacity(initial_cap);
    out.push(ETF_VERSION_MAGIC);

    let mut reader = ZlibStreamReader {
        stream,
        inflater: Decompress::new(true),
        done: false,
    };
    let inflate_cap = (eff_max as u64).saturating_add(1);
    let mut limited = (&mut reader).take(inflate_cap);
    let mut scratch = [0u8; 16 * 1024];
    loop {
        let n = limited.read(&mut scratch).map_err(|_| CoreEtfErr::BadArg)?;
        if n == 0 {
            break;
        }
        let chunk = scratch.get(..n).ok_or(CoreEtfErr::BadArg)?;
        out.extend_from_slice(chunk);
    }

    let inflated_len = out.len().saturating_sub(1);
    if inflated_len > eff_max {
        return Err(CoreEtfErr::SystemLimit);
    }
    if !reader.done || inflated_len != declared_len {
        return Err(CoreEtfErr::BadArg);
    }
    let total_in =
        usize::try_from(reader.inflater.total_in()).map_err(|_| CoreEtfErr::SystemLimit)?;
    if total_in == 0 || total_in > stream.len() {
        return Err(CoreEtfErr::BadArg);
    }
    Ok((out, total_in))
}

// ============================================================================
// Iterative Zero-Recursion, Zero-Alloc `[safe]` Wire Prefix Validator
// ============================================================================

#[inline]
fn safe_read_u8(bytes: &[u8], pos: &mut usize) -> Result<u8, CoreEtfErr> {
    let b = *bytes.get(*pos).ok_or(CoreEtfErr::BadArg)?;
    *pos += 1;
    Ok(b)
}

#[inline]
fn safe_read_slice<'a>(bytes: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8], CoreEtfErr> {
    let end = pos.checked_add(n).ok_or(CoreEtfErr::BadArg)?;
    let slice = bytes.get(*pos..end).ok_or(CoreEtfErr::BadArg)?;
    *pos = end;
    Ok(slice)
}

#[inline]
fn safe_read_u16_be(bytes: &[u8], pos: &mut usize) -> Result<u16, CoreEtfErr> {
    let s = safe_read_slice(bytes, pos, 2)?;
    let (chunk, _) = s.split_first_chunk::<2>().ok_or(CoreEtfErr::BadArg)?;
    Ok(u16::from_be_bytes(*chunk))
}

#[inline]
fn safe_read_u32_be(bytes: &[u8], pos: &mut usize) -> Result<u32, CoreEtfErr> {
    let s = safe_read_slice(bytes, pos, 4)?;
    let (chunk, _) = s.split_first_chunk::<4>().ok_or(CoreEtfErr::BadArg)?;
    Ok(u32::from_be_bytes(*chunk))
}

#[inline]
fn safe_read_i32_be(bytes: &[u8], pos: &mut usize) -> Result<i32, CoreEtfErr> {
    let s = safe_read_slice(bytes, pos, 4)?;
    let (chunk, _) = s.split_first_chunk::<4>().ok_or(CoreEtfErr::BadArg)?;
    Ok(i32::from_be_bytes(*chunk))
}

#[inline]
fn atom_is_interned(atoms: Option<&AtomTable>, target: &str) -> bool {
    atoms.is_none_or(|atoms| atoms.lookup(target).is_some())
}

fn check_safe_atom_with_tag(
    tag: u8,
    bytes: &[u8],
    pos: &mut usize,
    atoms: Option<&AtomTable>,
) -> Result<(), CoreEtfErr> {
    match tag {
        TAG_SMALL_ATOM_UTF8_EXT | TAG_ATOM_UTF8_EXT => {
            let len = if tag == TAG_SMALL_ATOM_UTF8_EXT {
                usize::from(safe_read_u8(bytes, pos)?)
            } else {
                usize::from(safe_read_u16_be(bytes, pos)?)
            };
            let raw = safe_read_slice(bytes, pos, len)?;
            if raw.len() > MAX_ATOM_CHARACTERS * 4 {
                return Err(CoreEtfErr::BadArg);
            }
            let s = core::str::from_utf8(raw).map_err(|_| CoreEtfErr::BadArg)?;
            if s.chars().count() > MAX_ATOM_CHARACTERS || !atom_is_interned(atoms, s) {
                return Err(CoreEtfErr::BadArg);
            }
            Ok(())
        }
        TAG_SMALL_ATOM_EXT | TAG_ATOM_EXT => {
            let len = if tag == TAG_SMALL_ATOM_EXT {
                usize::from(safe_read_u8(bytes, pos)?)
            } else {
                usize::from(safe_read_u16_be(bytes, pos)?)
            };
            let raw = safe_read_slice(bytes, pos, len)?;
            if raw.len() > MAX_ATOM_CHARACTERS {
                return Err(CoreEtfErr::BadArg);
            }
            let mut utf8_buf = [0u8; MAX_ATOM_CHARACTERS * 2];
            let mut out_len = 0usize;
            for &b in raw {
                let ch = char::from(b);
                if let Some(dst) = utf8_buf.get_mut(out_len..out_len + ch.len_utf8()) {
                    let encoded = ch.encode_utf8(dst);
                    out_len += encoded.len();
                } else {
                    return Err(CoreEtfErr::BadArg);
                }
            }
            let s = utf8_buf
                .get(..out_len)
                .and_then(|sl| core::str::from_utf8(sl).ok())
                .ok_or(CoreEtfErr::BadArg)?;
            if !atom_is_interned(atoms, s) {
                return Err(CoreEtfErr::BadArg);
            }
            Ok(())
        }
        _ => Err(CoreEtfErr::BadArg),
    }
}

#[inline]
fn check_safe_atom(
    bytes: &[u8],
    pos: &mut usize,
    atoms: Option<&AtomTable>,
) -> Result<(), CoreEtfErr> {
    let tag = safe_read_u8(bytes, pos)?;
    check_safe_atom_with_tag(tag, bytes, pos, atoms)
}

/// A pid's, port's or reference's node: an atom, or inside `LOCAL_EXT` the `NIL`
/// that names this node, which OTP's `dec_sysname` accepts for an internal decode.
fn check_safe_node(
    bytes: &[u8],
    pos: &mut usize,
    atoms: Option<&AtomTable>,
    local: bool,
) -> Result<(), CoreEtfErr> {
    if local && bytes.get(*pos) == Some(&TAG_NIL_EXT) {
        *pos += 1;
        return Ok(());
    }
    check_safe_atom(bytes, pos, atoms)
}

/// What [`scan_term`] found.
struct TermScan {
    /// The term's length in bytes.
    len: usize,
    /// Bytes hashed to check `LOCAL_EXT` wrappers.
    hashed_bytes: u64,
    /// The term is or holds a `LOCAL_EXT` wrapper.
    has_local: bool,
}

/// A `LOCAL_EXT` wrapper whose term has not ended yet.
struct PendingLocal {
    hash_start: usize,
    expected: u32,
    /// Terms still to come once the wrapped term has ended.
    end_pending_terms: usize,
}

/// Walks the first term in `body` (after the version byte) without decoding it. With
/// `safe_atoms`, every atom the term names must already exist, as
/// `binary_to_term(Bin, [safe])` requires. A term longer than `max_bytes` is
/// `system_limit`.
///
/// `LOCAL_EXT` wrappers need a `local_hash_seed`. They are checked as `decoded_size`
/// (`external.c`) checks them: it remembers one wrapper, so a wrapper inside another replaces it, and a wrapped term is
/// hashed as it ends, before the next term is read. Only while a wrapper is remembered may
/// a pid, port or reference name its node `NIL`.
fn scan_term(
    body: &[u8],
    safe_atoms: Option<&AtomTable>,
    max_bytes: usize,
    max_containers: usize,
    local_hash_seed: Option<u32>,
) -> Result<TermScan, CoreEtfErr> {
    let atoms = safe_atoms;
    let mut pos = 0usize;
    let mut pending_terms = 1usize;
    let mut local_ext_depth = 0usize;
    let mut pending_local: Option<PendingLocal> = None;
    let mut has_local = false;
    let mut hashed_bytes = 0u64;
    // The decoder's own cap.
    let max_pending = max_containers.min(MAX_ETF_CONTAINERS) + 1;

    while pending_terms > 0 {
        pending_terms -= 1;
        let tag = safe_read_u8(body, &mut pos)?;
        match tag {
            TAG_SMALL_INTEGER_EXT => {
                let _ = safe_read_u8(body, &mut pos)?;
            }
            TAG_INTEGER_EXT => {
                let _ = safe_read_slice(body, &mut pos, 4)?;
            }
            TAG_NEW_FLOAT_EXT => {
                let raw = safe_read_slice(body, &mut pos, 8)?;
                let (chunk, _) = raw.split_first_chunk::<8>().ok_or(CoreEtfErr::BadArg)?;
                if !f64::from_bits(u64::from_be_bytes(*chunk)).is_finite() {
                    return Err(CoreEtfErr::BadArg);
                }
            }
            TAG_FLOAT_EXT => {
                let _ = safe_read_slice(body, &mut pos, 31)?;
            }
            TAG_SMALL_BIG_EXT | TAG_LARGE_BIG_EXT => {
                let len = if tag == TAG_SMALL_BIG_EXT {
                    usize::from(safe_read_u8(body, &mut pos)?)
                } else {
                    usize::try_from(safe_read_u32_be(body, &mut pos)?)
                        .map_err(|_| CoreEtfErr::SystemLimit)?
                };
                if len > MAX_BIGINT_BYTES {
                    return Err(CoreEtfErr::SystemLimit);
                }
                if len > body.len().saturating_sub(pos) {
                    return Err(CoreEtfErr::BadArg);
                }
                let sign = safe_read_u8(body, &mut pos)?;
                if sign > 1 {
                    return Err(CoreEtfErr::BadArg);
                }
                let _ = safe_read_slice(body, &mut pos, len)?;
            }
            TAG_SMALL_ATOM_UTF8_EXT | TAG_ATOM_UTF8_EXT | TAG_SMALL_ATOM_EXT | TAG_ATOM_EXT => {
                check_safe_atom_with_tag(tag, body, &mut pos, atoms)?;
            }
            TAG_NIL_EXT => {}
            TAG_STRING_EXT => {
                let len = usize::from(safe_read_u16_be(body, &mut pos)?);
                let _ = safe_read_slice(body, &mut pos, len)?;
            }
            TAG_BINARY_EXT => {
                let len = usize::try_from(safe_read_u32_be(body, &mut pos)?)
                    .map_err(|_| CoreEtfErr::SystemLimit)?;
                if len > max_bytes {
                    return Err(CoreEtfErr::SystemLimit);
                }
                let _ = safe_read_slice(body, &mut pos, len)?;
            }
            TAG_BIT_BINARY_EXT => {
                let len = usize::try_from(safe_read_u32_be(body, &mut pos)?)
                    .map_err(|_| CoreEtfErr::SystemLimit)?;
                if len > max_bytes {
                    return Err(CoreEtfErr::SystemLimit);
                }
                if len == 0 {
                    return Err(CoreEtfErr::BadArg);
                }
                if len.saturating_add(1) > body.len().saturating_sub(pos) {
                    return Err(CoreEtfErr::BadArg);
                }
                let tail_bits = safe_read_u8(body, &mut pos)?;
                if tail_bits == 0 || tail_bits > 8 {
                    return Err(CoreEtfErr::BadArg);
                }
                let _ = safe_read_slice(body, &mut pos, len)?;
            }
            TAG_NEW_PID_EXT | TAG_PID_EXT => {
                check_safe_node(body, &mut pos, atoms, pending_local.is_some())?;
                let rem_len = if tag == TAG_NEW_PID_EXT { 12 } else { 9 };
                let _ = safe_read_slice(body, &mut pos, rem_len)?;
            }
            TAG_V4_PORT_EXT | TAG_NEW_PORT_EXT | TAG_PORT_EXT => {
                check_safe_node(body, &mut pos, atoms, pending_local.is_some())?;
                let rem_len = match tag {
                    TAG_V4_PORT_EXT => 12,
                    TAG_NEW_PORT_EXT => 8,
                    _ => 5,
                };
                let _ = safe_read_slice(body, &mut pos, rem_len)?;
            }
            TAG_NEWER_REFERENCE_EXT | TAG_NEW_REFERENCE_EXT => {
                let id_count = usize::from(safe_read_u16_be(body, &mut pos)?);
                if id_count == 0 || id_count > MAX_REF_IDS {
                    return Err(CoreEtfErr::BadArg);
                }
                check_safe_node(body, &mut pos, atoms, pending_local.is_some())?;
                let cr_len = if tag == TAG_NEWER_REFERENCE_EXT { 4 } else { 1 };
                let _ = safe_read_slice(body, &mut pos, cr_len + id_count * 4)?;
            }
            TAG_REFERENCE_EXT => {
                check_safe_node(body, &mut pos, atoms, pending_local.is_some())?;
                let _ = safe_read_slice(body, &mut pos, 5)?;
            }
            TAG_EXPORT_EXT => {
                check_safe_atom(body, &mut pos, atoms)?;
                check_safe_atom(body, &mut pos, atoms)?;
                match safe_read_u8(body, &mut pos)? {
                    TAG_SMALL_INTEGER_EXT => {
                        let _ = safe_read_u8(body, &mut pos)?;
                    }
                    TAG_INTEGER_EXT => {
                        let arity = safe_read_i32_be(body, &mut pos)?;
                        let _ = u8::try_from(arity).map_err(|_| CoreEtfErr::BadArg)?;
                    }
                    _ => return Err(CoreEtfErr::BadArg),
                }
            }
            TAG_NEW_FUN_EXT => {
                let _ = safe_read_slice(body, &mut pos, 4 + 1 + 16 + 4)?;
                let num_free_u32 = safe_read_u32_be(body, &mut pos)?;
                if num_free_u32 > 255 {
                    return Err(CoreEtfErr::BadArg);
                }
                check_safe_atom(body, &mut pos, atoms)?;
                for _ in 0..2 {
                    match safe_read_u8(body, &mut pos)? {
                        TAG_SMALL_INTEGER_EXT => {
                            let _ = safe_read_u8(body, &mut pos)?;
                        }
                        TAG_INTEGER_EXT => {
                            let _ = safe_read_slice(body, &mut pos, 4)?;
                        }
                        _ => return Err(CoreEtfErr::BadArg),
                    }
                }
                let peek_pid = *body.get(pos).ok_or(CoreEtfErr::BadArg)?;
                if !matches!(peek_pid, TAG_NEW_PID_EXT | TAG_PID_EXT) {
                    return Err(CoreEtfErr::BadArg);
                }
                let extra = (num_free_u32 as usize) + 1;
                pending_terms = pending_terms
                    .checked_add(extra)
                    .ok_or(CoreEtfErr::SystemLimit)?;
                if pending_terms > max_pending {
                    return Err(CoreEtfErr::SystemLimit);
                }
            }
            TAG_RECORD_EXT => {
                let field_count = usize::try_from(safe_read_u32_be(body, &mut pos)?)
                    .map_err(|_| CoreEtfErr::SystemLimit)?;
                let is_exp = safe_read_u8(body, &mut pos)?;
                if is_exp > 1 {
                    return Err(CoreEtfErr::BadArg);
                }
                check_safe_atom(body, &mut pos, atoms)?;
                check_safe_atom(body, &mut pos, atoms)?;
                if field_count.saturating_mul(2) > body.len().saturating_sub(pos) {
                    return Err(CoreEtfErr::BadArg);
                }
                for _ in 0..field_count {
                    check_safe_atom(body, &mut pos, atoms)?;
                    if pos > max_bytes {
                        return Err(CoreEtfErr::SystemLimit);
                    }
                }
                pending_terms = pending_terms
                    .checked_add(field_count)
                    .ok_or(CoreEtfErr::SystemLimit)?;
                if pending_terms > max_pending {
                    return Err(CoreEtfErr::SystemLimit);
                }
            }
            TAG_SMALL_TUPLE_EXT | TAG_LARGE_TUPLE_EXT => {
                let arity = if tag == TAG_SMALL_TUPLE_EXT {
                    usize::from(safe_read_u8(body, &mut pos)?)
                } else {
                    usize::try_from(safe_read_u32_be(body, &mut pos)?)
                        .map_err(|_| CoreEtfErr::SystemLimit)?
                };
                if arity > body.len().saturating_sub(pos) {
                    return Err(CoreEtfErr::BadArg);
                }
                pending_terms = pending_terms
                    .checked_add(arity)
                    .ok_or(CoreEtfErr::SystemLimit)?;
                if pending_terms > max_pending {
                    return Err(CoreEtfErr::SystemLimit);
                }
            }
            TAG_LIST_EXT => {
                let len = usize::try_from(safe_read_u32_be(body, &mut pos)?)
                    .map_err(|_| CoreEtfErr::SystemLimit)?;
                let needed = len.checked_add(1).ok_or(CoreEtfErr::SystemLimit)?;
                if needed > body.len().saturating_sub(pos) {
                    return Err(CoreEtfErr::BadArg);
                }
                pending_terms = pending_terms
                    .checked_add(needed)
                    .ok_or(CoreEtfErr::SystemLimit)?;
                if pending_terms > max_pending {
                    return Err(CoreEtfErr::SystemLimit);
                }
            }
            TAG_MAP_EXT => {
                let arity = usize::try_from(safe_read_u32_be(body, &mut pos)?)
                    .map_err(|_| CoreEtfErr::SystemLimit)?;
                let needed = arity.checked_mul(2).ok_or(CoreEtfErr::SystemLimit)?;
                if needed > body.len().saturating_sub(pos) {
                    return Err(CoreEtfErr::BadArg);
                }
                pending_terms = pending_terms
                    .checked_add(needed)
                    .ok_or(CoreEtfErr::SystemLimit)?;
                if pending_terms > max_pending {
                    return Err(CoreEtfErr::SystemLimit);
                }
            }
            TAG_LOCAL_EXT if local_hash_seed.is_some() => {
                local_ext_depth += 1;
                if local_ext_depth > MAX_LOCAL_EXT_NESTING {
                    return Err(CoreEtfErr::BadArg);
                }
                has_local = true;
                let expected = safe_read_u32_be(body, &mut pos)?;
                pending_local = Some(PendingLocal {
                    hash_start: pos,
                    expected,
                    end_pending_terms: pending_terms,
                });
                // The wrapped term takes the wrapper's place.
                pending_terms += 1;
            }
            _ => return Err(CoreEtfErr::BadArg),
        }
        if pos > max_bytes {
            return Err(CoreEtfErr::SystemLimit);
        }
        if let Some(local) = pending_local.take_if(|local| local.end_pending_terms == pending_terms)
        {
            let seed = local_hash_seed.ok_or(CoreEtfErr::BadArg)?;
            let wrapped = body.get(local.hash_start..pos).ok_or(CoreEtfErr::BadArg)?;
            verify_local_ext_hash(seed, wrapped, local.expected)?;
            hashed_bytes += wrapped.len() as u64;
            local_ext_depth = 0;
        }
    }
    Ok(TermScan {
        len: pos,
        hashed_bytes,
        has_local,
    })
}

// ============================================================================
// Iterative Zero-AST Core ETF Helpers (`minor_version: 0 | 1 | 2` + Wide Refs)
// ============================================================================

const EXT_REF_LEN_SHIFT_CORE: u8 = 2;
const EXT_REF_LEN_MASK_CORE: u8 = 0b111;
const EXT_REF_FLAG_WIDE_CORE: u8 = 1 << 5;

#[inline]
fn is_cons_like(w: RawWord) -> bool {
    w.tag() == TAG_CONS || matches!(w.as_overflow_ref(), Some((TAG_CONS, _)))
}

#[inline]
fn is_tuple_like(w: RawWord) -> bool {
    w.tag() == TAG_TUPLE || matches!(w.as_overflow_ref(), Some((TAG_TUPLE, _)))
}

#[inline]
fn is_pointer_like(w: RawWord) -> bool {
    is_cons_like(w) || is_tuple_like(w) || is_boxed_like(w)
}

#[inline]
fn read_cell(src: &impl RawWordSource, cell: RawWord) -> Result<&[RawWord; 2], CoreEtfErr> {
    src.read_tail(cell, TAG_CONS)
        .and_then(|s| s.first_chunk())
        .ok_or(CoreEtfErr::BadArg)
}

/// Encodes a small integer, an atom or `[]`; false for any other term.
#[inline]
fn encode_leaf(
    w: RawWord,
    atoms: &AtomTable,
    minor_version: CoreMinorVersion,
    out: &mut Vec<u8>,
) -> Result<bool, CoreEtfErr> {
    if let Some(v) = w.as_small() {
        encode_small_i64_v1(v, out);
    } else if w.0 == NIL_RAW {
        out.push(TAG_NIL_EXT);
    } else if let Some(atom_id) = w.as_atom() {
        encode_atom_core_id(atom_id, atoms, minor_version, out)?;
    } else {
        return Ok(false);
    }
    Ok(true)
}

/// Encodes `elems` from `next` on up to one that is no leaf, or until the budget is spent.
/// Returns where to go on and the element to encode before that. `written` is the length
/// `out` had when this step began.
#[inline]
fn encode_leaves(
    elems: &[RawWord],
    mut next: usize,
    written: usize,
    (atoms, minor_version): (&AtomTable, CoreMinorVersion),
    out: &mut Vec<u8>,
    budget: &mut StepBudget,
) -> Result<(usize, Option<RawWord>), CoreEtfErr> {
    while let Some(&elem) = elems.get(next) {
        next += 1;
        if !encode_leaf(elem, atoms, minor_version, out)? {
            return Ok((next, Some(elem)));
        }
        budget.nodes += 1;
        if budget.is_spent(out.len() - written) {
            break;
        }
    }
    Ok((next, None))
}

#[inline]
fn is_boxed_like(w: RawWord) -> bool {
    w.tag() == TAG_BOXED || matches!(w.as_overflow_ref(), Some((TAG_BOXED, _)))
}

fn encode_atom_core_id(
    atom_id: u32,
    atoms: &AtomTable,
    minor_version: CoreMinorVersion,
    out: &mut Vec<u8>,
) -> Result<(), CoreEtfErr> {
    atoms
        .with_str(atom_id, |text| {
            encode_atom_core_str(text, minor_version, out)
        })
        .unwrap_or(Err(CoreEtfErr::UnknownAtom(atom_id)))
}

/// Writes this VM's node for a local pid, port or reference and returns the
/// creation to follow it; a `local` encoding names it `NIL` with creation 0.
fn encode_local_node_core(
    ctx: EtfContext<'_>,
    local: bool,
    minor_version: CoreMinorVersion,
    out: &mut Vec<u8>,
) -> Result<u32, CoreEtfErr> {
    if local {
        out.push(TAG_NIL_EXT);
        Ok(0)
    } else {
        encode_atom_core_str(&ctx.local_id.node_name, minor_version, out)?;
        Ok(ctx.local_id.creation)
    }
}

/// The 31-byte NUL-padded `%.20e` text of a minor-version-0 `FLOAT_EXT`
/// (`1.50000000000000000000e+00`).
fn float_ext_text(value: f64) -> [u8; 31] {
    let text = format!("{value:.20e}");
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let sign = if exponent < 0 { '-' } else { '+' };
    let formatted = format!("{mantissa}e{sign}{:02}", exponent.unsigned_abs());
    let mut field = [0u8; 31];
    let bytes = formatted.as_bytes();
    field[..bytes.len().min(31)].copy_from_slice(&bytes[..bytes.len().min(31)]);
    field
}

fn encode_atom_core_str(
    s: &str,
    minor_version: CoreMinorVersion,
    out: &mut Vec<u8>,
) -> Result<(), CoreEtfErr> {
    let char_count = s.chars().count();
    if char_count > MAX_ATOM_CHARACTERS {
        return Err(CoreEtfErr::BadArg);
    }
    if minor_version != CoreMinorVersion::V2 && s.chars().all(|c| u32::from(c) <= 0xFF) {
        // `char_count <= MAX_ATOM_CHARACTERS` above, so it fits the two-byte length.
        out.push(TAG_ATOM_EXT);
        out.extend_from_slice(&(char_count as u16).to_be_bytes());
        out.extend(s.chars().map(|c| c as u8));
        return Ok(());
    }
    let bytes = s.as_bytes();
    if let Ok(len8) = u8::try_from(bytes.len()) {
        out.push(TAG_SMALL_ATOM_UTF8_EXT);
        out.push(len8);
    } else if let Ok(len16) = u16::try_from(bytes.len()) {
        out.push(TAG_ATOM_UTF8_EXT);
        out.extend_from_slice(&len16.to_be_bytes());
    } else {
        return Err(CoreEtfErr::SystemLimit);
    }
    out.extend_from_slice(bytes);
    Ok(())
}

#[inline]
fn encode_small_i64_v1(v: i64, out: &mut Vec<u8>) {
    if (0..=255).contains(&v) {
        out.push(TAG_SMALL_INTEGER_EXT);
        out.push(v as u8);
    } else if let Ok(v32) = i32::try_from(v) {
        out.push(TAG_INTEGER_EXT);
        out.extend_from_slice(&v32.to_be_bytes());
    } else {
        let mag = v.unsigned_abs();
        let le = mag.to_le_bytes();
        let n_bytes = (8 - (mag.leading_zeros() / 8)) as usize;
        out.push(TAG_SMALL_BIG_EXT);
        out.push(n_bytes as u8);
        out.push(u8::from(v < 0));
        if let Some(slice) = le.get(..n_bytes) {
            out.extend_from_slice(slice);
        }
    }
}

fn encode_bigint_v1(is_neg: bool, limbs: &[RawWord], out: &mut Vec<u8>) -> Result<(), CoreEtfErr> {
    let mut active_len = limbs.len();
    while active_len > 0 && limbs.get(active_len - 1).is_some_and(|w| w.0 == 0) {
        active_len -= 1;
    }
    let active = limbs.get(..active_len).unwrap_or(&[]);
    let Some((&top, body)) = active.split_last() else {
        out.push(TAG_SMALL_INTEGER_EXT);
        out.push(0);
        return Ok(());
    };
    if body.is_empty() {
        let mag = top.0;
        if !is_neg && mag <= i32::MAX as u64 {
            encode_small_i64_v1(mag as i64, out);
            return Ok(());
        }
        if is_neg && mag <= i32::MIN.unsigned_abs().into() {
            encode_small_i64_v1(-(mag as i64), out);
            return Ok(());
        }
    }
    let top_bytes = (8 - (top.0.leading_zeros() / 8)) as usize;
    let total_bytes = body
        .len()
        .checked_mul(8)
        .and_then(|b| b.checked_add(top_bytes))
        .ok_or(CoreEtfErr::SystemLimit)?;
    if let Ok(n8) = u8::try_from(total_bytes) {
        out.push(TAG_SMALL_BIG_EXT);
        out.push(n8);
    } else if let Ok(n32) = u32::try_from(total_bytes) {
        out.push(TAG_LARGE_BIG_EXT);
        out.extend_from_slice(&n32.to_be_bytes());
    } else {
        return Err(CoreEtfErr::SystemLimit);
    }
    out.push(u8::from(is_neg));
    for limb in body {
        out.extend_from_slice(&limb.0.to_le_bytes());
    }
    let top_le = top.0.to_le_bytes();
    if let Some(slice) = top_le.get(..top_bytes) {
        out.extend_from_slice(slice);
    }
    Ok(())
}

fn read_exact_16_bytes(src: &impl RawWordSource, w: RawWord) -> Result<[u8; 16], CoreEtfErr> {
    match read_bitstring(src, w) {
        Some((bytes, 128)) => bytes.as_ref().try_into().map_err(|_| CoreEtfErr::BadArg),
        _ => Err(CoreEtfErr::BadArg),
    }
}

/// The bytes behind a [`BitsView`], read in place.
enum BitsBacking<'a> {
    /// A heap binary's payload, eight little-endian bytes to a word.
    Packed(&'a [RawWord]),
    Bytes(&'a [u8]),
}

impl BitsBacking<'_> {
    fn byte(&self, at: usize) -> Option<u8> {
        match self {
            Self::Packed(words) => Some(words.get(at / 8)?.0.to_le_bytes()[at % 8]),
            Self::Bytes(bytes) => bytes.get(at).copied(),
        }
    }

    /// Appends bytes `start..start + n`.
    fn append(&self, start: usize, n: usize, out: &mut Vec<u8>) -> Option<()> {
        let end = start.checked_add(n)?;
        match self {
            Self::Packed(words) => {
                let mut skip = start % 8;
                let mut left = n;
                for word in words.get(start / 8..end.div_ceil(8))? {
                    let take = left.min(8 - skip);
                    out.extend_from_slice(&word.0.to_le_bytes()[skip..skip + take]);
                    left -= take;
                    skip = 0;
                }
            }
            Self::Bytes(bytes) => out.extend_from_slice(bytes.get(start..end)?),
        }
        Some(())
    }
}

/// The bits of a heap, refc or sub binary inside the bytes that back it.
struct BitsView<'a> {
    backing: BitsBacking<'a>,
    bit_offset: usize,
    bit_len: usize,
}

impl<'a> BitsView<'a> {
    fn read(src: &'a impl RawWordSource, w: RawWord) -> Option<Self> {
        let mut tail = src.read_tail(w, TAG_BOXED)?;
        let mut hdr = tail.first()?.0;
        let mut window = None;
        if (hdr & HDR_SUBTAG_MASK) == HDR_SUB_BIN {
            let &[_, orig, byte_off, byte_len] = tail.first_chunk()?;
            let (len_rem, off_rem) = RawWord::sub_bin_rem_bits(hdr);
            let bits = |bytes: RawWord, rem: u8| {
                usize::try_from(bytes.0)
                    .ok()?
                    .checked_mul(8)?
                    .checked_add(usize::from(rem))
            };
            window = Some((bits(byte_off, off_rem)?, bits(byte_len, len_rem)?));
            tail = src.read_tail(orig, TAG_BOXED)?;
            hdr = tail.first()?.0;
        }
        let total = RawWord::header_payload(hdr);
        let backing = match hdr & HDR_SUBTAG_MASK {
            HDR_HEAP_BIN => BitsBacking::Packed(tail.get(1..1 + total.div_ceil(8))?),
            HDR_REFC_BIN => BitsBacking::Bytes(src.read_bin_slice(tail.get(1)?.0 as u32, total)?),
            _ => return None,
        };
        let total_bits = total.checked_mul(8)?;
        let (bit_offset, bit_len) = window.unwrap_or((0, total_bits));
        (bit_offset.checked_add(bit_len)? <= total_bits).then_some(Self {
            backing,
            bit_offset,
            bit_len,
        })
    }

    /// Appends payload bytes `pos..pos + n`, the bits past the end of the last one zeroed.
    fn append_bytes(&self, pos: usize, n: usize, out: &mut Vec<u8>) -> Option<()> {
        let first = self.bit_offset / 8 + pos;
        let written = out.len();
        self.backing.append(first, n, out)?;
        let shift = self.bit_offset % 8;
        if shift != 0 {
            // Each byte takes its low bits from the next one, which is still unshifted.
            let after = self.backing.byte(first + n).unwrap_or(0);
            let bytes = &mut out[written..];
            for at in 0..n {
                let next = bytes.get(at + 1).copied().unwrap_or(after);
                bytes[at] = (bytes[at] << shift) | (next >> (8 - shift));
            }
        }
        let spare = (8 * (pos + n)).saturating_sub(self.bit_len);
        if spare > 0 {
            *out.last_mut()? &= 0xFF << spare;
        }
        Some(())
    }
}

/// Allocates arbitrary bytes as a `HeapBin` (up to `ON_HEAP_BIN_LIMIT`) or `RefcBin` inside
/// `DetachedEtfSlab`.
pub fn alloc_detached_binary(slab: &mut DetachedEtfSlab, bytes: &[u8]) -> RawWord {
    if bytes.len() <= dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT {
        let idx = slab.words.len();
        slab.words.push(RawWord::heap_bin_header(bytes.len()));
        pack_bytes_le_into_proc_vec(&mut slab.words, bytes);
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    } else {
        let bin_id = slab.bins.alloc_shared_bytes(bytes);
        let idx = slab.words.len();
        slab.words.push(RawWord::refc_bin_header(bytes.len()));
        slab.words.push(RawWord(bin_id as u64));
        RawWord::direct(TAG_BOXED, SPACE_DETACHED, idx)
    }
}

// Unused constants check: make sure SMALL_MIN / SMALL_MAX stay verified against RawWord bounds.
const _: () = assert!(SMALL_MIN < 0 && SMALL_MAX > 0);

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_heap::etf_wire::VmIdentity;
    use dreamvm_core_word::NodeIdentityTable;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    #[test]
    fn compressed_huge_declared_len_with_corrupt_or_short_zlib_returns_badarg() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "dream_test@localhost", 1);
        let ctx = EtfContext {
            atoms: &atoms,
            nodes: &nodes,
            local_id: &local_id,
            cold_table: None,
        };

        // 16#FFFFFFFF declared length + corrupt zlib byte -> BadArg (OTP badarg), not SystemLimit.
        let corrupt = [
            ETF_VERSION_MAGIC,
            TAG_COMPRESSED,
            0xFF,
            0xFF,
            0xFF,
            0xFF,
            0x00,
        ];
        assert_eq!(
            binary_to_term_to_detached(&corrupt, ctx).err(),
            Some(CoreEtfErr::BadArg)
        );

        // Declared length > cap + truncated zlib header -> BadArg.
        let mut trunc = vec![ETF_VERSION_MAGIC, TAG_COMPRESSED];
        trunc.extend_from_slice(&((MAX_DECOMPRESSED_ETF_BYTES as u32) + 1).to_be_bytes());
        trunc.extend_from_slice(&[0x78, 0x9C]);
        assert_eq!(
            binary_to_term_to_detached(&trunc, ctx).err(),
            Some(CoreEtfErr::BadArg)
        );

        // Declared length > cap + valid short zlib stream (produces 2 bytes != declared_len) -> BadArg.
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&[TAG_SMALL_INTEGER_EXT, 42]).unwrap();
        let short_zlib = enc.finish().unwrap();
        let mut mismatch = vec![ETF_VERSION_MAGIC, TAG_COMPRESSED, 0xFF, 0xFF, 0xFF, 0xFF];
        mismatch.extend_from_slice(&short_zlib);
        assert_eq!(
            binary_to_term_to_detached(&mismatch, ctx).err(),
            Some(CoreEtfErr::BadArg)
        );

        // Declared length > cap + valid zlib stream that genuinely inflates past cap -> SystemLimit.
        let payload = vec![0u8; 4096];
        let mut enc2 = ZlibEncoder::new(Vec::new(), Compression::best());
        enc2.write_all(&payload).unwrap();
        let big_zlib = enc2.finish().unwrap();
        let mut real_bomb = vec![ETF_VERSION_MAGIC, TAG_COMPRESSED];
        real_bomb.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        real_bomb.extend_from_slice(&big_zlib);
        assert_eq!(
            binary_to_term_to_detached_with_opts(
                &real_bomb,
                ctx,
                CoreBinaryToTermOpts {
                    max_decompressed_bytes: 512,
                    ..Default::default()
                }
            )
            .err(),
            Some(CoreEtfErr::SystemLimit)
        );
    }

    /// The byte length [`scan_term`] finds.
    fn term_extent(
        body: &[u8],
        max_bytes: usize,
        max_containers: usize,
        local_hash_seed: Option<u32>,
    ) -> Result<usize, CoreEtfErr> {
        scan_term(body, None, max_bytes, max_containers, local_hash_seed).map(|scan| scan.len)
    }

    #[test]
    fn term_extent_rejects_oversized_input_early_in_loop() {
        // Large tuple whose element #500 would be an invalid tag (255), far past `max_bytes = 32`.
        // An in-loop `pos > max_bytes` check stops at ~32 bytes with `SystemLimit` instead of
        // walking all the way to the invalid tag at element #500 (`BadArg`).
        let mut body = vec![TAG_LARGE_TUPLE_EXT];
        body.extend_from_slice(&600u32.to_be_bytes());
        for _ in 0..500 {
            body.push(TAG_SMALL_INTEGER_EXT);
            body.push(1);
        }
        body.push(255); // invalid tag well beyond byte 32
        for _ in 501..600 {
            body.push(TAG_SMALL_INTEGER_EXT);
            body.push(1);
        }
        assert_eq!(
            term_extent(&body, 32, 1024, None),
            Err(CoreEtfErr::SystemLimit)
        );
    }

    #[test]
    fn term_extent_and_prepare_local_handle_nested_local_ext_with_depth_cap() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "dream_local@localhost", 1);
        let ctx = EtfContext {
            atoms: &atoms,
            nodes: &nodes,
            local_id: &local_id,
            cold_table: None,
        };

        // Chained `TAG_LOCAL_EXT` (`<<131, 121, H:32, 121, H:32, 97, 42>>`) decodes with exact `[used]`.
        let seed = 0x1234_5678;
        let payload = [TAG_SMALL_INTEGER_EXT, 42];
        let mut h = SelectedBlockHash::new(seed, payload.len());
        h.push(&payload);
        let hash_bytes = h.finish().unwrap().to_be_bytes();
        let wrapped = [&[TAG_LOCAL_EXT], &hash_bytes[..], &payload].concat();

        // A nested `TAG_LOCAL_EXT` needs a seed and the right hash.
        let mut nested_in_tuple = [&[TAG_SMALL_TUPLE_EXT, 1], &wrapped[..]].concat();
        let extent = |body: &[u8], seed| term_extent(body, 1024, 1024, seed);
        assert_eq!(
            extent(&nested_in_tuple, Some(seed)),
            Ok(nested_in_tuple.len())
        );
        assert_eq!(extent(&nested_in_tuple, None), Err(CoreEtfErr::BadArg));
        nested_in_tuple[3] ^= 1;
        assert_eq!(
            extent(&nested_in_tuple, Some(seed)),
            Err(CoreEtfErr::BadArg)
        );

        // Wrapped siblings do not nest, however many there are.
        let mut siblings = vec![TAG_SMALL_TUPLE_EXT, 100];
        siblings.extend(wrapped.repeat(100));
        assert_eq!(extent(&siblings, Some(seed)), Ok(siblings.len()));

        let mut double_local = vec![ETF_VERSION_MAGIC, TAG_LOCAL_EXT];
        double_local.extend_from_slice(&hash_bytes);
        double_local.push(TAG_LOCAL_EXT);
        double_local.extend_from_slice(&hash_bytes);
        double_local.extend_from_slice(&payload);
        double_local.extend_from_slice(&[99, 99]); // trailing ignored bytes

        let (slab, used) = binary_to_term_to_detached_with_opts(
            &double_local,
            ctx,
            CoreBinaryToTermOpts {
                local_hash_seed: Some(seed),
                used: false,
                ..Default::default()
            },
        )
        .expect("double LOCAL_EXT should decode");
        assert_eq!(slab.root.as_small(), Some(42));
        assert_eq!(used, 1 + 5 + 5 + payload.len());

        // Nested `TAG_LOCAL_EXT` inside an outer tuple (`<<131, 104, 1, 121, H:32, 97, 42>>`)
        // verifies `H` over `<<97, 42>>` when `local_hash_seed` is set and rejects a bad hash
        // or missing `local_hash_seed`, matching OTP 29 `external.c` `decoded_size`.
        let mut tuple_nested = vec![ETF_VERSION_MAGIC, TAG_SMALL_TUPLE_EXT, 1, TAG_LOCAL_EXT];
        tuple_nested.extend_from_slice(&hash_bytes);
        tuple_nested.extend_from_slice(&payload);
        let (tuple_slab, tuple_used) = binary_to_term_to_detached_with_opts(
            &tuple_nested,
            ctx,
            CoreBinaryToTermOpts {
                local_hash_seed: Some(seed),
                ..Default::default()
            },
        )
        .expect("tuple containing nested LOCAL_EXT should decode");
        assert_eq!(tuple_used, tuple_nested.len());
        assert_eq!(tuple_slab.root.tag(), dreamvm_core_word::TAG_TUPLE);

        assert_eq!(
            binary_to_term_to_detached_with_opts(
                &tuple_nested,
                ctx,
                CoreBinaryToTermOpts::default()
            )
            .err(),
            Some(CoreEtfErr::BadArg)
        );
        let mut bad_tuple_nested = tuple_nested.clone();
        bad_tuple_nested[4] ^= 0x01;
        assert_eq!(
            binary_to_term_to_detached_with_opts(
                &bad_tuple_nested,
                ctx,
                CoreBinaryToTermOpts {
                    local_hash_seed: Some(seed),
                    ..Default::default()
                },
            )
            .err(),
            Some(CoreEtfErr::BadArg)
        );

        // Excessive `TAG_LOCAL_EXT` nesting fails cleanly with `BadArg`.
        let mut deep = Vec::new();
        for _ in 0..100 {
            deep.push(TAG_LOCAL_EXT);
            deep.extend_from_slice(&hash_bytes);
        }
        deep.extend_from_slice(&payload);
        assert_eq!(
            term_extent(&deep, 4096, 4096, Some(seed)),
            Err(CoreEtfErr::BadArg)
        );
    }

    #[test]
    fn exact_max_decompressed_bytes_cap_is_monotonic_across_modes() {
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "dream_cap@localhost", 1);
        let ctx = EtfContext {
            atoms: &atoms,
            nodes: &nodes,
            local_id: &local_id,
            cold_table: None,
        };

        // `<<131, 109, 0, 0, 0, 3, "abc">>` has body length 8 (`1 + 4 + 3`).
        let body = [TAG_BINARY_EXT, 0, 0, 0, 3, b'a', b'b', b'c'];
        let cap = body.len();
        let mut plain = vec![ETF_VERSION_MAGIC];
        plain.extend_from_slice(&body);
        let mut plain_trailing = plain.clone();
        plain_trailing.extend_from_slice(b"trailing_bytes");

        let exact_opts = CoreBinaryToTermOpts {
            max_decompressed_bytes: cap,
            ..Default::default()
        };
        let exact_safe_opts = CoreBinaryToTermOpts {
            safe: true,
            max_decompressed_bytes: cap,
            ..Default::default()
        };
        let under_opts = CoreBinaryToTermOpts {
            max_decompressed_bytes: cap - 1,
            ..Default::default()
        };

        assert!(binary_to_term_to_detached_with_opts(&plain, ctx, exact_opts).is_ok());
        assert!(binary_to_term_to_detached_with_opts(&plain_trailing, ctx, exact_opts).is_ok());
        assert!(binary_to_term_to_detached_with_opts(&plain, ctx, exact_safe_opts).is_ok());
        assert!(
            binary_to_term_to_detached_with_opts(&plain_trailing, ctx, exact_safe_opts).is_ok()
        );
        assert_eq!(
            binary_to_term_to_detached_with_opts(&plain, ctx, under_opts).err(),
            Some(CoreEtfErr::SystemLimit)
        );
        assert_eq!(
            binary_to_term_to_detached_with_opts(&plain_trailing, ctx, under_opts).err(),
            Some(CoreEtfErr::SystemLimit)
        );

        // Compressed exact cap (`declared_len == cap`).
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&body).unwrap();
        let zlib = enc.finish().unwrap();
        let mut comp = vec![ETF_VERSION_MAGIC, TAG_COMPRESSED];
        comp.extend_from_slice(&(cap as u32).to_be_bytes());
        comp.extend_from_slice(&zlib);
        assert!(binary_to_term_to_detached_with_opts(&comp, ctx, exact_opts).is_ok());
        assert!(binary_to_term_to_detached_with_opts(&comp, ctx, exact_safe_opts).is_ok());
        assert_eq!(
            binary_to_term_to_detached_with_opts(&comp, ctx, under_opts).err(),
            Some(CoreEtfErr::SystemLimit)
        );

        // LOCAL_EXT exact cap (`inner_term.len() == cap`).
        let seed = 0xCAFE_BABE;
        let mut hasher = SelectedBlockHash::new(seed, body.len());
        hasher.push(&body);
        let hash = hasher.finish().unwrap().to_be_bytes();
        let mut local = vec![ETF_VERSION_MAGIC, TAG_LOCAL_EXT];
        local.extend_from_slice(&hash);
        local.extend_from_slice(&body);
        let exact_local = CoreBinaryToTermOpts {
            local_hash_seed: Some(seed),
            max_decompressed_bytes: cap,
            ..Default::default()
        };
        let under_local = CoreBinaryToTermOpts {
            local_hash_seed: Some(seed),
            max_decompressed_bytes: cap - 1,
            ..Default::default()
        };
        assert!(binary_to_term_to_detached_with_opts(&local, ctx, exact_local).is_ok());
        assert_eq!(
            binary_to_term_to_detached_with_opts(&local, ctx, under_local).err(),
            Some(CoreEtfErr::SystemLimit)
        );
    }

    #[test]
    fn failed_frame_or_used_overflow_leaves_zero_cold_refs_on_heap() {
        use dreamvm_core_heap::cold_resources::{SharedColdResourceTable, cold_handle_header};
        use dreamvm_core_heap::etf_wire::local_ref_wire_numbers;
        use dreamvm_core_heap::region::RegionOwner;

        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "dream_cold_rollback@localhost", 1);
        let cold_table = SharedColdResourceTable::new();
        let cold = cold_table.alloc_resource(0xDEAD_BEEFu64);
        let id = cold.id();
        let numbers = local_ref_wire_numbers(
            cold_handle_header(id.kind, id.generation).0,
            u64::from(id.slot_idx),
        );
        let ctx = EtfContext {
            atoms: &atoms,
            nodes: &nodes,
            local_id: &local_id,
            cold_table: Some(&cold_table),
        };

        // Encode a valid local resource reference (NEWER_REFERENCE_EXT) as body bytes.
        let mut cold_ref_body = vec![TAG_NEWER_REFERENCE_EXT, 0, 3];
        let node_bytes = local_id.node_name.as_bytes();
        cold_ref_body.push(TAG_SMALL_ATOM_UTF8_EXT);
        cold_ref_body.push(u8::try_from(node_bytes.len()).expect("short node name"));
        cold_ref_body.extend_from_slice(node_bytes);
        cold_ref_body.extend_from_slice(&local_id.creation.to_be_bytes());
        for num in numbers {
            cold_ref_body.extend_from_slice(&num.to_be_bytes());
        }

        // 1. Corrupted TAG_LOCAL_EXT wrapping the cold resource -> BadArg, zero cold refs.
        let seed = 0x55AA_1234;
        let mut hasher = SelectedBlockHash::new(seed, cold_ref_body.len());
        hasher.push(&cold_ref_body);
        let mut bad_hash = hasher.finish().expect("hash").to_be_bytes();
        bad_hash[0] ^= 0xFF;
        let mut bad_local = vec![ETF_VERSION_MAGIC, TAG_LOCAL_EXT];
        bad_local.extend_from_slice(&bad_hash);
        bad_local.extend_from_slice(&cold_ref_body);

        // 2. Compressed frame wrapping `{ColdResource, <invalid tag>}` -> BadArg, zero cold refs.
        let mut bad_tuple_body = vec![TAG_SMALL_TUPLE_EXT, 2];
        bad_tuple_body.extend_from_slice(&cold_ref_body);
        bad_tuple_body.push(255); // invalid ETF tag after cold resource
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&bad_tuple_body).expect("zlib write");
        let zlib_bytes = enc.finish().expect("zlib finish");
        let mut bad_compressed = vec![ETF_VERSION_MAGIC, TAG_COMPRESSED];
        bad_compressed.extend_from_slice(&(bad_tuple_body.len() as u32).to_be_bytes());
        bad_compressed.extend_from_slice(&zlib_bytes);

        // 3. Valid cold resource term inside a PreparedBinaryToTerm whose outer `span`
        //    overflows `used_word` -> SystemLimit, zero cold refs or heap words published.
        let mut valid_cold_v131 = vec![ETF_VERSION_MAGIC];
        valid_cold_v131.extend_from_slice(&cold_ref_body);
        let overflow_prepared = PreparedBinaryToTerm {
            v131: Cow::Borrowed(&valid_cold_v131),
            opts: EtfDecodeOpts::default(),
            units: 0,
            span: Some(usize::MAX),
            safe_atom_table_id: None,
            local_seed_bound: None,
        };

        let mut owner = RegionOwner::with_capacity(256, 64);
        owner
            .with_heap_mut(|heap| {
                let top_before = heap.young_top;
                assert_eq!(
                    binary_to_term_to_heap_with_opts(
                        &bad_local,
                        heap,
                        ctx,
                        CoreBinaryToTermOpts {
                            local_hash_seed: Some(seed),
                            ..Default::default()
                        },
                        None,
                        None,
                    )
                    .err(),
                    Some(CoreEtfErr::BadArg)
                );
                assert!(heap.cold.is_empty());
                assert_eq!(heap.young_top, top_before);

                assert_eq!(
                    binary_to_term_to_heap(&bad_compressed, heap, ctx).err(),
                    Some(CoreEtfErr::BadArg)
                );
                assert!(heap.cold.is_empty());
                assert_eq!(heap.young_top, top_before);

                assert_eq!(
                    decode_prepared_to_heap(&overflow_prepared, heap, ctx, None, true, None, None)
                        .err(),
                    Some(CoreEtfErr::SystemLimit)
                );
                assert!(
                    heap.cold.is_empty(),
                    "failed decode_prepared_to_heap must not leave orphan ColdRef entries"
                );
                assert_eq!(heap.young_top, top_before);
            })
            .expect("heap_mut");
    }

    #[test]
    fn empty_bit_binary_is_badarg_with_or_without_a_tail_byte() {
        let mut body = vec![TAG_BIT_BINARY_EXT];
        body.extend_from_slice(&0u32.to_be_bytes());
        assert_eq!(term_extent(&body, 64, 16, None), Err(CoreEtfErr::BadArg));
        body.push(3);
        assert_eq!(term_extent(&body, 64, 16, None), Err(CoreEtfErr::BadArg));
        let mut one = vec![TAG_BIT_BINARY_EXT];
        one.extend_from_slice(&1u32.to_be_bytes());
        one.extend_from_slice(&[3, 0b1010_0000]);
        assert_eq!(term_extent(&one, 64, 16, None), Ok(one.len()));
    }

    fn atom_bytes(s: &str, minor_version: CoreMinorVersion) -> Vec<u8> {
        let mut out = Vec::new();
        encode_atom_core_str(s, minor_version, &mut out).expect("atom");
        out
    }

    #[test]
    fn atom_encoding_picks_latin1_only_below_minor_version_two() {
        assert_eq!(
            atom_bytes("ab", CoreMinorVersion::V1),
            [TAG_ATOM_EXT, 0, 2, b'a', b'b']
        );
        // One character, one latin-1 byte, though two UTF-8 bytes.
        assert_eq!(
            atom_bytes("\u{e9}", CoreMinorVersion::V1),
            [TAG_ATOM_EXT, 0, 1, 0xE9]
        );
        // Not latin-1: the partial latin-1 prefix must not leak into the UTF-8 form.
        assert_eq!(
            atom_bytes("a\u{3bb}", CoreMinorVersion::V1),
            [TAG_SMALL_ATOM_UTF8_EXT, 3, b'a', 0xCE, 0xBB]
        );
        assert_eq!(
            atom_bytes("ab", CoreMinorVersion::V2),
            [TAG_SMALL_ATOM_UTF8_EXT, 2, b'a', b'b']
        );
        let mut out = vec![0x55];
        let too_long = "a".repeat(MAX_ATOM_CHARACTERS + 1);
        assert_eq!(
            encode_atom_core_str(&too_long, CoreMinorVersion::V1, &mut out),
            Err(CoreEtfErr::BadArg)
        );
        assert_eq!(out, [0x55], "a rejected atom writes nothing");
    }

    fn bigint_bytes(is_neg: bool, limbs: &[u64]) -> Vec<u8> {
        let limbs: Vec<RawWord> = limbs.iter().map(|&l| RawWord(l)).collect();
        let mut out = Vec::new();
        encode_bigint_v1(is_neg, &limbs, &mut out).expect("bigint");
        out
    }

    #[test]
    fn bigint_encoding_switches_forms_at_the_i32_boundary() {
        const TWO_31: u64 = 1 << 31;
        assert_eq!(
            bigint_bytes(true, &[TWO_31 - 1]),
            [TAG_INTEGER_EXT, 0x80, 0, 0, 1]
        );
        // `-2^31` is the most negative `INTEGER_EXT`.
        assert_eq!(
            bigint_bytes(true, &[TWO_31]),
            [TAG_INTEGER_EXT, 0x80, 0, 0, 0]
        );
        assert_eq!(
            bigint_bytes(true, &[TWO_31 + 1]),
            [TAG_SMALL_BIG_EXT, 4, 1, 1, 0, 0, 0x80]
        );
        assert_eq!(
            bigint_bytes(false, &[TWO_31]),
            [TAG_SMALL_BIG_EXT, 4, 0, 0, 0, 0, 0x80]
        );
        assert_eq!(
            bigint_bytes(false, &[TWO_31 - 1]),
            [TAG_INTEGER_EXT, 0x7F, 0xFF, 0xFF, 0xFF]
        );
    }

    #[test]
    fn detached_binaries_switch_to_refc_just_past_the_heap_bin_limit() {
        use dreamvm_core_heap::binary::ON_HEAP_BIN_LIMIT;
        let mut slab = DetachedEtfSlab::default();
        let heap_at = slab.words.len();
        alloc_detached_binary(&mut slab, &[0xFF; ON_HEAP_BIN_LIMIT]);
        assert_eq!(
            slab.words[heap_at],
            RawWord::heap_bin_header(ON_HEAP_BIN_LIMIT)
        );
        let refc_at = slab.words.len();
        alloc_detached_binary(&mut slab, &[0xFF; ON_HEAP_BIN_LIMIT + 1]);
        assert_eq!(
            slab.words[refc_at],
            RawWord::refc_bin_header(ON_HEAP_BIN_LIMIT + 1)
        );
    }

    /// `{Bits}` as a sub-binary of the 2-byte heap binary `AB CD`, `bit_off` bits in.
    fn encode_sub_bin(
        bit_off_rem: u8,
        byte_len: usize,
        bit_len_rem: u8,
    ) -> Result<Vec<u8>, CoreEtfErr> {
        use dreamvm_core_heap::binary::{alloc_binary_raw, alloc_sub_bin_raw};
        use dreamvm_core_heap::region::RegionOwner;
        let atoms = AtomTable::with_bootstrap();
        let nodes = NodeIdentityTable::new();
        let local_id = VmIdentity::new(&atoms, "dream_subbin@localhost", 1);
        let ctx = EtfContext {
            atoms: &atoms,
            nodes: &nodes,
            local_id: &local_id,
            cold_table: None,
        };
        let mut owner = RegionOwner::with_capacity(4096, 64);
        let (root, overflow) = owner
            .with_heap_mut(|heap| {
                let orig = alloc_binary_raw(heap, &[0xAB, 0xCD]);
                alloc_sub_bin_raw(heap, bit_len_rem, bit_off_rem, orig, 0, byte_len)
                    .expect("sub binary")
            })
            .expect("heap");
        assert!(overflow.is_none());
        owner
            .with_turn_read(root, |read, _| term_to_binary(read, root, ctx))
            .expect("turn read")
    }

    #[test]
    fn shifted_sub_binary_reads_its_window_and_rejects_one_past_the_backing() {
        // Bits 4..16 of `AB CD`: the last window byte has no following backing byte.
        let body = encode_sub_bin(4, 1, 4).expect("window inside the backing");
        assert_eq!(body[..2], [ETF_VERSION_MAGIC, TAG_BIT_BINARY_EXT]);
        assert_eq!(body[2..], [0, 0, 0, 2, 4, 0xBC, 0xD0]);
        // Bits 4..20 would need a third backing byte; zero must not be invented for it.
        assert_eq!(encode_sub_bin(4, 2, 0), Err(CoreEtfErr::BadArg));
    }
}
