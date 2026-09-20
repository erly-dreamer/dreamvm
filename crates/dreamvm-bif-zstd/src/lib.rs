//! Native Rust implementations of the OTP `zstd` module's NIF primitives,
//! backed by libzstd.
//!
//! DREAM answers the `zstd` module's `-nifs([...])` leaf functions directly,
//! and OTP's own `zstd.beam` bytecode drives them. Erlang code therefore calls
//! `zstd:compress/1,2`, `zstd:decompress/1,2`, the streaming context API,
//! dictionary compression, parameter tuning, and frame introspection, and
//! observes the same behavior as on OTP.
//!
//! ```no_run
//! use dreamvm_bif_zstd::BIF_REGISTRY;
//!
//! // The `zstd:*` NIF primitives that OTP's bytecode drives. The VM's BIF
//! // table builder merges this slice into the merged dispatch table.
//! for entry in BIF_REGISTRY {
//!     let _ = (entry.module, entry.function, entry.arity);
//! }
//! ```
//!
//! ## Background: how OTP's `zstd` module is built
//!
//! OTP's `zstd` module is itself a thin Erlang wrapper over a set of C NIFs
//! (native implemented functions). The Erlang side orchestrates one-shot calls,
//! streaming, dictionaries, and the output-buffer loop; only the low-level
//! codec primitives are native. This crate replaces those C NIFs with Rust over
//! libzstd, the same library OTP bundles, so the same Erlang bytecode runs
//! unchanged.
//!
//! ## Main entry points
//!
//! - [`BIF_REGISTRY`]: the static slice of `zstd:*` NIF registrations (module,
//!   function, arity, reduction cost, and dispatch pointer).
//! - [`BifEntry`]: one registration record.
//!
//! ## Related crates
//!
//! - `dreamvm-bif-erlang`: the `erlang:` module BIF family.
//! - `dreamvm-bif-crypto`: a sibling BIF family with the same registry shape.
//! - `dreamvm-resources`: the `Resource<T>` wrapper backing zstd streaming
//!   contexts and dictionaries.
//! - `dreamvm-nif`: the encode/decode traits and resource macro the BIF bodies
//!   use.
//!
//! ## Runtime stance and limitations
//!
//! All libzstd FFI is confined to one private module; the BIF bodies speak only
//! Rust values to it. The streaming NIFs are regular: each call compresses or
//! decompresses at most one output buffer (about 128 KiB) and returns to the
//! scheduler, so a large payload never monopolises a scheduler thread. The
//! selected provider matches OTP's dirty-CPU attribution for the two dictionary
//! loads and two prepared-dictionary constructors. Those workers receive only
//! typed resources, owned bytes, and scalar options.
//!
//! This crate downgrades the workspace `unsafe_code = "forbid"` to `deny` so
//! one audited FFI function (`get_frame_header`, which the safe `zstd_safe`
//! wrapper does not expose) can open a single block. No mature pure-Rust
//! Zstandard encoder exists, so compression requires libzstd.
//!
//! Compressed frames are not byte-identical to OTP's output: libzstd's framing
//! varies by version, level, and platform. The contract is round-trip and
//! cross-implementation interop, both of which hold because DREAM and OTP use
//! the same libzstd. A streaming context is single-owner: using it from a
//! process other than the one that created it raises
//! `error:not_on_controlling_process`, matching OTP's `get_zstd_context` guard.

mod backend;
#[cfg(not(feature = "term-heap-kernel-migration"))]
mod dispatch;
#[cfg(feature = "term-heap-kernel-migration")]
mod selected;

#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub use selected::ZSTD_LEAF_COUNT;

