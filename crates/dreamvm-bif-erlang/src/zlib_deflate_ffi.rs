//! Raw libz-sys `z_stream` for the stateful `zlib:deflate*` path.
//!
//! `zlib:deflateParams/3` changes the compression level or strategy on a live
//! `z_stream`, so the pre- and post-change output chunks form one inflatable
//! stream. No safe Rust wrapper provides that exact operation:
//!
//! - `flate2::Compress::set_level` over the C `zlib` backend calls
//!   `deflateParams` with `next_out == NULL` (the state after `compress_vec`),
//!   which zlib rejects with `Z_STREAM_ERROR`, and flate2 then panics.
//! - flate2's pure-Rust `zlib-rs` backend's `set_level` works, but its deflate
//!   output is not byte-identical to OTP's zlib on larger inputs, which would
//!   break the required `compress`/`gzip`/`zip` byte-identity guard.
//!
//! So this module drives a `z_stream` directly via libz-sys, the same C zlib
//! flate2's `zlib` feature already links, giving control of `next_out` while
//! keeping streaming deflate output byte-identical to OTP.
//!
//! This is narrowly scoped, audited FFI: no safe wrapper exists for the exact
//! operation, so it is isolated to this one module. The `#[allow(unsafe_code)]`
//! below covers only this module; the rest of the crate is safe Rust under
//! `unsafe_code = "deny"` (see `Cargo.toml`).
//!
//! ## Safety model
//!
//! The `z_stream` lives in a `Box<MaybeUninit<z_stream>>`:
//! - It is zero-initialised, so `zalloc`/`zfree`/`opaque` are NULL and zlib uses
//!   its own internal allocator (it null-checks those fields and substitutes
//!   `zcalloc`/`zcfree`; it never calls the zeroed pointers). We never
//!   materialise a typed `z_stream` value (which would form invalid null `fn`
//!   pointers); every field is read or written through the raw pointer.
//! - The heap allocation gives a stable address, which `deflateInit2_` requires:
//!   it stores a back-pointer (`state->strm = strm`) that must stay valid for the
//!   stream's life. Moving a `RawDeflate` only moves the `Box` pointer, not the
//!   heap `z_stream`, so the back-pointer stays valid.
//! - `deflateEnd` runs exactly once, in `Drop`, freeing zlib's internal state.
//! - `next_in`/`next_out` only point at borrowed slices for the duration of a
//!   single FFI call and are reset to NULL afterwards; no dangling pointer
//!   survives a call. A bad level, strategy, or windowBits is a clean zlib error
//!   return (a typed init error at the BIF layer), never memory
//!   unsafety.
#![allow(unsafe_code)]

use std::mem::{MaybeUninit, size_of};
use std::os::raw::c_int;

use libz_sys::{
    Bytef, Z_DEFAULT_COMPRESSION, Z_DEFAULT_STRATEGY, Z_DEFLATED, Z_FILTERED, Z_FINISH,
    Z_FULL_FLUSH, Z_HUFFMAN_ONLY, Z_MEM_ERROR, Z_OK, Z_RLE, Z_STREAM_END, Z_STREAM_ERROR,
    Z_SYNC_FLUSH, Z_VERSION_ERROR, deflate, deflateEnd, deflateInit2_, deflateParams, deflateReset,
    deflateSetDictionary, uInt, z_stream, zlibVersion,
};

/// zlib `memLevel`. Mirrors OTP's `?DEFAULT_MEMLEVEL`, the value
/// `deflateInit/1,2` supply; `deflateInit/6` forwards the caller's. Required
/// for byte-identity with OTP -- memLevel selects zlib's internal hash-table
/// size and changes the compressed output.
pub(crate) const DEFAULT_MEM_LEVEL: c_int = 8;

/// zlib `windowBits` for the default zlib (header + Adler-32) format, used by
/// `deflateInit/1,2`. Mirrors OTP's `?DEFAULT_WBITS`.
pub(crate) const DEFAULT_WINDOW_BITS: c_int = 15;

/// `Z_DEFAULT_COMPRESSION` (-1). OTP's `arg_level(default)`; zlib maps it to
/// level 6 internally, so the stream is identical to an explicit level 6.
pub(crate) const LEVEL_DEFAULT: c_int = Z_DEFAULT_COMPRESSION;

