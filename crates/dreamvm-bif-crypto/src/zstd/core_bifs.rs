//! `CoreBifRegistration` entries for the 24 OTP `zstd` NIF leaves, keeping
//! contexts and dictionaries in `CoreBifEnv::resources` and delegating codec
//! work to the sibling `backend` module.
//!
//! Each context leaf checks its arguments in the order `zstd_nif.c` does: the
//! context first (a non-context or closed context is `badarg`, then a caller
//! other than the creating process raises `not_on_controlling_process`), then
//! the remaining arguments.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};

use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal};
use dreamvm_core_heap::bigint::{from_i64, from_u64, read_bigint_limbs, to_i64_in_heap};
use dreamvm_core_heap::binary::{
    BinView, ON_HEAP_BIN_LIMIT, alloc_binary_raw, binary_part_signed_raw, read_binary_any_offset,
};
use dreamvm_core_heap::cold_resources::{
    ResourceArc, alloc_cold_handle_in_heap, read_cold_handle_in_heap,
};
use dreamvm_core_heap::flatmap::{alloc_flatmap_keys, alloc_flatmap_with_descriptor_raw};
use dreamvm_core_heap::region::{TurnRead, compute_flatmap_flags};
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEFINED, RawWord, SPACE_YOUNG, TAG_CONS,
    TAG_TUPLE,
};
use dreamvm_nif::typed_bif::{TypedDirtySchedule, run_dirty_job};
use dreamvm_resources::Resource;

use super::backend::{
    self, CodecOutcome, CompressCtx, CompressDict, DecompressCtx, DecompressDict, EndDirective,
    ParamError, ParamGet, ParamValue,
};

/// A compression or decompression context and the process that created it.
/// Closing it takes the inner context, leaving `None`.
///
/// The owner and the closed flag sit outside the mutex, so a foreign caller or a
/// call on a closed context is refused without waiting for a dirty job that is
/// holding the context.
struct CtxRes<C> {
    owner_pid: RawWord,
    closed: AtomicBool,
    inner: Mutex<Option<C>>,
}

impl<C> CtxRes<C> {
    fn lock(&self) -> MutexGuard<'_, Option<C>> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct CoreCDictRes(Resource<CompressDict>);
struct CoreDDictRes(Resource<DecompressDict>);

enum ResErr {
    Badarg,
    NotOwner,
}

fn alloc_tuple(env: &mut CoreBifEnv<'_, '_, '_>, elems: &[RawWord]) -> RawWord {
    if elems.is_empty() {
        return RawWord::EMPTY_TUPLE;
    }
    let need = 1 + elems.len();
    let top = env.ctx.heap.young_top;
    if let Some(dst) = env.ctx.heap.young.get_mut(top..top + need) {
        dst[0] = RawWord::tuple_header(elems.len());
        dst[1..].copy_from_slice(elems);
        env.ctx.heap.young_top = top + need;
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top)
    } else {
        env.ctx.heap.overflow_mut().alloc_tuple(elems)
    }
}

fn raise_zstd_err<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, msg: &str) -> BifRet<'call> {
    let tag = RawWord::atom(env.meta.atoms.intern("zstd_error"));
    let bin = alloc_binary_raw(&mut env.ctx.heap, msg.as_bytes());
    let reason = alloc_tuple(env, &[tag, bin]);
    raise_cold_raw(ExcClass::Error, reason)
}

fn raise_res_err<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, err: ResErr) -> BifRet<'call> {
    match err {
        ResErr::Badarg => BifRet::err(BifErr::BadArg),
        ResErr::NotOwner => {
            let reason = RawWord::atom(env.meta.atoms.intern("not_on_controlling_process"));
            raise_cold_raw(ExcClass::Error, reason)
        }
    }
}

fn raise_param_err<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    err: ParamError,
    key_w: RawWord,
    val_w: RawWord,
) -> BifRet<'call> {
    match err {
        ParamError::InvalidKey => {
            let ik = RawWord::atom(env.meta.atoms.intern("invalid_key"));
            let badarg = RawWord::atom(env.meta.atoms.intern("badarg"));
            let inner = alloc_tuple(env, &[ik, key_w]);
            let reason = alloc_tuple(env, &[badarg, inner]);
            raise_cold_raw(ExcClass::Error, reason)
        }
        ParamError::InvalidValue => {
            let iv = RawWord::atom(env.meta.atoms.intern("invalid_value"));
            let badarg = RawWord::atom(env.meta.atoms.intern("badarg"));
            let inner = alloc_tuple(env, &[iv, val_w]);
            let reason = alloc_tuple(env, &[badarg, inner]);
            raise_cold_raw(ExcClass::Error, reason)
        }
        ParamError::Zstd(msg) => raise_zstd_err(env, &msg),
    }
}

fn ok_atom<'call>() -> BifRet<'call> {
    BifRet::ok(BifVal::from_raw_unchecked_call(
        BIF_RAW,
        RawWord::atom(ATOM_OK),
    ))
}

/// The bytes of binary `w`. A whole-byte binary that starts at a bit offset
/// inside its parent is a binary too (`enif_inspect_binary` accepts it); its
/// bytes are copied out once.
fn bin_view<'a, 'turn>(read: &'a TurnRead<'a, 'turn>, w: RawWord) -> Option<BinView<'a>> {
    read_binary_any_offset(read, read.brand(w))
}

fn with_exact_bin<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    w: RawWord,
    f: impl FnOnce(&[u8]) -> R,
) -> Option<R> {
    let read = env.turn_read();
    let bv = bin_view(&read, w)?;
    Some(f(bv.as_slice()))
}

/// Maximum prefix bytes needed for zstd frame header / frame dict-id inspection
/// (`ZSTD_FRAMEHEADERSIZE_MAX = 18`).
const ZSTD_FRAME_PREFIX_MAX: usize = 32;
/// Traversal ceiling when scanning iodata for a bounded frame prefix so shared
/// empty-list DAGs cannot spin indefinitely.
const ZSTD_PREFIX_MAX_STEPS: usize = 65_536;

enum IodataErr {
    BadArg,
    SystemLimit,
}

impl From<IodataErr> for BifErr {
    fn from(err: IodataErr) -> Self {
        match err {
            IodataErr::BadArg => Self::BadArg,
            IodataErr::SystemLimit => Self::SystemLimit,
        }
    }
}

/// Concatenated iodata bytes, kept inline until they outgrow [`ON_HEAP_BIN_LIMIT`].
struct IodataBytes {
    inline: [u8; ON_HEAP_BIN_LIMIT],
    inline_len: usize,
    spilled: Option<Vec<u8>>,
}

impl IodataBytes {
    fn len(&self) -> usize {
        self.spilled.as_ref().map_or(self.inline_len, Vec::len)
    }

    fn try_push(&mut self, chunk: &[u8]) -> Result<(), IodataErr> {
        let next_len = self
            .len()
            .checked_add(chunk.len())
            .ok_or(IodataErr::SystemLimit)?;
        if next_len > dreamvm_core_heap::bs_create::MAX_BS_CREATE_BYTES {
            return Err(IodataErr::SystemLimit);
        }
        if next_len > ON_HEAP_BIN_LIMIT
            && dreamvm_core_heap::binary::check_offheap_binary_quota(next_len).is_err()
        {
            return Err(IodataErr::SystemLimit);
        }
        if let Some(vec) = self.spilled.as_mut() {
            vec.try_reserve(chunk.len())
                .map_err(|_| IodataErr::SystemLimit)?;
            vec.extend_from_slice(chunk);
        } else if next_len <= ON_HEAP_BIN_LIMIT {
            self.inline[self.inline_len..next_len].copy_from_slice(chunk);
            self.inline_len = next_len;
        } else {
            let mut vec = Vec::new();
            vec.try_reserve(next_len.max(128))
                .map_err(|_| IodataErr::SystemLimit)?;
            vec.extend_from_slice(&self.inline[..self.inline_len]);
            vec.extend_from_slice(chunk);
            self.spilled = Some(vec);
        }
        Ok(())
    }