/// Retain the selected Zstd lexical provider in the final binary.
///
/// Referencing an executable callback, rather than only a scalar constant,
/// keeps the object containing the generated inventory submissions linked.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        selected::init_compress_nif_selected_shim as *const (),
        selected::get_frame_header_nif_selected_shim as *const (),
    ];
    debug_assert_eq!(ZSTD_LEAF_COUNT, 24);
    core::hint::black_box(providers).len()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dispatch::{BIF_REGISTRY, BifEntry};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use backend::{
    CodecOutcome, CompressCtx, CompressDict, DecompressCtx, DecompressDict, EndDirective,
    ParamError, ParamGet, ParamValue,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_macro::bif;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_nif::{Bytes, EncodeExt};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_resources::Resource;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_resources::async_bif::owning_pid_attribution;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{Pid, ReprView, Term};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

/// A first-party (compile-time) atom term, untabled and bounded by the type.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom(name: &str) -> Term {
    Term::atom(Atom::known(name))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ok() -> Term {
    atom("ok")
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

/// `error:not_on_controlling_process`: a context used off its creating
/// process (OTP `get_zstd_context`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn not_on_controlling_process() -> Exception {
    Exception::error(atom("not_on_controlling_process"))
}

/// `error:{zstd_error, <<Msg>>}`: a libzstd error, the shape
/// `zstd:get_frame_header/1` catches and `make_zstd_error` produces.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn zstd_error(msg: &str) -> Exception {
    Exception::error(Term::tuple(vec![
        atom("zstd_error"),
        Term::binary(msg.as_bytes().to_vec()),
    ]))
}

/// Map a [`ParamError`] to the precise OTP exception, given the original key /
/// value terms for the `{badarg, {invalid_*, _}}` reasons.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn param_get_term(g: ParamGet) -> Term {
    match g {
        ParamGet::Int(n) => Term::int(n),
        ParamGet::Bool(b) => atom(if b { "true" } else { "false" }),
        ParamGet::Strategy(s) => atom(s),
    }
}

/// Decode a `set_parameter` value term into the representation-agnostic
/// [`ParamValue`]. `None` for a value that is neither an integer nor an atom,
/// an `invalid_value` for every parameter kind, matching the C NIF.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
/// mismatch to `badarg`, the same contract a C NIF's `enif_get_*` failure
/// produces. Normal (non-dirty) BIFs receive raw `Term`s from the `#[bif]`
/// shim, so each typed argument is decoded here at the top of the body.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode<T: dreamvm_nif::Decode>(t: &Term) -> Result<T, Exception> {
    T::decode(dreamvm_nif::TermRef::new(t)).map_err(|_| badarg())
}

/// Borrowed twin of [`decode`] for the zero-copy set (`&[u8]`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn decode_ref<'a, T: dreamvm_nif::DecodeRef<'a>>(t: &'a Term) -> Result<T, Exception> {
    T::decode_ref(dreamvm_nif::TermRef::new(t)).map_err(|_| badarg())
}

// ---------------------------------------------------------------------------
// Context access + owner guard
// ---------------------------------------------------------------------------

/// Types that record their creating process for the controlling-process guard.
#[cfg(not(feature = "term-heap-kernel-migration"))]
trait Owned {
    fn owner(&self) -> Option<&Pid>;
}
#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Owned for CompressCtx {
    fn owner(&self) -> Option<&Pid> {
        CompressCtx::owner(self)
    }
}
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
/// slot), so single-process test use is unaffected.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "zstd", name = "init_compress_nif", arity = 0, cost = 20)]
fn init_compress_nif() -> Result<Term, Exception> {
    let ctx = CompressCtx::new(owning_pid_attribution());
    Ok(Resource::new(ctx).to_term())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "zstd", name = "compress_reset_nif", arity = 1, cost = 20)]
