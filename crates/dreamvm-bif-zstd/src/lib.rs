//! `dreamvm-bif-zstd`: the OTP `zstd` stdlib module, answered natively over
//! libzstd (NIF-5). DREAM implements the low-level `-nifs([...])` primitives;
//! the real `zstd.beam` bytecode drives them.
//!
//! ## Why the low-level NIF surface, not the high-level MFAs
//!
//! OTP's `zstd` is NIF-backed. `zstd.beam` carries the *orchestration* as
//! ordinary bytecode -- `context/2` builds a context and applies options,
//! `compress/2`/`decompress/2` run `codec_loop` over the streaming NIF,
//! `finish/2` runs `finish_1`, `stream/2` handles the `iodata`/`iovec` split,
//! `dict/2,3` wraps the dict NIFs, `get_dict_id/1` routes frame-vs-dict via
//! `get_frame_header/1`. Only the leaves are native: `init_compress_nif`,
//! `compress_stream_nif`, `set_compress_parameter_nif`, ... DREAM answers
//! exactly those ~23 leaves, so the entire surface -- one-shot, streaming,
//! dictionary, parameters, frame introspection -- works by running OTP's own
//! bytecode over DREAM's primitives. (Earlier the one-shot `compress`/
//! `decompress` MFAs were intercepted directly; that shadowed the beam,
//! returned a single binary where OTP returns an iolist, and could not honour
//! `#{dictionary => ...}`. Driving the beam is both simpler and more faithful.)
//!
//! DREAM fake-`ok`s `zstd:on_load/0`'s `load_nif` (see
//! `dreamvm-interp`'s `runtime_code_loading.rs`) so `zstd.beam` commits, and the
//! `-nifs([...])` local-call BIF intercept (`dreamvm-ir`'s lower pass) routes
//! the module's own local calls to these native BIFs -- the `.so` never loads
//! (ADR 0025: "NIF support" = the Erlang-visible contract satisfied by Rust).
//!
//! ## Streaming is bounded, so these NIFs are regular (not dirty)
//!
//! Each `*_stream_nif` call compresses/decompresses at most one output-buffer
//! chunk before returning, exactly as OTP marks them regular (flag 0). The
//! `codec_loop` bytecode yields between calls under normal reduction accounting,
//! so a large payload never monopolises a scheduler thread -- the "compression
//! is unbounded CPU" concern the retired one-shot faced is dissolved by the
//! chunked loop. See `backend.rs`.
//!
//! ## Ownership (`not_on_controlling_process`)
//!
//! A libzstd context is single-owner in OTP (`get_zstd_context` compares the
//! caller pid to the creator). DREAM captures the creating process
//! (`owning_pid_attribution`) at `init_*_nif` and enforces the same guard on
//! every subsequent context NIF; a cross-process use raises
//! `error:not_on_controlling_process`. Off a scheduler slot (unit tests) there
//! is no ambient pid, so the guard is inert -- single-process test use is
//! unaffected.
//!
//! ## Differential contract (ADR 0008)
//!
//! zstd frames are non-canonical (output varies by libzstd version / level /
//! platform), so compressed output is not byte-compared to OTP's. The
//! differential is cross-impl round-trip + interop, which is what a user
//! observes: a frame DREAM produces decompresses under OTP 29 and the `zstd`
//! CLI, and DREAM decompresses their frames -- byte-exact on the decoded bytes.
//! DREAM uses the same libzstd (1.5.x) OTP bundles, so interop is structural.
//!
//! ## `get_parameter/2` fidelity (verified against the OTP 29 oracle)
//!
//! Served from tracked set-values plus each parameter's fresh-context default:
//! `compressionLevel` = 3, `windowLog`/LDM/... = 0, `strategy` = `default`,
//! `windowLogMax` = 27 -- all confirmed against OTP 29. Two deliberate matches
//! to OTP's own behaviour:
//!
//! - **Boolean flags always read back `false`** (`checksumFlag`,
//!   `contentSizeFlag`, `dictIDFlag`, `enableLongDistanceMatching`), even
//!   immediately after being set `true`. OTP's `get_compress_parameter_nif`
//!   returns `res ? true : false` on `ZSTD_CCtx_getParameter`'s success code
//!   (`0`), not the value -- so it is always `false`. DREAM matches this (NO
//!   SURPRISES). Looks like an upstream bug; worth an OTP issue.
//! - A query of an *unset* integer parameter that libzstd would silently clamp
//!   on a future set returns the tracked/default value, which is the one narrow
//!   case the tracked model need not match a live `ZSTD_CCtx_getParameter`.
//!
//! Flagged here, not silent.

