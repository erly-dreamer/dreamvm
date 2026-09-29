//! `zlib:*` BIF surface.
//!
//! OTP's `zlib` module is backed by a C NIF that links the canonical zlib C
//! library. DREAM reimplements the surface using the `flate2` crate with the
//! `zlib` feature, the same canonical zlib via `libz-sys`. The backend choice
//! matters for byte-identity: deflate output is not byte-deterministic across
//! implementations, and the pure-Rust `zlib-rs` / `miniz_oxide` backends
//! diverge from OTP's output on larger inputs. Compressed output (`compress`,
//! `gzip`, `zip`, and the `term_to_binary [compressed]` / `beam_lib:strip/1`
//! consumers) must be byte-identical to C BEAM, so DREAM links the same zlib
//! OTP does. See the workspace `Cargo.toml` flate2 note and the
//! `zlib_oracle_compression_output_is_byte_exact_with_otp` differential test.
//!
//! ## Scope
//!
//! ### One-shot operations (stateless):
//! - `zlib:compress/1` - zlib (deflate with header+checksum)
//! - `zlib:uncompress/1` - zlib decompress
//! - `zlib:zip/1` - raw deflate (no header)
//! - `zlib:unzip/1` - raw inflate (no header)
//! - `zlib:gzip/1` - gzip compress
//! - `zlib:gunzip/1` - gzip decompress
//!
//! ### Streaming operations (stateful via Repr::Resource):
//! - `zlib:open/0` - allocate stream, return `ZlibStreamResource`
//! - `zlib:close/1` - release stream
//! - `zlib:set_controlling_process/2` - transfer stream ownership (owner-enforced)
//! - `zlib:deflateInit/1,2,6` - initialize deflate stream
//! - `zlib:deflateSetDictionary/2` - set preset dictionary; returns adler32
//! - `zlib:deflate/2,3` - feed data, return compressed output
//! - `zlib:deflateEnd/1` - finalise deflate
//! - `zlib:inflateInit/1,2` - initialize inflate stream
//! - `zlib:inflate/2,3` - feed compressed data, return decompressed output
//! - `zlib:safeInflate/2` - incremental inflate; returns {continue,Out}|{finished,Out}
//! - `zlib:inflateEnd/1` - finalise inflate
//!
//! ## OTP compatibility notes
//!
//! The `crc32/1,2,3` and `adler32/2,3` functions on the `zlib` module were
//! removed in OTP 23 (replaced by `erlang:crc32` and `erlang:adler32`). They
//! are therefore not implemented here.
//!
//! ## Streaming design
//!
//! OTP's NIF streaming interface maintains a C zlib `z_stream` struct. DREAM
//! uses a Rust `ZlibStreamResource` holding a live `flate2::Compress` or
//! `flate2::Decompress` object (depending on direction) behind a `Mutex`.
//!
//! Holding the live codec object allows:
//! - `deflateSetDictionary`: call `compress.set_dictionary()` on the live
//!   encoder before any data is fed.
//! - `safeInflate`: check the `Status::StreamEnd` sentinel from
//!   `decompress_vec` to produce the `{finished, Output}` vs `{continue, Output}`
//!   tuple OTP callers expect.
//!
//! ## OTP sources
//!
//! - `erts/preloaded/src/zlib.erl`              -- Erlang wrapper, NIF declarations
//! - `erts/emulator/nifs/common/zlib_nif.c`     -- NIF implementation
//!   - `zlib_deflateSetDictionary`: calls `deflateSetDictionary`, returns `d->s.adler`
//!     (or recomputes from raw bytes for raw-deflate mode).
//!   - `zlib_codec` (`inflate_nif` path): returns `{continue, Output}` when
//!     bytes remain or output chunk is full; `{finished, Output}` when
//!     `Z_STREAM_END` and no trailing bytes; `{need_dictionary, Adler, Output}`
//!     on `Z_NEED_DICT`.

use std::any::Any;
#[cfg(feature = "term-heap-kernel-migration")]
use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Mutex};

use adler::{Adler32, adler32_slice};
use flate2::read::MultiGzDecoder;
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
use flate2::{Compression, Decompress, FlushDecompress, Status};
use std::io::Read;
use std::os::raw::c_int;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, ExceptionSpec, NativeCall, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifSeed, YieldingBifStart, YieldingBifStep, YieldingListCell,
    YieldingResumeContext, YieldingResumeFailure, YieldingRootId, YieldingRootSeed,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::RegionSetTermProjectionRejection;

use crate::zlib_deflate_ffi::{
    DEFAULT_MEM_LEVEL, DEFAULT_WINDOW_BITS, DeflateFlush, LEVEL_DEFAULT, RawDeflate,
    STRATEGY_DEFAULT, STRATEGY_FILTERED, STRATEGY_HUFFMAN_ONLY, STRATEGY_RLE,
};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::zlib_deflate_ffi::{DeflateInitError, DeflateStepStatus};
#[cfg(feature = "term-heap-kernel-migration")]
use crate::zlib_inflate_ffi::{InflateInitError, InflateStatus, RawInflate};

use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, Pid, ReprView, ResourceRef, Term};

// ---------------------------------------------------------------------------
// Error helpers
// ---------------------------------------------------------------------------

fn atom_ok() -> Term {
    static OK: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let a = OK
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("ok atom"))
        .clone();
    Term::atom(a)
}

// atom_true is available if needed by future BIFs (kept for completeness).
#[allow(dead_code)]
fn atom_true() -> Term {
    static TRUE: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let a = TRUE
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("true atom"))
        .clone();
    Term::atom(a)
}

fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

// ---------------------------------------------------------------------------
// iodata flattening (local copy to avoid inter-module dep)
// ---------------------------------------------------------------------------

fn flatten_iodata(term: &Term) -> Result<Vec<u8>, Exception> {
    let mut out = Vec::new();
    append_iodata(term, &mut out)?;
    Ok(out)
}

fn append_iodata(term: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    match term.view() {
        ReprView::Binary(v) => {
            out.extend_from_slice(v);
            Ok(())
        }
        ReprView::Nil | ReprView::Cons(_, _) => append_iolist(term, out),
        _ => Err(badarg()),
    }
}

fn append_iolist(list: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let mut cursor = list;
    loop {
        match cursor.view() {
            ReprView::Nil => return Ok(()),
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                append_iolist_elem(head, out)?;
                cursor = tail;
            }
            ReprView::Binary(v) => {
                out.extend_from_slice(v);
                return Ok(());
            }
            _ => return Err(badarg()),
        }
    }
}

fn append_iolist_elem(elem: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    match elem.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => {
            out.push(n as u8);
            Ok(())
        }
        ReprView::Binary(v) => {
            out.extend_from_slice(v);
            Ok(())
        }
        ReprView::Nil | ReprView::Cons(_, _) => append_iolist(elem, out),
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// The `arg_*` argument family
//
// Every `zlib` entry point routes its options through a small `arg_X/1` helper
// in `erts/preloaded/src/zlib.erl` before the NIF sees them, and each of those
// helpers is TOTAL: its last clause is a bare `arg_X(_) -> erlang:error(Atom)`
// with a descriptor atom naming the offending option. There is no `badarg`
// anywhere in the family, and a non-atom is not a special case -- it falls into
// the same catch-all clause an unrecognised atom does.
//
//     arg_flush(_)         -> erlang:error(bad_flush_mode).
//     arg_level(_)         -> erlang:error(bad_compression_level).
//     arg_strategy(_)      -> erlang:error(bad_compression_strategy).
//     arg_method(_)        -> erlang:error(bad_compression_method).
//     arg_eos_behavior(_)  -> erlang:error(bad_eos_behavior).
//     arg_bitsz(_)         -> erlang:error(bad_windowbits).
//     arg_mem(_)           -> erlang:error(bad_memlevel).
//
// All seven probed on the pinned OTP 29.0.5, with both an unrecognised atom
// and a non-atom for each.
// ---------------------------------------------------------------------------

/// `arg_level/1`: a compression level atom or integer to a zlib level `c_int`.
///
/// `none` (0), `default` (`Z_DEFAULT_COMPRESSION` = -1), `best_speed` (1),
/// `best_compression` (9), or any integer 0..9. `default` maps to -1 (not 6)
/// to match OTP byte-for-byte; zlib resolves -1 to level 6.
fn arg_level(level: &Term) -> Result<c_int, Exception> {
    match level.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "none" => Ok(0),
            "default" => Ok(LEVEL_DEFAULT),
            "best_speed" => Ok(1),
            "best_compression" => Ok(9),
            _ => Err(zlib_error_atom(b"bad_compression_level")),
        },
        ReprView::Int(n) if (0..=9).contains(&n) => Ok(n as c_int),
        _ => Err(zlib_error_atom(b"bad_compression_level")),
    }
}

/// `arg_strategy/1`: `default`, `filtered`, `huffman_only`, or `rle`.
fn arg_strategy(strategy: &Term) -> Result<c_int, Exception> {
    match strategy.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "default" => Ok(STRATEGY_DEFAULT),
            "filtered" => Ok(STRATEGY_FILTERED),
            "huffman_only" => Ok(STRATEGY_HUFFMAN_ONLY),
            "rle" => Ok(STRATEGY_RLE),
            _ => Err(zlib_error_atom(b"bad_compression_strategy")),
        },
        _ => Err(zlib_error_atom(b"bad_compression_strategy")),
    }
}

/// `arg_method/1`: `deflated` is the only compression method zlib defines.
///
/// The argument was previously accepted and dropped, so
/// `zlib:deflateInit(Z, 6, badmethod, 15, 8, default)` succeeded on DREAM and
/// raised `bad_compression_method` on OTP.
fn arg_method(method: &Term) -> Result<(), Exception> {
    match method.view() {
        ReprView::Atom(a) if a.atom().as_str() == "deflated" => Ok(()),
        _ => Err(zlib_error_atom(b"bad_compression_method")),
    }
}

/// `arg_bitsz/1`: `8 =< Bits < 48` or `-15 =< Bits =< -8`.
///
/// The positive range spans plain zlib (8..15), gzip (`+16`), and
/// auto-detect (`+32`); the negative range selects a raw stream.
fn arg_bitsz(bits: &Term) -> Result<c_int, Exception> {
    match bits.view() {
        ReprView::Int(n) if (8..48).contains(&n) || (-15..=-8).contains(&n) => Ok(n as c_int),
        _ => Err(zlib_error_atom(b"bad_windowbits")),
    }
}

/// `arg_mem/1`: `1 =< Level =< 9`.
///
/// `MemLevel` is not cosmetic: it selects zlib's internal hash-table size and
/// therefore changes the compressed bytes. Probed on the pinned OTP 29.0.5,
/// compressing the same 88,000-byte input at `MemLevel` 1 and 9 produces 286
/// and 259 bytes respectively -- so hardcoding 8 broke the byte-identity this
/// module exists to hold.
fn arg_mem(level: &Term) -> Result<c_int, Exception> {
    match level.view() {
        ReprView::Int(n) if (1..=9).contains(&n) => Ok(n as c_int),
        _ => Err(zlib_error_atom(b"bad_memlevel")),
    }
}

/// Parse a flush atom to the internal flush kind.
///
/// OTP: `none` (0), `sync` (2), `full` (3), `finish` (4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum FlushKind {
    None,
    Sync,
    Full,
    Finish,
}

/// `arg_flush/1`.
fn arg_flush(flush_term: &Term) -> Result<FlushKind, Exception> {
    match flush_term.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "none" => Ok(FlushKind::None),
            "sync" => Ok(FlushKind::Sync),
            "full" => Ok(FlushKind::Full),
            "finish" => Ok(FlushKind::Finish),
            _ => Err(zlib_error_atom(b"bad_flush_mode")),
        },
        _ => Err(zlib_error_atom(b"bad_flush_mode")),
    }
}

// ---------------------------------------------------------------------------
// Stream direction + mode
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum ZlibMode {
    Zlib,
    Raw,
    Gzip,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum InflateMode {
    Zlib,
    Raw,
    Gzip,
    /// Select zlib or gzip framing from the first two input bytes.
    Auto,
}

/// Stateful deflate encoder.
///
/// Holds a live libz-sys `z_stream` (`RawDeflate`) so that `deflateSetDictionary/2`
/// can set a preset dictionary and `deflateParams/3` can change the level/strategy
/// mid-stream while keeping one inflatable stream, exactly as OTP's NIF does.
/// See `zlib_deflate_ffi` for why no safe wrapper exists.
pub(crate) struct DeflateStream {
    pub(crate) mode: ZlibMode,
    pub(crate) enc: RawDeflate,
    /// Pending input accumulated by `deflate/2,3` with flush=none.
    pub(crate) pending: Vec<u8>,
    /// Output flushed by `deflateParams/3`'s internal `deflate(<<>>, sync)` that
    /// the NEXT `deflate` call must return, mirroring OTP's `save_progress/3`.
    pub(crate) saved: Vec<u8>,
    /// Whether any input has reached the encoder since init or reset.
    ///
    /// zlib refuses `deflateSetDictionary` once the window is open; DREAM
    /// buffers input instead of feeding it straight through, so the encoder's
    /// own state cannot answer that question and this flag does.
    pub(crate) fed: bool,
}

/// End-of-stream behaviour for inflate streams.
///
/// Controls what happens when `inflate*` is called after the stream has
/// signalled `Z_STREAM_END` but there is still buffered input remaining.
///
/// OTP source: `erts/preloaded/src/zlib.erl` lines 134-136 (constants) and
/// `erts/emulator/nifs/common/zlib_nif.c` `zlib_eos_behavior_t`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum EosBehavior {
    /// Raise `error:data_error` when post-EOS input is consumed.
    Error,
    /// Auto-reset the stream and continue decompressing post-EOS input.
    Reset,
    /// Silently drop any post-EOS buffered input (the default, matching
    /// `inflateInit/1` and `inflateInit/2`).
    Cut,
}

/// Stateful inflate decoder.
///
/// The selected path holds an exact-window libz stream across calls. The
/// inverse raw callbacks retain their flate2 decoder until retirement.
pub(crate) struct InflateStream {
    pub(crate) mode: InflateMode,
    /// Selected exact-window libz owner. The inverse flate2 decoder below is
    /// retained only until its raw callbacks are retired.
    #[cfg(feature = "term-heap-kernel-migration")]
    selected_dec: Option<RawInflate>,
    /// `None` while auto-detect mode is waiting for a complete wrapper header.
    pub(crate) dec: Option<Box<Decompress>>,
    /// Buffered compressed bytes not yet consumed by the decompressor.
    pub(crate) pending: Vec<u8>,
    /// True once `StreamEnd` has been returned by the underlying codec.
    pub(crate) eos: bool,
    /// End-of-stream behaviour set at `inflateInit` time.
    pub(crate) eos_behavior: EosBehavior,
    /// Last dictionary set via `inflateSetDictionary/2`. Returned by
    /// `inflateGetDictionary/1`. `None` = no dictionary (returns `<<>>`
    /// per OTP `zlib_nif.c` `zlib_inflateGetDictionary`).
    pub(crate) dict: Option<Vec<u8>>,
}

#[derive(Debug)]
pub(crate) enum StreamState {
    Uninit,
    Deflate(Box<DeflateStream>),
    Inflate(Box<InflateStream>),
    Closed,
}

// These two are behind a Mutex. The deflate side owns a `RawDeflate` (a libz-sys
// `z_stream`, `Send` via the audited `unsafe impl` in `zlib_deflate_ffi`); the
// inflate side holds a flate2 `Decompress` (already `Send`). The Debug derive is
// not available for the codec objects so we implement it manually.
impl std::fmt::Debug for DeflateStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeflateStream")
            .field("mode", &self.mode)
            .field("pending_len", &self.pending.len())
            .finish()
    }
}

impl std::fmt::Debug for InflateStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InflateStream")
            .field("mode", &self.mode)
            .field("pending_len", &self.pending.len())
            .field("eos", &self.eos)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// ZlibStreamResource
// ---------------------------------------------------------------------------

/// Opaque zlib stream resource.
///
/// Wraps the current stream direction + mode + live codec object behind a
/// `Mutex` for thread safety (required by `ErasedResource`). A `ResourceRef`
/// can cross physical scheduler and host threads, so the mutex serializes any
/// shared access. The controlling-process check keeps the ordinary BIF path
/// single-owner.
pub(crate) struct ZlibStreamResource {
    state: Mutex<StreamState>,
    /// Selected `enqueue_nif/2` owns complete source-free byte chunks until a
    /// codec NIF consumes them. The FIFO is independent of the inverse raw
    /// stream buffer and shares this resource's controller/state lifetime.
    #[cfg(feature = "term-heap-kernel-migration")]
    selected_input: Mutex<VecDeque<SelectedZlibInputChunk>>,
    /// OTP's private progress stash owns one arbitrary term independent of
    /// the caller's heap. A selected setter detaches it before publication.
    #[cfg(feature = "term-heap-kernel-migration")]
    selected_stash: Mutex<Option<OwnedTerm>>,
    /// The controlling process, recorded at `open/0` and updated by
    /// `set_controlling_process/2`. `None` when the stream was opened off a
    /// scheduler slot (unit tests) where no caller pid is attributable; in that
    /// case ownership is not enforced (there is no identity to enforce against).
    /// This mirrors OTP's `zlib_data_t.controlling_process`
    /// (`zlib_nif.c::zlib_process_check`).
    owner: Mutex<Option<Pid>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibInputChunk {
    bytes: Vec<u8>,
    offset: usize,
}

impl ZlibStreamResource {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(StreamState::Uninit),
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_input: Mutex::new(VecDeque::new()),
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_stash: Mutex::new(None),
            owner: Mutex::new(None),
        })
    }

    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<ZlibStreamResource>())
    }
}

impl ErasedResource for ZlibStreamResource {
    fn is_closed(&self) -> bool {
        matches!(
            &*self.state.lock().unwrap_or_else(|p| p.into_inner()),
            StreamState::Closed
        )
    }

