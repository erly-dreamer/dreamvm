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

use dreamvm_core_heap::ProcWordVec;
use dreamvm_core_heap::compare::beam_cmp_in_source;
use dreamvm_core_heap::etf_wire::{
    DetachedEtfSlab, ETF_VERSION_MAGIC, EXT_KIND_PID, EXT_KIND_PORT, EXT_KIND_REF,
    EXT_REF_NODE_SLOT_MASK, EtfContext, EtfDecodeErr, EtfDecodeOpts, EtfEncodeErr, ExportEntries,
    IovecMark, LocalFunDecoder, LocalFunEncoder, LocalFunWireMeta, MAX_ATOM_CHARACTERS,
    MAX_BIGINT_BYTES, MAX_ETF_BYTES, MAX_ETF_CONTAINERS, MAX_REF_IDS, RawWordSource,
    ResolveLocalFunFn, ScalarPair, TAG_ATOM_EXT, TAG_ATOM_UTF8_EXT, TAG_BINARY_EXT,
    TAG_BIT_BINARY_EXT, TAG_EXPORT_EXT, TAG_FLOAT_EXT, TAG_INTEGER_EXT, TAG_LARGE_BIG_EXT,
    TAG_LARGE_TUPLE_EXT, TAG_LIST_EXT, TAG_MAP_EXT, TAG_NEW_FLOAT_EXT, TAG_NEW_FUN_EXT,
    TAG_NEW_PID_EXT, TAG_NEW_PORT_EXT, TAG_NEW_REFERENCE_EXT, TAG_NEWER_REFERENCE_EXT, TAG_NIL_EXT,
    TAG_PID_EXT, TAG_PORT_EXT, TAG_RECORD_EXT, TAG_REFERENCE_EXT, TAG_SMALL_ATOM_EXT,
    TAG_SMALL_ATOM_UTF8_EXT, TAG_SMALL_BIG_EXT, TAG_SMALL_INTEGER_EXT, TAG_SMALL_TUPLE_EXT,
    TAG_STRING_EXT, TAG_V4_PORT_EXT, collect_map_pairs_iter, decode_etf_fast_probe,
    decode_etf_v131_to_detached_checked, decode_etf_v131_to_heap_checked, encode_etf_fast_probe,
    local_ref_wire_numbers,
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

/// ETF node-local hash wrapper tag (`121`).
pub const TAG_LOCAL_EXT: u8 = 121;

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
/// iovec can reference. A compressed encoding is one block, so none are reported.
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
    /// More frames remain; caller may suspend and resume on a later turn.
    Paused,
    /// The entire term body has been encoded; call [`CoreTermEncoder::finish`].
    Done,
}

/// Explicit GC-safe workstack encoder for `term_to_binary/1,2` and
/// `term_to_iovec/1,2`.
///
/// All heap [`RawWord`]s live in `work_words` and `referenced[*].source`, so
/// callers can sync them through a process root vector across GC pauses.
pub struct CoreTermEncoder {
    opts: CoreTermToBinaryOpts,
    iovec: bool,
    body_start: usize,
    frames: Vec<EncodeFrame>,
    work_words: Vec<RawWord>,
    out: Vec<u8>,
    referenced: Vec<IovecMark>,
}

enum EncodeFrame {
    /// Pop one term from `work_words` and encode it.
    Term,
    /// Pop one list spine cursor from `work_words`.
    ListSpine,
    /// Peek top of `work_words` as tuple word, encode `next`, pop when finished.
    TupleElems { next: usize, arity: usize },
    /// Patch the 4-byte `NEW_FUN_EXT` size at `size_offset`.
    PatchNewFunSize { size_offset: usize },
}

