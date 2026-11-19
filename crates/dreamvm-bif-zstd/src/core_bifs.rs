//! Direct zero-alloc Micro-Core `CoreBifRegistration` entries for all 24 OTP `zstd` NIF leaves
//! backed by `CoreBifEnv::resources` (`SharedColdResourceTable`) and `crate::backend`.

use std::sync::Mutex;

use dreamvm_bif_traits::compat_v1::{ExcClass, raise_cold_raw};
use dreamvm_bif_traits::core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_bif_traits::core_bif::{BifErr, BifRet, BifVal};
use dreamvm_bif_traits::core_heap::bigint::{
    from_i64, from_u64, read_bigint_limbs, to_i64_in_heap,
};
use dreamvm_bif_traits::core_heap::binary::{alloc_binary_raw, read_binary};
use dreamvm_bif_traits::core_heap::cold_resources::{
    alloc_cold_handle_in_heap, read_cold_handle_in_heap,
};
use dreamvm_bif_traits::core_heap::flatmap::alloc_flatmap_with_descriptor_raw;
use dreamvm_bif_traits::core_heap::region::{TurnRead, compute_key_tuple_flags};
use dreamvm_bif_traits::core_heap::term_cmp::map_key_cmp;
use dreamvm_bif_traits::core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEFINED, RawWord, SPACE_YOUNG, TAG_BOXED,
    TAG_CONS, TAG_TUPLE,
};
use dreamvm_resources::Resource;

use crate::backend::{
    self, CodecOutcome, CompressCtx, CompressDict, DecompressCtx, DecompressDict, EndDirective,
    ParamError, ParamGet, ParamValue,
};

struct CoreCompressRes {
    owner_pid: RawWord,
    inner: Mutex<Option<CompressCtx>>,
}

struct CoreDecompressRes {
    owner_pid: RawWord,
    inner: Mutex<Option<DecompressCtx>>,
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
    let tag = RawWord::atom(env.atoms.intern("zstd_error"));
    let bin = alloc_binary_raw(&mut env.ctx.heap, msg.as_bytes());
    let reason = alloc_tuple(env, &[tag, bin]);
    raise_cold_raw(ExcClass::Error, reason)
}

fn raise_res_err<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, err: ResErr) -> BifRet<'call> {
    match err {
        ResErr::Badarg => BifRet::err(BifErr::BadArg),
        ResErr::NotOwner => {
            let reason = RawWord::atom(env.atoms.intern("not_on_controlling_process"));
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
            let ik = RawWord::atom(env.atoms.intern("invalid_key"));
            let badarg = RawWord::atom(env.atoms.intern("badarg"));
            let inner = alloc_tuple(env, &[ik, key_w]);
            let reason = alloc_tuple(env, &[badarg, inner]);
            raise_cold_raw(ExcClass::Error, reason)
        }
        ParamError::InvalidValue => {
            let iv = RawWord::atom(env.atoms.intern("invalid_value"));
            let badarg = RawWord::atom(env.atoms.intern("badarg"));
            let inner = alloc_tuple(env, &[iv, val_w]);
            let reason = alloc_tuple(env, &[badarg, inner]);
            raise_cold_raw(ExcClass::Error, reason)
        }
        ParamError::Zstd(msg) => raise_zstd_err(env, &msg),
    }
}

