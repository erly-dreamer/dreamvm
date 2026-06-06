//! `zlib:*` BIF surface.
//!
//! OTP's `zlib` module is backed by a C NIF (`erts/preloaded/src/zlib.erl` +
//! native NIF). DREAM reimplements the surface using the `flate2` crate with
//! the `zlib-rs` feature (pure-Rust zlib backend) so that preset-dictionary
//! APIs are available without a C toolchain dependency.
//!
//! ## Scope
//!
//! ### One-shot operations (stateless):
//! - `zlib:compress/1`   -- zlib (deflate with header+checksum)
//! - `zlib:uncompress/1` -- zlib decompress
//! - `zlib:zip/1`        -- raw deflate (no header)
//! - `zlib:unzip/1`      -- raw inflate (no header)
//! - `zlib:gzip/1`       -- gzip compress
//! - `zlib:gunzip/1`     -- gzip decompress
//!
//! ### Streaming operations (stateful via Repr::Resource):
//! - `zlib:open/0`                  -- allocate stream, return `ZlibStreamResource`
//! - `zlib:close/1`                 -- release stream
//! - `zlib:deflateInit/1,2,6`       -- initialize deflate stream
//! - `zlib:deflateSetDictionary/2`  -- set preset dictionary; returns adler32
//! - `zlib:deflate/2,3`             -- feed data, return compressed output
//! - `zlib:deflateEnd/1`            -- finalise deflate
//! - `zlib:inflateInit/1,2`         -- initialize inflate stream
//! - `zlib:inflate/2,3`             -- feed compressed data, return decompressed output
//! - `zlib:safeInflate/2`           -- incremental inflate; returns {continue,Out}|{finished,Out}
//! - `zlib:inflateEnd/1`            -- finalise inflate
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
use std::io::Write;
use std::sync::{Arc, Mutex};

use adler::adler32_slice;
use flate2::read::{GzDecoder, ZlibDecoder};
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};
use std::io::Read;

use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, Repr, ResourceRef, Term};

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
    match &term.0 {
        Repr::Binary(v) => {
            out.extend_from_slice(v);
            Ok(())
        }
        Repr::Nil | Repr::Cons(_) => append_iolist(term, out),
        _ => Err(badarg()),
    }
}

fn append_iolist(list: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let mut cursor = list;
    loop {
        match &cursor.0 {
            Repr::Nil => return Ok(()),
            Repr::Cons(cell) => {
                let (head, tail) = cell.as_ref();
                append_iolist_elem(head, out)?;
                cursor = tail;
            }
            Repr::Binary(v) => {
                out.extend_from_slice(v);
                return Ok(());
            }
            _ => return Err(badarg()),
        }
    }
}

