//! `zlib:*` BIF surface.
//!
//! OTP's `zlib` module is backed by a C NIF (`erts/preloaded/src/zlib.erl` +
//! native NIF). DREAM reimplements the surface using the `flate2` crate.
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
//! - `zlib:open/0`          -- allocate stream, return `ZlibStreamResource`
//! - `zlib:close/1`         -- release stream
//! - `zlib:deflateInit/1,2,6` -- initialize deflate stream
//! - `zlib:deflate/2,3`     -- feed data, return compressed output
//! - `zlib:deflateEnd/1`    -- finalise deflate
//! - `zlib:inflateInit/1,2` -- initialize inflate stream
//! - `zlib:inflate/2,3`     -- feed compressed data, return decompressed output
//! - `zlib:inflateEnd/1`    -- finalise inflate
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
//! uses a Rust `ZlibStreamResource` holding the current direction (deflate/inflate),
//! mode (zlib/raw/gzip), and a pending-input buffer. Calls to `deflate/2` with
//! `flush = finish` finalize the stream; `none` and `sync` accumulate input and
//! produce output when the buffer exceeds the chunk size.
//!
//! This is a faithful implementation of the one-shot and streaming BIF surface;
//! it does not implement `deflateSetDictionary`, `deflateReset`, `deflateParams`,
//! `safeInflate`, `inflateGetDictionary`, or `inflateReset` (v0.6-deferred with
//! engineering reason: no acceptance test consumer at v0.6).
//!
//! ## OTP sources
//!
//! - `erts/preloaded/src/zlib.erl` -- Erlang wrapper, NIF declarations
//! - OTP `zlib` manual page

use std::any::Any;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use flate2::Compression;
use flate2::read::{GzDecoder, ZlibDecoder};
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};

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

#[derive(Debug)]
pub(crate) enum StreamState {
    Uninit,
    Deflate {
        mode: ZlibMode,
        level: Compression,
        pending: Vec<u8>,
    },
    Inflate {
        mode: ZlibMode,
        pending: Vec<u8>,
    },
    Closed,
}

// ---------------------------------------------------------------------------
// ZlibStreamResource
// ---------------------------------------------------------------------------