fn flatten_iodata(read: &TurnRead<'_, '_>, root: RawWord) -> Option<Vec<u8>> {
    if let Some(bv) = read_binary(read, read.brand(root)) {
        return Some(bv.as_slice().to_vec());
    }
    if root.is_nil() {
        return Some(Vec::new());
    }
    if root.tag() != TAG_CONS {
        return None;
    }
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(mut cur) = stack.pop() {
        while cur.tag() == TAG_CONS {
            let (h, t) = read.as_cons(read.brand(cur))?;
            let hw = h.raw();
            let tw = t.raw();
            if !tw.is_nil() {
                stack.push(tw);
            }
            if let Some(b) = hw.as_small() {
                let byte = u8::try_from(b).ok()?;
                out.push(byte);
                break;
            } else if let Some(bv) = read_binary(read, h) {
                out.extend_from_slice(bv.as_slice());
                break;
            } else if hw.is_nil() {
                break;
            } else if hw.tag() == TAG_CONS {
                cur = hw;
            } else {
                return None;
            }
        }
        if cur.tag() != TAG_CONS && !cur.is_nil() {
            if let Some(bv) = read_binary(read, read.brand(cur)) {
                out.extend_from_slice(bv.as_slice());
            } else {
                return None;
            }
        }
    }
    Some(out)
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

fn read_exact_bin(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<Vec<u8>> {
    let read = env.turn_read();
    read_binary(&read, read.brand(w)).map(|bv| bv.as_slice().to_vec())
}

fn read_iodata_arg(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<Vec<u8>> {
    let read = env.turn_read();
    flatten_iodata(&read, w)
}

fn decode_param_val(env: &CoreBifEnv<'_, '_, '_>, w: RawWord) -> Option<ParamValue> {
    if let Some(aid) = w.as_atom() {
        let name = env.atoms.resolve(aid)?;
        return Some(match name.as_str() {
            "true" => ParamValue::Bool(true),
            "false" => ParamValue::Bool(false),
            other => ParamValue::Atom(other.to_owned()),
        });
    }
    to_i64_in_heap(&env.ctx.heap, w).map(ParamValue::Int)
}

fn encode_param_get<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, pg: ParamGet) -> BifRet<'call> {
    let w = match pg {
        ParamGet::Int(n) => from_i64(&mut env.ctx.heap, n),
        ParamGet::Bool(true) => RawWord::atom(ATOM_TRUE),
        ParamGet::Bool(false) => RawWord::atom(ATOM_FALSE),
        ParamGet::Strategy(s) => RawWord::atom(env.atoms.intern(s)),
    };
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn encode_codec_outcome<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    outcome: CodecOutcome,
) -> BifRet<'call> {
    let w = match outcome {
        CodecOutcome::ContinueRem { remainder, output } => {
            let tag = RawWord::atom(env.atoms.intern("continue"));
            let rem_w = alloc_binary_raw(&mut env.ctx.heap, &remainder);
            let out_w = alloc_binary_raw(&mut env.ctx.heap, &output);
            alloc_tuple(env, &[tag, rem_w, out_w])
        }
        CodecOutcome::Continue { output } => {
            let tag = RawWord::atom(env.atoms.intern("continue"));
            let out_w = alloc_binary_raw(&mut env.ctx.heap, &output);
            alloc_tuple(env, &[tag, out_w])
        }
        CodecOutcome::Flush { output } => {
            let tag = RawWord::atom(env.atoms.intern("flush"));
            let out_w = alloc_binary_raw(&mut env.ctx.heap, &output);
            alloc_tuple(env, &[tag, out_w])
        }
        CodecOutcome::Done { output } => {
            let tag = RawWord::atom(env.atoms.intern("done"));
            let out_w = alloc_binary_raw(&mut env.ctx.heap, &output);
            alloc_tuple(env, &[tag, out_w])
        }
    };
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn with_cctx<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    handle_w: RawWord,
    f: impl FnOnce(&mut CompressCtx) -> R,
) -> Result<R, ResErr> {
    let id = read_cold_handle_in_heap(&env.ctx.heap, handle_w).ok_or(ResErr::Badarg)?;
    let caller = env.self_pid;
    env.resources
        .with_resource::<CoreCompressRes, Result<R, ResErr>>(id.slot_idx, id.generation, |res| {
            if !caller.is_nil() && !res.owner_pid.is_nil() && res.owner_pid != caller {
                return Err(ResErr::NotOwner);
            }
            let mut guard = res.inner.lock().unwrap_or_else(|e| e.into_inner());
            let ctx = guard.as_mut().ok_or(ResErr::Badarg)?;
            Ok(f(ctx))
        })
        .ok_or(ResErr::Badarg)?
}