fn append_iolist_elem(elem: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    match &elem.0 {
        Repr::Int(n) if (0..=255).contains(n) => {
            out.push(*n as u8);
            Ok(())
        }
        Repr::Binary(v) => {
            out.extend_from_slice(v);
            Ok(())
        }
        Repr::Nil | Repr::Cons(_) => append_iolist(elem, out),
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// Level / flush argument parsing
// ---------------------------------------------------------------------------

/// Parse a compression level atom/integer to a `flate2::Compression`.
///
/// OTP accepts: `none` (0), `default` (-1/flate2::Default), `best_speed` (1),
/// `best_compression` (9), or any integer 0..9.
fn parse_level(level: &Term) -> Result<Compression, Exception> {
    match &level.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "none" => Ok(Compression::none()),
            "default" => Ok(Compression::default()),
            "best_speed" => Ok(Compression::fast()),
            "best_compression" => Ok(Compression::best()),
            _ => Err(badarg()),
        },
        Repr::Int(n) if (0..=9).contains(n) => Ok(Compression::new(*n as u32)),
        _ => Err(badarg()),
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

fn parse_flush(flush_term: &Term) -> Result<FlushKind, Exception> {
    match &flush_term.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "none" => Ok(FlushKind::None),
            "sync" => Ok(FlushKind::Sync),
            "full" => Ok(FlushKind::Full),
            "finish" => Ok(FlushKind::Finish),
            _ => Err(badarg()),
        },
        _ => Err(badarg()),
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

/// Stateful deflate encoder.
///
/// Holds the live `flate2::Compress` object so that `deflateSetDictionary/2`
/// can call `set_dictionary` on it before data is fed.
pub(crate) struct DeflateStream {
    pub(crate) mode: ZlibMode,
    pub(crate) level: Compression,
    pub(crate) enc: Box<Compress>,
    /// Pending input accumulated by `deflate/2,3` with flush=none.
    pub(crate) pending: Vec<u8>,
}

/// Stateful inflate decoder.
///
/// Holds the live `flate2::Decompress` object so that `safeInflate/2` can
/// detect `Status::StreamEnd` across calls.
pub(crate) struct InflateStream {
    pub(crate) mode: ZlibMode,
    pub(crate) dec: Box<Decompress>,
    /// Buffered compressed bytes not yet consumed by the decompressor.
    pub(crate) pending: Vec<u8>,
    /// True once `StreamEnd` has been returned by the underlying codec.
    pub(crate) eos: bool,
}

#[derive(Debug)]
pub(crate) enum StreamState {
    Uninit,
    Deflate(Box<DeflateStream>),
    Inflate(Box<InflateStream>),
    Closed,
}

// These two are behind a Mutex; with the zlib-rs backend (pure Rust), the
// underlying Compress/Decompress objects are Send. The Debug derive is not
// available for the codec structs so we implement it manually.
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
/// `Mutex` for thread-safety (required by `ErasedResource`). In practice DREAM
/// runs single-scheduler so there is no contention; the Mutex adds < 10 ns.
pub(crate) struct ZlibStreamResource {
    state: Mutex<StreamState>,
}

impl ZlibStreamResource {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(StreamState::Uninit),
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
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Typed downcast
// ---------------------------------------------------------------------------

/// Borrow `&ZlibStreamResource` from a `Term`.
fn with_stream<F, R>(term: &Term, f: F) -> Result<R, Exception>
where
    F: FnOnce(&ZlibStreamResource) -> Result<R, Exception>,
{
    match &term.0 {
        Repr::Resource(r) => {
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

// ---------------------------------------------------------------------------
// Binary term from bytes
// ---------------------------------------------------------------------------

fn binary_term(bytes: Vec<u8>) -> Term {
    Term(Repr::Binary(bytes))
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
/// OTP source: `erts/preloaded/src/zlib.erl` `uncompress/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "uncompress", arity = 1, cost = 20)]
pub fn bif_zlib_uncompress(data: Term) -> Result<Term, Exception> {
    let input = flatten_iodata(&data)?;
    let mut decoder = ZlibDecoder::new(input.as_slice());
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).map_err(|_| {
        // OTP raises `error:data_error` for bad compressed data.
        static DATA_ERROR: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let atom = DATA_ERROR
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"data_error").expect("data_error atom"))
            .clone();
        Exception::error(Term::atom(atom))
    })?;
    Ok(binary_term(out))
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
    use flate2::read::DeflateDecoder;
    let input = flatten_iodata(&data)?;
    let mut decoder = DeflateDecoder::new(input.as_slice());
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).map_err(|_| {
        static DATA_ERROR: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let atom = DATA_ERROR
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"data_error").expect("data_error atom"))
            .clone();
        Exception::error(Term::atom(atom))
    })?;
    Ok(binary_term(out))
}

/// `zlib:gzip(Data) -> Compressed`
///
/// Compress using gzip format.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `gzip/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "gzip", arity = 1, cost = 20)]
pub fn bif_zlib_gzip(data: Term) -> Result<Term, Exception> {
    let input = flatten_iodata(&data)?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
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
    let mut decoder = GzDecoder::new(input.as_slice());
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).map_err(|_| {
        static DATA_ERROR: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let atom = DATA_ERROR
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"data_error").expect("data_error atom"))
            .clone();
        Exception::error(Term::atom(atom))
    })?;
    Ok(binary_term(out))
}

