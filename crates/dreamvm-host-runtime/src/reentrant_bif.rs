#![forbid(unsafe_code)]

//! Same-pid BEAM-reentrant `#[bif(typed)]` branded contexts, error lowering,
//! admission host (`ReentrantBifHost`), and macro runtime entry helpers.
//!
//! Three execution models share a uniform, capability-scoped API on the caller's
//! own `Pid` without exposing mailbox drains (`recv` / `try_recv`) or `node()`:
//! - [`BifAsyncCtx`] (`async fn`): `Send + !Sync + !Clone + !Copy`, polled on the
//!   caller's scheduler shard using the shard's `LocalTimerWheel` (zero Tokio dependency).
//! - `BifFiberCtx` (`schedule = "fiber"`, requires feature `fiber`): `!Send + !Sync + !Clone + !Copy`,
//!   running on a scheduler-pinned stackful coroutine with persistent quota accounting.
//! - [`BifThreadCtx`] (`schedule = "thread"`): `!Send + !Sync + !Clone + !Copy`,
//!   running on a bounded OS worker thread guarded by `ThreadTierPool`.

use core::borrow::Borrow;
use core::cell::Cell;
use core::fmt;
use core::future::Future;
use core::marker::PhantomData;
use core::pin::Pin;
use core::task::{Context, Poll};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use dreamvm_core_actor::{
    AsyncFunOutcome, AsyncFutureHome, AsyncHandle, CallDeadline, CallWaitErr, CallWaitOutcome,
    CaughtBeamException, DetachedTerm, ExecutionHome, HomeTag, NativeEntryPayload, PendingRequest,
    PidSlotDirectory, ReentrantBifReserveErr, ReentrantReservationGuard, SentTo, SignalEnvelope,
    ThreadBridge, ThreadCtx, ThreadHomeHandle, ThreadOutboundEffect, ThreadPermit, ThreadStartGate,
    ThreadTierPool, duration_to_ms_ceil,
};
#[cfg(feature = "fiber")]
use dreamvm_core_actor::{BoundaryOutcome, FiberCoroutine, FiberCtx, FiberHome, FiberStep};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::{
    BifErr, BifRet, BifVal, CoreBifEnv, ExtensionError, PreparedReentrantBox, ReentrantBifSchedule,
    ReentrantStartErr, SandboxSurface,
};
use dreamvm_core_exec::CodeServerView;
use dreamvm_core_heap::binary::alloc_binary_raw;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::quota::IsolateQuotaAccount;
#[cfg(feature = "fiber")]
use dreamvm_core_heap::quota::QuotaCategory;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::erly_bridge::{erly_pid_to_local_raw_word, local_raw_word_to_erly_pid};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_BADARITH, ATOM_BADARITY, ATOM_BADKEY, ATOM_BADMAP, ATOM_ERROR, ATOM_EXIT,
    ATOM_OK, ATOM_THROW, ATOM_UNDEF, AtomTable, BrandWord, NodeIdentityTable, RawWord, SPACE_YOUNG,
    TAG_CONS, TAG_TUPLE,
};
#[cfg(feature = "fiber")]
use dreamvm_fiber::{
    Fiber as RawFiber, FiberApplyError, FiberBuild, FiberCallError, FiberDesire, FiberHostContext,
    FiberResume, FiberSendError, FiberStepOutcome, FiberTerminal, PinnedCoroutine,
};
use dreamvm_nif::core_codec::{
    BeamCohortEncode, BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, DecodeFailure,
    HeapMutSink, OwnedTerm, TurnByteScratch, TurnDecoder,
};
#[cfg(feature = "fiber")]
use dreamvm_nif::imports::FiberProcessImportHost;
use dreamvm_nif::imports::{
    AsyncProcessImportHost, BeamModuleImportDeclaration, BlockingProcessImportHost,
    ImportArgBuilder, ImportArgPack, ImportArgumentEncoder, ImportError, ImportReply,
    PrepareProcessImportHost, encode_arg_with_vm_tables,
};
use dreamvm_nif::typed_bif::{TypedBifOut, TypedBifRaiseError};
use dreamvm_nif::types::{BeamException, ExceptionClass, Request};
use dreamvm_resources::core_resource::{
    CorePid, CoreResourceOwner, CoreResourceOwnerRegistry, with_core_resource_owner,
};
use dreamvm_resources::{CaughtDispatch, ResourceOwner};
use erly_symbols::{Atom, Mfa, Pid};

use crate::core_host::gen_server::{LocalNode, decode_nif_on_owner_with_arcs, encode_nif_on_owner};
use crate::core_host::homes::{
    ActiveThreadHomeGuard, ProcessDest, ProcessDestRepr, RemoteDest, SendRoute, ThreadJoinEntry,
    ThreadJoinKind, detached_term_to_slab, import_pack_to_detached_terms, lookup_atom_existing,
    wire_pid_liveness,
};
#[cfg(feature = "fiber")]
use crate::core_host::homes::{
    exchange_pdict_slab, local_pid, materialize_apply_args, raw_word_to_slab_on_owner,
    slab_to_detached_term,
};
#[cfg(all(
    unix,
    any(feature = "dev-reload", feature = "dev-reload-leaf"),
    any(debug_assertions, feature = "force-dev-reload")
))]
use crate::dev_reload::reentrant_bridge::{
    DevLeafAsyncBridge, DevLeafAsyncStartArgs, DevLeafResumeVal, DevLeafThreadBridge,
    DevLeafThreadStartArgs, PendingLeafStep, dev_leaf_decode_detached, dev_leaf_decode_reply,
    dev_leaf_decode_reply_detailed, dev_leaf_dest_foreign_pid, dev_leaf_encode_call_fun_list,
    dev_leaf_encode_cohort_list, dev_leaf_encode_dest, dev_leaf_encode_import_pack_list,
    dev_leaf_encode_slice_list, dev_leaf_encode_value, dev_leaf_import_error, dev_leaf_intern_mfa,
    dev_leaf_raised, dev_leaf_send_sync, dev_leaf_wrap_import_reply, map_call_resume,
};
#[cfg(all(
    unix,
    feature = "fiber",
    any(feature = "dev-reload", feature = "dev-reload-leaf"),
    any(debug_assertions, feature = "force-dev-reload")
))]
use crate::dev_reload::reentrant_bridge::{DevLeafFiberBridge, DevLeafFiberStartArgs};
use crate::errors::{CallError, NodeDestError, SendError};
use crate::sdk::EvalError;

/// Safe macro-support helpers for same-pid reentrant `#[bif(typed)]` inside `dreamvm dev` leaves.
///
/// Populated only on Unix when `dev-reload` / `dev-reload-leaf` is enabled in debug or
/// `force-dev-reload` builds; zero raw-pointer entrypoints are exposed here.
#[doc(hidden)]
pub mod dev_leaf {
    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    pub use crate::dev_reload::reentrant_bridge::{
        DevLeafArgDecoder, DevLeafAsyncEntry, DevLeafAsyncFactory, DevLeafAsyncStartArgs,
        DevLeafBifMeta, DevLeafThreadEntry, DevLeafThreadFn, DevLeafThreadStartArgs,
        box_dev_leaf_async, box_dev_leaf_thread, dev_leaf_lower_outcome, make_async_reg,
        make_thread_reg,
    };
    #[cfg(all(
        unix,
        feature = "fiber",
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    pub use crate::dev_reload::reentrant_bridge::{
        DevLeafFiberEntry, DevLeafFiberFn, DevLeafFiberStartArgs, box_dev_leaf_fiber,
        make_fiber_reg,
    };
}

/// Maximum UTF-8 byte length kept in `{rust_panic, MsgBin}` emitted by a
/// reentrant `#[bif(typed)]` decode, poll, coroutine, or worker panic.
pub(crate) const MAX_REENTRANT_PANIC_MSG_BYTES: usize = 4096;

/// Default bounded OS-thread worker pool ceiling installed on [`crate::core_vm::VmIsolate`].
pub(crate) const DEFAULT_ISOLATE_MAX_REENTRANT_THREADS: usize = 8;

/// Invariant lifetime brand preventing a reentrant context from being unified
/// with `'static` or escaped out of its invocation scope.
type InvBrand<'inv> = PhantomData<fn(&'inv mut ()) -> &'inv mut ()>;

// ============================================================================
// Public Error Types: `BeamRaised` & `BifCallError`
// ============================================================================

/// Caught BEAM exception transported across a same-pid reentrant call boundary,
/// preserving the symbolic `X2` stacktrace verbatim for lossless rethrow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BeamRaised {
    /// Exception class (`error`, `exit`, or `throw`).
    pub class: ExceptionClass,
    /// Structured BEAM value raised as the exception reason.
    pub reason: OwnedTerm,
    /// Symbolic BEAM stacktrace (`[]` when empty), rethrown verbatim when propagated.
    pub stacktrace: OwnedTerm,
}

impl fmt::Display for BeamRaised {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}",
            self.class.as_str(),
            self.reason.display_limited(1024)
        )
    }
}

impl std::error::Error for BeamRaised {}

impl From<BeamException> for BeamRaised {
    fn from(exc: BeamException) -> Self {
        Self {
            class: exc.class,
            reason: exc.reason,
            stacktrace: exc.stacktrace,
        }
    }
}

impl From<BeamRaised> for BeamException {
    fn from(raised: BeamRaised) -> Self {
        Self {
            class: raised.class,
            reason: raised.reason,
            stacktrace: raised.stacktrace,
        }
    }
}

/// Error returned by [`BifAsyncCtx`], `BifFiberCtx`, and [`BifThreadCtx`] operations.
///
/// Propagating `Err(BifCallError::Raised(raised))` via `?` runs Rust RAII
/// destructors and re-raises `(class, reason, stacktrace)` verbatim into the
/// outer BEAM caller.
#[derive(Debug)]
pub enum BifCallError {
    /// Target BEAM code raised an uncaught `error`, `exit`, or `throw`.
    Raised(Box<BeamRaised>),
    /// Fast BIF error sentinel (`badarg`, `badarity`, `badmap`, `badkey`, `system_limit`, `badarith`).
    Bif(BifErr),
    /// Same-pid evaluation failure (`undef`, invalid name, arity mismatch, timeout, or codec).
    Eval(Box<EvalError>),
    /// OTP `$gen_call` failure (`timeout`, `calling_self`, `ServerDown`, codec, or destination).
    Call(Box<CallError>),
    /// Fire-and-forget process send failure (`NotRegistered`, codec, or destination).
    Send(Box<SendError>),
    /// Term decode failure without retained source term context.
    Decode(CoreDecodeError),
    /// Reply decode failure retaining the source [`OwnedTerm`] and field/index path.
    ResultDecode(Box<DecodeFailure>),
    /// The runtime returned an invalid reply envelope.
    InvalidReply,
    /// Runtime dispatch failed before invoking the target.
    Dispatch(String),
    /// Invocation was cancelled because the calling process exited, discarded its
    /// call stack via `erlang:hibernate/3`, or the VM stopped.
    Cancelled,
}

impl fmt::Display for BifCallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Raised(e) => write!(f, "BEAM raised {e}"),
            Self::Bif(e) => write!(f, "BIF error: {e:?}"),
            Self::Eval(e) => write!(f, "BEAM eval error: {e}"),
            Self::Call(e) => write!(f, "process call error: {e}"),
            Self::Send(e) => write!(f, "process send error: {e}"),
            Self::Decode(e) => write!(f, "term decode error: {e}"),
            Self::ResultDecode(e) => write!(f, "reply decode error: {e}"),
            Self::InvalidReply => f.write_str("invalid reply envelope"),
            Self::Dispatch(msg) => write!(f, "dispatch failed: {msg}"),
            Self::Cancelled => f.write_str("reentrant BIF invocation cancelled"),
        }
    }
}

impl std::error::Error for BifCallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Raised(e) => Some(e.as_ref()),
            Self::Eval(e) => Some(e.as_ref()),
            Self::Call(e) => Some(e.as_ref()),
            Self::Send(e) => Some(e.as_ref()),
            Self::Decode(e) => Some(e),
            Self::ResultDecode(e) => Some(e.as_ref()),
            Self::Bif(_) | Self::InvalidReply | Self::Dispatch(_) | Self::Cancelled => None,
        }
    }
}

const _: () = assert!(
    core::mem::size_of::<BifCallError>() <= 64,
    "BifCallError must stay compact (<= 64 B) and below clippy::result_large_err (128 B)"
);

impl From<BeamRaised> for BifCallError {
    fn from(raised: BeamRaised) -> Self {
        Self::Raised(Box::new(raised))
    }
}

impl From<BifErr> for BifCallError {
    fn from(err: BifErr) -> Self {
        Self::Bif(err)
    }
}

impl From<CoreEncodeError> for BifCallError {
    fn from(err: CoreEncodeError) -> Self {
        Self::Bif(err.into_bif_err())
    }
}

impl From<CoreDecodeError> for BifCallError {
    fn from(err: CoreDecodeError) -> Self {
        Self::Decode(err)
    }
}

impl From<DecodeFailure> for BifCallError {
    fn from(err: DecodeFailure) -> Self {
        Self::ResultDecode(Box::new(err))
    }
}

impl From<EvalError> for BifCallError {
    fn from(err: EvalError) -> Self {
        match err {
            EvalError::Raised {
                class,
                reason,
                stacktrace,
            } => Self::Raised(Box::new(BeamRaised {
                class,
                reason,
                stacktrace,
            })),
            EvalError::VmStopped => Self::Cancelled,
            other => Self::Eval(Box::new(other)),
        }
    }
}

impl From<CallError> for BifCallError {
    fn from(err: CallError) -> Self {
        match err {
            CallError::VmStopped => Self::Cancelled,
            other => Self::Call(Box::new(other)),
        }
    }
}

impl From<SendError> for BifCallError {
    fn from(err: SendError) -> Self {
        match err {
            SendError::VmStopped => Self::Cancelled,
            other => Self::Send(Box::new(other)),
        }
    }
}

impl From<ImportError> for BifCallError {
    fn from(err: ImportError) -> Self {
        match err {
            ImportError::Raised(exc) => Self::from(BeamRaised::from(exc)),
            ImportError::VmStopped => Self::Cancelled,
            ImportError::Undef {
                module,
                function,
                arity,
            } => Self::from(EvalError::Undef {
                module,
                function,
                arity,
                hint: None,
            }),
            ImportError::Timeout => Self::from(EvalError::Timeout),
            ImportError::Unavailable => Self::from(EvalError::Unavailable),
            ImportError::Encode(e) => Self::Bif(e.into_bif_err()),
            ImportError::Decode(e) => Self::Decode(e),
            ImportError::ResultDecode(f) => Self::ResultDecode(Box::new(f)),
            ImportError::Dispatch { source } => Self::Dispatch(source.to_string()),
            ImportError::WorkerUnavailable(s) => Self::from(EvalError::WorkerUnavailable(s)),
            ImportError::InvalidReply => Self::InvalidReply,
            ImportError::Domain(never) => match never {},
        }
    }
}

#[inline]
pub(crate) fn bif_err_reason_detached(atoms: &AtomTable, err: BifErr) -> DetachedTerm {
    match err {
        BifErr::BadMap | BifErr::BadKey => {
            let tag = if matches!(err, BifErr::BadMap) {
                ATOM_BADMAP
            } else {
                ATOM_BADKEY
            };
            let mut heap = RegionOwner::with_capacity(4, 0);
            heap.young[0] = RawWord::tuple_header(2);
            heap.young[1] = RawWord::atom(tag);
            heap.young[2] = RawWord::nil();
            heap.young_top = 3;
            let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 0);
            DetachedTerm::from_owner(&mut heap, tup)
        }
        BifErr::BadArg => DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
        BifErr::BadArity => DetachedTerm::immediate(RawWord::atom(ATOM_BADARITY)),
        BifErr::SystemLimit => DetachedTerm::immediate(RawWord::atom(atoms.intern("system_limit"))),
        BifErr::BadArith => DetachedTerm::immediate(RawWord::atom(ATOM_BADARITH)),
    }
}

#[inline]
pub(crate) fn try_reserve_encode_bytes(
    extra_bytes: usize,
) -> Result<Option<dreamvm_core_heap::quota::OwnedQuotaReservation>, CoreEncodeError> {
    if !dreamvm_core_heap::quota::has_active_isolate_quota() {
        return Ok(None);
    }
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        return Err(CoreEncodeError::SystemLimit);
    }
    if extra_bytes == 0 {
        return Ok(None);
    }
    match dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
        acct.try_reserve_total_bytes(extra_bytes)
    }) {
        Some(Some(res)) => Ok(Some(res)),
        Some(None) => Err(CoreEncodeError::SystemLimit),
        None => Ok(None),
    }
}

#[cfg(all(
    unix,
    any(feature = "dev-reload", feature = "dev-reload-leaf"),
    any(debug_assertions, feature = "force-dev-reload")
))]
#[inline]
pub(crate) fn try_reserve_binary_bytes(
    extra_bytes: usize,
) -> Result<Option<dreamvm_core_heap::quota::OwnedQuotaReservation>, CoreEncodeError> {
    if !dreamvm_core_heap::quota::has_active_isolate_quota() {
        return Ok(None);
    }
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        return Err(CoreEncodeError::SystemLimit);
    }
    if extra_bytes == 0 {
        return Ok(None);
    }
    match dreamvm_core_heap::quota::with_current_isolate_quota(|acct| {
        acct.try_reserve_binary_bytes(extra_bytes)
    }) {
        Some(Some(res)) => Ok(Some(res)),
        Some(None) => Err(CoreEncodeError::SystemLimit),
        None => Ok(None),
    }
}

#[inline]
pub(crate) fn with_host_quota<R>(
    quota: Option<&Arc<IsolateQuotaAccount>>,
    f: impl FnOnce() -> R,
) -> R {
    if quota.is_some() && !dreamvm_core_heap::quota::has_active_isolate_quota() {
        dreamvm_core_heap::quota::with_isolate_quota(quota, f)
    } else {
        f()
    }
}

#[inline]
pub(crate) fn exception_class_from_atom(atom_id: Option<u32>) -> ExceptionClass {
    match atom_id {
        Some(ATOM_EXIT) => ExceptionClass::Exit,
        Some(ATOM_THROW) => ExceptionClass::Throw,
        _ => ExceptionClass::Error,
    }
}

fn encode_value_detached<T: BeamEncode>(
    val: &T,
    atoms: &AtomTable,
    resources: &SharedColdResourceTable,
) -> Result<DetachedTerm, CoreEncodeError> {
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        return Err(CoreEncodeError::SystemLimit);
    }
    let mut temp = RegionOwner::with_capacity(16, 8);
    let from = temp.young_top;
    let mark = temp.young_mark();
    let nodes = atoms.node_table();
    let local = nodes.and_then(NodeIdentityTable::local);
    let mut err: Option<CoreEncodeError> = None;
    let out = temp.with_heap_mut(|h| {
        let mut sink = HeapMutSink::new(h, atoms).with_shared_cold_table(resources);
        if let Some(nt) = nodes {
            sink = sink.with_node_table(nt);
        }
        if let Some((ref name, creation)) = local {
            sink = sink.with_local_node(name.as_str(), creation);
        }
        match val.encode_beam(&mut sink) {
            Ok(w) => w,
            Err(e) => {
                err = Some(e);
                RawWord::nil()
            }
        }
    });
    if let Some(e) = err {
        temp.rewind_young(mark);
        return Err(e);
    }
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        temp.rewind_young(mark);
        return Err(CoreEncodeError::SystemLimit);
    }
    let Some((mut word, overflow)) = out else {
        temp.rewind_young(mark);
        return Err(CoreEncodeError::SystemLimit);
    };
    if let Some(ov) = overflow {
        let ov_bytes = ov
            .words
            .len()
            .saturating_mul(core::mem::size_of::<RawWord>());
        let _ov_res = try_reserve_encode_bytes(ov_bytes)?;
        temp.absorb_overflow(ov, from, core::slice::from_mut(&mut word));
    }
    let _slab_res = if temp.young_top > 4 {
        try_reserve_encode_bytes(
            temp.young_top
                .saturating_mul(core::mem::size_of::<RawWord>()),
        )?
    } else {
        None
    };
    Ok(DetachedTerm::from_owner(&mut temp, word))
}

fn encode_or_raise_bif_err<T: BeamEncode>(
    val: &T,
    atoms: &AtomTable,
    resources: &SharedColdResourceTable,
    error_info_module: Option<&'static str>,
) -> AsyncFunOutcome {
    match encode_value_detached(val, atoms, resources) {
        Ok(det) => AsyncFunOutcome::Returned(det),
        Err(err) => AsyncFunOutcome::Raised {
            class_atom: ATOM_ERROR,
            reason: bif_err_reason_detached(atoms, err.into_bif_err()),
            stacktrace: None,
            error_info_module,
        },
    }
}

impl BifCallError {
    /// Lowers this error into an OTP-faithful [`AsyncFunOutcome`] for resuming
    /// the parked BEAM caller.
    #[doc(hidden)]
    #[must_use]
    pub fn into_async_fun_outcome(
        self,
        atoms: &AtomTable,
        resources: &SharedColdResourceTable,
        error_info_module: Option<&'static str>,
    ) -> AsyncFunOutcome {
        match self {
            Self::Raised(raised) => {
                let class_atom = match raised.class {
                    ExceptionClass::Error => ATOM_ERROR,
                    ExceptionClass::Exit => ATOM_EXIT,
                    ExceptionClass::Throw => ATOM_THROW,
                };
                let reason = match encode_value_detached(&raised.reason, atoms, resources) {
                    Ok(det) => det,
                    Err(err) => {
                        return AsyncFunOutcome::Raised {
                            class_atom: ATOM_ERROR,
                            reason: bif_err_reason_detached(atoms, err.into_bif_err()),
                            stacktrace: None,
                            error_info_module: None,
                        };
                    }
                };
                let stacktrace = match encode_value_detached(&raised.stacktrace, atoms, resources) {
                    Ok(det) => det,
                    Err(err) => {
                        return AsyncFunOutcome::Raised {
                            class_atom: ATOM_ERROR,
                            reason: bif_err_reason_detached(atoms, err.into_bif_err()),
                            stacktrace: None,
                            error_info_module: None,
                        };
                    }
                };
                AsyncFunOutcome::Raised {
                    class_atom,
                    reason,
                    stacktrace: Some(stacktrace),
                    error_info_module: None,
                }
            }
            Self::Bif(bif_err) => AsyncFunOutcome::Raised {
                class_atom: ATOM_ERROR,
                reason: bif_err_reason_detached(atoms, bif_err),
                stacktrace: None,
                error_info_module,
            },
            Self::Call(call_err) => match *call_err {
                CallError::Timeout => AsyncFunOutcome::Raised {
                    class_atom: ATOM_EXIT,
                    reason: DetachedTerm::immediate(RawWord::atom(atoms.intern("timeout"))),
                    stacktrace: None,
                    error_info_module: None,
                },
                CallError::CallingSelf => AsyncFunOutcome::Raised {
                    class_atom: ATOM_EXIT,
                    reason: DetachedTerm::immediate(RawWord::atom(atoms.intern("calling_self"))),
                    stacktrace: None,
                    error_info_module: None,
                },
                CallError::ServerDown(reason) => {
                    match encode_value_detached(&reason, atoms, resources) {
                        Ok(det) => AsyncFunOutcome::Raised {
                            class_atom: ATOM_EXIT,
                            reason: det,
                            stacktrace: None,
                            error_info_module: None,
                        },
                        Err(err) => AsyncFunOutcome::Raised {
                            class_atom: ATOM_ERROR,
                            reason: bif_err_reason_detached(atoms, err.into_bif_err()),
                            stacktrace: None,
                            error_info_module: None,
                        },
                    }
                }
                CallError::Encode(err) => AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: bif_err_reason_detached(atoms, err.into_bif_err()),
                    stacktrace: None,
                    error_info_module,
                },
                CallError::VmStopped => AsyncFunOutcome::Raised {
                    class_atom: ATOM_EXIT,
                    reason: DetachedTerm::immediate(RawWord::atom(atoms.intern("cancelled"))),
                    stacktrace: None,
                    error_info_module: None,
                },
                _ => AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
                    stacktrace: None,
                    error_info_module,
                },
            },
            Self::Send(send_err) => match *send_err {
                SendError::Encode(err) => AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: bif_err_reason_detached(atoms, err.into_bif_err()),
                    stacktrace: None,
                    error_info_module,
                },
                SendError::NotRegistered { .. } => AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
                    stacktrace: None,
                    error_info_module,
                },
                SendError::VmStopped => AsyncFunOutcome::Raised {
                    class_atom: ATOM_EXIT,
                    reason: DetachedTerm::immediate(RawWord::atom(atoms.intern("cancelled"))),
                    stacktrace: None,
                    error_info_module: None,
                },
                _ => AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
                    stacktrace: None,
                    error_info_module,
                },
            },
            Self::Cancelled => AsyncFunOutcome::Raised {
                class_atom: ATOM_EXIT,
                reason: DetachedTerm::immediate(RawWord::atom(atoms.intern("cancelled"))),
                stacktrace: None,
                error_info_module: None,
            },
            Self::Eval(eval_err) => match *eval_err {
                EvalError::Timeout => AsyncFunOutcome::Raised {
                    class_atom: ATOM_EXIT,
                    reason: DetachedTerm::immediate(RawWord::atom(atoms.intern("timeout"))),
                    stacktrace: None,
                    error_info_module: None,
                },
                EvalError::Encode(err) => AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: bif_err_reason_detached(atoms, err.into_bif_err()),
                    stacktrace: None,
                    error_info_module,
                },
                EvalError::Undef { .. } => AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)),
                    stacktrace: None,
                    error_info_module,
                },
                EvalError::VmStopped => AsyncFunOutcome::Raised {
                    class_atom: ATOM_EXIT,
                    reason: DetachedTerm::immediate(RawWord::atom(atoms.intern("cancelled"))),
                    stacktrace: None,
                    error_info_module: None,
                },
                EvalError::Raised {
                    class,
                    reason,
                    stacktrace,
                } => Self::Raised(Box::new(BeamRaised {
                    class,
                    reason,
                    stacktrace,
                }))
                .into_async_fun_outcome(atoms, resources, error_info_module),
                _ => AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
                    stacktrace: None,
                    error_info_module,
                },
            },
            Self::Decode(_) | Self::ResultDecode(_) | Self::InvalidReply | Self::Dispatch(_) => {
                AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
                    stacktrace: None,
                    error_info_module,
                }
            }
        }
    }
}