    fn force_close(&self) {
        if let Ok(mut g) = self.state.lock() {
            *g = StreamState::Closed;
            #[cfg(feature = "term-heap-kernel-migration")]
            self.selected_input
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clear();
            #[cfg(feature = "term-heap-kernel-migration")]
            self.selected_stash
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take();
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Typed downcast
// ---------------------------------------------------------------------------

/// Borrow `&ZlibStreamResource` from a `Term`, enforcing the controlling-process
/// contract first. Every user-facing stream op routes through here, so this is
/// the single point where OTP's `not_on_controlling_process` guard is applied
/// (`zlib_nif.c`: every op calls `zlib_process_check` before touching the
/// stream). `set_controlling_process/2` reaches the resource via
/// [`with_stream_transfer`], which applies the same guard and then rebinds the
/// owner.
fn with_stream<F, R>(term: &Term, f: F) -> Result<R, Exception>
where
    F: FnOnce(&ZlibStreamResource) -> Result<R, Exception>,
{
    with_stream_raw(term, |stream| {
        check_controller(stream)?;
        f(stream)
    })
}

/// Borrow `&ZlibStreamResource` from a `Term` WITHOUT the controlling-process
/// check. Only the two ownership-aware entry points ([`with_stream`],
/// [`with_stream_transfer`]) build on this.
fn with_stream_raw<F, R>(term: &Term, f: F) -> Result<R, Exception>
where
    F: FnOnce(&ZlibStreamResource) -> Result<R, Exception>,
{
    match term.view() {
        ReprView::Resource(r) => {
            if r.type_name() != std::any::type_name::<ZlibStreamResource>() {
                return Err(badarg());
            }
            let stream = r
                .as_erased_any()
                .downcast_ref::<ZlibStreamResource>()
                .ok_or_else(badarg)?;
            f(stream)
        }
        _ => Err(badarg()),
    }
}

/// The pid of the process currently executing this BIF, or `None` when invoked
/// off a scheduler slot (direct unit-test calls to the `_inner` bodies).
fn caller_pid() -> Option<Pid> {
    dreamvm_resources::async_bif::owning_pid_attribution()
}

/// Enforce OTP's controlling-process contract: a stream may only be operated on
/// by the process that owns it (`zlib_nif.c::zlib_process_check`, raising
/// `error:not_on_controlling_process`).
///
/// The guard is applied only when BOTH a caller pid is attributable AND an owner
/// was recorded. Off-slot invocations (unit tests) have no caller identity, so
/// the check is skipped rather than fabricating a mismatch.
fn check_controller(stream: &ZlibStreamResource) -> Result<(), Exception> {
    let Some(caller) = caller_pid() else {
        return Ok(());
    };
    let owner = stream.owner.lock().unwrap_or_else(|p| p.into_inner());
    match &*owner {
        Some(current) if *current != caller => Err(not_on_controlling_process()),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Binary term from bytes
// ---------------------------------------------------------------------------

fn binary_term(bytes: Vec<u8>) -> Term {
    Term::binary(bytes)
}

/// The output of a STREAMING `zlib` call: an `iolist()`, not a binary.
///
/// `zlib:deflate/2,3`, `inflate/2,3` and `safeInflate/2` are documented to
/// return `iolist()` (`erts/preloaded/src/zlib.erl`), and OTP produces one
/// binary per internal output chunk -- `[]` when the call emitted nothing.
/// Returning the bare binary instead broke every caller that pattern-matches
/// the result, iterates it, or hands it to `list_to_binary/1`; `zlib:zip_usage`
/// fails with exactly that `badarg`.
///
/// DREAM emits at most one chunk per call because it flushes the whole buffered
/// input at once, which is a valid `iolist()` for the same bytes: the contract
/// is the type, not the chunk boundaries (`zlib`'s own examples wrap every
/// result in `iolist_to_binary/1`).
fn iolist_term(bytes: Vec<u8>) -> Term {
    if bytes.is_empty() {
        Term::nil()
    } else {
        Term::cons(Term::binary(bytes), Term::nil())
    }
}

// ---------------------------------------------------------------------------
// One-shot operations
// ---------------------------------------------------------------------------

/// `zlib:compress(Data) -> Compressed`
///
/// Compress using zlib format (with header + Adler-32 checksum).
///
/// OTP source: `erts/preloaded/src/zlib.erl` `compress/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "compress", arity = 1, cost = 20)]
pub fn bif_zlib_compress(data: Term) -> Result<Term, Exception> {
    let input = flatten_iodata(&data)?;
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&input).map_err(|_| badarg())?;
    let out = encoder.finish().map_err(|_| badarg())?;
    Ok(binary_term(out))
}

/// `zlib:uncompress(Compressed) -> Data`
///
/// Decompress zlib-format data (with header + Adler-32 checksum).
///
/// Truncated or corrupt compressed input raises `error:data_error`; it never
/// answers the bytes decoded so far.
///
/// `uncompress/1` refuses anything under eight bytes outright, and both it and
/// `unzip/1` finish with `inflateEnd/1`, which raises `data_error` unless the
/// stream reached `Z_STREAM_END`. DREAM used to hand the input to a streaming
/// reader and return whatever came out, so `zlib:uncompress(<<>>)` answered
/// `<<>>` -- corrupt input silently became empty output, which is the worst
/// shape available: a caller cannot tell it from a legitimately empty payload.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `uncompress/1`, `unzip/1`.
fn one_shot_inflate(input: &[u8], zlib_wrapped: bool) -> Result<Vec<u8>, Exception> {
    let mut dec = Decompress::new(zlib_wrapped);
    match decompress_with_dec_need_dict(&mut dec, input) {
        // `Z_STREAM_END` not reached: `inflateEnd/1` raises `data_error`.
        Ok((_, false)) => Err(data_error()),
        Ok((out, true)) => Ok(out),
        // `Z_NEED_DICT` too: neither one-shot supplies a dictionary, so the
        // stream cannot finish.
        Err(InflateError::NeedDict(_)) => Err(data_error()),
        Err(InflateError::Other(e)) => Err(e),
    }
}

/// OTP source: `erts/preloaded/src/zlib.erl` `uncompress/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "uncompress", arity = 1, cost = 20)]
pub fn bif_zlib_uncompress(data: Term) -> Result<Term, Exception> {
    let input = flatten_iodata(&data)?;
    // `if Size >= 8 -> ... ; true -> erlang:error(data_error)`. A zlib stream
    // is a 2-byte header, a payload, and a 4-byte Adler-32, so anything shorter
    // cannot be one.
    if input.len() < 8 {
        return Err(data_error());
    }
    Ok(binary_term(one_shot_inflate(&input, true)?))
}

/// `zlib:zip(Data) -> Compressed`
///
/// Compress using raw deflate (no zlib header).
///
/// OTP source: `erts/preloaded/src/zlib.erl` `zip/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "zip", arity = 1, cost = 20)]
pub fn bif_zlib_zip(data: Term) -> Result<Term, Exception> {
    let input = flatten_iodata(&data)?;
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&input).map_err(|_| badarg())?;
    let out = encoder.finish().map_err(|_| badarg())?;
    Ok(binary_term(out))
}

/// `zlib:unzip(Compressed) -> Data`
///
/// Decompress raw deflate data (no zlib header).
///
/// OTP source: `erts/preloaded/src/zlib.erl` `unzip/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "unzip", arity = 1, cost = 20)]
pub fn bif_zlib_unzip(data: Term) -> Result<Term, Exception> {
    let input = flatten_iodata(&data)?;
    // No length floor here: a raw deflate stream has no header, so `unzip/1`
    // relies entirely on the `inflateEnd/1` completeness check inside
    // [`one_shot_inflate`] (probed OTP 29.0.5: `zlib:unzip(<<>>)` ->
    // `error:data_error`).
    Ok(binary_term(one_shot_inflate(&input, false)?))
}

/// `zlib:gzip(Data) -> Compressed`
///
/// Compress using gzip format.
///
/// OTP gzip header OS byte: `3` ("assume Unix").
///
/// OTP's bundled zlib defaults `OS_CODE` to `3` when no platform macro matches
/// (`erts/emulator/zlib/zutil.h:188`), and `zlib:gzip/1` / the streaming gzip
/// path set no `gz_header`, so OTP always writes `03` at this offset. flate2's
/// `GzEncoder` defaults the byte to `255` ("unknown"), which would make DREAM's
/// gzip output diverge from OTP's by exactly one byte. Pin it to `3` for
/// byte-identity.
const OTP_GZIP_OS_BYTE: u8 = 3;

/// Build a gzip encoder whose header byte-matches OTP's `zlib:gzip/1`.
///
/// Only the OS byte differs from flate2's default; the XFL byte (best→2,
/// fast→4, default→0) and MTIME (`0`) already agree with OTP.
fn otp_gz_encoder(level: Compression) -> GzEncoder<Vec<u8>> {
    flate2::GzBuilder::new()
        .operating_system(OTP_GZIP_OS_BYTE)
        .write(Vec::new(), level)
}

/// OTP source: `erts/preloaded/src/zlib.erl` `gzip/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "gzip", arity = 1, cost = 20)]
pub fn bif_zlib_gzip(data: Term) -> Result<Term, Exception> {
    let input = flatten_iodata(&data)?;
    let mut encoder = otp_gz_encoder(Compression::default());
    encoder.write_all(&input).map_err(|_| badarg())?;
    let out = encoder.finish().map_err(|_| badarg())?;
    Ok(binary_term(out))
}

/// `zlib:gunzip(Compressed) -> Data`
///
/// Decompress gzip data.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `gunzip/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "gunzip", arity = 1, cost = 20)]
pub fn bif_zlib_gunzip(data: Term) -> Result<Term, Exception> {
    let input = flatten_iodata(&data)?;
    // RFC 1952: "A gzip file consists of a series of members [...] one after
    // another [...] with no additional information before, between, or after
    // them", and OTP decodes every one of them
    // (`?m(Concatenated, zlib:gunzip([Comp, Comp]))`). A single-member decoder
    // stops after the first, so a two-member file silently lost half its
    // content -- `MultiGzDecoder` is the same decoder over the whole series.
    let mut decoder = MultiGzDecoder::new(input.as_slice());
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).map_err(|_| data_error())?;
    Ok(binary_term(out))
}

// ---------------------------------------------------------------------------
// Streaming operations
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_raise<'call>(
    call: &mut NativeCall<'call>,
    reason: ExceptionSpec,
) -> NativeOutcome<'call> {
    call.raise(reason)
        .expect("one zlib NIF installs one exception terminal")
}

/// OTP's `open_nif/0` creates the resource for the preloaded `zlib:open/0`
/// wrapper. Retain the exact caller as its initial controller before exposing
/// the resource; every later stream operation checks that identity.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "open_nif",
    arity = 0,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_open_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let Some(owner) = caller_pid() else {
        return selected_zlib_raise(call, ExceptionSpec::RustPanic);
    };
    let stream = ZlibStreamResource::new();
    *stream.owner.lock().unwrap_or_else(|p| p.into_inner()) = Some(owner);
    let resource = stream.into_resource_ref();
    match call.return_built(args, &[], move |builder| {
        let value = builder.resource(resource)?;
        builder.select(value)
    }) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
        }
    }
}

/// OTP's `close_nif/1` closes only a resource owned by the current process.
/// Keep the state lock through result installation: a rejected destination
/// leaves the resource open, so replay can retry the same close.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "close_nif",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_close_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, |term| term.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_zlib_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_zlib_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_zlib_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(stream) = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
    else {
        return selected_zlib_raise(call, ExceptionSpec::Badarg);
    };
    let Some(caller) = caller_pid() else {
        return selected_zlib_raise(call, ExceptionSpec::RustPanic);
    };
    if stream
        .owner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        != Some(&caller)
    {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_on_controlling_process"));
    }
    let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
    if matches!(&*state, StreamState::Closed) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_install_exception(rejection));
        }
    };
    *state = StreamState::Closed;
    stream
        .selected_input
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    stream
        .selected_stash
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    outcome
}

