#![forbid(unsafe_code)]
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! The polyglot Rust process homes and typed services, built on
//! `dreamvm-core-{word,heap,bif,actor}`, `dreamvm-core-{code,exec}`
//! (`feature = "beam-core"`), and `dreamvm_nif::core_codec`.

pub mod gen_server;
pub mod homes;
pub mod native_pool;

pub use dreamvm_core_actor::GenCallFrom;
use dreamvm_core_bif::{BIF_RAW, BifCtx, BifErr, BifRet, BifVal};
use dreamvm_core_heap::region::TurnRead;
use dreamvm_core_word::{
    BrandWord, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_TUPLE,
};
pub use gen_server::{
    CoreCallReply, CoreCastAction, CoreDeferredReply, CoreServiceCtx, CoreServiceInitCtx,
    CoreTypedService,
};
#[cfg(feature = "beam-core")]
pub(crate) use homes::lookup_atom_existing;
#[cfg(feature = "beam-core")]
pub use homes::{AttachedVm, CoreSimVm};
pub use homes::{
    CoreAsyncCtx, CoreBirthMonitorReceipt, CoreBootError, CoreBoundaryOutcome, CoreCallFuture,
    CoreFiberCoroutine, CoreFiberCtx, CoreFiberStep, CoreNode, CoreProcessHandle, CoreProcessSpec,
    CoreRecvTimeoutError, CoreRegisterError, CoreScopeError, CoreShutdownOutcome, CoreSpawnError,
    CoreThreadCtx, CoreVm, CoreVmBuilder, CoreVmConfig, DEFAULT_SLICE_REDUCTIONS, ProcessDest,
    SliceBudgetHandle, SlicePolicy, SlicePolicyError, decode_from_detached, encode_to_detached,
};
pub(crate) use homes::{CoreNodeInner, ProcessDestRepr, RemoteDest, ReplyRoute, SendRoute};
#[cfg(feature = "beam-core")]
pub use homes::{decode_from_detached_for_node, encode_to_detached_for_node};
pub use native_pool::{NativeActorPool, NativeCompletedRecord};

/// Non-generic `--emit=asm` probe encoding an OTP `{'$gen_call', {SelfPid, AliasRef}, Payload}`
/// envelope directly onto `BifCtx<'call>` in a single young-heap slice check (`0` `sret`,
/// `0` `panic_bounds_check`).
#[inline(never)]
pub fn core_host_encode_gen_call_probe<'call>(
    ctx: &mut BifCtx<'call>,
    gen_call_atom: u32,
    self_pid: RawWord,
    alias_ref_id: u64,
    req_payload: BifVal<'call>,
) -> BifRet<'call> {
    let top = ctx.heap.young_top;
    let Some(end) = top.checked_add(9) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    if let Some(dst) = ctx.heap.young.get_mut(top..end) {
        dst[0] = RawWord::local_ref_header();
        dst[1] = RawWord(alias_ref_id);
        let ref_w = RawWord::direct(TAG_BOXED, SPACE_YOUNG, top);

        dst[2] = RawWord::tuple_header(2);
        dst[3] = self_pid;
        dst[4] = ref_w;
        let from_w = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top + 2);

        dst[5] = RawWord::tuple_header(3);
        dst[6] = RawWord::atom(gen_call_atom);
        dst[7] = from_w;
        dst[8] = req_payload.raw(BIF_RAW);
        ctx.heap.young_top = end;
        return BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            RawWord::direct(TAG_TUPLE, SPACE_YOUNG, top + 5),
        ));
    }
    BifRet::err(BifErr::SystemLimit)
}

/// Non-generic `--emit=asm` probe matching a `{AliasRef, Reply}` tuple on `TurnRead`
/// (`0` `sret`, `0` `panic_bounds_check`).
#[inline(never)]
pub fn core_host_decode_gen_reply_probe<'a, 'call>(
    read: &TurnRead<'a, 'call>,
    msg: BrandWord<'call>,
    expected_alias_ref: u64,
) -> BifRet<'call> {
    let raw = msg.raw();
    if raw.tag() != TAG_TUPLE {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(tup) = read
        .space_slice(raw.0)
        .get(raw.ptr_index()..)
        .and_then(|s| s.first_chunk::<3>())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if (tup[0].0 & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(tup[0].0) != 2 {
        return BifRet::err(BifErr::BadArg);
    }
    let tag_w = tup[1];
    if tag_w.tag() != TAG_BOXED {
        return BifRet::err(BifErr::BadArg);
    }
    let Some(ref_words) = read
        .space_slice(tag_w.0)
        .get(tag_w.ptr_index()..)
        .and_then(|s| s.first_chunk::<2>())
    else {
        return BifRet::err(BifErr::BadArg);
    };
    if dreamvm_core_word::decode_vm_local_ref_id(ref_words[0].0, ref_words[1].0)
        != Some(expected_alias_ref)
    {
        return BifRet::err(BifErr::BadKey);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, tup[2]))
}