fn with_dctx<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    handle_w: RawWord,
    f: impl FnOnce(&mut DecompressCtx) -> R,
) -> Result<R, ResErr> {
    let id = read_cold_handle_in_heap(&env.ctx.heap, handle_w).ok_or(ResErr::Badarg)?;
    let caller = env.self_pid;
    env.resources
        .with_resource::<CoreDecompressRes, Result<R, ResErr>>(id.slot_idx, id.generation, |res| {
            if !caller.is_nil() && !res.owner_pid.is_nil() && res.owner_pid != caller {
                return Err(ResErr::NotOwner);
            }
            let mut guard = res.inner.lock().unwrap_or_else(|e| e.into_inner());
            let ctx = guard.as_mut().ok_or(ResErr::Badarg)?;
            Ok(f(ctx))
        })
        .ok_or(ResErr::Badarg)?
}

fn cbif_init_compress<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let id = env.resources.alloc_resource(CoreCompressRes {
        owner_pid: env.self_pid,
        inner: Mutex::new(Some(CompressCtx::new(None))),
    });
    let w = alloc_cold_handle_in_heap(&mut env.ctx.heap, id);
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn cbif_init_decompress<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let id = env.resources.alloc_resource(CoreDecompressRes {
        owner_pid: env.self_pid,
        inner: Mutex::new(Some(DecompressCtx::new(None))),
    });
    let w = alloc_cold_handle_in_heap(&mut env.ctx.heap, id);
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn cbif_load_cdict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = read_iodata_arg(env, dict_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match with_cctx(env, ctx_v.raw(), |c| c.load_dictionary(&bytes)) {
        Ok(Ok(())) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK))),
        Ok(Err(e)) => raise_zstd_err(env, &e.0),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_load_ddict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = read_iodata_arg(env, dict_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match with_dctx(env, ctx_v.raw(), |d| d.load_dictionary(&bytes)) {
        Ok(Ok(())) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK))),
        Ok(Err(e)) => raise_zstd_err(env, &e.0),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_ref_cdict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(dict_id) = read_cold_handle_in_heap(&env.ctx.heap, dict_v.raw()) else {
        return match with_cctx(env, ctx_v.raw(), |_| ()) {
            Ok(()) => BifRet::err(BifErr::BadArg),
            Err(re) => raise_res_err(env, re),
        };
    };
    let Some(cdict_res) =
        env.resources
            .with_resource::<CoreCDictRes, _>(dict_id.slot_idx, dict_id.generation, |r| {
                r.0.clone()
            })
    else {
        return match with_cctx(env, ctx_v.raw(), |_| ()) {
            Ok(()) => BifRet::err(BifErr::BadArg),
            Err(re) => raise_res_err(env, re),
        };
    };
    match with_cctx(env, ctx_v.raw(), |c| c.ref_cdict(&cdict_res)) {
        Ok(Ok(())) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK))),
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
    let Some(dict_id) = read_cold_handle_in_heap(&env.ctx.heap, dict_v.raw()) else {
        return match with_dctx(env, ctx_v.raw(), |_| ()) {
            Ok(()) => BifRet::err(BifErr::BadArg),
            Err(re) => raise_res_err(env, re),
        };
    };
    let Some(ddict_res) =
        env.resources
            .with_resource::<CoreDDictRes, _>(dict_id.slot_idx, dict_id.generation, |r| {
                r.0.clone()
            })
    else {
        return match with_dctx(env, ctx_v.raw(), |_| ()) {
            Ok(()) => BifRet::err(BifErr::BadArg),
            Err(re) => raise_res_err(env, re),
        };
    };
    match with_dctx(env, ctx_v.raw(), |d| d.ref_ddict(&ddict_res)) {
        Ok(Ok(())) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK))),
        Ok(Err(e)) => raise_zstd_err(env, &e.0),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_set_cparam<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, key_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let key_str = key_v.raw().as_atom().and_then(|a| env.atoms.resolve(a));
    let pval = decode_param_val(env, val_v.raw());
    let (Some(k), Some(v)) = (key_str.as_deref(), pval.as_ref()) else {
        let err = if key_str.is_none() {
            ParamError::InvalidKey
        } else {
            ParamError::InvalidValue
        };
        return raise_param_err(env, err, key_v.raw(), val_v.raw());
    };
    match with_cctx(env, ctx_v.raw(), |c| c.set_parameter(k, v)) {
        Ok(Ok(())) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK))),
        Ok(Err(pe)) => raise_param_err(env, pe, key_v.raw(), val_v.raw()),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_set_dparam<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, key_v, val_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let key_str = key_v.raw().as_atom().and_then(|a| env.atoms.resolve(a));
    let pval = decode_param_val(env, val_v.raw());
    let (Some(k), Some(v)) = (key_str.as_deref(), pval.as_ref()) else {
        let err = if key_str.is_none() {
            ParamError::InvalidKey
        } else {
            ParamError::InvalidValue
        };
        return raise_param_err(env, err, key_v.raw(), val_v.raw());
    };
    match with_dctx(env, ctx_v.raw(), |d| d.set_parameter(k, v)) {
        Ok(Ok(())) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK))),
        Ok(Err(pe)) => raise_param_err(env, pe, key_v.raw(), val_v.raw()),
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
    let Some(k) = key_v.raw().as_atom().and_then(|a| env.atoms.resolve(a)) else {
        return raise_param_err(env, ParamError::InvalidKey, key_v.raw(), key_v.raw());
    };
    match with_cctx(env, ctx_v.raw(), |c| c.get_parameter(&k)) {
        Ok(Ok(pg)) => encode_param_get(env, pg),
        Ok(Err(pe)) => raise_param_err(env, pe, key_v.raw(), key_v.raw()),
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
    let Some(k) = key_v.raw().as_atom().and_then(|a| env.atoms.resolve(a)) else {
        return raise_param_err(env, ParamError::InvalidKey, key_v.raw(), key_v.raw());
    };
    match with_dctx(env, ctx_v.raw(), |d| d.get_parameter(&k)) {
        Ok(Ok(pg)) => encode_param_get(env, pg),
        Ok(Err(pe)) => raise_param_err(env, pe, key_v.raw(), key_v.raw()),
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
    if let Err(re) = with_cctx(env, ctx_v.raw(), |_| ()) {
        return raise_res_err(env, re);
    }
    let Some(sz) = read_u64(env, size_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match with_cctx(env, ctx_v.raw(), |c| c.set_pledged_src_size(sz)) {
        Ok(Ok(())) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK))),
        Ok(Err(e)) => raise_zstd_err(env, &e.0),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_compress_stream<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, data_v, dir_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = read_exact_bin(env, data_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    if let Err(re) = with_cctx(env, ctx_v.raw(), |_| ()) {
        return raise_res_err(env, re);
    }
    let Some(dir) = to_i64_in_heap(&env.ctx.heap, dir_v.raw()).and_then(EndDirective::from_i64)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    match with_cctx(env, ctx_v.raw(), |c| c.stream(&bytes, dir)) {
        Ok(Ok(out)) => encode_codec_outcome(env, out),
        Ok(Err(e)) => raise_zstd_err(env, &e.0),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_decompress_stream<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, data_v, dir_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = read_exact_bin(env, data_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    if let Err(re) = with_dctx(env, ctx_v.raw(), |_| ()) {
        return raise_res_err(env, re);
    }
    let Some(dir) = to_i64_in_heap(&env.ctx.heap, dir_v.raw()).and_then(EndDirective::from_i64)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    match with_dctx(env, ctx_v.raw(), |d| d.stream(&bytes, dir)) {
        Ok(Ok(out)) => encode_codec_outcome(env, out),
        Ok(Err(e)) => raise_zstd_err(env, &e.0),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_compress_reset<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    match with_cctx(env, ctx_v.raw(), CompressCtx::reset) {
        Ok(()) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK))),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_decompress_reset<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    match with_dctx(env, ctx_v.raw(), DecompressCtx::reset) {
        Ok(()) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK))),
        Err(re) => raise_res_err(env, re),
    }
}