/// zlib strategy constants exposed so the BIF layer can map OTP's strategy atoms
/// without importing libz-sys directly (keeps the FFI surface in this module).
pub(crate) const STRATEGY_DEFAULT: c_int = Z_DEFAULT_STRATEGY;
pub(crate) const STRATEGY_FILTERED: c_int = Z_FILTERED;
pub(crate) const STRATEGY_HUFFMAN_ONLY: c_int = Z_HUFFMAN_ONLY;
pub(crate) const STRATEGY_RLE: c_int = Z_RLE;

/// Output buffer size per `deflate` call. zlib produces identical compressed
/// bytes regardless of the output chunk size, so this only affects how many
/// times we loop, not the result.
const CHUNK: usize = 16 * 1024;

/// Flush mode for a `deflate` call, mirroring zlib's flush constants.
///
/// There is no `none` variant: `zlib:deflate(_, _, none)` buffers input in the
/// BIF layer and never reaches `RawDeflate::run` (the bytes surface on the next
/// non-`none` flush), so `Z_NO_FLUSH` is never needed here.
#[derive(Clone, Copy)]
pub(crate) enum DeflateFlush {
    /// `Z_SYNC_FLUSH`: flush to a byte boundary with a sync marker, keep open.
    Sync,
    /// `Z_FULL_FLUSH`: like sync but also resets the dictionary.
    Full,
    /// `Z_FINISH`: complete the stream (header trailer / checksum).
    Finish,
}

impl DeflateFlush {
    fn to_zlib(self) -> c_int {
        match self {
            DeflateFlush::Sync => Z_SYNC_FLUSH,
            DeflateFlush::Full => Z_FULL_FLUSH,
            DeflateFlush::Finish => Z_FINISH,
        }
    }
}

/// A live deflate `z_stream`, owned exclusively by one `DeflateStream`.
pub(crate) struct RawDeflate {
    strm: Box<MaybeUninit<z_stream>>,
}

/// Exact zlib initialization result needed by OTP's private NIF boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeflateInitError {
    Stream,
    Memory,
    Version,
    Other,
}

// SAFETY: `RawDeflate` exclusively owns its `z_stream`; nothing else aliases it.
// The raw pointers inside the stream are NULL between calls and only ever point
// at borrowed slices for the duration of a single FFI call (reset to NULL after).
// zlib's deflate state has no thread affinity, so moving ownership across threads
// is sound. This matches the `Send`-ness the previous `Box<flate2::Compress>`
// gave the enclosing `StreamState`.
unsafe impl Send for RawDeflate {}

impl RawDeflate {
    /// Initialise a deflate stream. `window_bits` follows zlib's convention:
    /// positive = zlib (header + Adler-32), negative = raw, `+16` = gzip.
    pub(crate) fn new(
        level: c_int,
        window_bits: c_int,
        mem_level: c_int,
        strategy: c_int,
    ) -> Result<Self, DeflateInitError> {
        let mut strm: Box<MaybeUninit<z_stream>> = Box::new(MaybeUninit::zeroed());
        let p = strm.as_mut_ptr();
        // SAFETY: `p` points at a zeroed, heap-stable z_stream (zalloc/zfree NULL
        // => zlib's own allocator). `zlibVersion()` returns a static C string and
        // `size_of` matches the struct deflateInit2_ was compiled against.
        let rc = unsafe {
            deflateInit2_(
                p,
                level,
                Z_DEFLATED,
                window_bits,
                mem_level,
                strategy,
                zlibVersion(),
                size_of::<z_stream>() as c_int,
            )
        };
        if rc == Z_OK {
            Ok(Self { strm })
        } else {
            // Init failed: no internal state was allocated, so there is nothing to
            // end; dropping the zeroed Box is sufficient.
            Err(match rc {
                Z_STREAM_ERROR => DeflateInitError::Stream,
                Z_MEM_ERROR => DeflateInitError::Memory,
                Z_VERSION_ERROR => DeflateInitError::Version,
                _ => DeflateInitError::Other,
            })
        }
    }

    /// Set a preset compression dictionary (valid only right after `new`, before
    /// any data is fed).
    pub(crate) fn set_dictionary(&mut self, dict: &[u8]) -> Result<(), ()> {
        let p = self.strm.as_mut_ptr();
        // SAFETY: `p` is an initialised stream; `dict` is a valid slice the kernel
        // of zlib copies during the call. No aliasing beyond the call.
        let rc = unsafe { deflateSetDictionary(p, dict.as_ptr(), dict.len() as uInt) };
        if rc == Z_OK { Ok(()) } else { Err(()) }
    }