mod backend;
mod dispatch;

pub use dispatch::{BIF_REGISTRY, BifEntry};

use backend::{
    CodecOutcome, CompressCtx, CompressDict, DecompressCtx, DecompressDict, EndDirective,
    ParamError, ParamGet, ParamValue,
};
use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_nif::{Bytes, EncodeExt};
use dreamvm_resources::Resource;
use dreamvm_resources::async_bif::owning_pid_attribution;
use dreamvm_term::{Pid, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

/// A first-party (compile-time) atom term -- untabled, bounded by the type.
fn atom(name: &str) -> Term {
    Term::atom(Atom::known(name))
}

fn ok() -> Term {
    atom("ok")
}

fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

/// `error:not_on_controlling_process` -- a context used off its creating
/// process (OTP `get_zstd_context`).
fn not_on_controlling_process() -> Exception {
    Exception::error(atom("not_on_controlling_process"))
}

/// `error:{zstd_error, <<Msg>>}` -- a libzstd error, the shape
/// `zstd:get_frame_header/1` catches and `make_zstd_error` produces.
fn zstd_error(msg: &str) -> Exception {
    Exception::error(Term::tuple(vec![
        atom("zstd_error"),
        Term::binary(msg.as_bytes().to_vec()),
    ]))
}

/// Map a [`ParamError`] to the precise OTP exception, given the original key /
/// value terms for the `{badarg, {invalid_*, _}}` reasons.
fn param_exception(e: ParamError, key: &Term, value: &Term) -> Exception {
    match e {
        ParamError::InvalidKey => Exception::error(Term::tuple(vec![
            atom("badarg"),
            Term::tuple(vec![atom("invalid_key"), key.clone()]),
        ])),
        ParamError::InvalidValue => Exception::error(Term::tuple(vec![
            atom("badarg"),
            Term::tuple(vec![atom("invalid_value"), value.clone()]),
        ])),
        ParamError::Zstd(msg) => zstd_error(&msg),
    }
}

/// Encode a `get_parameter` result as its term (integer / boolean atom /
/// strategy atom).
fn param_get_term(g: ParamGet) -> Term {
    match g {
        ParamGet::Int(n) => Term::int(n),
        ParamGet::Bool(b) => atom(if b { "true" } else { "false" }),
        ParamGet::Strategy(s) => atom(s),
    }
}

/// Decode a `set_parameter` value term into the representation-agnostic
/// [`ParamValue`]. `None` for a value that is neither an integer nor an atom --
/// an `invalid_value` for every parameter kind, matching the C NIF.
fn decode_param_value(t: &Term) -> Option<ParamValue> {
    if let Some(a) = t.as_atom() {
        return Some(match a.atom().as_str() {
            "true" => ParamValue::Bool(true),
            "false" => ParamValue::Bool(false),
            other => ParamValue::Atom(other.to_owned()),
        });
    }
    match t.view() {
        ReprView::Int(n) => Some(ParamValue::Int(n)),
        _ => None,
    }
}

/// Decode a BIF argument term into `T` via [`Decode`], folding a type
/// mismatch to `badarg` -- the same contract a C NIF's `enif_get_*` failure
/// produces. Normal (non-dirty) BIFs receive raw `Term`s from the `#[bif]`
/// shim, so each typed argument is decoded here at the top of the body.
fn decode<T: dreamvm_nif::Decode>(t: &Term) -> Result<T, Exception> {
    T::decode(dreamvm_nif::TermRef::new(t)).map_err(|_| badarg())
}

/// Borrowed twin of [`decode`] for the zero-copy set (`&[u8]`).
fn decode_ref<'a, T: dreamvm_nif::DecodeRef<'a>>(t: &'a Term) -> Result<T, Exception> {
    T::decode_ref(dreamvm_nif::TermRef::new(t)).map_err(|_| badarg())
}

// ---------------------------------------------------------------------------
// Context access + owner guard
// ---------------------------------------------------------------------------

/// Types that record their creating process for the controlling-process guard.
trait Owned {
    fn owner(&self) -> Option<&Pid>;
}
impl Owned for CompressCtx {
    fn owner(&self) -> Option<&Pid> {
        CompressCtx::owner(self)
    }
}
impl Owned for DecompressCtx {
    fn owner(&self) -> Option<&Pid> {
        DecompressCtx::owner(self)
    }
}

/// Enforce OTP's context guards, then run `f` on `&mut T`:
///
/// - a closed / freed context is `badarg` (OTP's `handle == NULL` check);
/// - a use by a process other than the creator is
///   `not_on_controlling_process`.
///
/// The owner check is skipped when there is no ambient pid (off a scheduler
/// slot) -- single-process test use is unaffected.
fn with_ctx_mut<T: Owned + Send + Sync + 'static, R>(
    ctx: &Resource<T>,
    f: impl FnOnce(&mut T) -> Result<R, Exception>,
) -> Result<R, Exception> {
    let ambient = owning_pid_attribution();
    match ctx.with_value_mut(|c| {
        if let (Some(owner), Some(a)) = (c.owner(), ambient.as_ref())
            && owner != a
        {
            return Err(not_on_controlling_process());
        }
        f(c)
    }) {
        Ok(inner) => inner,
        Err(_closed) => Err(badarg()),
    }
}