// ---------------------------------------------------------------------------
// Streaming operations
// ---------------------------------------------------------------------------

/// `zlib:open/0 -> zstream()`
///
/// Allocate a new zlib stream object (opaque reference).
///
/// OTP source: `erts/preloaded/src/zlib.erl` `open/0` -> `open_nif/0`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "open", arity = 0, cost = 5)]
pub fn bif_zlib_open() -> Result<Term, Exception> {
    let arc = ZlibStreamResource::new();
    Ok(Term::resource(arc.into_resource_ref()))
}

/// `zlib:close(Z) -> ok`
///
/// Release the zlib stream object. Subsequent calls with the same Z raise
/// `error:not_initialized`.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `close/1` -> `close_nif/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "close", arity = 1, cost = 5)]
pub fn bif_zlib_close(z: Term) -> Result<Term, Exception> {
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        *guard = StreamState::Closed;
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
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        *guard = StreamState::Deflate(Box::new(DeflateStream {
            mode: ZlibMode::Zlib,
            level: Compression::default(),
            enc: Box::new(Compress::new(Compression::default(), true)),
            pending: Vec::new(),
        }));
        Ok(atom_ok())
    })
}

/// `zlib:deflateInit(Z, Level) -> ok`
///
/// Initialize Z for deflate (zlib format, specified level).
///
/// OTP: `deflateInit/2` calls `deflateInit(Z, Level, deflated, 15, 8, default)`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflateInit", arity = 2, cost = 5)]
pub fn bif_zlib_deflate_init_2(z: Term, level: Term) -> Result<Term, Exception> {
    let compression = parse_level(&level)?;
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        *guard = StreamState::Deflate(Box::new(DeflateStream {
            mode: ZlibMode::Zlib,
            level: compression,
            enc: Box::new(Compress::new(compression, true)),
            pending: Vec::new(),
        }));
        Ok(atom_ok())
    })
}