    fn as_slice(&self) -> &[u8] {
        self.spilled
            .as_deref()
            .unwrap_or(&self.inline[..self.inline_len])
    }
}

/// Stream-reads at most [`ZSTD_FRAME_PREFIX_MAX`] leading bytes of iodata `root`
/// into a fixed stack buffer without flattening the entire payload.
fn with_iodata_prefix<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    root: RawWord,
    f: impl FnOnce(&[u8]) -> R,
) -> Result<R, IodataErr> {
    let read = env.turn_read();
    if root.is_nil() {
        return Ok(f(&[]));
    }
    if root.tag() != TAG_CONS {
        let bv = bin_view(&read, root).ok_or(IodataErr::BadArg)?;
        let bytes = bv.as_slice();
        return Ok(f(&bytes[..bytes.len().min(ZSTD_FRAME_PREFIX_MAX)]));
    }
    let mut buf = [0u8; ZSTD_FRAME_PREFIX_MAX];
    let mut len = 0usize;
    let mut steps = 0usize;
    let mut pending: Vec<RawWord> = Vec::new();
    let mut cur = root;
    while len < ZSTD_FRAME_PREFIX_MAX {
        steps += 1;
        if steps > ZSTD_PREFIX_MAX_STEPS {
            return Err(IodataErr::SystemLimit);
        }
        if cur.tag() == TAG_CONS {
            let (h, t) = read.as_cons(read.brand(cur)).ok_or(IodataErr::BadArg)?;
            let hw = h.raw();
            cur = t.raw();
            if let Some(b) = hw.as_small() {
                buf[len] = u8::try_from(b).map_err(|_| IodataErr::BadArg)?;
                len += 1;
            } else if hw.tag() == TAG_CONS {
                pending.try_reserve(1).map_err(|_| IodataErr::SystemLimit)?;
                pending.push(cur);
                cur = hw;
            } else if !hw.is_nil() {
                let bv = bin_view(&read, hw).ok_or(IodataErr::BadArg)?;
                let take = bv.as_slice().len().min(ZSTD_FRAME_PREFIX_MAX - len);
                buf[len..len + take].copy_from_slice(&bv.as_slice()[..take]);
                len += take;
            }
            continue;
        }
        if !cur.is_nil() {
            let bv = bin_view(&read, cur).ok_or(IodataErr::BadArg)?;
            let take = bv.as_slice().len().min(ZSTD_FRAME_PREFIX_MAX - len);
            buf[len..len + take].copy_from_slice(&bv.as_slice()[..take]);
            len += take;
        }
        match pending.pop() {
            Some(next) => cur = next,
            None => break,
        }
    }
    Ok(f(&buf[..len]))
}

/// Runs `f` over the bytes of iodata `root` (`enif_inspect_iolist_as_binary`),
/// enforcing `MAX_BS_CREATE_BYTES`, isolate binary quota, and `try_reserve`.
fn with_iodata_arg<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    root: RawWord,
    f: impl FnOnce(&[u8]) -> R,
) -> Result<R, IodataErr> {
    let read = env.turn_read();
    if root.is_nil() {
        return Ok(f(&[]));
    }
    if root.tag() != TAG_CONS {
        let bv = bin_view(&read, root).ok_or(IodataErr::BadArg)?;
        return Ok(f(bv.as_slice()));
    }
    let mut out = IodataBytes {
        inline: [0u8; ON_HEAP_BIN_LIMIT],
        inline_len: 0,
        spilled: None,
    };
    // Tails still to visit after a nested list head; a flat list never pushes.
    let mut pending: Vec<RawWord> = Vec::new();
    let mut cur = root;
    loop {
        if cur.tag() == TAG_CONS {
            let (h, t) = read.as_cons(read.brand(cur)).ok_or(IodataErr::BadArg)?;
            let hw = h.raw();
            cur = t.raw();
            if let Some(b) = hw.as_small() {
                out.try_push(&[u8::try_from(b).map_err(|_| IodataErr::BadArg)?])?;
            } else if hw.tag() == TAG_CONS {
                pending.try_reserve(1).map_err(|_| IodataErr::SystemLimit)?;
                pending.push(cur);
                cur = hw;
            } else if !hw.is_nil() {
                let bv = bin_view(&read, hw).ok_or(IodataErr::BadArg)?;
                out.try_push(bv.as_slice())?;
            }
            continue;
        }
        if !cur.is_nil() {
            let bv = bin_view(&read, cur).ok_or(IodataErr::BadArg)?;
            out.try_push(bv.as_slice())?;
        }
        match pending.pop() {
            Some(next) => cur = next,
            None => break,
        }
    }
    Ok(f(out.as_slice()))
}

fn read_u64(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<u64> {
    if let Some(s) = w.as_small() {
        return u64::try_from(s).ok();
    }
    let read = env.turn_read();
    let (neg, limbs) = read_bigint_limbs(&read, read.brand(w))?;
    if neg {
        return None;
    }
    match limbs.len() {
        0 => Some(0),
        1 => Some(limbs[0]),
        _ => None,
    }
}

/// `enif_get_int`: an integer that fits in a C `int`.
fn read_c_int(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<i32> {
    to_i64_in_heap(&env.ctx.heap, w).and_then(|n| i32::try_from(n).ok())
}

fn decode_param_val(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> ParamValue {
    if let Some(name) = w.as_atom().and_then(|aid| env.meta.atoms.resolve(aid)) {
        return match name.as_str() {
            "true" => ParamValue::Bool(true),
            "false" => ParamValue::Bool(false),
            other => ParamValue::Atom(other.to_owned()),
        };
    }
    to_i64_in_heap(&env.ctx.heap, w).map_or(ParamValue::Other, ParamValue::Int)
}

fn encode_param_get<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, pg: ParamGet) -> BifRet<'call> {
    let w = match pg {
        ParamGet::Int(n) => from_i64(&mut env.ctx.heap, n),
        ParamGet::Bool(true) => RawWord::atom(ATOM_TRUE),
        ParamGet::Bool(false) => RawWord::atom(ATOM_FALSE),
        ParamGet::Strategy(s) => RawWord::atom(env.meta.atoms.intern(s)),
    };
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w))
}

/// The `{continue | flush | done, ...}` term for one codec step over
/// `input_w`. Its unconsumed remainder is a slice of the input, which may
/// start at a bit offset inside its parent.
fn encode_codec_outcome(
    env: &mut CoreBifEnv<'_, '_, '_>,
    input_w: RawWord,
    input_len: usize,
    outcome: CodecOutcome,
) -> Result<RawWord, BifErr> {
    let (tag, rem, output) = match outcome {
        CodecOutcome::ContinueRem {
            unconsumed_from,
            output,
        } => {
            let rem_len = input_len.saturating_sub(unconsumed_from);
            let (Ok(from), Ok(len)) = (i64::try_from(unconsumed_from), i64::try_from(rem_len))
            else {
                return Err(BifErr::BadArg);
            };
            let rem_w = binary_part_signed_raw(&mut env.ctx.heap, input_w, from, len)
                .map_err(|_| BifErr::BadArg)?;
            ("continue", Some(rem_w), output)
        }
        CodecOutcome::Continue { output } => ("continue", None, output),
        CodecOutcome::Flush { output } => ("flush", None, output),
        CodecOutcome::Done { output } => ("done", None, output),
    };
    let out_w = env.alloc_bytes(&output)?;
    let tag = RawWord::atom(env.meta.atoms.intern(tag));
    Ok(match rem {
        Some(rem_w) => alloc_tuple(env, &[tag, rem_w, out_w]),
        None => alloc_tuple(env, &[tag, out_w]),
    })
}