/// Shared-borrow counterpart of [`with_ctx_mut`] for the read-only NIFs
/// (`get_*_parameter_nif`).
fn with_ctx<T: Owned + Send + Sync + 'static, R>(
    ctx: &Resource<T>,
    f: impl FnOnce(&T) -> Result<R, Exception>,
) -> Result<R, Exception> {
    let ambient = owning_pid_attribution();
    match ctx.with_value(|c| {
        if let (Some(owner), Some(a)) = (c.owner(), ambient.as_ref())
            && owner != a
        {
            return Err(not_on_controlling_process());
        }
        f(c)
    }) {
        Ok(inner) => inner,
        Err(_closed) => Err(badarg()),
    }
}

/// Build the `{continue|flush|done, ...}` result term for a codec step, exactly
/// as `codec_nif` in `zstd_nif.c`.
fn codec_term(outcome: CodecOutcome) -> Term {
    match outcome {
        CodecOutcome::ContinueRem { remainder, output } => Term::tuple(vec![
            atom("continue"),
            Term::binary(remainder),
            Term::binary(output),
        ]),
        CodecOutcome::Continue { output } => {
            Term::tuple(vec![atom("continue"), Term::binary(output)])
        }
        CodecOutcome::Flush { output } => Term::tuple(vec![atom("flush"), Term::binary(output)]),
        CodecOutcome::Done { output } => Term::tuple(vec![atom("done"), Term::binary(output)]),
    }
}

// ===========================================================================
// Compression context NIFs
// ===========================================================================

#[bif(module = "zstd", name = "init_compress_nif", arity = 0, cost = 20)]
fn init_compress_nif() -> Result<Term, Exception> {
    let ctx = CompressCtx::new(owning_pid_attribution());
    Ok(Resource::new_nif(ctx).to_term())
}

#[bif(module = "zstd", name = "compress_stream_nif", arity = 3, cost = 100)]
fn compress_stream_nif(ctx: Term, data: Term, directive: Term) -> Result<Term, Exception> {
    let ctx: Resource<CompressCtx> = decode(&ctx)?;
    // Borrow the input's byte backing (zero-copy) rather than copying it into a
    // fresh `Vec`; `stream` only reads it. A single `binary()` is the shape the
    // `zstd` Erlang wrapper hands the NIF (it runs `iolist_to_binary/1` first),
    // and `DecodeRef for &[u8]` accepts/rejects exactly what `Vec<u8>` did.
    let data: &[u8] = decode_ref(&data)?;
    let directive: i64 = decode(&directive)?;
    let dir = EndDirective::from_i64(directive).ok_or_else(badarg)?;
    with_ctx_mut(&ctx, |c| {
        c.stream(data, dir)
            .map(codec_term)
            .map_err(|e| zstd_error(&e.0))
    })
}

