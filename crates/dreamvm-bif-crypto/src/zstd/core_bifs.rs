//! Direct zero-alloc Micro-Core `CoreBifRegistration` entries for all 24 OTP `zstd` NIF leaves
//! backed by `CoreBifEnv::resources` (`SharedColdResourceTable`) and `crate::backend`.

use std::sync::Mutex;

use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::yielding::{ExcClass, raise_cold_raw};
use dreamvm_core_bif::{BifErr, BifRet, BifVal};
use dreamvm_core_heap::bigint::{from_i64, from_u64, read_bigint_limbs, to_i64_in_heap};
use dreamvm_core_heap::binary::{
    ON_HEAP_BIN_LIMIT, alloc_binary_raw, read_binary, sub_binary_slice_raw,
};
use dreamvm_core_heap::cold_resources::{alloc_cold_handle_in_heap, read_cold_handle_in_heap};
use dreamvm_core_heap::flatmap::{alloc_flatmap_keys, alloc_flatmap_with_descriptor_raw};
use dreamvm_core_heap::region::compute_flatmap_flags;
use dreamvm_core_word::{
    ATOM_ERROR, ATOM_FALSE, ATOM_OK, ATOM_TRUE, ATOM_UNDEFINED, RawWord, SPACE_YOUNG, TAG_CONS,
    TAG_TUPLE,
};
use dreamvm_resources::Resource;

use super::backend::{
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

fn with_exact_bin<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    w: RawWord,
    f: impl FnOnce(&[u8]) -> R,
) -> Option<R> {
    let read = env.turn_read();
    let bv = read_binary(&read, read.brand(w))?;
    Some(f(bv.as_slice()))
}

