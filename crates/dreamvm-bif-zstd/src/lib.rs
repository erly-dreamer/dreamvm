//! `dreamvm-bif-zstd`: the OTP 28 `zstd` stdlib module's one-shot codec, as
//! native dirty-CPU BIFs (NIF-5, the first NIF-boundary consumer).
//!
//! ## What this crate is
//!
//! `zstd:compress/1` and `zstd:decompress/1` answered by compiled-in Rust
//! (over libzstd), the way `crypto:*` is. OTP's `zstd` module is NIF-backed
//! (`-on_load` calls `erlang:load_nif("zstd", zstd)`); DREAM fake-`ok`s that
//! load (see `runtime_code_loading.rs`) so the module commits, then answers the
//! MFAs natively -- `zstd.beam` never runs its C-NIF codec loop. This closes the
//! `zstd` honest-`notsup` surface (ADR 0025 "NIF support" = the Erlang-visible
//! contract satisfied by Rust, differentially verified; the `.so` never loads).
//!
//! ## Why interception at the module MFA, not the low-level NIF
//!
//! OTP's one-shot `zstd:compress/2` is NOT a single NIF call: its `.beam` body
//! builds a compression context, sets the pledged source size, and runs a
//! `codec_loop` over the streaming `compress_stream_nif` accumulating an
//! iolist. Emulating that low-level streaming protocol would mean porting the
//! context/stream/flush NIF surface (the `Resource<T>` streaming API, which
//! defers). Intercepting the high-level `zstd:compress` / `zstd:decompress`
//! MFAs with a one-shot native kernel is both simpler and the ADR 0025 shape.
//!
//! ## Dirty-CPU + the cancel token
//!
//! Compression/decompression is unbounded CPU over a binary, so both BIFs are
//! `#[bif(schedule = "dirty_cpu")]`: the body runs on the tokio blocking pool
//! behind the NIF-4 cancellable trap, keeping the scheduler thread free. libzstd
//! is invoked one-shot (`encode_all` / `decode_all`), a single uninterruptible C
//! call, so the closure can only observe cancellation at ENTRY (before the call
//! starts) -- the documented "non-checkpointing CPU closure" limit. A killed
//! process's in-flight libzstd call therefore runs to completion on its pool
//! thread; a future streaming surface (chunked) could checkpoint between blocks.
//!
//! ## First-surface scope + known limitations (flagged, never silent)
//!
//! Shipped: `zstd:compress/1,2` + `zstd:decompress/1,2`, over BINARY input.
//! `compress/2` honors `#{compressionLevel => N}` (libzstd range -22..22;
//! default 3 for `#{}`); `decompress/2` accepts `#{}` (== `decompress/1`). Any
//! option key beyond `compressionLevel` (compress) or any key at all
//! (decompress) raises loud `error:notsup`. Deferred, each a documented
//! `notsup`/`badarg` until its surface lands:
//! - dictionary + advanced params (windowLog/strategy/LDM/frame params on
//!   compress; dictionary/windowLogMax on decompress).
//! - iodata (iolist) input: `Vec<u8>` decodes from a binary only; an iolist
//!   argument raises `badarg` (OTP accepts iodata). Follow-on.
//! - the streaming/context/dict API (`context`, `stream`, `flush`, `finish`,
//!   `set_parameter`, `dict`): the `Resource<T>` surface. A context tuple in
//!   the `Options` position (`{compress, Ref}`) is not a map -> `badarg`.
//! - `term_to_binary(T, [{compressed, zstd}])`: a separate erts surface that
//!   reuses this backend; follow-on.
//!
//! ## Differential contract (ADR 0008) -- a PRINCIPLED, KNOWN divergence
//!
//! zstd frames are non-canonical (libzstd's own output varies across versions,
//! levels, and platforms), so DREAM's `compress` output is NOT byte-compared to
//! OTP's -- that would be both over-strict and unachievable. The differential is
//! cross-impl ROUND-TRIP, which proves behavioural equivalence (the observable
//! is the decompressed bytes):
//! - `decompress` is byte-EXACT: `our_decompress(frame) == original` for frames
//!   from BOTH backends -- the strong test.
//! - `compress`: `decompress(compress(X)) == X`, plus
//!   `OTP_decompress(our_compress(X)) == X` and `our_decompress(OTP_compress(X))
//!   == X` -- DREAM emits OTP-readable frames and reads OTP's.
//!
//! This exclusion from byte-comparison is the same discipline as the file-BIF
//! `{error, closed}` deviation: documented here and in the differential test, so
//! a reader sees WHY compress output is not byte-matched.

mod backend;
mod dispatch;

pub use dispatch::{BIF_REGISTRY, BifEntry};

use dreamvm_error::Exception;
use dreamvm_nif::{FromTerm, TermError};
use dreamvm_resources::cancel::CancelToken;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

use dreamvm_bif_macro::bif;

/// `error:notsup` -- raised for an options key beyond this first surface's
/// support (loud, never a silent drop). The advanced compress/decompress
/// parameters + dictionary land with the streaming/context surface.
fn notsup_exception() -> Exception {
    Exception::error(Term::atom(Atom::from_utf8(b"notsup").expect("static atom")))
}