#[bif(
    module = "zstd",
    name = "set_pledged_src_size_nif",
    arity = 2,
    cost = 20
)]
fn set_pledged_src_size_nif(ctx: Term, size: Term) -> Result<Term, Exception> {
    let ctx: Resource<CompressCtx> = decode(&ctx)?;
    let size: u64 = decode(&size)?;
    with_ctx_mut(&ctx, |c| {
        c.set_pledged_src_size(size)
            .map(|_| ok())
            .map_err(|e| zstd_error(&e.0))
    })
}

#[bif(
    module = "zstd",
    name = "set_compress_parameter_nif",
    arity = 3,
    cost = 20
)]
fn set_compress_parameter_nif(ctx: Term, key: Term, value: Term) -> Result<Term, Exception> {
    let ctx: Resource<CompressCtx> = decode(&ctx)?;
    let pv = decode_param_value(&value);
    with_ctx_mut(&ctx, |c| {
        let key_name = key.as_atom().map(|a| a.atom().as_str().to_owned());
        let result = match (key_name, pv) {
            (Some(k), Some(v)) => c.set_parameter(&k, &v),
            // A non-atom key names no parameter -> invalid_key (OTP's
            // `get_cparam` returns 0). A non-int/atom value is invalid_value.
            (None, _) => Err(ParamError::InvalidKey),
            (Some(_), None) => Err(ParamError::InvalidValue),
        };
        result
            .map(|_| ok())
            .map_err(|e| param_exception(e, &key, &value))
    })
}

#[bif(
    module = "zstd",
    name = "get_compress_parameter_nif",
    arity = 2,
    cost = 20
)]
fn get_compress_parameter_nif(ctx: Term, key: Term) -> Result<Term, Exception> {
    let ctx: Resource<CompressCtx> = decode(&ctx)?;
    with_ctx(&ctx, |c| {
        let key_name = key.as_atom().map(|a| a.atom().as_str().to_owned());
        match key_name {
            Some(k) => c
                .get_parameter(&k)
                .map(param_get_term)
                .map_err(|e| param_exception(e, &key, &key)),
            None => Err(param_exception(ParamError::InvalidKey, &key, &key)),
        }
    })
}

#[bif(
    module = "zstd",
    name = "load_compress_dictionary_nif",
    arity = 2,
    cost = 60
)]
fn load_compress_dictionary_nif(ctx: Term, dict: Term) -> Result<Term, Exception> {
    let ctx: Resource<CompressCtx> = decode(&ctx)?;
    let dict: Bytes = decode(&dict)?; // owned binary (was Vec<u8>-as-binary; now the Bytes newtype, v0.8 B2)
    with_ctx_mut(&ctx, |c| {
        c.load_dictionary(&dict)
            .map(|_| ok())
            .map_err(|e| zstd_error(&e.0))
    })
}

#[bif(
    module = "zstd",
    name = "ref_compress_dictionary_nif",
    arity = 2,
    cost = 20
)]
fn ref_compress_dictionary_nif(ctx: Term, dict: Term) -> Result<Term, Exception> {
    let ctx: Resource<CompressCtx> = decode(&ctx)?;
    let dict: Resource<CompressDict> = decode(&dict)?;
    with_ctx_mut(&ctx, |c| {
        c.ref_cdict(&dict)
            .map(|_| ok())
            .map_err(|e| zstd_error(&e.0))
    })
}

#[bif(module = "zstd", name = "compress_reset_nif", arity = 1, cost = 20)]
fn compress_reset_nif(ctx: Term) -> Result<Term, Exception> {
    let ctx: Resource<CompressCtx> = decode(&ctx)?;
    with_ctx_mut(&ctx, |c| {
        c.reset();
        Ok(ok())
    })
}

#[bif(module = "zstd", name = "compress_close_nif", arity = 1, cost = 20)]
fn compress_close_nif(ctx: Term) -> Result<Term, Exception> {
    let ctx: Resource<CompressCtx> = decode(&ctx)?;
    // `close` drops the wrapped context immediately (OTP's
    // `enif_release_resource` / free); subsequent use sees a closed resource ->
    // badarg. Idempotent and owner-agnostic (OTP's close does not owner-check).
    ctx.close();
    Ok(ok())
}

// ===========================================================================
// Decompression context NIFs
// ===========================================================================

#[bif(module = "zstd", name = "init_decompress_nif", arity = 0, cost = 20)]
fn init_decompress_nif() -> Result<Term, Exception> {
    let ctx = DecompressCtx::new(owning_pid_attribution());
    Ok(Resource::new_nif(ctx).to_term())
}