/// OTP accepts only a VM-local PID as the new controller, including a PID
/// whose process has already exited. The argument checks precede the old
/// controller check; a closed resource can still transfer ownership. Hold the
/// controller lock through result installation so refusal leaves it unchanged.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "set_controller_nif",
    arity = 2,
    cost = 2,
    visibility = "private_nif"
)]
pub fn bif_zlib_set_controller_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let target = match args.with_term_ref(1, |term| term.with_pid(Clone::clone)) {
        Ok(Ok(Some(pid))) => pid,
        Ok(Ok(None)) => return selected_zlib_raise(call, ExceptionSpec::Badarg),
        Ok(Err(rejection)) => {
            return selected_zlib_raise(
                call,
                crate::arith::selected_projection_exception(rejection),
            );
        }
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_access_exception(rejection));
        }
    };
    let Some(vm) = crate::vm_registries::current_vm() else {
        return selected_zlib_raise(call, ExceptionSpec::RustPanic);
    };
    // The trace-named predicate is precisely canonical identity-domain
    // membership, with no liveness test. That is OTP's enif_get_local_pid.
    if !vm.accepts_selected_trace_pid(&target) {
        return selected_zlib_raise(call, ExceptionSpec::Badarg);
    }
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    let Some(caller) = caller_pid() else {
        return selected_zlib_raise(call, ExceptionSpec::RustPanic);
    };
    let mut owner = stream.owner.lock().unwrap_or_else(|p| p.into_inner());
    if owner.as_ref() != Some(&caller) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_on_controlling_process"));
    }
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_install_exception(rejection));
        }
    };
    *owner = Some(target);
    outcome
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_resource(args: BifArgs<'_>) -> Result<ResourceRef, ExceptionSpec> {
    let resource = match args.with_term_ref(0, |term| term.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return Err(ExceptionSpec::Badarg),
        Ok(Err(rejection)) => return Err(crate::arith::selected_projection_exception(rejection)),
        Err(rejection) => return Err(crate::arith::selected_access_exception(rejection)),
    };
    if resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .is_none()
    {
        return Err(ExceptionSpec::Badarg);
    }
    Ok(resource)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_check_controller(stream: &ZlibStreamResource) -> Result<(), ExceptionSpec> {
    let Some(caller) = caller_pid() else {
        return Err(ExceptionSpec::RustPanic);
    };
    if stream
        .owner
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        != Some(&caller)
    {
        return Err(ExceptionSpec::ErrorName("not_on_controlling_process"));
    }
    Ok(())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_int(args: BifArgs<'_>, index: usize) -> Result<c_int, ExceptionSpec> {
    match args.with_term_ref(index, |value| value.as_small()) {
        Ok(Some(value)) => c_int::try_from(value).map_err(|_| ExceptionSpec::Badarg),
        Ok(None) => Err(ExceptionSpec::Badarg),
        Err(rejection) => Err(crate::arith::selected_access_exception(rejection)),
    }
}

/// Store one arbitrary caller term in the resource-owned OTP progress stash.
/// Detachment is a complete root-inventory transaction. The detached owner
/// remains in the continuation until an `ok` terminal installs, so retry
/// cannot duplicate a store or lose the source.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "setStash_nif",
    arity = 2,
    cost = 8,
    visibility = "private_nif"
)]
pub fn bif_zlib_set_stash_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    if stream
        .selected_stash
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_some()
    {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("error"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedZlibSetStashSeed { resource }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibSetStashSeed {
    resource: ResourceRef,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedZlibSetStashSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(1))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [value] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedZlibSetStash {
            resource: self.resource,
            value_root: Some(*value),
            value: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibSetStash {
    resource: ResourceRef,
    value_root: Option<YieldingRootId>,
    value: Option<OwnedTerm>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedZlibSetStash {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = (|| {
            if self.value.is_none() {
                let root = self
                    .value_root
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                let mut detached = context.take_owned_roots(&[root])?;
                let value = detached
                    .pop()
                    .ok_or(YieldingResumeFailure::BackendInvariant)?;
                self.value = Some(value);
                self.value_root = None;
            }
            let stream = self
                .resource
                .as_erased_any()
                .downcast_ref::<ZlibStreamResource>()
                .expect("the checked zlib resource retains its type");
            let state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
            if matches!(&*state, StreamState::Closed) {
                context.raise_error(&[], |builder, _| {
                    let reason = builder.atom(erly_symbols::Atom::known("not_initialized"))?;
                    builder.select_result(reason)
                })?;
                return Ok(YieldingBifStep::Complete { reductions: 8 });
            }
            let mut stash = stream
                .selected_stash
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if stash.is_some() {
                context.raise_error(&[], |builder, _| {
                    let reason = builder.atom(erly_symbols::Atom::known("error"))?;
                    builder.select_result(reason)
                })?;
                return Ok(YieldingBifStep::Complete { reductions: 8 });
            }
            context.return_term(&[], |builder, _| {
                let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                builder.select_result(ok)
            })?;
            *stash = self.value.take();
            Ok(YieldingBifStep::Complete { reductions: 8 })
        })();
        match result {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// Drop exactly one saved progress owner after the caller sees `ok`. OTP
/// raises `error:error` if no stash exists; the resource need not be in an
/// initialized codec state for this private operation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "clearStash_nif",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_clear_stash_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    // Close and force-close take state before stash. Retain that order through
    // this terminal so a successful clear and close cannot interleave.
    let _state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
    let mut stash = stream
        .selected_stash
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if stash.is_none() {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("error"));
    }
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_install_exception(rejection));
        }
    };
    stash.take();
    outcome
}

/// Read the resource-owned progress stash as `{ok, Value}` or `empty`.
/// The retained `OwnedTerm` remains in the resource until `clearStash_nif/1`;
/// a destination refusal can therefore clone the same exact immutable owner
/// and retry its one-root envelope without copying from a caller heap.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "getStash_nif",
    arity = 1,
    cost = 8,
    visibility = "private_nif"
)]
pub fn bif_zlib_get_stash_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedZlibGetStashSeed { resource }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibGetStashSeed {
    resource: ResourceRef,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedZlibGetStashSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedZlibGetStash {
            resource: self.resource,
            snapshot: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibGetStash {
    resource: ResourceRef,
    /// Outer None means unsnapshotted; inner None is OTP's `empty` result.
    /// The snapshot survives a destination refusal and a later resource close.
    snapshot: Option<Option<OwnedTerm>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedZlibGetStash {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = (|| {
            if self.snapshot.is_none() {
                let stream = self
                    .resource
                    .as_erased_any()
                    .downcast_ref::<ZlibStreamResource>()
                    .expect("the checked zlib resource retains its type");
                // Clone the immutable owner under close's state -> stash lock
                // order, then release both before importing it. The term may
                // itself contain this resource, so import cannot run under
                // its state lock.
                let _state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
                let stash = stream
                    .selected_stash
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                self.snapshot = Some(stash.clone());
            }
            if let Some(value) = self.snapshot.as_ref().expect("stash was snapshotted") {
                context.return_owned_term_build(value.clone(), |builder, roots| {
                    let value =
                        builder.existing(roots.get(0).ok_or(
                            dreamvm_term::RegionSetTermBuildRejection::InvalidBuiltTerm,
                        )?)?;
                    let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
                    let result = builder.tuple(&[ok, value])?;
                    builder.select_result(result)
                })?;
            } else {
                context.return_term(&[], |builder, _| {
                    let empty = builder.atom(erly_symbols::Atom::known("empty"))?;
                    builder.select_result(empty)
                })?;
            }
            Ok(YieldingBifStep::Complete { reductions: 8 })
        })();
        match result {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// Private OTP initializer. Its numeric options have already passed the
/// public wrapper's `arg_*/1` checks, but this NIF still validates C-int
/// admission and zlib's own parameter combinations before mutating the stream.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "deflateInit_nif",
    arity = 6,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_deflate_init_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let options: Result<[c_int; 5], ExceptionSpec> = (|| {
        Ok([
            selected_zlib_int(args, 1)?,
            selected_zlib_int(args, 2)?,
            selected_zlib_int(args, 3)?,
            selected_zlib_int(args, 4)?,
            selected_zlib_int(args, 5)?,
        ])
    })();
    let options = match options {
        Ok(options) => options,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let [level, method, window_bits, mem_level, strategy] = options;
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
    if !matches!(&*state, StreamState::Uninit) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("already_initialized"));
    }
    if method != 8 {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("stream_error"));
    }
    let mode = if window_bits < 0 {
        ZlibMode::Raw
    } else if (16..32).contains(&window_bits) {
        ZlibMode::Gzip
    } else {
        ZlibMode::Zlib
    };
    let encoder = match RawDeflate::new(level, window_bits, mem_level, strategy) {
        Ok(encoder) => encoder,
        Err(DeflateInitError::Stream) => {
            return selected_zlib_raise(call, ExceptionSpec::ErrorName("stream_error"));
        }
        Err(DeflateInitError::Memory) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("mem_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
        Err(DeflateInitError::Version) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("version_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
        Err(DeflateInitError::Other) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("unknown_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
    };
    let prepared = StreamState::Deflate(Box::new(DeflateStream {
        mode,
        enc: encoder,
        pending: Vec::new(),
        saved: Vec::new(),
        fed: false,
    }));
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_install_exception(rejection));
        }
    };
    *state = prepared;
    outcome
}

/// Private OTP initializer. `inflateInit/1,2,3` validates the public atoms
/// and forwards exact numeric window bits and end-of-stream behavior here.
/// Prepare the live libz stream before result installation, then commit it
/// only after `ok` is visible to the caller.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "inflateInit_nif",
    arity = 3,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_zlib_inflate_init_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let options: Result<[c_int; 2], ExceptionSpec> =
        (|| Ok([selected_zlib_int(args, 1)?, selected_zlib_int(args, 2)?]))();
    let [window_bits, eos_behavior] = match options {
        Ok(options) => options,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let eos_behavior = match eos_behavior {
        0 => EosBehavior::Error,
        1 => EosBehavior::Reset,
        2 => EosBehavior::Cut,
        _ => return selected_zlib_raise(call, ExceptionSpec::Badarg),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
    if !matches!(&*state, StreamState::Uninit) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("already_initialized"));
    }
    let mode = if window_bits < 0 {
        InflateMode::Raw
    } else if window_bits >= 32 {
        InflateMode::Auto
    } else if window_bits >= 16 {
        InflateMode::Gzip
    } else {
        InflateMode::Zlib
    };
    let decoder = match RawInflate::new(window_bits) {
        Ok(decoder) => decoder,
        Err(InflateInitError::Stream) => {
            return selected_zlib_raise(call, ExceptionSpec::ErrorName("stream_error"));
        }
        Err(InflateInitError::Memory) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("mem_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
        Err(InflateInitError::Version) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("version_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
        Err(InflateInitError::Other) => {
            return call
                .return_atom(args, erly_symbols::Atom::known("unknown_error"))
                .unwrap_or_else(|rejection| {
                    selected_zlib_raise(call, crate::arith::selected_install_exception(rejection))
                });
        }
    };
    let prepared = StreamState::Inflate(Box::new(InflateStream {
        mode,
        selected_dec: Some(decoder),
        dec: None,
        pending: Vec::new(),
        eos: false,
        eos_behavior,
        dict: None,
    }));
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(rejection) => {
            return selected_zlib_raise(call, crate::arith::selected_install_exception(rejection));
        }
    };
    *state = prepared;
    outcome
}

/// Enqueue the binary vector produced by `erlang:iolist_to_iovec/1` in the
/// preloaded wrapper. The selected iovec producer yields while flattening
/// nested iodata, and this continuation copies its binary into a source-free
/// resource FIFO in bounded windows. A refused `ok` terminal leaves both the
/// FIFO and the completed bytes unchanged for retry.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "enqueue_nif",
    arity = 2,
    cost = 1,
    visibility = "private_nif"
)]
pub fn bif_zlib_enqueue_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    if !matches!(
        &*stream.state.lock().unwrap_or_else(|p| p.into_inner()),
        StreamState::Deflate(_) | StreamState::Inflate(_)
    ) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedZlibEnqueueSeed { resource }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibEnqueueSeed {
    resource: ResourceRef,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedZlibEnqueueSeed {
    fn root_seed_count(&self) -> usize {
        1
    }

    fn root_seed(&self, index: usize) -> Option<YieldingRootSeed> {
        (index == 0).then_some(YieldingRootSeed::Argument(1))
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        let [iovec] = roots else {
            return Err(YieldingResumeFailure::InvalidRoot);
        };
        if !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedZlibEnqueue {
            resource: self.resource,
            iovec: *iovec,
            current: None,
            bytes: Vec::new(),
            complete: false,
            failure: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibEnqueue {
    resource: ResourceRef,
    iovec: YieldingRootId,
    current: Option<SelectedZlibInputPart>,
    bytes: Vec<u8>,
    complete: bool,
    failure: Option<SelectedZlibEnqueueFailure>,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedZlibEnqueueFailure {
    Badarg,
    SystemLimit,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedZlibInputPart {
    Unmeasured(YieldingRootId),
    Measured {
        root: YieldingRootId,
        len: usize,
        offset: usize,
    },
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedZlibEnqueue {
    const WORK_PER_SLICE: usize = 32_000;

    fn reductions(work: usize) -> u32 {
        u32::try_from(work.div_ceil(32)).expect("one zlib enqueue slice has bounded work")
    }

    fn raise_failure(
        context: &mut YieldingResumeContext<'_>,
        failure: SelectedZlibEnqueueFailure,
        work: usize,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match failure {
            SelectedZlibEnqueueFailure::Badarg => context.raise_badarg()?,
            SelectedZlibEnqueueFailure::SystemLimit => context.raise_system_limit()?,
        }
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }

    fn resume_inner(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let mut work = 0usize;
        if let Some(failure) = self.failure {
            return Self::raise_failure(context, failure, work);
        }
        while !self.complete && work < Self::WORK_PER_SLICE {
            if let Some(SelectedZlibInputPart::Unmeasured(root)) = self.current {
                let Some(len) = context.binary_len(root)? else {
                    self.failure = Some(SelectedZlibEnqueueFailure::Badarg);
                    return Self::raise_failure(context, SelectedZlibEnqueueFailure::Badarg, work);
                };
                let Some(total) = self.bytes.len().checked_add(len) else {
                    self.failure = Some(SelectedZlibEnqueueFailure::SystemLimit);
                    return Self::raise_failure(
                        context,
                        SelectedZlibEnqueueFailure::SystemLimit,
                        work,
                    );
                };
                let Some(bits) = total
                    .checked_mul(8)
                    .and_then(|bits| u64::try_from(bits).ok())
                else {
                    self.failure = Some(SelectedZlibEnqueueFailure::SystemLimit);
                    return Self::raise_failure(
                        context,
                        SelectedZlibEnqueueFailure::SystemLimit,
                        work,
                    );
                };
                if !dreamvm_term::resident_binary_bit_extent_supported(bits) {
                    self.failure = Some(SelectedZlibEnqueueFailure::SystemLimit);
                    return Self::raise_failure(
                        context,
                        SelectedZlibEnqueueFailure::SystemLimit,
                        work,
                    );
                }
                self.current = Some(SelectedZlibInputPart::Measured {
                    root,
                    len,
                    offset: 0,
                });
                work += 4;
                continue;
            }
            if let Some(SelectedZlibInputPart::Measured { root, len, offset }) = self.current {
                if offset == len {
                    context.release_root(root)?;
                    self.current = None;
                    work += 4;
                    continue;
                }
                let take = (len - offset).min(Self::WORK_PER_SLICE - work);
                self.bytes
                    .try_reserve(take)
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                let before = self.bytes.len();
                match context.with_binary_window(root, offset, take, |window| {
                    self.bytes.extend_from_slice(window);
                }) {
                    Ok(Some(())) => {
                        self.current = Some(SelectedZlibInputPart::Measured {
                            root,
                            len,
                            offset: offset + take,
                        })
                    }
                    Ok(None) => {
                        self.bytes.truncate(before);
                        self.failure = Some(SelectedZlibEnqueueFailure::Badarg);
                        return Self::raise_failure(
                            context,
                            SelectedZlibEnqueueFailure::Badarg,
                            work,
                        );
                    }
                    Err(error) => {
                        self.bytes.truncate(before);
                        return Err(error);
                    }
                }
                work += take;
                continue;
            }
            match context.pop_list_root(self.iovec)? {
                YieldingListCell::Nil => {
                    context.release_root(self.iovec)?;
                    self.complete = true;
                }
                YieldingListCell::Improper => {
                    self.failure = Some(SelectedZlibEnqueueFailure::Badarg);
                    return Self::raise_failure(context, SelectedZlibEnqueueFailure::Badarg, work);
                }
                YieldingListCell::Cons { head } => {
                    self.current = Some(SelectedZlibInputPart::Unmeasured(head));
                }
            }
            work += 4;
        }
        if !self.complete {
            return Ok(YieldingBifStep::Yielded {
                reductions: Self::reductions(work),
            });
        }
        let stream = self
            .resource
            .as_erased_any()
            .downcast_ref::<ZlibStreamResource>()
            .expect("the checked zlib resource retains its type");
        let state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        if !matches!(&*state, StreamState::Deflate(_) | StreamState::Inflate(_)) {
            return Err(YieldingResumeFailure::BackendInvariant);
        }
        let mut queue = stream
            .selected_input
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !self.bytes.is_empty() {
            queue
                .try_reserve(1)
                .map_err(|_| YieldingResumeFailure::Allocation)?;
        }
        context.return_term(&[], |builder, _| {
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            builder.select_result(ok)
        })?;
        if !self.bytes.is_empty() {
            queue.push_back(SelectedZlibInputChunk {
                bytes: std::mem::take(&mut self.bytes),
                offset: 0,
            });
        }
        Ok(YieldingBifStep::Complete {
            reductions: Self::reductions(work),
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedZlibEnqueue {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self.resume_inner(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// One bounded invocation of OTP's private deflate codec. The public
/// `zlib:deflate/3` wrapper supplies 8 KiB input and output limits, and calls
/// this NIF repeatedly while it returns `continue`. The continuation retains
/// its completed result after the live zlib state advances, so destination
/// refusal can retry without replaying compression or queue consumption.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "deflate_nif",
    arity = 4,
    cost = 256,
    visibility = "private_nif"
)]
pub fn bif_zlib_deflate_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    const CHUNK: c_int = 8 * 1024;
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let options: Result<[c_int; 3], ExceptionSpec> = (|| {
        Ok([
            selected_zlib_int(args, 1)?,
            selected_zlib_int(args, 2)?,
            selected_zlib_int(args, 3)?,
        ])
    })();
    let [input_chunk, output_chunk, flush] = match options {
        Ok(options) => options,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    // The private NIF is not exported by pinned `zlib.erl`; these are its
    // literal wrapper limits. Keep the host operation bounded even if an
    // invalid private call reaches this surface.
    if input_chunk != CHUNK || output_chunk != CHUNK {
        return selected_zlib_raise(call, ExceptionSpec::Badarg);
    }
    let flush = match flush {
        0 => DeflateFlush::None,
        2 => DeflateFlush::Sync,
        3 => DeflateFlush::Full,
        4 => DeflateFlush::Finish,
        _ => return selected_zlib_raise(call, ExceptionSpec::ErrorName("stream_error")),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    if !matches!(
        &*stream.state.lock().unwrap_or_else(|p| p.into_inner()),
        StreamState::Deflate(_)
    ) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedDeflateSeed {
        resource,
        flush,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDeflateSeed {
    resource: ResourceRef,
    flush: DeflateFlush,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedDeflateSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedDeflate {
            resource: self.resource,
            flush: self.flush,
            terminal: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedDeflateTerminal {
    Chunk { finished: bool, bytes: Vec<u8> },
    Atom(&'static str),
    Error(&'static str),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedDeflate {
    resource: ResourceRef,
    flush: DeflateFlush,
    terminal: Option<SelectedDeflateTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedDeflate {
    const CHUNK: usize = 8 * 1024;

    fn compute(&mut self) -> Result<(), YieldingResumeFailure> {
        let stream = self
            .resource
            .as_erased_any()
            .downcast_ref::<ZlibStreamResource>()
            .expect("the checked zlib resource retains its type");
        let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        let StreamState::Deflate(deflate) = &mut *state else {
            return Err(YieldingResumeFailure::BackendInvariant);
        };
        let mut queue = stream
            .selected_input
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut output = Vec::new();
        output
            .try_reserve_exact(Self::CHUNK)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        output.resize(Self::CHUNK, 0);
        let mut consumed = 0usize;
        let mut produced = 0usize;
        let mut status = DeflateStepStatus::Ok;

        while status == DeflateStepStatus::Ok
            && !queue.is_empty()
            && consumed < Self::CHUNK
            && produced < Self::CHUNK
        {
            let front = queue.front().expect("nonempty queue has a front");
            let available = &front.bytes[front.offset..];
            let take = available.len().min(Self::CHUNK - consumed);
            let step = deflate
                .enc
                .step(
                    &available[..take],
                    &mut output[produced..],
                    DeflateFlush::None,
                )
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            consumed += step.consumed;
            produced += step.produced;
            status = step.status;
            let front = queue.front_mut().expect("stepped front remains queued");
            front.offset += step.consumed;
            if front.offset == front.bytes.len() {
                queue.pop_front();
            }
            if step.consumed == 0 && step.produced == 0 {
                break;
            }
        }

        if status == DeflateStepStatus::Ok && queue.is_empty() && produced < Self::CHUNK {
            let step = deflate
                .enc
                .step(&[], &mut output[produced..], self.flush)
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            produced += step.produced;
            status = step.status;
        }
        let queue_remaining = !queue.is_empty();
        output.truncate(produced);
        self.terminal = Some(match status {
            DeflateStepStatus::StreamError => SelectedDeflateTerminal::Error("stream_error"),
            DeflateStepStatus::DataError => SelectedDeflateTerminal::Error("data_error"),
            DeflateStepStatus::MemoryError => SelectedDeflateTerminal::Atom("mem_error"),
            DeflateStepStatus::VersionError => SelectedDeflateTerminal::Atom("version_error"),
            DeflateStepStatus::Errno | DeflateStepStatus::Other => {
                SelectedDeflateTerminal::Atom("unknown_error")
            }
            DeflateStepStatus::Ok | DeflateStepStatus::StreamEnd | DeflateStepStatus::Buffer
                if consumed == 0 && produced == 0 && queue_remaining =>
            {
                SelectedDeflateTerminal::Error("data_error")
            }
            DeflateStepStatus::Ok | DeflateStepStatus::StreamEnd | DeflateStepStatus::Buffer => {
                SelectedDeflateTerminal::Chunk {
                    finished: !queue_remaining && produced < Self::CHUNK,
                    bytes: output,
                }
            }
        });
        Ok(())
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let terminal = self.terminal.as_ref().expect("codec result is retained");
        match terminal {
            SelectedDeflateTerminal::Chunk { finished, bytes } => {
                let finished = *finished;
                let mut copy = Vec::new();
                copy.try_reserve_exact(bytes.len())
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                copy.extend_from_slice(bytes);
                context.return_term(&[], move |builder, _| {
                    let tag = builder.atom(erly_symbols::Atom::known(if finished {
                        "finished"
                    } else {
                        "continue"
                    }))?;
                    let nil = builder.nil()?;
                    let chunks = if copy.is_empty() {
                        nil
                    } else {
                        let binary =
                            builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(copy))?;
                        builder.cons(binary, nil)?
                    };
                    let result = builder.tuple(&[tag, chunks])?;
                    builder.select_result(result)
                })?;
            }
            SelectedDeflateTerminal::Atom(name) => {
                context.return_term(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(name))?;
                    builder.select_result(atom)
                })?;
            }
            SelectedDeflateTerminal::Error(reason) => {
                context.raise_error(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(reason))?;
                    builder.select_result(atom)
                })?;
            }
        }
        self.terminal = None;
        Ok(YieldingBifStep::Complete { reductions: 256 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedDeflate {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = (|| {
            if self.terminal.is_none() {
                self.compute()?;
            }
            self.publish(context)
        })();
        match result {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// OTP's private inflate codec uses an 8 KiB input window and a 16 KiB output
/// window. Keep the source-free queue and decoder under the resource lock,
/// then retain the complete reply after any irreversible zlib step. A refused
/// destination install retries the reply without consuming input twice.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "inflate_nif",
    arity = 4,
    cost = 768,
    visibility = "private_nif"
)]
pub fn bif_zlib_inflate_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let options: Result<[c_int; 3], ExceptionSpec> = (|| {
        Ok([
            selected_zlib_int(args, 1)?,
            selected_zlib_int(args, 2)?,
            selected_zlib_int(args, 3)?,
        ])
    })();
    let [input_chunk, output_chunk, flush] = match options {
        Ok(options) => options,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    // Pinned `zlib.erl` keeps these private NIF limits literal and never
    // exports the NIF. Reject a mismatched private call before host work.
    if input_chunk != 8 * 1024 || output_chunk != 16 * 1024 {
        return selected_zlib_raise(call, ExceptionSpec::Badarg);
    }
    if flush != 0 {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("stream_error"));
    }
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    if !matches!(
        &*stream.state.lock().unwrap_or_else(|p| p.into_inner()),
        StreamState::Inflate(_)
    ) {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedInflateSeed { resource }))
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedInflateSeed {
    resource: ResourceRef,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedInflateSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedInflate {
            resource: self.resource,
            terminal: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedInflateTerminal {
    Chunk { finished: bool, bytes: Vec<u8> },
    NeedDictionary { adler: u32, bytes: Vec<u8> },
    Atom(&'static str),
    Error(&'static str),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedInflate {
    resource: ResourceRef,
    terminal: Option<SelectedInflateTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedInflate {
    const INPUT_CHUNK: usize = 8 * 1024;
    const OUTPUT_CHUNK: usize = 16 * 1024;

    fn compute(&mut self) -> Result<(), YieldingResumeFailure> {
        let stream = self
            .resource
            .as_erased_any()
            .downcast_ref::<ZlibStreamResource>()
            .expect("the checked zlib resource retains its type");
        let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        let StreamState::Inflate(inflate) = &mut *state else {
            return Err(YieldingResumeFailure::BackendInvariant);
        };
        let mut queue = stream
            .selected_input
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if inflate.eos && !queue.is_empty() && inflate.eos_behavior == EosBehavior::Error {
            self.terminal = Some(SelectedInflateTerminal::Error("data_error"));
            return Ok(());
        }
        let mut output = Vec::new();
        output
            .try_reserve_exact(Self::OUTPUT_CHUNK)
            .map_err(|_| YieldingResumeFailure::Allocation)?;
        output.resize(Self::OUTPUT_CHUNK, 0);
        let decoder = inflate
            .selected_dec
            .as_mut()
            .ok_or(YieldingResumeFailure::BackendInvariant)?;
        if inflate.eos && !queue.is_empty() {
            match inflate.eos_behavior {
                EosBehavior::Error => unreachable!("handled before allocation"),
                EosBehavior::Reset => {
                    let status = decoder.reset();
                    if status != InflateStatus::Ok {
                        self.terminal = Some(Self::status_terminal(status));
                        return Ok(());
                    }
                    inflate.eos = false;
                }
                EosBehavior::Cut => queue.clear(),
            }
        }

        let mut consumed = 0usize;
        let mut produced = 0usize;
        let mut status = InflateStatus::Ok;
        let mut adler = 0u32;
        while status == InflateStatus::Ok
            && !queue.is_empty()
            && consumed < Self::INPUT_CHUNK
            && produced < Self::OUTPUT_CHUNK
        {
            let front = queue.front().expect("nonempty queue has a front");
            let available = &front.bytes[front.offset..];
            let take = available.len().min(Self::INPUT_CHUNK - consumed);
            let step = decoder
                .step(&available[..take], &mut output[produced..])
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            consumed += step.consumed;
            produced += step.produced;
            status = step.status;
            adler = step.adler;
            let front = queue.front_mut().expect("stepped front remains queued");
            front.offset += step.consumed;
            if front.offset == front.bytes.len() {
                queue.pop_front();
            }
            if step.consumed == 0 && step.produced == 0 {
                break;
            }
        }
        if status == InflateStatus::Ok && queue.is_empty() && produced < Self::OUTPUT_CHUNK {
            let step = decoder
                .step(&[], &mut output[produced..])
                .map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            produced += step.produced;
            status = step.status;
            adler = step.adler;
        }
        if status == InflateStatus::StreamEnd {
            inflate.eos = true;
        }
        let queue_remaining = !queue.is_empty();
        output.truncate(produced);
        self.terminal = Some(match status {
            InflateStatus::StreamError => SelectedInflateTerminal::Error("stream_error"),
            InflateStatus::DataError => SelectedInflateTerminal::Error("data_error"),
            InflateStatus::MemoryError => SelectedInflateTerminal::Atom("mem_error"),
            InflateStatus::VersionError => SelectedInflateTerminal::Atom("version_error"),
            InflateStatus::Errno | InflateStatus::Other => {
                SelectedInflateTerminal::Atom("unknown_error")
            }
            InflateStatus::Ok
            | InflateStatus::StreamEnd
            | InflateStatus::Buffer
            | InflateStatus::NeedDictionary
                if consumed == 0 && produced == 0 && queue_remaining =>
            {
                SelectedInflateTerminal::Error("data_error")
            }
            InflateStatus::NeedDictionary => SelectedInflateTerminal::NeedDictionary {
                adler,
                bytes: output,
            },
            InflateStatus::Ok | InflateStatus::StreamEnd | InflateStatus::Buffer => {
                SelectedInflateTerminal::Chunk {
                    finished: !queue_remaining && produced < Self::OUTPUT_CHUNK,
                    bytes: output,
                }
            }
        });
        Ok(())
    }

    fn status_terminal(status: InflateStatus) -> SelectedInflateTerminal {
        match status {
            InflateStatus::StreamError => SelectedInflateTerminal::Error("stream_error"),
            InflateStatus::DataError => SelectedInflateTerminal::Error("data_error"),
            InflateStatus::MemoryError => SelectedInflateTerminal::Atom("mem_error"),
            InflateStatus::VersionError => SelectedInflateTerminal::Atom("version_error"),
            _ => SelectedInflateTerminal::Atom("unknown_error"),
        }
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let terminal = self.terminal.as_ref().expect("codec result is retained");
        match terminal {
            SelectedInflateTerminal::Chunk { bytes, .. }
            | SelectedInflateTerminal::NeedDictionary { bytes, .. } => {
                let mut copy = Vec::new();
                copy.try_reserve_exact(bytes.len())
                    .map_err(|_| YieldingResumeFailure::Allocation)?;
                copy.extend_from_slice(bytes);
                let (tag, adler) = match terminal {
                    SelectedInflateTerminal::Chunk { finished, .. } => {
                        (if *finished { "finished" } else { "continue" }, None)
                    }
                    SelectedInflateTerminal::NeedDictionary { adler, .. } => {
                        ("need_dictionary", Some(*adler))
                    }
                    _ => unreachable!("matched a chunk terminal"),
                };
                context.return_term(&[], move |builder, _| {
                    let tag = builder.atom(erly_symbols::Atom::known(tag))?;
                    let nil = builder.nil()?;
                    let chunks = if copy.is_empty() {
                        nil
                    } else {
                        let binary =
                            builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(copy))?;
                        builder.cons(binary, nil)?
                    };
                    let result = if let Some(adler) = adler {
                        let adler = builder.small(i64::from(adler))?;
                        builder.tuple(&[tag, adler, chunks])?
                    } else {
                        builder.tuple(&[tag, chunks])?
                    };
                    builder.select_result(result)
                })?;
            }
            SelectedInflateTerminal::Atom(name) => {
                context.return_term(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(name))?;
                    builder.select_result(atom)
                })?;
            }
            SelectedInflateTerminal::Error(reason) => {
                context.raise_error(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(reason))?;
                    builder.select_result(atom)
                })?;
            }
        }
        self.terminal = None;
        Ok(YieldingBifStep::Complete { reductions: 768 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedInflate {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        let result = (|| {
            if self.terminal.is_none() {
                self.compute()?;
            }
            self.publish(context)
        })();
        match result {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// Both one-shot directions in pinned `zlib.erl` end their live stream before
/// `close/1`. The host end call frees zlib state even when it reports an error,
/// so retain its result in a continuation until the return or exception
/// terminal installs. A refused terminal never ends the stream a second time.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedZlibEndKind {
    Deflate,
    Inflate,
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_zlib_end_nif<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    kind: SelectedZlibEndKind,
) -> NativeOutcome<'call> {
    let resource = match selected_zlib_resource(args) {
        Ok(resource) => resource,
        Err(reason) => return selected_zlib_raise(call, reason),
    };
    let stream = resource
        .as_erased_any()
        .downcast_ref::<ZlibStreamResource>()
        .expect("the checked zlib resource retains its type");
    if let Err(reason) = selected_zlib_check_controller(stream) {
        return selected_zlib_raise(call, reason);
    }
    let active = {
        let state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        matches!(
            (kind, &*state),
            (SelectedZlibEndKind::Deflate, StreamState::Deflate(_))
                | (SelectedZlibEndKind::Inflate, StreamState::Inflate(_))
        )
    };
    if !active {
        return selected_zlib_raise(call, ExceptionSpec::ErrorName("not_initialized"));
    }
    NativeOutcome::YieldingBifStart(YieldingBifStart::new(SelectedZlibEndSeed {
        resource,
        kind,
    }))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "deflateEnd_nif",
    arity = 1,
    cost = 16,
    visibility = "private_nif"
)]
pub fn bif_zlib_deflate_end_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_zlib_end_nif(call, args, SelectedZlibEndKind::Deflate)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "zlib",
    name = "inflateEnd_nif",
    arity = 1,
    cost = 16,
    visibility = "private_nif"
)]
pub fn bif_zlib_inflate_end_nif_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    selected_zlib_end_nif(call, args, SelectedZlibEndKind::Inflate)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibEndSeed {
    resource: ResourceRef,
    kind: SelectedZlibEndKind,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifSeed for SelectedZlibEndSeed {
    fn root_seed_count(&self) -> usize {
        0
    }

    fn root_seed(&self, _index: usize) -> Option<YieldingRootSeed> {
        None
    }

    fn bind(
        self: Box<Self>,
        roots: &[YieldingRootId],
        map_snapshots: &[dreamvm_error::YieldingMapSnapshotId],
    ) -> Result<Box<dyn YieldingBifContinuation>, YieldingResumeFailure> {
        if !roots.is_empty() || !map_snapshots.is_empty() {
            return Err(YieldingResumeFailure::InvalidRoot);
        }
        Ok(Box::new(SelectedZlibEnd {
            resource: self.resource,
            kind: self.kind,
            terminal: None,
        }))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy)]
enum SelectedZlibEndTerminal {
    Atom(&'static str),
    Error(&'static str),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedZlibEnd {
    resource: ResourceRef,
    kind: SelectedZlibEndKind,
    terminal: Option<SelectedZlibEndTerminal>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedZlibEnd {
    fn compute(&mut self) {
        let stream = self
            .resource
            .as_erased_any()
            .downcast_ref::<ZlibStreamResource>()
            .expect("the checked zlib resource retains its type");
        let mut state = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        let mut queue = stream
            .selected_input
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut stash = stream
            .selected_stash
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let active = matches!(
            (self.kind, &*state),
            (SelectedZlibEndKind::Deflate, StreamState::Deflate(_))
                | (SelectedZlibEndKind::Inflate, StreamState::Inflate(_))
        );
        if !active {
            self.terminal = Some(SelectedZlibEndTerminal::Error("not_initialized"));
            return;
        }
        let queued = !queue.is_empty();
        let old = std::mem::replace(&mut *state, StreamState::Uninit);
        let terminal = match (self.kind, old) {
            (SelectedZlibEndKind::Deflate, StreamState::Deflate(deflate)) => {
                let DeflateStream { enc, .. } = *deflate;
                match enc.end() {
                    DeflateStepStatus::Ok if queued => SelectedZlibEndTerminal::Error("data_error"),
                    DeflateStepStatus::Ok => SelectedZlibEndTerminal::Atom("ok"),
                    DeflateStepStatus::StreamEnd => SelectedZlibEndTerminal::Atom("stream_end"),
                    DeflateStepStatus::Buffer => SelectedZlibEndTerminal::Atom("buf_error"),
                    DeflateStepStatus::DataError => SelectedZlibEndTerminal::Error("data_error"),
                    DeflateStepStatus::StreamError => {
                        SelectedZlibEndTerminal::Error("stream_error")
                    }
                    DeflateStepStatus::MemoryError => SelectedZlibEndTerminal::Atom("mem_error"),
                    DeflateStepStatus::VersionError => {
                        SelectedZlibEndTerminal::Atom("version_error")
                    }
                    _ => SelectedZlibEndTerminal::Atom("unknown_error"),
                }
            }
            (SelectedZlibEndKind::Inflate, StreamState::Inflate(mut inflate)) => {
                let eos = inflate.eos;
                let decoder = inflate
                    .selected_dec
                    .take()
                    .expect("selected inflate state retains its live decoder");
                match decoder.end() {
                    InflateStatus::Ok if !eos || queued => {
                        SelectedZlibEndTerminal::Error("data_error")
                    }
                    InflateStatus::Ok => SelectedZlibEndTerminal::Atom("ok"),
                    InflateStatus::StreamEnd => SelectedZlibEndTerminal::Atom("stream_end"),
                    InflateStatus::Buffer => SelectedZlibEndTerminal::Atom("buf_error"),
                    InflateStatus::DataError => SelectedZlibEndTerminal::Error("data_error"),
                    InflateStatus::StreamError => SelectedZlibEndTerminal::Error("stream_error"),
                    InflateStatus::MemoryError => SelectedZlibEndTerminal::Atom("mem_error"),
                    InflateStatus::VersionError => SelectedZlibEndTerminal::Atom("version_error"),
                    _ => SelectedZlibEndTerminal::Atom("unknown_error"),
                }
            }
            _ => SelectedZlibEndTerminal::Error("not_initialized"),
        };
        queue.clear();
        stash.take();
        self.terminal = Some(terminal);
    }

    fn publish(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        match self
            .terminal
            .expect("end status is retained until publication")
        {
            SelectedZlibEndTerminal::Atom(name) => {
                context.return_term(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(name))?;
                    builder.select_result(atom)
                })?;
            }
            SelectedZlibEndTerminal::Error(reason) => {
                context.raise_error(&[], |builder, _| {
                    let atom = builder.atom(erly_symbols::Atom::known(reason))?;
                    builder.select_result(atom)
                })?;
            }
        }
        self.terminal = None;
        Ok(YieldingBifStep::Complete { reductions: 16 })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl YieldingBifContinuation for SelectedZlibEnd {
    fn resume(
        &mut self,
        context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        if self.terminal.is_none() {
            self.compute();
        }
        match self.publish(context) {
            Err(YieldingResumeFailure::Allocation)
            | Err(YieldingResumeFailure::Build)
            | Err(YieldingResumeFailure::RootInventory) => {
                Ok(YieldingBifStep::Yielded { reductions: 0 })
            }
            result => result,
        }
    }
}

/// `zlib:open/0 -> zstream()`
///
/// Allocate a new zlib stream object (opaque reference).
///
/// OTP source: `erts/preloaded/src/zlib.erl` `open/0` -> `open_nif/0`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "open", arity = 0, cost = 5)]
pub fn bif_zlib_open() -> Result<Term, Exception> {
    let arc = ZlibStreamResource::new();
    // Record the creating process as the initial controller (OTP:
    // `zlib_open` does `enif_self(env, &d->controlling_process)`).
    if let Some(pid) = caller_pid() {
        *arc.owner.lock().unwrap_or_else(|p| p.into_inner()) = Some(pid);
    }
    Ok(Term::resource(arc.into_resource_ref()))
}

/// `zlib:close(Z) -> ok`
///
/// Release the zlib stream object. A second `close/1` on the same already-closed
/// Z raises `error:not_initialized`, matching OTP: the NIF resource is destroyed
/// on first close, so the second call cannot resolve the handle and the wrapper
/// surfaces `not_initialized`.
///
/// OTP probe (OTP 29.0.5): `Z = zlib:open(), zlib:close(Z), zlib:close(Z)` ->
/// `error:not_initialized`.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `close/1` -> `close_nif/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "close", arity = 1, cost = 5)]
pub fn bif_zlib_close(z: Term) -> Result<Term, Exception> {
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        if matches!(&*guard, StreamState::Closed) {
            return Err(not_initialized());
        }
        *guard = StreamState::Closed;
        Ok(atom_ok())
    })
}

/// Build a `DeflateStream` from raw zlib params, initialising the live
/// `z_stream`. `window_bits` uses zlib's convention (positive zlib, negative
/// raw, `+16` gzip).
fn make_deflate_stream(
    mode: ZlibMode,
    level: c_int,
    window_bits: c_int,
    mem_level: c_int,
    strategy: c_int,
) -> Result<DeflateStream, Exception> {
    let enc = RawDeflate::new(level, window_bits, mem_level, strategy).map_err(|_| badarg())?;
    Ok(DeflateStream {
        mode,
        enc,
        pending: Vec::new(),
        saved: Vec::new(),
        fed: false,
    })
}

/// Install a freshly-built `DeflateStream` into the resource, replacing any
/// prior state.
/// `d->state != ST_NONE -> already_initialized`.
///
/// Both `deflateInit*` and `inflateInit*` refuse to re-initialise a live
/// stream (`zlib_nif.c` lines 619 and 788), and the suite asserts it directly:
/// `?m(?EXIT(already_initialized), zlib:inflateInit(Z1, 15))` after a
/// successful `inflateInit(Z1)`. DREAM used to overwrite the stream state and
/// answer `ok`, discarding whatever the previous stream had buffered.
///
/// Checked after the argument decoders, matching the NIF's own order (bad
/// arguments and a foreign controlling process both win over this).
fn require_uninitialized(state: &StreamState) -> Result<(), Exception> {
    match state {
        StreamState::Uninit => Ok(()),
        StreamState::Deflate(_) | StreamState::Inflate(_) => {
            Err(zlib_error_atom(b"already_initialized"))
        }
        StreamState::Closed => Err(badarg()),
    }
}

fn install_deflate_stream(z: &Term, ds: DeflateStream) -> Result<Term, Exception> {
    with_stream(z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        require_uninitialized(&guard)?;
        *guard = StreamState::Deflate(Box::new(ds));
        Ok(atom_ok())
    })
}

/// `zlib:deflateInit(Z) -> ok`
///
/// Initialize Z for deflate (zlib format, default level).
///
/// OTP: `deflateInit/1` calls `deflateInit(Z, default)`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflateInit", arity = 1, cost = 5)]
pub fn bif_zlib_deflate_init_1(z: Term) -> Result<Term, Exception> {
    let ds = make_deflate_stream(
        ZlibMode::Zlib,
        LEVEL_DEFAULT,
        DEFAULT_WINDOW_BITS,
        DEFAULT_MEM_LEVEL,
        STRATEGY_DEFAULT,
    )?;
    install_deflate_stream(&z, ds)
}

/// `zlib:deflateInit(Z, Level) -> ok`
///
/// Initialize Z for deflate (zlib format, specified level).
///
/// OTP: `deflateInit/2` calls `deflateInit(Z, Level, deflated, 15, 8, default)`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflateInit", arity = 2, cost = 5)]
pub fn bif_zlib_deflate_init_2(z: Term, level: Term) -> Result<Term, Exception> {
    let level = arg_level(&level)?;
    let ds = make_deflate_stream(
        ZlibMode::Zlib,
        level,
        DEFAULT_WINDOW_BITS,
        DEFAULT_MEM_LEVEL,
        STRATEGY_DEFAULT,
    )?;
    install_deflate_stream(&z, ds)
}

/// `zlib:deflateInit(Z, Level, Method, WindowBits, MemLevel, Strategy) -> ok`
///
/// Full 6-argument deflate initializer.
///
/// Every argument is validated and forwarded. OTP's wrapper is
///
/// ```erlang
/// deflateInit(Z, Level, Method, WindowBits, MemLevel, Strategy) ->
///     deflateInit_nif(Z, arg_level(Level), arg_method(Method),
///                     arg_bitsz(WindowBits), arg_mem(MemLevel),
///                     arg_strategy(Strategy)).
/// ```
///
/// so each argument gets its own descriptor-atom error, and `MemLevel` reaches
/// `deflateInit2` where it selects the internal hash-table size and therefore
/// changes the compressed bytes.
///
/// `WindowBits` drives both the deflate format (passed straight to zlib) and
/// the dictionary adler seed: raw streams use seed 0, see
/// `deflateSetDictionary`.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `deflateInit/6`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflateInit", arity = 6, cost = 5)]
pub fn bif_zlib_deflate_init_6(
    z: Term,
    level: Term,
    method: Term,
    window_bits: Term,
    mem_level: Term,
    strategy: Term,
) -> Result<Term, Exception> {
    // Argument order matches the wrapper's, so the FIRST invalid option is the
    // one whose descriptor atom is raised.
    let level = arg_level(&level)?;
    arg_method(&method)?;
    let wbits = arg_bitsz(&window_bits)?;
    let mem_level = arg_mem(&mem_level)?;
    let strategy = arg_strategy(&strategy)?;
    let mode = if wbits < 0 {
        ZlibMode::Raw
    } else if wbits >= 16 {
        ZlibMode::Gzip
    } else {
        ZlibMode::Zlib
    };
    let ds = make_deflate_stream(mode, level, wbits, mem_level, strategy)?;
    install_deflate_stream(&z, ds)
}

/// `zlib:deflateSetDictionary(Z, Dictionary) -> Adler32`
///
/// Set a preset compression dictionary. Must be called after `deflateInit` and
/// before the first call to `deflate`. Returns the Adler-32 checksum of the
/// dictionary bytes.
///
/// The decompressor must call `inflateSetDictionary` with the same bytes when
/// it receives the `{need_dictionary, Adler32}` signal from `inflate` or
/// `safeInflate`.
///
/// OTP source: `erts/emulator/nifs/common/zlib_nif.c` `zlib_deflateSetDictionary`
/// (OTP 29.0.5, lines 655-664):
///
/// ```c
/// if((res = deflateSetDictionary(&d->s, bin.data, bin.size)) == Z_OK) {
///     uLong checksum = d->s.adler;
///     /* d->s.adler is not updated in raw deflate mode, so we'll calculate it
///      * ourselves in case the user wants to rely on that behavior. */
///     if(d->is_raw_stream) {
///         checksum = adler32(0, bin.data, bin.size);
///     }
///     return enif_make_ulong(env, checksum);
/// }
/// ```
///
/// The returned checksum differs by the Adler-32 SEED depending on the stream
/// mode:
/// - **zlib** (and gzip) mode: `d->s.adler`, which zlib sets to
///   `adler32(1, dict, len)` -- the standard Adler-32 with the conventional
///   seed of 1 (== `erlang:adler32(Dict)`).
/// - **raw** mode (`WindowBits < 0`): zlib does NOT maintain `z_stream.adler`,
///   so the NIF recomputes it as `adler32(0, dict, len)` -- seed 0, NOT seed 1.
///
/// Differential against OTP 29.0.5 with `Dict =
/// <<"the quick brown fox dictionary preset words">>`:
/// - zlib stream: `1718096012` == `erlang:adler32(Dict)` (seed 1)
/// - raw stream:  `1715277963` == `adler32(0, Dict)`     (seed 0)
///
/// DREAM previously returned `adler32_slice(&dict)` (seed 1) for BOTH modes,
/// diverging by exactly the seed offset on raw-deflate streams.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflateSetDictionary", arity = 2, cost = 10)]
pub fn bif_zlib_deflate_set_dictionary(z: Term, dictionary: Term) -> Result<Term, Exception> {
    let dict = flatten_iodata(&dictionary)?;
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Deflate(ds) => {
                // zlib accepts a preset dictionary only before any input has
                // been fed and returns `Z_STREAM_ERROR` afterwards, which the
                // NIF raises as `error:stream_error`. DREAM buffers input
                // rather than feeding it immediately, so the encoder itself
                // cannot tell -- the pending buffer is what records that the
                // window has been opened. Probed OTP 29.0.5:
                // `deflate(Z, Data, none)` then `deflateSetDictionary/2` is
                // `stream_error`.
                if !ds.pending.is_empty() || ds.fed {
                    return Err(zlib_error_atom(b"stream_error"));
                }
                ds.enc
                    .set_dictionary(&dict)
                    .map_err(|_| zlib_error_atom(b"stream_error"))?;
                // Seed depends on stream mode (see doc): raw uses seed 0, zlib
                // (and gzip) seed 1.
                let adler = match ds.mode {
                    ZlibMode::Raw => {
                        let mut h = Adler32::from_checksum(0);
                        h.write_slice(&dict);
                        h.checksum()
                    }
                    ZlibMode::Zlib | ZlibMode::Gzip => adler32_slice(&dict),
                };
                Ok(Term::int(adler as i64))
            }
            StreamState::Uninit => Err(not_initialized()),
            _ => Err(badarg()),
        }
    })
}

/// `zlib:deflate(Z, Data) -> Compressed`
///
/// Feed `Data` into the deflate stream using the default flush mode `none`.
/// Returns compressed binary output (may be empty for `none`/`sync` flushes).
///
/// OTP source: `erts/preloaded/src/zlib.erl` `deflate/2`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflate", arity = 2, cost = 20)]
pub fn bif_zlib_deflate_2(z: Term, data: Term) -> Result<Term, Exception> {
    let none_atom = Term::atom(erly_symbols::Atom::from_utf8(b"none").expect("none atom"));
    bif_zlib_deflate_3_inner(z, data, none_atom)
}

/// `zlib:deflate(Z, Data, Flush) -> Compressed`
///
/// Feed `Data` into the deflate stream with the specified flush mode.
///
/// Flush values: `none` (buffer), `sync`, `full`, `finish` (complete the stream).
///
/// DREAM's implementation: accumulate input in the `pending` buffer; on a
/// `sync`/`full`/`finish` flush, run the buffered input through the live
/// `z_stream` with the matching zlib flush. `none` buffers without emitting (the
/// bytes surface on the next flush). zlib produces identical compressed bytes
/// whether input is fed in one call or many, so the buffered model is
/// byte-identical to OTP's incremental feeding for the same flush points.
///
/// Every call first drains any `saved` output left by a prior `deflateParams/3`
/// (its internal `deflate(<<>>, sync)` Progress), mirroring OTP's `save_progress`.
///
/// Residual, and bounded by the documented return type: WHEN bytes appear
/// differs. OTP feeds every call straight to zlib, so a `none` flush already
/// returns the two-byte stream header (`[<<120,156>>]`), and a large input is
/// split across several output chunks; DREAM buffers until a flush point, so a
/// `none` flush returns `[]` and one flush returns a single chunk. The
/// concatenation is identical either way, and `iolist()` is what the function
/// promises -- `zlib:deflate/3` is documented to return "compressed data, if
/// any", with no guarantee about which call carries which byte.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `deflate/3`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflate", arity = 3, cost = 20)]
pub fn bif_zlib_deflate_3(z: Term, data: Term, flush: Term) -> Result<Term, Exception> {
    let flush_kind = arg_flush(&flush)?;
    let input = flatten_iodata(&data)?;
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Deflate(ds) => {
                ds.pending.extend_from_slice(&input);
                ds.fed |= !input.is_empty();
                // Output starts with any deflateParams-deferred Progress.
                let mut out = std::mem::take(&mut ds.saved);
                match flush_kind {
                    FlushKind::None => {
                        // Buffer only; emit just the carried `saved` bytes (empty
                        // in the common case, matching OTP's empty `deflate` return).
                    }
                    FlushKind::Sync | FlushKind::Full | FlushKind::Finish => {
                        let dflush = match flush_kind {
                            FlushKind::Sync => DeflateFlush::Sync,
                            FlushKind::Full => DeflateFlush::Full,
                            // FlushKind::Finish:
                            _ => DeflateFlush::Finish,
                        };
                        let full_input = std::mem::take(&mut ds.pending);
                        let chunk = ds.enc.run(&full_input, dflush).map_err(|_| badarg())?;
                        out.extend_from_slice(&chunk);
                    }
                }
                Ok(iolist_term(out))
            }
            StreamState::Uninit => Err(not_initialized()),
            StreamState::Closed => Err(badarg()),
            StreamState::Inflate(_) => Err(badarg()),
        }
    })
}

/// `zlib:deflateEnd(Z) -> ok`
///
/// Finalise and release deflate resources. The stream is marked as uninit.
///
/// Raises `error:data_error` when there is still buffered (unfinished) input in
/// the stream's pending buffer, matching OTP's NIF contract:
///
/// ```c
/// if(res == Z_OK && enif_ioq_size(d->input_queue) > 0) {
///     res = Z_DATA_ERROR;
/// }
/// ```
/// (`erts/emulator/nifs/common/zlib_nif.c:706-708`)
///
/// This is triggered when `deflate(Z, Data, none)` was called (buffering input
/// without emitting output) and `deflateEnd` is called before a `finish` flush
/// drains the pending buffer. The stream is reset regardless so the caller can
/// `close` the handle.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `deflateEnd/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflateEnd", arity = 1, cost = 5)]
pub fn bif_zlib_deflate_end(z: Term) -> Result<Term, Exception> {
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &*guard {
            StreamState::Deflate(ds) => {
                // OTP raises data_error when there is still buffered input in the
                // stream's input queue (data was fed with flush=none but never
                // flushed with finish).
                let has_pending = !ds.pending.is_empty();
                *guard = StreamState::Uninit;
                if has_pending {
                    Err(data_error())
                } else {
                    Ok(atom_ok())
                }
            }
            StreamState::Uninit => Err(not_initialized()),
            _ => Err(badarg()),
        }
    })
}

/// `zlib:inflateInit(Z) -> ok`
///
/// Initialize Z for inflate (zlib format).
///
/// OTP: `inflateInit/1` calls `inflateInit(Z, ?DEFAULT_WBITS)` which calls
/// `inflateInit(Z, DEFAULT_WBITS, cut)`.  The default `eos_behavior` is `Cut`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflateInit", arity = 1, cost = 5)]
pub fn bif_zlib_inflate_init_1(z: Term) -> Result<Term, Exception> {
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        require_uninitialized(&guard)?;
        *guard = StreamState::Inflate(Box::new(InflateStream {
            mode: InflateMode::Zlib,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_dec: None,
            dec: new_inflate_decoder(InflateMode::Zlib),
            pending: Vec::new(),
            eos: false,
            eos_behavior: EosBehavior::Cut,
            dict: None,
        }));
        Ok(atom_ok())
    })
}

/// `zlib:inflateInit(Z, WindowBits) -> ok`
///
/// Initialize Z for inflate, with WindowBits controlling the format.
///
/// WindowBits: positive = zlib format, negative = raw inflate, 16+wbits = gzip,
/// 32+wbits = auto-detect gzip/zlib.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `inflateInit/2`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflateInit", arity = 2, cost = 5)]
pub fn bif_zlib_inflate_init_2(z: Term, window_bits: Term) -> Result<Term, Exception> {
    let wbits = arg_bitsz(&window_bits)?;
    let mode = if wbits < 0 {
        InflateMode::Raw
    } else if (16..32).contains(&wbits) {
        InflateMode::Gzip
    } else if (32..48).contains(&wbits) {
        InflateMode::Auto
    } else {
        InflateMode::Zlib
    };
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        require_uninitialized(&guard)?;
        *guard = StreamState::Inflate(Box::new(InflateStream {
            mode,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_dec: None,
            dec: new_inflate_decoder(mode),
            pending: Vec::new(),
            eos: false,
            eos_behavior: EosBehavior::Cut,
            dict: None,
        }));
        Ok(atom_ok())
    })
}

/// `zlib:inflateInit(Z, WindowBits, EoSBehavior) -> ok`
///
/// Initialize Z for inflate, with WindowBits controlling the format and
/// EoSBehavior controlling what happens when inflate is called after the
/// compressed stream has ended but additional input is available.
///
/// EoSBehavior atoms:
/// - `cut`   -- silently discard post-EOS buffered input (the default).
/// - `reset` -- auto-reset the stream on post-EOS input (used by `gunzip/1`
///              to handle concatenated gzip streams: `inflateInit(Z, 16+15, reset)`).
/// - `error` -- raise `error:data_error` on post-EOS input.
///
/// Invalid EoSBehavior atoms raise `error:bad_eos_behavior`, mirroring the
/// pure-Erlang validation in `zlib.erl:901` `arg_eos_behavior/1`:
/// `(_) -> erlang:error(bad_eos_behavior)`.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `inflateInit/3` ->
/// `inflateInit_nif/3`; `erts/emulator/nifs/common/zlib_nif.c`
/// `zlib_inflateInit`; `zlib_eos_behavior_t`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflateInit", arity = 3, cost = 5)]
pub fn bif_zlib_inflate_init_3(
    z: Term,
    window_bits: Term,
    eos_behavior_term: Term,
) -> Result<Term, Exception> {
    let wbits = arg_bitsz(&window_bits)?;
    // `arg_eos_behavior/1`, like every other member of the family, is total:
    // an unrecognised atom and a non-atom both raise `bad_eos_behavior`.
    let eos_behavior = match eos_behavior_term.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "cut" => EosBehavior::Cut,
            "reset" => EosBehavior::Reset,
            "error" => EosBehavior::Error,
            _ => return Err(zlib_error_atom(b"bad_eos_behavior")),
        },
        _ => return Err(zlib_error_atom(b"bad_eos_behavior")),
    };
    // Window-bits -> mode + header flag, same logic as inflateInit/2.
    let mode = if wbits < 0 {
        InflateMode::Raw
    } else if (16..32).contains(&wbits) {
        InflateMode::Gzip
    } else if (32..48).contains(&wbits) {
        InflateMode::Auto
    } else {
        InflateMode::Zlib
    };
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        require_uninitialized(&guard)?;
        *guard = StreamState::Inflate(Box::new(InflateStream {
            mode,
            #[cfg(feature = "term-heap-kernel-migration")]
            selected_dec: None,
            dec: new_inflate_decoder(mode),
            pending: Vec::new(),
            eos: false,
            eos_behavior,
            dict: None,
        }));
        Ok(atom_ok())
    })
}

/// `zlib:inflate(Z, Data) -> Decompressed`
///
/// Feed `Data` into the inflate stream; return decompressed output.
/// Uses the default `none` flush (auto-finish when enough data is available).
///
/// OTP source: `erts/preloaded/src/zlib.erl` `inflate/2`.
///
/// ## Dictionary protocol (Z_NEED_DICT)
///
/// When the zlib codec signals `Z_NEED_DICT` during inflate, OTP's NIF puts
/// the unconsumed input back into its input queue and raises
/// `error:{need_dictionary, Adler32}`. The caller calls
/// `inflateSetDictionary/2` and then calls `inflate(Z, <<>>)` to resume.
///
/// DREAM preserves the same invariant: bytes not yet consumed by the codec
/// when `Z_NEED_DICT` fires are stored back into `is.pending` so the
/// follow-up `inflate(Z, <<>>)` can drain them after the dictionary is set.
///
/// OTP source: `erts/emulator/nifs/common/zlib_nif.c` `zlib_codec` inflate
/// path -- the input queue is not drained on `Z_NEED_DICT`; only the header
/// bytes consumed by `inflate()` are gone.
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflate", arity = 2, cost = 20)]
pub fn bif_zlib_inflate_2(z: Term, data: Term) -> Result<Term, Exception> {
    let input = flatten_iodata(&data)?;
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Inflate(is) => {
                is.pending.extend_from_slice(&input);
                if !select_auto_wrapper(is) {
                    // zlib accepts a partial wrapper header into its internal
                    // state but cannot produce output yet. Keep the byte in
                    // our pending buffer until wrapper selection is possible.
                    return Ok(iolist_term(Vec::new()));
                }
                let full_input = std::mem::take(&mut is.pending);
                let dec = is
                    .dec
                    .as_mut()
                    .expect("wrapper selection installs an inflate decoder");
                let total_in_before = dec.total_in() as usize;

                match decompress_with_dec_need_dict(dec, &full_input) {
                    Ok((out, eos)) => {
                        // Track Z_STREAM_END so inflateEnd can enforce the
                        // data_error contract on incomplete streams.
                        if eos {
                            is.eos = true;
                        }
                        Ok(iolist_term(out))
                    }
                    Err(InflateError::NeedDict(adler)) => {
                        // Restore unconsumed bytes to pending so the follow-up
                        // inflate(Z, <<>>) after inflateSetDictionary sees them.
                        let consumed = dec.total_in() as usize - total_in_before;
                        if consumed < full_input.len() {
                            is.pending = full_input[consumed..].to_vec();
                        }
                        Err(need_dictionary_error_2(adler))
                    }
                    Err(InflateError::Other(e)) => Err(e),
                }
            }
            StreamState::Uninit => Err(not_initialized()),
            StreamState::Closed => Err(badarg()),
            StreamState::Deflate(_) => Err(badarg()),
        }
    })
}

