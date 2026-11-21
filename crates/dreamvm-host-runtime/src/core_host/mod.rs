#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! Next-generation polyglot Rust SDK runtime, process homes, and OTP host
//! drivers built directly on `dreamvm-core-{word,heap,bif,actor}`,
//! `dreamvm-core-{code,exec}` (`feature = "beam"`), `dreamvm_nif::core_codec`,
//! and `dreamvm_core_actor::substrate`.

#[cfg(feature = "beam")]
pub(crate) mod boot_beams;
pub mod gen_server;
pub mod homes;
pub mod native_pool;
pub mod otp_hosts;

pub use dreamvm_core_actor::GenCallFrom;
pub use gen_server::{
    CoreCallReply, CoreCastAction, CoreDeferredReply, CoreRawGenServerDriver, CoreServiceCtx,
    CoreServiceInitCtx, CoreTypedService, classify_mailbox_etf_event,
};
#[cfg(feature = "beam")]
pub(crate) use homes::lookup_atom_existing;
#[cfg(feature = "beam")]
pub use homes::{AttachedVm, CoreSimVm};
pub use homes::{
    CoreAsyncCtx, CoreBootError, CoreBoundaryOutcome, CoreCallFuture, CoreDest, CoreFiberCoroutine,
    CoreFiberCtx, CoreFiberStep, CoreNode, CoreProcessHandle, CoreProcessSpec,
    CoreRecvTimeoutError, CoreRegisterError, CoreScopeError, CoreShutdownOutcome, CoreSpawnError,
    CoreThreadCtx, CoreVm, CoreVmBuilder, CoreVmConfig, decode_from_detached, encode_to_detached,
};
pub(crate) use homes::{RemoteDest, SendRoute};
pub use native_pool::{NativeActorPool, NativeCompletedRecord};
#[cfg(feature = "beam")]
pub use otp_hosts::{
    CoreCapturingIoSink, CoreCodeHost, CoreErpcHost, CoreFileHost, CoreGlobalHost, CoreIoHost,
};
pub use otp_hosts::{CoreChildStarter, CoreSupervisedChild, CoreSupervisorHost};

use dreamvm_core_bif::{BifCtx, BifErr, BifRet, BifVal};
use dreamvm_core_heap::region::TurnRead;
use dreamvm_core_word::{
    BrandWord, HDR_LOCAL_REF, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG, TAG_BOXED,
    TAG_TUPLE,
};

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
        dst[8] = req_payload.raw();
        ctx.heap.young_top = end;
        return BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::direct(
            TAG_TUPLE,
            SPACE_YOUNG,
            top + 5,
        )));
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
    if (ref_words[0].0 & HDR_SUBTAG_MASK) != HDR_LOCAL_REF || ref_words[1].0 != expected_alias_ref {
        return BifRet::err(BifErr::BadKey);
    }
    BifRet::ok(BifVal::from_raw_unchecked_call(tup[2]))
}