/// Minimum byte length of an off-heap aligned binary to reference in an iovec.
const IOVEC_REF_MIN_BYTES: usize = 64;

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
            frames: vec![EncodeFrame::Term],
            work_words: vec![root],
            out,
            referenced: Vec::new(),
        })
    }

    /// Copies every heap [`RawWord`] owned by this encoder into `roots` so GC
    /// traces and relocates them across suspended turns.
    pub fn sync_roots_to(&self, roots: &mut ProcWordVec) {
        roots.clear();
        for mark in &self.referenced {
            roots.push(mark.source);
        }
        roots.extend_from_slice(&self.work_words);
    }

    /// Restores potentially GC-relocated [`RawWord`]s from `roots` before
    /// resuming [`Self::step_chunk`].
    pub fn sync_roots_from(&mut self, roots: &[RawWord]) {
        let n_refs = self.referenced.len();
        for (mark, &w) in self.referenced.iter_mut().zip(roots.iter().take(n_refs)) {
            mark.source = w;
        }
        self.work_words.clear();
        if let Some(rest) = roots.get(n_refs..) {
            self.work_words.extend_from_slice(rest);
        }
    }

    /// Encodes up to `max_bytes` of output or `max_nodes` term nodes, returning
    /// `(step, bytes_produced, nodes_visited)`.
    ///
    /// # Errors
    /// Returns [`CoreEtfErr`] on invalid terms, unknown atoms/nodes, or limits.
    pub fn step_chunk(
        &mut self,
        src: &impl RawWordSource,
        ctx: EtfContext<'_>,
        resolve_fun: Option<ResolveLocalFunFn<'_>>,
        max_bytes: usize,
        max_nodes: usize,
    ) -> Result<(CoreEncodeStep, usize, usize), CoreEtfErr> {
        let start_out = self.out.len();
        let mut nodes = 0usize;
        let minor_version = self.opts.minor_version;
        let local = self.opts.local;
        let deterministic = self.opts.deterministic;

        while let Some(frame) = self.frames.pop() {
            match frame {
                EncodeFrame::ListSpine => {
                    let cur = self.work_words.pop().ok_or(CoreEtfErr::BadArg)?;
                    if is_cons_like(cur) {
                        let pair = src
                            .read_tail(cur, TAG_CONS)
                            .and_then(|s| s.get(..2))
                            .ok_or(CoreEtfErr::BadArg)?;
                        self.frames.push(EncodeFrame::ListSpine);
                        self.work_words.push(pair[1]);
                        self.frames.push(EncodeFrame::Term);
                        self.work_words.push(pair[0]);
                    } else if cur.0 == NIL_RAW {
                        self.out.push(TAG_NIL_EXT);
                    } else {
                        self.frames.push(EncodeFrame::Term);
                        self.work_words.push(cur);
                    }
                }
                EncodeFrame::TupleElems { next, arity } => {
                    let tuple_word = *self.work_words.last().ok_or(CoreEtfErr::BadArg)?;
                    let tail = src
                        .read_tail(tuple_word, TAG_TUPLE)
                        .ok_or(CoreEtfErr::BadArg)?;
                    let elems = tail.get(1..1 + arity).ok_or(CoreEtfErr::BadArg)?;
                    let elem = *elems.get(next).ok_or(CoreEtfErr::BadArg)?;
                    if next + 1 < arity {
                        self.frames.push(EncodeFrame::TupleElems {
                            next: next + 1,
                            arity,
                        });
                    } else {
                        let _ = self.work_words.pop();
                    }
                    self.frames.push(EncodeFrame::Term);
                    self.work_words.push(elem);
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
                EncodeFrame::Term => {
                    let w = self.work_words.pop().ok_or(CoreEtfErr::BadArg)?;
                    nodes += 1;
                    self.encode_one_term(
                        src,
                        w,
                        ctx,
                        minor_version,
                        local,
                        deterministic,
                        resolve_fun,
                    )?;
                    if !self.frames.is_empty()
                        && (nodes >= max_nodes || self.out.len() - start_out >= max_bytes)
                    {
                        return Ok((CoreEncodeStep::Paused, self.out.len() - start_out, nodes));
                    }
                }
            }
        }
        Ok((CoreEncodeStep::Done, self.out.len() - start_out, nodes))
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_one_term(
        &mut self,
        src: &impl RawWordSource,
        w: RawWord,
        ctx: EtfContext<'_>,
        minor_version: CoreMinorVersion,
        local: bool,
        deterministic: bool,
        resolve_fun: Option<ResolveLocalFunFn<'_>>,
    ) -> Result<(), CoreEtfErr> {
        let out = &mut self.out;
        if let Some(v) = w.as_small() {
            encode_small_i64_v1(v, out);
            return Ok(());
        }
        if w.0 == NIL_RAW {
            out.push(TAG_NIL_EXT);
            return Ok(());
        }
        if w.0 == EMPTY_TUPLE_RAW {
            out.push(TAG_SMALL_TUPLE_EXT);
            out.push(0);
            return Ok(());
        }
        if let Some(atom_id) = w.as_atom() {
            return encode_atom_core_id(atom_id, ctx.atoms, minor_version, out);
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
            if write_string_ext_if_byte_list(src, w, out) {
                return Ok(());
            }
            let len = count_cons_len_v1(src, w)?;
            out.push(TAG_LIST_EXT);
            out.extend_from_slice(&len.to_be_bytes());
            self.frames.push(EncodeFrame::ListSpine);
            self.work_words.push(w);
            return Ok(());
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
                self.frames.push(EncodeFrame::TupleElems { next: 0, arity });
                self.work_words.push(w);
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
                HDR_HEAP_BIN | HDR_REFC_BIN | HDR_SUB_BIN => {
                    let written = out.len();
                    encode_bitstring_v1(src, w, out)?;
                    if self.iovec && out.get(written) == Some(&TAG_BINARY_EXT) {
                        let payload_len = out.len() - written - 5;
                        if payload_len > IOVEC_REF_MIN_BYTES {
                            let aligned = match hdr & HDR_SUBTAG_MASK {
                                HDR_REFC_BIN => true,
                                HDR_SUB_BIN => RawWord::sub_bin_rem_bits(hdr).1 == 0,
                                _ => false,
                            };
                            if aligned {
                                self.referenced.push(IovecMark {
                                    start: written + 5,
                                    len: payload_len,
                                    source: w,
                                });
                            }
                        }
                    }
                }
                HDR_FLATMAP | HDR_HAMT_NODE => {
                    let mut pairs = collect_map_pairs_iter(src, w).ok_or(CoreEtfErr::BadArg)?;
                    let len32 = u32::try_from(pairs.len()).map_err(|_| CoreEtfErr::SystemLimit)?;
                    if deterministic && pairs.len() > 1 {
                        pairs.sort_by(|(ka, _), (kb, _)| {
                            beam_cmp_in_source(src, Some(ctx.atoms), *ka, *kb, true)
                        });
                    }
                    out.push(TAG_MAP_EXT);
                    out.extend_from_slice(&len32.to_be_bytes());
                    for &(k, v) in pairs.iter().rev() {
                        self.frames.push(EncodeFrame::Term);
                        self.work_words.push(v);
                        self.frames.push(EncodeFrame::Term);
                        self.work_words.push(k);
                    }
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
                        self.frames
                            .push(EncodeFrame::PatchNewFunSize { size_offset });
                        self.frames.push(EncodeFrame::Term);
                        self.work_words.push(fv);
                        self.frames.push(EncodeFrame::Term);
                        self.work_words.push(creator_w);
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
                        self.frames
                            .push(EncodeFrame::PatchNewFunSize { size_offset });
                        for &fv in free_vars.iter().rev() {
                            self.frames.push(EncodeFrame::Term);
                            self.work_words.push(fv);
                        }
                        self.frames.push(EncodeFrame::Term);
                        self.work_words.push(creator_w);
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
                        self.frames
                            .push(EncodeFrame::PatchNewFunSize { size_offset });
                        for &fv in free_vars.iter().rev() {
                            self.frames.push(EncodeFrame::Term);
                            self.work_words.push(fv);
                        }
                        self.frames.push(EncodeFrame::Term);
                        self.work_words.push(creator);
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
                        self.frames.push(EncodeFrame::Term);
                        self.work_words.push(v);
                    }
                }
                _ => return Err(CoreEtfErr::UnsupportedTerm),
            }
            return Ok(());
        }
        Err(CoreEtfErr::BadArg)
    }

    /// Finalizes `local` block hashing and optional zlib compression, returning
    /// the finished [`CoreIovecEncoding`].
    ///
    /// # Errors
    /// Returns [`CoreEtfErr`] if framing or compression limits are exceeded.
    pub fn finish(mut self) -> Result<CoreIovecEncoding, CoreEtfErr> {
        if self.opts.local {
            let inner_body = self.out.get(self.body_start..).ok_or(CoreEtfErr::BadArg)?;
            let mut hasher = SelectedBlockHash::new(self.opts.local_hash_seed, inner_body.len());
            hasher.push(inner_body);
            let digest = hasher
                .finish_with_last_iov_segment_len(last_iovec_fragment(
                    inner_body.len(),
                    self.body_start,
                    &self.referenced,
                ))
                .ok_or(CoreEtfErr::BadArg)?;
            if let Some(hash_slot) = self.out.get_mut(2..6) {
                hash_slot.copy_from_slice(&digest.to_be_bytes());
            }
        }

        let compressed = matches!(self.opts.compressed, Some(level) if level > 0);
        let bytes = match self.opts.compressed {
            None | Some(0) => self.out,
            Some(level) => {
                let full_body = self.out.get(1..).ok_or(CoreEtfErr::BadArg)?;
                let body_len = full_body.len();
                if body_len < 5 {
                    self.out
                } else {
                    let declared_len =
                        u32::try_from(body_len).map_err(|_| CoreEtfErr::SystemLimit)?;
                    let max_compressed = body_len.saturating_sub(5);
                    let mut compressed_buf = vec![0u8; max_compressed];
                    let mut compressor = Compress::new(Compression::new(u32::from(level)), true);
                    let status =
                        compressor.compress(full_body, &mut compressed_buf, FlushCompress::Finish);
                    let total_out = usize::try_from(compressor.total_out()).unwrap_or(usize::MAX);
                    if matches!(status, Ok(Status::StreamEnd)) && total_out <= max_compressed {
                        let mut framed = Vec::with_capacity(6 + total_out);
                        framed.push(ETF_VERSION_MAGIC);
                        framed.push(TAG_COMPRESSED);
                        framed.extend_from_slice(&declared_len.to_be_bytes());
                        if let Some(comp_slice) = compressed_buf.get(..total_out) {
                            framed.extend_from_slice(comp_slice);
                        }
                        framed
                    } else {
                        self.out
                    }
                }
            }
        };

        Ok(CoreIovecEncoding {
            bytes,
            referenced: if compressed {
                Vec::new()
            } else {
                self.referenced
            },
            prefix_len: if self.opts.local && !compressed { 6 } else { 0 },
        })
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
    decode_prepared_to_heap(&prepared, heap, ctx, opts.used, exports, local_funs)
        .map(|(decoded, _)| decoded)
}