// ============================================================================
// 3-Tier Autoref Return Lowering Reusing `TypedBifOut<R>`
// ============================================================================

/// Tier-0 autoref return lowering for `Result<T, BifCallError>`.
#[doc(hidden)]
pub trait ReentrantLowerCallError {
    /// Lowers a single-use `TypedBifOut<Result<T, BifCallError>>` into an [`AsyncFunOutcome`].
    fn lower_reentrant_bif_ret(
        &self,
        atoms: &AtomTable,
        resources: &SharedColdResourceTable,
        error_info_module: Option<&'static str>,
    ) -> AsyncFunOutcome;
}

impl<T: BeamEncode> ReentrantLowerCallError for &&TypedBifOut<Result<T, BifCallError>> {
    #[inline]
    fn lower_reentrant_bif_ret(
        &self,
        atoms: &AtomTable,
        resources: &SharedColdResourceTable,
        error_info_module: Option<&'static str>,
    ) -> AsyncFunOutcome {
        match (**self).take() {
            Ok(val) => encode_or_raise_bif_err(&val, atoms, resources, error_info_module),
            Err(err) => err.into_async_fun_outcome(atoms, resources, error_info_module),
        }
    }
}

/// Tier-1 autoref return lowering for `Result<T, E>` where `E: TypedBifRaiseError`.
#[doc(hidden)]
pub trait ReentrantLowerRaiseError {
    /// Lowers a single-use `TypedBifOut<Result<T, E>>` into an [`AsyncFunOutcome`].
    fn lower_reentrant_bif_ret(
        &self,
        atoms: &AtomTable,
        resources: &SharedColdResourceTable,
        error_info_module: Option<&'static str>,
    ) -> AsyncFunOutcome;
}

impl<T, E> ReentrantLowerRaiseError for &TypedBifOut<Result<T, E>>
where
    T: BeamEncode,
    E: TypedBifRaiseError,
{
    #[inline]
    fn lower_reentrant_bif_ret(
        &self,
        atoms: &AtomTable,
        resources: &SharedColdResourceTable,
        error_info_module: Option<&'static str>,
    ) -> AsyncFunOutcome {
        match (*self).take() {
            Ok(val) => encode_or_raise_bif_err(&val, atoms, resources, error_info_module),
            Err(err) => AsyncFunOutcome::Raised {
                class_atom: ATOM_ERROR,
                reason: bif_err_reason_detached(atoms, err.into_bif_err()),
                stacktrace: None,
                error_info_module,
            },
        }
    }
}

/// Tier-2 autoref return lowering for any `R: BeamEncode` (including `Result<T, DomainErr>`
/// encoded as `{ok, T} | {error, DomainErr}`).
///
/// `Result<T, E>` where `E: Encode` encodes as `{ok, T}` or `{error, E}`.
/// `Result<T, BifErr>` or `Result<T, BifCallError>` raises a BEAM exception instead.
/// Changing `.map_err(...)` between these changes the BEAM contract.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be returned from a reentrant `#[bif(typed)]` function",
    label = "this return type is not encodable as a BEAM term",
    note = "the return type must implement `Encode` (add `#[derive(Encode)]`)",
    note = "`Result<T, E: Encode>` returns `{{ok, T}} | {{error, E}}`; `Result<T, BifErr>` or `Result<T, BifCallError>` raises a BEAM exception. `.map_err(...)` changes which BEAM contract applies"
)]
#[doc(hidden)]
pub trait ReentrantLowerEncode {
    /// Lowers a single-use `TypedBifOut<R>` into an [`AsyncFunOutcome`].
    fn lower_reentrant_bif_ret(
        &self,
        atoms: &AtomTable,
        resources: &SharedColdResourceTable,
        error_info_module: Option<&'static str>,
    ) -> AsyncFunOutcome;
}

impl<R: BeamEncode> ReentrantLowerEncode for TypedBifOut<R> {
    #[inline]
    fn lower_reentrant_bif_ret(
        &self,
        atoms: &AtomTable,
        resources: &SharedColdResourceTable,
        error_info_module: Option<&'static str>,
    ) -> AsyncFunOutcome {
        let val = self.take();
        encode_or_raise_bif_err(&val, atoms, resources, error_info_module)
    }
}

// ============================================================================
// Panic Containment & Staged-Decode Helpers for `dreamvm-bif-macro`
// ============================================================================

pub(crate) fn truncate_utf8_bytes(msg: &str, max_bytes: usize) -> &str {
    if msg.len() <= max_bytes {
        return msg;
    }
    let mut end = max_bytes;
    while end > 0 && !msg.is_char_boundary(end) {
        end -= 1;
    }
    &msg[..end]
}

pub(crate) fn dispose_panic_payload(payload: Box<dyn core::any::Any + Send>) {
    let _caught = CaughtDispatch::new();
    let mut current = payload;
    for _ in 0..2 {
        match catch_unwind(AssertUnwindSafe(move || drop(current))) {
            Ok(()) => return,
            Err(next) => current = next,
        }
    }
    core::mem::forget(current);
}

pub(crate) fn extract_and_dispose_panic(payload: Box<dyn core::any::Any + Send>) -> String {
    let msg = {
        let raw = payload
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload");
        truncate_utf8_bytes(raw, MAX_REENTRANT_PANIC_MSG_BYTES).to_owned()
    };
    dispose_panic_payload(payload);
    msg
}

pub(crate) fn panic_message_to_outcome(msg: &str, atoms: &AtomTable) -> AsyncFunOutcome {
    let truncated = truncate_utf8_bytes(msg, MAX_REENTRANT_PANIC_MSG_BYTES);
    let bytes = truncated.as_bytes();
    let bin_words = 2 + bytes.len().div_ceil(8);
    let mut heap = RegionOwner::with_capacity(bin_words + 16, 8);
    let from = heap.young_top;
    let bin_w = match heap.with_heap_mut(|h| alloc_binary_raw(h, bytes)) {
        Some((mut word, overflow)) => {
            if let Some(ov) = overflow {
                heap.absorb_overflow(ov, from, core::slice::from_mut(&mut word));
            }
            word
        }
        None => RawWord::nil(),
    };
    heap.reserve_young(3);
    let idx = heap.young_top;
    heap.young[idx] = RawWord::tuple_header(2);
    heap.young[idx + 1] = RawWord::atom(atoms.intern("rust_panic"));
    heap.young[idx + 2] = bin_w;
    heap.young_top = idx + 3;
    let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
    AsyncFunOutcome::Raised {
        class_atom: ATOM_ERROR,
        reason: DetachedTerm::from_owner(&mut heap, tup),
        stacktrace: None,
        error_info_module: None,
    }
}

/// Fallback `CoreBifFn` placeholder attached to reentrant `CoreBifRegistration` entries.
///
/// Reentrant registrations are intercepted before lexical BIF dispatch; if a stale
/// non-reentrant probe ever calls this stub directly, it returns `BifErr::BadArg`.
#[doc(hidden)]
pub fn unreachable_reentrant_bif_stub<'ctx, 'call, 'vm>(
    _env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    _args: &[BifVal<'call>],
) -> BifRet<'call> {
    BifRet::err(BifErr::BadArg)
}

/// Decodes one `BifVal<'turn>` argument inside [`CaughtDispatch`] + `catch_unwind`,
/// disposing any caught panic payload safely inside nested `catch_unwind`.
///
/// # Errors
///
/// Returns [`ReentrantStartErr::Fast`] (`BifErr::BadArg`) on decode mismatch, or
/// [`ReentrantStartErr::Panicked`] with up to 4,096 UTF-8 bytes if `BeamDecode` panicked.
#[doc(hidden)]
pub fn decode_reentrant_arg_caught<'a, 'turn, T: BeamDecode<'a>>(
    dec: &TurnDecoder<'a, 'turn>,
    arg: BifVal<'turn>,
) -> Result<T, ReentrantStartErr> {
    let _caught = CaughtDispatch::new();
    match catch_unwind(AssertUnwindSafe(|| {
        T::decode_beam(dec, BrandWord::from_raw_unchecked_brand(arg.raw()))
    })) {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(_)) => Err(ReentrantStartErr::Fast(BifErr::BadArg)),
        Err(payload) => Err(ReentrantStartErr::Panicked(extract_and_dispose_panic(
            payload,
        ))),
    }
}

/// Drops an already-decoded argument slot inside [`CaughtDispatch`] + `catch_unwind`,
/// disposing any secondary panic payload safely inside nested `catch_unwind`.
#[doc(hidden)]
pub fn drop_reentrant_arg_caught<T>(slot: &mut Option<T>) {
    if let Some(val) = slot.take() {
        let _caught = CaughtDispatch::new();
        if let Err(payload) = catch_unwind(AssertUnwindSafe(move || drop(val))) {
            dispose_panic_payload(payload);
        }
    }
}

/// Converts a caught panic payload into `AsyncFunOutcome::Raised` carrying
/// `error:{rust_panic, MsgBin}` (`MsgBin` truncated on a UTF-8 char boundary to
/// at most 4,096 bytes) and disposes `payload` inside [`CaughtDispatch`] + nested
/// `catch_unwind`.
#[doc(hidden)]
#[must_use]
pub fn panic_payload_to_outcome(
    payload: Box<dyn core::any::Any + Send>,
    atoms: &AtomTable,
) -> AsyncFunOutcome {
    let msg = extract_and_dispose_panic(payload);
    panic_message_to_outcome(&msg, atoms)
}

// ============================================================================
// Macro Start Arguments & Type-Erased `PreparedReentrantTask`
// ============================================================================

/// Start arguments passed into a macro-generated async reentrant BIF future factory.
#[doc(hidden)]
pub struct AsyncBifStartArgs {
    handle: AsyncHandle,
    host: Arc<ReentrantBifHost>,
    owner: CoreResourceOwner,
    local_node: Atom,
}

impl AsyncBifStartArgs {
    /// Clones the VM atom table handle for lowering the return value after the context drops.
    #[must_use]
    pub fn atoms(&self) -> Arc<AtomTable> {
        Arc::clone(&self.host.atoms)
    }

    /// Clones the VM shared cold resource table for lowering the return value after the context drops.
    #[must_use]
    pub fn resources(&self) -> SharedColdResourceTable {
        (*self.host.resources).clone()
    }

    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    pub(crate) fn into_parts(self) -> (AsyncHandle, Arc<ReentrantBifHost>, CoreResourceOwner) {
        (self.handle, self.host, self.owner)
    }
}

/// Start arguments passed into a macro-generated fiber reentrant BIF coroutine body.
#[cfg(feature = "fiber")]
#[doc(hidden)]
pub struct FiberBifStartArgs<'y> {
    fiber: RawFiber<'y>,
    host: Arc<ReentrantBifHost>,
    owner: CoreResourceOwner,
    local_node: Atom,
}

#[cfg(feature = "fiber")]
impl FiberBifStartArgs<'_> {
    /// Clones the VM atom table handle for lowering the return value after the context drops.
    #[must_use]
    pub fn atoms(&self) -> Arc<AtomTable> {
        Arc::clone(&self.host.atoms)
    }

    /// Clones the VM shared cold resource table for lowering the return value after the context drops.
    #[must_use]
    pub fn resources(&self) -> SharedColdResourceTable {
        (*self.host.resources).clone()
    }
}

/// Start arguments passed into a macro-generated thread reentrant BIF worker body.
#[doc(hidden)]
pub struct ThreadBifStartArgs {
    raw_ctx: ThreadCtx,
    host: Arc<ReentrantBifHost>,
    owner: CoreResourceOwner,
    local_node: Atom,
}

impl ThreadBifStartArgs {
    /// Clones the VM atom table handle for lowering the return value after the context drops.
    #[must_use]
    pub fn atoms(&self) -> Arc<AtomTable> {
        Arc::clone(&self.host.atoms)
    }

    /// Clones the VM shared cold resource table for lowering the return value after the context drops.
    #[must_use]
    pub fn resources(&self) -> SharedColdResourceTable {
        (*self.host.resources).clone()
    }

    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    pub(crate) fn into_parts(self) -> (ThreadCtx, Arc<ReentrantBifHost>, CoreResourceOwner) {
        (self.raw_ctx, self.host, self.owner)
    }
}

type AsyncTaskFactory = Box<
    dyn FnOnce(AsyncBifStartArgs) -> Pin<Box<dyn Future<Output = AsyncFunOutcome> + Send>> + Send,
>;
#[cfg(feature = "fiber")]
type FiberTaskFn = Box<dyn for<'y> FnOnce(FiberBifStartArgs<'y>) -> AsyncFunOutcome + Send>;
#[cfg(all(
    unix,
    feature = "fiber",
    any(feature = "dev-reload", feature = "dev-reload-leaf"),
    any(debug_assertions, feature = "force-dev-reload")
))]
type FiberCoroFactory = Box<
    dyn FnOnce(
            Arc<ReentrantBifHost>,
            CoreResourceOwner,
            Arc<Mutex<Option<AsyncFunOutcome>>>,
            Option<FiberStackQuotaGuard>,
        ) -> Box<dyn FiberCoroutine>
        + Send,
>;
type ThreadTaskFn = Box<dyn FnOnce(ThreadBifStartArgs) -> AsyncFunOutcome + Send>;

/// Concrete type carried inside [`PreparedReentrantBox`] between one-shot argument
/// decoding and [`ReentrantBifHost::commit`].
#[doc(hidden)]
pub enum PreparedReentrantTask {
    /// Async future factory executed on `AsyncFutureHome`.
    Async(AsyncTaskFactory),
    /// Stackful coroutine body executed on `FiberHome`.
    #[cfg(feature = "fiber")]
    Fiber(FiberTaskFn),
    /// Pre-built `FiberCoroutine` driver (used by `dev_reload` leaf fibers to avoid double stacks).
    #[cfg(all(
        unix,
        feature = "fiber",
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    #[allow(private_interfaces)]
    FiberCoro(FiberCoroFactory),
    /// Blocking OS-thread worker body executed on `ThreadHomeHandle`.
    Thread(ThreadTaskFn),
}

/// Boxes a decoded async reentrant BIF factory into [`PreparedReentrantBox`].
#[doc(hidden)]
#[must_use]
pub fn box_async_task<F>(factory: F) -> PreparedReentrantBox
where
    F: FnOnce(AsyncBifStartArgs) -> Pin<Box<dyn Future<Output = AsyncFunOutcome> + Send>>
        + Send
        + 'static,
{
    Box::new(PreparedReentrantTask::Async(Box::new(factory)))
}

/// Boxes a decoded fiber reentrant BIF closure into [`PreparedReentrantBox`].
#[cfg(feature = "fiber")]
#[doc(hidden)]
#[must_use]
pub fn box_fiber_task<F>(body: F) -> PreparedReentrantBox
where
    F: for<'y> FnOnce(FiberBifStartArgs<'y>) -> AsyncFunOutcome + Send + 'static,
{
    Box::new(PreparedReentrantTask::Fiber(Box::new(body)))
}

#[cfg(all(
    unix,
    feature = "fiber",
    any(feature = "dev-reload", feature = "dev-reload-leaf"),
    any(debug_assertions, feature = "force-dev-reload")
))]
pub(crate) fn box_fiber_coro_task<F>(factory: F) -> PreparedReentrantBox
where
    F: FnOnce(
            Arc<ReentrantBifHost>,
            CoreResourceOwner,
            Arc<Mutex<Option<AsyncFunOutcome>>>,
            Option<FiberStackQuotaGuard>,
        ) -> Box<dyn FiberCoroutine>
        + Send
        + 'static,
{
    Box::new(PreparedReentrantTask::FiberCoro(Box::new(factory)))
}

/// Boxes a decoded OS-thread reentrant BIF closure into [`PreparedReentrantBox`].
#[doc(hidden)]
#[must_use]
pub fn box_thread_task<F>(body: F) -> PreparedReentrantBox
where
    F: FnOnce(ThreadBifStartArgs) -> AsyncFunOutcome + Send + 'static,
{
    Box::new(PreparedReentrantTask::Thread(Box::new(body)))
}

// ============================================================================
// Shared Host Authority: `ReentrantBifHost`
// ============================================================================

/// Shared reentrant-BIF admission and commit host embedded in both
/// `HostBeamSubsystems` (`CoreVm`) and `CoreVmSubsystems` (`VmIsolate`).
pub(crate) struct ReentrantBifHost {
    pub(crate) dir: Arc<PidSlotDirectory>,
    pub(crate) atoms: Arc<AtomTable>,
    pub(crate) resources: Arc<SharedColdResourceTable>,
    pub(crate) nodes: Arc<NodeIdentityTable>,
    code_server: CodeServerView,
    owners: Arc<CoreResourceOwnerRegistry>,
    thread_pool: Arc<ThreadTierPool>,
    thread_joins: Arc<Mutex<Vec<ThreadJoinEntry>>>,
    pub(crate) stopped: Arc<AtomicBool>,
    pub(crate) quota: Option<Arc<IsolateQuotaAccount>>,
    allow_thread_workers: AtomicBool,
    pinned_identity: Option<(Atom, Arc<AtomicU32>)>,
    vm_id: Option<u64>,
    #[cfg(feature = "tokio")]
    tokio: Option<tokio::runtime::Handle>,
}

#[cfg(feature = "fiber")]
pub(crate) struct FiberStackQuotaGuard {
    quota: Arc<IsolateQuotaAccount>,
    bytes: usize,
}

#[cfg(feature = "fiber")]
impl Drop for FiberStackQuotaGuard {
    fn drop(&mut self) {
        self.quota
            .release_persistent_bytes(QuotaCategory::Processes, self.bytes);
    }
}

enum ReentrantReservation {
    Async,
    #[cfg(feature = "fiber")]
    Fiber(Option<FiberStackQuotaGuard>),
    Thread(ThreadPermit),
}

struct ThreadQuotaGuard {
    active: bool,
}

impl ThreadQuotaGuard {
    fn install(quota: Option<Arc<IsolateQuotaAccount>>) -> Self {
        if let Some(q) = quota {
            dreamvm_core_heap::quota::install_thread_isolate_quota(Some(q));
            Self { active: true }
        } else {
            Self { active: false }
        }
    }
}

impl Drop for ThreadQuotaGuard {
    fn drop(&mut self) {
        if self.active {
            dreamvm_core_heap::quota::install_thread_isolate_quota(None);
        }
    }
}

/// Drops `permit` first (only after user code, encoding, and destructors complete),
/// then flips `done` to `true` and notifies any shutdown waiter.
struct WorkerExitGuard {
    permit: Option<ThreadPermit>,
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        drop(self.permit.take());
        let mut finished = self.done.0.lock().unwrap_or_else(PoisonError::into_inner);
        *finished = true;
        drop(finished);
        self.done.1.notify_all();
    }
}

/// Wrapper future entering the VM's optional Tokio runtime, allocation origin slot,
/// process `CoreResourceOwner`, and `CaughtDispatch` panic containment on every poll.
struct ReentrantAsyncFuture {
    #[cfg(feature = "tokio")]
    tokio: Option<tokio::runtime::Handle>,
    origin_slot: u16,
    owner: CoreResourceOwner,
    atoms: Arc<AtomTable>,
    outcome_slot: Arc<Mutex<Option<AsyncFunOutcome>>>,
    future: Option<Pin<Box<dyn Future<Output = AsyncFunOutcome> + Send>>>,
}

impl Future for ReentrantAsyncFuture {
    type Output = RawWord;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<RawWord> {
        let this = self.get_mut();
        let Some(fut) = this.future.as_mut() else {
            return Poll::Ready(RawWord::atom(ATOM_OK));
        };
        #[cfg(feature = "tokio")]
        let _tokio = this.tokio.as_ref().map(tokio::runtime::Handle::enter);
        let _acct = dreamvm_alloc::enter_origin_slot(this.origin_slot);
        let polled = {
            let _caught = CaughtDispatch::new();
            catch_unwind(AssertUnwindSafe(|| {
                with_core_resource_owner(this.owner.clone(), || fut.as_mut().poll(cx))
            }))
        };
        match polled {
            Ok(Poll::Pending) => Poll::Pending,
            Ok(Poll::Ready(outcome)) => {
                *this
                    .outcome_slot
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(outcome);
                if let Some(done_fut) = this.future.take() {
                    let _caught = CaughtDispatch::new();
                    if let Err(payload) = catch_unwind(AssertUnwindSafe(move || drop(done_fut))) {
                        dispose_panic_payload(payload);
                    }
                }
                Poll::Ready(RawWord::atom(ATOM_OK))
            }
            Err(payload) => {
                let outcome = panic_payload_to_outcome(payload, &this.atoms);
                *this
                    .outcome_slot
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(outcome);
                if let Some(dead_fut) = this.future.take() {
                    let _caught = CaughtDispatch::new();
                    if let Err(drop_payload) =
                        catch_unwind(AssertUnwindSafe(move || drop(dead_fut)))
                    {
                        dispose_panic_payload(drop_payload);
                    }
                }
                Poll::Ready(RawWord::atom(ATOM_OK))
            }
        }
    }
}

#[cfg(feature = "fiber")]
enum ReentrantFiberWait {
    Initial,
    Ready(FiberResume),
    Sleeping,
    WaitingCallOutcome,
    WaitingApplyBeam,
    Done,
}

/// Scheduler-pinned `FiberCoroutine` backing a `schedule = "fiber"` reentrant BIF.
///
/// Field declaration order guarantees `coro` unwinds and returns its `DefaultStack`
/// **before** `_quota_guard` refunds persistent stack bytes to `IsolateQuotaAccount`.
#[cfg(feature = "fiber")]
struct ReentrantFiberCoro {
    coro: PinnedCoroutine,
    _quota_guard: Option<FiberStackQuotaGuard>,
    host: Arc<ReentrantBifHost>,
    owner: CoreResourceOwner,
    outcome_slot: Arc<Mutex<Option<AsyncFunOutcome>>>,
    wait_state: ReentrantFiberWait,
}