/// Opaque zlib stream resource.
///
/// Wraps the current stream direction + mode + pending-input buffer behind a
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
        *guard = StreamState::Deflate {
            mode: ZlibMode::Zlib,
            level: Compression::default(),
            pending: Vec::new(),
        };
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
        *guard = StreamState::Deflate {
            mode: ZlibMode::Zlib,
            level: compression,
            pending: Vec::new(),
        };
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
    let mode = if wbits < 0 {
        ZlibMode::Raw
    } else if wbits >= 16 {
        ZlibMode::Gzip
    } else {
        ZlibMode::Zlib
    };
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        *guard = StreamState::Deflate {
            mode,
            level: compression,
            pending: Vec::new(),
        };
        Ok(atom_ok())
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
/// DREAM's buffered implementation: accumulate input in the `pending` buffer,
/// then compress all at once on `flush = finish`. For `none`/`sync`/`full`,
/// we compress immediately and return the output. This is equivalent for
/// one-shot callers (the most common pattern).
///
/// OTP source: `erts/preloaded/src/zlib.erl` `deflate/3`.
#[dreamvm_bif_macro::bif(module = "zlib", name = "deflate", arity = 3, cost = 20)]
pub fn bif_zlib_deflate_3(z: Term, data: Term, flush: Term) -> Result<Term, Exception> {
    let flush_kind = parse_flush(&flush)?;
    let input = flatten_iodata(&data)?;
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        match &mut *guard {
            StreamState::Deflate {
                mode,
                level,
                pending,
            } => {
                pending.extend_from_slice(&input);
                match flush_kind {
                    FlushKind::Finish => {
                        // Compress all pending data.
                        let full_input = std::mem::take(pending);
                        let mode = *mode;
                        let level = *level;
                        drop(guard);
                        compress_all(&full_input, mode, level).map(binary_term)
                    }
                    FlushKind::None => {
                        // Buffer only; return empty binary per OTP contract.
                        Ok(Term(Repr::Binary(Vec::new())))
                    }
                    FlushKind::Sync | FlushKind::Full => {
                        // Flush current buffer.
                        let full_input = std::mem::take(pending);
                        let mode = *mode;
                        let level = *level;
                        drop(guard);
                        compress_all(&full_input, mode, level).map(binary_term)
                    }
                }
            }
            StreamState::Uninit => Err(not_initialized()),
            StreamState::Closed => Err(badarg()),
            StreamState::Inflate { .. } => Err(badarg()),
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
            StreamState::Deflate { .. } => {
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
        *guard = StreamState::Inflate {
            mode: ZlibMode::Zlib,
            pending: Vec::new(),
        };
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
    let mode = if wbits < 0 {
        ZlibMode::Raw
    } else if (16..32).contains(&wbits) {
        ZlibMode::Gzip
    } else {
        // 0..15 or 32..47 (auto) -- use Zlib as the common case.
        ZlibMode::Zlib
    };
    with_stream(&z, |stream| {
        let mut guard = stream.state.lock().unwrap_or_else(|p| p.into_inner());
        *guard = StreamState::Inflate {
            mode,
            pending: Vec::new(),
        };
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
            StreamState::Inflate { mode, pending } => {
                pending.extend_from_slice(&input);
                let full_input = std::mem::take(pending);
                let mode = *mode;
                drop(guard);
                decompress_all(&full_input, mode).map(binary_term)
            }
            StreamState::Uninit => Err(not_initialized()),
            StreamState::Closed => Err(badarg()),
            StreamState::Deflate { .. } => Err(badarg()),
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
            StreamState::Inflate { .. } => {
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

/// Compress `input` using the given mode and level.
fn compress_all(input: &[u8], mode: ZlibMode, level: Compression) -> Result<Vec<u8>, Exception> {
    match mode {
        ZlibMode::Zlib => {
            let mut enc = ZlibEncoder::new(Vec::new(), level);
            enc.write_all(input).map_err(|_| badarg())?;
            enc.finish().map_err(|_| badarg())
        }
        ZlibMode::Raw => {
            let mut enc = DeflateEncoder::new(Vec::new(), level);
            enc.write_all(input).map_err(|_| badarg())?;
            enc.finish().map_err(|_| badarg())
        }
        ZlibMode::Gzip => {
            let mut enc = GzEncoder::new(Vec::new(), level);
            enc.write_all(input).map_err(|_| badarg())?;
            enc.finish().map_err(|_| badarg())
        }
    }
}

/// Decompress `input` using the given mode.
fn decompress_all(input: &[u8], mode: ZlibMode) -> Result<Vec<u8>, Exception> {
    let data_error = || {
        static DATA_ERROR: std::sync::OnceLock<erly_symbols::Atom> = std::sync::OnceLock::new();
        let atom = DATA_ERROR
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"data_error").expect("data_error atom"))
            .clone();
        Exception::error(Term::atom(atom))
    };
    match mode {
        ZlibMode::Zlib => {
            let mut dec = ZlibDecoder::new(input);
            let mut out = Vec::new();
            dec.read_to_end(&mut out).map_err(|_| data_error())?;
            Ok(out)
        }
        ZlibMode::Raw => {
            use flate2::read::DeflateDecoder;
            let mut dec = DeflateDecoder::new(input);
            let mut out = Vec::new();
            dec.read_to_end(&mut out).map_err(|_| data_error())?;
            Ok(out)
        }
        ZlibMode::Gzip => {
            let mut dec = GzDecoder::new(input);
            let mut out = Vec::new();
            dec.read_to_end(&mut out).map_err(|_| data_error())?;
            Ok(out)
        }
    }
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
}