/// Decodes `prepared` into `heap`, as `{Term, BytesUsed}` when `used`,
/// resolving `EXPORT_EXT` funs through `exports` and local funs through
/// `local_funs`, with
/// the work it cost in OTP's `binary_to_term` units ([`PreparedBinaryToTerm::units`]).
///
/// # Errors
/// Returns [`CoreEtfErr`] if the term is malformed or fails its checks.
pub fn decode_prepared_to_heap(
    prepared: &PreparedBinaryToTerm<'_>,
    heap: &mut HeapMut<'_>,
    ctx: EtfContext<'_>,
    used: bool,
    exports: Option<ExportEntries<'_>>,
    local_funs: Option<&dyn LocalFunDecoder>,
) -> Result<(CoreDecodedTerm, u64), CoreEtfErr> {
    // Validate `used_word` bounds before mutating `heap` so a post-decode
    // `SystemLimit` cannot leave committed heap words, off-heap binaries, or
    // `ColdRef` custody entries behind on `Err`.
    let prechecked_span_word = if used {
        match prepared.span {
            Some(span) => Some(used_word(span)?),
            None => {
                let _ = used_word(prepared.v131.len())?;
                None
            }
        }
    } else {
        None
    };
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
        let used_w = match prechecked_span_word {
            Some(word) => word,
            None => used_word(decoded.bytes_consumed)?,
        };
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
    let (mut slab, used) = binary_to_term_to_detached_with_exports(bytes, ctx, opts, None)?;
    if opts.used {
        let used_word = used_word(used)?;
        let idx = slab.words.len();
        slab.words.push(RawWord::tuple_header(2));
        slab.words.push(slab.root);
        slab.words.push(used_word);
        slab.root = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, idx);
    }
    Ok((slab, used))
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
    Ok((slab, decoded.bytes_consumed))
}