#[cfg(feature = "fiber")]
impl FiberCoroutine for ReentrantFiberCoro {
    fn resume(&mut self, raw_ctx: &mut FiberCtx<'_>) -> FiberStep {
        let mut next_resume =
            match core::mem::replace(&mut self.wait_state, ReentrantFiberWait::Initial) {
                ReentrantFiberWait::Initial => FiberResume::Start,
                ReentrantFiberWait::Ready(res) => res,
                ReentrantFiberWait::Sleeping => FiberResume::Slept,
                ReentrantFiberWait::WaitingCallOutcome => match raw_ctx.call_outcome.take() {
                    Some(CallWaitOutcome::Reply(reply_det)) => FiberResume::CallResult(
                        detached_term_to_slab(&reply_det)
                            .map(Box::new)
                            .map_err(FiberCallError::from),
                    ),
                    Some(CallWaitOutcome::Down(reason_det)) => FiberResume::CallResult(Err(
                        FiberCallError::ServerDown(self.host.owned_term(&reason_det)),
                    )),
                    Some(CallWaitOutcome::Timeout) => {
                        FiberResume::CallResult(Err(FiberCallError::Timeout))
                    }
                    None => {
                        self.wait_state = ReentrantFiberWait::WaitingCallOutcome;
                        return FiberStep::WaitNative;
                    }
                },
                ReentrantFiberWait::WaitingApplyBeam => match raw_ctx.apply_outcome.take() {
                    Some(BoundaryOutcome::Returned(w)) => FiberResume::ApplyResult(
                        raw_word_to_slab_on_owner(raw_ctx.heap, w)
                            .map(Box::new)
                            .map_err(FiberApplyError::from),
                    ),
                    Some(BoundaryOutcome::Caught {
                        class,
                        reason,
                        stacktrace,
                    }) => {
                        let reason_det = DetachedTerm::from_owner(raw_ctx.heap, reason);
                        let trace_det = DetachedTerm::from_owner(raw_ctx.heap, stacktrace);
                        FiberResume::ApplyResult(Err(FiberApplyError::Caught {
                            class: exception_class_from_atom(class.as_atom()),
                            reason: self.host.owned_term(&reason_det),
                            stacktrace: self.host.owned_term(&trace_det),
                        }))
                    }
                    None => FiberResume::ApplyResult(Err(FiberApplyError::VmStopped)),
                },
                ReentrantFiberWait::Done => return FiberStep::Done(RawWord::atom(ATOM_OK)),
            };

        for _ in 0..64 {
            let stepped =
                with_core_resource_owner(self.owner.clone(), || self.coro.step(next_resume));
            match stepped {
                FiberStepOutcome::Completed(terminal) => {
                    self.wait_state = ReentrantFiberWait::Done;
                    let has_outcome = self
                        .outcome_slot
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .is_some();
                    if !has_outcome {
                        let fallback = match terminal {
                            FiberTerminal::Normal => AsyncFunOutcome::Returned(
                                DetachedTerm::immediate(RawWord::atom(ATOM_OK)),
                            ),
                            FiberTerminal::Stopped {
                                reason,
                                shutdown_detail,
                            } => AsyncFunOutcome::Raised {
                                class_atom: ATOM_EXIT,
                                reason: crate::core_host::homes::encode_exit_reason(
                                    &self.host.atoms,
                                    &reason,
                                    shutdown_detail.as_deref(),
                                ),
                                stacktrace: None,
                                error_info_module: None,
                            },
                            FiberTerminal::Panicked(msg) => {
                                panic_message_to_outcome(&msg, &self.host.atoms)
                            }
                        };
                        *self
                            .outcome_slot
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = Some(fallback);
                    }
                    return FiberStep::Done(RawWord::atom(ATOM_OK));
                }
                FiberStepOutcome::Yielded(desire_box) => match *desire_box {
                    FiberDesire::Sleep { delay_ms } => {
                        self.wait_state = ReentrantFiberWait::Sleeping;
                        return FiberStep::WaitSleep { delay_ms };
                    }
                    FiberDesire::Send { dest, payload } => {
                        let pd = ProcessDest::from(dest);
                        let res = match self.host.send_route(&pd) {
                            Ok(SendRoute::Dropped) => Ok(()),
                            Ok(SendRoute::Local(to)) => match slab_to_detached_term(&payload) {
                                Ok(det) => {
                                    if let Some(traced) = raw_ctx.traced_sends.as_deref_mut() {
                                        traced.push((to, det.clone()));
                                    }
                                    raw_ctx.outbound.push((local_pid(to), det));
                                    Ok(())
                                }
                                Err(err) => Err(FiberSendError::Encode(err.into())),
                            },
                            Ok(SendRoute::Remote(remote)) => {
                                match slab_to_detached_term(&payload) {
                                    Ok(det) => {
                                        self.host.send_remote(raw_ctx.self_pid, &remote, &det);
                                        Ok(())
                                    }
                                    Err(err) => Err(FiberSendError::Encode(err.into())),
                                }
                            }
                            Err(SendError::Destination(NodeDestError::ForeignProcessHandle {
                                pid,
                            })) => Err(FiberSendError::ForeignProcessHandle { pid }),
                            Err(SendError::Destination(NodeDestError::RemotePidUnsupported {
                                pid,
                            })) => Err(FiberSendError::RemoteUnsupported { pid }),
                            Err(SendError::VmStopped) => Err(FiberSendError::VmStopped),
                            Err(_) => Err(FiberSendError::NoProc),
                        };
                        next_resume = FiberResume::SendResult(res);
                    }
                    FiberDesire::Call {
                        dest,
                        req,
                        deadline,
                    } => {
                        let pd = ProcessDest::from(dest);
                        if let Err(NodeDestError::ForeignProcessHandle { pid }) =
                            self.host.check_dest_owner(&pd)
                        {
                            next_resume = FiberResume::CallResult(Err(
                                FiberCallError::ForeignProcessHandle { pid },
                            ));
                            continue;
                        }
                        let Some(target_raw) = self.host.resolve_dest(&pd) else {
                            next_resume = FiberResume::CallResult(Err(FiberCallError::ServerDown(
                                OwnedTerm::from_atom(Atom::known("noproc")),
                            )));
                            continue;
                        };
                        if target_raw == raw_ctx.self_pid {
                            next_resume = FiberResume::CallResult(Err(FiberCallError::CallingSelf));
                            continue;
                        }
                        let req_payload = match slab_to_detached_term(&req) {
                            Ok(payload) => payload,
                            Err(err) => {
                                next_resume = FiberResume::CallResult(Err(FiberCallError::Encode(
                                    err.into(),
                                )));
                                continue;
                            }
                        };
                        self.wait_state = ReentrantFiberWait::WaitingCallOutcome;
                        return FiberStep::StartCall {
                            target: target_raw,
                            req_payload,
                            deadline,
                        };
                    }
                    FiberDesire::ApplyBeam {
                        module,
                        function,
                        args,
                        catch_exceptions,
                    } => {
                        let Some(raw_args) = materialize_apply_args(raw_ctx.heap, &args) else {
                            next_resume = FiberResume::ApplyResult(Err(FiberApplyError::Encode(
                                CoreEncodeError::SystemLimit,
                            )));
                            continue;
                        };
                        self.wait_state = ReentrantFiberWait::WaitingApplyBeam;
                        return FiberStep::ApplyBeam {
                            mod_name: module,
                            fun_name: function,
                            args: raw_args,
                            catch_exceptions,
                        };
                    }
                    FiberDesire::PdictExact { key, value } => {
                        match exchange_pdict_slab(
                            raw_ctx.heap,
                            &self.host.atoms,
                            &key,
                            value.as_deref(),
                        ) {
                            Ok(prev) => next_resume = FiberResume::PdictValue(prev.map(Box::new)),
                            Err(_) => {
                                let reason = self.host.atoms.intern("system_limit");
                                *self
                                    .outcome_slot
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner) =
                                    Some(AsyncFunOutcome::Raised {
                                        class_atom: ATOM_ERROR,
                                        reason: DetachedTerm::immediate(RawWord::atom(reason)),
                                        stacktrace: None,
                                        error_info_module: None,
                                    });
                                self.wait_state = ReentrantFiberWait::Done;
                                return FiberStep::Done(RawWord::atom(ATOM_OK));
                            }
                        }
                    }
                    _ => {
                        *self
                            .outcome_slot
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) =
                            Some(panic_message_to_outcome(
                                "unsupported fiber desire inside reentrant BIF",
                                &self.host.atoms,
                            ));
                        self.wait_state = ReentrantFiberWait::Done;
                        return FiberStep::Done(RawWord::atom(ATOM_OK));
                    }
                },
            }
        }
        // Exhausted inline effect slice; preserve the computed resume payload
        // for the next turn before yielding back to the scheduler.
        self.wait_state = ReentrantFiberWait::Ready(next_resume);
        FiberStep::Yield
    }
}