/// Resolves the live context `handle_w` names for its creating process, as
/// `get_zstd_context` does: anything but an open context of this kind is
/// `badarg`, and only then does a foreign caller raise
/// `not_on_controlling_process`. The table guard is released before the
/// caller locks the context to work on it. Neither check locks the context.
fn ctx_res<C: Send + 'static>(
    env: &CoreBifEnv<'_, '_, '_>,
    handle_w: RawWord,
) -> Result<ResourceArc<CtxRes<C>>, ResErr> {
    let res = env
        .get_resource_arc::<CtxRes<C>>(handle_w)
        .ok_or(ResErr::Badarg)?;
    if res.closed.load(Ordering::Acquire) {
        return Err(ResErr::Badarg);
    }
    let caller = env.meta.self_pid;
    if !caller.is_nil() && !res.owner_pid.is_nil() && res.owner_pid != caller {
        return Err(ResErr::NotOwner);
    }
    Ok(res)
}

/// Runs `f` on the context [`ctx_res`] resolved.
fn with_ctx<C, R>(res: &CtxRes<C>, f: impl FnOnce(&mut C) -> R) -> Result<R, ResErr> {
    res.lock().as_mut().map(f).ok_or(ResErr::Badarg)
}

/// Resolves the context argument or returns its error from the calling leaf.
macro_rules! ctx_or_raise {
    ($env:expr, $ctx:ty, $handle:expr) => {
        match ctx_res::<$ctx>($env, $handle) {
            Ok(res) => res,
            Err(re) => return raise_res_err($env, re),
        }
    };
}

fn init_ctx<'call, C: Send + 'static>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    new: fn() -> Result<C, backend::ZstdError>,
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let ctx = match new() {
        Ok(c) => c,
        Err(e) => return raise_zstd_err(env, &e.0),
    };
    let cold = env.meta.resources.alloc_resource(CtxRes {
        owner_pid: env.meta.self_pid,
        closed: AtomicBool::new(false),
        inner: Mutex::new(Some(ctx)),
    });
    let w = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w))
}

fn cbif_init_compress<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    init_ctx(env, args, CompressCtx::new)
}

fn cbif_init_decompress<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    init_ctx(env, args, DecompressCtx::new)
}

/// A dictionary load run off the scheduler: libzstd's answer, or the context
/// having been closed meanwhile.
type LoadOutcome = Result<Result<(), backend::ZstdError>, ResErr>;

/// Copies bytes out of the heap so a dirty job can own them; `None` when the
/// copy cannot be allocated.
fn copy_bytes(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).ok()?;
    copy.extend_from_slice(bytes);
    Some(copy)
}

fn finish_load<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    outcome: LoadOutcome,
) -> BifRet<'call> {
    match outcome {
        Ok(Ok(())) => ok_atom(),
        Ok(Err(e)) => raise_zstd_err(env, &e.0),
        Err(re) => raise_res_err(env, re),
    }
}

/// `load_*_dictionary_nif`: OTP registers both as dirty CPU jobs, since
/// libzstd digests the whole dictionary. The context and dictionary bytes are
/// checked on the caller's turn, then the load runs on the dirty CPU pool with
/// the context resource kept alive, and the result is published on the
/// caller's turn.
fn load_dictionary<'call, C: Send + 'static>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    load: fn(&mut C, &[u8]) -> Result<(), backend::ZstdError>,
) -> BifRet<'call> {
    let [ctx_v, dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let res = ctx_or_raise!(env, C, ctx_v.raw(BIF_RAW));
    let bytes = match with_iodata_arg(env, dict_v.raw(BIF_RAW), copy_bytes) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return BifRet::err(BifErr::SystemLimit),
        Err(err) => return BifRet::err(err.into()),
    };
    run_dirty_job(
        env,
        args,
        TypedDirtySchedule::Cpu,
        move || with_ctx(&res, |c| load(c, &bytes)),
        finish_load,
    )
}

fn cbif_load_cdict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    load_dictionary(env, args, CompressCtx::load_dictionary)
}

fn cbif_load_ddict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    load_dictionary(env, args, DecompressCtx::load_dictionary)
}

fn cbif_ref_cdict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let res = ctx_or_raise!(env, CompressCtx, ctx_v.raw(BIF_RAW));
    let Some(cdict) = env.with_resource::<CoreCDictRes, _>(dict_v.raw(BIF_RAW), |r| r.0.clone())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    match with_ctx(&res, |c| c.ref_cdict(&cdict)) {
        Ok(Ok(())) => ok_atom(),
        Ok(Err(e)) => raise_zstd_err(env, &e.0),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_ref_ddict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let res = ctx_or_raise!(env, DecompressCtx, ctx_v.raw(BIF_RAW));
    let Some(ddict) = env.with_resource::<CoreDDictRes, _>(dict_v.raw(BIF_RAW), |r| r.0.clone())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    match with_ctx(&res, |d| d.ref_ddict(&ddict)) {
        Ok(Ok(())) => ok_atom(),
        Ok(Err(e)) => raise_zstd_err(env, &e.0),
        Err(re) => raise_res_err(env, re),
    }
}

/// `set_compress_parameter_nif`: the context, then the key
/// (`{badarg, {invalid_key, K}}`), then the value against the key's kind
/// (`{badarg, {invalid_value, V}}`).
fn cbif_set_cparam<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, key_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let res = ctx_or_raise!(env, CompressCtx, ctx_v.raw(BIF_RAW));
    let key = key_v
        .raw(BIF_RAW)
        .as_atom()
        .and_then(|a| env.meta.atoms.resolve(a));
    let value = decode_param_val(env, val_v.raw(BIF_RAW));
    let set = with_ctx(&res, |c| match key.as_deref() {
        Some(k) => c.set_parameter(k, &value),
        None => Err(ParamError::InvalidKey),
    });
    match set {
        Ok(Ok(())) => ok_atom(),
        Ok(Err(pe)) => raise_param_err(env, pe, key_v.raw(BIF_RAW), val_v.raw(BIF_RAW)),
        Err(re) => raise_res_err(env, re),
    }
}