    /// Feed `input` and run `deflate` with `flush`, returning all output produced.
    pub(crate) fn run(&mut self, input: &[u8], flush: DeflateFlush) -> Result<Vec<u8>, ()> {
        let zflush = flush.to_zlib();
        let p = self.strm.as_mut_ptr();
        // SAFETY: writing scalar/pointer fields through the raw pointer; `input`
        // stays borrowed for every `deflate` call below and is reset to NULL after.
        unsafe {
            (*p).next_in = input.as_ptr() as *mut Bytef;
            (*p).avail_in = input.len() as uInt;
        }

        let mut out = Vec::new();
        let mut buf = [0u8; CHUNK];
        loop {
            // SAFETY: point next_out at our stack buffer with CHUNK bytes of room.
            unsafe {
                (*p).next_out = buf.as_mut_ptr();
                (*p).avail_out = CHUNK as uInt;
            }
            // SAFETY: `p` is an initialised, exclusively-owned stream; next_in/
            // next_out and their avail_* are set above.
            let rc = unsafe { deflate(p, zflush) };
            if rc == Z_STREAM_ERROR {
                return Err(());
            }
            // SAFETY: reading the scalar avail_out the call just updated.
            let avail_out = unsafe { (*p).avail_out } as usize;
            let produced = CHUNK - avail_out;
            out.extend_from_slice(&buf[..produced]);

            let done = if matches!(flush, DeflateFlush::Finish) {
                rc == Z_STREAM_END
            } else {
                // For non-finish flushes, output-room remaining means all input was
                // consumed and the flush completed.
                avail_out != 0
            };
            if done {
                break;
            }
            // Belt-and-suspenders: if zlib made no progress and left room, stop
            // (e.g. a redundant sync flush on an already-flushed stream emits 0
            // bytes -- matching OTP's empty deflateParams "Progress").
            if produced == 0 && avail_out != 0 {
                break;
            }
        }

        // SAFETY: drop the borrowed-input pointer so no dangling pointer survives.
        unsafe {
            (*p).next_in = std::ptr::null_mut();
            (*p).avail_in = 0;
        }
        Ok(out)
    }

    /// Change the live compression level + strategy, mirroring OTP's NIF: hand
    /// `deflateParams` a 1-byte dummy buffer and treat a full dummy (pending data
    /// that did not fit) as an error. Returns any bytes `deflateParams` flushed
    /// (0 bytes when the stream was already flushed to a byte boundary, which the
    /// caller guarantees by sync-flushing first).
    pub(crate) fn params(&mut self, level: c_int, strategy: c_int) -> Result<Vec<u8>, ()> {
        let p = self.strm.as_mut_ptr();
        let mut dummy = [0u8; 1];
        // SAFETY: no input pending; point next_out at the 1-byte dummy.
        unsafe {
            (*p).next_in = std::ptr::null_mut();
            (*p).avail_in = 0;
            (*p).next_out = dummy.as_mut_ptr();
            (*p).avail_out = 1;
        }
        // SAFETY: `p` is an initialised, exclusively-owned stream.
        let rc = unsafe { deflateParams(p, level, strategy) };
        // SAFETY: reading the scalar avail_out the call just updated.
        let avail_out = unsafe { (*p).avail_out };
        if avail_out == 0 {
            // The dummy buffer filled: pending data did not fit, which only happens
            // if the caller failed to flush first. OTP returns Z_STREAM_ERROR here.
            return Err(());
        }
        if rc != Z_OK {
            return Err(());
        }
        let produced = 1 - avail_out as usize;
        Ok(dummy[..produced].to_vec())
    }

    /// Reset the stream to its post-`deflateInit` state, preserving level,
    /// strategy and windowBits (zlib's `deflateReset` contract).
    pub(crate) fn reset(&mut self) -> Result<(), ()> {
        let p = self.strm.as_mut_ptr();
        // SAFETY: `p` is an initialised, exclusively-owned stream.
        let rc = unsafe { deflateReset(p) };
        if rc == Z_OK { Ok(()) } else { Err(()) }
    }
}

impl Drop for RawDeflate {
    fn drop(&mut self) {
        let p = self.strm.as_mut_ptr();
        // SAFETY: `RawDeflate` is only constructed by `new`, which returns `Err`
        // (no `RawDeflate`) when `deflateInit2_` fails, so a live value always has
        // an initialised stream. Drop runs once, so `deflateEnd` frees zlib's
        // internal state exactly once. Its return value is best-effort here.
        unsafe {
            let _ = deflateEnd(p);
        }
    }
}