fn cbif_compress_close<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(id) = read_cold_handle_in_heap(&env.ctx.heap, ctx_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let caller = env.self_pid;
    let closed = env
        .resources
        .with_resource::<CoreCompressRes, Result<(), ResErr>>(id.slot_idx, id.generation, |res| {
            if !caller.is_nil() && !res.owner_pid.is_nil() && res.owner_pid != caller {
                return Err(ResErr::NotOwner);
            }
            let mut guard = res.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.take().is_none() {
                return Err(ResErr::Badarg);
            }
            Ok(())
        });
    match closed {
        Some(Ok(())) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK))),
        Some(Err(re)) => raise_res_err(env, re),
        None => BifRet::err(BifErr::BadArg),
    }
}

fn cbif_decompress_close<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(id) = read_cold_handle_in_heap(&env.ctx.heap, ctx_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let caller = env.self_pid;
    let closed = env
        .resources
        .with_resource::<CoreDecompressRes, Result<(), ResErr>>(
            id.slot_idx,
            id.generation,
            |res| {
                if !caller.is_nil() && !res.owner_pid.is_nil() && res.owner_pid != caller {
                    return Err(ResErr::NotOwner);
                }
                let mut guard = res.inner.lock().unwrap_or_else(|e| e.into_inner());
                if guard.take().is_none() {
                    return Err(ResErr::Badarg);
                }
                Ok(())
            },
        );
    match closed {
        Some(Ok(())) => BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::atom(ATOM_OK))),
        Some(Err(re)) => raise_res_err(env, re),
        None => BifRet::err(BifErr::BadArg),
    }
}