/// `set_decompress_parameter_nif`: the context, then the value as a C `int`
/// (plain `badarg`), then the key (`{badarg, {invalid_key, K}}`).
fn cbif_set_dparam<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, key_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let res = ctx_or_raise!(env, DecompressCtx, ctx_v.raw(BIF_RAW));
    let Some(value) = read_c_int(env, val_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let key = key_v
        .raw(BIF_RAW)
        .as_atom()
        .and_then(|a| env.meta.atoms.resolve(a));
    let set = with_ctx(&res, |d| match key.as_deref() {
        Some(k) => d.set_parameter(k, value),
        None => Err(ParamError::InvalidKey),
    });
    match set {
        Ok(Ok(())) => ok_atom(),
        Ok(Err(pe)) => raise_param_err(env, pe, key_v.raw(BIF_RAW), val_v.raw(BIF_RAW)),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_get_cparam<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, key_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let res = ctx_or_raise!(env, CompressCtx, ctx_v.raw(BIF_RAW));
    let key = key_v
        .raw(BIF_RAW)
        .as_atom()
        .and_then(|a| env.meta.atoms.resolve(a));
    let got = with_ctx(&res, |c| match key.as_deref() {
        Some(k) => c.get_parameter(k),
        None => Err(ParamError::InvalidKey),
    });
    match got {
        Ok(Ok(pg)) => encode_param_get(env, pg),
        Ok(Err(pe)) => raise_param_err(env, pe, key_v.raw(BIF_RAW), key_v.raw(BIF_RAW)),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_get_dparam<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, key_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let res = ctx_or_raise!(env, DecompressCtx, ctx_v.raw(BIF_RAW));
    let key = key_v
        .raw(BIF_RAW)
        .as_atom()
        .and_then(|a| env.meta.atoms.resolve(a));
    let got = with_ctx(&res, |d| match key.as_deref() {
        Some(k) => d.get_parameter(k),
        None => Err(ParamError::InvalidKey),
    });
    match got {
        Ok(Ok(pg)) => encode_param_get(env, pg),
        Ok(Err(pe)) => raise_param_err(env, pe, key_v.raw(BIF_RAW), key_v.raw(BIF_RAW)),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_set_pledged_size<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, size_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let res = ctx_or_raise!(env, CompressCtx, ctx_v.raw(BIF_RAW));
    let Some(sz) = read_u64(env, size_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    match with_ctx(&res, |c| c.set_pledged_src_size(sz)) {
        Ok(Ok(())) => ok_atom(),
        Ok(Err(e)) => raise_zstd_err(env, &e.0),
        Err(re) => raise_res_err(env, re),
    }
}

/// Reductions one percent of a timeslice stands for. OTP's `codec_nif` bills in
/// percent of the caller's timeslice; this runtime measures the 4,000-reduction
/// reference slice, so one percent is 40 reductions.
const REDUCTIONS_PER_TIMESLICE_PERCENT: u32 = 40;

/// What a codec step that consumed `consumed` input bytes costs. OTP's
/// `codec_nif` consumes `MIN(100, MAX(1, consumed / 1024))` percent of the
/// caller's timeslice (`zstd_nif.c`), so a step is at least one percent of a
/// slice and a large input uses up the whole of it.
fn codec_step_work(consumed: usize) -> u32 {
    let percent = (consumed / 1024).clamp(1, 100) as u32;
    percent * REDUCTIONS_PER_TIMESLICE_PERCENT
}

/// `compress_stream_nif` / `decompress_stream_nif`: the context, then the
/// input binary, then the end directive (`codec_nif`). When the step's result
/// cannot be returned (the output is over the isolate's binary quota), the
/// session is reset, as `zstd_nif.c` resets it after any raised error, so the
/// context stays usable.
///
/// The step is billed for the input it consumed: `unconsumed_from` when the
/// codec left input over (OTP's `in_buffer.pos`), else the whole input.
fn codec_stream<'call, C: Send + 'static>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    stream: fn(&mut C, &[u8], EndDirective) -> Result<CodecOutcome, backend::ZstdError>,
    reset: fn(&mut C),
) -> BifRet<'call> {
    let [ctx_v, data_v, dir_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let res = ctx_or_raise!(env, C, ctx_v.raw(BIF_RAW));
    let Some(dir) =
        to_i64_in_heap(&env.ctx.heap, dir_v.raw(BIF_RAW)).and_then(EndDirective::from_i64)
    else {
        let _ = with_ctx(&res, reset);
        return BifRet::err(BifErr::BadArg);
    };
    let Some((input_len, streamed)) = with_exact_bin(env, data_v.raw(BIF_RAW), |bytes| {
        (bytes.len(), with_ctx(&res, |c| stream(c, bytes, dir)))
    }) else {
        let _ = with_ctx(&res, reset);
        return BifRet::err(BifErr::BadArg);
    };
    match streamed {
        Ok(Ok(out)) => {
            let consumed = match &out {
                CodecOutcome::ContinueRem {
                    unconsumed_from, ..
                } => *unconsumed_from,
                _ => input_len,
            };
            env.ctx.charge_work(codec_step_work(consumed));
            match encode_codec_outcome(env, data_v.raw(BIF_RAW), input_len, out) {
                Ok(w) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w)),
                Err(e) => {
                    let _ = with_ctx(&res, reset);
                    BifRet::err(e)
                }
            }
        }
        Ok(Err(e)) => raise_zstd_err(env, &e.0),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_compress_stream<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    codec_stream(env, args, CompressCtx::stream, CompressCtx::reset)
}

fn cbif_decompress_stream<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    codec_stream(env, args, DecompressCtx::stream, DecompressCtx::reset)
}

/// `*_reset_nif` and `*_close_nif`: `op` runs on the resolved context; a
/// close takes it, so later calls see a closed context.
fn ctx_op<'call, C: Send + 'static>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
    op: fn(&mut Option<C>),
) -> BifRet<'call> {
    let [ctx_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let res = ctx_or_raise!(env, C, ctx_v.raw(BIF_RAW));
    let mut inner = res.lock();
    op(&mut inner);
    res.closed.store(inner.is_none(), Ordering::Release);
    ok_atom()
}

fn cbif_compress_reset<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    ctx_op(env, args, |c: &mut Option<CompressCtx>| {
        if let Some(c) = c {
            c.reset();
        }
    })
}

fn cbif_decompress_reset<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    ctx_op(env, args, |d: &mut Option<DecompressCtx>| {
        if let Some(d) = d {
            d.reset();
        }
    })
}

fn cbif_compress_close<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    ctx_op(env, args, |c: &mut Option<CompressCtx>| drop(c.take()))
}

fn cbif_decompress_close<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    ctx_op(env, args, |d: &mut Option<DecompressCtx>| drop(d.take()))
}

fn finish_create_cdict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    created: Option<CompressDict>,
) -> BifRet<'call> {
    match created {
        Some(dict) => {
            let cold = env
                .meta
                .resources
                .alloc_resource(CoreCDictRes(Resource::new(dict)));
            let w = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w))
        }
        None => {
            let r = RawWord::atom(env.meta.atoms.intern("invalid_compress_dict"));
            let tup = alloc_tuple(env, &[RawWord::atom(ATOM_ERROR), r]);
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
        }
    }
}

fn finish_create_ddict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    _args: &[BifVal<'call>],
    created: Option<DecompressDict>,
) -> BifRet<'call> {
    match created {
        Some(dict) => {
            let cold = env
                .meta
                .resources
                .alloc_resource(CoreDDictRes(Resource::new(dict)));
            let w = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w))
        }
        None => {
            let r = RawWord::atom(env.meta.atoms.intern("invalid_decompress_dict"));
            let tup = alloc_tuple(env, &[RawWord::atom(ATOM_ERROR), r]);
            BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup))
        }
    }
}

/// `create_cdict_nif`: a dirty CPU job in OTP, as digesting the dictionary is
/// the expensive step. The level and dictionary bytes are checked and copied on
/// the caller's turn; the dictionary is built on the dirty CPU pool and wrapped
/// in a resource on the caller's turn.
fn cbif_create_cdict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dict_v, level_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(level) =
        to_i64_in_heap(&env.ctx.heap, level_v.raw(BIF_RAW)).and_then(|v| i32::try_from(v).ok())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let bytes = match with_exact_bin(env, dict_v.raw(BIF_RAW), copy_bytes) {
        Some(Some(bytes)) => bytes,
        Some(None) => return BifRet::err(BifErr::SystemLimit),
        None => return BifRet::err(BifErr::BadArg),
    };
    run_dirty_job(
        env,
        args,
        TypedDirtySchedule::Cpu,
        move || backend::create_cdict(&bytes, level),
        finish_create_cdict,
    )
}