/// A `binary_to_term` input made ready to decode: the v131 bytes to decode,
/// with their options, and the input bytes the term spans.
///
/// Preparing inflates a compressed binary, unwraps and hash-checks a
/// `LOCAL_EXT` (`121`) term and, for `safe`, checks every atom the term names,
/// all before anything is decoded.
pub struct PreparedBinaryToTerm<'a> {
    /// The bytes to decode, with their version byte.
    pub v131: Cow<'a, [u8]>,
    /// The options to decode them under.
    pub opts: EtfDecodeOpts,
    /// OTP's `binary_to_term` work units (`external.c`) the preparation cost:
    /// a unit an inflated or hashed byte.
    pub units: u64,
    /// The input bytes the term spans, when preparing already knows them: a
    /// compressed frame, or a `LOCAL_EXT` term. `None` takes the decoder's count.
    span: Option<usize>,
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
    let Some((&ver, rest)) = bytes.split_first() else {
        return Err(CoreEtfErr::BadArg);
    };
    if ver != ETF_VERSION_MAGIC {
        return Err(CoreEtfErr::BadArg);
    }
    let Some(&tag) = rest.first() else {
        return Err(CoreEtfErr::BadArg);
    };

    // With `opts.safe`, every atom in the term (including `ATOM_UTF8_EXT`,
    // `SMALL_ATOM_UTF8_EXT`, `ATOM_EXT`, `SMALL_ATOM_EXT`, `EXPORT_EXT`, `NEW_FUN_EXT`,
    // `RECORD_EXT`, and external PID/Port/Ref node atoms) is checked before decoding with
    // `safe: false`, so known node atoms with previously unseen creations decode identically
    // to `erlang:binary_to_term(Bin, [safe])`.
    let decode_opts = EtfDecodeOpts {
        safe: false,
        used: opts.used,
        max_bytes: opts.max_decompressed_bytes,
        max_containers: opts.max_containers,
        local: false,
    };
    let safe_atoms = opts.safe.then_some(atoms);

    if tag == TAG_COMPRESSED {
        let Some((len_bytes, zlib_stream)) = rest.get(1..).and_then(|s| s.split_first_chunk::<4>())
        else {
            return Err(CoreEtfErr::BadArg);
        };
        let declared_len = u32::from_be_bytes(*len_bytes) as usize;
        if declared_len == 0 {
            return Err(CoreEtfErr::BadArg);
        }
        let (inflated_v131, compressed_used) =
            decompress_etf_body_bounded(zlib_stream, declared_len, opts.max_decompressed_bytes)?;
        // `[used]` counts the whole compressed frame; the term need not fill
        // the inflated bytes.
        let span_bytes = 6usize
            .checked_add(compressed_used)
            .ok_or(CoreEtfErr::SystemLimit)?;
        if opts.used {
            let _ = used_word(span_bytes)?;
        }
        let span = Some(span_bytes);
        let body = inflated_v131.get(1..).ok_or(CoreEtfErr::BadArg)?;
        if body.first() == Some(&TAG_LOCAL_EXT) {
            let local = prepare_local(body, opts.local_hash_seed, decode_opts, safe_atoms)?;
            return Ok(PreparedBinaryToTerm {
                units: declared_len as u64 + local.units,
                span,
                ..local
            });
        }
        if safe_atoms.is_some() || opts.local_hash_seed.is_some() {
            let (extent, last_local) = term_extent_with_local(
                body,
                safe_atoms,
                decode_opts.max_bytes,
                decode_opts.max_containers,
                opts.local_hash_seed.is_some(),
            )?;
            if let Some((hash_start, expected)) = last_local {
                let seed = opts.local_hash_seed.ok_or(CoreEtfErr::BadArg)?;
                verify_local_ext_hash(seed, &body[hash_start..extent], expected)?;
                return Ok(PreparedBinaryToTerm {
                    v131: Cow::Owned(inflated_v131),
                    opts: EtfDecodeOpts {
                        local: true,
                        ..decode_opts
                    },
                    units: declared_len as u64,
                    span,
                });
            }
        }
        return Ok(PreparedBinaryToTerm {
            v131: Cow::Owned(inflated_v131),
            opts: decode_opts,
            units: declared_len as u64,
            span,
        });
    }
    if tag == TAG_LOCAL_EXT {
        return prepare_local(rest, opts.local_hash_seed, decode_opts, safe_atoms);
    }
    // The term decodes from the front of the input. When `safe` walks it
    // anyway, when `local_hash_seed` permits inner `TAG_LOCAL_EXT` wrappers,
    // or when the input is longer than the decoder accepts, inspect the term.
    let mut final_opts = decode_opts;
    let v131 = if safe_atoms.is_some()
        || rest.len() > decode_opts.max_bytes
        || (opts.local_hash_seed.is_some() && rest.contains(&TAG_LOCAL_EXT))
    {
        let (extent, last_local) = term_extent_with_local(
            rest,
            safe_atoms,
            decode_opts.max_bytes,
            decode_opts.max_containers,
            opts.local_hash_seed.is_some(),
        )?;
        if let Some((hash_start, expected)) = last_local {
            let seed = opts.local_hash_seed.ok_or(CoreEtfErr::BadArg)?;
            verify_local_ext_hash(seed, &rest[hash_start..extent], expected)?;
            final_opts.local = true;
        }
        &bytes[..1 + extent]
    } else {
        bytes
    };
    Ok(PreparedBinaryToTerm {
        v131: Cow::Borrowed(v131),
        opts: final_opts,
        units: 0,
        span: None,
    })
}