fn cbif_create_cdict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dict_v, level_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = read_exact_bin(env, dict_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(level) =
        to_i64_in_heap(&env.ctx.heap, level_v.raw()).and_then(|v| i32::try_from(v).ok())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    match backend::create_cdict(&bytes, level) {
        Some(dict) => {
            let id = env
                .resources
                .alloc_resource(CoreCDictRes(Resource::new(dict)));
            let w = alloc_cold_handle_in_heap(&mut env.ctx.heap, id);
            BifRet::ok(BifVal::from_raw_unchecked_call(w))
        }
        None => {
            let r = RawWord::atom(env.atoms.intern("invalid_compress_dict"));
            let tup = alloc_tuple(env, &[RawWord::atom(ATOM_ERROR), r]);
            BifRet::ok(BifVal::from_raw_unchecked_call(tup))
        }
    }
}

fn cbif_create_ddict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = read_exact_bin(env, dict_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    match backend::create_ddict(&bytes) {
        Some(dict) => {
            let id = env
                .resources
                .alloc_resource(CoreDDictRes(Resource::new(dict)));
            let w = alloc_cold_handle_in_heap(&mut env.ctx.heap, id);
            BifRet::ok(BifVal::from_raw_unchecked_call(w))
        }
        None => {
            let r = RawWord::atom(env.atoms.intern("invalid_decompress_dict"));
            let tup = alloc_tuple(env, &[RawWord::atom(ATOM_ERROR), r]);
            BifRet::ok(BifVal::from_raw_unchecked_call(tup))
        }
    }
}