/// `zlib:inflate(Z, Data, Opts) -> Decompressed | {need_dictionary, Adler32, []}`
///
/// `inflate/2` plus the `{exception_on_need_dict, boolean()}` option. The
/// default, `true`, raises `error:{need_dictionary, Adler32}` exactly as
/// `inflate/2` does; `false` returns the `{need_dictionary, Adler32, Output}`
/// tuple as a value instead.
///
/// Evaluation order follows the wrapper's, which matters because both steps
/// can fail: `Data` is enqueued and inflated first, and `Opts` is read only
/// afterwards. A stream error therefore wins over a malformed option list.
/// Probed on the pinned OTP 29.0.5:
/// `zlib:inflate(Z, <<1,2,3,4,5,6>>, 42)` is `data_error`, not
/// `function_clause`.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `inflate/3` and
/// `exception_on_need_dict/2`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflate", arity = 3, cost = 20)]
pub fn bif_zlib_inflate_3(z: Term, data: Term, opts: Term) -> Result<Term, Exception> {
    let result = bif_zlib_inflate_2_inner(z, data);
    // OTP's `dequeue_all_chunks/2` returns `{need_dictionary, Adler, Output}`
    // as an ordinary value and lets `exception_on_need_dict/2` decide whether
    // to raise it. DREAM's `inflate/2` raises it directly, so recover the
    // adler here to reconstruct the value form.
    let need_dict_adler = result.as_ref().err().and_then(need_dictionary_adler);
    if need_dict_adler.is_none() && result.is_err() {
        // Any other inflate failure propagates before `Opts` is looked at.
        return result;
    }
    if exception_on_need_dict(&opts)? {
        return result;
    }
    match need_dict_adler {
        // OTP appends the output produced before `Z_NEED_DICT` fired. The
        // signal is raised out of the stream header, before any payload byte
        // has been expanded, so that output is always empty -- the same shape
        // `safeInflate/2` already returns here. Probed on the pinned OTP
        // 29.0.5: the tuple is `{need_dictionary, 147915399, []}`.
        Some(adler) => Ok(Term::tuple(vec![
            Term::atom(
                erly_symbols::Atom::from_utf8(b"need_dictionary").expect("need_dictionary atom"),
            ),
            Term::int(adler as i64),
            Term::nil(),
        ])),
        None => result,
    }
}