#[bif(module = "zstd", name = "decompress_stream_nif", arity = 3, cost = 100)]
fn decompress_stream_nif(ctx: Term, data: Term, directive: Term) -> Result<Term, Exception> {
    let ctx: Resource<DecompressCtx> = decode(&ctx)?;
    // Zero-copy borrow of the compressed input (read-only); see the mirror note
    // in `compress_stream_nif`.
    let data: &[u8] = decode_ref(&data)?;
    let directive: i64 = decode(&directive)?;
    let dir = EndDirective::from_i64(directive).ok_or_else(badarg)?;
    with_ctx_mut(&ctx, |c| {
        c.stream(data, dir)
            .map(codec_term)
            .map_err(|e| zstd_error(&e.0))
    })
}

#[bif(
    module = "zstd",
    name = "set_decompress_parameter_nif",
    arity = 3,
    cost = 20
)]
fn set_decompress_parameter_nif(ctx: Term, key: Term, value: Term) -> Result<Term, Exception> {
    let ctx: Resource<DecompressCtx> = decode(&ctx)?;
    let pv = decode_param_value(&value);
    with_ctx_mut(&ctx, |c| {
        let key_name = key.as_atom().map(|a| a.atom().as_str().to_owned());
        let result = match (key_name, pv) {
            (Some(k), Some(v)) => c.set_parameter(&k, &v),
            (None, _) => Err(ParamError::InvalidKey),
            (Some(_), None) => Err(ParamError::InvalidValue),
        };
        result
            .map(|_| ok())
            .map_err(|e| param_exception(e, &key, &value))
    })
}

#[bif(
    module = "zstd",
    name = "get_decompress_parameter_nif",
    arity = 2,
    cost = 20
)]
fn get_decompress_parameter_nif(ctx: Term, key: Term) -> Result<Term, Exception> {
    let ctx: Resource<DecompressCtx> = decode(&ctx)?;
    with_ctx(&ctx, |c| {
        let key_name = key.as_atom().map(|a| a.atom().as_str().to_owned());
        match key_name {
            Some(k) => c
                .get_parameter(&k)
                .map(param_get_term)
                .map_err(|e| param_exception(e, &key, &key)),
            None => Err(param_exception(ParamError::InvalidKey, &key, &key)),
        }
    })
}

#[bif(
    module = "zstd",
    name = "load_decompress_dictionary_nif",
    arity = 2,
    cost = 60
)]
fn load_decompress_dictionary_nif(ctx: Term, dict: Term) -> Result<Term, Exception> {
    let ctx: Resource<DecompressCtx> = decode(&ctx)?;
    let dict: Bytes = decode(&dict)?; // owned binary (was Vec<u8>-as-binary; now the Bytes newtype, v0.8 B2)
    with_ctx_mut(&ctx, |c| {
        c.load_dictionary(&dict)
            .map(|_| ok())
            .map_err(|e| zstd_error(&e.0))
    })
}

#[bif(
    module = "zstd",
    name = "ref_decompress_dictionary_nif",
    arity = 2,
    cost = 20
)]
fn ref_decompress_dictionary_nif(ctx: Term, dict: Term) -> Result<Term, Exception> {
    let ctx: Resource<DecompressCtx> = decode(&ctx)?;
    let dict: Resource<DecompressDict> = decode(&dict)?;
    with_ctx_mut(&ctx, |c| {
        c.ref_ddict(&dict)
            .map(|_| ok())
            .map_err(|e| zstd_error(&e.0))
    })
}

#[bif(module = "zstd", name = "decompress_reset_nif", arity = 1, cost = 20)]
fn decompress_reset_nif(ctx: Term) -> Result<Term, Exception> {
    let ctx: Resource<DecompressCtx> = decode(&ctx)?;
    with_ctx_mut(&ctx, |c| {
        c.reset();
        Ok(ok())
    })
}

#[bif(module = "zstd", name = "decompress_close_nif", arity = 1, cost = 20)]
fn decompress_close_nif(ctx: Term) -> Result<Term, Exception> {
    let ctx: Resource<DecompressCtx> = decode(&ctx)?;
    ctx.close();
    Ok(ok())
}

// ===========================================================================
// Dictionary NIFs
// ===========================================================================