/// `create_ddict_nif`: as [`cbif_create_cdict`], for a decompression dictionary.
fn cbif_create_ddict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let bytes = match with_exact_bin(env, dict_v.raw(BIF_RAW), copy_bytes) {
        Some(Some(bytes)) => bytes,
        Some(None) => return BifRet::err(BifErr::SystemLimit),
        None => return BifRet::err(BifErr::BadArg),
    };
    run_dirty_job(
        env,
        args,
        TypedDirtySchedule::Cpu,
        move || backend::create_ddict(&bytes),
        finish_create_ddict,
    )
}

fn cbif_dict_id_cdict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(id) = read_cold_handle_in_heap(&env.ctx.heap, dict_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(Ok(did)) =
        env.meta
            .resources
            .with_resource::<CoreCDictRes, _>(id.slot_idx, id.generation, |r| {
                r.0.with_value(backend::cdict_id)
            })
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let w = from_u64(&mut env.ctx.heap, u64::from(did));
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w))
}

fn cbif_dict_id_ddict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(id) = read_cold_handle_in_heap(&env.ctx.heap, dict_v.raw(BIF_RAW)) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(Ok(did)) =
        env.meta
            .resources
            .with_resource::<CoreDDictRes, _>(id.slot_idx, id.generation, |r| {
                r.0.with_value(backend::ddict_id)
            })
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let w = from_u64(&mut env.ctx.heap, u64::from(did));
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w))
}

fn cbif_dict_id_raw<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let did = match with_iodata_arg(env, dict_v.raw(BIF_RAW), backend::dict_id_from_dict) {
        Ok(did) => did,
        Err(err) => return BifRet::err(err.into()),
    };
    let w = from_u64(&mut env.ctx.heap, u64::from(did));
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w))
}

fn cbif_dict_id_frame<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [frame_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let did = match with_iodata_prefix(env, frame_v.raw(BIF_RAW), backend::dict_id_from_frame) {
        Ok(did) => did,
        Err(err) => return BifRet::err(err.into()),
    };
    let w = from_u64(&mut env.ctx.heap, u64::from(did));
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, w))
}

fn cbif_frame_header<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [frame_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let hdr_res = match with_iodata_prefix(env, frame_v.raw(BIF_RAW), backend::get_frame_header) {
        Ok(res) => res,
        Err(err) => return BifRet::err(err.into()),
    };
    let hdr = match hdr_res {
        Ok(h) => h,
        Err(msg) => return raise_zstd_err(env, &msg),
    };
    let content_size = match hdr.frame_content_size {
        Some(v) => from_u64(&mut env.ctx.heap, v),
        None => RawWord::atom(ATOM_UNDEFINED),
    };
    let window_size = from_u64(&mut env.ctx.heap, hdr.window_size);
    let block_size = from_u64(&mut env.ctx.heap, u64::from(hdr.block_size_max));
    let frame_type = RawWord::atom(env.meta.atoms.intern(if hdr.is_skippable {
        "ZSTD_skippableFrame"
    } else {
        "ZSTD_frame"
    }));
    let header_size = from_u64(&mut env.ctx.heap, u64::from(hdr.header_size));
    let dict_id = from_u64(&mut env.ctx.heap, u64::from(hdr.dict_id));
    let checksum = RawWord::atom(if hdr.checksum_flag {
        ATOM_TRUE
    } else {
        ATOM_FALSE
    });
    let mut pairs = [
        (
            RawWord::atom(env.meta.atoms.intern("frameContentSize")),
            content_size,
        ),
        (
            RawWord::atom(env.meta.atoms.intern("windowSize")),
            window_size,
        ),
        (
            RawWord::atom(env.meta.atoms.intern("blockSizeMax")),
            block_size,
        ),
        (
            RawWord::atom(env.meta.atoms.intern("frameType")),
            frame_type,
        ),
        (
            RawWord::atom(env.meta.atoms.intern("headerSize")),
            header_size,
        ),
        (RawWord::atom(env.meta.atoms.intern("dictID")), dict_id),
        (
            RawWord::atom(env.meta.atoms.intern("checksumFlag")),
            checksum,
        ),
    ];
    pairs.sort_unstable_by_key(|(k, _)| k.0);
    let mut keys = [RawWord::nil(); 7];
    let mut vals = [RawWord::nil(); 7];
    for (i, &(k, v)) in pairs.iter().enumerate() {
        keys[i] = k;
        vals[i] = v;
    }
    let flags = compute_flatmap_flags(&keys);
    let kt_w = alloc_flatmap_keys(&mut env.ctx.heap, &keys);
    let Ok(map_w) = alloc_flatmap_with_descriptor_raw(&mut env.ctx.heap, flags, kt_w, &vals) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let res = alloc_tuple(env, &[RawWord::atom(ATOM_OK), map_w]);
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, res))
}

macro_rules! submit_zstd {
    ($name:literal, $arity:literal, $cost:literal, $func:ident) => {
        inventory::submit! {
            CoreBifRegistration {
                module: "zstd",
                function: $name,
                arity: $arity,
                base_cost: $cost,
                capability: None,
                is_public: false,
                wants_process: false,
                func: $func,
                reentrant: None,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($func)),
            }
        }
    };
}

// These run as dirty CPU jobs that park their caller, so they run only through
// synchronized dispatch.
inventory::submit! {
    dreamvm_core_bif::CoreBifParksCaller {
        module: "zstd",
        function: "load_compress_dictionary_nif",
        arity: 2,
    }
}
inventory::submit! {
    dreamvm_core_bif::CoreBifParksCaller {
        module: "zstd",
        function: "load_decompress_dictionary_nif",
        arity: 2,
    }
}
inventory::submit! {
    dreamvm_core_bif::CoreBifParksCaller { module: "zstd", function: "create_cdict_nif", arity: 2 }
}
inventory::submit! {
    dreamvm_core_bif::CoreBifParksCaller { module: "zstd", function: "create_ddict_nif", arity: 1 }
}

submit_zstd!("init_compress_nif", 0, 20, cbif_init_compress);
submit_zstd!("load_compress_dictionary_nif", 2, 60, cbif_load_cdict);
submit_zstd!("ref_compress_dictionary_nif", 2, 20, cbif_ref_cdict);
submit_zstd!("set_compress_parameter_nif", 3, 20, cbif_set_cparam);
submit_zstd!("get_compress_parameter_nif", 2, 20, cbif_get_cparam);
submit_zstd!("set_pledged_src_size_nif", 2, 20, cbif_set_pledged_size);
submit_zstd!("compress_stream_nif", 3, 100, cbif_compress_stream);
submit_zstd!("compress_reset_nif", 1, 20, cbif_compress_reset);
submit_zstd!("compress_close_nif", 1, 20, cbif_compress_close);
submit_zstd!("init_decompress_nif", 0, 20, cbif_init_decompress);
submit_zstd!("load_decompress_dictionary_nif", 2, 60, cbif_load_ddict);
submit_zstd!("ref_decompress_dictionary_nif", 2, 20, cbif_ref_ddict);
submit_zstd!("set_decompress_parameter_nif", 3, 20, cbif_set_dparam);
submit_zstd!("get_decompress_parameter_nif", 2, 20, cbif_get_dparam);
submit_zstd!("decompress_stream_nif", 3, 100, cbif_decompress_stream);
submit_zstd!("decompress_reset_nif", 1, 20, cbif_decompress_reset);
submit_zstd!("decompress_close_nif", 1, 20, cbif_decompress_close);
submit_zstd!("create_cdict_nif", 2, 100, cbif_create_cdict);
submit_zstd!("create_ddict_nif", 1, 100, cbif_create_ddict);
submit_zstd!("getDictId_fromCDict_nif", 1, 10, cbif_dict_id_cdict);
submit_zstd!("getDictId_fromDDict_nif", 1, 10, cbif_dict_id_ddict);
submit_zstd!("getDictId_fromDict_nif", 1, 10, cbif_dict_id_raw);
submit_zstd!("getDictId_fromFrame_nif", 1, 10, cbif_dict_id_frame);
submit_zstd!("get_frame_header_nif", 1, 10, cbif_frame_header);