impl ReentrantBifHost {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        dir: Arc<PidSlotDirectory>,
        atoms: Arc<AtomTable>,
        resources: Arc<SharedColdResourceTable>,
        nodes: Arc<NodeIdentityTable>,
        code_server: CodeServerView,
        owners: Arc<CoreResourceOwnerRegistry>,
        thread_pool: Arc<ThreadTierPool>,
        thread_joins: Arc<Mutex<Vec<ThreadJoinEntry>>>,
        stopped: Arc<AtomicBool>,
        quota: Option<Arc<IsolateQuotaAccount>>,
        allow_thread_workers: bool,
        pinned_identity: Option<(Atom, Arc<AtomicU32>)>,
        vm_id: Option<u64>,
        #[cfg(feature = "tokio")] tokio: Option<tokio::runtime::Handle>,
    ) -> Arc<Self> {
        // An isolate has no other native host to do this.
        wire_pid_liveness(&owners, &dir);
        Arc::new(Self {
            dir,
            atoms,
            resources,
            nodes,
            code_server,
            owners,
            thread_pool,
            thread_joins,
            stopped,
            quota,
            allow_thread_workers: AtomicBool::new(allow_thread_workers),
            pinned_identity,
            vm_id,
            #[cfg(feature = "tokio")]
            tokio,
        })
    }

    pub(crate) fn set_allow_thread_workers(&self, allow: bool) {
        self.allow_thread_workers.store(allow, Ordering::Release);
    }

    /// The deadline of a call made now with `timeout`, on this VM's clock.
    pub(crate) fn call_deadline(&self, timeout: Duration) -> CallDeadline {
        CallDeadline::for_clock(timeout, !self.dir.is_real_time_clock())
    }

    pub(crate) fn reserve(
        &self,
        _caller_pid: RawWord,
        schedule: ReentrantBifSchedule,
    ) -> Result<ReentrantReservationGuard, ReentrantBifReserveErr> {
        match schedule {
            ReentrantBifSchedule::Async => Ok(Box::new(ReentrantReservation::Async)),
            ReentrantBifSchedule::Fiber => {
                #[cfg(not(feature = "fiber"))]
                {
                    Err(ReentrantBifReserveErr::FeatureDisabled)
                }
                #[cfg(feature = "fiber")]
                {
                    let guard = if let Some(ref quota) = self.quota {
                        let bytes = dreamvm_fiber::coroutine::DEFAULT_STACK_BYTES;
                        if !quota.try_charge_persistent_bytes(QuotaCategory::Processes, bytes) {
                            return Err(ReentrantBifReserveErr::SystemLimit);
                        }
                        Some(FiberStackQuotaGuard {
                            quota: Arc::clone(quota),
                            bytes,
                        })
                    } else {
                        None
                    };
                    Ok(Box::new(ReentrantReservation::Fiber(guard)))
                }
            }
            ReentrantBifSchedule::Thread => {
                if !self.allow_thread_workers.load(Ordering::Acquire) {
                    return Err(ReentrantBifReserveErr::Unsupported);
                }
                if self.stopped.load(Ordering::Acquire) {
                    return Err(ReentrantBifReserveErr::SystemLimit);
                }
                let permit = self
                    .thread_pool
                    .try_acquire()
                    .ok_or(ReentrantBifReserveErr::SystemLimit)?;
                Ok(Box::new(ReentrantReservation::Thread(permit)))
            }
        }
    }

    pub(crate) fn commit(
        self: &Arc<Self>,
        caller_pid: RawWord,
        activation_id: u64,
        schedule: ReentrantBifSchedule,
        reservation: ReentrantReservationGuard,
        prepared: PreparedReentrantBox,
        _mfa: (u32, u32, u8),
    ) -> Result<NativeEntryPayload, ReentrantBifReserveErr> {
        let mut prepared_opt = Some(prepared);
        let Ok(res) = reservation.downcast::<ReentrantReservation>() else {
            drop_reentrant_arg_caught(&mut prepared_opt);
            return Err(ReentrantBifReserveErr::Unsupported);
        };
        let task = match prepared_opt
            .take()
            .expect("prepared present")
            .downcast::<PreparedReentrantTask>()
        {
            Ok(task) => task,
            Err(wrong) => {
                let mut wrong_opt = Some(wrong);
                drop_reentrant_arg_caught(&mut wrong_opt);
                return Err(ReentrantBifReserveErr::Unsupported);
            }
        };
        let cpid = CorePid::from_raw(caller_pid).unwrap_or_else(|| CorePid::new(0, 1));
        let owner = self.owners.owner_for(cpid);
        #[cfg_attr(not(feature = "fiber"), allow(unused_variables))]
        let (local_node, creation) = self.local_identity();
        let origin_slot = self
            .dir
            .slot_for_pid(caller_pid)
            .map_or(0, |s| s.native_origin_slot());
        let outcome_slot: Arc<Mutex<Option<AsyncFunOutcome>>> = Arc::new(Mutex::new(None));

        match (schedule, *res, *task) {
            (
                ReentrantBifSchedule::Async,
                ReentrantReservation::Async,
                PreparedReentrantTask::Async(factory),
            ) => {
                let host = Arc::clone(self);
                let slot_for_home = Arc::clone(&outcome_slot);
                let home = AsyncFutureHome::new_with_id_and_outcome(
                    activation_id,
                    caller_pid,
                    Arc::clone(&self.dir),
                    Arc::clone(&outcome_slot),
                    move |handle| {
                        let _init_acct = dreamvm_alloc::enter_origin_slot(origin_slot);
                        #[cfg(feature = "tokio")]
                        let tokio = host.tokio.clone();
                        let atoms = Arc::clone(&host.atoms);
                        let poll_owner = owner.clone();
                        let start_args = AsyncBifStartArgs {
                            handle,
                            host,
                            owner,
                            local_node,
                        };
                        let built = {
                            let _caught = CaughtDispatch::new();
                            catch_unwind(AssertUnwindSafe(move || factory(start_args)))
                        };
                        let future = match built {
                            Ok(fut) => Some(fut),
                            Err(payload) => {
                                let out = panic_payload_to_outcome(payload, &atoms);
                                *slot_for_home.lock().unwrap_or_else(PoisonError::into_inner) =
                                    Some(out);
                                None
                            }
                        };
                        ReentrantAsyncFuture {
                            #[cfg(feature = "tokio")]
                            tokio,
                            origin_slot,
                            owner: poll_owner,
                            atoms,
                            outcome_slot: slot_for_home,
                            future,
                        }
                    },
                );
                Ok(NativeEntryPayload::ReadyHome {
                    home_tag: HomeTag::RustAsync,
                    home: ExecutionHome::RustFuture(Box::new(home)),
                    outcome_slot: Some(outcome_slot),
                })
            }
            #[cfg(feature = "fiber")]
            (
                ReentrantBifSchedule::Fiber,
                ReentrantReservation::Fiber(quota_guard),
                PreparedReentrantTask::Fiber(body),
            ) => {
                let host_for_body = Arc::clone(self);
                let owner_for_body = owner.clone();
                let slot_for_body = Arc::clone(&outcome_slot);
                let node_for_body = local_node.clone();
                let build = FiberBuild {
                    label: format!("dream-rbif-{activation_id}"),
                    stack_bytes: dreamvm_fiber::coroutine::DEFAULT_STACK_BYTES,
                };
                let coro_res = {
                    let _caught = CaughtDispatch::new();
                    catch_unwind(AssertUnwindSafe(move || {
                        PinnedCoroutine::from_owned_body(build, move |raw_fiber| {
                            let atoms = Arc::clone(&host_for_body.atoms);
                            let start_args = FiberBifStartArgs {
                                fiber: raw_fiber,
                                host: host_for_body,
                                owner: owner_for_body,
                                local_node: node_for_body,
                            };
                            // `PinnedCoroutine::step` already installs `CaughtDispatch` around
                            // each resume; do not hold a `CaughtDispatch` guard across yields.
                            let ran = catch_unwind(AssertUnwindSafe(move || body(start_args)));
                            let outcome = match ran {
                                Ok(out) => out,
                                Err(payload) => {
                                    // Preserve `dreamvm_fiber`'s private teardown cancellation
                                    // unwind whenever `PinnedCoroutine::retire_on_pinned_thread`
                                    // clears the active channel (`!is_installed()`).
                                    if !dreamvm_fiber::channel::is_installed() {
                                        std::panic::resume_unwind(payload);
                                    }
                                    panic_payload_to_outcome(payload, &atoms)
                                }
                            };
                            *slot_for_body.lock().unwrap_or_else(PoisonError::into_inner) =
                                Some(outcome);
                            Ok(())
                        })
                    }))
                };
                let coro = match coro_res {
                    Ok(Ok(coro)) => coro,
                    Ok(Err(_)) => return Err(ReentrantBifReserveErr::SystemLimit),
                    Err(payload) => {
                        dispose_panic_payload(payload);
                        return Err(ReentrantBifReserveErr::SystemLimit);
                    }
                };

                let creation_cell = self
                    .pinned_identity
                    .as_ref()
                    .map(|(_, c)| Arc::clone(c))
                    .unwrap_or_else(|| Arc::new(AtomicU32::new(creation)));
                coro.set_host_context(FiberHostContext {
                    raw_pid: caller_pid,
                    resource_owner: owner.clone(),
                    atoms: Arc::clone(&self.atoms),
                    resources: Arc::clone(&self.resources),
                    nodes: Arc::clone(&self.nodes),
                    local_node,
                    creation: creation_cell,
                    beam_enabled: true,
                    timers: None,
                    signals: None,
                });
                let driver = ReentrantFiberCoro {
                    coro,
                    _quota_guard: quota_guard,
                    host: Arc::clone(self),
                    owner,
                    outcome_slot: Arc::clone(&outcome_slot),
                    wait_state: ReentrantFiberWait::Initial,
                };
                let home = FiberHome::new_with_id(
                    activation_id,
                    Box::new(driver),
                    Some(Arc::clone(&outcome_slot)),
                );
                Ok(NativeEntryPayload::ReadyHome {
                    home_tag: HomeTag::RustFiber,
                    home: ExecutionHome::RustFiber(Box::new(home)),
                    outcome_slot: Some(outcome_slot),
                })
            }
            #[cfg(all(
                unix,
                feature = "fiber",
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            (
                ReentrantBifSchedule::Fiber,
                ReentrantReservation::Fiber(quota_guard),
                PreparedReentrantTask::FiberCoro(make_coro),
            ) => {
                let driver = make_coro(
                    Arc::clone(self),
                    owner,
                    Arc::clone(&outcome_slot),
                    quota_guard,
                );
                let home =
                    FiberHome::new_with_id(activation_id, driver, Some(Arc::clone(&outcome_slot)));
                Ok(NativeEntryPayload::ReadyHome {
                    home_tag: HomeTag::RustFiber,
                    home: ExecutionHome::RustFiber(Box::new(home)),
                    outcome_slot: Some(outcome_slot),
                })
            }
            #[cfg(not(feature = "fiber"))]
            (ReentrantBifSchedule::Fiber, _, task) => {
                let mut task_opt = Some(task);
                drop_reentrant_arg_caught(&mut task_opt);
                Err(ReentrantBifReserveErr::FeatureDisabled)
            }
            (
                ReentrantBifSchedule::Thread,
                ReentrantReservation::Thread(permit),
                PreparedReentrantTask::Thread(body),
            ) => {
                let mut body_opt = Some(body);
                if !self.allow_thread_workers.load(Ordering::Acquire) {
                    drop_reentrant_arg_caught(&mut body_opt);
                    return Err(ReentrantBifReserveErr::Unsupported);
                }
                if self.stopped.load(Ordering::Acquire) {
                    drop_reentrant_arg_caught(&mut body_opt);
                    return Err(ReentrantBifReserveErr::SystemLimit);
                }
                let start_gate = ThreadStartGate::new();
                let worker_gate = start_gate.clone();
                let done = Arc::new((Mutex::new(false), Condvar::new()));
                let worker_done = Arc::clone(&done);
                let bridge = Arc::new(ThreadBridge::new_with_id(activation_id));
                let worker_bridge = Arc::clone(&bridge);
                let worker_host = Arc::clone(self);
                let wake_dir = Arc::clone(&self.dir);
                let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                    let _ = wake_dir
                        .send_signal(caller_pid, SignalEnvelope::WakeActivation { activation_id });
                });

                let spawn_res = {
                    let _caught = CaughtDispatch::new();
                    catch_unwind(AssertUnwindSafe(move || {
                        std::thread::Builder::new()
                            .name(format!("dream-rbif-{activation_id}"))
                            .spawn(move || {
                                // Drop order is LIFO: `body` / `tctx` / `outcome` drop while
                                // `_quota_guard` and `_acct` are still active; `_exit_guard`
                                // drops LAST, releasing `permit` before setting `done = true`
                                // and waking shutdown joiners.
                                let _exit_guard = WorkerExitGuard {
                                    permit: Some(permit),
                                    done: worker_done,
                                };
                                let _quota_guard =
                                    ThreadQuotaGuard::install(worker_host.quota.clone());
                                let _thread_home_guard =
                                    worker_host.vm_id.map(ActiveThreadHomeGuard::enter);
                                dreamvm_alloc::use_thread_caches();
                                #[cfg(feature = "tokio")]
                                let worker_tokio = worker_host.tokio.clone();
                                #[cfg(feature = "tokio")]
                                let _tokio =
                                    worker_tokio.as_ref().map(tokio::runtime::Handle::enter);
                                let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);

                                if !worker_gate.wait_to_start()
                                    || worker_bridge.is_actor_terminated()
                                {
                                    drop_reentrant_arg_caught(&mut body_opt);
                                    return;
                                }
                                if worker_host.stopped.load(Ordering::Acquire) {
                                    drop_reentrant_arg_caught(&mut body_opt);
                                    let outcome = BifCallError::Cancelled.into_async_fun_outcome(
                                        &worker_host.atoms,
                                        &worker_host.resources,
                                        None,
                                    );
                                    worker_bridge.push_from_thread(
                                        ThreadOutboundEffect::FinishedOutcome(outcome),
                                    );
                                    worker_bridge
                                        .drain_idle_completed
                                        .store(true, Ordering::Release);
                                    let _ = worker_host.dir.send_signal(
                                        caller_pid,
                                        SignalEnvelope::WakeActivation { activation_id },
                                    );
                                    return;
                                }
                                let body_fn = body_opt.take().expect("body present before run");
                                let raw_ctx =
                                    ThreadCtx::new(caller_pid, Arc::clone(&worker_bridge), wake);
                                let atoms = Arc::clone(&worker_host.atoms);
                                let wake_dir = Arc::clone(&worker_host.dir);
                                let run_owner = owner.clone();
                                let start_args = ThreadBifStartArgs {
                                    raw_ctx,
                                    host: worker_host,
                                    owner,
                                    local_node,
                                };
                                let ran = {
                                    let _caught = CaughtDispatch::new();
                                    catch_unwind(AssertUnwindSafe(move || {
                                        with_core_resource_owner(run_owner, move || {
                                            body_fn(start_args)
                                        })
                                    }))
                                };
                                let outcome = match ran {
                                    Ok(out) => out,
                                    Err(payload) => panic_payload_to_outcome(payload, &atoms),
                                };
                                worker_bridge.push_from_thread(
                                    ThreadOutboundEffect::FinishedOutcome(outcome),
                                );
                                worker_bridge
                                    .drain_idle_completed
                                    .store(true, Ordering::Release);
                                let _ = wake_dir.send_signal(
                                    caller_pid,
                                    SignalEnvelope::WakeActivation { activation_id },
                                );
                            })
                    }))
                };
                let handle = match spawn_res {
                    Ok(Ok(handle)) => handle,
                    Ok(Err(_)) => return Err(ReentrantBifReserveErr::SystemLimit),
                    Err(payload) => {
                        dispose_panic_payload(payload);
                        return Err(ReentrantBifReserveErr::SystemLimit);
                    }
                };

                let entry = ThreadJoinEntry {
                    handle,
                    kind: ThreadJoinKind::ReentrantBif(done),
                };
                if !push_and_reap_thread_join_if_open(&self.thread_joins, &self.stopped, entry) {
                    start_gate.abort();
                    bridge.notify_actor_terminated();
                    return Err(ReentrantBifReserveErr::SystemLimit);
                }

                let th = ThreadHomeHandle {
                    bridge,
                    outcome_slot: Some(Arc::clone(&outcome_slot)),
                    start_gate: Some(start_gate),
                };
                Ok(NativeEntryPayload::ReadyHome {
                    home_tag: HomeTag::RustThread,
                    home: ExecutionHome::RustThread(Box::new(th)),
                    outcome_slot: Some(outcome_slot),
                })
            }
            (_, _, task) => {
                let mut task_opt = Some(task);
                drop_reentrant_arg_caught(&mut task_opt);
                Err(ReentrantBifReserveErr::Unsupported)
            }
        }
    }

    pub(crate) fn local_identity(&self) -> (Atom, u32) {
        if let Some((ref atom, ref cell)) = self.pinned_identity {
            let cs_id = self.code_server.current().local_vm_identity();
            if cs_id.node_name != "nonode@nohost"
                && cs_id.node_name != atom.as_str()
                && let Ok(updated) = Atom::from_utf8(cs_id.node_name.as_bytes())
            {
                return (updated, cs_id.creation);
            }
            return (atom.clone(), cell.load(Ordering::Acquire));
        }
        let cs_id = self.code_server.current().local_vm_identity();
        let atom = Atom::from_utf8(cs_id.node_name.as_bytes())
            .unwrap_or_else(|_| Atom::known("nonode@nohost"));
        (atom, cs_id.creation)
    }

    fn creation(&self) -> u32 {
        self.local_identity().1
    }

    fn raw_to_erly_pid(&self, raw: RawWord) -> Pid {
        let (local_node, creation) = self.local_identity();
        local_raw_word_to_erly_pid(raw, &local_node, creation)
            .unwrap_or_else(|_| Pid::new(local_node, 0, 0, creation))
    }

    fn encode_on<T: BeamEncode>(
        &self,
        val: &T,
        owner: &mut RegionOwner,
    ) -> Result<RawWord, CoreEncodeError> {
        let (local_node, creation) = self.local_identity();
        encode_nif_on_owner(
            val,
            owner,
            &self.atoms,
            Some(&self.resources),
            Some(LocalNode {
                nodes: &self.nodes,
                name: &local_node,
                creation,
            }),
        )
    }

    fn encode_detached<T: BeamEncode>(&self, val: &T) -> Result<DetachedTerm, CoreEncodeError> {
        with_host_quota(self.quota.as_ref(), || {
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                return Err(CoreEncodeError::SystemLimit);
            }
            let mut temp = RegionOwner::with_capacity(16, 8);
            let root = self.encode_on(val, &mut temp)?;
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                return Err(CoreEncodeError::SystemLimit);
            }
            let _slab_res = if temp.young_top > 4 {
                try_reserve_encode_bytes(
                    temp.young_top
                        .saturating_mul(core::mem::size_of::<RawWord>()),
                )?
            } else {
                None
            };
            Ok(DetachedTerm::from_owner(&mut temp, root))
        })
    }

    fn decode_detached<T>(&self, det: &DetachedTerm) -> Result<T, CoreDecodeError>
    where
        T: for<'de> BeamDecode<'de>,
    {
        let (local_node, creation) = self.local_identity();
        let mut temp = RegionOwner::with_capacity(16, 8);
        let root = det.materialize_into(&mut temp);
        decode_nif_on_owner_with_arcs(
            &temp,
            root,
            &self.atoms,
            Some(&self.resources),
            Some(LocalNode {
                nodes: &self.nodes,
                name: &local_node,
                creation,
            }),
            Some((&self.atoms, Some(&self.resources), Some(&self.nodes))),
        )
    }

    fn owned_term(&self, det: &DetachedTerm) -> OwnedTerm {
        let (local_node, creation) = self.local_identity();
        detached_term_to_slab(det).map_or_else(
            |_| OwnedTerm::from_atom(Atom::known("system_limit")),
            |slab| {
                OwnedTerm::from_vm_slab(
                    slab,
                    Arc::clone(&self.atoms),
                    Some(Arc::clone(&self.resources)),
                    Some(Arc::clone(&self.nodes)),
                    local_node,
                    creation,
                )
            },
        )
    }

    #[cfg(feature = "fiber")]
    fn owned_term_from_slab(&self, slab: DetachedTermSlab) -> OwnedTerm {
        let (local_node, creation) = self.local_identity();
        OwnedTerm::from_vm_slab(
            slab,
            Arc::clone(&self.atoms),
            Some(Arc::clone(&self.resources)),
            Some(Arc::clone(&self.nodes)),
            local_node,
            creation,
        )
    }

    fn decode_reply<Resp>(&self, det: &DetachedTerm) -> Result<Resp, BifCallError>
    where
        Resp: for<'de> BeamDecode<'de>,
    {
        self.decode_detached(det).map_err(|error| {
            BifCallError::from(EvalError::Decode {
                source: self.owned_term(det),
                error,
            })
        })
    }

    fn decode_reply_detailed<Resp>(&self, det: &DetachedTerm) -> Result<Resp, BifCallError>
    where
        Resp: for<'de> BeamDecode<'de>,
    {
        let (local_node, creation) = self.local_identity();
        let mut temp = RegionOwner::with_capacity(16, 8);
        let root = det.materialize_into(&mut temp);
        let outcome = temp.with_turn_read(root, |read, bw| {
            let scratch = TurnByteScratch::new();
            let dec = TurnDecoder::new(read, &self.atoms, &scratch)
                .with_shared_cold_table(&self.resources)
                .with_local_node(&local_node, creation)
                .with_node_table(&self.nodes)
                .with_vm_arcs(&self.atoms, Some(&self.resources), Some(&self.nodes));
            match Resp::decode_beam(&dec, bw) {
                Ok(val) => Ok(val),
                Err(error) => {
                    let (path, observed) = dec.take_err_summary(bw, &error);
                    Err((path, observed, error))
                }
            }
        });
        match outcome {
            Some(Ok(val)) => Ok(val),
            Some(Err((path, observed, error))) => Err(BifCallError::from(DecodeFailure {
                raw_term: self.owned_term(det),
                path,
                observed,
                error,
            })),
            None => Err(BifCallError::from(DecodeFailure {
                raw_term: self.owned_term(det),
                path: String::new(),
                observed: "invalid pointer".to_owned(),
                error: CoreDecodeError::WrongType {
                    expected: "valid turn term",
                    actual: "invalid pointer",
                },
            })),
        }
    }

    #[cfg(feature = "fiber")]
    fn decode_slab<Resp>(&self, slab: &DetachedTermSlab) -> Result<Resp, CoreDecodeError>
    where
        Resp: for<'de> BeamDecode<'de>,
    {
        let (local_node, creation) = self.local_identity();
        let scratch = TurnByteScratch::new();
        slab.with_turn_read(&[], |read, root| {
            let dec = TurnDecoder::new(read, &self.atoms, &scratch)
                .with_shared_cold_table(&self.resources)
                .with_local_node(&local_node, creation)
                .with_node_table(&self.nodes)
                .with_vm_arcs(&self.atoms, Some(&self.resources), Some(&self.nodes));
            Resp::decode_beam(&dec, root)
        })
    }

    #[cfg(feature = "fiber")]
    fn decode_slab_detailed<Resp>(&self, slab: DetachedTermSlab) -> Result<Resp, BifCallError>
    where
        Resp: for<'de> BeamDecode<'de>,
    {
        let (local_node, creation) = self.local_identity();
        let outcome = {
            let scratch = TurnByteScratch::new();
            slab.with_turn_read(&[], |read, root| {
                let dec = TurnDecoder::new(read, &self.atoms, &scratch)
                    .with_shared_cold_table(&self.resources)
                    .with_local_node(&local_node, creation)
                    .with_node_table(&self.nodes)
                    .with_vm_arcs(&self.atoms, Some(&self.resources), Some(&self.nodes));
                match Resp::decode_beam(&dec, root) {
                    Ok(val) => Ok(val),
                    Err(error) => {
                        let (path, observed) = dec.take_err_summary(root, &error);
                        Err((path, observed, error))
                    }
                }
            })
        };
        match outcome {
            Ok(val) => Ok(val),
            Err((path, observed, error)) => Err(BifCallError::from(DecodeFailure {
                raw_term: self.owned_term_from_slab(slab),
                path,
                observed,
                error,
            })),
        }
    }

    fn encode_slice_detached<A: BeamEncode>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<(String, String, Vec<DetachedTerm>), BifCallError> {
        validate_mfa_names(module, function)?;
        let mut det_args = Vec::with_capacity(args.len());
        for arg in args {
            det_args.push(
                self.encode_detached(arg)
                    .map_err(|e| BifCallError::from(EvalError::Encode(e)))?,
            );
        }
        Ok((module.to_owned(), function.to_owned(), det_args))
    }

    fn encode_cohort_detached<Args: BeamCohortEncode>(
        &self,
        cohort: &Args,
    ) -> Result<Vec<DetachedTerm>, CoreEncodeError> {
        if Args::ARITY == 0 {
            return Ok(Vec::new());
        }
        with_host_quota(self.quota.as_ref(), || {
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                return Err(CoreEncodeError::SystemLimit);
            }
            let (local_node, creation) = self.local_identity();
            let mut owner = RegionOwner::with_capacity(32 + Args::ARITY * 4, 8);
            let mut roots = [RawWord::NIL; dreamvm_nif::core_codec::MAX_BEAM_COHORT_ARITY];
            let len = dreamvm_nif::core_codec::encode_cohort_onto_owner(
                cohort,
                &mut owner,
                &self.atoms,
                Some(&self.resources),
                Some(&self.nodes),
                local_node.as_str(),
                creation,
                &mut roots,
            )?;
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                return Err(CoreEncodeError::SystemLimit);
            }
            let _slab_res = if owner.young_top > 4 {
                try_reserve_encode_bytes(
                    owner
                        .young_top
                        .saturating_mul(core::mem::size_of::<RawWord>()),
                )?
            } else {
                None
            };
            let mut out = Vec::with_capacity(len);
            for &w in &roots[..len] {
                out.push(DetachedTerm::from_owner(&mut owner, w));
            }
            Ok(out)
        })
    }

    fn encode_cohort_list_detached<Args: BeamCohortEncode>(
        &self,
        args: &Args,
    ) -> Result<DetachedTerm, CoreEncodeError> {
        if Args::ARITY == 0 {
            return Ok(DetachedTerm::immediate(RawWord::nil()));
        }
        with_host_quota(self.quota.as_ref(), || {
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                return Err(CoreEncodeError::SystemLimit);
            }
            let (local_node, creation) = self.local_identity();
            let mut owner = RegionOwner::with_capacity(32 + Args::ARITY * 6, 8);
            let mut roots = [RawWord::NIL; dreamvm_nif::core_codec::MAX_BEAM_COHORT_ARITY];
            let len = dreamvm_nif::core_codec::encode_cohort_onto_owner(
                args,
                &mut owner,
                &self.atoms,
                Some(&self.resources),
                Some(&self.nodes),
                local_node.as_str(),
                creation,
                &mut roots,
            )?;
            if dreamvm_core_heap::quota::is_current_isolate_terminated() {
                return Err(CoreEncodeError::SystemLimit);
            }
            owner.reserve_young(len * 2);
            let mut list_w = RawWord::nil();
            for &w in roots[..len].iter().rev() {
                let idx = owner.young_top;
                owner.young[idx] = w;
                owner.young[idx + 1] = list_w;
                owner.young_top = idx + 2;
                list_w = RawWord::direct(TAG_CONS, SPACE_YOUNG, idx);
            }
            let _slab_res = if owner.young_top > 4 {
                try_reserve_encode_bytes(
                    owner
                        .young_top
                        .saturating_mul(core::mem::size_of::<RawWord>()),
                )?
            } else {
                None
            };
            Ok(DetachedTerm::from_owner(&mut owner, list_w))
        })
    }

    fn encode_call_fun_args<F: BeamEncode, Args: BeamCohortEncode>(
        &self,
        fun: &F,
        args: &Args,
    ) -> Result<Vec<DetachedTerm>, BifCallError> {
        let fun_det = self
            .encode_detached(fun)
            .map_err(|e| BifCallError::from(EvalError::Encode(e)))?;
        let list_det = self
            .encode_cohort_list_detached(args)
            .map_err(|e| BifCallError::from(EvalError::Encode(e)))?;
        Ok(vec![fun_det, list_det])
    }

    fn raised_from_caught(&self, caught: &CaughtBeamException) -> BeamRaised {
        BeamRaised {
            class: exception_class_from_atom(caught.class.as_atom()),
            reason: self.owned_term(&caught.reason),
            stacktrace: self.owned_term(&caught.stacktrace),
        }
    }

    pub(crate) fn check_send_surface(&self) -> Result<(), BifCallError> {
        if self.code_server.current().sandbox_surface().allows_send() {
            Ok(())
        } else {
            Err(BifCallError::from(EvalError::Undef {
                module: "erlang".to_owned(),
                function: "send".to_owned(),
                arity: 2,
                hint: None,
            }))
        }
    }

    pub(crate) fn check_pdict_surface(
        &self,
        function: &'static str,
        arity: u32,
    ) -> Result<(), BifCallError> {
        if self.code_server.current().sandbox_surface() >= SandboxSurface::SupervisedActors {
            Ok(())
        } else {
            Err(BifCallError::from(EvalError::Undef {
                module: "erlang".to_owned(),
                function: function.to_owned(),
                arity,
                hint: None,
            }))
        }
    }

    pub(crate) fn check_dest_owner(&self, dst: &ProcessDest) -> Result<(), NodeDestError> {
        match &dst.0 {
            ProcessDestRepr::Handle(handle) if !Arc::ptr_eq(&self.dir, &handle.node.inner.dir) => {
                Err(NodeDestError::ForeignProcessHandle { pid: handle.pid() })
            }
            ProcessDestRepr::VmPid { vm_id, pid, .. } if self.vm_id != Some(*vm_id) => {
                Err(NodeDestError::ForeignProcessHandle { pid: pid.clone() })
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn resolve_dest(&self, dst: &ProcessDest) -> Option<RawWord> {
        let (local_node, creation) = self.local_identity();
        match &dst.0 {
            ProcessDestRepr::RawPid(raw) => self.dir.is_alive(*raw).then_some(*raw),
            ProcessDestRepr::Handle(handle) => {
                if !Arc::ptr_eq(&self.dir, &handle.node.inner.dir) {
                    return None;
                }
                let raw = handle.raw_pid();
                self.dir.is_alive(raw).then_some(raw)
            }
            ProcessDestRepr::VmPid { vm_id, raw_pid, .. } => {
                if self.vm_id != Some(*vm_id) {
                    return None;
                }
                self.dir.is_alive(*raw_pid).then_some(*raw_pid)
            }
            ProcessDestRepr::Pid(epid) => {
                let raw = erly_pid_to_local_raw_word(epid, local_node.as_str(), creation)?;
                self.dir.is_alive(raw).then_some(raw)
            }
            ProcessDestRepr::Named(name) => self
                .dir
                .whereis_name(lookup_atom_existing(&self.atoms, name)?),
        }
    }

    pub(crate) fn send_route(&self, dst: &ProcessDest) -> Result<SendRoute, SendError> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(SendError::VmStopped);
        }
        self.check_dest_owner(dst).map_err(SendError::Destination)?;
        let (local_node, _) = self.local_identity();
        if let ProcessDestRepr::Pid(pid) = &dst.0
            && pid.node() != &local_node
        {
            if self
                .dir
                .subsystems()
                .is_some_and(|hooks| hooks.dist_is_alive())
            {
                return Ok(SendRoute::Remote(RemoteDest::Pid(pid.clone())));
            }
            return Err(SendError::Destination(
                NodeDestError::RemotePidUnsupported { pid: pid.clone() },
            ));
        }
        match (self.resolve_dest(dst), &dst.0) {
            (Some(pid), ProcessDestRepr::Named(name)) => Ok(SendRoute::Local(
                lookup_atom_existing(&self.atoms, name)
                    .map_or(SentTo::Process(pid), |name| SentTo::Name { name, pid }),
            )),
            (Some(pid), _) => Ok(SendRoute::Local(SentTo::Process(pid))),
            (None, ProcessDestRepr::Named(name)) => Err(SendError::NotRegistered {
                name: Atom::from_utf8(name.as_bytes()).unwrap_or_else(|_| Atom::known("undefined")),
            }),
            (None, _) => Ok(SendRoute::Dropped),
        }
    }

    pub(crate) fn send_remote(&self, from: RawWord, to: &RemoteDest, payload: &DetachedTerm) {
        let Some(hooks) = self.dir.subsystems() else {
            return;
        };
        let mut heap = RegionOwner::with_capacity(16, 8);
        let msg = payload.materialize_into(&mut heap);
        let _ = match to {
            RemoteDest::Pid(pid) => {
                let Ok(pid_w) = self.encode_on(pid, &mut heap) else {
                    return;
                };
                hooks.dist_send_remote_pid(
                    from,
                    pid_w,
                    msg,
                    false,
                    false,
                    None,
                    &mut heap,
                    &self.atoms,
                )
            }
            RemoteDest::Name { name, node } => hooks.dist_send_remote_reg(
                from,
                self.atoms.intern(name.as_str()),
                self.atoms.intern(node.as_str()),
                msg,
                false,
                false,
                None,
                &mut heap,
                &self.atoms,
            ),
        };
    }

    fn begin_import_args<'a>(&'a self, arity: usize, local_node: &'a Atom) -> ImportArgBuilder<'a> {
        ImportArgBuilder::new(
            arity,
            &self.atoms,
            Some(&self.resources),
            Some(&self.nodes),
            local_node,
            self.creation(),
        )
    }

    fn encode_import_arg<T: BeamEncode>(
        &self,
        value: &T,
        local_node: &Atom,
    ) -> Result<DetachedTermSlab, ImportError> {
        encode_arg_with_vm_tables(
            value,
            Arc::clone(&self.atoms),
            Some(Arc::clone(&self.resources)),
            Some(self.nodes.as_ref()),
            local_node,
            self.creation(),
        )
    }

    fn wrap_import_reply(&self, det: &DetachedTerm) -> Result<ImportReply, ImportError> {
        let (local_node, creation) = self.local_identity();
        let slab = detached_term_to_slab(det)?;
        Ok(ImportReply {
            slab,
            atoms: Arc::clone(&self.atoms),
            resources: Some(Arc::clone(&self.resources)),
            nodes: Some(Arc::clone(&self.nodes)),
            local_node,
            creation,
        })
    }
}

pub(crate) fn validate_mfa_names(module: &str, function: &str) -> Result<(), BifCallError> {
    Atom::from_utf8(module.as_bytes()).map_err(|source| {
        BifCallError::from(EvalError::InvalidModuleName {
            name: module.to_owned(),
            source,
        })
    })?;
    Atom::from_utf8(function.as_bytes()).map_err(|source| {
        BifCallError::from(EvalError::InvalidFunctionName {
            name: function.to_owned(),
            source,
        })
    })?;
    Ok(())
}

fn push_and_reap_thread_join_if_open(
    joins: &Mutex<Vec<ThreadJoinEntry>>,
    stopped: &AtomicBool,
    entry: ThreadJoinEntry,
) -> bool {
    let mut finished = Vec::new();
    {
        let mut g = joins.lock().unwrap_or_else(PoisonError::into_inner);
        if stopped.load(Ordering::Acquire) {
            drop(g);
            return false;
        }
        let mut idx = 0;
        while idx < g.len() {
            let done = match &g[idx].kind {
                ThreadJoinKind::ReentrantBif(done) => {
                    *done.0.lock().unwrap_or_else(PoisonError::into_inner)
                }
                ThreadJoinKind::ThreadHome => g[idx].handle.is_finished(),
            };
            if done {
                finished.push(g.swap_remove(idx));
            } else {
                idx += 1;
            }
        }
        g.push(entry);
    }
    // Detach finished handles without calling blocking `JoinHandle::join()` on a
    // scheduler thread (avoids stalling on slow OS-thread TLS destructors).
    drop(finished);
    true
}

// ============================================================================
// Branded Context 1: `BifAsyncCtx<'inv>` (`Send + !Sync + !Clone + !Copy`)
// ============================================================================

enum BifAsyncBackend {
    Host {
        handle: AsyncHandle,
        host: Arc<ReentrantBifHost>,
    },
    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    DevLeaf(DevLeafAsyncBridge),
}

enum AsyncApplyPrep {
    Host(String, String, Vec<DetachedTerm>),
    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    DevLeaf(u32, u32, DetachedTerm),
}

enum AsyncCohortPrep {
    Host(Vec<DetachedTerm>),
    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    DevLeaf(u32, u32, DetachedTerm),
}

enum AsyncCallPrep {
    Host(PendingRequest),
    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    DevLeaf {
        dest: DetachedTerm,
        req: DetachedTerm,
        timeout_ms: Option<u64>,
        foreign_pid: Option<Pid>,
    },
}

/// Branded, non-cloneable context passed to `#[bif(typed)] async fn` functions.
///
/// Executes on the calling BEAM process's own `Pid` and scheduler shard.
/// `Send + !Sync + !Clone + !Copy`, invariant in `'inv` so it cannot be unified
/// with `'static` or escaped out of the BIF invocation.
pub struct BifAsyncCtx<'inv> {
    owner: CoreResourceOwner,
    local_node: Atom,
    backend: BifAsyncBackend,
    _brand: InvBrand<'inv>,
    _not_sync: PhantomData<Cell<()>>,
}

impl<'inv> BifAsyncCtx<'inv> {
    /// Constructs a lifetime-branded [`BifAsyncCtx`] bound to a local `_brand` slot
    /// inside the generated `async move` state machine.
    #[doc(hidden)]
    #[must_use]
    pub fn new_branded(args: AsyncBifStartArgs, _brand: &'inv mut ()) -> Self {
        Self {
            owner: args.owner,
            local_node: args.local_node,
            backend: BifAsyncBackend::Host {
                handle: args.handle,
                host: args.host,
            },
            _brand: PhantomData,
            _not_sync: PhantomData,
        }
    }

    /// Constructs a lifetime-branded [`BifAsyncCtx`] backed by the `dev_reload` leaf bridge.
    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    #[doc(hidden)]
    #[must_use]
    pub fn new_dev_leaf_branded(args: DevLeafAsyncStartArgs, _brand: &'inv mut ()) -> Self {
        let local_node = args.bridge.meta.local_node.clone();
        Self {
            owner: args.owner,
            local_node,
            backend: BifAsyncBackend::DevLeaf(args.bridge),
            _brand: PhantomData,
            _not_sync: PhantomData,
        }
    }

    /// Returns the calling BEAM process's canonical [`Pid`].
    #[must_use]
    pub fn pid(&self) -> Pid {
        match &self.backend {
            BifAsyncBackend::Host { handle, host } => host.raw_to_erly_pid(handle.pid()),
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => bridge.meta.pid(),
        }
    }