/// Maximum nesting depth of `TAG_LOCAL_EXT` (`121`) headers accepted in one term.
const MAX_LOCAL_EXT_NESTING: usize = 64;

fn verify_local_ext_hash(seed: u32, slice: &[u8], expected: u32) -> Result<(), CoreEtfErr> {
    let mut hasher = SelectedBlockHash::new(seed, slice.len());
    hasher.push(slice);
    if hasher.finish().ok_or(CoreEtfErr::BadArg)? != expected {
        return Err(CoreEtfErr::BadArg);
    }
    Ok(())
}

/// Prepares the `LOCAL_EXT` term at the front of `local_body`: its hash must
/// match the term's own bytes before anything is decoded, as `decoded_size`
/// checks it in `external.c`.
fn prepare_local<'a>(
    local_body: &[u8],
    local_hash_seed: Option<u32>,
    opts: EtfDecodeOpts,
    safe_atoms: Option<&AtomTable>,
) -> Result<PreparedBinaryToTerm<'a>, CoreEtfErr> {
    let seed = local_hash_seed.ok_or(CoreEtfErr::BadArg)?;
    let mut cur = local_body;
    let mut expected = 0u32;
    let mut prefix_bytes = 0usize;
    let mut depth = 0usize;
    while let Some((hdr, rest)) = cur.split_first_chunk::<5>() {
        if hdr[0] != TAG_LOCAL_EXT {
            break;
        }
        depth += 1;
        if depth > MAX_LOCAL_EXT_NESTING {
            return Err(CoreEtfErr::BadArg);
        }
        expected = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]);
        prefix_bytes += 5;
        cur = rest;
    }
    if depth == 0 {
        return Err(CoreEtfErr::BadArg);
    }
    let opts = EtfDecodeOpts {
        local: true,
        ..opts
    };
    let (extent, inner_local) =
        term_extent_with_local(cur, safe_atoms, opts.max_bytes, opts.max_containers, true)?;
    if depth.saturating_add(usize::from(inner_local.is_some())) > MAX_LOCAL_EXT_NESTING {
        return Err(CoreEtfErr::BadArg);
    }
    let term = &cur[..extent];
    let (hash_slice, hash_expected) = match inner_local {
        Some((inner_start, inner_expected)) => (&term[inner_start..], inner_expected),
        None => (term, expected),
    };
    verify_local_ext_hash(seed, hash_slice, hash_expected)?;
    let span_bytes = 1usize
        .checked_add(prefix_bytes)
        .and_then(|n| n.checked_add(term.len()))
        .ok_or(CoreEtfErr::SystemLimit)?;
    if opts.used {
        let _ = used_word(span_bytes)?;
    }
    let mut v131 = Vec::with_capacity(1 + term.len());
    v131.push(ETF_VERSION_MAGIC);
    v131.extend_from_slice(term);
    Ok(PreparedBinaryToTerm {
        units: v131.len() as u64,
        v131: Cow::Owned(v131),
        opts,
        // The version byte, the `LOCAL_EXT` header(s) and the term.
        span: Some(span_bytes),
    })
}

impl PreparedBinaryToTerm<'_> {
    /// The same preparation, owning its bytes, for a decode that outlives
    /// the input.
    #[must_use]
    pub fn into_owned(self) -> PreparedBinaryToTerm<'static> {
        PreparedBinaryToTerm {
            v131: Cow::Owned(self.v131.into_owned()),
            opts: self.opts,
            units: self.units,
            span: self.span,
        }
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

/// The byte length of the first term in `body` (after the version byte),
/// walked without decoding it. With `safe_atoms`, every atom the term names
/// must already exist, as `binary_to_term(Bin, [safe])` requires. A term
/// longer than `max_bytes` is `system_limit`.
#[cfg(test)]
fn term_extent(
    body: &[u8],
    safe_atoms: Option<&AtomTable>,
    max_bytes: usize,
    max_containers: usize,
    local: bool,
) -> Result<usize, CoreEtfErr> {
    term_extent_with_local(body, safe_atoms, max_bytes, max_containers, local)
        .map(|(extent, _)| extent)
}