/// Iterate an options map's `(key, value)` pairs uniformly across the small
/// (`SortedMap`) and large (`HamtMap`) representations. An options map is tiny
/// so it is always small in practice; the large arm keeps the decode total.
/// Returns `Err` (`WrongType`) if the term is not a map.
fn map_pairs(term: &Term) -> Result<Vec<(Term, Term)>, TermError> {
    match term.view() {
        ReprView::Map(sm) => Ok(sm.as_slice().to_vec()),
        ReprView::HamtMap(hamt) => Ok(hamt.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
        _ => Err(TermError::WrongType {
            expected: "options map",
        }),
    }
}

/// Owned, `Send` decode of a `zstd:compress/2` options map. First surface:
/// only `compressionLevel`. Any other key sets `unsupported` so the BIF body
/// raises `notsup` (the decode itself only fails -- `badarg` -- for a non-map
/// or a non-integer `compressionLevel`, both genuine type errors).
struct CompressOpts {
    level: i32,
    unsupported: bool,
}

impl<'a> FromTerm<'a> for CompressOpts {
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        let level_key = Term::atom(Atom::from_utf8(b"compressionLevel").expect("static atom"));
        let mut level = backend::DEFAULT_LEVEL;
        let mut unsupported = false;
        for (k, v) in map_pairs(term)? {
            if k == level_key {
                match v.view() {
                    ReprView::Int(n) => level = n as i32,
                    _ => {
                        return Err(TermError::WrongType {
                            expected: "integer compressionLevel",
                        });
                    }
                }
            } else {
                unsupported = true;
            }
        }
        Ok(CompressOpts { level, unsupported })
    }
}

/// Owned, `Send` decode of a `zstd:decompress/2` options map. First surface
/// supports no decompress parameters (dictionary / windowLogMax defer to the
/// Resource<T> surface), so a non-empty map sets `unsupported` -> `notsup`; an
/// empty map behaves like `decompress/1`.
struct DecompressOpts {
    unsupported: bool,
}

impl<'a> FromTerm<'a> for DecompressOpts {
    fn from_term(term: &'a Term) -> Result<Self, TermError> {
        Ok(DecompressOpts {
            unsupported: !map_pairs(term)?.is_empty(),
        })
    }
}

/// `zstd:compress(Data) -> iodata()` -- compress a binary at libzstd's default
/// level (3), the same default as OTP's `zstd:compress/1`.
///
/// Returns a single binary (valid `iodata()`); OTP returns an iolist of chunks.
/// Both decompress to `Data`; the representation is not observable-equivalent
/// and is excluded from byte-comparison (see the crate-level differential note).
#[bif(
    module = "zstd",
    name = "compress",
    arity = 1,
    cost = 100,
    schedule = "dirty_cpu"
)]
fn bif_compress_1(data: Vec<u8>, token: CancelToken) -> Result<Term, Exception> {
    // A kill that landed before the pool picked up this closure: bail early
    // (the result is discarded -- the trap future was dropped). libzstd's
    // one-shot call below is uninterruptible, so this ENTRY check is the only
    // cancellation point.
    if token.is_cancelled() {
        return Ok(Term::binary(Vec::new()));
    }
    let frame = backend::compress(&data, backend::DEFAULT_LEVEL)
        .map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term::binary(frame))
}

/// `zstd:decompress(Data) -> iodata()` -- decompress a complete zstd frame back
/// to its original bytes.
///
/// A truncated or malformed frame raises `badarg` (OTP raises
/// `{zstd_error, Msg}`; the error-shape divergence is documented -- valid frames
/// are the differential-tested path).
#[bif(
    module = "zstd",
    name = "decompress",
    arity = 1,
    cost = 100,
    schedule = "dirty_cpu"
)]
fn bif_decompress_1(data: Vec<u8>, token: CancelToken) -> Result<Term, Exception> {
    if token.is_cancelled() {
        return Ok(Term::binary(Vec::new()));
    }
    let bytes = backend::decompress(&data).map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term::binary(bytes))
}

/// `zstd:compress(Data, Options) -> iodata()` -- compress a binary honoring
/// `#{compressionLevel => N}` (libzstd range -22..22; default 3 for `#{}`). Any
/// options key beyond `compressionLevel` raises `error:notsup` (the streaming/
/// dictionary parameters defer to the Resource<T> surface). A context tuple in
/// the `Options` position (OTP's `{compress, Ref}` form) is not a map, so it
/// raises `badarg` -- that reuse-the-context path is the deferred streaming API.
#[bif(
    module = "zstd",
    name = "compress",
    arity = 2,
    cost = 100,
    schedule = "dirty_cpu"
)]
fn bif_compress_2(
    data: Vec<u8>,
    opts: CompressOpts,
    token: CancelToken,
) -> Result<Term, Exception> {
    if opts.unsupported {
        return Err(notsup_exception());
    }
    if token.is_cancelled() {
        return Ok(Term::binary(Vec::new()));
    }
    let frame =
        backend::compress(&data, opts.level).map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term::binary(frame))
}

/// `zstd:decompress(Data, Options) -> iodata()` -- decompress honoring an EMPTY
/// options map (`#{}`, == `decompress/1`). Any decompress parameter (dictionary,
/// windowLogMax) raises `error:notsup` on this first surface.
#[bif(
    module = "zstd",
    name = "decompress",
    arity = 2,
    cost = 100,
    schedule = "dirty_cpu"
)]
fn bif_decompress_2(
    data: Vec<u8>,
    opts: DecompressOpts,
    token: CancelToken,
) -> Result<Term, Exception> {
    if opts.unsupported {
        return Err(notsup_exception());
    }
    if token.is_cancelled() {
        return Ok(Term::binary(Vec::new()));
    }
    let bytes = backend::decompress(&data).map_err(|_| Exception::badarg_no_interner())?;
    Ok(Term::binary(bytes))
}

/// The `zstd` atom -- the module name, for callers building MFA references.
#[doc(hidden)]
pub fn zstd_module_atom() -> Atom {
    Atom::from_utf8(b"zstd").expect("static atom")
}