    /// The VM's `T` from [`VmExtensions`](dreamvm_core_bif::VmExtensions). `None` when there
    /// is none, when the VM has stopped, and in code `dreamvm dev` reloaded.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.try_extension().ok().flatten()
    }

    /// Like [`Self::extension`], but says why the VM's extensions are out of reach.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::VmStopped`] once the VM has stopped, and
    /// [`ExtensionError::UnsupportedInDevReload`] in code `dreamvm dev` reloaded.
    pub fn try_extension<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<Option<Arc<T>>, ExtensionError> {
        match &self.backend {
            BifAsyncBackend::Host { host, .. } => host.code_server.current().extensions.try_get(),
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(_) => Err(ExtensionError::UnsupportedInDevReload),
        }
    }

    /// Borrows the calling `Pid`'s [`ResourceOwner`].
    ///
    /// `on_owner_down` hooks fire only when the calling `Pid` terminates (or on
    /// forced VM teardown), never when this reentrant BIF returns.
    #[must_use]
    pub const fn resource_owner(&self) -> &ResourceOwner {
        &self.owner
    }

    /// Returns `true` if the calling process has exited or the VM has begun stopping.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        match &self.backend {
            BifAsyncBackend::Host { handle, host } => {
                host.stopped.load(Ordering::Acquire) || !host.dir.is_alive(handle.pid())
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => bridge.is_cancelled(),
        }
    }

    /// Calls `module:function(args)` on the caller's own `Pid`.
    ///
    /// Arguments are validated and encoded eagerly before awaiting so the returned
    /// future is `Send` without requiring `A: Sync`. If the target raises a BEAM
    /// exception, returns `Err(BifCallError::Raised(raised))` so `?` runs local
    /// Rust destructors and rethrows `(class, reason, stacktrace)` verbatim.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on invalid MFA name, raised BEAM exception, codec
    /// failure, or cancellation.
    pub fn apply<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> impl Future<Output = Result<Resp, BifCallError>> + Send + '_
    where
        A: BeamEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        let prep = match &self.backend {
            BifAsyncBackend::Host { host, .. } => {
                if self.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    host.encode_slice_detached(module, function, args)
                        .map(|(m, f, a)| AsyncApplyPrep::Host(m, f, a))
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                if bridge.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    dev_leaf_intern_mfa(module, function).and_then(|(m, f)| {
                        dev_leaf_encode_slice_list(args, &bridge.meta)
                            .map(|a| AsyncApplyPrep::DevLeaf(m, f, a))
                            .map_err(|e| BifCallError::from(EvalError::Encode(e)))
                    })
                }
            }
        };
        async move {
            match (prep?, &self.backend) {
                (
                    AsyncApplyPrep::Host(module, function, det_args),
                    BifAsyncBackend::Host { handle, host },
                ) => match handle.apply_beam_caught(&module, &function, det_args).await {
                    Ok(det) => host.decode_reply(&det),
                    Err(caught) => Err(BifCallError::from(host.raised_from_caught(&caught))),
                },
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                (
                    AsyncApplyPrep::DevLeaf(mod_atom, fun_atom, args_list),
                    BifAsyncBackend::DevLeaf(bridge),
                ) => match bridge
                    .await_step(PendingLeafStep::ApplyBeam {
                        mod_atom,
                        fun_atom,
                        args_list,
                        catch_exceptions: true,
                    })
                    .await
                {
                    DevLeafResumeVal::ApplyReturned(det) => {
                        dev_leaf_decode_reply(&det, &bridge.meta)
                    }
                    DevLeafResumeVal::ApplyRaised {
                        class_atom,
                        reason,
                        stacktrace,
                    } => Err(BifCallError::from(dev_leaf_raised(
                        class_atom,
                        &reason,
                        &stacktrace,
                        &bridge.meta,
                    ))),
                    _ => Err(BifCallError::Cancelled),
                },
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                _ => Err(BifCallError::Cancelled),
            }
        }
    }

    /// Calls `module:function(args)` on the caller's own `Pid`, returning any
    /// caught BEAM exception as `Ok(Err(BeamRaised))`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on invalid MFA name, codec failure, or cancellation.
    pub fn apply_caught<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> impl Future<Output = Result<Result<Resp, BeamRaised>, BifCallError>> + Send + '_
    where
        A: BeamEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        let prep = match &self.backend {
            BifAsyncBackend::Host { host, .. } => {
                if self.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    host.encode_slice_detached(module, function, args)
                        .map(|(m, f, a)| AsyncApplyPrep::Host(m, f, a))
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                if bridge.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    dev_leaf_intern_mfa(module, function).and_then(|(m, f)| {
                        dev_leaf_encode_slice_list(args, &bridge.meta)
                            .map(|a| AsyncApplyPrep::DevLeaf(m, f, a))
                            .map_err(|e| BifCallError::from(EvalError::Encode(e)))
                    })
                }
            }
        };
        async move {
            match (prep?, &self.backend) {
                (
                    AsyncApplyPrep::Host(module, function, det_args),
                    BifAsyncBackend::Host { handle, host },
                ) => match handle.apply_beam_caught(&module, &function, det_args).await {
                    Ok(det) => host.decode_reply(&det).map(Ok),
                    Err(caught) => Ok(Err(host.raised_from_caught(&caught))),
                },
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                (
                    AsyncApplyPrep::DevLeaf(mod_atom, fun_atom, args_list),
                    BifAsyncBackend::DevLeaf(bridge),
                ) => match bridge
                    .await_step(PendingLeafStep::ApplyBeam {
                        mod_atom,
                        fun_atom,
                        args_list,
                        catch_exceptions: true,
                    })
                    .await
                {
                    DevLeafResumeVal::ApplyReturned(det) => {
                        dev_leaf_decode_reply(&det, &bridge.meta).map(Ok)
                    }
                    DevLeafResumeVal::ApplyRaised {
                        class_atom,
                        reason,
                        stacktrace,
                    } => Ok(Err(dev_leaf_raised(
                        class_atom,
                        &reason,
                        &stacktrace,
                        &bridge.meta,
                    ))),
                    _ => Err(BifCallError::Cancelled),
                },
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                _ => Err(BifCallError::Cancelled),
            }
        }
    }

    /// Calls `target` (`M:F/A`) on the caller's own `Pid` with a heterogeneous
    /// [`BeamCohortEncode`] tuple, checking `Args::ARITY == target.arity` before
    /// encoding and returning caught BEAM exceptions as `Ok(Err(BeamRaised))`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on arity mismatch, encode failure, source-preserving
    /// [`DecodeFailure`], or cancellation.
    pub fn apply_typed_caught<Resp, Args>(
        &mut self,
        target: impl Borrow<Mfa>,
        args: Args,
    ) -> impl Future<Output = Result<Result<Resp, BeamRaised>, BifCallError>> + Send + '_
    where
        Args: BeamCohortEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        let mfa = target.borrow();
        let module = mfa.module.as_str().to_owned();
        let function = mfa.function.as_str().to_owned();
        let expected = mfa.arity;
        let prep = match &self.backend {
            BifAsyncBackend::Host { host, .. } => {
                if self.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else if Args::ARITY != expected as usize {
                    Err(BifCallError::from(EvalError::ArityMismatch {
                        module: module.clone(),
                        function: function.clone(),
                        expected,
                        got: Args::ARITY as u32,
                    }))
                } else {
                    host.encode_cohort_detached(&args)
                        .map(AsyncCohortPrep::Host)
                        .map_err(|e| BifCallError::from(EvalError::Encode(e)))
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                if bridge.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else if Args::ARITY != expected as usize {
                    Err(BifCallError::from(EvalError::ArityMismatch {
                        module: module.clone(),
                        function: function.clone(),
                        expected,
                        got: Args::ARITY as u32,
                    }))
                } else {
                    dev_leaf_intern_mfa(&module, &function).and_then(|(m, f)| {
                        dev_leaf_encode_cohort_list(&args, &bridge.meta)
                            .map(|a| AsyncCohortPrep::DevLeaf(m, f, a))
                            .map_err(|e| BifCallError::from(EvalError::Encode(e)))
                    })
                }
            }
        };
        drop(args);
        async move {
            match (prep?, &self.backend) {
                (AsyncCohortPrep::Host(det_args), BifAsyncBackend::Host { handle, host }) => {
                    match handle.apply_beam_caught(&module, &function, det_args).await {
                        Ok(det) => host.decode_reply_detailed(&det).map(Ok),
                        Err(caught) => Ok(Err(host.raised_from_caught(&caught))),
                    }
                }
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                (
                    AsyncCohortPrep::DevLeaf(mod_atom, fun_atom, args_list),
                    BifAsyncBackend::DevLeaf(bridge),
                ) => match bridge
                    .await_step(PendingLeafStep::ApplyBeam {
                        mod_atom,
                        fun_atom,
                        args_list,
                        catch_exceptions: true,
                    })
                    .await
                {
                    DevLeafResumeVal::ApplyReturned(det) => {
                        dev_leaf_decode_reply_detailed(&det, &bridge.meta).map(Ok)
                    }
                    DevLeafResumeVal::ApplyRaised {
                        class_atom,
                        reason,
                        stacktrace,
                    } => Ok(Err(dev_leaf_raised(
                        class_atom,
                        &reason,
                        &stacktrace,
                        &bridge.meta,
                    ))),
                    _ => Err(BifCallError::Cancelled),
                },
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                _ => Err(BifCallError::Cancelled),
            }
        }
    }

    /// Invokes a BEAM `fun` (`OwnedTerm` or captured `Fun`) on the caller's own
    /// `Pid` via same-pid `erlang:apply/2`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on raised BEAM exception, encode failure,
    /// source-preserving [`DecodeFailure`], or cancellation.
    pub fn call_fun<F, Args, Resp>(
        &mut self,
        fun: &F,
        args: Args,
    ) -> impl Future<Output = Result<Resp, BifCallError>> + Send + '_
    where
        F: BeamEncode,
        Args: BeamCohortEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        let prep = match &self.backend {
            BifAsyncBackend::Host { host, .. } => {
                if self.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    host.encode_call_fun_args(fun, &args)
                        .map(AsyncCohortPrep::Host)
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                if bridge.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    dev_leaf_encode_call_fun_list(fun, &args, &bridge.meta)
                        .map(|(m, f, a)| AsyncCohortPrep::DevLeaf(m, f, a))
                }
            }
        };
        drop(args);
        async move {
            match (prep?, &self.backend) {
                (AsyncCohortPrep::Host(det_args), BifAsyncBackend::Host { handle, host }) => {
                    match handle.apply_beam_caught("erlang", "apply", det_args).await {
                        Ok(det) => host.decode_reply_detailed(&det),
                        Err(caught) => Err(BifCallError::from(host.raised_from_caught(&caught))),
                    }
                }
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                (
                    AsyncCohortPrep::DevLeaf(mod_atom, fun_atom, args_list),
                    BifAsyncBackend::DevLeaf(bridge),
                ) => match bridge
                    .await_step(PendingLeafStep::ApplyBeam {
                        mod_atom,
                        fun_atom,
                        args_list,
                        catch_exceptions: true,
                    })
                    .await
                {
                    DevLeafResumeVal::ApplyReturned(det) => {
                        dev_leaf_decode_reply_detailed(&det, &bridge.meta)
                    }
                    DevLeafResumeVal::ApplyRaised {
                        class_atom,
                        reason,
                        stacktrace,
                    } => Err(BifCallError::from(dev_leaf_raised(
                        class_atom,
                        &reason,
                        &stacktrace,
                        &bridge.meta,
                    ))),
                    _ => Err(BifCallError::Cancelled),
                },
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                _ => Err(BifCallError::Cancelled),
            }
        }
    }

    /// Invokes a BEAM `fun` on the caller's own `Pid` via same-pid `erlang:apply/2`,
    /// returning caught BEAM exceptions as `Ok(Err(BeamRaised))`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on encode failure, source-preserving [`DecodeFailure`],
    /// or cancellation.
    pub fn call_fun_caught<F, Args, Resp>(
        &mut self,
        fun: &F,
        args: Args,
    ) -> impl Future<Output = Result<Result<Resp, BeamRaised>, BifCallError>> + Send + '_
    where
        F: BeamEncode,
        Args: BeamCohortEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        let prep = match &self.backend {
            BifAsyncBackend::Host { host, .. } => {
                if self.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    host.encode_call_fun_args(fun, &args)
                        .map(AsyncCohortPrep::Host)
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                if bridge.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    dev_leaf_encode_call_fun_list(fun, &args, &bridge.meta)
                        .map(|(m, f, a)| AsyncCohortPrep::DevLeaf(m, f, a))
                }
            }
        };
        drop(args);
        async move {
            match (prep?, &self.backend) {
                (AsyncCohortPrep::Host(det_args), BifAsyncBackend::Host { handle, host }) => {
                    match handle.apply_beam_caught("erlang", "apply", det_args).await {
                        Ok(det) => host.decode_reply_detailed(&det).map(Ok),
                        Err(caught) => Ok(Err(host.raised_from_caught(&caught))),
                    }
                }
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                (
                    AsyncCohortPrep::DevLeaf(mod_atom, fun_atom, args_list),
                    BifAsyncBackend::DevLeaf(bridge),
                ) => match bridge
                    .await_step(PendingLeafStep::ApplyBeam {
                        mod_atom,
                        fun_atom,
                        args_list,
                        catch_exceptions: true,
                    })
                    .await
                {
                    DevLeafResumeVal::ApplyReturned(det) => {
                        dev_leaf_decode_reply_detailed(&det, &bridge.meta).map(Ok)
                    }
                    DevLeafResumeVal::ApplyRaised {
                        class_atom,
                        reason,
                        stacktrace,
                    } => Ok(Err(dev_leaf_raised(
                        class_atom,
                        &reason,
                        &stacktrace,
                        &bridge.meta,
                    ))),
                    _ => Err(BifCallError::Cancelled),
                },
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                _ => Err(BifCallError::Cancelled),
            }
        }
    }

    /// Performs a drop-safe OTP `$gen_call` using the shard's `CallWait`
    /// (`[alias | Ref]` tag, `{Ref, Reply}` interception, and post-timeout drain)
    /// without disturbing unread mailbox messages.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on timeout, `calling_self`, `ServerDown`, codec
    /// failure, destination mismatch, or cancellation.
    pub fn call<Req>(
        &mut self,
        dest: impl Into<ProcessDest>,
        req: Req,
        timeout: Duration,
    ) -> impl Future<Output = Result<Req::Reply, BifCallError>> + Send + '_
    where
        Req: Request,
    {
        let dst = dest.into();
        let prep = match &self.backend {
            BifAsyncBackend::Host { handle, host } => {
                if self.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else if let Err(err) = host.check_send_surface() {
                    Err(err)
                } else if let Err(err) = host.check_dest_owner(&dst) {
                    Err(BifCallError::from(CallError::Destination(err)))
                } else if let Some(target_raw) = host.resolve_dest(&dst) {
                    if target_raw == handle.pid() {
                        Err(BifCallError::from(CallError::CallingSelf))
                    } else {
                        let deadline = host.call_deadline(timeout);
                        match host.encode_detached(&req) {
                            Ok(payload) => Ok(AsyncCallPrep::Host(
                                handle.call_gen_server_timeout(target_raw, payload, deadline),
                            )),
                            Err(err) => Err(BifCallError::from(CallError::Encode(err))),
                        }
                    }
                } else {
                    Err(BifCallError::from(CallError::noproc()))
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                if bridge.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    let foreign_pid = dev_leaf_dest_foreign_pid(&dst);
                    dev_leaf_encode_dest(&dst, &bridge.meta)
                        .and_then(|d| {
                            dev_leaf_encode_value(&req, &bridge.meta).map(|r| {
                                let timeout_ms = (timeout != Duration::MAX)
                                    .then(|| duration_to_ms_ceil(timeout));
                                AsyncCallPrep::DevLeaf {
                                    dest: d,
                                    req: r,
                                    timeout_ms,
                                    foreign_pid,
                                }
                            })
                        })
                        .map_err(|err| BifCallError::from(CallError::Encode(err)))
                }
            }
        };
        drop(req);
        async move {
            match (prep?, &self.backend) {
                (AsyncCallPrep::Host(pending), BifAsyncBackend::Host { host, .. }) => {
                    match pending.await {
                        Ok(reply) => host.decode_detached::<Req::Reply>(&reply).map_err(|err| {
                            BifCallError::from(CallError::decode(host.owned_term(&reply), err))
                        }),
                        Err(CallWaitErr::Down(reason)) => Err(BifCallError::from(
                            CallError::ServerDown(host.owned_term(&reason)),
                        )),
                        Err(CallWaitErr::Timeout) => Err(BifCallError::from(CallError::Timeout)),
                    }
                }
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                (
                    AsyncCallPrep::DevLeaf {
                        dest,
                        req,
                        timeout_ms,
                        foreign_pid,
                    },
                    BifAsyncBackend::DevLeaf(bridge),
                ) => {
                    let res = bridge
                        .await_step(PendingLeafStep::CallGen {
                            dest,
                            req,
                            timeout_ms,
                        })
                        .await;
                    map_call_resume::<Req::Reply>(res, &bridge.meta, foreign_pid)
                }
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                _ => Err(BifCallError::Cancelled),
            }
        }
    }

    /// Sends a fire-and-forget message synchronously in FIFO order with this
    /// process's other sends. Sends to a dead PID succeed silently as in OTP.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on unregistered name, encode failure, destination
    /// error, or cancellation.
    pub fn send<M: BeamEncode>(
        &mut self,
        dest: impl Into<ProcessDest>,
        msg: M,
    ) -> Result<(), BifCallError> {
        let dst = dest.into();
        match &self.backend {
            BifAsyncBackend::Host { handle, host } => {
                if self.is_cancelled() {
                    return Err(BifCallError::Cancelled);
                }
                host.check_send_surface()?;
                match host.send_route(&dst).map_err(BifCallError::from)? {
                    SendRoute::Dropped => Ok(()),
                    SendRoute::Local(to) => {
                        let payload = host
                            .encode_detached(&msg)
                            .map_err(|e| BifCallError::from(SendError::Encode(e)))?;
                        handle.send(to, payload);
                        Ok(())
                    }
                    SendRoute::Remote(remote) => {
                        let payload = host
                            .encode_detached(&msg)
                            .map_err(|e| BifCallError::from(SendError::Encode(e)))?;
                        host.send_remote(handle.pid(), &remote, &payload);
                        Ok(())
                    }
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                if bridge.is_cancelled() {
                    return Err(BifCallError::Cancelled);
                }
                dev_leaf_send_sync(&dst, &msg, &bridge.meta)
            }
        }
    }

    /// Suspends for `duration` on the shard's `LocalTimerWheel` (`TIMER_KIND_NATIVE_SLEEP`).
    ///
    /// Virtual-clock deterministic under `ScriptSandbox` and requires zero Tokio runtime.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError::Cancelled`] if the calling process has exited or the VM stopped.
    pub fn sleep(
        &mut self,
        duration: Duration,
    ) -> impl Future<Output = Result<(), BifCallError>> + Send + '_ {
        let delay_ms = duration_to_ms_ceil(duration);
        let cancelled = self.is_cancelled();
        async move {
            if cancelled {
                return Err(BifCallError::Cancelled);
            }
            match &self.backend {
                BifAsyncBackend::Host { handle, .. } => {
                    handle.sleep_ms(delay_ms).await;
                    Ok(())
                }
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                BifAsyncBackend::DevLeaf(bridge) => {
                    match bridge.await_step(PendingLeafStep::Sleep { delay_ms }).await {
                        DevLeafResumeVal::SleepFired => Ok(()),
                        _ => Err(BifCallError::Cancelled),
                    }
                }
            }
        }
    }

    /// Reads `key` from the calling process's dictionary using BEAM exact equality (`=:=`).
    ///
    /// Distinguishes an absent key (`Ok(None)`) from an explicitly stored
    /// `undefined` atom (`Ok(Some(undefined))`). Requires
    /// [`SandboxSurface::SupervisedActors`].
    ///
    /// # Errors
    ///
    /// Returns `Eval(EvalError::Undef)` (`erlang:get/1`) below
    /// `SandboxSurface::SupervisedActors`, or codec / cancellation errors.
    pub fn pdict_get<K, V>(
        &mut self,
        key: K,
    ) -> impl Future<Output = Result<Option<V>, BifCallError>> + Send + '_
    where
        K: BeamEncode,
        V: for<'de> BeamDecode<'de>,
    {
        let prep = match &self.backend {
            BifAsyncBackend::Host { host, .. } => {
                if self.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    host.check_pdict_surface("get", 1)
                        .and_then(|()| host.encode_detached(&key).map_err(BifCallError::from))
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                if bridge.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    dev_leaf_encode_value(&key, &bridge.meta).map_err(BifCallError::from)
                }
            }
        };
        drop(key);
        async move {
            let key_det = prep?;
            match &self.backend {
                BifAsyncBackend::Host { handle, host } => {
                    match handle.pdict_exact(key_det, None).await {
                        Some(det) => host
                            .decode_detached::<V>(&det)
                            .map(Some)
                            .map_err(BifCallError::Decode),
                        None => Ok(None),
                    }
                }
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                BifAsyncBackend::DevLeaf(bridge) => {
                    match bridge
                        .await_step(PendingLeafStep::PdictGet { key: key_det })
                        .await
                    {
                        DevLeafResumeVal::PdictValue(det) => {
                            dev_leaf_decode_detached::<V>(&det, &bridge.meta)
                                .map(Some)
                                .map_err(BifCallError::Decode)
                        }
                        DevLeafResumeVal::PdictAbsent => Ok(None),
                        DevLeafResumeVal::ApplyRaised { .. } => {
                            Err(BifCallError::from(EvalError::Undef {
                                module: "erlang".to_owned(),
                                function: "get".to_owned(),
                                arity: 1,
                                hint: None,
                            }))
                        }
                        _ => Err(BifCallError::Cancelled),
                    }
                }
            }
        }
    }

    /// Stores `key => val` in the calling process's dictionary using BEAM exact
    /// equality (`=:=`), returning the previous value (`Ok(None)` when absent).
    /// Requires [`SandboxSurface::SupervisedActors`].
    ///
    /// # Errors
    ///
    /// Returns `Eval(EvalError::Undef)` (`erlang:put/2`) below
    /// `SandboxSurface::SupervisedActors`, or codec / cancellation errors.
    pub fn pdict_put<K, V, Prev>(
        &mut self,
        key: K,
        val: V,
    ) -> impl Future<Output = Result<Option<Prev>, BifCallError>> + Send + '_
    where
        K: BeamEncode,
        V: BeamEncode,
        Prev: for<'de> BeamDecode<'de>,
    {
        let prep = match &self.backend {
            BifAsyncBackend::Host { host, .. } => {
                if self.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    host.check_pdict_surface("put", 2).and_then(|()| {
                        let k = host.encode_detached(&key).map_err(BifCallError::from)?;
                        let v = host.encode_detached(&val).map_err(BifCallError::from)?;
                        Ok((k, v))
                    })
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                if bridge.is_cancelled() {
                    Err(BifCallError::Cancelled)
                } else {
                    let k = dev_leaf_encode_value(&key, &bridge.meta).map_err(BifCallError::from);
                    k.and_then(|k| {
                        let v = dev_leaf_encode_value(&val, &bridge.meta)
                            .map_err(BifCallError::from)?;
                        Ok((k, v))
                    })
                }
            }
        };
        drop(key);
        drop(val);
        async move {
            let (key_det, val_det) = prep?;
            match &self.backend {
                BifAsyncBackend::Host { handle, host } => {
                    match handle.pdict_exact(key_det, Some(val_det)).await {
                        Some(prev) => host
                            .decode_detached::<Prev>(&prev)
                            .map(Some)
                            .map_err(BifCallError::Decode),
                        None => Ok(None),
                    }
                }
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                BifAsyncBackend::DevLeaf(bridge) => {
                    match bridge
                        .await_step(PendingLeafStep::PdictPut {
                            key: key_det,
                            val: val_det,
                        })
                        .await
                    {
                        DevLeafResumeVal::PdictValue(prev) => {
                            dev_leaf_decode_detached::<Prev>(&prev, &bridge.meta)
                                .map(Some)
                                .map_err(BifCallError::Decode)
                        }
                        DevLeafResumeVal::PdictAbsent => Ok(None),
                        DevLeafResumeVal::ApplyRaised { .. } => {
                            Err(BifCallError::from(EvalError::Undef {
                                module: "erlang".to_owned(),
                                function: "put".to_owned(),
                                arity: 2,
                                hint: None,
                            }))
                        }
                        _ => Err(BifCallError::Cancelled),
                    }
                }
            }
        }
    }
}

impl ImportArgumentEncoder for BifAsyncCtx<'_> {
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError> {
        match &self.backend {
            BifAsyncBackend::Host { host, .. } => {
                Ok(host.begin_import_args(arity, &self.local_node))
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                Ok(bridge.meta.begin_import_args(arity, &self.local_node))
            }
        }
    }

    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError> {
        match &self.backend {
            BifAsyncBackend::Host { host, .. } => host.encode_import_arg(value, &self.local_node),
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                bridge.meta.encode_import_arg(value, &self.local_node)
            }
        }
    }
}

impl PrepareProcessImportHost for BifAsyncCtx<'_> {}