/// Like [`term_extent`], also returning `(hash_start, expected_hash)` for the
/// last `TAG_LOCAL_EXT` (`121`) encountered inside `body`, matching OTP's
/// single `(hash_start, expected_hash)` cursor in `external.c` `decoded_size`.
fn term_extent_with_local(
    body: &[u8],
    safe_atoms: Option<&AtomTable>,
    max_bytes: usize,
    max_containers: usize,
    local: bool,
) -> Result<(usize, Option<(usize, u32)>), CoreEtfErr> {
    let atoms = safe_atoms;
    let eff_max_bytes = max_bytes.min(MAX_ETF_BYTES);
    let mut pos = 0usize;
    let mut pending_terms = 1usize;
    let mut local_ext_depth = 0usize;
    let mut last_local_ext: Option<(usize, u32)> = None;
    let max_pending = max_containers.saturating_add(1);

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
                if len > eff_max_bytes {
                    return Err(CoreEtfErr::SystemLimit);
                }
                let _ = safe_read_slice(body, &mut pos, len)?;
            }
            TAG_BIT_BINARY_EXT => {
                let len = usize::try_from(safe_read_u32_be(body, &mut pos)?)
                    .map_err(|_| CoreEtfErr::SystemLimit)?;
                if len > eff_max_bytes {
                    return Err(CoreEtfErr::SystemLimit);
                }
                if len == 0 {
                    let _ = safe_read_u8(body, &mut pos)?;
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
                check_safe_node(body, &mut pos, atoms, local)?;
                let rem_len = if tag == TAG_NEW_PID_EXT { 12 } else { 9 };
                let _ = safe_read_slice(body, &mut pos, rem_len)?;
            }
            TAG_V4_PORT_EXT | TAG_NEW_PORT_EXT | TAG_PORT_EXT => {
                check_safe_node(body, &mut pos, atoms, local)?;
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
                check_safe_node(body, &mut pos, atoms, local)?;
                let cr_len = if tag == TAG_NEWER_REFERENCE_EXT { 4 } else { 1 };
                let _ = safe_read_slice(body, &mut pos, cr_len + id_count * 4)?;
            }
            TAG_REFERENCE_EXT => {
                check_safe_node(body, &mut pos, atoms, local)?;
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
                    if pos > eff_max_bytes {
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
            TAG_LOCAL_EXT if local => {
                local_ext_depth += 1;
                if local_ext_depth > MAX_LOCAL_EXT_NESTING {
                    return Err(CoreEtfErr::BadArg);
                }
                let expected = safe_read_u32_be(body, &mut pos)?;
                last_local_ext = Some((pos, expected));
                pending_terms = pending_terms
                    .checked_add(1)
                    .ok_or(CoreEtfErr::SystemLimit)?;
                if pending_terms > max_pending {
                    return Err(CoreEtfErr::SystemLimit);
                }
            }
            _ => return Err(CoreEtfErr::BadArg),
        }
        if pos > eff_max_bytes {
            return Err(CoreEtfErr::SystemLimit);
        }
    }
    Ok((pos, last_local_ext))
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
fn is_boxed_like(w: RawWord) -> bool {
    w.tag() == TAG_BOXED || matches!(w.as_overflow_ref(), Some((TAG_BOXED, _)))
}

fn encode_atom_core_id(
    atom_id: u32,
    atoms: &AtomTable,
    minor_version: CoreMinorVersion,
    out: &mut Vec<u8>,
) -> Result<(), CoreEtfErr> {
    let text = atoms
        .resolve(atom_id)
        .ok_or(CoreEtfErr::UnknownAtom(atom_id))?;
    encode_atom_core_str(&text, minor_version, out)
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
    if minor_version != CoreMinorVersion::V2 {
        let start = out.len();
        out.push(TAG_ATOM_EXT);
        out.extend_from_slice(&[0u8, 0u8]);
        let mut latin1_ok = true;
        for c in s.chars() {
            if (c as u32) > 0xFF {
                latin1_ok = false;
                break;
            }
            out.push(c as u8);
        }
        if latin1_ok {
            if let Some(len_slot) = out.get_mut(start + 1..start + 3) {
                len_slot.copy_from_slice(&(char_count as u16).to_be_bytes());
            }
            return Ok(());
        }
        out.truncate(start);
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
        if is_neg && mag <= (i32::MIN as i64).unsigned_abs() {
            let signed = if mag == (i32::MIN as i64).unsigned_abs() {
                i64::from(i32::MIN)
            } else {
                -(mag as i64)
            };
            encode_small_i64_v1(signed, out);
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

fn unpack_heap_bin_v1(tail: &[RawWord], byte_len: usize) -> Option<Vec<u8>> {
    let data_words = byte_len.div_ceil(8);
    let words = tail.get(1..1 + data_words)?;
    let mut out = Vec::with_capacity(byte_len);
    let mut rem = byte_len;
    for w in words {
        let take = rem.min(8);
        let le = w.0.to_le_bytes();
        if let Some(s) = le.get(..take) {
            out.extend_from_slice(s);
        }
        rem -= take;
    }
    Some(out)
}

fn read_exact_16_bytes(src: &impl RawWordSource, w: RawWord) -> Result<[u8; 16], CoreEtfErr> {
    let tail = src.read_tail(w, TAG_BOXED).ok_or(CoreEtfErr::BadArg)?;
    let hdr = tail.first().ok_or(CoreEtfErr::BadArg)?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            if RawWord::header_payload(hdr) != 16 {
                return Err(CoreEtfErr::BadArg);
            }
            let bytes = unpack_heap_bin_v1(tail, 16).ok_or(CoreEtfErr::BadArg)?;
            bytes.try_into().map_err(|_| CoreEtfErr::BadArg)
        }
        HDR_REFC_BIN => {
            if RawWord::header_payload(hdr) != 16 {
                return Err(CoreEtfErr::BadArg);
            }
            let bin_id = tail.get(1).ok_or(CoreEtfErr::BadArg)?.0 as u32;
            let slice = src.read_bin_slice(bin_id, 16).ok_or(CoreEtfErr::BadArg)?;
            slice.try_into().map_err(|_| CoreEtfErr::BadArg)
        }
        HDR_SUB_BIN => {
            let mut tmp = Vec::with_capacity(21);
            encode_bitstring_v1(src, w, &mut tmp)?;
            if tmp.first() != Some(&TAG_BINARY_EXT) || tmp.len() != 21 {
                return Err(CoreEtfErr::BadArg);
            }
            tmp.get(5..21)
                .ok_or(CoreEtfErr::BadArg)?
                .try_into()
                .map_err(|_| CoreEtfErr::BadArg)
        }
        _ => Err(CoreEtfErr::BadArg),
    }
}

fn encode_bitstring_v1(
    src: &impl RawWordSource,
    w: RawWord,
    out: &mut Vec<u8>,
) -> Result<(), CoreEtfErr> {
    let tail = src.read_tail(w, TAG_BOXED).ok_or(CoreEtfErr::BadArg)?;
    let hdr = tail.first().ok_or(CoreEtfErr::BadArg)?.0;
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let byte_len = RawWord::header_payload(hdr);
            let data_words = byte_len.div_ceil(8);
            let words = tail.get(1..1 + data_words).ok_or(CoreEtfErr::BadArg)?;
            let len32 = u32::try_from(byte_len).map_err(|_| CoreEtfErr::SystemLimit)?;
            out.push(TAG_BINARY_EXT);
            out.extend_from_slice(&len32.to_be_bytes());
            let mut rem = byte_len;
            for w in words {
                let take = rem.min(8);
                let le = w.0.to_le_bytes();
                if let Some(s) = le.get(..take) {
                    out.extend_from_slice(s);
                }
                rem -= take;
            }
            Ok(())
        }
        HDR_REFC_BIN => {
            let byte_len = RawWord::header_payload(hdr);
            let bin_id = tail.get(1).ok_or(CoreEtfErr::BadArg)?.0 as u32;
            let slice = src
                .read_bin_slice(bin_id, byte_len)
                .ok_or(CoreEtfErr::BadArg)?;
            let len32 = u32::try_from(byte_len).map_err(|_| CoreEtfErr::SystemLimit)?;
            out.push(TAG_BINARY_EXT);
            out.extend_from_slice(&len32.to_be_bytes());
            out.extend_from_slice(slice);
            Ok(())
        }
        HDR_SUB_BIN => {
            let sub = tail.first_chunk::<4>().ok_or(CoreEtfErr::BadArg)?;
            let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
            let orig = sub[1];
            let byte_off = sub[2].0 as usize;
            let byte_len = sub[3].0 as usize;
            let orig_tail = src.read_tail(orig, TAG_BOXED).ok_or(CoreEtfErr::BadArg)?;
            let orig_hdr = orig_tail.first().ok_or(CoreEtfErr::BadArg)?.0;
            let owned_orig: Vec<u8>;
            let orig_slice: &[u8] = match orig_hdr & HDR_SUBTAG_MASK {
                HDR_HEAP_BIN => {
                    let total = RawWord::header_payload(orig_hdr);
                    owned_orig = unpack_heap_bin_v1(orig_tail, total).ok_or(CoreEtfErr::BadArg)?;
                    &owned_orig
                }
                HDR_REFC_BIN => {
                    let total = RawWord::header_payload(orig_hdr);
                    let bin_id = orig_tail.get(1).ok_or(CoreEtfErr::BadArg)?.0 as u32;
                    src.read_bin_slice(bin_id, total)
                        .ok_or(CoreEtfErr::BadArg)?
                }
                _ => return Err(CoreEtfErr::BadArg),
            };
            let total_bits = byte_len
                .checked_mul(8)
                .and_then(|b| b.checked_add(usize::from(bit_len_rem)))
                .ok_or(CoreEtfErr::SystemLimit)?;
            if bit_off_rem == 0 && bit_len_rem == 0 {
                let end = byte_off
                    .checked_add(byte_len)
                    .ok_or(CoreEtfErr::SystemLimit)?;
                let sub_slice = orig_slice.get(byte_off..end).ok_or(CoreEtfErr::BadArg)?;
                let len32 = u32::try_from(byte_len).map_err(|_| CoreEtfErr::SystemLimit)?;
                out.push(TAG_BINARY_EXT);
                out.extend_from_slice(&len32.to_be_bytes());
                out.extend_from_slice(sub_slice);
                return Ok(());
            }
            let out_bytes = total_bits.div_ceil(8);
            let mut packed = Vec::with_capacity(out_bytes);
            if bit_off_rem == 0 {
                let end = byte_off
                    .checked_add(out_bytes)
                    .ok_or(CoreEtfErr::SystemLimit)?;
                let src_sub = orig_slice.get(byte_off..end).ok_or(CoreEtfErr::BadArg)?;
                packed.extend_from_slice(src_sub);
            } else {
                for i in 0..out_bytes {
                    let idx0 = byte_off + i;
                    let b0 = orig_slice.get(idx0).copied().unwrap_or(0);
                    let b1 = orig_slice.get(idx0 + 1).copied().unwrap_or(0);
                    packed.push((b0 << bit_off_rem) | (b1 >> (8 - bit_off_rem)));
                }
            }
            if total_bits.is_multiple_of(8) {
                let len32 = u32::try_from(out_bytes).map_err(|_| CoreEtfErr::SystemLimit)?;
                out.push(TAG_BINARY_EXT);
                out.extend_from_slice(&len32.to_be_bytes());
                out.extend_from_slice(&packed);
            } else {
                let tail_bits = (total_bits % 8) as u8;
                if let Some(last) = packed.last_mut() {
                    *last &= 0xFFu8 << (8 - tail_bits);
                }
                let len32 = u32::try_from(out_bytes).map_err(|_| CoreEtfErr::SystemLimit)?;
                out.push(TAG_BIT_BINARY_EXT);
                out.extend_from_slice(&len32.to_be_bytes());
                out.push(tail_bits);
                out.extend_from_slice(&packed);
            }
            Ok(())
        }
        _ => Err(CoreEtfErr::BadArg),
    }
}