fn with_iodata_arg<R>(
    env: &CoreBifEnv<'_, '_, '_>,
    root: RawWord,
    f: impl FnOnce(&[u8]) -> R,
) -> Option<R> {
    let read = env.turn_read();
    if let Some(bv) = read_binary(&read, read.brand(root)) {
        return Some(f(bv.as_slice()));
    }
    if root.is_nil() {
        return Some(f(&[]));
    }
    if root.tag() != TAG_CONS {
        return None;
    }
    let mut inline = [0u8; ON_HEAP_BIN_LIMIT];
    let mut inline_len = 0usize;
    let mut spilled: Option<Vec<u8>> = None;
    let mut push_slice = |chunk: &[u8]| {
        if let Some(vec) = spilled.as_mut() {
            vec.extend_from_slice(chunk);
        } else if inline_len + chunk.len() <= ON_HEAP_BIN_LIMIT {
            inline[inline_len..inline_len + chunk.len()].copy_from_slice(chunk);
            inline_len += chunk.len();
        } else {
            let mut vec = Vec::with_capacity((inline_len + chunk.len()).max(128));
            vec.extend_from_slice(&inline[..inline_len]);
            vec.extend_from_slice(chunk);
            spilled = Some(vec);
        }
    };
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
                push_slice(&[byte]);
                break;
            } else if let Some(bv) = read_binary(&read, h) {
                push_slice(bv.as_slice());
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
            let bv = read_binary(&read, read.brand(cur))?;
            push_slice(bv.as_slice());
        }
    }
    Some(match spilled.as_deref() {
        Some(slice) => f(slice),
        None => f(&inline[..inline_len]),
    })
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
    input_w: RawWord,
    input_len: usize,
    outcome: CodecOutcome,
) -> BifRet<'call> {
    let w = match outcome {
        CodecOutcome::ContinueRem {
            unconsumed_from,
            output,
        } => {
            let tag = RawWord::atom(env.atoms.intern("continue"));
            let rem_len = input_len.saturating_sub(unconsumed_from);
            let Ok(rem_w) =
                sub_binary_slice_raw(&mut env.ctx.heap, input_w, unconsumed_from, rem_len)
            else {
                return BifRet::err(BifErr::BadArg);
            };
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
    let ctx = match CompressCtx::new() {
        Ok(c) => c,
        Err(e) => return raise_zstd_err(env, &e.0),
    };
    let cold = env.resources.alloc_resource(CoreCompressRes {
        owner_pid: env.self_pid,
        inner: Mutex::new(Some(ctx)),
    });
    let w = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn cbif_init_decompress<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    if !args.is_empty() {
        return BifRet::err(BifErr::BadArity);
    }
    let ctx = match DecompressCtx::new() {
        Ok(d) => d,
        Err(e) => return raise_zstd_err(env, &e.0),
    };
    let cold = env.resources.alloc_resource(CoreDecompressRes {
        owner_pid: env.self_pid,
        inner: Mutex::new(Some(ctx)),
    });
    let w = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
    BifRet::ok(BifVal::from_raw_unchecked_call(w))
}

fn cbif_load_cdict<'call>(
    env: &mut CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    let [ctx_v, dict_v] = args else {
        return BifRet::err(BifErr::BadArity);
    };
    let Some(res) = with_iodata_arg(env, dict_v.raw(), |bytes| {
        with_cctx(env, ctx_v.raw(), |c| c.load_dictionary(bytes))
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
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
    let Some(res) = with_iodata_arg(env, dict_v.raw(), |bytes| {
        with_dctx(env, ctx_v.raw(), |d| d.load_dictionary(bytes))
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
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
    if with_exact_bin(env, data_v.raw(), |_| ()).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    if let Err(re) = with_cctx(env, ctx_v.raw(), |_| ()) {
        return raise_res_err(env, re);
    }
    let Some(dir) = to_i64_in_heap(&env.ctx.heap, dir_v.raw()).and_then(EndDirective::from_i64)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((input_len, res)) = with_exact_bin(env, data_v.raw(), |bytes| {
        (
            bytes.len(),
            with_cctx(env, ctx_v.raw(), |c| c.stream(bytes, dir)),
        )
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(Ok(out)) => encode_codec_outcome(env, data_v.raw(), input_len, out),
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
    if with_exact_bin(env, data_v.raw(), |_| ()).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    if let Err(re) = with_dctx(env, ctx_v.raw(), |_| ()) {
        return raise_res_err(env, re);
    }
    let Some(dir) = to_i64_in_heap(&env.ctx.heap, dir_v.raw()).and_then(EndDirective::from_i64)
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some((input_len, res)) = with_exact_bin(env, data_v.raw(), |bytes| {
        (
            bytes.len(),
            with_dctx(env, ctx_v.raw(), |d| d.stream(bytes, dir)),
        )
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match res {
        Ok(Ok(out)) => encode_codec_outcome(env, data_v.raw(), input_len, out),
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
    if with_exact_bin(env, dict_v.raw(), |_| ()).is_none() {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(level) =
        to_i64_in_heap(&env.ctx.heap, level_v.raw()).and_then(|v| i32::try_from(v).ok())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    let Some(created) = with_exact_bin(env, dict_v.raw(), |bytes| {
        backend::create_cdict(bytes, level)
    }) else {
        return BifRet::err(BifErr::BadArg);
    };
    match created {
        Some(dict) => {
            let cold = env
                .resources
                .alloc_resource(CoreCDictRes(Resource::new(dict)));
            let w = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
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
    let Some(created) = with_exact_bin(env, dict_v.raw(), backend::create_ddict) else {
        return BifRet::err(BifErr::BadArg);
    };
    match created {
        Some(dict) => {
            let cold = env
                .resources
                .alloc_resource(CoreDDictRes(Resource::new(dict)));
            let w = alloc_cold_handle_in_heap(&mut env.ctx.heap, &cold);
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
    let Some(did) = with_iodata_arg(env, dict_v.raw(), backend::dict_id_from_dict) else {
        return BifRet::err(BifErr::BadArg);
    };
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
    let Some(did) = with_iodata_arg(env, frame_v.raw(), backend::dict_id_from_frame) else {
        return BifRet::err(BifErr::BadArg);
    };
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
    let Some(hdr_res) = with_iodata_arg(env, frame_v.raw(), backend::get_frame_header) else {
        return BifRet::err(BifErr::BadArg);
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