impl AsyncProcessImportHost for BifAsyncCtx<'_> {
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
    ) -> impl Future<Output = Result<ImportReply, ImportError>> + Send + '_ {
        let prep = match &self.backend {
            BifAsyncBackend::Host { .. } => {
                if self.is_cancelled() {
                    Err(ImportError::VmStopped)
                } else {
                    import_pack_to_detached_terms(&args)
                        .map(AsyncCohortPrep::Host)
                        .map_err(|err| ImportError::Encode(err.into()))
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifAsyncBackend::DevLeaf(bridge) => {
                if bridge.is_cancelled() {
                    Err(ImportError::VmStopped)
                } else {
                    dev_leaf_intern_mfa(registration.module, registration.function)
                        .map_err(dev_leaf_import_error)
                        .and_then(|(m, f)| {
                            dev_leaf_encode_import_pack_list(&args, &bridge.meta)
                                .map(|a| AsyncCohortPrep::DevLeaf(m, f, a))
                        })
                }
            }
        };
        async move {
            match (prep?, &self.backend) {
                (AsyncCohortPrep::Host(det_args), BifAsyncBackend::Host { handle, host }) => {
                    match handle
                        .apply_beam_caught(registration.module, registration.function, det_args)
                        .await
                    {
                        Ok(det) => host.wrap_import_reply(&det),
                        Err(caught) => {
                            Err(ImportError::Raised(host.raised_from_caught(&caught).into()))
                        }
                    }
                }
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                (
                    AsyncCohortPrep::DevLeaf(mod_atom, fun_atom, args_list),
                    BifAsyncBackend::DevLeaf(bridge),
                ) => match bridge
                    .await_step(PendingLeafStep::ApplyBeam {
                        mod_atom,
                        fun_atom,
                        args_list,
                        catch_exceptions: true,
                    })
                    .await
                {
                    DevLeafResumeVal::ApplyReturned(det) => {
                        dev_leaf_wrap_import_reply(&det, &bridge.meta)
                    }
                    DevLeafResumeVal::ApplyRaised {
                        class_atom,
                        reason,
                        stacktrace,
                    } => Err(ImportError::Raised(
                        dev_leaf_raised(class_atom, &reason, &stacktrace, &bridge.meta).into(),
                    )),
                    _ => Err(ImportError::VmStopped),
                },
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                _ => Err(ImportError::VmStopped),
            }
        }
    }
}

// ============================================================================
// Branded Context 2: `BifFiberCtx<'inv>` (`!Send + !Sync + !Clone + !Copy`)
// ============================================================================

#[cfg(feature = "fiber")]
enum BifFiberBackend<'inv> {
    Host {
        fiber: RawFiber<'inv>,
        host: Arc<ReentrantBifHost>,
    },
    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    DevLeaf(DevLeafFiberBridge<'inv>),
}

/// Branded, non-cloneable, thread-pinned context passed to
/// `#[bif(typed, schedule = "fiber")] fn` functions.
///
/// `!Send + !Sync + !Clone + !Copy`, invariant in `'inv` so it cannot escape
/// its coroutine stack or be unified with `'static`.
#[cfg(feature = "fiber")]
pub struct BifFiberCtx<'inv> {
    owner: CoreResourceOwner,
    local_node: Atom,
    backend: BifFiberBackend<'inv>,
    _brand: InvBrand<'inv>,
    _not_send_sync: PhantomData<*const ()>,
}

#[cfg(feature = "fiber")]
impl<'inv> BifFiberCtx<'inv> {
    /// Constructs a lifetime-branded [`BifFiberCtx`] tied to a local `_brand` slot
    /// inside the coroutine entry closure.
    #[doc(hidden)]
    #[must_use]
    pub fn new_branded<'y: 'inv>(args: FiberBifStartArgs<'y>, _brand: &'inv mut ()) -> Self {
        Self {
            owner: args.owner,
            local_node: args.local_node,
            backend: BifFiberBackend::Host {
                fiber: args.fiber,
                host: args.host,
            },
            _brand: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Constructs a lifetime-branded [`BifFiberCtx`] backed by the `dev_reload` leaf bridge.
    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    #[doc(hidden)]
    #[must_use]
    pub fn new_dev_leaf_branded<'y: 'inv>(
        args: DevLeafFiberStartArgs<'y>,
        _brand: &'inv mut (),
    ) -> Self {
        let local_node = args.bridge.meta.local_node.clone();
        Self {
            owner: args.owner,
            local_node,
            backend: BifFiberBackend::DevLeaf(args.bridge),
            _brand: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Returns the calling BEAM process's canonical [`Pid`].
    #[must_use]
    pub fn pid(&self) -> Pid {
        match &self.backend {
            BifFiberBackend::Host { fiber, host } => host.raw_to_erly_pid(fiber.raw_pid()),
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(bridge) => bridge.meta.pid(),
        }
    }

    /// The VM's `T` from [`VmExtensions`](dreamvm_core_bif::VmExtensions). `None` when there
    /// is none, when the VM has stopped, and in code `dreamvm dev` reloaded.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.try_extension().ok().flatten()
    }

    /// Like [`Self::extension`], but says why the VM's extensions are out of reach.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::VmStopped`] once the VM has stopped, and
    /// [`ExtensionError::UnsupportedInDevReload`] in code `dreamvm dev` reloaded.
    pub fn try_extension<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<Option<Arc<T>>, ExtensionError> {
        match &self.backend {
            BifFiberBackend::Host { host, .. } => host.code_server.current().extensions.try_get(),
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => Err(ExtensionError::UnsupportedInDevReload),
        }
    }

    /// Borrows the calling `Pid`'s [`ResourceOwner`].
    ///
    /// `on_owner_down` hooks fire only when the calling `Pid` terminates (or on
    /// forced VM teardown), never when this reentrant BIF returns.
    #[must_use]
    pub const fn resource_owner(&self) -> &ResourceOwner {
        &self.owner
    }

    /// Returns `true` if the fiber is unwinding cancellation, the calling process
    /// has exited, or the VM has begun stopping.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        match &self.backend {
            BifFiberBackend::Host { fiber, host } => {
                !dreamvm_fiber::channel::is_installed()
                    || host.stopped.load(Ordering::Acquire)
                    || !host.dir.is_alive(fiber.raw_pid())
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(bridge) => bridge.is_cancelled(),
        }
    }

    fn apply_pack_caught(
        &mut self,
        module: &str,
        function: &str,
        args: ImportArgPack,
    ) -> Result<Result<DetachedTermSlab, BeamRaised>, BifCallError> {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        match &mut self.backend {
            BifFiberBackend::Host { fiber, .. } => {
                match fiber.park_reentrant(FiberDesire::ApplyBeam {
                    module: module.to_owned(),
                    function: function.to_owned(),
                    args,
                    catch_exceptions: true,
                }) {
                    Some(FiberResume::ApplyResult(Ok(slab))) => Ok(Ok(*slab)),
                    Some(FiberResume::ApplyResult(Err(FiberApplyError::Caught {
                        class,
                        reason,
                        stacktrace,
                    }))) => Ok(Err(BeamRaised {
                        class,
                        reason,
                        stacktrace,
                    })),
                    Some(FiberResume::ApplyResult(Err(FiberApplyError::Undef {
                        module,
                        function,
                        arity,
                    }))) => Err(BifCallError::from(EvalError::Undef {
                        module,
                        function,
                        arity,
                        hint: None,
                    })),
                    Some(FiberResume::ApplyResult(Err(FiberApplyError::BeamUnavailable))) => {
                        Err(BifCallError::from(EvalError::Unavailable))
                    }
                    Some(FiberResume::ApplyResult(Err(FiberApplyError::Timeout))) => {
                        Err(BifCallError::from(EvalError::Timeout))
                    }
                    Some(FiberResume::ApplyResult(Err(FiberApplyError::Encode(e)))) => {
                        Err(BifCallError::from(EvalError::Encode(e)))
                    }
                    Some(FiberResume::ApplyResult(Err(FiberApplyError::Decode(e)))) => {
                        Err(BifCallError::Decode(e))
                    }
                    Some(FiberResume::ApplyResult(Err(FiberApplyError::ResultDecode(f)))) => {
                        Err(BifCallError::ResultDecode(Box::new(f)))
                    }
                    Some(FiberResume::ApplyResult(Err(FiberApplyError::InvalidModuleName {
                        name,
                        source,
                    }))) => Err(BifCallError::from(EvalError::InvalidModuleName {
                        name,
                        source,
                    })),
                    Some(FiberResume::ApplyResult(Err(FiberApplyError::InvalidFunctionName {
                        name,
                        source,
                    }))) => Err(BifCallError::from(EvalError::InvalidFunctionName {
                        name,
                        source,
                    })),
                    Some(FiberResume::ApplyResult(Err(FiberApplyError::ArityMismatch {
                        module,
                        function,
                        expected,
                        got,
                    }))) => Err(BifCallError::from(EvalError::ArityMismatch {
                        module,
                        function,
                        expected,
                        got,
                    })),
                    Some(FiberResume::ApplyResult(Err(FiberApplyError::VmStopped)))
                    | Some(_)
                    | None => Err(BifCallError::Cancelled),
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => Err(BifCallError::Cancelled),
        }
    }

    fn pack_slice<A: BeamEncode>(&self, args: &[A]) -> Result<ImportArgPack, BifCallError> {
        match &self.backend {
            BifFiberBackend::Host { host, .. } => {
                let (local_node, creation) = host.local_identity();
                let mut builder = ImportArgBuilder::new(
                    args.len(),
                    &host.atoms,
                    Some(&host.resources),
                    Some(&host.nodes),
                    &local_node,
                    creation,
                );
                for arg in args {
                    builder.push(arg).map_err(|err| match err {
                        ImportError::Encode(e) => BifCallError::from(EvalError::Encode(e)),
                        other => BifCallError::from(other),
                    })?;
                }
                builder.finish().map_err(|err| match err {
                    ImportError::Encode(e) => BifCallError::from(EvalError::Encode(e)),
                    other => BifCallError::from(other),
                })
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => Err(BifCallError::Cancelled),
        }
    }

    fn pack_call_fun<F: BeamEncode, Args: BeamCohortEncode>(
        &self,
        fun: &F,
        args: &Args,
    ) -> Result<ImportArgPack, BifCallError> {
        match &self.backend {
            BifFiberBackend::Host { host, .. } => {
                let list_det = host
                    .encode_cohort_list_detached(args)
                    .map_err(|e| BifCallError::from(EvalError::Encode(e)))?;
                let list_owned = host.owned_term(&list_det);
                let (local_node, creation) = host.local_identity();
                let mut builder = ImportArgBuilder::new(
                    2,
                    &host.atoms,
                    Some(&host.resources),
                    Some(&host.nodes),
                    &local_node,
                    creation,
                );
                builder.push(fun).map_err(|err| match err {
                    ImportError::Encode(e) => BifCallError::from(EvalError::Encode(e)),
                    other => BifCallError::from(other),
                })?;
                builder.push(&list_owned).map_err(|err| match err {
                    ImportError::Encode(e) => BifCallError::from(EvalError::Encode(e)),
                    other => BifCallError::from(other),
                })?;
                builder.finish().map_err(|err| match err {
                    ImportError::Encode(e) => BifCallError::from(EvalError::Encode(e)),
                    other => BifCallError::from(other),
                })
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => Err(BifCallError::Cancelled),
        }
    }

    /// Calls `module:function(args)` synchronously on the caller's own `Pid`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on invalid MFA name, raised BEAM exception, codec
    /// failure, or cancellation.
    pub fn apply<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<Resp, BifCallError>
    where
        A: BeamEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        match self.apply_caught(module, function, args)? {
            Ok(val) => Ok(val),
            Err(raised) => Err(BifCallError::from(raised)),
        }
    }

    /// Calls `module:function(args)` synchronously on the caller's own `Pid`,
    /// returning any caught BEAM exception as `Ok(Err(BeamRaised))`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on invalid MFA name, codec failure, or cancellation.
    pub fn apply_caught<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<Result<Resp, BeamRaised>, BifCallError>
    where
        A: BeamEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        validate_mfa_names(module, function)?;
        #[cfg(all(
            unix,
            any(feature = "dev-reload", feature = "dev-reload-leaf"),
            any(debug_assertions, feature = "force-dev-reload")
        ))]
        if let BifFiberBackend::DevLeaf(bridge) = &mut self.backend {
            let (mod_atom, fun_atom) = dev_leaf_intern_mfa(module, function)?;
            let args_list = dev_leaf_encode_slice_list(args, &bridge.meta)
                .map_err(|e| BifCallError::from(EvalError::Encode(e)))?;
            return match bridge.park_step(PendingLeafStep::ApplyBeam {
                mod_atom,
                fun_atom,
                args_list,
                catch_exceptions: true,
            }) {
                DevLeafResumeVal::ApplyReturned(det) => {
                    dev_leaf_decode_reply(&det, &bridge.meta).map(Ok)
                }
                DevLeafResumeVal::ApplyRaised {
                    class_atom,
                    reason,
                    stacktrace,
                } => Ok(Err(dev_leaf_raised(
                    class_atom,
                    &reason,
                    &stacktrace,
                    &bridge.meta,
                ))),
                _ => Err(BifCallError::Cancelled),
            };
        }
        let pack = self.pack_slice(args)?;
        match self.apply_pack_caught(module, function, pack)? {
            Ok(slab) => match &self.backend {
                BifFiberBackend::Host { host, .. } => match host.decode_slab::<Resp>(&slab) {
                    Ok(val) => Ok(Ok(val)),
                    Err(error) => Err(BifCallError::from(EvalError::Decode {
                        source: host.owned_term_from_slab(slab),
                        error,
                    })),
                },
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                BifFiberBackend::DevLeaf(_) => Err(BifCallError::Cancelled),
            },
            Err(raised) => Ok(Err(raised)),
        }
    }

    /// Calls `target` (`M:F/A`) on the caller's own `Pid` with a heterogeneous
    /// [`BeamCohortEncode`] tuple, checking `Args::ARITY == target.arity` before
    /// encoding and returning caught BEAM exceptions as `Ok(Err(BeamRaised))`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on arity mismatch, encode failure, source-preserving
    /// [`DecodeFailure`], or cancellation.
    pub fn apply_typed_caught<Resp, Args>(
        &mut self,
        target: impl Borrow<Mfa>,
        args: Args,
    ) -> Result<Result<Resp, BeamRaised>, BifCallError>
    where
        Args: BeamCohortEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        let mfa = target.borrow();
        if Args::ARITY != mfa.arity as usize {
            return Err(BifCallError::from(EvalError::ArityMismatch {
                module: mfa.module.as_str().to_owned(),
                function: mfa.function.as_str().to_owned(),
                expected: mfa.arity,
                got: Args::ARITY as u32,
            }));
        }
        #[cfg(all(
            unix,
            any(feature = "dev-reload", feature = "dev-reload-leaf"),
            any(debug_assertions, feature = "force-dev-reload")
        ))]
        if let BifFiberBackend::DevLeaf(bridge) = &mut self.backend {
            let (mod_atom, fun_atom) =
                dev_leaf_intern_mfa(mfa.module.as_str(), mfa.function.as_str())?;
            let args_list = dev_leaf_encode_cohort_list(&args, &bridge.meta)
                .map_err(|e| BifCallError::from(EvalError::Encode(e)))?;
            drop(args);
            return match bridge.park_step(PendingLeafStep::ApplyBeam {
                mod_atom,
                fun_atom,
                args_list,
                catch_exceptions: true,
            }) {
                DevLeafResumeVal::ApplyReturned(det) => {
                    dev_leaf_decode_reply_detailed(&det, &bridge.meta).map(Ok)
                }
                DevLeafResumeVal::ApplyRaised {
                    class_atom,
                    reason,
                    stacktrace,
                } => Ok(Err(dev_leaf_raised(
                    class_atom,
                    &reason,
                    &stacktrace,
                    &bridge.meta,
                ))),
                _ => Err(BifCallError::Cancelled),
            };
        }
        let pack = match &self.backend {
            BifFiberBackend::Host { host, .. } => {
                let (local_node, creation) = host.local_identity();
                ImportArgPack::from_cohort(
                    &args,
                    &host.atoms,
                    Some(&host.resources),
                    Some(&host.nodes),
                    &local_node,
                    creation,
                )
                .map_err(|e| BifCallError::from(EvalError::Encode(e)))?
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => return Err(BifCallError::Cancelled),
        };
        drop(args);
        match self.apply_pack_caught(mfa.module.as_str(), mfa.function.as_str(), pack)? {
            Ok(slab) => match &self.backend {
                BifFiberBackend::Host { host, .. } => host.decode_slab_detailed(slab).map(Ok),
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                BifFiberBackend::DevLeaf(_) => Err(BifCallError::Cancelled),
            },
            Err(raised) => Ok(Err(raised)),
        }
    }

    /// Invokes a BEAM `fun` on the caller's own `Pid` via same-pid `erlang:apply/2`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on raised BEAM exception, encode failure,
    /// source-preserving [`DecodeFailure`], or cancellation.
    pub fn call_fun<F, Args, Resp>(&mut self, fun: &F, args: Args) -> Result<Resp, BifCallError>
    where
        F: BeamEncode,
        Args: BeamCohortEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        match self.call_fun_caught(fun, args)? {
            Ok(val) => Ok(val),
            Err(raised) => Err(BifCallError::from(raised)),
        }
    }

    /// Invokes a BEAM `fun` on the caller's own `Pid` via same-pid `erlang:apply/2`,
    /// returning caught BEAM exceptions as `Ok(Err(BeamRaised))`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on encode failure, source-preserving [`DecodeFailure`],
    /// or cancellation.
    pub fn call_fun_caught<F, Args, Resp>(
        &mut self,
        fun: &F,
        args: Args,
    ) -> Result<Result<Resp, BeamRaised>, BifCallError>
    where
        F: BeamEncode,
        Args: BeamCohortEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        #[cfg(all(
            unix,
            any(feature = "dev-reload", feature = "dev-reload-leaf"),
            any(debug_assertions, feature = "force-dev-reload")
        ))]
        if let BifFiberBackend::DevLeaf(bridge) = &mut self.backend {
            let (mod_atom, fun_atom, args_list) =
                dev_leaf_encode_call_fun_list(fun, &args, &bridge.meta)?;
            drop(args);
            return match bridge.park_step(PendingLeafStep::ApplyBeam {
                mod_atom,
                fun_atom,
                args_list,
                catch_exceptions: true,
            }) {
                DevLeafResumeVal::ApplyReturned(det) => {
                    dev_leaf_decode_reply_detailed(&det, &bridge.meta).map(Ok)
                }
                DevLeafResumeVal::ApplyRaised {
                    class_atom,
                    reason,
                    stacktrace,
                } => Ok(Err(dev_leaf_raised(
                    class_atom,
                    &reason,
                    &stacktrace,
                    &bridge.meta,
                ))),
                _ => Err(BifCallError::Cancelled),
            };
        }
        let pack = self.pack_call_fun(fun, &args)?;
        drop(args);
        match self.apply_pack_caught("erlang", "apply", pack)? {
            Ok(slab) => match &self.backend {
                BifFiberBackend::Host { host, .. } => host.decode_slab_detailed(slab).map(Ok),
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                BifFiberBackend::DevLeaf(_) => Err(BifCallError::Cancelled),
            },
            Err(raised) => Ok(Err(raised)),
        }
    }

    /// Performs a synchronous cooperative OTP `$gen_call` using the shard's
    /// `CallWait` (`[alias | Ref]` + `{Ref, Reply}` + post-timeout drain) without
    /// consuming unrelated mailbox messages.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on timeout, `calling_self`, `ServerDown`, codec
    /// failure, destination mismatch, or cancellation.
    pub fn call<Req>(
        &mut self,
        dest: impl Into<ProcessDest>,
        req: Req,
        timeout: Duration,
    ) -> Result<Req::Reply, BifCallError>
    where
        Req: Request,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        let dst = dest.into();
        #[cfg(all(
            unix,
            any(feature = "dev-reload", feature = "dev-reload-leaf"),
            any(debug_assertions, feature = "force-dev-reload")
        ))]
        if let BifFiberBackend::DevLeaf(bridge) = &mut self.backend {
            let foreign_pid = dev_leaf_dest_foreign_pid(&dst);
            let dest_det = dev_leaf_encode_dest(&dst, &bridge.meta)
                .map_err(|err| BifCallError::from(CallError::Encode(err)))?;
            let req_det = dev_leaf_encode_value(&req, &bridge.meta)
                .map_err(|err| BifCallError::from(CallError::Encode(err)))?;
            let res = bridge.park_step(PendingLeafStep::CallGen {
                dest: dest_det,
                req: req_det,
                timeout_ms: (timeout != Duration::MAX).then(|| duration_to_ms_ceil(timeout)),
            });
            return map_call_resume::<Req::Reply>(res, &bridge.meta, foreign_pid);
        }
        let (fiber_dest, req_slab, deadline) = match &self.backend {
            BifFiberBackend::Host { fiber, host } => {
                let deadline = host.call_deadline(timeout);
                host.check_send_surface()?;
                host.check_dest_owner(&dst)
                    .map_err(|err| BifCallError::from(CallError::Destination(err)))?;
                let normalized = match dst.0 {
                    ProcessDestRepr::Handle(handle) => ProcessDest::raw_pid(handle.raw_pid()),
                    other => ProcessDest(other),
                };
                let slab = fiber
                    .encode_slab(&req)
                    .map_err(|err| BifCallError::from(CallError::Encode(err)))?;
                (normalized.into_fiber_dest(), slab, deadline)
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => return Err(BifCallError::Cancelled),
        };
        match &mut self.backend {
            BifFiberBackend::Host { fiber, host } => {
                match fiber.park_reentrant(FiberDesire::Call {
                    dest: fiber_dest,
                    req: Box::new(req_slab),
                    deadline,
                }) {
                    Some(FiberResume::CallResult(Ok(reply_slab))) => {
                        match host.decode_slab::<Req::Reply>(&reply_slab) {
                            Ok(val) => Ok(val),
                            Err(err) => Err(BifCallError::from(CallError::decode(
                                host.owned_term_from_slab(*reply_slab),
                                err,
                            ))),
                        }
                    }
                    Some(FiberResume::CallResult(Err(FiberCallError::Timeout))) => {
                        Err(BifCallError::from(CallError::Timeout))
                    }
                    Some(FiberResume::CallResult(Err(FiberCallError::CallingSelf))) => {
                        Err(BifCallError::from(CallError::CallingSelf))
                    }
                    Some(FiberResume::CallResult(Err(FiberCallError::ServerDown(reason)))) => {
                        Err(BifCallError::from(CallError::ServerDown(reason)))
                    }
                    Some(FiberResume::CallResult(Err(FiberCallError::ForeignProcessHandle {
                        pid,
                    }))) => Err(BifCallError::from(CallError::Destination(
                        NodeDestError::ForeignProcessHandle { pid },
                    ))),
                    Some(FiberResume::CallResult(Err(FiberCallError::Encode(e)))) => {
                        Err(BifCallError::from(CallError::Encode(e)))
                    }
                    Some(FiberResume::CallResult(Err(FiberCallError::Decode(e)))) => {
                        Err(BifCallError::Decode(e))
                    }
                    Some(FiberResume::CallResult(Err(FiberCallError::VmStopped)))
                    | Some(_)
                    | None => Err(BifCallError::Cancelled),
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => Err(BifCallError::Cancelled),
        }
    }

    /// Sends a fire-and-forget message synchronously in FIFO order. Sends to a
    /// dead PID succeed silently as in OTP.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on unregistered name, encode failure, destination
    /// error, or cancellation.
    pub fn send<M: BeamEncode>(
        &mut self,
        dest: impl Into<ProcessDest>,
        msg: M,
    ) -> Result<(), BifCallError> {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        let dst = dest.into();
        #[cfg(all(
            unix,
            any(feature = "dev-reload", feature = "dev-reload-leaf"),
            any(debug_assertions, feature = "force-dev-reload")
        ))]
        if let BifFiberBackend::DevLeaf(bridge) = &self.backend {
            return dev_leaf_send_sync(&dst, &msg, &bridge.meta);
        }
        let named_for_err = match &dst.0 {
            ProcessDestRepr::Named(name) => Some(name.clone()),
            _ => None,
        };
        let (fiber_dest, payload_slab) = match &self.backend {
            BifFiberBackend::Host { fiber, host } => {
                host.check_send_surface()?;
                match host.send_route(&dst).map_err(BifCallError::from)? {
                    SendRoute::Dropped => return Ok(()),
                    SendRoute::Local(_) | SendRoute::Remote(_) => {}
                }
                let normalized = match dst.0 {
                    ProcessDestRepr::Handle(handle) => ProcessDest::raw_pid(handle.raw_pid()),
                    other => ProcessDest(other),
                };
                let slab = fiber
                    .encode_slab(&msg)
                    .map_err(|e| BifCallError::from(SendError::Encode(e)))?;
                (normalized.into_fiber_dest(), slab)
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => return Err(BifCallError::Cancelled),
        };
        match &mut self.backend {
            BifFiberBackend::Host { fiber, .. } => match fiber.park_reentrant(FiberDesire::Send {
                dest: fiber_dest,
                payload: Box::new(payload_slab),
            }) {
                Some(FiberResume::SendResult(Ok(()))) => Ok(()),
                Some(FiberResume::SendResult(Err(FiberSendError::NoProc))) => {
                    if let Some(name) = named_for_err {
                        Err(BifCallError::from(SendError::NotRegistered {
                            name: Atom::from_utf8(name.as_bytes())
                                .unwrap_or_else(|_| Atom::known("undefined")),
                        }))
                    } else {
                        Ok(())
                    }
                }
                Some(FiberResume::SendResult(Err(FiberSendError::ForeignProcessHandle {
                    pid,
                }))) => Err(BifCallError::from(SendError::Destination(
                    NodeDestError::ForeignProcessHandle { pid },
                ))),
                Some(FiberResume::SendResult(Err(FiberSendError::RemoteUnsupported { pid }))) => {
                    Err(BifCallError::from(SendError::Destination(
                        NodeDestError::RemotePidUnsupported { pid },
                    )))
                }
                Some(FiberResume::SendResult(Err(FiberSendError::Encode(e)))) => {
                    Err(BifCallError::from(SendError::Encode(e)))
                }
                Some(FiberResume::SendResult(Err(FiberSendError::TimerWorkerSpawn(s)))) => {
                    Err(BifCallError::Dispatch(s))
                }
                Some(FiberResume::SendResult(Err(FiberSendError::VmStopped))) | Some(_) | None => {
                    Err(BifCallError::Cancelled)
                }
            },
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => Err(BifCallError::Cancelled),
        }
    }

    /// Cooperatively parks the fiber for `duration` using `FiberStep::WaitSleep`
    /// on the shard's `LocalTimerWheel` (`TIMER_KIND_NATIVE_SLEEP`).
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError::Cancelled`] if the fiber is already cancelled.
    pub fn sleep(&mut self, duration: Duration) -> Result<(), BifCallError> {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        let delay_ms = duration_to_ms_ceil(duration);
        match &mut self.backend {
            BifFiberBackend::Host { fiber, .. } => {
                match fiber.park_reentrant(FiberDesire::Sleep { delay_ms }) {
                    Some(FiberResume::Slept) => Ok(()),
                    _ => Err(BifCallError::Cancelled),
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(bridge) => {
                match bridge.park_step(PendingLeafStep::Sleep { delay_ms }) {
                    DevLeafResumeVal::SleepFired => Ok(()),
                    _ => Err(BifCallError::Cancelled),
                }
            }
        }
    }

    /// Reads `key` from the calling process's dictionary using BEAM exact equality (`=:=`).
    ///
    /// Distinguishes an absent key (`Ok(None)`) from an explicitly stored
    /// `undefined` atom (`Ok(Some(undefined))`). Requires
    /// [`SandboxSurface::SupervisedActors`].
    ///
    /// # Errors
    ///
    /// Returns `Eval(EvalError::Undef)` (`erlang:get/1`) below
    /// `SandboxSurface::SupervisedActors`, or codec / cancellation errors.
    pub fn pdict_get<K, V>(&mut self, key: K) -> Result<Option<V>, BifCallError>
    where
        K: BeamEncode,
        V: for<'de> BeamDecode<'de>,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        #[cfg(all(
            unix,
            any(feature = "dev-reload", feature = "dev-reload-leaf"),
            any(debug_assertions, feature = "force-dev-reload")
        ))]
        if let BifFiberBackend::DevLeaf(bridge) = &mut self.backend {
            let key_det = dev_leaf_encode_value(&key, &bridge.meta).map_err(BifCallError::from)?;
            return match bridge.park_step(PendingLeafStep::PdictGet { key: key_det }) {
                DevLeafResumeVal::PdictValue(det) => {
                    dev_leaf_decode_detached::<V>(&det, &bridge.meta)
                        .map(Some)
                        .map_err(BifCallError::Decode)
                }
                DevLeafResumeVal::PdictAbsent => Ok(None),
                DevLeafResumeVal::ApplyRaised { .. } => Err(BifCallError::from(EvalError::Undef {
                    module: "erlang".to_owned(),
                    function: "get".to_owned(),
                    arity: 1,
                    hint: None,
                })),
                _ => Err(BifCallError::Cancelled),
            };
        }
        let key_slab = match &self.backend {
            BifFiberBackend::Host { fiber, host } => {
                host.check_pdict_surface("get", 1)?;
                fiber.encode_slab(&key).map_err(BifCallError::from)?
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => return Err(BifCallError::Cancelled),
        };
        match &mut self.backend {
            BifFiberBackend::Host { fiber, host } => {
                match fiber.park_reentrant(FiberDesire::PdictExact {
                    key: Box::new(key_slab),
                    value: None,
                }) {
                    Some(FiberResume::PdictValue(Some(slab))) => host
                        .decode_slab::<V>(&slab)
                        .map(Some)
                        .map_err(BifCallError::Decode),
                    Some(FiberResume::PdictValue(None)) => Ok(None),
                    _ => Err(BifCallError::Cancelled),
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => Err(BifCallError::Cancelled),
        }
    }

    /// Stores `key => val` in the calling process's dictionary using BEAM exact
    /// equality (`=:=`), returning the previous value (`Ok(None)` when absent).
    /// Requires [`SandboxSurface::SupervisedActors`].
    ///
    /// # Errors
    ///
    /// Returns `Eval(EvalError::Undef)` (`erlang:put/2`) below
    /// `SandboxSurface::SupervisedActors`, or codec / cancellation errors.
    pub fn pdict_put<K, V, Prev>(&mut self, key: K, val: V) -> Result<Option<Prev>, BifCallError>
    where
        K: BeamEncode,
        V: BeamEncode,
        Prev: for<'de> BeamDecode<'de>,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        #[cfg(all(
            unix,
            any(feature = "dev-reload", feature = "dev-reload-leaf"),
            any(debug_assertions, feature = "force-dev-reload")
        ))]
        if let BifFiberBackend::DevLeaf(bridge) = &mut self.backend {
            let key_det = dev_leaf_encode_value(&key, &bridge.meta).map_err(BifCallError::from)?;
            let val_det = dev_leaf_encode_value(&val, &bridge.meta).map_err(BifCallError::from)?;
            return match bridge.park_step(PendingLeafStep::PdictPut {
                key: key_det,
                val: val_det,
            }) {
                DevLeafResumeVal::PdictValue(prev) => {
                    dev_leaf_decode_detached::<Prev>(&prev, &bridge.meta)
                        .map(Some)
                        .map_err(BifCallError::Decode)
                }
                DevLeafResumeVal::PdictAbsent => Ok(None),
                DevLeafResumeVal::ApplyRaised { .. } => Err(BifCallError::from(EvalError::Undef {
                    module: "erlang".to_owned(),
                    function: "put".to_owned(),
                    arity: 2,
                    hint: None,
                })),
                _ => Err(BifCallError::Cancelled),
            };
        }
        let (key_slab, val_slab) = match &self.backend {
            BifFiberBackend::Host { fiber, host } => {
                host.check_pdict_surface("put", 2)?;
                let k = fiber.encode_slab(&key).map_err(BifCallError::from)?;
                let v = fiber.encode_slab(&val).map_err(BifCallError::from)?;
                (k, v)
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => return Err(BifCallError::Cancelled),
        };
        match &mut self.backend {
            BifFiberBackend::Host { fiber, host } => {
                match fiber.park_reentrant(FiberDesire::PdictExact {
                    key: Box::new(key_slab),
                    value: Some(Box::new(val_slab)),
                }) {
                    Some(FiberResume::PdictValue(Some(prev_slab))) => host
                        .decode_slab::<Prev>(&prev_slab)
                        .map(Some)
                        .map_err(BifCallError::Decode),
                    Some(FiberResume::PdictValue(None)) => Ok(None),
                    _ => Err(BifCallError::Cancelled),
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(_) => Err(BifCallError::Cancelled),
        }
    }
}

#[cfg(feature = "fiber")]
impl ImportArgumentEncoder for BifFiberCtx<'_> {
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError> {
        match &self.backend {
            BifFiberBackend::Host { host, .. } => {
                Ok(host.begin_import_args(arity, &self.local_node))
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(bridge) => {
                Ok(bridge.meta.begin_import_args(arity, &self.local_node))
            }
        }
    }

    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError> {
        match &self.backend {
            BifFiberBackend::Host { host, .. } => host.encode_import_arg(value, &self.local_node),
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifFiberBackend::DevLeaf(bridge) => {
                bridge.meta.encode_import_arg(value, &self.local_node)
            }
        }
    }
}

#[cfg(feature = "fiber")]
impl PrepareProcessImportHost for BifFiberCtx<'_> {}

#[cfg(feature = "fiber")]
impl FiberProcessImportHost for BifFiberCtx<'_> {
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
    ) -> Result<ImportReply, ImportError> {
        #[cfg(all(
            unix,
            any(feature = "dev-reload", feature = "dev-reload-leaf"),
            any(debug_assertions, feature = "force-dev-reload")
        ))]
        if let BifFiberBackend::DevLeaf(bridge) = &mut self.backend {
            if bridge.is_cancelled() {
                return Err(ImportError::VmStopped);
            }
            let (mod_atom, fun_atom) =
                dev_leaf_intern_mfa(registration.module, registration.function)
                    .map_err(dev_leaf_import_error)?;
            let args_list = dev_leaf_encode_import_pack_list(&args, &bridge.meta)?;
            return match bridge.park_step(PendingLeafStep::ApplyBeam {
                mod_atom,
                fun_atom,
                args_list,
                catch_exceptions: true,
            }) {
                DevLeafResumeVal::ApplyReturned(det) => {
                    dev_leaf_wrap_import_reply(&det, &bridge.meta)
                }
                DevLeafResumeVal::ApplyRaised {
                    class_atom,
                    reason,
                    stacktrace,
                } => Err(ImportError::Raised(
                    dev_leaf_raised(class_atom, &reason, &stacktrace, &bridge.meta).into(),
                )),
                _ => Err(ImportError::VmStopped),
            };
        }
        match self.apply_pack_caught(registration.module, registration.function, args) {
            Ok(Ok(slab)) => match &self.backend {
                BifFiberBackend::Host { host, .. } => {
                    let (local_node, creation) = host.local_identity();
                    Ok(ImportReply {
                        slab,
                        atoms: Arc::clone(&host.atoms),
                        resources: Some(Arc::clone(&host.resources)),
                        nodes: Some(Arc::clone(&host.nodes)),
                        local_node,
                        creation,
                    })
                }
                #[cfg(all(
                    unix,
                    any(feature = "dev-reload", feature = "dev-reload-leaf"),
                    any(debug_assertions, feature = "force-dev-reload")
                ))]
                BifFiberBackend::DevLeaf(_) => Err(ImportError::VmStopped),
            },
            Ok(Err(raised)) => Err(ImportError::Raised(raised.into())),
            Err(BifCallError::Cancelled) => Err(ImportError::VmStopped),
            Err(BifCallError::Eval(eval_err)) => match *eval_err {
                EvalError::Undef {
                    module,
                    function,
                    arity,
                    ..
                } => Err(ImportError::Undef {
                    module,
                    function,
                    arity,
                }),
                EvalError::Timeout => Err(ImportError::Timeout),
                EvalError::Unavailable => Err(ImportError::Unavailable),
                EvalError::Encode(e) => Err(ImportError::Encode(e)),
                other => Err(ImportError::Dispatch {
                    source: Box::new(BifCallError::Eval(Box::new(other))),
                }),
            },
            Err(BifCallError::Decode(e)) => Err(ImportError::Decode(e)),
            Err(BifCallError::ResultDecode(f)) => Err(ImportError::ResultDecode(*f)),
            Err(other) => Err(ImportError::Dispatch {
                source: Box::new(other),
            }),
        }
    }
}

// ============================================================================
// Branded Context 3: `BifThreadCtx<'inv>` (`!Send + !Sync + !Clone + !Copy`)
// ============================================================================