fn write_string_ext_if_byte_list(
    src: &impl RawWordSource,
    head_cons: RawWord,
    out: &mut Vec<u8>,
) -> bool {
    let mut cur = head_cons;
    let mut stack_buf = [0u8; 256];
    let mut stack_len = 0usize;
    let mut heap_buf: Option<Vec<u8>> = None;

    while is_cons_like(cur) {
        let Some(pair) = src.read_tail(cur, TAG_CONS).and_then(|s| s.get(..2)) else {
            return false;
        };
        let Some(ch) = pair[0].as_small() else {
            return false;
        };
        if !(0..=255).contains(&ch) {
            return false;
        }
        if let Some(buf) = &mut heap_buf {
            if buf.len() >= u16::MAX as usize {
                return false;
            }
            buf.push(ch as u8);
        } else if stack_len < stack_buf.len() {
            stack_buf[stack_len] = ch as u8;
            stack_len += 1;
        } else {
            let mut v = Vec::with_capacity(512);
            v.extend_from_slice(&stack_buf);
            v.push(ch as u8);
            heap_buf = Some(v);
        }
        cur = pair[1];
    }
    if cur.0 != NIL_RAW {
        return false;
    }
    let slice: &[u8] = match &heap_buf {
        Some(v) => v.as_slice(),
        None => &stack_buf[..stack_len],
    };
    if slice.is_empty() {
        return false;
    }
    out.push(TAG_STRING_EXT);
    out.extend_from_slice(&(slice.len() as u16).to_be_bytes());
    out.extend_from_slice(slice);
    true
}