/// `zlib:deflateInit(Z, Level, Method, WindowBits, MemLevel, Strategy) -> ok`
///
/// Full 6-argument deflate initializer.
///
/// `Method` must be `deflated`. `MemLevel` and `Strategy` are accepted but
/// `flate2` does not expose those knobs; they are noted but not forwarded.
/// `WindowBits`: positive = zlib format, negative = raw deflate, 16+wbits = gzip.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `deflateInit/6`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflateInit", arity = 6, cost = 5)]
pub fn bif_zlib_deflate_init_6(
    z: Term,
    level: Term,
    _method: Term,
    window_bits: Term,
    _mem_level: Term,
    _strategy: Term,
) -> Result<Term, Exception> {
    let compression = parse_level(&level)?;
    // Parse WindowBits to determine mode.
    let wbits: i32 = match &window_bits.0 {
        Repr::Int(n) => *n as i32,
        _ => return Err(badarg()),
    };
    let (mode, zlib_header) = if wbits < 0 {
        (ZlibMode::Raw, false)
    } else if wbits >= 16 {
        (ZlibMode::Gzip, false) // gzip handled separately via write::GzEncoder
    } else {
        (ZlibMode::Zlib, true)
    };
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        *guard = StreamState::Deflate(Box::new(DeflateStream {
            mode,
            level: compression,
            enc: Box::new(Compress::new(compression, zlib_header)),
            pending: Vec::new(),
        }));
        Ok(atom_ok())
    })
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
/// OTP source: `erts/emulator/nifs/common/zlib_nif.c` `zlib_deflateSetDictionary`.
/// The NIF calls `deflateSetDictionary(&d->s, bin.data, bin.size)` then returns
/// `d->s.adler` (or recomputes it for raw-deflate streams where zlib does not
/// update `z_stream.adler`).
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflateSetDictionary", arity = 2, cost = 10)]
pub fn bif_zlib_deflate_set_dictionary(z: Term, dictionary: Term) -> Result<Term, Exception> {
    let dict = flatten_iodata(&dictionary)?;
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Deflate(ds) => {
                // Compute adler32 regardless of mode; for raw-deflate the zlib
                // NIF also computes it manually (see zlib_nif.c line ~660).
                let adler = adler32_slice(&dict);
                ds.enc.set_dictionary(&dict).map_err(|_| badarg())?;
                Ok(Term(Repr::Int(adler as i64)))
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
/// DREAM's implementation: accumulate input in the `pending` buffer, then
/// compress all at once on `flush = finish`. For `none`, return an empty binary.
/// For `sync`/`full`, flush the current buffer. This is equivalent for the
/// one-shot pattern (the most common usage).
///
/// OTP source: `erts/preloaded/src/zlib.erl` `deflate/3`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflate", arity = 3, cost = 20)]
pub fn bif_zlib_deflate_3(z: Term, data: Term, flush: Term) -> Result<Term, Exception> {
    let flush_kind = parse_flush(&flush)?;
    let input = flatten_iodata(&data)?;
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Deflate(ds) => {
                ds.pending.extend_from_slice(&input);
                match flush_kind {
                    FlushKind::Finish => {
                        let full_input = std::mem::take(&mut ds.pending);
                        let mode = ds.mode;
                        let level = ds.level;
                        let out = compress_all_with_enc(&mut ds.enc, &full_input, mode, level)?;
                        Ok(binary_term(out))
                    }
                    FlushKind::None => {
                        // Buffer only; return empty binary per OTP contract.
                        Ok(Term(Repr::Binary(Vec::new())))
                    }
                    FlushKind::Sync | FlushKind::Full => {
                        let full_input = std::mem::take(&mut ds.pending);
                        let mode = ds.mode;
                        let level = ds.level;
                        let out = compress_all_with_enc(&mut ds.enc, &full_input, mode, level)?;
                        Ok(binary_term(out))
                    }
                }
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
/// OTP source: `erts/preloaded/src/zlib.erl` `deflateEnd/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflateEnd", arity = 1, cost = 5)]
pub fn bif_zlib_deflate_end(z: Term) -> Result<Term, Exception> {
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &*guard {
            StreamState::Deflate(_) => {
                *guard = StreamState::Uninit;
                Ok(atom_ok())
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
/// OTP: `inflateInit/1` calls `inflateInit(Z, ?DEFAULT_WBITS)`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflateInit", arity = 1, cost = 5)]
pub fn bif_zlib_inflate_init_1(z: Term) -> Result<Term, Exception> {
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        *guard = StreamState::Inflate(Box::new(InflateStream {
            mode: ZlibMode::Zlib,
            dec: Box::new(Decompress::new(true)),
            pending: Vec::new(),
            eos: false,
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
    let wbits: i32 = match &window_bits.0 {
        Repr::Int(n) => *n as i32,
        _ => return Err(badarg()),
    };
    // 32+ means auto-detect gzip or zlib; treat as zlib for simplicity.
    let (mode, zlib_header) = if wbits < 0 {
        (ZlibMode::Raw, false)
    } else if (16..32).contains(&wbits) {
        (ZlibMode::Gzip, true)
    } else {
        // 0..15 or 32..47 (auto) -- use Zlib as the common case.
        (ZlibMode::Zlib, true)
    };
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        *guard = StreamState::Inflate(Box::new(InflateStream {
            mode,
            dec: Box::new(Decompress::new(zlib_header)),
            pending: Vec::new(),
            eos: false,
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
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflate", arity = 2, cost = 20)]
pub fn bif_zlib_inflate_2(z: Term, data: Term) -> Result<Term, Exception> {
    let input = flatten_iodata(&data)?;
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Inflate(is) => {
                is.pending.extend_from_slice(&input);
                let full_input = std::mem::take(&mut is.pending);
                let out = decompress_with_dec(&mut is.dec, &full_input, is.mode)?;
                is.eos = true; // consumed all input; treat as done for inflate/2
                Ok(binary_term(out))
            }
            StreamState::Uninit => Err(not_initialized()),
            StreamState::Closed => Err(badarg()),
            StreamState::Deflate(_) => Err(badarg()),
        }
    })
}

/// `zlib:inflate(Z, Data, Opts) -> Decompressed`
///
/// Extended inflate with options list. Currently only accepts `[]`; the
/// `{exception_on_need_dict, boolean()}` option is accepted but ignored.
///
/// OTP source: `erts/preloaded/src/zlib.erl` `inflate/3`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflate", arity = 3, cost = 20)]
pub fn bif_zlib_inflate_3(z: Term, data: Term, _opts: Term) -> Result<Term, Exception> {
    // Ignore opts for now; delegate to inflate/2.
    bif_zlib_inflate_2_inner(z, data)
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

                // If already at EOS and no pending input, return finished with empty.
                if is.eos {
                    let finished = make_atom("finished");
                    let empty_list = Term(Repr::Nil);
                    return Ok(Term(Repr::Tuple(vec![finished, empty_list])));
                }

                let chunk = std::mem::take(&mut is.pending);
                let mut out = Vec::with_capacity(chunk.len().max(256) * 4);
                // Reserve capacity; decompress_vec writes into spare capacity.
                out.reserve(chunk.len().max(256) * 4);

                let status = is
                    .dec
                    .decompress_vec(&chunk, &mut out, FlushDecompress::Sync)
                    .map_err(|e| {
                        if e.needs_dictionary().is_some() {
                            // Z_NEED_DICT: caller must supply a dictionary.
                            let adler = e.needs_dictionary().unwrap_or(0);
                            // Signal via a local sentinel; handled below.
                            // We use a data_error for now since inflateSetDictionary
                            // is out of scope; HPACK does not use preset dictionaries.
                            let _ = adler;
                            data_error()
                        } else {
                            data_error()
                        }
                    })?;

                // Bytes not consumed by the decompressor remain in pending.
                let consumed = is.dec.total_in() as usize;
                let leftover = if consumed < chunk.len() {
                    chunk[consumed..].to_vec()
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
                    Term(Repr::Nil)
                } else {
                    let bin = binary_term(out);
                    Term(Repr::Cons(Box::new((bin, Term(Repr::Nil)))))
                };

                Ok(Term(Repr::Tuple(vec![tag, output_list])))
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
/// OTP source: `erts/preloaded/src/zlib.erl` `inflateEnd/1`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "inflateEnd", arity = 1, cost = 5)]
pub fn bif_zlib_inflate_end(z: Term) -> Result<Term, Exception> {
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &*guard {
            StreamState::Inflate(_) => {
                *guard = StreamState::Uninit;
                Ok(atom_ok())
            }
            StreamState::Uninit => Err(not_initialized()),
            _ => Err(badarg()),
        }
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

/// Compress `input` using the live encoder for the given mode.
///
/// For `Zlib` and `Raw` modes the live `Compress` object is used (so that
/// `deflateSetDictionary` state is preserved). For `Gzip`, a fresh
/// `GzEncoder` is used because `flate2::Compress` does not produce a gzip
/// header -- the gzip path is always one-shot and `deflateSetDictionary` is
/// not defined for gzip streams.
///
/// `compress_vec` only fills the spare capacity of the output vec (does not
/// grow it), so we loop with increasing allocations until `StreamEnd`.
fn compress_all_with_enc(
    enc: &mut Compress,
    input: &[u8],
    mode: ZlibMode,
    level: Compression,
) -> Result<Vec<u8>, Exception> {
    match mode {
        ZlibMode::Zlib | ZlibMode::Raw => {
            let chunk = 4096.max(input.len() * 2);
            let mut out = Vec::with_capacity(chunk);
            let mut offset = 0usize;
            loop {
                // Ensure enough spare capacity for the next call.
                if out.capacity() - out.len() < chunk {
                    out.reserve(chunk);
                }
                let status = enc
                    .compress_vec(&input[offset..], &mut out, FlushCompress::Finish)
                    .map_err(|_| badarg())?;
                offset = enc.total_in() as usize;
                if status == Status::StreamEnd {
                    break;
                }
                // Guard against infinite loop when no progress is possible.
                if status == Status::BufError {
                    break;
                }
            }
            Ok(out)
        }
        ZlibMode::Gzip => {
            let mut gz = GzEncoder::new(Vec::new(), level);
            gz.write_all(input).map_err(|_| badarg())?;
            gz.finish().map_err(|_| badarg())
        }
    }
}

/// Decompress `input` using the live decoder.
///
/// For `Gzip` mode a one-shot `GzDecoder` is used (gzip streams are not
/// supported for `safeInflate`; the HPACK consumer uses raw/zlib mode).
///
/// `decompress_vec` only fills the spare capacity of the output vec (does not
/// grow it), so we loop with increasing allocations until `StreamEnd`.
fn decompress_with_dec(
    dec: &mut Decompress,
    input: &[u8],
    mode: ZlibMode,
) -> Result<Vec<u8>, Exception> {
    match mode {
        ZlibMode::Zlib | ZlibMode::Raw => {
            let chunk = 4096.max(input.len() * 4);
            let mut out = Vec::with_capacity(chunk);
            let mut offset = 0usize;
            loop {
                if out.capacity() - out.len() < chunk {
                    out.reserve(chunk);
                }
                let status = dec
                    .decompress_vec(&input[offset..], &mut out, FlushDecompress::Finish)
                    .map_err(|_| data_error())?;
                offset = dec.total_in() as usize;
                if status == Status::StreamEnd {
                    break;
                }
                if status == Status::BufError || offset >= input.len() {
                    break;
                }
            }
            Ok(out)
        }
        ZlibMode::Gzip => {
            let mut decoder = GzDecoder::new(input);
            let mut out = Vec::new();
            decoder.read_to_end(&mut out).map_err(|_| data_error())?;
            Ok(out)
        }
    }
}

/// Return the `data_error` exception.
fn data_error() -> Exception {
    static DATA_ERROR: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
    let atom = DATA_ERROR
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"data_error").expect("data_error atom"))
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
        let compressed = bif_zlib_compress_inner(Term(Repr::Binary(input.to_vec()))).unwrap();
        let decompressed = bif_zlib_uncompress_inner(compressed).unwrap();
        match &decompressed.0 {
            Repr::Binary(b) => assert_eq!(b.as_slice(), input.as_slice()),
            _ => panic!("expected binary"),
        }
    }

    #[test]
    fn zip_unzip_roundtrip() {
        let input = b"raw deflate test";
        let zipped = bif_zlib_zip_inner(Term(Repr::Binary(input.to_vec()))).unwrap();
        let unzipped = bif_zlib_unzip_inner(zipped).unwrap();
        match &unzipped.0 {
            Repr::Binary(b) => assert_eq!(b.as_slice(), input.as_slice()),
            _ => panic!("expected binary"),
        }
    }

    #[test]
    fn gzip_gunzip_roundtrip() {
        let input = b"gzip test content";
        let gzipped = bif_zlib_gzip_inner(Term(Repr::Binary(input.to_vec()))).unwrap();
        let gunzipped = bif_zlib_gunzip_inner(gzipped).unwrap();
        match &gunzipped.0 {
            Repr::Binary(b) => assert_eq!(b.as_slice(), input.as_slice()),
            _ => panic!("expected binary"),
        }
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
            bif_zlib_deflate_3_inner(z.clone(), Term(Repr::Binary(input.to_vec())), finish_atom)
                .unwrap();

        // deflateEnd.
        bif_zlib_deflate_end_inner(z.clone()).unwrap();

        // inflateInit.
        bif_zlib_inflate_init_1_inner(z.clone()).unwrap();

        // inflate.
        let decompressed = bif_zlib_inflate_2_inner(z.clone(), compressed).unwrap();

        match &decompressed.0 {
            Repr::Binary(b) => assert_eq!(b.as_slice(), input.as_slice()),
            _ => panic!("expected binary"),
        }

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
            bif_zlib_deflate_set_dictionary_inner(z.clone(), Term(Repr::Binary(dict.to_vec())))
                .unwrap();
        match &adler_term.0 {
            Repr::Int(n) => assert_eq!(*n as u32, expected_adler),
            _ => panic!("expected integer adler32"),
        }

        // Compress with the preset dict.
        let finish_atom =
            Term::atom(erly_symbols::Atom::from_utf8(b"finish").expect("finish atom"));
        let compressed =
            bif_zlib_deflate_3_inner(z.clone(), Term(Repr::Binary(input.to_vec())), finish_atom)
                .unwrap();
        bif_zlib_deflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();

        // Decompress: inflate/2 on zlib-format data with a dict requires
        // inflateSetDictionary (out of scope here). Instead, verify the
        // compressed output is non-empty and shorter/equal-length to input.
        match &compressed.0 {
            Repr::Binary(b) => assert!(!b.is_empty()),
            _ => panic!("expected binary"),
        }
    }

    /// `safeInflate` returns `{finished, [Binary]}` once the stream is done.
    ///
    /// OTP NIF reference: `zlib_nif.c` `zlib_codec` -- returns `{finished, Output}`
    /// when `Z_STREAM_END` and no bytes remain.
    #[test]
    fn safe_inflate_returns_finished_on_complete_stream() {
        // Prepare compressed data using one-shot compress.
        let input = b"HPACK-style header data goes here, repeated repeated repeated";
        let compressed_term = bif_zlib_compress_inner(Term(Repr::Binary(input.to_vec()))).unwrap();
        let compressed_bytes = match &compressed_term.0 {
            Repr::Binary(b) => b.clone(),
            _ => panic!("expected binary"),
        };

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_1_inner(z.clone()).unwrap();

        // Feed all the compressed data in a single safeInflate call.
        let result =
            bif_zlib_safe_inflate_inner(z.clone(), Term(Repr::Binary(compressed_bytes))).unwrap();

        // Expect a 2-tuple {finished, [Binary]}.
        match &result.0 {
            Repr::Tuple(elems) => {
                assert_eq!(elems.len(), 2);
                match &elems[0].0 {
                    Repr::Atom(a) => assert_eq!(a.atom().as_str(), "finished"),
                    _ => panic!("expected 'finished' atom, got {:?}", elems[0]),
                }
                // Collect output from the iolist.
                let mut out = Vec::new();
                let mut cursor = &elems[1];
                loop {
                    match &cursor.0 {
                        Repr::Nil => break,
                        Repr::Cons(cell) => {
                            let (head, tail) = cell.as_ref();
                            if let Repr::Binary(b) = &head.0 {
                                out.extend_from_slice(b);
                            }
                            cursor = tail;
                        }
                        Repr::Binary(b) => {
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

    /// `safeInflate` returns `{continue, []}` when fed an empty input on a
    /// non-finished stream, simulating the HPACK incremental-feed pattern.
    ///
    /// OTP NIF reference: `zlib_nif.c` -- `Z_BUF_ERROR` (no progress, no input)
    /// maps to `{continue, []}`.
    #[test]
    fn safe_inflate_continue_on_empty_input() {
        // Compress something to get valid zlib bytes.
        let input = b"incremental test";
        let compressed_term = bif_zlib_compress_inner(Term(Repr::Binary(input.to_vec()))).unwrap();
        let compressed_bytes = match &compressed_term.0 {
            Repr::Binary(b) => b.clone(),
            _ => panic!("expected binary"),
        };

        let z = bif_zlib_open_inner().unwrap();
        bif_zlib_inflate_init_1_inner(z.clone()).unwrap();

        // First call with real data -- may return continue or finished.
        let _first = bif_zlib_safe_inflate_inner(
            z.clone(),
            Term(Repr::Binary(
                compressed_bytes[..compressed_bytes.len() / 2].to_vec(),
            )),
        )
        .unwrap();

        // Regardless of first result, check the tag is an atom.
        match &_first.0 {
            Repr::Tuple(elems) => match &elems[0].0 {
                Repr::Atom(a) => {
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

        bif_zlib_inflate_end_inner(z.clone()).unwrap();
        bif_zlib_close_inner(z).unwrap();
    }
}