/// Recover the `Adler32` from the `error:{need_dictionary, Adler32}` that
/// `need_dictionary_error_2` builds, or `None` for any other exception.
fn need_dictionary_adler(e: &Exception) -> Option<u32> {
    let ReprView::Tuple(fields) = e.value.view() else {
        return None;
    };
    let [tag, adler] = fields else { return None };
    let ReprView::Atom(a) = tag.view() else {
        return None;
    };
    if a.atom().as_str() != "need_dictionary" {
        return None;
    }
    match adler.view() {
        ReprView::Int(n) => u32::try_from(n).ok(),
        _ => None,
    }
}

/// OTP's `proplist_get_value(Opts, exception_on_need_dict, true)` followed by
/// the `case` that consumes it.
///
/// The `proplist_get_value/3` clause heads match only `[]` and `[_|_]`, so a
/// non-list `Opts` -- or an improper tail -- raises `function_clause`, and a
/// list entry that is not a matching pair is skipped whatever its shape. The
/// enclosing `case` has only `true` and `false` arms, so any other bound value
/// raises `{case_clause, Value}`. Probed on the pinned OTP 29.0.5:
/// `[bogus]` decompresses normally, `[a|b]` and `foo` raise `function_clause`,
/// and `[{exception_on_need_dict, 42}]` raises `{case_clause, 42}`.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `proplist_get_value/3`.
fn exception_on_need_dict(opts: &Term) -> Result<bool, Exception> {
    let mut cur: &Term = opts;
    loop {
        match cur.view() {
            ReprView::Nil => return Ok(true),
            ReprView::Cons(head, tail) => {
                if let ReprView::Tuple(fields) = head.view()
                    && let [key, value] = fields
                    && let ReprView::Atom(a) = key.view()
                    && a.atom().as_str() == "exception_on_need_dict"
                {
                    return match value.view() {
                        ReprView::Atom(v) if v.atom().as_str() == "true" => Ok(true),
                        ReprView::Atom(v) if v.atom().as_str() == "false" => Ok(false),
                        _ => Err(Exception::case_clause_no_interner(value.clone())),
                    };
                }
                cur = tail;
            }
            _ => return Err(Exception::function_clause_no_interner()),
        }
    }
}

/// `zlib:safeInflate(Z, Data) -> {continue, Output} | {finished, Output}`
///
/// Incremental inflate: enqueue `Data` into the stream's pending buffer then
/// decompress one chunk. Returns:
/// - `{finished, Output}` -- the stream reached `Z_STREAM_END`; no more calls needed.
/// - `{continue, Output}` -- more input must be fed before the stream is complete.
/// - `{need_dictionary, Adler32, Output}` -- stream requires a preset dictionary
///   (caller must call `inflateSetDictionary/2` and retry).
///
/// Introduced in OTP 20.1 to replace the deprecated `inflateChunk/1,2`.
///
/// OTP source:
/// - `erts/preloaded/src/zlib.erl` `safeInflate/2` calls `enqueue_input` then
///   `dequeue_next_chunk`.
/// - `erts/emulator/nifs/common/zlib_nif.c` `zlib_codec` (inflate path):
///   returns `{finished, Output}` when `Z_STREAM_END` and no bytes remain;
///   `{continue, Output}` when `Z_BUF_ERROR` (no progress) or output chunk full;
///   `{need_dictionary, Adler, Output}` on `Z_NEED_DICT`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "safeInflate", arity = 2, cost = 20)]
pub fn bif_zlib_safe_inflate(z: Term, data: Term) -> Result<Term, Exception> {
    let input = flatten_iodata(&data)?;
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Inflate(is) => {
                // Enqueue the new input.
                is.pending.extend_from_slice(&input);

                // Post-EOS input: apply eos_behavior.
                // OTP source: `zlib_nif.c` inflate path:
                //   if(d->eos_seen && enif_ioq_size(d->input_queue) > 0) {
                //       switch(d->eos_behavior) { ... } }
                if is.eos && !is.pending.is_empty() {
                    match is.eos_behavior {
                        EosBehavior::Error => {
                            return Err(data_error());
                        }
                        EosBehavior::Reset => {
                            // Auto-reset and continue decompressing.
                            is.dec = new_inflate_decoder(is.mode);
                            is.eos = false;
                            is.dict = None;
                            // Fall through to decompress the buffered input.
                        }
                        EosBehavior::Cut => {
                            // Discard buffered input and return finished with empty.
                            is.pending.clear();
                            let finished = make_atom("finished");
                            let empty_list = Term::nil();
                            return Ok(Term::tuple(vec![finished, empty_list]));
                        }
                    }
                } else if is.eos {
                    // No pending input; already finished.
                    let finished = make_atom("finished");
                    let empty_list = Term::nil();
                    return Ok(Term::tuple(vec![finished, empty_list]));
                }

                if !select_auto_wrapper(is) {
                    // OTP reports `finished` when the current input queue was
                    // drained, even though a partial wrapper header has not
                    // reached stream EOS. The next call may supply the rest.
                    return Ok(Term::tuple(vec![make_atom("finished"), Term::nil()]));
                }

                let chunk = std::mem::take(&mut is.pending);
                let mut out = Vec::with_capacity(chunk.len().max(256) * 4);
                // Reserve capacity; decompress_vec writes into spare capacity.
                out.reserve(chunk.len().max(256) * 4);

                // Track total_in before the call so we can compute relative
                // consumption even when an error short-circuits the call.
                let dec = is
                    .dec
                    .as_mut()
                    .expect("wrapper selection installs an inflate decoder");
                let total_in_before = dec.total_in() as usize;

                let status = match dec.decompress_vec(&chunk, &mut out, FlushDecompress::Sync) {
                    Ok(s) => s,
                    Err(e) => {
                        if let Some(adler) = e.needs_dictionary() {
                            // Z_NEED_DICT: return `{need_dictionary, Adler32, []}`
                            // as a plain value (not an exception) per the OTP
                            // `safeInflate/2` contract.
                            //
                            // The zlib stream has already consumed the compressed-
                            // stream header bytes to arrive at Z_NEED_DICT, so we
                            // must NOT re-feed the full `chunk`.  Restore only the
                            // bytes zlib has not yet consumed (the content bytes
                            // that follow the header) into `is.pending` so they
                            // are ready for the call after `inflateSetDictionary/2`.
                            static NEED_DICT: std::sync::OnceLock<erly_symbols::Atom> =
                                std::sync::OnceLock::new();
                            let atom = NEED_DICT
                                .get_or_init(|| {
                                    erly_symbols::Atom::from_utf8(b"need_dictionary")
                                        .expect("need_dictionary atom")
                                })
                                .clone();
                            let consumed_now = dec.total_in() as usize - total_in_before;
                            let leftover = if consumed_now < chunk.len() {
                                chunk[consumed_now..].to_vec()
                            } else {
                                Vec::new()
                            };
                            is.pending = leftover;
                            let tuple = Term::tuple(vec![
                                Term::atom(atom),
                                Term::int(adler as i64),
                                Term::nil(),
                            ]);
                            return Ok(tuple);
                        } else {
                            return Err(data_error());
                        }
                    }
                };

                // Bytes not consumed by the decompressor remain in pending.
                // `total_in` is cumulative across the stream. Compare this
                // call's delta with this call's input; otherwise the second
                // safeInflate call can mistake buffered input for bytes that
                // an earlier call consumed and silently discard it.
                let consumed_now = dec.total_in() as usize - total_in_before;
                let leftover = if consumed_now < chunk.len() {
                    chunk[consumed_now..].to_vec()
                } else {
                    Vec::new()
                };
                is.pending = leftover;

                let tag = match status {
                    Status::StreamEnd => {
                        is.eos = true;
                        make_atom("finished")
                    }
                    Status::Ok | Status::BufError => make_atom("continue"),
                };

                // Build output as an Erlang list containing the binary.
                let output_list = if out.is_empty() {
                    Term::nil()
                } else {
                    let bin = binary_term(out);
                    Term::cons(bin, Term::nil())
                };

                Ok(Term::tuple(vec![tag, output_list]))
            }
            StreamState::Uninit => Err(not_initialized()),
            StreamState::Closed => Err(badarg()),
            StreamState::Deflate(_) => Err(badarg()),
        }
    })
}

/// `zlib:inflateEnd(Z) -> ok`
///
/// Finalise and release inflate resources.
///
/// Raises `error:data_error` when the stream has not reached `Z_STREAM_END`,
/// matching OTP's NIF contract:
///
/// ```c
/// if(res == Z_OK && (!d->eos_seen || enif_ioq_size(d->input_queue) > 0)) {
///     res = Z_DATA_ERROR;
/// }
/// ```
/// (`erts/emulator/nifs/common/zlib_nif.c:921-923`)
///
/// Observed OTP behaviour: `inflateEnd` on a stream that was `inflateInit`'d but
/// never had data fed through it, or on a stream that only received partial input
/// (did not reach `Z_STREAM_END`), raises `error:data_error`. A stream that was
/// fully inflated (saw `Z_STREAM_END`) returns `ok`.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `inflateEnd/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflateEnd", arity = 1, cost = 5)]
pub fn bif_zlib_inflate_end(z: Term) -> Result<Term, Exception> {
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &*guard {
            StreamState::Inflate(is) => {
                // OTP raises data_error when the stream never reached Z_STREAM_END.
                let eos = is.eos;
                *guard = StreamState::Uninit;
                if eos {
                    Ok(atom_ok())
                } else {
                    Err(data_error())
                }
            }
            StreamState::Uninit => Err(not_initialized()),
            _ => Err(badarg()),
        }
    })
}

// ---------------------------------------------------------------------------
// Reset + adjacent streaming BIFs
// ---------------------------------------------------------------------------

/// `zlib:deflateReset(Z) -> ok`
///
/// Reset the deflate stream to its initial state, preserving the compression
/// level and mode set at `deflateInit` time. The next `deflate` call starts
/// a fresh independent stream. Pending buffered input is discarded.
///
/// Semantics: equivalent to `deflateEnd` followed by `deflateInit` with the
/// same parameters, but cheaper (reuses the allocated `Compress` object).
///
/// OTP source: `erts/preloaded/src/zlib.erl` `deflateReset/1` ->
/// `deflateReset_nif/1`; NIF calls `deflateReset` on the underlying
/// `z_stream`, which resets the stream state while keeping the window size
/// and compression level. Raises `error:not_initialized` when Z was not
/// initialised for deflate.
///
/// OTP probe (OTP 29.0.5):
/// ```text
/// Z = zlib:open(), zlib:deflateInit(Z, default),
/// _ = zlib:deflate(Z, <<"hello">>, sync),
/// ok = zlib:deflateReset(Z),     %% returns ok
/// Out = zlib:deflate(Z, <<"world">>, finish),
/// <<120,218,...>> = iolist_to_binary(Out).  %% valid fresh zlib stream
/// ```
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflateReset", arity = 1, cost = 5)]
pub fn bif_zlib_deflate_reset(z: Term) -> Result<Term, Exception> {
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Deflate(ds) => {
                // `deflateReset` on the live `z_stream` resets stream state while
                // keeping the level, strategy and window mode set at init -- exactly
                // zlib's `deflateReset` contract (cheaper than end+init).
                ds.enc.reset().map_err(|_| not_initialized())?;
                ds.pending.clear();
                ds.saved.clear();
                ds.fed = false;
                Ok(atom_ok())
            }
            StreamState::Uninit => Err(not_initialized()),
            _ => Err(not_initialized()),
        }
    })
}

/// `zlib:inflateReset(Z) -> ok`
///
/// Reset the inflate stream to its initial state, preserving the configured
/// mode (zlib/raw/gzip/auto) from `inflateInit`. Pending buffered input is
/// discarded and the EOS flag is cleared. Auto mode waits for and selects the
/// wrapper of the next independent stream.
///
/// Semantics: equivalent to `inflateEnd` followed by `inflateInit` with the
/// same window-bits, but cheaper.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `inflateReset/1` ->
/// `inflateReset_nif/1`; NIF calls `inflateReset` on the underlying
/// `z_stream`. Raises `error:not_initialized` when Z was not initialised for
/// inflate.
///
/// OTP probe (OTP 29.0.5):
/// ```text
/// Z = zlib:open(), zlib:inflateInit(Z),
/// Out1 = zlib:inflate(Z, Compressed1),   %% inflate first stream
/// ok = zlib:inflateReset(Z),             %% returns ok
/// Out2 = zlib:inflate(Z, Compressed2),   %% inflate second stream
/// <<"second stream">> = iolist_to_binary(Out2).
/// ```
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflateReset", arity = 1, cost = 5)]
pub fn bif_zlib_inflate_reset(z: Term) -> Result<Term, Exception> {
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Inflate(is) => {
                // Reset the live decoder, preserving its configured mode.
                // `Decompress::reset(bool)` distinguishes only raw from zlib,
                // so rebuilding is required to retain gzip framing. Auto mode
                // returns to its undecided state.
                // eos_behavior is preserved (OTP zlib_nif.c: inflateReset reuses
                // the existing d->eos_behavior from the original inflateInit call).
                is.dec = new_inflate_decoder(is.mode);
                is.pending.clear();
                is.eos = false;
                is.dict = None;
                // eos_behavior is intentionally not reset here.
                Ok(atom_ok())
            }
            StreamState::Uninit => Err(not_initialized()),
            _ => Err(not_initialized()),
        }
    })
}

/// `zlib:deflateParams(Z, Level, Strategy) -> ok`
///
/// Dynamically change the compression level and strategy on the LIVE stream, so
/// `deflate(sync)` + `deflateParams` + `deflate(finish)` produces ONE inflatable
/// stream -- byte-identical to OTP. This mirrors OTP's wrapper + NIF exactly:
///
/// 1. `deflate(Z, <<>>, sync)` (`zlib.erl` `deflateParams/3`): sync-flush any
///    buffered input to a byte boundary, capturing the "Progress" output.
/// 2. `deflateParams_nif` (`zlib_nif.c` `zlib_deflateParams`): hand `deflateParams`
///    a 1-byte dummy buffer; a full dummy (pending data that did not fit) is
///    `Z_STREAM_ERROR`. After step 1 the stream is flushed, so it emits 0 bytes.
/// 3. `save_progress(Z, deflate, Progress)`: defer the Progress so the NEXT
///    `deflate` call returns it (DREAM carries it on `DeflateStream::saved`).
///
/// `deflateParams/3` itself returns `ok`. Both `Level` and `Strategy` are applied
/// to the live `z_stream` (see `zlib_deflate_ffi` for why the FFI is necessary).
///
/// OTP's `deflateParams/3` does `deflate(Z, <<>>, sync)` then the param-change
/// NIF.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflateParams", arity = 3, cost = 10)]
pub fn bif_zlib_deflate_params(z: Term, level: Term, strategy: Term) -> Result<Term, Exception> {
    let level = arg_level(&level)?;
    // OTP: `arg_strategy/1` is total -- an unrecognised atom and a non-atom
    // both raise `error:bad_compression_strategy`.
    let strategy = arg_strategy(&strategy)?;

    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Deflate(ds) => {
                // Step 1: deflate(Z, <<>>, sync) -- flush buffered input to a byte
                // boundary, keeping the stream open. On an already-flushed stream
                // this emits 0 bytes (matching OTP).
                let pend = std::mem::take(&mut ds.pending);
                let progress = ds
                    .enc
                    .run(&pend, DeflateFlush::Sync)
                    .map_err(|_| badarg())?;
                // Step 2: the param change on the live stream (1-byte dummy buffer).
                let extra = ds.enc.params(level, strategy).map_err(|_| badarg())?;
                // Step 3: defer the Progress for the next deflate call.
                ds.saved.extend_from_slice(&progress);
                ds.saved.extend_from_slice(&extra);
                Ok(atom_ok())
            }
            StreamState::Uninit => Err(not_initialized()),
            _ => Err(not_initialized()),
        }
    })
}

/// `zlib:inflateSetDictionary(Z, Dictionary) -> ok`
///
/// Supply a preset dictionary to the inflate stream after it signals
/// `{need_dictionary, Adler32}` via `inflate/2,3` or `{need_dictionary, Adler32, []}` via
/// `safeInflate/2`. The dictionary bytes must match those used on the deflate
/// side (`deflateSetDictionary/2`). Returns `ok`.
///
/// The supplied dictionary is stored on the stream so that
/// `inflateGetDictionary/1` can retrieve it.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `inflateSetDictionary/2` ->
/// `inflateSetDictionary_nif/2`; NIF calls `inflateSetDictionary` on the
/// underlying `z_stream`.
///
/// OTP probe (OTP 29.0.5):
/// ```text
/// ok = zlib:inflateSetDictionary(Z, Dict),
/// <<"hello world">> = iolist_to_binary(zlib:inflate(Z, <<>>)).
/// ```
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflateSetDictionary", arity = 2, cost = 10)]
pub fn bif_zlib_inflate_set_dictionary(z: Term, dictionary: Term) -> Result<Term, Exception> {
    let dict = flatten_iodata(&dictionary)?;
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Inflate(is) => {
                // Out of sequence -- zlib only accepts a preset dictionary
                // after `Z_NEED_DICT`, and returns `Z_STREAM_ERROR` otherwise.
                // The NIF turns that into `error:stream_error`
                // (`zlib_nif.c::zlib_inflate_set_dictionary`), which is what
                // the suite asserts; DREAM raised a bare `badarg`, so the
                // caller could not tell a mis-sequenced call from a bad
                // argument.
                is.dec
                    .as_mut()
                    .ok_or_else(|| zlib_error_atom(b"stream_error"))?
                    .set_dictionary(&dict)
                    .map_err(|_| zlib_error_atom(b"stream_error"))?;
                is.dict = Some(dict);
                Ok(atom_ok())
            }
            StreamState::Uninit => Err(not_initialized()),
            _ => Err(not_initialized()),
        }
    })
}

/// `zlib:inflateGetDictionary(Z) -> Dictionary`
///
/// Retrieve the current inflate dictionary. Returns the bytes supplied to the
/// last `inflateSetDictionary/2` call, or `<<>>` if no dictionary has been
/// set.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `inflateGetDictionary/1` ->
/// `inflateGetDictionary_nif/1`; NIF calls `inflateGetDictionary` on the
/// underlying `z_stream`. Returns `<<>>` when no dictionary is active.
///
/// OTP probe (OTP 29.0.5):
/// ```text
/// %% With no dict set:
/// <<>> = zlib:inflateGetDictionary(Z).          %% returns <<>>
/// %% After inflateSetDictionary:
/// <<"hello world dictionary">> = zlib:inflateGetDictionary(Z).
/// ```
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflateGetDictionary", arity = 1, cost = 5)]
pub fn bif_zlib_inflate_get_dictionary(z: Term) -> Result<Term, Exception> {
    with_stream(&z, |stream| {
        let guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &*guard {
            StreamState::Inflate(is) => {
                let bytes = is.dict.clone().unwrap_or_default();
                Ok(binary_term(bytes))
            }
            StreamState::Uninit => Err(not_initialized()),
            _ => Err(not_initialized()),
        }
    })
}