fn count_cons_len_v1(src: &impl RawWordSource, head_cons: RawWord) -> Result<u32, CoreEtfErr> {
    let mut cur = head_cons;
    let mut count = 0u32;
    while is_cons_like(cur) {
        let pair = src
            .read_tail(cur, TAG_CONS)
            .and_then(|s| s.get(..2))
            .ok_or(CoreEtfErr::BadArg)?;
        count = count.checked_add(1).ok_or(CoreEtfErr::SystemLimit)?;
        cur = pair[1];
    }
    Ok(count)
}

/// Allocates a UTF-8 byte slice as a `HeapBin` or `RefcBin` inside `DetachedEtfSlab`.
pub fn alloc_detached_binary(slab: &mut DetachedEtfSlab, bytes: &[u8]) -> RawWord {
    if bytes.len() <= 64 {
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

    #[test]
    fn term_extent_rejects_oversized_input_early_in_loop() {
        // Large tuple whose element #500 would be an invalid tag (255), far past `max_bytes = 32`.
        // An in-loop `pos > eff_max_bytes` check stops at ~32 bytes with `SystemLimit` instead of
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
            term_extent(&body, None, 32, 1024, false),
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

        // Nested `TAG_LOCAL_EXT` inside `term_extent` with `local == true` succeeds,
        // while `local == false` rejects it.
        let nested_in_tuple = [
            TAG_SMALL_TUPLE_EXT,
            1,
            TAG_LOCAL_EXT,
            1,
            2,
            3,
            4,
            TAG_SMALL_INTEGER_EXT,
            42,
        ];
        assert_eq!(
            term_extent(&nested_in_tuple, None, 1024, 1024, true),
            Ok(nested_in_tuple.len())
        );
        assert_eq!(
            term_extent(&nested_in_tuple, None, 1024, 1024, false),
            Err(CoreEtfErr::BadArg)
        );

        // Chained `TAG_LOCAL_EXT` (`<<131, 121, H:32, 121, H:32, 97, 42>>`) decodes with exact `[used]`.
        let seed = 0x1234_5678;
        let payload = [TAG_SMALL_INTEGER_EXT, 42];
        let mut h = SelectedBlockHash::new(seed, payload.len());
        h.push(&payload);
        let hash_bytes = h.finish().unwrap().to_be_bytes();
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
            term_extent(&deep, None, 4096, 4096, true),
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
                    decode_prepared_to_heap(&overflow_prepared, heap, ctx, true, None, None).err(),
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
}