#[allow(clippy::large_enum_variant)]
enum BifThreadBackend {
    Host {
        raw_ctx: ThreadCtx,
        host: Arc<ReentrantBifHost>,
    },
    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    DevLeaf(DevLeafThreadBridge),
}

/// Branded, non-cloneable, thread-affine context passed to
/// `#[bif(typed, schedule = "thread")] fn` functions.
///
/// Runs on a dedicated OS worker thread guarded by `ThreadTierPool` while keeping
/// the caller's exact `Pid`, process dictionary, and mailbox intact.
/// `!Send + !Sync + !Clone + !Copy`, invariant in `'inv` so it cannot be moved
/// to another thread or unified with `'static`.
pub struct BifThreadCtx<'inv> {
    owner: CoreResourceOwner,
    local_node: Atom,
    backend: BifThreadBackend,
    _brand: InvBrand<'inv>,
    _not_send_sync: PhantomData<*const ()>,
}

impl<'inv> BifThreadCtx<'inv> {
    /// Constructs a lifetime-branded [`BifThreadCtx`] tied to a local `_brand` slot
    /// on the worker OS thread stack.
    #[doc(hidden)]
    #[must_use]
    pub fn new_branded(args: ThreadBifStartArgs, _brand: &'inv mut ()) -> Self {
        Self {
            owner: args.owner,
            local_node: args.local_node,
            backend: BifThreadBackend::Host {
                raw_ctx: args.raw_ctx,
                host: args.host,
            },
            _brand: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Constructs a lifetime-branded [`BifThreadCtx`] backed by the `dev_reload` leaf bridge.
    #[cfg(all(
        unix,
        any(feature = "dev-reload", feature = "dev-reload-leaf"),
        any(debug_assertions, feature = "force-dev-reload")
    ))]
    #[doc(hidden)]
    #[must_use]
    pub fn new_dev_leaf_branded(args: DevLeafThreadStartArgs, _brand: &'inv mut ()) -> Self {
        let local_node = args.bridge.meta.local_node.clone();
        Self {
            owner: args.owner,
            local_node,
            backend: BifThreadBackend::DevLeaf(args.bridge),
            _brand: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Returns the calling BEAM process's canonical [`Pid`].
    #[must_use]
    pub fn pid(&self) -> Pid {
        match &self.backend {
            BifThreadBackend::Host { raw_ctx, host } => host.raw_to_erly_pid(raw_ctx.pid()),
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => bridge.meta.pid(),
        }
    }

    /// The VM's `T` from [`VmExtensions`](dreamvm_core_bif::VmExtensions). `None` when there
    /// is none, when the VM has stopped, and in code `dreamvm dev` reloaded.
    #[must_use]
    pub fn extension<T: std::any::Any + Send + Sync>(&self) -> Option<Arc<T>> {
        self.try_extension().ok().flatten()
    }

    /// Like [`Self::extension`], but says why the VM's extensions are out of reach.
    ///
    /// # Errors
    ///
    /// [`ExtensionError::VmStopped`] once the VM has stopped, and
    /// [`ExtensionError::UnsupportedInDevReload`] in code `dreamvm dev` reloaded.
    pub fn try_extension<T: std::any::Any + Send + Sync>(
        &self,
    ) -> Result<Option<Arc<T>>, ExtensionError> {
        match &self.backend {
            BifThreadBackend::Host { host, .. } => host.code_server.current().extensions.try_get(),
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(_) => Err(ExtensionError::UnsupportedInDevReload),
        }
    }

    /// Borrows the calling `Pid`'s [`ResourceOwner`].
    ///
    /// `on_owner_down` hooks fire only when the calling `Pid` terminates (or on
    /// forced VM teardown), never when this reentrant BIF returns.
    #[must_use]
    pub const fn resource_owner(&self) -> &ResourceOwner {
        &self.owner
    }

    /// Returns `true` if the bridge has been closed (calling process exited,
    /// `erlang:hibernate/3` discarded its call stack, or VM stopped).
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        match &self.backend {
            BifThreadBackend::Host { raw_ctx, host } => {
                raw_ctx.is_cancelled()
                    || host.stopped.load(Ordering::Acquire)
                    || !host.dir.is_alive(raw_ctx.pid())
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => bridge.meta.is_host_cancelled(),
        }
    }

    /// Calls `module:function(args)` on the caller's own `Pid`, blocking this
    /// worker thread until the scheduler finishes the BEAM call.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on invalid MFA name, raised BEAM exception, codec
    /// failure, or cancellation.
    pub fn apply<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<Resp, BifCallError>
    where
        A: BeamEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        match self.apply_caught(module, function, args)? {
            Ok(val) => Ok(val),
            Err(raised) => Err(BifCallError::from(raised)),
        }
    }

    /// Calls `module:function(args)` on the caller's own `Pid`, returning any
    /// caught BEAM exception as `Ok(Err(BeamRaised))`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on invalid MFA name, codec failure, or cancellation.
    pub fn apply_caught<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<Result<Resp, BeamRaised>, BifCallError>
    where
        A: BeamEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        match &self.backend {
            BifThreadBackend::Host { raw_ctx, host } => {
                let (m, f, det_args) = host.encode_slice_detached(module, function, args)?;
                match raw_ctx
                    .apply_beam(m, f, det_args, true)
                    .ok_or(BifCallError::Cancelled)?
                {
                    Ok(det) => host.decode_reply(&det).map(Ok),
                    Err(caught) => Ok(Err(host.raised_from_caught(&caught))),
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => {
                let (mod_atom, fun_atom) = dev_leaf_intern_mfa(module, function)?;
                let args_list = dev_leaf_encode_slice_list(args, &bridge.meta)
                    .map_err(|e| BifCallError::from(EvalError::Encode(e)))?;
                match bridge.apply_raw(mod_atom, fun_atom, args_list)? {
                    Ok(det) => dev_leaf_decode_reply(&det, &bridge.meta).map(Ok),
                    Err(raised) => Ok(Err(raised)),
                }
            }
        }
    }

    /// Calls `target` (`M:F/A`) on the caller's own `Pid` with a heterogeneous
    /// [`BeamCohortEncode`] tuple, checking `Args::ARITY == target.arity` before
    /// encoding and returning caught BEAM exceptions as `Ok(Err(BeamRaised))`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on arity mismatch, encode failure, source-preserving
    /// [`DecodeFailure`], or cancellation.
    pub fn apply_typed_caught<Resp, Args>(
        &mut self,
        target: impl Borrow<Mfa>,
        args: Args,
    ) -> Result<Result<Resp, BeamRaised>, BifCallError>
    where
        Args: BeamCohortEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        let mfa = target.borrow();
        if Args::ARITY != mfa.arity as usize {
            return Err(BifCallError::from(EvalError::ArityMismatch {
                module: mfa.module.as_str().to_owned(),
                function: mfa.function.as_str().to_owned(),
                expected: mfa.arity,
                got: Args::ARITY as u32,
            }));
        }
        match &self.backend {
            BifThreadBackend::Host { raw_ctx, host } => {
                let det_args = host
                    .encode_cohort_detached(&args)
                    .map_err(|e| BifCallError::from(EvalError::Encode(e)))?;
                drop(args);
                match raw_ctx
                    .apply_beam(
                        mfa.module.as_str().to_owned(),
                        mfa.function.as_str().to_owned(),
                        det_args,
                        true,
                    )
                    .ok_or(BifCallError::Cancelled)?
                {
                    Ok(det) => host.decode_reply_detailed(&det).map(Ok),
                    Err(caught) => Ok(Err(host.raised_from_caught(&caught))),
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => {
                let (mod_atom, fun_atom) =
                    dev_leaf_intern_mfa(mfa.module.as_str(), mfa.function.as_str())?;
                let args_list = dev_leaf_encode_cohort_list(&args, &bridge.meta)
                    .map_err(|e| BifCallError::from(EvalError::Encode(e)))?;
                drop(args);
                match bridge.apply_raw(mod_atom, fun_atom, args_list)? {
                    Ok(det) => dev_leaf_decode_reply_detailed(&det, &bridge.meta).map(Ok),
                    Err(raised) => Ok(Err(raised)),
                }
            }
        }
    }

    /// Invokes a BEAM `fun` on the caller's own `Pid` via same-pid `erlang:apply/2`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on raised BEAM exception, encode failure,
    /// source-preserving [`DecodeFailure`], or cancellation.
    pub fn call_fun<F, Args, Resp>(&mut self, fun: &F, args: Args) -> Result<Resp, BifCallError>
    where
        F: BeamEncode,
        Args: BeamCohortEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        match self.call_fun_caught(fun, args)? {
            Ok(val) => Ok(val),
            Err(raised) => Err(BifCallError::from(raised)),
        }
    }

    /// Invokes a BEAM `fun` on the caller's own `Pid` via same-pid `erlang:apply/2`,
    /// returning caught BEAM exceptions as `Ok(Err(BeamRaised))`.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on encode failure, source-preserving [`DecodeFailure`],
    /// or cancellation.
    pub fn call_fun_caught<F, Args, Resp>(
        &mut self,
        fun: &F,
        args: Args,
    ) -> Result<Result<Resp, BeamRaised>, BifCallError>
    where
        F: BeamEncode,
        Args: BeamCohortEncode,
        Resp: for<'de> BeamDecode<'de>,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        match &self.backend {
            BifThreadBackend::Host { raw_ctx, host } => {
                let det_args = host.encode_call_fun_args(fun, &args)?;
                drop(args);
                match raw_ctx
                    .apply_beam("erlang".to_owned(), "apply".to_owned(), det_args, true)
                    .ok_or(BifCallError::Cancelled)?
                {
                    Ok(det) => host.decode_reply_detailed(&det).map(Ok),
                    Err(caught) => Ok(Err(host.raised_from_caught(&caught))),
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => {
                let (mod_atom, fun_atom, args_list) =
                    dev_leaf_encode_call_fun_list(fun, &args, &bridge.meta)?;
                drop(args);
                match bridge.apply_raw(mod_atom, fun_atom, args_list)? {
                    Ok(det) => dev_leaf_decode_reply_detailed(&det, &bridge.meta).map(Ok),
                    Err(raised) => Ok(Err(raised)),
                }
            }
        }
    }

    /// Performs a synchronous OTP `$gen_call` using the shard's `CallWait`
    /// (`[alias | Ref]` + `{Ref, Reply}` + post-timeout drain) without disturbing
    /// unread mailbox messages.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on timeout, `calling_self`, `ServerDown`, codec
    /// failure, destination mismatch, or cancellation.
    pub fn call<Req>(
        &mut self,
        dest: impl Into<ProcessDest>,
        req: Req,
        timeout: Duration,
    ) -> Result<Req::Reply, BifCallError>
    where
        Req: Request,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        let dst = dest.into();
        match &self.backend {
            BifThreadBackend::Host { raw_ctx, host } => {
                host.check_send_surface()?;
                host.check_dest_owner(&dst)
                    .map_err(|err| BifCallError::from(CallError::Destination(err)))?;
                let Some(target_raw) = host.resolve_dest(&dst) else {
                    return Err(BifCallError::from(CallError::noproc()));
                };
                if target_raw == raw_ctx.pid() {
                    return Err(BifCallError::from(CallError::CallingSelf));
                }
                let deadline = host.call_deadline(timeout);
                let req_det = host
                    .encode_detached(&req)
                    .map_err(|err| BifCallError::from(CallError::Encode(err)))?;
                match raw_ctx.call_gen_server(target_raw, req_det, deadline) {
                    Some(CallWaitOutcome::Reply(reply)) => {
                        host.decode_detached::<Req::Reply>(&reply).map_err(|err| {
                            BifCallError::from(CallError::decode(host.owned_term(&reply), err))
                        })
                    }
                    Some(CallWaitOutcome::Down(reason)) => Err(BifCallError::from(
                        CallError::ServerDown(host.owned_term(&reason)),
                    )),
                    Some(CallWaitOutcome::Timeout) => Err(BifCallError::from(CallError::Timeout)),
                    None => Err(BifCallError::Cancelled),
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => {
                let req_det = dev_leaf_encode_value(&req, &bridge.meta)
                    .map_err(|err| BifCallError::from(CallError::Encode(err)))?;
                let timeout_ms = (timeout != Duration::MAX).then(|| duration_to_ms_ceil(timeout));
                bridge.call_raw(&dst, req_det, timeout_ms)
            }
        }
    }

    /// Sends a fire-and-forget message synchronously in FIFO order. Sends to a
    /// dead PID succeed silently as in OTP.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError`] on unregistered name, encode failure, destination
    /// error, or cancellation.
    pub fn send<M: BeamEncode>(
        &mut self,
        dest: impl Into<ProcessDest>,
        msg: M,
    ) -> Result<(), BifCallError> {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        let dst = dest.into();
        match &self.backend {
            BifThreadBackend::Host { raw_ctx, host } => {
                host.check_send_surface()?;
                match host.send_route(&dst).map_err(BifCallError::from)? {
                    SendRoute::Dropped => Ok(()),
                    SendRoute::Local(to) => {
                        let payload = host
                            .encode_detached(&msg)
                            .map_err(|e| BifCallError::from(SendError::Encode(e)))?;
                        if raw_ctx.is_cancelled() || host.stopped.load(Ordering::Acquire) {
                            return Err(BifCallError::Cancelled);
                        }
                        raw_ctx.send(to, payload);
                        Ok(())
                    }
                    SendRoute::Remote(remote) => {
                        let payload = host
                            .encode_detached(&msg)
                            .map_err(|e| BifCallError::from(SendError::Encode(e)))?;
                        if raw_ctx.is_cancelled() || host.stopped.load(Ordering::Acquire) {
                            return Err(BifCallError::Cancelled);
                        }
                        host.send_remote(raw_ctx.pid(), &remote, &payload);
                        Ok(())
                    }
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => dev_leaf_send_sync(&dst, &msg, &bridge.meta),
        }
    }

    /// Sleeps up to `duration` on the worker's cancellable bridge condvar,
    /// returning `Err(BifCallError::Cancelled)` promptly when the bridge closes.
    ///
    /// # Errors
    ///
    /// Returns [`BifCallError::Cancelled`] if the calling process exits, discards
    /// its call stack via `erlang:hibernate/3`, or the VM stops during the sleep.
    pub fn sleep(&mut self, duration: Duration) -> Result<(), BifCallError> {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        match &self.backend {
            BifThreadBackend::Host { raw_ctx, .. } => {
                if raw_ctx.sleep_with_cancel(duration) {
                    Ok(())
                } else {
                    Err(BifCallError::Cancelled)
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => bridge.sleep_ms(duration_to_ms_ceil(duration)),
        }
    }

    /// Reads `key` from the calling process's dictionary using BEAM exact equality (`=:=`).
    ///
    /// Distinguishes an absent key (`Ok(None)`) from an explicitly stored
    /// `undefined` atom (`Ok(Some(undefined))`). Requires
    /// [`SandboxSurface::SupervisedActors`].
    ///
    /// # Errors
    ///
    /// Returns `Eval(EvalError::Undef)` (`erlang:get/1`) below
    /// `SandboxSurface::SupervisedActors`, or codec / cancellation errors.
    pub fn pdict_get<K, V>(&mut self, key: K) -> Result<Option<V>, BifCallError>
    where
        K: BeamEncode,
        V: for<'de> BeamDecode<'de>,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        match &self.backend {
            BifThreadBackend::Host { raw_ctx, host } => {
                host.check_pdict_surface("get", 1)?;
                let key_det = host.encode_detached(&key)?;
                let got = raw_ctx
                    .pdict_exact(key_det, None)
                    .ok_or(BifCallError::Cancelled)?;
                match got {
                    Some(det) => host
                        .decode_detached::<V>(&det)
                        .map(Some)
                        .map_err(BifCallError::Decode),
                    None => Ok(None),
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => {
                let key_det = dev_leaf_encode_value(&key, &bridge.meta)?;
                match bridge.pdict_get_raw(key_det)? {
                    Some(det) => dev_leaf_decode_detached::<V>(&det, &bridge.meta)
                        .map(Some)
                        .map_err(BifCallError::Decode),
                    None => Ok(None),
                }
            }
        }
    }

    /// Stores `key => val` in the calling process's dictionary using BEAM exact
    /// equality (`=:=`), returning the previous value (`Ok(None)` when absent).
    /// Requires [`SandboxSurface::SupervisedActors`].
    ///
    /// # Errors
    ///
    /// Returns `Eval(EvalError::Undef)` (`erlang:put/2`) below
    /// `SandboxSurface::SupervisedActors`, or codec / cancellation errors.
    pub fn pdict_put<K, V, Prev>(&mut self, key: K, val: V) -> Result<Option<Prev>, BifCallError>
    where
        K: BeamEncode,
        V: BeamEncode,
        Prev: for<'de> BeamDecode<'de>,
    {
        if self.is_cancelled() {
            return Err(BifCallError::Cancelled);
        }
        match &self.backend {
            BifThreadBackend::Host { raw_ctx, host } => {
                host.check_pdict_surface("put", 2)?;
                let key_det = host.encode_detached(&key)?;
                let val_det = host.encode_detached(&val)?;
                let prev = raw_ctx
                    .pdict_exact(key_det, Some(val_det))
                    .ok_or(BifCallError::Cancelled)?;
                match prev {
                    Some(det) => host
                        .decode_detached::<Prev>(&det)
                        .map(Some)
                        .map_err(BifCallError::Decode),
                    None => Ok(None),
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => {
                let key_det = dev_leaf_encode_value(&key, &bridge.meta)?;
                let val_det = dev_leaf_encode_value(&val, &bridge.meta)?;
                match bridge.pdict_put_raw(key_det, val_det)? {
                    Some(det) => dev_leaf_decode_detached::<Prev>(&det, &bridge.meta)
                        .map(Some)
                        .map_err(BifCallError::Decode),
                    None => Ok(None),
                }
            }
        }
    }
}

impl ImportArgumentEncoder for BifThreadCtx<'_> {
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError> {
        match &self.backend {
            BifThreadBackend::Host { host, .. } => {
                Ok(host.begin_import_args(arity, &self.local_node))
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => {
                Ok(bridge.meta.begin_import_args(arity, &self.local_node))
            }
        }
    }

    fn encode_import_arg<T: BeamEncode>(&self, value: &T) -> Result<DetachedTermSlab, ImportError> {
        match &self.backend {
            BifThreadBackend::Host { host, .. } => host.encode_import_arg(value, &self.local_node),
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => {
                bridge.meta.encode_import_arg(value, &self.local_node)
            }
        }
    }
}

impl PrepareProcessImportHost for BifThreadCtx<'_> {}

impl BlockingProcessImportHost for BifThreadCtx<'_> {
    fn invoke_process_import(
        &mut self,
        registration: &'static BeamModuleImportDeclaration,
        args: ImportArgPack,
    ) -> Result<ImportReply, ImportError> {
        if self.is_cancelled() {
            return Err(ImportError::VmStopped);
        }
        match &self.backend {
            BifThreadBackend::Host { raw_ctx, host } => {
                let det_args = import_pack_to_detached_terms(&args)
                    .map_err(|err| ImportError::Encode(err.into()))?;
                match raw_ctx
                    .apply_beam(
                        registration.module.to_owned(),
                        registration.function.to_owned(),
                        det_args,
                        true,
                    )
                    .ok_or(ImportError::VmStopped)?
                {
                    Ok(det) => host.wrap_import_reply(&det),
                    Err(caught) => {
                        Err(ImportError::Raised(host.raised_from_caught(&caught).into()))
                    }
                }
            }
            #[cfg(all(
                unix,
                any(feature = "dev-reload", feature = "dev-reload-leaf"),
                any(debug_assertions, feature = "force-dev-reload")
            ))]
            BifThreadBackend::DevLeaf(bridge) => {
                let (mod_atom, fun_atom) =
                    dev_leaf_intern_mfa(registration.module, registration.function)
                        .map_err(dev_leaf_import_error)?;
                let args_list = dev_leaf_encode_import_pack_list(&args, &bridge.meta)?;
                match bridge.apply_raw(mod_atom, fun_atom, args_list) {
                    Ok(Ok(det)) => dev_leaf_wrap_import_reply(&det, &bridge.meta),
                    Ok(Err(raised)) => Err(ImportError::Raised(raised.into())),
                    Err(err) => Err(dev_leaf_import_error(err)),
                }
            }
        }
    }
}

// ============================================================================
// Unit & Compile-Time Marker Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_nif::core_codec::TermSink;

    struct CustomRaiseErr;

    impl TypedBifRaiseError for CustomRaiseErr {
        fn into_bif_err(self) -> BifErr {
            BifErr::SystemLimit
        }
    }

    // Even when a custom raise error also implements `BeamEncode`, Tier-1 must win.
    impl BeamEncode for CustomRaiseErr {
        fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            Atom::known("should_not_encode").encode_beam(sink)
        }
    }

    struct DomainErr;

    impl BeamEncode for DomainErr {
        fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
            Atom::known("domain_fail").encode_beam(sink)
        }
    }

    #[test]
    #[allow(clippy::needless_borrow)]
    fn three_tier_autoref_lowering_dispatches_all_tiers() {
        let atoms = AtomTable::new();
        let resources = SharedColdResourceTable::new();

        // Tier 0: Result<u64, BifCallError> (Ok & Err(Raised) & Err(Call(Timeout)))
        let ok_call: Result<u64, BifCallError> = Ok(42);
        match (&&TypedBifOut::new(ok_call)).lower_reentrant_bif_ret(&atoms, &resources, None) {
            AsyncFunOutcome::Returned(DetachedTerm::Immediate(w)) => {
                assert_eq!(w, RawWord::small(42));
            }
            other => panic!("expected Returned(42), got {other:?}"),
        }

        let raised = BeamRaised {
            class: ExceptionClass::Throw,
            reason: OwnedTerm::from_atom(Atom::known("boom")),
            stacktrace: OwnedTerm::nil(),
        };
        let err_raised: Result<u64, BifCallError> = Err(BifCallError::from(raised));
        match (&&TypedBifOut::new(err_raised)).lower_reentrant_bif_ret(
            &atoms,
            &resources,
            Some("err_mod"),
        ) {
            AsyncFunOutcome::Raised {
                class_atom,
                reason,
                stacktrace: Some(DetachedTerm::Immediate(st)),
                error_info_module: None,
            } => {
                assert_eq!(class_atom, ATOM_THROW);
                assert_eq!(reason.as_atom(), atoms.lookup("boom"));
                assert_eq!(st, RawWord::nil());
            }
            other => panic!("expected verbatim Raised throw:boom with [], got {other:?}"),
        }

        let err_timeout: Result<u64, BifCallError> = Err(BifCallError::from(CallError::Timeout));
        match (&&TypedBifOut::new(err_timeout)).lower_reentrant_bif_ret(&atoms, &resources, None) {
            AsyncFunOutcome::Raised {
                class_atom,
                reason,
                stacktrace: None,
                error_info_module: None,
            } => {
                assert_eq!(class_atom, ATOM_EXIT);
                assert_eq!(reason.as_atom(), atoms.lookup("timeout"));
            }
            other => panic!("expected exit:timeout, got {other:?}"),
        }

        // Tier 1: Result<u64, BifErr> and Result<u64, CustomRaiseErr>
        let err_bif: Result<u64, BifErr> = Err(BifErr::BadArg);
        match (&&TypedBifOut::new(err_bif)).lower_reentrant_bif_ret(
            &atoms,
            &resources,
            Some("my_err_info"),
        ) {
            AsyncFunOutcome::Raised {
                class_atom,
                reason,
                stacktrace: None,
                error_info_module: Some("my_err_info"),
            } => {
                assert_eq!(class_atom, ATOM_ERROR);
                assert_eq!(reason.as_atom(), Some(ATOM_BADARG));
            }
            other => panic!("expected error:badarg with error_info_module, got {other:?}"),
        }

        let err_custom: Result<u64, CustomRaiseErr> = Err(CustomRaiseErr);
        match (&&TypedBifOut::new(err_custom)).lower_reentrant_bif_ret(&atoms, &resources, None) {
            AsyncFunOutcome::Raised {
                class_atom,
                reason,
                stacktrace: None,
                error_info_module: None,
            } => {
                assert_eq!(class_atom, ATOM_ERROR);
                assert_eq!(reason.as_atom(), atoms.lookup("system_limit"));
            }
            other => panic!("expected Tier-1 error:system_limit, got {other:?}"),
        }

        // Tier 2: Result<u64, DomainErr> encodes as {ok, _} | {error, domain_fail}, plus plain u64.
        let ok_domain: Result<u64, DomainErr> = Ok(7);
        match (&&TypedBifOut::new(ok_domain)).lower_reentrant_bif_ret(&atoms, &resources, None) {
            AsyncFunOutcome::Returned(det) => {
                let decoded: (Atom, u64) =
                    crate::core_host::homes::decode_from_detached(&det, &atoms, Some(&resources))
                        .expect("decode {ok, 7}");
                assert_eq!(decoded, (Atom::known("ok"), 7));
            }
            other => panic!("expected Returned({{ok, 7}}), got {other:?}"),
        }

        let err_domain: Result<u64, DomainErr> = Err(DomainErr);
        match (&&TypedBifOut::new(err_domain)).lower_reentrant_bif_ret(&atoms, &resources, None) {
            AsyncFunOutcome::Returned(det) => {
                let decoded: (Atom, Atom) =
                    crate::core_host::homes::decode_from_detached(&det, &atoms, Some(&resources))
                        .expect("decode {error, domain_fail}");
                assert_eq!(decoded, (Atom::known("error"), Atom::known("domain_fail")));
            }
            other => panic!("expected Returned({{error, domain_fail}}), got {other:?}"),
        }

        let plain: u64 = 99;
        match (&&TypedBifOut::new(plain)).lower_reentrant_bif_ret(&atoms, &resources, None) {
            AsyncFunOutcome::Returned(DetachedTerm::Immediate(w)) => {
                assert_eq!(w, RawWord::small(99));
            }
            other => panic!("expected Returned(99), got {other:?}"),
        }
    }

    #[test]
    fn bif_call_error_lowering_covers_otp_variants() {
        use std::error::Error as _;

        assert!(
            matches!(
                BifCallError::from(EvalError::Timeout)
                    .source()
                    .and_then(|s| s.downcast_ref::<EvalError>()),
                Some(EvalError::Timeout)
            ),
            "Box<EvalError> source must unwrap to &EvalError"
        );
        assert!(
            BifCallError::from(CallError::CallingSelf)
                .source()
                .and_then(|s| s.downcast_ref::<CallError>())
                .is_some(),
            "Box<CallError> source must unwrap to &CallError"
        );
        assert!(
            BifCallError::from(BeamRaised {
                class: ExceptionClass::Error,
                reason: OwnedTerm::from_atom(Atom::known("boom")),
                stacktrace: OwnedTerm::nil(),
            })
            .source()
            .and_then(|s| s.downcast_ref::<BeamRaised>())
            .is_some(),
            "Box<BeamRaised> source must unwrap to &BeamRaised"
        );

        let atoms = AtomTable::new();
        let resources = SharedColdResourceTable::new();

        let cases: Vec<(BifCallError, u32, &str, Option<&'static str>)> = vec![
            (
                BifCallError::from(CallError::CallingSelf),
                ATOM_EXIT,
                "calling_self",
                None,
            ),
            (
                BifCallError::from(CallError::ServerDown(OwnedTerm::from_atom(Atom::known(
                    "custom_down",
                )))),
                ATOM_EXIT,
                "custom_down",
                None,
            ),
            (
                BifCallError::from(EvalError::Timeout),
                ATOM_EXIT,
                "timeout",
                None,
            ),
            (
                BifCallError::from(EvalError::Undef {
                    module: "m".into(),
                    function: "f".into(),
                    arity: 1,
                    hint: None,
                }),
                ATOM_ERROR,
                "undef",
                Some("ei"),
            ),
            (
                BifCallError::from(SendError::NotRegistered {
                    name: Atom::known("missing"),
                }),
                ATOM_ERROR,
                "badarg",
                Some("ei"),
            ),
            (BifCallError::Cancelled, ATOM_EXIT, "cancelled", None),
            (
                BifCallError::from(CallError::Encode(CoreEncodeError::SystemLimit)),
                ATOM_ERROR,
                "system_limit",
                Some("ei"),
            ),
            (BifCallError::InvalidReply, ATOM_ERROR, "badarg", Some("ei")),
        ];

        for (err, expected_class, expected_reason, expected_ei) in cases {
            match err.into_async_fun_outcome(&atoms, &resources, Some("ei")) {
                AsyncFunOutcome::Raised {
                    class_atom,
                    reason,
                    stacktrace: None,
                    error_info_module,
                } => {
                    assert_eq!(class_atom, expected_class);
                    assert_eq!(reason.as_atom(), atoms.lookup(expected_reason));
                    assert_eq!(error_info_module, expected_ei);
                }
                other => panic!("unexpected outcome for {expected_reason}: {other:?}"),
            }
        }

        for (bif_err, expected_tag) in [(BifErr::BadMap, "badmap"), (BifErr::BadKey, "badkey")] {
            match BifCallError::Bif(bif_err).into_async_fun_outcome(&atoms, &resources, Some("ei"))
            {
                AsyncFunOutcome::Raised {
                    class_atom,
                    reason,
                    stacktrace: None,
                    error_info_module: Some("ei"),
                } => {
                    assert_eq!(class_atom, ATOM_ERROR);
                    let (tag, culprit): (Atom, Vec<u8>) =
                        crate::core_host::homes::decode_from_detached(&reason, &atoms, None)
                            .expect("decode {badmap|badkey, []}");
                    assert_eq!(tag.as_str(), expected_tag);
                    assert!(culprit.is_empty());
                }
                other => panic!("expected {{{expected_tag}, []}}, got {other:?}"),
            }
        }
    }

    #[test]
    fn context_auto_trait_and_branded_async_move_markers() {
        fn assert_send<T: Send>() {}
        fn assert_send_future<F: Future + Send + 'static>(_: F) {}

        // Positive marker: BifAsyncCtx is Send.
        assert_send::<BifAsyncCtx<'_>>();

        // Inherent-vs-trait method-resolution probe verifying negative auto traits.
        trait SyncProbe {
            fn is_sync(&self) -> bool {
                false
            }
        }
        trait SendProbe {
            fn is_send(&self) -> bool {
                false
            }
        }
        trait CloneProbe {
            fn is_clone(&self) -> bool {
                false
            }
        }

        struct Wrap<T: ?Sized>(PhantomData<T>);
        impl<T: Sync + ?Sized> Wrap<T> {
            fn is_sync(&self) -> bool {
                true
            }
        }
        impl<T: ?Sized> SyncProbe for Wrap<T> {}
        impl<T: Send + ?Sized> Wrap<T> {
            fn is_send(&self) -> bool {
                true
            }
        }
        impl<T: ?Sized> SendProbe for Wrap<T> {}
        impl<T: Clone> Wrap<T> {
            fn is_clone(&self) -> bool {
                true
            }
        }
        impl<T: ?Sized> CloneProbe for Wrap<T> {}

        // Sanity-check the probe on a known Send + Sync + Clone type.
        let control = Wrap::<u64>(PhantomData);
        assert!(control.is_send());
        assert!(control.is_sync());
        assert!(control.is_clone());

        let async_w = Wrap::<BifAsyncCtx<'static>>(PhantomData);
        assert!(async_w.is_send());
        assert!(!async_w.is_sync());
        assert!(!async_w.is_clone());

        let thread_w = Wrap::<BifThreadCtx<'static>>(PhantomData);
        assert!(!thread_w.is_send());
        assert!(!thread_w.is_sync());
        assert!(!thread_w.is_clone());

        #[cfg(feature = "fiber")]
        {
            let fiber_w = Wrap::<BifFiberCtx<'static>>(PhantomData);
            assert!(!fiber_w.is_send());
            assert!(!fiber_w.is_sync());
            assert!(!fiber_w.is_clone());
        }

        // Verify branded `async move` factory pattern produces a `Send + 'static` future
        // even when encoding a `!Sync` argument type.
        struct NotSyncArg(Cell<u64>);
        impl BeamEncode for NotSyncArg {
            fn encode_beam<S: TermSink>(&self, sink: &mut S) -> Result<RawWord, CoreEncodeError> {
                self.0.get().encode_beam(sink)
            }
        }

        async fn sample_user_fn(cx: &mut BifAsyncCtx<'_>, x: u64) -> Result<u64, BifCallError> {
            let arg = NotSyncArg(Cell::new(x));
            cx.apply("mod_a", "fun_b", &[arg]).await
        }

        let _make_async = |x: u64| {
            box_async_task(move |args: AsyncBifStartArgs| {
                Box::pin(async move {
                    let atoms = args.atoms();
                    let resources = args.resources();
                    let ret = {
                        let mut __brand = ();
                        let mut __cx = BifAsyncCtx::new_branded(args, &mut __brand);
                        sample_user_fn(&mut __cx, x).await
                    };
                    (&&TypedBifOut::new(ret)).lower_reentrant_bif_ret(&atoms, &resources, None)
                })
            })
        };
        let _make_fut = |args: AsyncBifStartArgs, x: u64| {
            let fut = async move {
                let mut __brand = ();
                let mut __cx = BifAsyncCtx::new_branded(args, &mut __brand);
                sample_user_fn(&mut __cx, x).await
            };
            assert_send_future(fut);
        };
        #[cfg(feature = "fiber")]
        {
            fn sample_fiber_fn(cx: &mut BifFiberCtx<'_>, x: u64) -> Result<u64, BifCallError> {
                let _ = cx.pid();
                Ok(x)
            }
            let _make_fiber = |x: u64| {
                box_fiber_task(move |args: FiberBifStartArgs<'_>| {
                    let atoms = args.atoms();
                    let resources = args.resources();
                    let ret = {
                        let mut __brand = ();
                        let mut __cx = BifFiberCtx::new_branded(args, &mut __brand);
                        sample_fiber_fn(&mut __cx, x)
                    };
                    (&&TypedBifOut::new(ret)).lower_reentrant_bif_ret(&atoms, &resources, None)
                })
            };
        }
        {
            fn sample_thread_fn(cx: &mut BifThreadCtx<'_>, x: u64) -> Result<u64, BifCallError> {
                let _ = cx.pid();
                Ok(x)
            }
            let _make_thread = |x: u64| {
                box_thread_task(move |args: ThreadBifStartArgs| {
                    let atoms = args.atoms();
                    let resources = args.resources();
                    let ret = {
                        let mut __brand = ();
                        let mut __cx = BifThreadCtx::new_branded(args, &mut __brand);
                        sample_thread_fn(&mut __cx, x)
                    };
                    (&&TypedBifOut::new(ret)).lower_reentrant_bif_ret(&atoms, &resources, None)
                })
            };
        }
    }

    #[test]
    fn panic_payload_truncates_utf8_and_contains_drop_panic() {
        struct DropPanics;
        impl Drop for DropPanics {
            fn drop(&mut self) {
                panic!("secondary panic inside payload Drop");
            }
        }

        let atoms = AtomTable::new();
        let wide = "あ".repeat(2000); // 6000 UTF-8 bytes (> 4096)
        let out = panic_payload_to_outcome(Box::new(wide), &atoms);
        match out {
            AsyncFunOutcome::Raised {
                class_atom,
                reason,
                stacktrace: None,
                error_info_module: None,
            } => {
                assert_eq!(class_atom, ATOM_ERROR);
                let (tag, msg): (Atom, dreamvm_nif::types::Bytes) =
                    crate::core_host::homes::decode_from_detached(&reason, &atoms, None)
                        .expect("decode {rust_panic, MsgBin}");
                assert_eq!(tag, Atom::known("rust_panic"));
                assert!(msg.as_slice().len() <= MAX_REENTRANT_PANIC_MSG_BYTES);
                assert!(core::str::from_utf8(msg.as_slice()).is_ok());
            }
            other => panic!("expected Raised rust_panic, got {other:?}"),
        }

        let out2 = panic_payload_to_outcome(Box::new(DropPanics), &atoms);
        assert!(
            matches!(out2, AsyncFunOutcome::Raised { class_atom, .. } if class_atom == ATOM_ERROR)
        );

        let mut slot = Some(DropPanics);
        drop_reentrant_arg_caught(&mut slot);
        assert!(slot.is_none());
    }
}