/// Link anchor retaining all 24 `zstd` `CoreBifRegistration`s in the assembled VM.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    let fns = [
        cbif_init_compress as *const (),
        cbif_load_cdict as *const (),
        cbif_ref_cdict as *const (),
        cbif_set_cparam as *const (),
        cbif_get_cparam as *const (),
        cbif_set_pledged_size as *const (),
        cbif_compress_stream as *const (),
        cbif_compress_reset as *const (),
        cbif_compress_close as *const (),
        cbif_init_decompress as *const (),
        cbif_load_ddict as *const (),
        cbif_ref_ddict as *const (),
        cbif_set_dparam as *const (),
        cbif_get_dparam as *const (),
        cbif_decompress_stream as *const (),
        cbif_decompress_reset as *const (),
        cbif_decompress_close as *const (),
        cbif_create_cdict as *const (),
        cbif_create_ddict as *const (),
        cbif_dict_id_cdict as *const (),
        cbif_dict_id_ddict as *const (),
        cbif_dict_id_raw as *const (),
        cbif_dict_id_frame as *const (),
        cbif_frame_header as *const (),
    ];
    core::hint::black_box(fns).len()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use dreamvm_core_bif::RegionOwnerBifExt as _;
    use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};
    use dreamvm_core_heap::binary::{read_binary, sub_bitstring_slice_raw};
    use dreamvm_core_heap::ets::EtsRegistry;
    use dreamvm_core_heap::quota::{IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota};
    use dreamvm_core_heap::region::RegionOwner;
    use dreamvm_core_word::AtomTable;

    use super::*;

    type CbifFn = for<'call> fn(&mut CoreBifEnv<'_, 'call, '_>, &[BifVal<'call>]) -> BifRet<'call>;

    fn call<'call>(
        env: &mut CoreBifEnv<'_, 'call, '_>,
        f: fn(&mut CoreBifEnv<'_, 'call, '_>, &[BifVal<'call>]) -> BifRet<'call>,
        args: &[RawWord],
    ) -> Result<RawWord, BifErr> {
        let args: Vec<BifVal<'call>> = args
            .iter()
            .map(|&w| BifVal::from_raw_unchecked_call(BIF_RAW, w))
            .collect();
        f(env, &args)
            .into_result()
            .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
    }

    /// A codec step whose output the isolate's binary quota refuses raises
    /// `system_limit` and resets the session: the same context then
    /// compresses a fresh frame holding only the next input.
    #[test]
    fn quota_refused_stream_output_resets_the_session() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(8192, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let cctx = call(&mut env, cbif_init_compress, &[]).unwrap();
                // Bytes zstd cannot shrink, so a finished step emits a large chunk.
                let mut state = 0x9E37_79B9_u32;
                let noise: Vec<u8> = (0..300_000)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 17;
                        state ^= state << 5;
                        state as u8
                    })
                    .collect();
                let noise_w = alloc_binary_raw(&mut env.ctx.heap, &noise);
                let end = RawWord::small(2);

                let tight = Arc::new(IsolateQuotaAccount::new(IsolateMemoryQuota {
                    max_binary_bytes: 64 * 1024,
                    ..IsolateMemoryQuota::default()
                }));
                let refused = with_isolate_quota(Some(&tight), || {
                    call(&mut env, cbif_compress_stream, &[cctx, noise_w, end])
                });
                assert_eq!(refused, Err(BifErr::SystemLimit));

                let hello_w = alloc_binary_raw(&mut env.ctx.heap, b"hello");
                let done = call(&mut env, cbif_compress_stream, &[cctx, hello_w, end]).unwrap();
                let frame = {
                    let read = env.turn_read();
                    let out = read.tuple_element_1based(read.brand(done), 2).unwrap();
                    read_binary(&read, out).unwrap().as_slice().to_vec()
                };
                let mut dctx = DecompressCtx::new().unwrap();
                let CodecOutcome::Done { output } = dctx.stream(&frame, EndDirective::End).unwrap()
                else {
                    panic!("one small frame decodes in one step");
                };
                assert_eq!(output, b"hello");
            })
            .unwrap();
    }

    #[test]
    fn streams_read_shifted_inputs_and_return_aligned_outputs() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(8192, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let end = RawWord::small(2);
                // `bytes` as a whole-byte window `shift` bits into a parent.
                let shifted = |env: &mut CoreBifEnv<'_, '_, '_>, bytes: &[u8], shift: usize| {
                    let mut parent = vec![0u8; bytes.len() + 1];
                    for (i, &b) in bytes.iter().enumerate() {
                        parent[i] |= b >> shift;
                        parent[i + 1] = b << (8 - shift);
                    }
                    let parent = alloc_binary_raw(&mut env.ctx.heap, &parent);
                    sub_bitstring_slice_raw(&mut env.ctx.heap, parent, shift, bytes.len() * 8)
                        .unwrap()
                };
                let output = |env: &CoreBifEnv<'_, '_, '_>, done| {
                    let read = env.turn_read();
                    let out = read.tuple_element_1based(read.brand(done), 2).unwrap();
                    read_binary(&read, out).unwrap().into_vec()
                };
                let long: Vec<u8> = (0..=255u8).cycle().take(1_000).collect();
                for shift in [1, 3, 7] {
                    for bytes in [&b"hello"[..], &long] {
                        let cctx = call(&mut env, cbif_init_compress, &[]).unwrap();
                        let input = shifted(&mut env, bytes, shift);
                        let args = [cctx, input, end];
                        let done = call(&mut env, cbif_compress_stream, &args).unwrap();
                        let frame = output(&env, done);

                        let dctx = call(&mut env, cbif_init_decompress, &[]).unwrap();
                        let input = shifted(&mut env, &frame, shift);
                        let args = [dctx, input, end];
                        let done = call(&mut env, cbif_decompress_stream, &args).unwrap();
                        assert_eq!(output(&env, done), bytes, "shift {shift}");
                    }
                }
            })
            .unwrap();
    }

    /// Each codec step is charged the timeslice OTP consumes for the input it
    /// took: one percent per 1024 bytes, between one and one hundred percent.
    #[test]
    fn codec_steps_are_charged_by_consumed_input() {
        assert_eq!(codec_step_work(0), 40);
        assert_eq!(codec_step_work(1023), 40);
        assert_eq!(codec_step_work(1024), 40);
        assert_eq!(codec_step_work(10 * 1024 + 5), 400);
        assert_eq!(codec_step_work(100 * 1024), 4000);
        assert_eq!(codec_step_work(usize::MAX), 4000);

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(16384, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let cctx = call(&mut env, cbif_init_compress, &[]).unwrap();
                let (cont, end) = (RawWord::small(0), RawWord::small(2));
                let data: Vec<u8> = (0..5 * 1024 + 7).map(|i| (i % 251) as u8).collect();
                let input = alloc_binary_raw(&mut env.ctx.heap, &data);
                call(&mut env, cbif_compress_stream, &[cctx, input, cont]).unwrap();
                assert_eq!(env.ctx.extra_reds, 5 * 40, "5 KiB consumed");
                let small = alloc_binary_raw(&mut env.ctx.heap, b"x");
                call(&mut env, cbif_compress_stream, &[cctx, small, end]).unwrap();
                assert_eq!(env.ctx.extra_reds, 6 * 40, "a tiny step still costs 1%");
                // A refused call charges nothing.
                assert_eq!(
                    call(
                        &mut env,
                        cbif_compress_stream,
                        &[cctx, RawWord::atom(ATOM_OK), cont]
                    ),
                    Err(BifErr::BadArg)
                );
                assert_eq!(env.ctx.extra_reds, 6 * 40);
            })
            .unwrap();
    }

    /// A step that leaves input unconsumed (`ContinueRem`) is billed for what it
    /// consumed (OTP's `in_buffer.pos`), not for the whole input handed to it: a
    /// frame of one empty megabyte followed by incompressible bytes fills the
    /// first output chunk after a few hundred input bytes.
    #[test]
    fn partially_consumed_steps_are_charged_by_the_bytes_consumed() {
        let mut x = 0x1234_5678_9abc_def0_u64;
        let mut data = vec![0u8; 1 << 20];
        data.extend((0..40 * 1024).map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        }));
        let mut cctx = CompressCtx::new().unwrap();
        let (mut frame, mut pending) = (Vec::new(), &data[..]);
        loop {
            match cctx.stream(pending, EndDirective::End).unwrap() {
                CodecOutcome::ContinueRem {
                    unconsumed_from,
                    output,
                } => {
                    frame.extend_from_slice(&output);
                    pending = &pending[unconsumed_from..];
                }
                CodecOutcome::Continue { output } | CodecOutcome::Flush { output } => {
                    frame.extend_from_slice(&output);
                    pending = &[];
                }
                CodecOutcome::Done { output } => {
                    frame.extend_from_slice(&output);
                    break;
                }
            }
        }
        let CodecOutcome::ContinueRem {
            unconsumed_from, ..
        } = DecompressCtx::new()
            .unwrap()
            .stream(&frame, EndDirective::Continue)
            .unwrap()
        else {
            panic!("the first output chunk fills before the input is consumed");
        };
        let (partial, whole) = (
            codec_step_work(unconsumed_from),
            codec_step_work(frame.len()),
        );
        assert!(partial < whole, "{partial} must be less than {whole}");

        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(65536, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let dctx = call(&mut env, cbif_init_decompress, &[]).unwrap();
                let input = alloc_binary_raw(&mut env.ctx.heap, &frame);
                let step = call(
                    &mut env,
                    cbif_decompress_stream,
                    &[dctx, input, RawWord::small(0)],
                )
                .unwrap();
                let read = env.turn_read();
                let tag = read.tuple_element_1based(read.brand(step), 1).unwrap();
                assert_eq!(
                    env.meta
                        .atoms
                        .resolve(tag.raw().as_atom().unwrap())
                        .as_deref(),
                    Some("continue")
                );
                assert_eq!(
                    read.tuple_arity(read.brand(step)),
                    Some(3),
                    "with a remainder"
                );
                assert_eq!(env.ctx.extra_reds, partial);
            })
            .unwrap();
    }

    /// The four dictionary leaves OTP runs as dirty CPU jobs complete on the
    /// caller's turn and agree with each other: a dictionary built by
    /// `create_cdict`/`create_ddict` and one loaded into a context by
    /// `load_*_dictionary` compress and decompress the same payload, while
    /// arguments OTP refuses are refused before any job is scheduled.
    #[test]
    fn dictionary_leaves_complete_and_refuse_bad_arguments_first() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(32768, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let dict = b"common-prefix-shared-across-records-".repeat(32);
                let payload = b"common-prefix-shared-across-records-payload-42";
                let dict_w = alloc_binary_raw(&mut env.ctx.heap, &dict);
                let ok = RawWord::atom(ATOM_OK);

                let cdict =
                    call(&mut env, cbif_create_cdict, &[dict_w, RawWord::small(3)]).unwrap();
                let ddict = call(&mut env, cbif_create_ddict, &[dict_w]).unwrap();
                assert_eq!(
                    call(&mut env, cbif_dict_id_cdict, &[cdict]),
                    call(&mut env, cbif_dict_id_ddict, &[ddict]),
                    "both dictionaries carry the one dictionary id"
                );

                let cctx = call(&mut env, cbif_init_compress, &[]).unwrap();
                let dctx = call(&mut env, cbif_init_decompress, &[]).unwrap();
                assert_eq!(call(&mut env, cbif_load_cdict, &[cctx, dict_w]), Ok(ok));
                assert_eq!(call(&mut env, cbif_load_ddict, &[dctx, dict_w]), Ok(ok));
                let payload_w = alloc_binary_raw(&mut env.ctx.heap, payload);
                let end = RawWord::small(2);
                let framed = call(&mut env, cbif_compress_stream, &[cctx, payload_w, end]).unwrap();
                let frame = {
                    let read = env.turn_read();
                    let out = read.tuple_element_1based(read.brand(framed), 2).unwrap();
                    read_binary(&read, out).unwrap().as_slice().to_vec()
                };
                assert_eq!(
                    backend::dict_id_from_frame(&frame),
                    backend::dict_id_from_dict(&dict)
                );
                let frame_w = alloc_binary_raw(&mut env.ctx.heap, &frame);
                let plain = call(&mut env, cbif_decompress_stream, &[dctx, frame_w, end]).unwrap();
                let read = env.turn_read();
                let out = read.tuple_element_1based(read.brand(plain), 2).unwrap();
                assert_eq!(read_binary(&read, out).unwrap().as_slice(), payload);

                // Refused on the caller's turn, before a job is scheduled.
                let level = RawWord::small(3);
                assert_eq!(
                    call(&mut env, cbif_create_cdict, &[ok, level]),
                    Err(BifErr::BadArg)
                );
                assert_eq!(
                    call(&mut env, cbif_create_cdict, &[dict_w, ok]),
                    Err(BifErr::BadArg)
                );
                assert_eq!(
                    call(&mut env, cbif_create_ddict, &[ok]),
                    Err(BifErr::BadArg)
                );
                assert_eq!(
                    call(&mut env, cbif_load_cdict, &[cctx, ok]),
                    Err(BifErr::BadArg)
                );
                // A decompression context is not a compression context.
                assert_eq!(
                    call(&mut env, cbif_load_cdict, &[dctx, dict_w]),
                    Err(BifErr::BadArg)
                );
                assert_eq!(
                    call(&mut env, cbif_load_ddict, &[cctx, dict_w]),
                    Err(BifErr::BadArg)
                );
            })
            .unwrap();
    }

    #[test]
    fn zstd_nif_registrations_are_private() {
        let regs: Vec<_> = inventory::iter::<CoreBifRegistration>
            .into_iter()
            .filter(|r| r.module == "zstd")
            .collect();
        assert_eq!(regs.len(), 24);
        assert!(
            regs.iter().all(|r| !r.is_public),
            "internal zstd:*_nif functions must not be publicly exported"
        );
    }

    /// The pinned OTP resolves the context before it looks at the data, so a
    /// caller that is not the controlling process gets
    /// `not_on_controlling_process` even with a non-binary input, while the
    /// controlling process gets a plain `badarg` for it.
    #[test]
    fn stream_resolves_the_context_owner_before_the_input() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(8192, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let not_binary = RawWord::atom(ATOM_OK);
                let (cont, end) = (RawWord::small(0), RawWord::small(2));
                for (init, stream) in [
                    (cbif_init_compress as CbifFn, cbif_compress_stream as CbifFn),
                    (
                        cbif_init_decompress as CbifFn,
                        cbif_decompress_stream as CbifFn,
                    ),
                ] {
                    let zctx = call(&mut env, init, &[]).unwrap();
                    assert_eq!(
                        call(&mut env, stream, &[zctx, not_binary, cont]),
                        Err(BifErr::BadArg)
                    );
                    env.meta.self_pid = RawWord::local_pid(0, 0, 2);
                    let foreign = call(&mut env, stream, &[zctx, not_binary, end]);
                    assert!(foreign.is_err());
                    let Some(pending) = take_pending_cold_outcome() else {
                        panic!("a foreign caller must raise, not return badarg");
                    };
                    let BifColdOutcome::Exception { reason_raw, .. } = *pending else {
                        panic!("expected an exception");
                    };
                    assert_eq!(
                        reason_raw,
                        RawWord::atom(atoms.intern("not_on_controlling_process"))
                    );
                    env.meta.self_pid = RawWord::local_pid(0, 0, 1);
                }
            })
            .unwrap();
    }

    /// A foreign caller, or a call on a closed context, is refused without
    /// taking the context lock, so it never waits for a dirty job holding it;
    /// a closed context stays `badarg` for the foreign caller, as in OTP.
    #[test]
    fn owner_and_closed_checks_do_not_wait_for_the_context_lock() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(8192, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let zctx = call(&mut env, cbif_init_compress as CbifFn, &[]).unwrap();
                let res = env.get_resource_arc::<CtxRes<CompressCtx>>(zctx).unwrap();
                {
                    // Locking again on this thread would deadlock.
                    let _held = res.lock();
                    env.meta.self_pid = RawWord::local_pid(0, 0, 2);
                    assert!(matches!(
                        ctx_res::<CompressCtx>(&env, zctx),
                        Err(ResErr::NotOwner)
                    ));
                }
                env.meta.self_pid = RawWord::local_pid(0, 0, 1);
                call(&mut env, cbif_compress_close as CbifFn, &[zctx]).unwrap();
                {
                    let _held = res.lock();
                    assert!(matches!(
                        ctx_res::<CompressCtx>(&env, zctx),
                        Err(ResErr::Badarg)
                    ));
                    env.meta.self_pid = RawWord::local_pid(0, 0, 2);
                    assert!(matches!(
                        ctx_res::<CompressCtx>(&env, zctx),
                        Err(ResErr::Badarg)
                    ));
                }
            })
            .unwrap();
    }

    /// `set_decompress_parameter_nif` reads its value as a C `int` before it
    /// looks at the key: a value that is not one is a bare `badarg`, not the
    /// structured `{badarg, {invalid_value, V}}`.
    #[test]
    fn decompress_setter_rejects_a_non_int_value_with_bare_badarg() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(8192, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let dctx = call(&mut env, cbif_init_decompress, &[]).unwrap();
                let key = RawWord::atom(atoms.intern("windowLogMax"));
                let bad_key = RawWord::atom(atoms.intern("no_such_key"));
                let not_int = RawWord::atom(ATOM_OK);
                for key in [key, bad_key] {
                    assert_eq!(
                        call(&mut env, cbif_set_dparam, &[dctx, key, not_int]),
                        Err(BifErr::BadArg)
                    );
                }
                // A real int reaches the key check, which is the structured error.
                let rejected = call(
                    &mut env,
                    cbif_set_dparam,
                    &[dctx, bad_key, RawWord::small(1)],
                );
                assert!(rejected.is_err());
                assert!(take_pending_cold_outcome().is_some());
            })
            .unwrap();
    }

    #[test]
    fn mid_stream_badarg_resets_session_matching_otp() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(8192, 256);
        owner
            .with_bif_ctx(|ctx| {
                let mut env =
                    CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                let cctx = call(&mut env, cbif_init_compress, &[]).unwrap();
                let cont = RawWord::small(0);
                let end = RawWord::small(2);
                let bad_dir = RawWord::small(99);

                // Start a frame with partial input, then trigger BadArg on invalid dir_v.
                let prefix_w = alloc_binary_raw(&mut env.ctx.heap, b"stale_prefix_");
                call(&mut env, cbif_compress_stream, &[cctx, prefix_w, cont]).unwrap();
                assert_eq!(
                    call(&mut env, cbif_compress_stream, &[cctx, prefix_w, bad_dir]),
                    Err(BifErr::BadArg)
                );

                // Session must have been reset: compressing "fresh" yields only "fresh".
                let fresh_w = alloc_binary_raw(&mut env.ctx.heap, b"fresh");
                let done = call(&mut env, cbif_compress_stream, &[cctx, fresh_w, end]).unwrap();
                let frame = {
                    let read = env.turn_read();
                    let out = read.tuple_element_1based(read.brand(done), 2).unwrap();
                    read_binary(&read, out).unwrap().as_slice().to_vec()
                };
                let mut dctx = DecompressCtx::new().unwrap();
                let CodecOutcome::Done { output } = dctx.stream(&frame, EndDirective::End).unwrap()
                else {
                    panic!("expected done");
                };
                assert_eq!(output, b"fresh");

                // Start another frame, then trigger BadArg on non-binary data_v.
                call(&mut env, cbif_compress_stream, &[cctx, prefix_w, cont]).unwrap();
                assert_eq!(
                    call(
                        &mut env,
                        cbif_compress_stream,
                        &[cctx, RawWord::atom(ATOM_OK), end]
                    ),
                    Err(BifErr::BadArg)
                );
                let done2 = call(&mut env, cbif_compress_stream, &[cctx, fresh_w, end]).unwrap();
                let frame2 = {
                    let read = env.turn_read();
                    let out = read.tuple_element_1based(read.brand(done2), 2).unwrap();
                    read_binary(&read, out).unwrap().as_slice().to_vec()
                };
                let mut dctx2 = DecompressCtx::new().unwrap();
                let CodecOutcome::Done { output: output2 } =
                    dctx2.stream(&frame2, EndDirective::End).unwrap()
                else {
                    panic!("expected done");
                };
                assert_eq!(output2, b"fresh");
            })
            .unwrap();
    }

    #[test]
    fn frame_header_and_raw_dict_iodata_are_bounded_against_shared_dags() {
        let atoms = AtomTable::with_bootstrap();
        let ets = EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(8192, 256);
        let tight = Arc::new(IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_binary_bytes: 8 * 1024,
            max_total_bytes: 16 * 1024,
            ..IsolateMemoryQuota::default()
        }));
        with_isolate_quota(Some(&tight), || {
            owner
                .with_bif_ctx(|ctx| {
                    let mut env =
                        CoreBifEnv::with_defaults(ctx, RawWord::local_pid(0, 0, 1), &atoms, &ets);
                    let mut dag = alloc_binary_raw(&mut env.ctx.heap, b"a");
                    for _ in 0..25 {
                        let pair = env.ctx.heap.alloc_cons(dag, RawWord::nil());
                        dag = env.ctx.heap.alloc_cons(dag, pair);
                    }
                    // Prefix reader stops at 32 bytes without flattening the 32 MiB DAG.
                    let dict_id = call(&mut env, cbif_dict_id_frame, &[dag]).unwrap();
                    assert_eq!(dict_id, RawWord::small(0));
                    // Raw dict iodata enforces quota instead of OOMing.
                    assert_eq!(
                        call(&mut env, cbif_dict_id_raw, &[dag]),
                        Err(BifErr::SystemLimit)
                    );
                })
                .unwrap();
        });
    }
}