fn compress_reset_nif(ctx: Term) -> Result<Term, Exception> {
    let ctx: Resource<CompressCtx> = decode(&ctx)?;
    with_ctx_mut(&ctx, |c| {
        c.reset();
        Ok(ok())
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "zstd", name = "compress_close_nif", arity = 1, cost = 20)]
fn compress_close_nif(ctx: Term) -> Result<Term, Exception> {
    let ctx: Resource<CompressCtx> = decode(&ctx)?;
    // OTP obtains the live, caller-owned context before releasing its handle.
    // A repeated close therefore fails the same live-context lookup with
    // `badarg`, and a foreign close preserves the controlling-process error.
    with_ctx(&ctx, |_| Ok(()))?;
    ctx.close();
    Ok(ok())
}

// ===========================================================================
// Decompression context NIFs
// ===========================================================================

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "zstd", name = "init_decompress_nif", arity = 0, cost = 20)]
fn init_decompress_nif() -> Result<Term, Exception> {
    let ctx = DecompressCtx::new(owning_pid_attribution());
    Ok(Resource::new(ctx).to_term())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "zstd", name = "decompress_reset_nif", arity = 1, cost = 20)]
fn decompress_reset_nif(ctx: Term) -> Result<Term, Exception> {
    let ctx: Resource<DecompressCtx> = decode(&ctx)?;
    with_ctx_mut(&ctx, |c| {
        c.reset();
        Ok(ok())
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "zstd", name = "decompress_close_nif", arity = 1, cost = 20)]
fn decompress_close_nif(ctx: Term) -> Result<Term, Exception> {
    let ctx: Resource<DecompressCtx> = decode(&ctx)?;
    with_ctx(&ctx, |_| Ok(()))?;
    ctx.close();
    Ok(ok())
}

// ===========================================================================
// Dictionary NIFs
// ===========================================================================

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "zstd", name = "create_cdict_nif", arity = 2, cost = 100)]
fn create_cdict_nif(dict: Term, level: Term) -> Result<Term, Exception> {
    let dict: Bytes = decode(&dict)?; // owned binary (was Vec<u8>-as-binary; now the Bytes newtype, v0.8 B2)
    let level: i64 = decode(&level)?;
    let level = i32::try_from(level).map_err(|_| badarg())?;
    match backend::create_cdict(&dict, level) {
        Some(cdict) => Ok(Resource::new(cdict).to_term()),
        // The (rare) null return; the beam wraps the nif result, so this value
        // surfaces as `{ok, {cdict, {error, invalid_compress_dict}}}` -- matching
        // OTP's `create_cdict_nif` returning the same tuple.
        None => Ok(Term::tuple(vec![
            atom("error"),
            atom("invalid_compress_dict"),
        ])),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "zstd", name = "create_ddict_nif", arity = 1, cost = 100)]
fn create_ddict_nif(dict: Term) -> Result<Term, Exception> {
    let dict: Bytes = decode(&dict)?; // owned binary (was Vec<u8>-as-binary; now the Bytes newtype, v0.8 B2)
    match backend::create_ddict(&dict) {
        Some(ddict) => Ok(Resource::new(ddict).to_term()),
        None => Ok(Term::tuple(vec![
            atom("error"),
            atom("invalid_decompress_dict"),
        ])),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[bif(module = "zstd", name = "getDictId_fromDict_nif", arity = 1, cost = 10)]
fn get_dict_id_from_dict_nif(dict: Term) -> Result<Term, Exception> {
    let dict: Bytes = decode(&dict)?; // owned binary (was Vec<u8>-as-binary; now the Bytes newtype, v0.8 B2)
    Ok(backend::dict_id_from_dict(&dict).to_term())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod close_tests {
    use super::*;

    #[test]
    fn repeated_context_close_is_badarg() {
        let compress = Resource::new(CompressCtx::new(None)).to_term();
        assert!(compress_close_nif_inner(compress.clone()).is_ok());
        assert!(compress_close_nif_inner(compress).is_err());

        let decompress = Resource::new(DecompressCtx::new(None)).to_term();
        assert!(decompress_close_nif_inner(decompress.clone()).is_ok());
        assert!(decompress_close_nif_inner(decompress).is_err());
    }
}