fn cbif_dict_id_cdict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(id) = read_cold_handle_in_heap(&env.ctx.heap, dict_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(Ok(did)) =
        env.resources
            .with_resource::<CoreCDictRes, _>(id.slot_idx, id.generation, |r| {
                r.0.with_value(backend::cdict_id)
            })
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let w = from_u64(&mut env.ctx.heap, u64::from(did));
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn cbif_dict_id_ddict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(id) = read_cold_handle_in_heap(&env.ctx.heap, dict_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(Ok(did)) =
        env.resources
            .with_resource::<CoreDDictRes, _>(id.slot_idx, id.generation, |r| {
                r.0.with_value(backend::ddict_id)
            })
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let w = from_u64(&mut env.ctx.heap, u64::from(did));
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn cbif_dict_id_raw<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = read_iodata_arg(env, dict_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let did = backend::dict_id_from_dict(&bytes);
    let w = from_u64(&mut env.ctx.heap, u64::from(did));
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn cbif_dict_id_frame<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [frame_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = read_iodata_arg(env, frame_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let did = backend::dict_id_from_frame(&bytes);
    let w = from_u64(&mut env.ctx.heap, u64::from(did));
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn cbif_frame_header<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [frame_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(bytes) = read_iodata_arg(env, frame_v.raw()) else {
        return BifRet::err(BifErr::BadArg);
    };
    let hdr = match backend::get_frame_header(&bytes) {
        Ok(h) => h,
        Err(msg) => return raise_zstd_err(env, &msg),
    };
    let content_size = match hdr.frame_content_size {
        Some(v) => from_u64(&mut env.ctx.heap, v),
        None => RawWord::atom(ATOM_UNDEFINED),
    };
    let window_size = from_u64(&mut env.ctx.heap, hdr.window_size);
    let block_size = from_u64(&mut env.ctx.heap, u64::from(hdr.block_size_max));
    let frame_type = RawWord::atom(env.atoms.intern(if hdr.is_skippable {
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
            RawWord::atom(env.atoms.intern("frameContentSize")),
            content_size,
        ),
        (RawWord::atom(env.atoms.intern("windowSize")), window_size),
        (RawWord::atom(env.atoms.intern("blockSizeMax")), block_size),
        (RawWord::atom(env.atoms.intern("frameType")), frame_type),
        (RawWord::atom(env.atoms.intern("headerSize")), header_size),
        (RawWord::atom(env.atoms.intern("dictID")), dict_id),
        (RawWord::atom(env.atoms.intern("checksumFlag")), checksum),
    ];
    {
        let read = env.turn_read();
        pairs.sort_by(|(ka, _), (kb, _)| map_key_cmp(&read, Some(env.atoms), *ka, *kb));
    }
    let keys: Vec<RawWord> = pairs.iter().map(|(k, _)| *k).collect();
    let vals: Vec<RawWord> = pairs.iter().map(|(_, v)| *v).collect();
    let flags = compute_key_tuple_flags(&keys);
    let top = env.ctx.heap.young_top;
    let kt_need = 1 + keys.len();
    let kt_w = if let Some(dst) = env.ctx.heap.young.get_mut(top..top + kt_need) {
        dst[0] = RawWord::key_tuple_header(keys.len(), flags);
        dst[1..].copy_from_slice(&keys);
        env.ctx.heap.young_top = top + kt_need;
        RawWord::direct(TAG_BOXED, SPACE_YOUNG, top)
    } else {
        env.ctx.heap.overflow_mut().alloc_key_tuple(flags, &keys)
    };
    let Ok(map_w) = alloc_flatmap_with_descriptor_raw(&mut env.ctx.heap, flags, kt_w, &vals) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let res = alloc_tuple(env, &[RawWord::atom(ATOM_OK), map_w]);
    BifRet::ok(BifVal::from_raw_unchecked_call(res))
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
                is_public: true,
                wants_process: false,
                func: $func,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: concat!(module_path!(), "::", stringify!($func)),
            }
        }
    };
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