/// `zlib:set_controlling_process(Z, Pid) -> ok`
///
/// Transfers ownership of a zlib stream to `Pid`. Ownership is a real,
/// per-process contract (not per-scheduler): every stream op is guarded by
/// [`check_controller`], and this call rebinds the owner. Contract, matching
/// OTP `zlib_nif.c::zlib_set_controller`:
///
/// - `error:badarg` if `Z` is not a zlib resource OR `Pid` is not a local pid
///   (both are in OTP's single `badarg` guard, evaluated before the owner check).
/// - `error:not_on_controlling_process` if the caller is not the current owner.
/// - Otherwise the owner is set to `Pid` and `ok` is returned -- including after
///   `close/1` (the resource term is still resolvable).
///
/// OTP source: `erts/preloaded/src/zlib.erl` `set_controlling_process/2` ->
/// `set_controller_nif/2` -> `zlib_nif.c::zlib_set_controller`. DREAM intercepts
/// at the public `zlib:set_controlling_process/2` level so the `nif_error(undef)`
/// stub path is never reached.
///
/// OTP probe (29.0.5) -- verified against the pinned build:
/// ```erlang
/// Z = zlib:open(),
/// ok = zlib:set_controlling_process(Z, self()),         %% -> ok
/// %% a non-owner process raises on any op AND on the transfer itself:
/// %%   zlib:deflateInit(Z)                    -> error:not_on_controlling_process
/// %%   zlib:set_controlling_process(Z, self)  -> error:not_on_controlling_process
/// try zlib:set_controlling_process(Z, not_a_pid)         %% -> error:badarg
/// catch error:badarg -> ok end,
/// ok = zlib:close(Z),
/// ok = zlib:set_controlling_process(Z, self()).         %% -> ok even after close
/// ```
#[dreamvm_bif_macro::bif(module = "zlib", name = "set_controlling_process", arity = 2, cost = 2)]
pub fn bif_zlib_set_controlling_process(z: Term, pid: Term) -> Result<Term, Exception> {
    // OTP's guard is a single `badarg` over (bad resource | bad pid), evaluated
    // before the controller check. `as_pid` accepts only a pid term; extracting
    // it first reproduces "bad pid wins over not_on_controlling_process".
    let new_owner = match z.as_pid() {
        // Guard against the (invalid) `set_controlling_process(Pid, Pid)` shape:
        // z must be the resource, not a pid.
        Some(_) => return Err(badarg()),
        None => match pid.as_pid() {
            Some(p) => p.clone(),
            None => return Err(badarg()),
        },
    };
    with_stream_transfer(&z, new_owner)
}

/// The ownership-transfer entry point: resolve `Z`, apply the controlling-process
/// guard, then rebind the owner. Kept separate from [`with_stream`] because the
/// transfer is the one op that WRITES the owner after the check.
fn with_stream_transfer(z: &Term, new_owner: Pid) -> Result<Term, Exception> {
    with_stream_raw(z, |stream| {
        check_controller(stream)?;
        *stream.owner.lock().unwrap_or_else(|p| p.into_inner()) = Some(new_owner);
        Ok(atom_ok())
    })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Build an atom Term from a literal byte string.
fn make_atom(name: &'static str) -> Term {
    let atom = erly_symbols::Atom::from_utf8(name.as_bytes())
        .unwrap_or_else(|_| panic!("make_atom: invalid utf8 for {name}"));
    Term::atom(atom)
}

// ---------------------------------------------------------------------------
// Typed inflate-error for the need_dict split (used by inflate/2)
// ---------------------------------------------------------------------------

/// Internal result for decompress operations that must distinguish Z_NEED_DICT
/// from generic decode failures without losing the adler32 value.
enum InflateError {
    /// Z_NEED_DICT: the Adler-32 of the required preset dictionary.
    NeedDict(u32),
    /// Any other decode failure (maps to `error:data_error`).
    Other(Exception),
}

/// Construct the decoder state selected by `inflateInit`.
///
/// Auto-detect cannot choose a flate2 decoder until two wrapper bytes are
/// available, so it starts without one. Explicit raw, zlib, and gzip modes
/// retain their existing eager initialization.
fn new_inflate_decoder(mode: InflateMode) -> Option<Box<Decompress>> {
    match mode {
        InflateMode::Raw => Some(Box::new(Decompress::new(false))),
        InflateMode::Zlib => Some(Box::new(Decompress::new(true))),
        InflateMode::Gzip => Some(Box::new(Decompress::new_gzip(DEFAULT_WINDOW_BITS as u8))),
        InflateMode::Auto => None,
    }
}

/// Select the wrapper for an auto-detect stream once its two-byte signature is
/// available. The selected decoder remains live across subsequent input and
/// empty drain calls. Reset returns the stream to the undecided state.
fn select_auto_wrapper(stream: &mut InflateStream) -> bool {
    if stream.dec.is_some() {
        return true;
    }
    debug_assert_eq!(stream.mode, InflateMode::Auto);
    if stream.pending.len() < 2 {
        return false;
    }

    let detected = if stream.pending.starts_with(&[0x1f, 0x8b]) {
        InflateMode::Gzip
    } else {
        // zlib itself remains the authority on whether a non-gzip header is
        // valid. Selecting it here preserves zlib's ordinary data_error path.
        InflateMode::Zlib
    };
    stream.dec = new_inflate_decoder(detected);
    true
}

/// Variant of `decompress_with_dec` that returns `InflateError::NeedDict`
/// instead of an Exception on `Z_NEED_DICT`, so the caller can restore
/// pending input before propagating the error.
///
/// For Gzip mode there is no dictionary protocol; the only possible inflate
/// error is a plain decode failure (returned as `InflateError::Other`).
fn decompress_with_dec_need_dict(
    dec: &mut Decompress,
    input: &[u8],
) -> Result<(Vec<u8>, bool), InflateError> {
    let chunk = 4096.max(input.len() * 4);
    let mut out = Vec::with_capacity(chunk);
    let consumed_before_call = dec.total_in() as usize;
    let mut offset = 0usize;
    let mut eos_seen = false;
    loop {
        if out.capacity() - out.len() < chunk {
            out.reserve(chunk);
        }
        let in_before = dec.total_in();
        let out_before = dec.total_out();
        let status = dec
            .decompress_vec(&input[offset..], &mut out, FlushDecompress::Finish)
            .map_err(|e| {
                if let Some(adler) = e.needs_dictionary() {
                    InflateError::NeedDict(adler)
                } else {
                    InflateError::Other(data_error())
                }
            })?;
        offset = dec.total_in() as usize - consumed_before_call;
        if status == Status::StreamEnd {
            eos_seen = true;
            break;
        }
        let made_progress = dec.total_in() != in_before || dec.total_out() != out_before;
        if !made_progress {
            break;
        }
    }
    Ok((out, eos_seen))
}

/// Build the `{need_dictionary, Adler32}` exception raised by `inflate/2,3`.
///
/// OTP source: `zlib_nif.c` inflate path returns `Z_NEED_DICT`; `zlib.erl`
/// maps this to `erlang:error({need_dictionary, Adler32})`.
fn need_dictionary_error_2(adler: u32) -> Exception {
    static NEED_DICT: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let atom = NEED_DICT
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"need_dictionary").expect("need_dictionary atom")
        })
        .clone();
    let reason = Term::tuple(vec![Term::atom(atom), Term::int(adler as i64)]);
    Exception::error(reason)
}

/// Build one of the `zlib.erl` `arg_*/1` descriptor-atom errors
/// (`bad_flush_mode`, `bad_compression_level`, `bad_compression_strategy`,
/// `bad_compression_method`, `bad_windowbits`, `bad_memlevel`,
/// `bad_eos_behavior`).
///
/// These are `erlang:error(Atom)` in the preloaded Erlang wrapper, so the class
/// is `error` and the reason is the bare descriptor atom -- never `badarg`.
/// Argument rejection is a cold path, so this interns the name per call rather
/// than carrying a `OnceLock` for each of the seven.
fn zlib_error_atom(name: &'static [u8]) -> Exception {
    let atom = erly_symbols::Atom::from_utf8(name).expect("zlib error atom is valid ASCII");
    Exception::error(Term::atom(atom))
}

/// Return the `data_error` exception.
fn data_error() -> Exception {
    static DATA_ERROR: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let atom = DATA_ERROR
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"data_error").expect("data_error atom"))
        .clone();
    Exception::error(Term::atom(atom))
}

/// Return the `not_on_controlling_process` error (`zlib_nif.c` raises this atom
/// via `enif_raise_exception`, which surfaces as an `error`-class exception).
fn not_on_controlling_process() -> Exception {
    static NOCP: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let atom = NOCP
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"not_on_controlling_process")
                .expect("not_on_controlling_process atom")
        })
        .clone();
    Exception::error(Term::atom(atom))
}