#[bif(module = "zstd", name = "create_cdict_nif", arity = 2, cost = 100)]
fn create_cdict_nif(dict: Term, level: Term) -> Result<Term, Exception> {
    let dict: Bytes = decode(&dict)?; // owned binary (was Vec<u8>-as-binary; now the Bytes newtype, v0.8 B2)
    let level: i64 = decode(&level)?;
    let level = i32::try_from(level).map_err(|_| badarg())?;
    match backend::create_cdict(&dict, level) {
        Some(cdict) => Ok(Resource::new_nif(cdict).to_term()),
        // The (rare) null return; the beam wraps the nif result, so this value
        // surfaces as `{ok, {cdict, {error, invalid_compress_dict}}}` -- matching
        // OTP's `create_cdict_nif` returning the same tuple.
        None => Ok(Term::tuple(vec![
            atom("error"),
            atom("invalid_compress_dict"),
        ])),
    }
}

#[bif(module = "zstd", name = "create_ddict_nif", arity = 1, cost = 100)]
fn create_ddict_nif(dict: Term) -> Result<Term, Exception> {
    let dict: Bytes = decode(&dict)?; // owned binary (was Vec<u8>-as-binary; now the Bytes newtype, v0.8 B2)
    match backend::create_ddict(&dict) {
        Some(ddict) => Ok(Resource::new_nif(ddict).to_term()),
        None => Ok(Term::tuple(vec![
            atom("error"),
            atom("invalid_decompress_dict"),
        ])),
    }
}

#[bif(
    module = "zstd",
    name = "getDictId_fromCDict_nif",
    arity = 1,
    cost = 10
)]
fn get_dict_id_from_cdict_nif(dict: Term) -> Result<Term, Exception> {
    let dict: Resource<CompressDict> = decode(&dict)?;
    dict.with_value(|d| backend::cdict_id(d).to_term())
        .map_err(|_| badarg())
}

#[bif(
    module = "zstd",
    name = "getDictId_fromDDict_nif",
    arity = 1,
    cost = 10
)]
fn get_dict_id_from_ddict_nif(dict: Term) -> Result<Term, Exception> {
    let dict: Resource<DecompressDict> = decode(&dict)?;
    dict.with_value(|d| backend::ddict_id(d).to_term())
        .map_err(|_| badarg())
}

#[bif(module = "zstd", name = "getDictId_fromDict_nif", arity = 1, cost = 10)]
fn get_dict_id_from_dict_nif(dict: Term) -> Result<Term, Exception> {
    let dict: Bytes = decode(&dict)?; // owned binary (was Vec<u8>-as-binary; now the Bytes newtype, v0.8 B2)
    Ok(backend::dict_id_from_dict(&dict).to_term())
}

#[bif(
    module = "zstd",
    name = "getDictId_fromFrame_nif",
    arity = 1,
    cost = 10
)]
fn get_dict_id_from_frame_nif(frame: Term) -> Result<Term, Exception> {
    let frame: &[u8] = decode_ref(&frame)?;
    Ok(backend::dict_id_from_frame(frame).to_term())
}

// ===========================================================================
// Frame header NIF
// ===========================================================================

#[bif(module = "zstd", name = "get_frame_header_nif", arity = 1, cost = 10)]
fn get_frame_header_nif(frame: Term) -> Result<Term, Exception> {
    let frame: &[u8] = decode_ref(&frame)?;
    let hdr = backend::get_frame_header(frame).map_err(|msg| zstd_error(&msg))?;
    let content_size = match hdr.frame_content_size {
        Some(n) => n.to_term(),
        None => atom("undefined"),
    };
    let map = Term::map_from_pairs(vec![
        (atom("frameContentSize"), content_size),
        (atom("windowSize"), hdr.window_size.to_term()),
        (atom("blockSizeMax"), hdr.block_size_max.to_term()),
        (
            atom("frameType"),
            atom(if hdr.is_skippable {
                "ZSTD_skippableFrame"
            } else {
                "ZSTD_frame"
            }),
        ),
        (atom("headerSize"), hdr.header_size.to_term()),
        (atom("dictID"), hdr.dict_id.to_term()),
        (
            atom("checksumFlag"),
            atom(if hdr.checksum_flag { "true" } else { "false" }),
        ),
    ]);
    Ok(Term::tuple(vec![atom("ok"), map]))
}