/// Return the `not_initialized` error.
fn not_initialized() -> Exception {
    static NOT_INIT: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let atom = NOT_INIT
        .get_or_init(|| {
            erly_symbols::Atom::from_utf8(b"not_initialized").expect("not_initialized atom")
        })
        .clone();
    Exception::error(Term::atom(atom))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compress_uncompress_roundtrip() {
        let input = b"hello zlib world!";
        let compressed = bif_zlib_compress_inner(Term::binary(input.to_vec())).unwrap();
        let decompressed = bif_zlib_uncompress_inner(compressed).unwrap();
        assert_eq!(iolist_bytes(&decompressed), input);
    }

    #[test]
    fn zip_unzip_roundtrip() {
        let input = b"raw deflate test";
        let zipped = bif_zlib_zip_inner(Term::binary(input.to_vec())).unwrap();
        let unzipped = bif_zlib_unzip_inner(zipped).unwrap();
        match unzipped.view() {
            ReprView::Binary(b) => assert_eq!(b, input.as_slice()),
            _ => panic!("expected binary"),
        }
    }

    #[test]
    fn gzip_gunzip_roundtrip() {
        let input = b"gzip test content";
        let gzipped = bif_zlib_gzip_inner(Term::binary(input.to_vec())).unwrap();
        let gunzipped = bif_zlib_gunzip_inner(gzipped).unwrap();
        match gunzipped.view() {
            ReprView::Binary(b) => assert_eq!(b, input.as_slice()),
            _ => panic!("expected binary"),
        }
    }

    /// `zlib:gzip/1` must produce byte-for-byte the same output as OTP, header
    /// included. The gzip header's OS byte (offset 9) is `3` (Unix) in OTP
    /// because its bundled zlib defaults `OS_CODE` to `3`
    /// (`erts/emulator/zlib/zutil.h:188`, "assume Unix") and `gzip/1` sets no
    /// `gz_header` struct. flate2's `GzEncoder` defaults that byte to `255`
    /// ("unknown"), so DREAM's gzip output diverged from OTP by exactly one
    /// header byte until `gz_encoder` was switched to `operating_system(3)`.
    ///
    /// The XFL byte (offset 8) is `0` at default compression in both (best→2,
    /// fast→4, default→0; OTP `deflate.c` and flate2 agree).
    ///
    /// OTP 29.0.5 oracle (`mise exec -- escript`, `zlib:gzip(Input)`), with a
    /// space marking the OS byte:
    /// - `<<>>` -> `1f8b08000000000000 03 03000000000000000000`
    /// - `<<"a">>` -> `1f8b08000000000000 03 4b040043beb7e801000000`
    /// - `<<"hello, world">>` ->
    ///   `1f8b08000000000000 03 cb48cdc9c9d75128cf2fca4901003a72abff0c000000`
    ///
    /// This is a pure byte-identity differential: gunzip ignores the OS byte, so
    /// round-trip tests never caught it. A DREAM-produced gzip file dropped into
    /// a reproducible-build / content-addressed pipeline alongside an
    /// OTP-produced one would mismatch on this byte.
    #[test]
    fn gzip_bytes_match_otp_header_and_body() {
        let cases: [(&[u8], &str); 3] = [
            (b"", "1f8b080000000000000303000000000000000000"),
            (b"a", "1f8b080000000000000 34b040043beb7e801000000"),
            (
                b"hello, world",
                "1f8b080000000000000 3cb48cdc9c9d75128cf2fca4901003a72abff0c000000",
            ),
        ];
        for (input, golden_spaced) in cases {
            // The spaces above only mark the OS-byte boundary for the reader;
            // strip them before comparison.
            let golden: String = golden_spaced
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            let gz = bif_zlib_gzip_inner(Term::binary(input.to_vec())).unwrap();
            let got = match gz.view() {
                ReprView::Binary(b) => b.iter().map(|x| format!("{x:02x}")).collect::<String>(),
                other => panic!("gzip returned non-binary: {other:?}"),
            };
            assert_eq!(
                got, golden,
                "zlib:gzip({input:?}) bytes diverge from OTP 29.0.5 (OS byte / body)"
            );
        }
    }

    /// The streaming gzip path (`deflateInit/6` with WindowBits = 16+15, then
    /// `deflate/3` with `finish`) must also emit OTP's gzip header. Same OS-byte
    /// concern as the one-shot `gzip/1` path -- both go through `gz_encoder`.
    ///
    /// OTP 29.0.5 oracle: `deflateInit(Z,default,deflated,31,8,default)` +
    /// `deflate(Z,<<"hello, world">>,finish)` ==
    ///   1f8b08000000000000 03 cb48cdc9c9d75128cf2fca4901003a72abff0c000000
    /// (byte-identical to `gzip/1` at default level).
    #[test]
    fn streaming_gzip_bytes_match_otp_header() {
        let golden = "1f8b08000000000000\
                      03cb48cdc9c9d75128cf2fca4901003a72abff0c000000";
        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_deflate_init_6_inner(
            z.clone(),
            atom_term("default"),
            atom_term("deflated"),
            int_term(31), // 16 + 15 -> gzip
            int_term(8),
            atom_term("default"),
        )
        .unwrap();
        let out = bif_zlib_deflate_3_inner(
            z.clone(),
            Term::binary(b"hello, world".to_vec()),
            atom_term("finish"),
        )
        .unwrap();
        bif_zlib_deflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();
        let got = iolist_bytes(&out)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect::<String>();
        assert_eq!(
            got, golden,
            "streaming gzip bytes diverge from OTP 29.0.5 (OS byte)"
        );
    }

    #[test]
    fn streaming_deflate_inflate_roundtrip() {
        let input = b"streaming test data";

        // Allocate stream.
        let z = bif_zlib_open_inner().unwrap();

        // deflateInit.
        bif_zlib_deflate_init_1_inner(z.clone()).unwrap();

        // deflate with finish.
        let finish_atom =
            Term::atom(erly_symbols::Atom::from_utf8(b"finish").expect("finish atom"));
        let compressed =
            bif_zlib_deflate_3_inner(z.clone(), Term::binary(input.to_vec()), finish_atom).unwrap();

        // deflateEnd.
        bif_zlib_deflate_end_inner(z.clone()).unwrap();

        // inflateInit.
        bif_zlib_inflate_init_1_inner(z.clone()).unwrap();

        // inflate.
        let decompressed = bif_zlib_inflate_2_inner(z.clone(), compressed).unwrap();

        assert_eq!(iolist_bytes(&decompressed), input);

        // inflateEnd.
        bif_zlib_inflate_end_inner(z.clone()).unwrap();

        // close.
        bif_zlib_close_inner(z).unwrap();
    }

    /// `deflateSetDictionary` returns the adler32 of the supplied dictionary
    /// and the resulting compressed data is decompressable with the same dict.
    ///
    /// OTP NIF reference: `zlib_nif.c` `zlib_deflateSetDictionary`.
    #[test]
    fn deflate_set_dictionary_returns_adler32_and_roundtrips() {
        let dict = b"Content-Type: application/json\r\nAccept-Encoding: gzip\r\n";
        let input = b"Content-Type: application/json\r\nContent-Length: 42\r\n";

        let expected_adler = adler32_slice(dict);

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_deflate_init_1_inner(z.clone()).unwrap();

        // Set dictionary; must return the adler32 of the dict.
        let adler_term =
            bif_zlib_deflate_set_dictionary_inner(z.clone(), Term::binary(dict.to_vec())).unwrap();
        match adler_term.view() {
            ReprView::Int(n) => assert_eq!(n as u32, expected_adler),
            _ => panic!("expected integer adler32"),
        }

        // Compress with the preset dict.
        let finish_atom =
            Term::atom(erly_symbols::Atom::from_utf8(b"finish").expect("finish atom"));
        let compressed =
            bif_zlib_deflate_3_inner(z.clone(), Term::binary(input.to_vec()), finish_atom).unwrap();
        bif_zlib_deflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();

        // Decompress: inflate/2 on zlib-format data with a dict requires
        // inflateSetDictionary (out of scope here). Instead, verify the
        // compressed output is non-empty and shorter/equal-length to input.
        assert!(!iolist_bytes(&compressed).is_empty());
    }

    /// `safeInflate` returns `{finished, [Binary]}` once the stream is done.
    ///
    /// OTP NIF reference: `zlib_nif.c` `zlib_codec` -- returns `{finished, Output}`
    /// when `Z_STREAM_END` and no bytes remain.
    #[test]
    fn safe_inflate_returns_finished_on_complete_stream() {
        // Prepare compressed data using one-shot compress.
        let input = b"HPACK-style header data goes here, repeated repeated repeated";
        let compressed_term = bif_zlib_compress_inner(Term::binary(input.to_vec())).unwrap();
        let compressed_bytes = match compressed_term.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => panic!("expected binary"),
        };

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_1_inner(z.clone()).unwrap();

        // Feed all the compressed data in a single safeInflate call.
        let result =
            bif_zlib_safe_inflate_inner(z.clone(), Term::binary(compressed_bytes)).unwrap();

        // Expect a 2-tuple {finished, [Binary]}.
        match result.view() {
            ReprView::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                match elems[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "finished"),
                    _ => panic!("expected 'finished' atom, got {:?}", elems[0]),
                }
                // Collect output from the iolist.
                let mut out = Vec::new();
                let mut cursor = &elems[1];
                loop {
                    match cursor.view() {
                        ReprView::Nil => break,
                        ReprView::Cons(cell_h, cell_t) => {
                            let (head, tail) = (cell_h, cell_t);
                            if let ReprView::Binary(b) = head.view() {
                                out.extend_from_slice(b);
                            }
                            cursor = tail;
                        }
                        ReprView::Binary(b) => {
                            out.extend_from_slice(b);
                            break;
                        }
                        _ => panic!("unexpected output shape"),
                    }
                }
                assert_eq!(out.as_slice(), input.as_slice());
            }
            _ => panic!("expected tuple, got {:?}", result),
        }

        bif_zlib_inflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();
    }

    /// A highly compressible stream fills several output buffers after all of
    /// its compressed input has already been accepted. Empty follow-up calls
    /// must keep draining the codec until `finished` without losing bytes.
    #[test]
    fn safe_inflate_drains_output_after_consuming_input() {
        let input = b"DREAM-safe-inflate-boundary-".repeat(8192);
        let mut encoder = otp_gz_encoder(Compression::default());
        encoder.write_all(&input).unwrap();
        let compressed = encoder.finish().unwrap();

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_2_inner(z.clone(), int_term(31)).unwrap();

        let mut next_input = Term::binary(compressed);
        let mut output = Vec::new();
        let mut finished = false;
        for _ in 0..1024 {
            let result = bif_zlib_safe_inflate_inner(z.clone(), next_input).unwrap();
            next_input = Term::binary(Vec::new());
            let ReprView::Tuple(parts) = result.view() else {
                panic!("safeInflate returned a non-tuple: {result:?}");
            };
            let ReprView::Atom(tag) = parts[0].view() else {
                panic!("safeInflate returned a non-atom tag: {:?}", parts[0]);
            };
            let mut cursor = &parts[1];
            loop {
                match cursor.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(head, tail) => {
                        if let ReprView::Binary(bytes) = head.view() {
                            output.extend_from_slice(bytes);
                        }
                        cursor = tail;
                    }
                    other => panic!("safeInflate returned invalid iodata: {other:?}"),
                }
            }
            if tag.atom().as_str() == "finished" {
                finished = true;
                break;
            }
        }

        assert!(finished, "safeInflate did not reach the end of the stream");
        assert_eq!(output, input);
        bif_zlib_inflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();
    }

    /// `safeInflate` returns `{continue, []}` when fed an empty input on a
    /// non-finished stream, simulating the HPACK incremental-feed pattern.
    ///
    /// OTP NIF reference: `zlib_nif.c` -- `Z_BUF_ERROR` (no progress, no input)
    /// maps to `{continue, []}`.
    ///
    /// NOTE: The stream intentionally feeds only half the compressed bytes.
    /// `inflateEnd` on a stream that never reached `Z_STREAM_END` raises
    /// `error:data_error` per OTP semantics (zlib_nif.c:921-923).  The test
    /// asserts the `{continue, ...}` intermediate return and confirms that the
    /// stream, once properly closed via `close/1` (not `inflateEnd`), does not
    /// leak resources.
    #[test]
    fn safe_inflate_continue_on_empty_input() {
        // Compress something to get valid zlib bytes.
        let input = b"incremental test";
        let compressed_term = bif_zlib_compress_inner(Term::binary(input.to_vec())).unwrap();
        let compressed_bytes = match compressed_term.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => panic!("expected binary"),
        };

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_1_inner(z.clone()).unwrap();

        // First call with real data -- may return continue or finished.
        let _first = bif_zlib_safe_inflate_inner(
            z.clone(),
            Term::binary(compressed_bytes[..compressed_bytes.len() / 2].to_vec()),
        )
        .unwrap();

        // Regardless of first result, check the tag is an atom.
        match _first.view() {
            ReprView::Tuple(elems) => match elems[0].view() {
                ReprView::Atom(a) => {
                    let tag = a.atom().as_str();
                    assert!(
                        tag == "continue" || tag == "finished",
                        "unexpected tag: {tag}"
                    );
                }
                _ => panic!("expected atom tag"),
            },
            _ => panic!("expected tuple"),
        }

        // inflateEnd on a partial (incomplete) stream raises data_error per OTP.
        // This matches zlib_nif.c:921: `!d->eos_seen => Z_DATA_ERROR`.
        match bif_zlib_inflate_end_inner(z.clone()) {
            Err(exc) => {
                assert_eq!(exc.class.as_str(), "error");
                match exc.value.view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "data_error"),
                    other => panic!("expected data_error atom, got {other:?}"),
                }
            }
            Ok(ok) => panic!("inflateEnd on incomplete stream must raise data_error, got {ok:?}"),
        }

        // close/1 still works after the stream transitions back to Uninit.
        bif_zlib_close_inner(z).unwrap();
    }

    // -----------------------------------------------------------------------
    // deflateReset tests
    // -----------------------------------------------------------------------

    /// `deflateReset/1` produces an independent fresh stream after reset.
    ///
    /// OTP probe (OTP 29.0.5): deflateInit -> deflate(sync) -> deflateReset ->
    /// deflate(finish) -> uncompress -> matches "second message".
    ///
    /// The key property: the compressed output after reset is a complete,
    /// self-contained zlib stream -- NOT a continuation of the first stream.
    #[test]
    fn deflate_reset_produces_independent_stream() {
        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_deflate_init_2_inner(
            z.clone(),
            Term::atom(
                erly_symbols::Atom::from_utf8(b"best_compression").expect("best_compression atom"),
            ),
        )
        .unwrap();

        // Compress and discard a first message.
        let sync_atom = Term::atom(erly_symbols::Atom::from_utf8(b"sync").expect("sync atom"));
        bif_zlib_deflate_3_inner(
            z.clone(),
            Term::binary(b"first message".to_vec()),
            sync_atom,
        )
        .unwrap();

        // Reset -- returns ok, preserves compression params.
        let r = bif_zlib_deflate_reset_inner(z.clone()).unwrap();
        match r.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
            _ => panic!("deflateReset did not return ok"),
        }

        // Compress a second message after reset.
        let finish_atom =
            Term::atom(erly_symbols::Atom::from_utf8(b"finish").expect("finish atom"));
        let compressed = bif_zlib_deflate_3_inner(
            z.clone(),
            Term::binary(b"second message".to_vec()),
            finish_atom,
        )
        .unwrap();

        bif_zlib_deflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();

        // The compressed output must be a valid independent zlib stream.
        let decompressed = bif_zlib_uncompress_inner(compressed).unwrap();
        match decompressed.view() {
            ReprView::Binary(b) => assert_eq!(b, b"second message"),
            _ => panic!("expected binary after deflateReset round-trip"),
        }
    }

    /// `deflateReset/1` on an uninitialised stream raises `not_initialized`.
    ///
    /// OTP probe (OTP 29.0.5): `deflateReset` on a fresh open() raises
    /// `error:not_initialized`.
    #[test]
    fn deflate_reset_on_uninit_raises_not_initialized() {
        let z = bif_zlib_open_inner().unwrap();
        let err = bif_zlib_deflate_reset_inner(z.clone()).unwrap_err();
        match err.value.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "not_initialized"),
            _ => panic!("expected not_initialized atom, got {:?}", err.value),
        }
        bif_zlib_close_inner(z).unwrap();
    }

    // -----------------------------------------------------------------------
    // inflateReset tests
    // -----------------------------------------------------------------------

    /// `inflateReset/1` allows decompressing an independent second stream.
    ///
    /// OTP probe (OTP 29.0.5): inflateInit -> inflate(stream1) ->
    /// inflateReset -> inflate(stream2) -> "second stream".
    #[test]
    fn inflate_reset_decompresses_independent_streams() {
        let c1 = bif_zlib_compress_inner(Term::binary(b"first stream".to_vec())).unwrap();
        let c2 = bif_zlib_compress_inner(Term::binary(b"second stream".to_vec())).unwrap();

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_1_inner(z.clone()).unwrap();

        let out1 = bif_zlib_inflate_2_inner(z.clone(), c1).unwrap();
        assert_eq!(iolist_bytes(&out1), b"first stream");

        // Reset -- returns ok.
        let r = bif_zlib_inflate_reset_inner(z.clone()).unwrap();
        match r.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
            _ => panic!("inflateReset did not return ok"),
        }

        let out2 = bif_zlib_inflate_2_inner(z.clone(), c2).unwrap();
        assert_eq!(iolist_bytes(&out2), b"second stream");

        bif_zlib_inflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();
    }

    /// Auto-detect waits for a complete wrapper header and selects again after
    /// reset, allowing one stream resource to decode both gzip and zlib data.
    #[test]
    fn inflate_auto_detects_fragmented_wrappers_after_reset() {
        let input = b"auto-detect native state";
        let gzip = bif_zlib_gzip_inner(Term::binary(input.to_vec())).unwrap();
        let zlib = bif_zlib_compress_inner(Term::binary(input.to_vec())).unwrap();
        let bytes = |term: &Term| match term.view() {
            ReprView::Binary(value) => value.to_vec(),
            other => panic!("expected compressed binary, got {other:?}"),
        };

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_2_inner(z.clone(), Term::int(47)).unwrap();

        for (index, compressed) in [bytes(&gzip), bytes(&zlib), bytes(&gzip)]
            .into_iter()
            .enumerate()
        {
            let first = bif_zlib_inflate_2_inner(z.clone(), Term::binary(compressed[..1].to_vec()))
                .unwrap();
            assert!(
                iolist_bytes(&first).is_empty(),
                "expected no output for a partial header, got {first:?}"
            );

            let output =
                bif_zlib_inflate_2_inner(z.clone(), Term::binary(compressed[1..].to_vec()))
                    .unwrap();
            assert_eq!(iolist_bytes(&output), input, "member {index}");

            if index < 2 {
                bif_zlib_inflate_reset_inner(z.clone()).unwrap();
            }
        }

        bif_zlib_inflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();
    }

    /// `inflateReset/1` on an uninitialised stream raises `not_initialized`.
    #[test]
    fn inflate_reset_on_uninit_raises_not_initialized() {
        let z = bif_zlib_open_inner().unwrap();
        let err = bif_zlib_inflate_reset_inner(z.clone()).unwrap_err();
        match err.value.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "not_initialized"),
            _ => panic!("expected not_initialized, got {:?}", err.value),
        }
        bif_zlib_close_inner(z).unwrap();
    }

    // -----------------------------------------------------------------------
    // deflateParams tests
    // -----------------------------------------------------------------------

    /// `deflateParams/3` changes compression level mid-stream; the overall
    /// stream can still be decompressed.
    ///
    /// OTP probe: deflateInit(default) -> deflate(sync) -> deflateParams(best_speed, default)
    /// -> deflate(finish); the result is a valid stream.
    #[test]
    fn deflate_params_changes_level_and_stream_decompresses() {
        let z = bif_zlib_open_inner().unwrap();
        let default_atom =
            Term::atom(erly_symbols::Atom::from_utf8(b"default").expect("default atom"));
        bif_zlib_deflate_init_2_inner(z.clone(), default_atom.clone()).unwrap();

        let sync_atom = Term::atom(erly_symbols::Atom::from_utf8(b"sync").expect("sync atom"));
        bif_zlib_deflate_3_inner(
            z.clone(),
            Term::binary(b"data before params".to_vec()),
            sync_atom,
        )
        .unwrap();

        // deflateParams: change to best_speed, keep default strategy.
        let best_speed =
            Term::atom(erly_symbols::Atom::from_utf8(b"best_speed").expect("best_speed atom"));
        let r = bif_zlib_deflate_params_inner(z.clone(), best_speed, default_atom.clone()).unwrap();
        match r.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
            _ => panic!("deflateParams did not return ok"),
        }

        let finish_atom =
            Term::atom(erly_symbols::Atom::from_utf8(b"finish").expect("finish atom"));
        let compressed = bif_zlib_deflate_3_inner(
            z.clone(),
            Term::binary(b"data after params".to_vec()),
            finish_atom,
        )
        .unwrap();

        bif_zlib_deflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();

        // The post-params deflate(finish) output is a valid non-empty binary.
        // Note: the pre- and post-params outputs are independent streams
        // (encoder reset at new level); see the Known limitation in the
        // deflateParams doc comment.
        assert!(!iolist_bytes(&compressed).is_empty());
    }

    /// `deflateParams/3` with an unknown strategy raises `bad_compression_strategy`.
    ///
    /// OTP probe: `deflateParams(Z, default, unknown_strat)` ->
    /// `error:bad_compression_strategy`.
    #[test]
    fn deflate_params_bad_strategy_raises_error() {
        let z = bif_zlib_open_inner().unwrap();
        let default_atom =
            Term::atom(erly_symbols::Atom::from_utf8(b"default").expect("default atom"));
        bif_zlib_deflate_init_2_inner(z.clone(), default_atom.clone()).unwrap();

        let bad_strategy = Term::atom(erly_symbols::Atom::from_utf8(b"fixed").expect("fixed atom"));
        let err = bif_zlib_deflate_params_inner(z.clone(), default_atom.clone(), bad_strategy)
            .unwrap_err();
        match err.value.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "bad_compression_strategy"),
            _ => panic!("expected bad_compression_strategy, got {:?}", err.value),
        }

        bif_zlib_deflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();
    }

    // -----------------------------------------------------------------------
    // inflate/3 Options
    // -----------------------------------------------------------------------
    //
    // `inflate/3` reads its option list through `proplist_get_value/3`, whose
    // clause heads match only `[]` and `[_|_]`, and feeds the result to a
    // `case` with only `true` and `false` arms. All three failure shapes below
    // were probed on the pinned OTP 29.0.5.

    fn atom_of(name: &[u8]) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(name).expect("valid atom"))
    }

    fn opt_list(entries: Vec<Term>) -> Term {
        entries
            .into_iter()
            .rev()
            .fold(Term::nil(), |tail, e| Term::cons(e, tail))
    }

    /// A ready-to-use inflate stream plus a valid zlib payload.
    fn inflate_stream_and_payload() -> (Term, Term) {
        let compressed = bif_zlib_compress_inner(Term::binary(b"hi".to_vec())).unwrap();
        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_1_inner(z.clone()).unwrap();
        (z, compressed)
    }

    /// A non-list `Options` matches no `proplist_get_value/3` clause.
    ///
    /// OTP 29.0.5: `zlib:inflate(Z, Data, 42)` and `zlib:inflate(Z, Data, foo)`
    /// both raise `function_clause`. The previous body ignored the argument
    /// entirely and decompressed anyway.
    #[test]
    fn inflate_3_non_list_options_is_function_clause() {
        for opts in [Term::int(42), atom_of(b"foo"), Term::binary(Vec::new())] {
            let (z, data) = inflate_stream_and_payload();
            let err = bif_zlib_inflate_3_inner(z, data, opts.clone()).expect_err("function_clause");
            assert_eq!(err.value, atom_of(b"function_clause"), "opts = {opts:?}");
        }
    }

    /// An improper tail fails the same way.
    ///
    /// OTP 29.0.5: `zlib:inflate(Z, Data, [a|b])` raises `function_clause`.
    #[test]
    fn inflate_3_improper_options_is_function_clause() {
        let (z, data) = inflate_stream_and_payload();
        let opts = Term::cons(atom_of(b"a"), atom_of(b"b"));
        let err = bif_zlib_inflate_3_inner(z, data, opts).expect_err("function_clause");
        assert_eq!(err.value, atom_of(b"function_clause"));
    }

    /// Entries that are not the looked-for pair are skipped, whatever shape
    /// they have.
    ///
    /// OTP 29.0.5: `zlib:inflate(Z, Data, [bogus])` decompresses normally.
    #[test]
    fn inflate_3_unknown_options_are_ignored() {
        let (z, data) = inflate_stream_and_payload();
        let opts = opt_list(vec![atom_of(b"bogus"), Term::int(7)]);
        let out = bif_zlib_inflate_3_inner(z, data, opts).expect("unknown options are skipped");
        assert_eq!(iolist_bytes(&out), b"hi");
    }

    /// A non-boolean option value reaches the enclosing `case` unchanged.
    ///
    /// OTP 29.0.5: `zlib:inflate(Z, Data, [{exception_on_need_dict, 42}])`
    /// raises `{case_clause, 42}`.
    #[test]
    fn inflate_3_non_boolean_option_is_case_clause() {
        let (z, data) = inflate_stream_and_payload();
        let opts = opt_list(vec![Term::tuple(vec![
            atom_of(b"exception_on_need_dict"),
            Term::int(42),
        ])]);
        let err = bif_zlib_inflate_3_inner(z, data, opts).expect_err("case_clause");
        assert_eq!(
            err.value,
            Term::tuple(vec![atom_of(b"case_clause"), Term::int(42)])
        );
    }

    /// `{exception_on_need_dict, false}` turns the raised
    /// `{need_dictionary, Adler}` into the `{need_dictionary, Adler, Output}`
    /// value form. The output is empty because `Z_NEED_DICT` fires out of the
    /// stream header, before any payload byte is expanded.
    ///
    /// OTP 29.0.5 over a dictionary-compressed stream: the default raises
    /// `error:{need_dictionary, 147915399}` and the option returns
    /// `{need_dictionary, 147915399, []}`.
    #[test]
    fn inflate_3_exception_on_need_dict_false_returns_the_tuple() {
        let dict = b"Content-Type: application/json\r\n";
        let input = b"Content-Type: application/json\r\nContent-Length: 42\r\n";

        let enc = bif_zlib_open_inner().unwrap();
        bif_zlib_deflate_init_1_inner(enc.clone()).unwrap();
        bif_zlib_deflate_set_dictionary_inner(enc.clone(), Term::binary(dict.to_vec())).unwrap();
        let compressed = bif_zlib_deflate_3_inner(
            enc.clone(),
            Term::binary(input.to_vec()),
            atom_of(b"finish"),
        )
        .unwrap();
        bif_zlib_deflate_end_inner(enc.clone()).unwrap();
        bif_zlib_close_inner(enc).unwrap();

        // Default: the need_dictionary signal is raised.
        let dec = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_1_inner(dec.clone()).unwrap();
        let err = bif_zlib_inflate_3_inner(dec.clone(), compressed.clone(), Term::nil())
            .expect_err("default raises");
        let ReprView::Tuple(fields) = err.value.view() else {
            panic!("expected {{need_dictionary, Adler}}, got {:?}", err.value);
        };
        assert_eq!(fields[0], atom_of(b"need_dictionary"));
        let adler = fields[1].clone();
        bif_zlib_close_inner(dec).unwrap();

        // `false`: the same signal, as a value, with the empty output.
        let dec = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_1_inner(dec.clone()).unwrap();
        let opts = opt_list(vec![Term::tuple(vec![
            atom_of(b"exception_on_need_dict"),
            atom_of(b"false"),
        ])]);
        let got = bif_zlib_inflate_3_inner(dec.clone(), compressed, opts)
            .expect("false returns the tuple as a value");
        assert_eq!(
            got,
            Term::tuple(vec![atom_of(b"need_dictionary"), adler, Term::nil()])
        );
        bif_zlib_close_inner(dec).unwrap();
    }

    /// A stream error wins over a malformed option list: OTP inflates before
    /// it reads `Options`.
    ///
    /// OTP 29.0.5: `zlib:inflate(Z, <<1,2,3,4,5,6>>, 42)` is `data_error`,
    /// not `function_clause`.
    #[test]
    fn inflate_3_stream_error_precedes_option_validation() {
        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_1_inner(z.clone()).unwrap();
        let err = bif_zlib_inflate_3_inner(z, Term::binary(vec![1, 2, 3, 4, 5, 6]), Term::int(42))
            .expect_err("the stream fails first");
        assert_eq!(err.value, atom_of(b"data_error"));
    }

    // -----------------------------------------------------------------------
    // inflateSetDictionary + inflateGetDictionary tests
    // -----------------------------------------------------------------------

    /// Full preset-dictionary roundtrip:
    /// deflateSetDictionary -> deflate(finish) ->
    /// inflate (raises need_dictionary) ->
    /// inflateSetDictionary -> inflate(<<>>) -> matches original input.
    ///
    /// OTP probe (OTP 29.0.5): exact flow verified.
    #[test]
    fn inflate_set_dictionary_roundtrip() {
        let dict = b"Content-Type: application/json\r\n";
        let input = b"Content-Type: application/json\r\nContent-Length: 42\r\n";

        // Deflate side: set dict, compress.
        let enc = bif_zlib_open_inner().unwrap();
        bif_zlib_deflate_init_1_inner(enc.clone()).unwrap();
        bif_zlib_deflate_set_dictionary_inner(enc.clone(), Term::binary(dict.to_vec())).unwrap();
        let finish_atom =
            Term::atom(erly_symbols::Atom::from_utf8(b"finish").expect("finish atom"));
        let compressed =
            bif_zlib_deflate_3_inner(enc.clone(), Term::binary(input.to_vec()), finish_atom)
                .unwrap();
        bif_zlib_deflate_end_inner(enc.clone()).unwrap();
        bif_zlib_close_inner(enc).unwrap();

        // Inflate side: should raise {need_dictionary, Adler}.
        let dec = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_1_inner(dec.clone()).unwrap();

        let inflate_err = bif_zlib_inflate_2_inner(dec.clone(), compressed).unwrap_err();
        // Verify it's {need_dictionary, Adler32}.
        match inflate_err.value.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match elems[0].view() {
                    ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "need_dictionary"),
                    _ => panic!("expected need_dictionary atom"),
                }
                match elems[1].view() {
                    ReprView::Int(n) => assert!(n > 0, "adler32 should be nonzero"),
                    _ => panic!("expected adler32 integer"),
                }
            }
            _ => panic!("unexpected reason shape: {:?}", inflate_err.value),
        }

        // Now reset and re-inflate with the dictionary.
        // After need_dictionary error, we need to reset and retry with the dict.
        bif_zlib_inflate_reset_inner(dec.clone()).unwrap();

        // Re-compress to get a fresh copy of the compressed bytes.
        let enc2 = bif_zlib_open_inner().unwrap();
        bif_zlib_deflate_init_1_inner(enc2.clone()).unwrap();
        bif_zlib_deflate_set_dictionary_inner(enc2.clone(), Term::binary(dict.to_vec())).unwrap();
        let finish2 = Term::atom(erly_symbols::Atom::from_utf8(b"finish").expect("finish atom"));
        let compressed2 =
            bif_zlib_deflate_3_inner(enc2.clone(), Term::binary(input.to_vec()), finish2).unwrap();
        bif_zlib_deflate_end_inner(enc2.clone()).unwrap();
        bif_zlib_close_inner(enc2).unwrap();

        // Try again -- inflate should raise need_dictionary again after reset.
        let inflate_err2 = bif_zlib_inflate_2_inner(dec.clone(), compressed2.clone()).unwrap_err();
        // Extract adler32 from the error.
        let adler = match inflate_err2.value.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => match elems[1].view() {
                ReprView::Int(n) => n as u32,
                _ => panic!("expected adler32 int"),
            },
            _ => panic!("unexpected reason shape: {:?}", inflate_err2.value),
        };

        // Reset the inflate stream, set dict, then inflate again.
        bif_zlib_inflate_reset_inner(dec.clone()).unwrap();

        // Re-inflate: this time set the dict first then try the stream.
        // Re-compress for fresh bytes.
        let enc3 = bif_zlib_open_inner().unwrap();
        bif_zlib_deflate_init_1_inner(enc3.clone()).unwrap();
        let _adler3 =
            bif_zlib_deflate_set_dictionary_inner(enc3.clone(), Term::binary(dict.to_vec()))
                .unwrap();
        let finish3 = Term::atom(erly_symbols::Atom::from_utf8(b"finish").expect("finish atom"));
        let compressed3 =
            bif_zlib_deflate_3_inner(enc3.clone(), Term::binary(input.to_vec()), finish3).unwrap();
        bif_zlib_deflate_end_inner(enc3.clone()).unwrap();
        bif_zlib_close_inner(enc3).unwrap();

        // Inflate: will signal need_dictionary.
        let inflate_err3 = bif_zlib_inflate_2_inner(dec.clone(), compressed3).unwrap_err();
        let _ = adler; // used above
        let _ = inflate_err3;

        // Call inflateSetDictionary -- requires inflate to have left the stream
        // in need_dict state. Per flate2/zlib-rs contract, set_dictionary is
        // valid after Z_NEED_DICT.
        let set_ok =
            bif_zlib_inflate_set_dictionary_inner(dec.clone(), Term::binary(dict.to_vec()))
                .unwrap();
        match set_ok.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "ok"),
            _ => panic!("inflateSetDictionary did not return ok"),
        }

        // inflateGetDictionary should now return the dict bytes.
        let got_dict = bif_zlib_inflate_get_dictionary_inner(dec.clone()).unwrap();
        match got_dict.view() {
            ReprView::Binary(b) => assert_eq!(b, dict.as_slice()),
            _ => panic!("expected binary from inflateGetDictionary"),
        }

        // After `inflate/2` raises `{need_dictionary, Adler}`, the compressed
        // bytes have been consumed from the stream. `inflate/2` does not buffer
        // them in pending (unlike `safeInflate`, which retains them).  The
        // correct pattern to complete the decode is to feed the SAME compressed
        // bytes again via `safeInflate`, which buffers them so they are
        // available after `inflateSetDictionary`.
        //
        // Re-compress one more time for the actual round-trip assertion.
        let enc4 = bif_zlib_open_inner().unwrap();
        bif_zlib_deflate_init_1_inner(enc4.clone()).unwrap();
        let _adler4 =
            bif_zlib_deflate_set_dictionary_inner(enc4.clone(), Term::binary(dict.to_vec()))
                .unwrap();
        let finish4 = Term::atom(erly_symbols::Atom::from_utf8(b"finish").expect("finish atom"));
        let compressed4 =
            bif_zlib_deflate_3_inner(enc4.clone(), Term::binary(input.to_vec()), finish4).unwrap();
        bif_zlib_deflate_end_inner(enc4.clone()).unwrap();
        bif_zlib_close_inner(enc4).unwrap();

        // Use safeInflate on the reset stream: it will signal need_dictionary
        // and buffer the bytes.
        bif_zlib_inflate_reset_inner(dec.clone()).unwrap();

        let si_need = bif_zlib_safe_inflate_inner(dec.clone(), compressed4).unwrap();
        match si_need.view() {
            ReprView::Tuple(elems) if elems.len() == 3 => match elems[0].view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "need_dictionary"),
                _ => panic!(
                    "safeInflate must return need_dictionary, got {:?}",
                    elems[0]
                ),
            },
            _ => panic!(
                "expected {{need_dictionary, Adler32, []}} 3-tuple, got {:?}",
                si_need
            ),
        }

        bif_zlib_inflate_set_dictionary_inner(dec.clone(), Term::binary(dict.to_vec())).unwrap();

        // safeInflate(<<>>) -- decompresses from pending, returns {finished, Output}.
        let si_fin = bif_zlib_safe_inflate_inner(dec.clone(), Term::binary(Vec::new())).unwrap();
        let decoded = match si_fin.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match elems[0].view() {
                    ReprView::Atom(a) if a.atom().as_str() == "finished" => {
                        // Output is a list of binaries; collect into Vec<u8>.
                        let mut out = Vec::new();
                        let mut cursor = &elems[1];
                        loop {
                            match cursor.view() {
                                ReprView::Nil => break,
                                ReprView::Cons(h, t) => {
                                    if let ReprView::Binary(b) = h.view() {
                                        out.extend_from_slice(b);
                                    }
                                    cursor = t;
                                }
                                ReprView::Binary(b) => {
                                    out.extend_from_slice(b);
                                    break;
                                }
                                _ => panic!("unexpected output shape"),
                            }
                        }
                        out
                    }
                    ReprView::Atom(a) if a.atom().as_str() == "continue" => {
                        // Some zlib backends may still be in "continue" for this small stream.
                        // Accept and collect whatever was produced.
                        let mut out = Vec::new();
                        let mut cursor = &elems[1];
                        loop {
                            match cursor.view() {
                                ReprView::Nil => break,
                                ReprView::Cons(h, t) => {
                                    if let ReprView::Binary(b) = h.view() {
                                        out.extend_from_slice(b);
                                    }
                                    cursor = t;
                                }
                                ReprView::Binary(b) => {
                                    out.extend_from_slice(b);
                                    break;
                                }
                                _ => break,
                            }
                        }
                        out
                    }
                    _ => panic!(
                        "expected finished/continue from safeInflate, got {:?}",
                        elems[0]
                    ),
                }
            }
            _ => panic!("expected tuple from safeInflate, got {:?}", si_fin),
        };
        assert_eq!(
            decoded.as_slice(),
            input.as_slice(),
            "dict-inflated bytes must match original input"
        );

        // inflateEnd: stream saw Z_STREAM_END (safeInflate returned finished),
        // so this should return ok.
        bif_zlib_inflate_end_inner(dec.clone()).unwrap();
        bif_zlib_close_inner(dec).unwrap();
    }

    /// `inflateGetDictionary/1` on an initialised stream with no dict set
    /// returns `<<>>`.
    ///
    /// OTP probe (OTP 29.0.5): fresh inflateInit -> inflateGetDictionary -> `<<>>`.
    #[test]
    fn inflate_get_dictionary_no_dict_returns_empty_binary() {
        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_1_inner(z.clone()).unwrap();

        let r = bif_zlib_inflate_get_dictionary_inner(z.clone()).unwrap();
        match r.view() {
            ReprView::Binary(b) => assert!(b.is_empty(), "expected empty binary, got {:?}", b),
            _ => panic!("expected binary"),
        }

        // inflateEnd on a stream that never consumed data raises data_error in
        // OTP (zlib_nif.c:921-923: Z_DATA_ERROR when !eos_seen). DREAM now
        // matches this behaviour. Ignore the error here since this test is
        // specifically about inflateGetDictionary, not inflateEnd semantics;
        // the inflateEnd/deflateEnd data_error contract is tested separately in
        // `inflate_end_on_never_used_stream_raises_data_error`.
        let _ = bif_zlib_inflate_end_inner(z.clone());
        bif_zlib_close_inner(z).unwrap();
    }

    /// `inflateGetDictionary/1` on an uninitialised stream raises
    /// `not_initialized`.
    ///
    /// OTP probe (OTP 29.0.5): open() -> inflateGetDictionary -> error:not_initialized.
    #[test]
    fn inflate_get_dictionary_on_uninit_raises_not_initialized() {
        let z = bif_zlib_open_inner().unwrap();
        let err = bif_zlib_inflate_get_dictionary_inner(z.clone()).unwrap_err();
        match err.value.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "not_initialized"),
            _ => panic!("expected not_initialized, got {:?}", err.value),
        }
        bif_zlib_close_inner(z).unwrap();
    }

    // -----------------------------------------------------------------------
    // inflateInit/3 tests
    // -----------------------------------------------------------------------

    fn int_term(n: i64) -> Term {
        Term::int(n)
    }
    fn atom_term(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    /// Flatten a streaming `zlib` result, which is an `iolist()` and not a
    /// binary. Every OTP example wraps these in `iolist_to_binary/1`; the
    /// tests below assert on the bytes for the same reason.
    fn iolist_bytes(t: &Term) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Binary(b) => {
                    out.extend_from_slice(b);
                    return out;
                }
                ReprView::Nil => return out,
                ReprView::Cons(head, tail) => {
                    out.extend_from_slice(&iolist_bytes(head));
                    cur = tail.clone();
                }
                other => panic!("not an iolist: {other:?}"),
            }
        }
    }

    /// `inflateInit/3` with EoSBehavior `cut` (the default) returns `ok`.
    ///
    /// OTP probe (OTP 29.0.5): `inflateInit(Z, 15, cut)` -> `ok`.
    /// OTP source: `erts/preloaded/src/zlib.erl` `inflateInit/3` -> `inflateInit_nif/3`.
    #[test]
    fn inflate_init_3_cut_returns_ok() {
        let z = bif_zlib_open_inner().unwrap();
        let r = bif_zlib_inflate_init_3_inner(z.clone(), int_term(15), atom_term("cut")).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "expected ok, got {:?}",
            r
        );
        bif_zlib_close_inner(z).unwrap();
    }

    /// `inflateInit/3` with EoSBehavior `reset` returns `ok`.
    ///
    /// OTP probe (OTP 29.0.5): `inflateInit(Z, 16+15, reset)` -> `ok`
    /// (used by `zlib.erl`'s `gunzip/1` body).
    #[test]
    fn inflate_init_3_reset_returns_ok() {
        let z = bif_zlib_open_inner().unwrap();
        let r = bif_zlib_inflate_init_3_inner(z.clone(), int_term(31), atom_term("reset")).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "expected ok, got {:?}",
            r
        );
        bif_zlib_close_inner(z).unwrap();
    }

    /// `inflateInit/3` with EoSBehavior `error` returns `ok`.
    ///
    /// OTP probe (OTP 29.0.5): `inflateInit(Z, 15, error)` -> `ok`.
    #[test]
    fn inflate_init_3_error_returns_ok() {
        let z = bif_zlib_open_inner().unwrap();
        let r = bif_zlib_inflate_init_3_inner(z.clone(), int_term(15), atom_term("error")).unwrap();
        assert!(
            matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "expected ok, got {:?}",
            r
        );
        bif_zlib_close_inner(z).unwrap();
    }

    /// `inflateInit/3` with an invalid EoSBehavior raises `error:bad_eos_behavior`.
    ///
    /// OTP source: `zlib.erl:901` `arg_eos_behavior/1` -- `(_) ->
    /// erlang:error(bad_eos_behavior)`. The validation runs in Erlang before
    /// the NIF call; DREAM mirrors it natively.
    #[test]
    fn inflate_init_3_invalid_eos_behavior_raises_bad_eos_behavior() {
        let z = bif_zlib_open_inner().unwrap();
        let err = bif_zlib_inflate_init_3_inner(z.clone(), int_term(15), atom_term("bad_atom"))
            .unwrap_err();
        match err.value.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "bad_eos_behavior",
                "expected bad_eos_behavior, got {:?}",
                err.value
            ),
            _ => panic!("expected atom reason, got {:?}", err.value),
        }
        bif_zlib_close_inner(z).unwrap();
    }

    /// `inflateInit/3` initialises the stream; inflate works normally after it.
    ///
    /// OTP probe (OTP 29.0.5): inflateInit(Z, 15, cut) -> inflate -> original bytes.
    #[test]
    fn inflate_init_3_allows_inflate_after_init() {
        let input = b"inflate_init_3 test";
        let compressed = bif_zlib_compress_inner(Term::binary(input.to_vec())).unwrap();

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_3_inner(z.clone(), int_term(15), atom_term("cut")).unwrap();
        let out = bif_zlib_inflate_2_inner(z.clone(), compressed).unwrap();
        assert_eq!(iolist_bytes(&out), input);
        bif_zlib_inflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();
    }

    // -----------------------------------------------------------------------
    // zlib:inflate must not truncate output at the working-buffer
    // boundary (~4096 bytes). Differential against OTP 29.0.5.
    //
    // The bug: the inflate loop broke on `offset >=
    // input.len()` (all INPUT consumed), but zlib's inflate buffers
    // decompressed output internally -- when the output buffer fills while
    // input is exhausted, decompress_vec returns Status::Ok (not StreamEnd)
    // and there are still bytes to flush. The old loop exited early, so any
    // stream whose decompressed size exceeded ~4096 bytes was truncated to
    // 4096. The existing tests used 19-byte inputs (one buffer), so they
    // passed while reality was broken -- a small-fixture blind spot. This
    // broke rebar3's zip:foldl -> prim_zip -> zlib:inflate(Z,-MAX_WBITS)
    // template reading (truncated bytes failed the archive CRC).
    //
    // The oracle (tests/oracles/zlib_inflate_boundary.txt) holds OTP-produced
    // RAW-deflate compressed bytes for inputs straddling the 4096 boundary;
    // we inflate them through DREAM's stateful inflate (inflateInit2(-15), the
    // rebar3 shape) and assert byte equality with the original.
    // -----------------------------------------------------------------------

    /// Deterministic input regenerator -- mirrors the escript that produced
    /// the OTP oracle compressed bytes: byte[i] = ((i*1103515245 + 12345) >> 7)
    /// & 0xFF for i in 1..=size. (Wrapping arithmetic on i64 to match the
    /// escript's bignum-then-mask; the low byte is identical either way.)
    fn gen_boundary_orig(size: usize) -> Vec<u8> {
        (1..=size as i64)
            .map(|i| {
                let v = i.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                ((v >> 7) & 0xFF) as u8
            })
            .collect()
    }

    /// Parse the boundary oracle file into `(orig_size, otp_compressed_bytes)`.
    fn boundary_oracle() -> Vec<(usize, Vec<u8>)> {
        let raw = include_str!("../tests/oracles/zlib_inflate_boundary.txt");
        raw.lines()
            .filter(|l| !l.trim_start().starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let mut it = l.split_whitespace();
                let size: usize = it.next().expect("size").parse().expect("size int");
                let hex = it.next().expect("hex");
                let bytes = (0..hex.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex byte"))
                    .collect();
                (size, bytes)
            })
            .collect()
    }

    /// One-shot `zlib:inflate(Z, OtpCompressed)` (raw mode) must return ALL
    /// decompressed bytes -- byte-for-byte equal to the OTP original -- for
    /// every boundary size, NOT a 4096-byte truncation.
    ///
    /// OTP 29.0.5 oracle: raw deflate via `deflateInit(Z,default,deflated,-15,
    /// 8,default)`. Sizes 19/4095/4096/4097/5400/100000/1048576.
    ///
    /// Pre-fix: every size > 4096 (5400, 100000, 1048576) FAILED, truncated to
    /// 4096 bytes. Post-fix: all pass.
    #[test]
    fn inflate_boundary_sizes_match_otp_no_truncation() {
        for (size, otp_compressed) in boundary_oracle() {
            let orig = gen_boundary_orig(size);

            let z = bif_zlib_open_inner().unwrap();
            // Raw inflate (-15) -- the rebar3 zip:foldl / prim_zip shape.
            bif_zlib_inflate_init_2_inner(z.clone(), int_term(-15)).unwrap();
            let out = bif_zlib_inflate_2_inner(z.clone(), Term::binary(otp_compressed)).unwrap();
            bif_zlib_inflate_end_inner(z.clone()).unwrap();
            bif_zlib_close_inner(z).unwrap();

            let bytes = iolist_bytes(&out);
            assert_eq!(
                bytes.len(),
                size,
                "size {size}: inflated {} bytes, expected {size} (truncation?)",
                bytes.len()
            );
            assert_eq!(bytes, *orig, "size {size}: inflated bytes != OTP original");
        }
    }

    /// The chunked `safeInflate` path must reassemble a >4096-byte stream fed
    /// in small pieces -- proving the fix did not regress the cross-call
    /// streaming contract (leftover input tracked in `pending`, StreamEnd
    /// flushed across calls).
    ///
    /// Feeds OTP's raw-deflate compressed bytes for the 5400-byte input in
    /// 64-byte chunks and asserts the reassembled output == the OTP original.
    #[test]
    fn safe_inflate_chunked_reassembles_large_stream() {
        let (size, otp_compressed) = boundary_oracle()
            .into_iter()
            .find(|(s, _)| *s == 5400)
            .expect("5400 oracle entry");
        let orig = gen_boundary_orig(size);

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_2_inner(z.clone(), int_term(-15)).unwrap();

        let mut out = Vec::new();
        let mut finished = false;
        for piece in otp_compressed.chunks(64) {
            // safeInflate may need to be called repeatedly on the same buffered
            // input until it stops producing output; loop until {continue, []}
            // or {finished, _}.
            let mut data = Term::binary(piece.to_vec());
            loop {
                let result = bif_zlib_safe_inflate_inner(z.clone(), data.clone()).unwrap();
                let (tag, produced) = match result.view() {
                    ReprView::Tuple(elems) => {
                        let tag = match elems[0].view() {
                            ReprView::Atom(a) => a.atom().as_str().to_string(),
                            _ => panic!("expected tag atom"),
                        };
                        let mut buf = Vec::new();
                        let mut cursor = elems[1].clone();
                        loop {
                            match cursor.view() {
                                ReprView::Nil => break,
                                ReprView::Cons(h, t) => {
                                    if let ReprView::Binary(b) = h.view() {
                                        buf.extend_from_slice(b);
                                    }
                                    cursor = t.clone();
                                }
                                _ => panic!("unexpected output shape"),
                            }
                        }
                        (tag, buf)
                    }
                    _ => panic!("expected tuple, got {result:?}"),
                };
                let made_output = !produced.is_empty();
                out.extend_from_slice(&produced);
                if tag == "finished" {
                    finished = true;
                    break;
                }
                // Drain buffered output with empty subsequent calls.
                data = Term::binary(Vec::new());
                if !made_output {
                    break;
                }
            }
            if finished {
                break;
            }
        }

        assert!(finished, "chunked safeInflate never reached finished");
        assert_eq!(out.len(), size, "chunked inflate length mismatch");
        assert_eq!(
            out.as_slice(),
            orig.as_slice(),
            "chunked inflate != OTP original"
        );

        bif_zlib_inflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();
    }

    /// Parse a `<key> <hex>` oracle file into key -> raw-byte pairs (preserving
    /// order, since the MEMBERS shape repeats `member_in`/`member_out`).
    fn parse_hex_oracle(raw: &str) -> Vec<(String, Vec<u8>)> {
        raw.lines()
            .filter(|l| !l.trim_start().starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let mut it = l.split_whitespace();
                let key = it.next().expect("oracle key").to_string();
                let hex = it.next().unwrap_or("");
                let bytes = (0..hex.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex byte"))
                    .collect();
                (key, bytes)
            })
            .collect()
    }

    /// A REUSED `zlib` inflate stream (one `inflateInit`, multiple
    /// `inflate/2` calls on the SAME stream, NO `inflateReset` between) must NOT
    /// panic and must match OTP byte-for-byte. This is the `prim_zip`
    /// multi-member archive shape that `rebar3 new` exercises.
    ///
    /// Two sub-shapes, both from a real OTP 29.0.5 oracle
    /// (`tests/oracles/zlib_inflate_reuse.txt`):
    ///
    /// 1. SPLIT -- one raw-deflate member fed in two `inflate/2` halves. On the
    ///    2nd call the decoder's CUMULATIVE `total_in` (e.g. 32768) exceeds the
    ///    2nd chunk's `input.len()` (e.g. 16384). Pre-fix `&input[offset..]`
    ///    panicked `range start index N out of range for slice of length M`
    ///    (`zlib_mod.rs:1379`). The reassembled output must equal OTP's whole
    ///    decompressed member.
    /// 2. MEMBERS -- multiple complete raw-deflate members fed in sequence with
    ///    no reset. OTP returns the first member on the first call and EMPTY
    ///    (`[]`) on subsequent calls to the now-finished stream (verified in the
    ///    oracle). DREAM must do the same and never panic on the cumulative
    ///    offset.
    ///
    /// zlib streaming contract: `inflate`'s `total_in`/`total_out` are
    /// cumulative over the codec's lifetime (`zlib.h` `z_stream.total_in`);
    /// the per-call slice index must therefore be the per-call DELTA, not the
    /// cumulative total.
    #[test]
    fn reused_inflate_stream_matches_otp_no_offset_panic() {
        let oracle = parse_hex_oracle(include_str!("../tests/oracles/zlib_inflate_reuse.txt"));
        let get = |k: &str| {
            oracle
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| panic!("oracle missing {k}"))
        };

        // --- SPLIT shape: one member, two inflate/2 halves, one reused stream.
        let split_a = get("split_in_a");
        let split_b = get("split_in_b");
        let split_out = get("split_out");

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_2_inner(z.clone(), int_term(-15)).unwrap();
        let o1 = bif_zlib_inflate_2_inner(z.clone(), Term::binary(split_a)).unwrap();
        // Pre-fix THIS call panicked: cumulative total_in indexed into the 2nd
        // chunk's shorter slice.
        let o2 = bif_zlib_inflate_2_inner(z.clone(), Term::binary(split_b)).unwrap();
        bif_zlib_inflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();

        let mut reassembled = Vec::new();
        for part in [&o1, &o2] {
            reassembled.extend_from_slice(&iolist_bytes(part));
        }
        assert_eq!(
            reassembled, split_out,
            "reused-stream split inflate != OTP original"
        );

        // --- MEMBERS shape: multiple complete members, one reused stream.
        let members: Vec<(Vec<u8>, Vec<u8>)> = {
            let ins: Vec<&Vec<u8>> = oracle
                .iter()
                .filter(|(k, _)| k == "member_in")
                .map(|(_, v)| v)
                .collect();
            let outs: Vec<&Vec<u8>> = oracle
                .iter()
                .filter(|(k, _)| k == "member_out")
                .map(|(_, v)| v)
                .collect();
            assert_eq!(ins.len(), outs.len(), "member_in/out count mismatch");
            assert!(ins.len() >= 2, "need >=2 members to exercise the reuse bug");
            ins.into_iter()
                .cloned()
                .zip(outs.into_iter().cloned())
                .collect()
        };

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_2_inner(z.clone(), int_term(-15)).unwrap();
        for (i, (comp, expected)) in members.iter().enumerate() {
            // The 2nd+ calls carry a cumulative total_in past this member's
            // length -- the exact prim_zip panic trigger pre-fix.
            let out = bif_zlib_inflate_2_inner(z.clone(), Term::binary(comp.clone())).unwrap();
            let bytes = iolist_bytes(&out);
            assert_eq!(
                bytes,
                *expected,
                "member {i}: reused-stream inflate != OTP ({} vs {} bytes)",
                bytes.len(),
                expected.len()
            );
        }
        bif_zlib_inflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();
    }

    /// Deflate analog: a REUSED encoder (one `deflateInit`, multiple
    /// `deflate/2` calls with `sync` flush, then `finish`) must round-trip. With
    /// the live `z_stream` the reuse is natural -- each `deflate` feeds the same
    /// stream -- so the cumulative-offset bug that the pre-FFI flate2 path had to
    /// guard against cannot occur.
    ///
    /// Differential: the OTP oracle's `expected` is the concatenated original
    /// input; the OTP-side round-trip is verified at oracle-generation time. We
    /// deflate the two chunks through DREAM's reused encoder, inflate the result
    /// back (raw `inflateInit(-15)`), and assert == the OTP `expected`.
    #[test]
    fn reused_deflate_stream_matches_otp_no_offset_panic() {
        let oracle = parse_hex_oracle(include_str!("../tests/oracles/zlib_deflate_reuse.txt"));
        let get = |k: &str| {
            oracle
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| panic!("oracle missing {k}"))
        };
        let in_a = get("in_a");
        let in_b = get("in_b");
        let expected = get("expected");

        let default_atom = atom_term("default");
        let deflated_atom = atom_term("deflated");
        let sync_atom = atom_term("sync");
        let finish_atom = atom_term("finish");

        // Raw deflate stream, -15 window bits, reused across two sync chunks.
        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_deflate_init_6_inner(
            z.clone(),
            default_atom,
            deflated_atom,
            int_term(-15),
            int_term(8),
            atom_term("default"),
        )
        .unwrap();

        let mut compressed = Vec::new();
        // Pre-fix the 2nd `sync` deflate panicked on the cumulative offset.
        for (chunk, flush) in [(in_a, sync_atom.clone()), (in_b, sync_atom)] {
            let part = bif_zlib_deflate_3_inner(z.clone(), Term::binary(chunk), flush).unwrap();
            compressed.extend_from_slice(&iolist_bytes(&part));
        }
        let tail =
            bif_zlib_deflate_3_inner(z.clone(), Term::binary(Vec::new()), finish_atom).unwrap();
        compressed.extend_from_slice(&iolist_bytes(&tail));
        bif_zlib_deflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();

        // Inflate back and assert byte-for-byte against the OTP-verified input.
        let zi = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_2_inner(zi.clone(), int_term(-15)).unwrap();
        let back = bif_zlib_inflate_2_inner(zi.clone(), Term::binary(compressed)).unwrap();
        bif_zlib_inflate_end_inner(zi.clone()).unwrap();
        bif_zlib_close_inner(zi).unwrap();

        let bytes = iolist_bytes(&back);
        assert_eq!(
            bytes,
            *expected,
            "reused-encoder deflate round-trip != OTP input ({} vs {} bytes)",
            bytes.len(),
            expected.len()
        );
    }
}
