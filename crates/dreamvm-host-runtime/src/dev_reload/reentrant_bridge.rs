#![forbid(unsafe_code)]

//! Safe host and leaf state machines for the `dev_reload` 3-op C-ABI (`#![forbid(unsafe_code)]`).
//!
//! All raw-pointer reads, writes, and the five `unsafe extern "C" fn` entrypoints are confined to
//! the narrow audited sibling module [`super::reentrant_ffi`] (`< 200` LOC). Every opaque handle
//! crossing the boundary (`Async`/`Fiber`/`Thread` state, `DevOwnedSlab`, `DevWaker`,
//! `CoreResourceOwner`, and `HostOpsCtx`) is validated through safe monotonic token tables.

use core::ffi::c_void;
use core::future::Future;
use core::mem::{offset_of, size_of};
use core::pin::Pin;
use core::ptr::{self, null, null_mut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core::task::{Context, Poll, Waker};
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError, RwLock};
use std::task::Wake;
use std::time::Duration;

use dreamvm_core_actor::{
    AsyncFunOutcome, AsyncHandle, CallDeadline, CallWaitErr, CallWaitOutcome, DetachedTerm,
    ProcessSlab, SlabCustody, ThreadCtx,
};
#[cfg(feature = "fiber")]
use dreamvm_core_actor::{BoundaryOutcome, FiberCoroutine, FiberCtx, FiberStep, SentTo};
use dreamvm_core_bif::dev_abi::{
    DEV_ABI_SCHEMA_VERSION, DevBinView, DevColdEntry, DevDropFn, DevHostOps, DevOwnedSlab,
    DevReentrantBifRegistration, DevResumeFn, DevResumeIn, DevResumeKind, DevSlabView, DevStartEnv,
    DevStartFn, DevStartMode, DevStartOut, DevStaticStr, DevStatus, DevStepKind, DevStepOut,
    DevTurnView, DevWaker,
};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::{
    BIF_RAW, BifErr, BifVal, CoreBifEnv, PreparedReentrantBox, ReentrantBifSchedule,
    ReentrantStartErr, ReentrantStartOutcome,
};
use dreamvm_core_heap::binary::alloc_binary_raw;
use dreamvm_core_heap::cold_resources::{ColdHandleId, ColdKind, SharedColdResourceTable};
use dreamvm_core_heap::quota::IsolateQuotaAccount;
use dreamvm_core_heap::region::{
    OffHeapBinTable, RegionOwner, TrackedBinBox, decode_header_layout, try_alloc_tracked_bin_box,
};
use dreamvm_core_heap::{OriginAlloc, ProcWordVec, Processes};
use dreamvm_core_word::erly_bridge::{intern_atom_checked, local_raw_word_to_erly_pid};
use dreamvm_core_word::{
    ATOM_BADARG, ATOM_ERROR, ATOM_UNDEF, AtomTable, HDR_COLD_HANDLE, HDR_FLATMAP, HDR_HEAP_BIN,
    HDR_MATCH_CTX, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, HDR_TUPLE, HeaderWord, IMM_ATOM_TAG,
    IMM_BYTE_MASK, IMM_EMPTY_TUPLE_TAG, IMM_NIL_TAG, IMM_PID_TAG, IMM_PORT_TAG, NodeIdentityTable,
    RawWord, SPACE_DETACHED, SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_HEADER, TAG_IMM, TAG_MASK,
    TAG_OVERFLOW, TAG_SMALL, TAG_TUPLE,
};
#[cfg(feature = "fiber")]
use dreamvm_fiber::{
    Fiber as RawFiber, FiberBuild, FiberDesire, FiberHostContext, FiberResume, FiberStepOutcome,
    FiberTerminal, PinnedCoroutine,
};
use dreamvm_nif::core_codec::{
    BeamDecode, BeamEncode, CoreDecodeError, CoreEncodeError, DecodeFailure, EvalArgs, HeapMutSink,
    OwnedTerm, TurnByteScratch, TurnDecoder, encode_to_detached_slab_with_node,
    with_encoded_eval_args,
};
use dreamvm_nif::imports::{
    ImportArgBuilder, ImportArgPack, ImportError, ImportReply, encode_arg_with_vm_tables,
};
use dreamvm_nif::types::Bytes;
use dreamvm_resources::CaughtDispatch;
use dreamvm_resources::core_resource::{CoreResourceOwner, with_core_resource_owner};
use erly_symbols::{Atom, Pid};

#[cfg(feature = "fiber")]
use crate::core_host::homes::local_pid;
use crate::core_host::homes::{ProcessDest, ProcessDestRepr, SendRoute, slab_to_detached_term};
use crate::dev_reload::reentrant_ffi as ffi;
use crate::errors::{CallError, NodeDestError, SendError};
use crate::reentrant_bif::{
    AsyncBifStartArgs, BeamRaised, BifCallError, MAX_REENTRANT_PANIC_MSG_BYTES, ReentrantBifHost,
    ThreadBifStartArgs, bif_err_reason_detached, box_async_task, box_thread_task,
    dispose_panic_payload, exception_class_from_atom, extract_and_dispose_panic,
    panic_message_to_outcome, truncate_utf8_bytes, try_reserve_binary_bytes,
    try_reserve_encode_bytes, validate_mfa_names, with_host_quota,
};
#[cfg(feature = "fiber")]
use crate::reentrant_bif::{FiberStackQuotaGuard, box_fiber_coro_task};
use crate::sdk::EvalError;

const _: () = {
    assert!(offset_of!(DevReentrantBifRegistration, struct_size) == 0);
    assert!(offset_of!(DevStartEnv, struct_size) == 0);
    assert!(offset_of!(DevHostOps, struct_size) == 0);
};

/// Concise type aliases shared exclusively with the sibling audited FFI seam (`reentrant_ffi.rs`).
pub(super) mod ffi_types {
    pub(in crate::dev_reload) use dreamvm_core_bif::dev_abi::{
        DEV_ABI_SCHEMA_VERSION as SCHEMA_V, DevBinView, DevColdEntry, DevHostOps as Ops,
        DevOwnedSlab as Owned, DevReentrantBifRegistration as Reg, DevResumeIn as ResIn,
        DevSlabView as View, DevStartEnv as Env, DevStartOut as Out, DevStaticStr as Str,
        DevStatus, DevStepOut as Step, DevTurnView as Turn,
    };
    pub(in crate::dev_reload) use dreamvm_core_heap::cold_resources::SharedColdResourceTable as ColdTab;
    pub(in crate::dev_reload) use dreamvm_resources::core_resource::CoreResourceOwner;

    pub(in crate::dev_reload) use super::{HostOpsCtx as HCtx, PinnedDevSlab as PSlab};
    pub(in crate::dev_reload) type Ctx = *mut core::ffi::c_void;
    pub(in crate::dev_reload) type Tabs<'a> = (
        &'a dreamvm_core_word::AtomTable,
        Option<&'a dreamvm_core_word::NodeIdentityTable>,
        &'a ColdTab,
    );
    pub(in crate::dev_reload) const MAX_SLICE: usize = isize::MAX as usize;
}

/// Subcodes carried in `DevResumeIn::exc_class_atom` when `kind == CallDown`.
const CALL_DOWN_REASON: u32 = 0;
const CALL_DOWN_SELF: u32 = 1;
const CALL_DOWN_UNDEF: u32 = 2;
const CALL_DOWN_FOREIGN: u32 = 3;

/// `DevStepOut::flags` bit on `Pending`/`Yield` signalling that the leaf dropped its
/// previously emitted in-flight host operation (e.g. losing branch of `select!`).
const STEP_FLAG_CANCELLED_OP: u32 = 1 << 0;

/// Resume schedule tags passed to `ffi::leaf_resume::<KIND>`.
const LEAF_KIND_ASYNC: u8 = 0;
#[cfg(feature = "fiber")]
const LEAF_KIND_FIBER: u8 = 1;
const LEAF_KIND_THREAD: u8 = 2;

/// Upper bound on proper-list traversal when unpacking `ApplyBeam` arguments.
const MAX_DEV_LIST_LEN: usize = 1_048_576;
/// Upper bound on `DevSlabView::words_len` accepted across the boundary (`128 MiB`).
const MAX_DEV_SLAB_WORDS: usize = 16 * 1024 * 1024;

/// Unique top-4-bit handle table tags preventing cross-type token confusion.
const TOK_TAG_SHIFT: u32 = usize::BITS - 4;
const TOK_SEQ_MASK: usize = (1usize << TOK_TAG_SHIFT) - 1;
const TOK_TAG_SLAB: usize = 1;
const TOK_TAG_WAKER: usize = 2;
const TOK_TAG_ASYNC: usize = 3;
#[cfg(feature = "fiber")]
const TOK_TAG_FIBER: usize = 4;
const TOK_TAG_THREAD: usize = 5;

// ============================================================================
// Safe Panic Containment, Scope Guards & Monotonic Handle / State Tables
// ============================================================================

struct ScopeGuard<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> Drop for ScopeGuard<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

pub(super) fn defer<F: FnOnce()>(f: F) -> impl Drop {
    ScopeGuard(Some(f))
}

pub(super) fn c_guard<R>(f: impl FnOnce() -> R, on_panic: impl FnOnce(String) -> R) -> R {
    let _caught = CaughtDispatch::new();
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|p| on_panic(extract_and_dispose_panic(p)))
}

static NEXT_HOST_CTX_TOK: AtomicUsize = AtomicUsize::new(1);

pub(super) fn next_host_token() -> usize {
    NEXT_HOST_CTX_TOK
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
            Some(if n == usize::MAX { 1 } else { n + 1 })
        })
        .unwrap_or(1)
}

pub(super) fn pop_ctx(
    stack: &mut Vec<(usize, *mut c_void)>,
    tok: usize,
) -> Option<(usize, *mut c_void)> {
    stack
        .iter()
        .rposition(|(t, _)| *t == tok)
        .map(|i| stack.remove(i))
}

struct HandleTableInner<T> {
    next: usize,
    map: HashMap<usize, T>,
}

struct HandleTable<T, const TAG: usize>(Mutex<HandleTableInner<T>>);

impl<T, const TAG: usize> HandleTable<T, TAG> {
    fn new() -> Self {
        Self(Mutex::new(HandleTableInner {
            next: 1,
            map: HashMap::new(),
        }))
    }

    fn has_tag(tok: usize) -> bool {
        tok != 0 && (tok >> TOK_TAG_SHIFT) == TAG
    }

    fn alloc_token(inner: &mut HandleTableInner<T>) -> Option<usize> {
        for _ in 0..1024 {
            let seq = inner.next;
            inner.next = if seq >= TOK_SEQ_MASK { 1 } else { seq + 1 };
            let tok = (TAG << TOK_TAG_SHIFT) | seq;
            if tok != 0 && !inner.map.contains_key(&tok) {
                return Some(tok);
            }
        }
        None
    }

    fn try_insert(&self, val: T) -> Result<usize, DevStatus> {
        let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        g.map.try_reserve(1).map_err(|_| DevStatus::OutOfMemory)?;
        let tok = Self::alloc_token(&mut g).ok_or(DevStatus::SystemLimit)?;
        g.map.insert(tok, val);
        Ok(tok)
    }

    fn remove(&self, tok: usize) -> Option<T> {
        if !Self::has_tag(tok) {
            return None;
        }
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map
            .remove(&tok)
    }

    fn get_cloned(&self, tok: usize) -> Option<T>
    where
        T: Clone,
    {
        if !Self::has_tag(tok) {
            return None;
        }
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .map
            .get(&tok)
            .cloned()
    }
}

enum StateSlot<T> {
    Idle(T),
    Busy { drop_requested: bool },
}

struct StateTable<T, const TAG: usize>(Mutex<HandleTableInner<StateSlot<T>>>);

impl<T, const TAG: usize> StateTable<T, TAG> {
    fn new() -> Self {
        Self(Mutex::new(HandleTableInner {
            next: 1,
            map: HashMap::new(),
        }))
    }

    fn has_tag(tok: usize) -> bool {
        tok != 0 && (tok >> TOK_TAG_SHIFT) == TAG
    }

    fn try_insert(&self, val: T) -> Result<usize, DevStatus> {
        let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        g.map.try_reserve(1).map_err(|_| DevStatus::OutOfMemory)?;
        let tok =
            HandleTable::<StateSlot<T>, TAG>::alloc_token(&mut g).ok_or(DevStatus::SystemLimit)?;
        g.map.insert(tok, StateSlot::Idle(val));
        Ok(tok)
    }

    fn checkout(&self, tok: usize) -> Result<T, DevStatus> {
        if !Self::has_tag(tok) {
            return Err(DevStatus::AbiError);
        }
        let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(slot) = g.map.get_mut(&tok) else {
            return Err(DevStatus::AbiError);
        };
        match core::mem::replace(
            slot,
            StateSlot::Busy {
                drop_requested: false,
            },
        ) {
            StateSlot::Idle(val) => Ok(val),
            StateSlot::Busy { drop_requested } => {
                *slot = StateSlot::Busy { drop_requested };
                Err(DevStatus::InvalidState)
            }
        }
    }

    fn checkin(&self, tok: usize, val: T) {
        let deferred_drop = {
            let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            match g.map.get_mut(&tok) {
                Some(StateSlot::Busy {
                    drop_requested: true,
                }) => {
                    g.map.remove(&tok);
                    Some(val)
                }
                Some(slot @ StateSlot::Busy { .. }) => {
                    *slot = StateSlot::Idle(val);
                    None
                }
                _ => Some(val),
            }
        };
        if let Some(dead) = deferred_drop
            && let Err(p) = catch_unwind(AssertUnwindSafe(move || drop(dead)))
        {
            dispose_panic_payload(p);
        }
    }

    fn remove_or_defer(&self, tok: usize) -> DevStatus {
        if !Self::has_tag(tok) {
            return DevStatus::Ok;
        }
        let removed = {
            let mut g = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            match g.map.get_mut(&tok) {
                None => return DevStatus::Ok,
                Some(StateSlot::Busy { drop_requested }) => {
                    *drop_requested = true;
                    return DevStatus::InvalidState;
                }
                Some(StateSlot::Idle(_)) => g.map.remove(&tok),
            }
        };
        if let Some(StateSlot::Idle(val)) = removed {
            drop(val);
        }
        DevStatus::Ok
    }
}

static SLAB_TABLE: LazyLock<HandleTable<ffi::SendSlab, TOK_TAG_SLAB>> =
    LazyLock::new(HandleTable::new);
static WAKER_TABLE: LazyLock<HandleTable<Arc<Waker>, TOK_TAG_WAKER>> =
    LazyLock::new(HandleTable::new);
static OWNER_TABLE: LazyLock<Mutex<HashMap<usize, Arc<CoreResourceOwner>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static ASYNC_STATES: LazyLock<StateTable<DevLeafAsyncState, TOK_TAG_ASYNC>> =
    LazyLock::new(StateTable::new);
#[cfg(feature = "fiber")]
static FIBER_STATES: LazyLock<StateTable<DevLeafFiberState, TOK_TAG_FIBER>> =
    LazyLock::new(StateTable::new);
static THREAD_STATES: LazyLock<StateTable<DevLeafThreadState, TOK_TAG_THREAD>> =
    LazyLock::new(StateTable::new);

// ============================================================================
// Safe `DevWaker` Bridge (Handle-Table Backed, Lock-Free Recursive Wake)
// ============================================================================

struct OwnedDevWaker {
    data_addr: usize,
    wake_fn: Option<extern "C" fn(*mut c_void)>,
    drop_fn: Option<extern "C" fn(*mut c_void)>,
}

impl Wake for OwnedDevWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if self.data_addr != 0
            && let Some(wake_fn) = self.wake_fn
        {
            let ptr = ptr::without_provenance_mut(self.data_addr);
            c_guard(|| wake_fn(ptr), |_| {});
        }
    }
}

impl Drop for OwnedDevWaker {
    fn drop(&mut self) {
        let addr = core::mem::replace(&mut self.data_addr, 0);
        if addr != 0
            && let Some(drop_fn) = self.drop_fn.take()
        {
            let ptr = ptr::without_provenance_mut(addr);
            c_guard(|| drop_fn(ptr), |_| {});
        }
    }
}

extern "C" fn dev_waker_wake_cb(data: *mut c_void) {
    c_guard(
        || {
            // Clone `Arc<Waker>` and release the table lock BEFORE calling `wake_by_ref`
            // so recursive wakes cannot deadlock.
            if let Some(waker) = WAKER_TABLE.get_cloned(data.addr()) {
                waker.wake_by_ref();
            }
        },
        |_| {},
    );
}

extern "C" fn dev_waker_clone_cb(data: *mut c_void) -> DevWaker {
    c_guard(
        || {
            let Some(waker) = WAKER_TABLE.get_cloned(data.addr()) else {
                return DevWaker::empty();
            };
            match WAKER_TABLE.try_insert(waker) {
                Ok(tok) => DevWaker {
                    data: ptr::without_provenance_mut(tok),
                    wake_fn: Some(dev_waker_wake_cb),
                    clone_fn: Some(dev_waker_clone_cb),
                    drop_fn: Some(dev_waker_drop_cb),
                },
                Err(_) => DevWaker::empty(),
            }
        },
        |_| DevWaker::empty(),
    )
}

extern "C" fn dev_waker_drop_cb(data: *mut c_void) {
    c_guard(
        || {
            let removed = WAKER_TABLE.remove(data.addr());
            drop(removed);
        },
        |_| {},
    );
}

fn waker_into_dev_waker(waker: Waker) -> Result<DevWaker, DevStatus> {
    let tok = WAKER_TABLE.try_insert(Arc::new(waker))?;
    Ok(DevWaker {
        data: ptr::without_provenance_mut(tok),
        wake_fn: Some(dev_waker_wake_cb),
        clone_fn: Some(dev_waker_clone_cb),
        drop_fn: Some(dev_waker_drop_cb),
    })
}

fn drop_dev_waker(dw: &mut DevWaker) {
    let data = core::mem::replace(&mut dw.data, null_mut());
    let drop_fn = dw.drop_fn.take();
    dw.wake_fn = None;
    dw.clone_fn = None;
    if !data.is_null()
        && let Some(f) = drop_fn
    {
        c_guard(|| f(data), |_| {});
    }
}

struct DevWakerGuard(DevWaker);

impl Drop for DevWakerGuard {
    fn drop(&mut self) {
        drop_dev_waker(&mut self.0);
    }
}

fn clone_dev_waker_to_std_waker(dw: &DevWaker) -> Result<Waker, DevStatus> {
    if dw.data.is_null() {
        return Ok(Waker::noop().clone());
    }
    let Some(clone_fn) = dw.clone_fn else {
        return Err(DevStatus::AbiError);
    };
    let mut cloned = c_guard(|| clone_fn(dw.data), |_| DevWaker::empty());
    let addr = cloned.data.addr();
    if addr != 0 && cloned.wake_fn.is_some() && cloned.drop_fn.is_some() {
        let wake_fn = cloned.wake_fn.take();
        let drop_fn = cloned.drop_fn.take();
        Ok(Waker::from(Arc::new(OwnedDevWaker {
            data_addr: addr,
            wake_fn,
            drop_fn,
        })))
    } else {
        drop_dev_waker(&mut cloned);
        Err(DevStatus::OutOfMemory)
    }
}

// ============================================================================
// Append-Only `DevGenerationRecord` Registry (`O(1)`, Zero TOCTOU)
// ============================================================================

/// Immutable generation descriptor pinned for the lifetime of a dev session,
/// matching `RTLD_NODELETE` retention.
pub(crate) struct DevGenerationRecord {
    #[allow(dead_code)]
    pub(crate) crate_name: &'static str,
    pub(crate) dylib_gen: u32,
    pub(crate) schedule: ReentrantBifSchedule,
    pub(crate) error_info_module: Option<&'static str>,
    pub(crate) start_mode: DevStartMode,
    pub(crate) start_fn: DevStartFn,
    pub(crate) resume_fn: DevResumeFn,
    pub(crate) drop_fn: DevDropFn,
}

/// Validated reentrant BIF registration collected during `__dreamvm_dev_register`.
pub(crate) struct StagedDevReentrantBif {
    pub(crate) pkg: &'static str,
    pub(crate) module: &'static str,
    pub(crate) function: &'static str,
    pub(crate) arity: u32,
    pub(crate) base_cost: u32,
    pub(crate) schedule: ReentrantBifSchedule,
    pub(crate) is_public: bool,
    pub(crate) error_info_module: Option<&'static str>,
    pub(crate) native_impl: &'static str,
    pub(crate) origin: &'static str,
    pub(crate) start_mode: DevStartMode,
    pub(crate) start_fn: DevStartFn,
    pub(crate) resume_fn: DevResumeFn,
    pub(crate) drop_fn: DevDropFn,
}

static DEV_REENTRANT_GENS: LazyLock<RwLock<Vec<Arc<DevGenerationRecord>>>> =
    LazyLock::new(|| RwLock::new(Vec::new()));

/// Appends `rec` to the monotonic generation table and returns its 1-based `dev_entry_id`.
pub(crate) fn register_dev_reentrant_gen(rec: DevGenerationRecord) -> u64 {
    let mut guard = DEV_REENTRANT_GENS
        .write()
        .unwrap_or_else(PoisonError::into_inner);
    guard.push(Arc::new(rec));
    guard.len() as u64
}

fn get_dev_reentrant_gen(id: u64) -> Option<Arc<DevGenerationRecord>> {
    let idx = usize::try_from(id.checked_sub(1)?).ok()?;
    DEV_REENTRANT_GENS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(idx)
        .cloned()
}

pub(super) fn stage_reentrant_reg(
    pkg: &'static str,
    reg: DevReentrantBifRegistration,
    strs: [Option<&'static str>; 4],
    error_info_module: Option<&'static str>,
) -> Option<StagedDevReentrantBif> {
    if reg.arity > 255 {
        return None;
    }
    let schedule = ReentrantBifSchedule::from_u8(reg.schedule)?;
    let start_mode = DevStartMode::from_u8(reg.start_mode)?;
    let [module, function, native_impl, origin] = strs;
    let (module, function, native_impl, origin) = (module?, function?, native_impl?, origin?);
    Some(StagedDevReentrantBif {
        pkg,
        module,
        function,
        arity: reg.arity,
        base_cost: reg.base_cost,
        schedule,
        is_public: reg.is_public,
        error_info_module,
        native_impl,
        origin,
        start_mode,
        start_fn: reg.start_fn,
        resume_fn: reg.resume_fn,
        drop_fn: reg.drop_fn,
    })
}

pub(super) fn submit_guarded(ctx: *mut c_void, f: impl FnOnce() -> Option<StagedDevReentrantBif>) {
    c_guard(
        || {
            let res =
                f().ok_or_else(|| "invalid DevReentrantBifRegistration descriptor".to_owned());
            super::registry::record_staged_reentrant_bif(ctx, res);
        },
        |msg| {
            c_guard(
                || {
                    super::registry::record_staged_reentrant_bif(
                        ctx,
                        Err(format!("panic in submit_reentrant_bif: {msg}")),
                    );
                },
                |_| {},
            );
        },
    );
}

/// Host handle owning a leaf state token together with its pinned generation.
///
/// Pure safe `Send + Sync` (token is `usize`, never dereferenced on the host).
struct DevOwnedState {
    token: usize,
    record: Arc<DevGenerationRecord>,
}

impl DevOwnedState {
    fn new(token: usize, record: Arc<DevGenerationRecord>) -> Self {
        Self { token, record }
    }
}

impl Drop for DevOwnedState {
    fn drop(&mut self) {
        let tok = core::mem::replace(&mut self.token, 0);
        if tok != 0 {
            let drop_fn = self.record.drop_fn;
            c_guard(
                || {
                    let _ = drop_fn(ptr::without_provenance_mut(tok));
                },
                |_| {},
            );
        }
    }
}

// ============================================================================
// Safe Raw-Slab Views, Deep Iterative Graph Validation & Quota-Safe Conversion
// ============================================================================

pub(super) struct RawBinView<'a> {
    bytes: &'a [u8],
    resource_slot: u32,
    resource_gen: u32,
    resource_kind: u8,
    cloned_arc: Option<Arc<TrackedBinBox>>,
}

impl<'a> RawBinView<'a> {
    pub(super) fn new(
        bytes: &'a [u8],
        b: &DevBinView,
        cloned_arc: Option<Arc<TrackedBinBox>>,
    ) -> Self {
        Self {
            bytes,
            resource_slot: b.resource_slot,
            resource_gen: b.resource_gen,
            resource_kind: b.resource_kind,
            cloned_arc,
        }
    }
}

pub(super) struct PinnedDevSlab {
    /// Kept immutable while borrowed so `shared_bins` heap buffer addresses (`&Arc<TrackedBinBox>`)
    /// never move or reallocate even when `PinnedDevSlab` is moved into `SLAB_TABLE`.
    det: DetachedTerm,
    vm_table_id: u64,
    root_raw: u64,
    words: Vec<u64>,
    bins: Vec<DevBinView>,
    cold: Vec<DevColdEntry>,
}

impl PinnedDevSlab {
    fn immediate(raw: RawWord, vm_table_id: u64) -> Self {
        Self {
            det: DetachedTerm::Immediate(raw),
            vm_table_id,
            root_raw: raw.0,
            words: Vec::new(),
            bins: Vec::new(),
            cold: Vec::new(),
        }
    }

    /// Builds a pinned view over `det`, fallibly reserving all descriptor vectors.
    ///
    /// `expose_zero_copy_bins` is `true` ONLY for host -> leaf transfers, where
    /// `tracked_bin_opaque` stores `ptr::from_ref(arc)` (a live pinned `&Arc<TrackedBinBox>`
    /// cloned via `Arc::clone(&*p)` under the `AbiStamp`-verified layout).
    fn try_from_detached(
        det: DetachedTerm,
        vm_table_id: u64,
        expose_zero_copy_bins: bool,
    ) -> Result<Self, DevStatus> {
        let det = match &det {
            DetachedTerm::Slab(slab) if slab.custody.literals().is_some() => {
                let mut tmp = RegionOwner::with_capacity(slab.words.len().max(16), 8);
                let root = det.materialize_into(&mut tmp);
                DetachedTerm::from_owner(&mut tmp, root)
            }
            _ => det,
        };
        match &det {
            DetachedTerm::Immediate(w) => Ok(Self::immediate(*w, vm_table_id)),
            DetachedTerm::InlineWords { root, len, words } => {
                let slice = &words[..(*len as usize).min(4)];
                let mut wvec = Vec::new();
                wvec.try_reserve_exact(slice.len())
                    .map_err(|_| DevStatus::OutOfMemory)?;
                wvec.extend(slice.iter().map(|w| w.0));
                Ok(Self {
                    root_raw: root.0,
                    words: wvec,
                    bins: Vec::new(),
                    cold: Vec::new(),
                    vm_table_id,
                    det,
                })
            }
            DetachedTerm::Slab(slab) => {
                let mut words = Vec::new();
                words
                    .try_reserve_exact(slab.words.len())
                    .map_err(|_| DevStatus::OutOfMemory)?;
                words.extend(slab.words.iter().map(|w| w.0));

                let mut bins = Vec::new();
                bins.try_reserve_exact(slab.shared_bins.len())
                    .map_err(|_| DevStatus::OutOfMemory)?;
                for arc in &slab.shared_bins {
                    let bytes: &[u8] = arc.as_ref().as_ref();
                    let (resource_slot, resource_gen, resource_kind) = match arc.resource() {
                        Some(cref) => {
                            let id = cref.id();
                            (id.slot_idx, id.generation, id.kind as u8)
                        }
                        None => (0, 0, 0),
                    };
                    let tracked_bin_opaque = if expose_zero_copy_bins {
                        ptr::from_ref(arc).cast()
                    } else {
                        null()
                    };
                    bins.push(DevBinView {
                        ptr: if bytes.is_empty() {
                            null()
                        } else {
                            bytes.as_ptr()
                        },
                        len: bytes.len(),
                        resource_slot,
                        resource_gen,
                        resource_kind,
                        _pad: [0; 7],
                        tracked_bin_opaque,
                    });
                }

                let cold_count = slab.custody.iter().count();
                let mut cold = Vec::new();
                cold.try_reserve_exact(cold_count)
                    .map_err(|_| DevStatus::OutOfMemory)?;
                for cref in slab.custody.iter() {
                    let id = cref.id();
                    cold.push(DevColdEntry {
                        slot_idx: id.slot_idx,
                        generation: id.generation,
                        kind: id.kind as u8,
                        _pad: [0; 7],
                    });
                }
                Ok(Self {
                    root_raw: slab.root.0,
                    words,
                    bins,
                    cold,
                    vm_table_id,
                    det,
                })
            }
        }
    }

    pub(super) fn view(&self) -> DevSlabView {
        DevSlabView {
            vm_table_id: self.vm_table_id,
            root_raw: self.root_raw,
            words_ptr: if self.words.is_empty() {
                null()
            } else {
                self.words.as_ptr()
            },
            words_len: self.words.len(),
            bins_ptr: if self.bins.is_empty() {
                null()
            } else {
                self.bins.as_ptr()
            },
            bins_len: self.bins.len(),
            cold_ptr: if self.cold.is_empty() {
                null()
            } else {
                self.cold.as_ptr()
            },
            cold_len: self.cold.len(),
        }
    }
}

fn validate_non_ptr_word(w: RawWord) -> Result<(), DevStatus> {
    match w.tag() {
        TAG_SMALL => Ok(()),
        TAG_IMM => match w.0 & IMM_BYTE_MASK {
            IMM_NIL_TAG if w == RawWord::NIL => Ok(()),
            IMM_EMPTY_TUPLE_TAG if w == RawWord::EMPTY_TUPLE => Ok(()),
            IMM_ATOM_TAG if w.as_atom().is_some_and(|id| w == RawWord::atom(id)) => Ok(()),
            IMM_PID_TAG | IMM_PORT_TAG => Ok(()),
            _ => Err(DevStatus::AbiError),
        },
        _ => Err(DevStatus::AbiError),
    }
}

fn check_ptr_word(w: RawWord, words_len: usize) -> Result<usize, DevStatus> {
    if !matches!(w.tag(), TAG_CONS | TAG_TUPLE | TAG_BOXED) || w.ptr_space() != SPACE_DETACHED {
        return Err(DevStatus::AbiError);
    }
    let idx = w.ptr_index();
    (idx < words_len).then_some(idx).ok_or(DevStatus::AbiError)
}

fn bin_target_bit_len(orig: RawWord, words: &[u64], bin_lens: &[usize]) -> Result<u128, DevStatus> {
    if orig.tag() != TAG_BOXED {
        return Err(DevStatus::AbiError);
    }
    let idx = check_ptr_word(orig, words.len())?;
    let hdr = words[idx];
    if (hdr & TAG_MASK) != TAG_HEADER {
        return Err(DevStatus::AbiError);
    }
    // DREAM binary readers (`binary.rs`) require the immediate backing of a `SubBin`
    // or `MatchCtx` to be a root binary (`HDR_HEAP_BIN` or `HDR_REFC_BIN`), never a nested `SubBin`.
    match hdr & HDR_SUBTAG_MASK {
        HDR_HEAP_BIN => {
            let byte_len = RawWord::header_payload(hdr);
            let data_words = byte_len.div_ceil(8);
            let end = idx.checked_add(1).and_then(|s| s.checked_add(data_words));
            if end.is_none_or(|e| e > words.len()) {
                return Err(DevStatus::AbiError);
            }
            Ok((byte_len as u128) * 8)
        }
        HDR_REFC_BIN => {
            let byte_len = RawWord::header_payload(hdr);
            let slot_word = *words.get(idx + 1).ok_or(DevStatus::AbiError)?;
            let bin_id = usize::try_from(slot_word).map_err(|_| DevStatus::AbiError)?;
            let actual = *bin_lens.get(bin_id).ok_or(DevStatus::AbiError)?;
            if byte_len > actual {
                return Err(DevStatus::AbiError);
            }
            Ok((byte_len as u128) * 8)
        }
        _ => Err(DevStatus::AbiError),
    }
}

enum ColdLookup<'a> {
    Linear(&'a [DevColdEntry]),
    Sorted(Vec<(u32, u32, u8)>),
}

impl<'a> ColdLookup<'a> {
    fn new(cold: &'a [DevColdEntry]) -> Result<Self, DevStatus> {
        if cold.len() <= 32 {
            return Ok(Self::Linear(cold));
        }
        let mut keys = Vec::new();
        keys.try_reserve_exact(cold.len())
            .map_err(|_| DevStatus::OutOfMemory)?;
        for c in cold {
            keys.push((c.slot_idx, c.generation, c.kind));
        }
        keys.sort_unstable();
        keys.dedup();
        Ok(Self::Sorted(keys))
    }

    fn contains(&self, key: (u32, u32, u8)) -> bool {
        match self {
            Self::Linear(s) => s.iter().any(|c| (c.slot_idx, c.generation, c.kind) == key),
            Self::Sorted(v) => v.binary_search(&key).is_ok(),
        }
    }
}

/// Iteratively validates the entire reachable object graph from `root` over `(words, bin_lens, cold)`.
///
/// Uses a 3-color explicit-stack DFS (`0 = unvisited`, `1 = visiting`, `2 + tag = done`,
/// `0xFF = interior word`) with zero recursion and fallible allocations. Allows legal DAG sharing
/// with matching primary tags while rejecting cycles, overlapping/interior pointers, out-of-range
/// coordinates, non-`SPACE_DETACHED` pointers, invalid headers, out-of-range off-heap binary slots,
/// invalid `HDR_SUB_BIN`/`HDR_MATCH_CTX` bit windows, invalid `HDR_FLATMAP` key tuples, missing
/// `HDR_COLD_HANDLE` custody entries, and forbidden tag words.
fn validate_slab_graph(
    root: RawWord,
    words: &[u64],
    bin_lens: &[usize],
    cold: &[DevColdEntry],
) -> Result<(), DevStatus> {
    const UNVISITED: u8 = 0;
    const VISITING: u8 = 1;
    const INTERIOR: u8 = 0xFF;

    enum Frame {
        Enter(RawWord),
        Exit(usize, u8),
    }

    if words.len() > MAX_DEV_SLAB_WORDS {
        return Err(DevStatus::SystemLimit);
    }
    if !root.is_direct_ptr() {
        return validate_non_ptr_word(root);
    }
    let _ = check_ptr_word(root, words.len())?;

    let mut state: Vec<u8> = Vec::new();
    state
        .try_reserve_exact(words.len())
        .map_err(|_| DevStatus::OutOfMemory)?;
    state.resize(words.len(), UNVISITED);

    let cold_lookup = ColdLookup::new(cold)?;

    let mut work: Vec<Frame> = Vec::new();
    work.try_reserve(16.min(words.len().saturating_mul(2) + 1))
        .map_err(|_| DevStatus::OutOfMemory)?;
    work.push(Frame::Enter(root));

    while let Some(frame) = work.pop() {
        match frame {
            Frame::Exit(idx, done_mark) => {
                state[idx] = done_mark;
            }
            Frame::Enter(w) => {
                let idx = check_ptr_word(w, words.len())?;
                let tag = w.tag();
                let done_mark = 2u8.wrapping_add(tag as u8);
                let cur = state[idx];
                if cur == done_mark {
                    continue;
                }
                if cur == VISITING || cur == INTERIOR || cur != UNVISITED {
                    return Err(DevStatus::AbiError);
                }

                if tag == TAG_CONS {
                    let end = idx.checked_add(2).ok_or(DevStatus::AbiError)?;
                    if end > words.len() || state[idx + 1] != UNVISITED {
                        return Err(DevStatus::AbiError);
                    }
                    state[idx] = VISITING;
                    state[idx + 1] = INTERIOR;
                    work.try_reserve(3).map_err(|_| DevStatus::OutOfMemory)?;
                    work.push(Frame::Exit(idx, done_mark));
                    for off in [1usize, 0usize] {
                        let field = RawWord(words[idx + off]);
                        if field.is_direct_ptr() {
                            let f_idx = check_ptr_word(field, words.len())?;
                            let f_done = 2u8.wrapping_add(field.tag() as u8);
                            if state[f_idx] == VISITING {
                                return Err(DevStatus::AbiError);
                            }
                            if state[f_idx] != f_done {
                                work.push(Frame::Enter(field));
                            }
                        } else {
                            validate_non_ptr_word(field)?;
                        }
                    }
                    continue;
                }

                let hdr = words[idx];
                if (hdr & TAG_MASK) != TAG_HEADER {
                    return Err(DevStatus::AbiError);
                }
                let subtag = hdr & HDR_SUBTAG_MASK;
                if (tag == TAG_TUPLE) != (subtag == HDR_TUPLE) {
                    return Err(DevStatus::AbiError);
                }
                let layout = decode_header_layout(hdr).ok_or(DevStatus::AbiError)?;
                if layout.total_words == 0
                    || layout.traced_start > layout.traced_end
                    || layout.traced_end > layout.total_words
                {
                    return Err(DevStatus::AbiError);
                }
                let end = idx
                    .checked_add(layout.total_words)
                    .ok_or(DevStatus::AbiError)?;
                if end > words.len() {
                    return Err(DevStatus::AbiError);
                }
                if state[idx + 1..end].iter().any(|&s| s != UNVISITED) {
                    return Err(DevStatus::AbiError);
                }

                match subtag {
                    HDR_HEAP_BIN => {
                        let byte_len = RawWord::header_payload(hdr);
                        let max_bytes = (layout.total_words - 1).saturating_mul(8);
                        if byte_len > max_bytes {
                            return Err(DevStatus::AbiError);
                        }
                    }
                    HDR_REFC_BIN => {
                        let byte_len = RawWord::header_payload(hdr);
                        let bin_id =
                            usize::try_from(words[idx + 1]).map_err(|_| DevStatus::AbiError)?;
                        let actual = *bin_lens.get(bin_id).ok_or(DevStatus::AbiError)?;
                        if byte_len > actual {
                            return Err(DevStatus::AbiError);
                        }
                    }
                    HDR_SUB_BIN => {
                        let orig = RawWord(words[idx + 1]);
                        let parent_bits = bin_target_bit_len(orig, words, bin_lens)?;
                        let (bit_len_rem, bit_off_rem) = RawWord::sub_bin_rem_bits(hdr);
                        let start_bits = u128::from(words[idx + 2]) * 8 + u128::from(bit_off_rem);
                        let len_bits = u128::from(words[idx + 3]) * 8 + u128::from(bit_len_rem);
                        let end_bits = start_bits
                            .checked_add(len_bits)
                            .ok_or(DevStatus::AbiError)?;
                        if end_bits > parent_bits {
                            return Err(DevStatus::AbiError);
                        }
                    }
                    HDR_MATCH_CTX => {
                        let orig = RawWord(words[idx + 1]);
                        let parent_bits = bin_target_bit_len(orig, words, bin_lens)?;
                        let bit_off = u128::from(words[idx + 2]);
                        let bit_lim = u128::from(words[idx + 3]);
                        if bit_off > bit_lim || bit_lim > parent_bits {
                            return Err(DevStatus::AbiError);
                        }
                    }
                    HDR_COLD_HANDLE => {
                        let hw = HeaderWord(hdr);
                        let kind_byte = hw.flags();
                        if ColdKind::from_u8(kind_byte).is_none() {
                            return Err(DevStatus::AbiError);
                        }
                        let generation =
                            u32::try_from(hdr >> 15).map_err(|_| DevStatus::AbiError)?;
                        let slot_idx =
                            u32::try_from(words[idx + 1]).map_err(|_| DevStatus::AbiError)?;
                        if !cold_lookup.contains((slot_idx, generation, kind_byte)) {
                            return Err(DevStatus::AbiError);
                        }
                    }
                    HDR_FLATMAP => {
                        let arity = RawWord::header_payload(hdr);
                        let keys = RawWord(words[idx + 1]);
                        if arity == 0 && keys == RawWord::EMPTY_TUPLE {
                            // Canonical empty FlatMap keys tuple.
                        } else if keys.tag() == TAG_TUPLE {
                            let k_idx = check_ptr_word(keys, words.len())?;
                            let kh = words[k_idx];
                            if (kh & TAG_MASK) != TAG_HEADER
                                || (kh & HDR_SUBTAG_MASK) != HDR_TUPLE
                                || RawWord::header_payload(kh) != arity
                            {
                                return Err(DevStatus::AbiError);
                            }
                        } else {
                            return Err(DevStatus::AbiError);
                        }
                    }
                    _ => {}
                }

                state[idx] = VISITING;
                state[idx + 1..end].fill(INTERIOR);

                let traced_count = layout.traced_end - layout.traced_start;
                work.try_reserve(1 + traced_count)
                    .map_err(|_| DevStatus::OutOfMemory)?;
                work.push(Frame::Exit(idx, done_mark));
                for off in (layout.traced_start..layout.traced_end).rev() {
                    let field = RawWord(words[idx + off]);
                    if field.is_direct_ptr() {
                        let f_idx = check_ptr_word(field, words.len())?;
                        let f_done = 2u8.wrapping_add(field.tag() as u8);
                        if state[f_idx] == VISITING {
                            return Err(DevStatus::AbiError);
                        }
                        if state[f_idx] != f_done {
                            work.push(Frame::Enter(field));
                        }
                    } else {
                        validate_non_ptr_word(field)?;
                    }
                }
            }
        }
    }
    Ok(())
}

/// Converts a verified [`ffi::TrustedView`] into an owned [`DetachedTerm`].
///
/// When `charge_quota == true` (all leaf -> host imports, type-enforced via `ZC = false`),
/// every binary's byte length is charged against the active host `IsolateQuotaAccount` and
/// copied fallibly into a fresh host-owned `TrackedBinBox` (preserving `ColdRef` custody and
/// verifying `table_id`), preventing uncharged leaf allocations from escaping isolate quota.
fn trusted_view_to_detached<const ZC: bool>(
    view: &ffi::TrustedView<ZC>,
    resources: &SharedColdResourceTable,
    charge_quota: bool,
) -> Result<DetachedTerm, DevStatus> {
    let expected_table_id = resources.table_id();
    let (vm_table_id, root_raw, words, tbins, cold) = view.parts().ok_or(DevStatus::AbiError)?;
    if vm_table_id != expected_table_id as u64 {
        return Err(DevStatus::AbiError);
    }
    let root = RawWord(root_raw);
    if words.is_empty() && tbins.is_empty() && cold.is_empty() {
        if root.is_direct_ptr() {
            return Err(DevStatus::AbiError);
        }
        validate_non_ptr_word(root)?;
        return Ok(DetachedTerm::Immediate(root));
    }

    let mut raw_bins = Vec::new();
    raw_bins
        .try_reserve_exact(tbins.len())
        .map_err(|_| DevStatus::OutOfMemory)?;
    let mut bin_lens = Vec::new();
    bin_lens
        .try_reserve_exact(tbins.len())
        .map_err(|_| DevStatus::OutOfMemory)?;
    for tb in tbins {
        let rb = ffi::TrustedView::<ZC>::read_bin(tb).ok_or(DevStatus::AbiError)?;
        bin_lens.push(rb.bytes.len());
        raw_bins.push(rb);
    }

    validate_slab_graph(root, words, &bin_lens, cold)?;

    let _quota_res = if charge_quota {
        let mut total = words
            .len()
            .checked_mul(size_of::<RawWord>())
            .ok_or(DevStatus::SystemLimit)?;
        total = total
            .checked_add(
                raw_bins
                    .len()
                    .checked_mul(size_of::<DevBinView>())
                    .ok_or(DevStatus::SystemLimit)?,
            )
            .ok_or(DevStatus::SystemLimit)?;
        total = total
            .checked_add(
                cold.len()
                    .checked_mul(size_of::<DevColdEntry>())
                    .ok_or(DevStatus::SystemLimit)?,
            )
            .ok_or(DevStatus::SystemLimit)?;
        let mut bin_total: usize = 0;
        for b in &raw_bins {
            bin_total = bin_total
                .checked_add(b.bytes.len())
                .ok_or(DevStatus::SystemLimit)?;
            total = total
                .checked_add(b.bytes.len())
                .ok_or(DevStatus::SystemLimit)?;
        }
        let total_res = try_reserve_encode_bytes(total).map_err(|_| DevStatus::SystemLimit)?;
        let bin_res = try_reserve_binary_bytes(bin_total).map_err(|_| DevStatus::SystemLimit)?;
        Some((total_res, bin_res))
    } else {
        None
    };

    let mut proc_words: ProcWordVec = Vec::new_in(OriginAlloc::new());
    proc_words
        .try_reserve_exact(words.len())
        .map_err(|_| DevStatus::OutOfMemory)?;
    proc_words.extend(words.iter().copied().map(RawWord));

    let mut shared_bins: Vec<Arc<TrackedBinBox>, OriginAlloc<Processes>> =
        Vec::new_in(OriginAlloc::new());
    shared_bins
        .try_reserve_exact(raw_bins.len())
        .map_err(|_| DevStatus::OutOfMemory)?;
    for b in raw_bins {
        if !charge_quota && let Some(arc) = b.cloned_arc {
            if arc.len() != b.bytes.len() {
                return Err(DevStatus::AbiError);
            }
            if b.resource_kind != 0 {
                let matches = arc.resource().is_some_and(|c| {
                    let id = c.id();
                    c.table_id() == expected_table_id
                        && id.slot_idx == b.resource_slot
                        && id.generation == b.resource_gen
                        && id.kind as u8 == b.resource_kind
                });
                if !matches {
                    return Err(DevStatus::AbiError);
                }
            } else if arc.resource().is_some() {
                return Err(DevStatus::AbiError);
            }
            shared_bins.push(arc);
        } else if b.resource_kind != 0 {
            let kind = ColdKind::from_u8(b.resource_kind).ok_or(DevStatus::AbiError)?;
            let id = ColdHandleId {
                slot_idx: b.resource_slot,
                generation: b.resource_gen,
                kind,
            };
            let cref = resources.custody(id).ok_or(DevStatus::BadArg)?;
            if cref.table_id() != expected_table_id {
                return Err(DevStatus::AbiError);
            }
            let boxed =
                TrackedBinBox::try_with_resource(b.bytes, cref).ok_or(DevStatus::OutOfMemory)?;
            shared_bins.push(Arc::new(boxed));
        } else {
            let boxed = try_alloc_tracked_bin_box(b.bytes).ok_or(DevStatus::OutOfMemory)?;
            shared_bins.push(Arc::new(boxed));
        }
    }

    let mut custody = SlabCustody::default();
    for c in cold {
        let kind = ColdKind::from_u8(c.kind).ok_or(DevStatus::AbiError)?;
        let id = ColdHandleId {
            slot_idx: c.slot_idx,
            generation: c.generation,
            kind,
        };
        let cref = resources.custody(id).ok_or(DevStatus::BadArg)?;
        if cref.table_id() != expected_table_id {
            return Err(DevStatus::AbiError);
        }
        custody.push_unique(&cref);
    }

    Ok(DetachedTerm::Slab(ProcessSlab {
        words: proc_words,
        shared_bins,
        custody,
        root,
    }))
}

extern "C" fn host_free_pinned_slab_cb(opaque: *mut c_void) {
    c_guard(
        || {
            let removed = SLAB_TABLE.remove(opaque.addr());
            drop(removed);
        },
        |_| {},
    );
}

fn try_pinned_to_owned_slab(pinned: PinnedDevSlab) -> Result<DevOwnedSlab, DevStatus> {
    if pinned.words.is_empty() && pinned.bins.is_empty() && pinned.cold.is_empty() {
        Ok(DevOwnedSlab {
            opaque: null_mut(),
            free_fn: None,
            view: pinned.view(),
        })
    } else {
        let view = pinned.view();
        let tok = SLAB_TABLE.try_insert(ffi::SendSlab(pinned))?;
        Ok(DevOwnedSlab {
            opaque: ptr::without_provenance_mut(tok),
            free_fn: Some(host_free_pinned_slab_cb),
            view,
        })
    }
}

fn free_dev_owned_slab(slab: &mut DevOwnedSlab) {
    let opaque = core::mem::replace(&mut slab.opaque, null_mut());
    let free_fn = slab.free_fn.take();
    if !opaque.is_null()
        && let Some(f) = free_fn
    {
        c_guard(|| f(opaque), |_| {});
    }
}

pub(super) struct StepSlabGuard(pub(super) DevStepOut);

impl Drop for StepSlabGuard {
    fn drop(&mut self) {
        free_step_slabs(&mut self.0);
    }
}

pub(super) fn free_step_slabs(s: &mut DevStepOut) {
    free_dev_owned_slab(&mut s.slab_a);
    free_dev_owned_slab(&mut s.slab_b);
}

/// Takes ownership of a host-allocated `DevOwnedSlab` in `O(1)` by popping directly from
/// `SLAB_TABLE` without touching raw pointers or re-copying bytes.
///
/// Rejects any non-immediate slab whose `free_fn` did not originate from this host's
/// `alloc_slab` gate (`host_free_pinned_slab_cb`), guaranteeing every leaf payload passed
/// deep graph validation and isolate quota charging.
fn take_host_owned_slab(
    slab: &mut DevOwnedSlab,
    resources: &SharedColdResourceTable,
) -> Result<DetachedTerm, DevStatus> {
    let expected = resources.table_id() as u64;
    if slab.opaque.is_null() && slab.free_fn.is_none() {
        if slab.view.vm_table_id != expected
            || slab.view.words_len != 0
            || slab.view.bins_len != 0
            || slab.view.cold_len != 0
        {
            return Err(DevStatus::AbiError);
        }
        let root = RawWord(slab.view.root_raw);
        if root.is_direct_ptr() {
            return Err(DevStatus::AbiError);
        }
        validate_non_ptr_word(root)?;
        return Ok(DetachedTerm::Immediate(root));
    }
    let is_host = slab.free_fn.is_some_and(|f| {
        ptr::fn_addr_eq(f, host_free_pinned_slab_cb as extern "C" fn(*mut c_void))
    });
    if !is_host {
        free_dev_owned_slab(slab);
        return Err(DevStatus::AbiError);
    }
    let opaque = core::mem::replace(&mut slab.opaque, null_mut());
    slab.free_fn = None;
    let pinned = SLAB_TABLE
        .remove(opaque.addr())
        .ok_or(DevStatus::AbiError)?
        .0;
    if pinned.vm_table_id != expected {
        return Err(DevStatus::AbiError);
    }
    Ok(pinned.det)
}

fn take_panic_detail_msg(
    slab: &mut DevOwnedSlab,
    atoms: &AtomTable,
    resources: &SharedColdResourceTable,
) -> String {
    const FALLBACK: &str = "leaf reentrant BIF panicked";
    if slab.opaque.is_null()
        && slab.free_fn.is_none()
        && slab.view.vm_table_id == 0
        && slab.view.words_len == 0
        && slab.view.bins_len == 0
        && slab.view.cold_len == 0
    {
        return FALLBACK.to_owned();
    }
    let Ok(det) = take_host_owned_slab(slab, resources) else {
        return FALLBACK.to_owned();
    };
    det.with_read(|read, root| {
        let scratch = TurnByteScratch::new();
        let dec = TurnDecoder::new(read, atoms, &scratch).with_shared_cold_table(resources);
        Bytes::decode_beam(&dec, root).map_or_else(
            |_| FALLBACK.to_owned(),
            |bytes| {
                let text = String::from_utf8_lossy(bytes.as_slice());
                truncate_utf8_bytes(&text, MAX_REENTRANT_PANIC_MSG_BYTES).to_owned()
            },
        )
    })
}

struct OwnedSlabGuard(DevOwnedSlab);

impl Drop for OwnedSlabGuard {
    fn drop(&mut self) {
        free_dev_owned_slab(&mut self.0);
    }
}

struct StepOutGuard(DevStepOut);

impl Drop for StepOutGuard {
    fn drop(&mut self) {
        free_step_slabs(&mut self.0);
    }
}

fn empty_step_out(kind: DevStepKind) -> DevStepOut {
    DevStepOut {
        kind: kind as u32,
        flags: 0,
        mod_atom: 0,
        fun_atom: 0,
        aux_u64: 0,
        slab_a: DevOwnedSlab::empty(),
        slab_b: DevOwnedSlab::empty(),
    }
}

fn thread_err_step(status: DevStatus) -> DevStepOut {
    DevStepOut {
        mod_atom: status as u32,
        ..empty_step_out(DevStepKind::Pending)
    }
}

fn thread_ok_step(
    kind: DevResumeKind,
    flags: u32,
    slab_a: DevOwnedSlab,
    slab_b: DevOwnedSlab,
) -> DevStepOut {
    DevStepOut {
        kind: kind as u32,
        flags,
        mod_atom: DevStatus::Ok as u32,
        fun_atom: 0,
        aux_u64: 0,
        slab_a,
        slab_b,
    }
}

fn start_err(status: DevStatus, code: u8) -> DevStartOut {
    DevStartOut {
        status: status as u32,
        bif_err_code: code,
        _pad: [0; 3],
        state: null_mut(),
        detail: DevOwnedSlab::empty(),
    }
}

fn bif_err_step_out(err: BifErr) -> DevStepOut {
    DevStepOut {
        kind: DevStepKind::BifError as u32,
        flags: err as u32,
        ..empty_step_out(DevStepKind::BifError)
    }
}

fn make_panic_bytes_det(msg: &str) -> Option<DetachedTerm> {
    let bounded = truncate_utf8_bytes(msg, MAX_REENTRANT_PANIC_MSG_BYTES).as_bytes();
    let mut heap = RegionOwner::with_capacity(2 + bounded.len().div_ceil(8) + 8, 8);
    let from = heap.young_top;
    let (mut w, overflow) = heap.with_heap_mut(|h| alloc_binary_raw(h, bounded))?;
    if let Some(ov) = overflow {
        heap.absorb_overflow(ov, from, core::slice::from_mut(&mut w));
    }
    Some(DetachedTerm::from_owner(&mut heap, w))
}

fn host_panic_detail(msg: &str, vm_table_id: u64) -> DevOwnedSlab {
    make_panic_bytes_det(msg)
        .and_then(|d| PinnedDevSlab::try_from_detached(d, vm_table_id, false).ok())
        .and_then(|p| try_pinned_to_owned_slab(p).ok())
        .unwrap_or_else(DevOwnedSlab::empty)
}

fn leaf_panic_detail(msg: &str) -> DevOwnedSlab {
    make_panic_bytes_det(msg)
        .and_then(|d| det_to_host_owned_slab(d).ok())
        .unwrap_or_else(DevOwnedSlab::empty)
}

pub(super) fn host_start_guard(vm_id: u64, f: impl FnOnce() -> DevStartOut) -> DevStartOut {
    c_guard(f, |msg| DevStartOut {
        status: DevStatus::Panicked as u32,
        bif_err_code: 0,
        _pad: [0; 3],
        state: null_mut(),
        detail: host_panic_detail(&msg, vm_id),
    })
}

pub(super) fn host_step_guard(vm_id: u64, f: impl FnOnce() -> DevStepOut) -> DevStepOut {
    c_guard(f, |msg| DevStepOut {
        kind: DevStepKind::Panicked as u32,
        slab_a: host_panic_detail(&msg, vm_id),
        ..empty_step_out(DevStepKind::Panicked)
    })
}

pub(super) fn guard_start(f: impl FnOnce() -> Option<DevStartOut>) -> DevStartOut {
    c_guard(
        || f().unwrap_or_else(|| start_err(DevStatus::AbiError, 0)),
        |_| start_err(DevStatus::Panicked, 0),
    )
}

pub(super) fn guard_step(f: impl FnOnce() -> Option<DevStepOut>) -> DevStepOut {
    c_guard(
        || f().unwrap_or_else(|| bif_err_step_out(BifErr::BadArg)),
        |_| empty_step_out(DevStepKind::Panicked),
    )
}

pub(super) fn guard_atom(f: impl FnOnce() -> Option<u32>) -> u32 {
    c_guard(|| f().unwrap_or(u32::MAX), |_| u32::MAX)
}

pub(super) fn guard_status(f: impl FnOnce() -> u32) -> u32 {
    c_guard(f, |_| DevStatus::Panicked as u32)
}

/// Call arguments in the form the leaf's [`DevStartMode`] asks for.
pub(super) enum HostStartArgs<'a> {
    Slabs(Vec<PinnedDevSlab>),
    Turn(HostTurnView<'a>),
}

/// [`DevTurnView`] tied to the heap borrow its pointers come from.
pub(super) struct HostTurnView<'a> {
    raw: DevTurnView,
    _heap: core::marker::PhantomData<&'a [RawWord]>,
}

impl<'a> HostTurnView<'a> {
    fn new(env: &'a CoreBifEnv<'_, '_, '_>, args: &'a [RawWord]) -> Self {
        let heap = &env.ctx.heap;
        let young = heap.young.get(..heap.young_top).unwrap_or(&heap.young[..]);
        let overflow = heap.overflow.as_ref().map_or(&[][..], |o| &o.words[..]);
        Self {
            raw: DevTurnView {
                young_ptr: young.as_ptr().cast(),
                young_len: young.len(),
                old_ptr: heap.old.as_ptr().cast(),
                old_len: heap.old.len(),
                lit_ptr: heap.effective_lit().as_ptr().cast(),
                lit_len: heap.effective_lit().len(),
                overflow_ptr: overflow.as_ptr().cast(),
                overflow_len: overflow.len(),
                bins_ptr: ptr::from_ref::<OffHeapBinTable>(heap.bins).cast(),
                args_ptr: args.as_ptr().cast(),
                args_len: args.len(),
            },
            _heap: core::marker::PhantomData,
        }
    }
}

pub(super) fn collect_views(args: &HostStartArgs<'_>) -> Vec<DevSlabView> {
    match args {
        HostStartArgs::Slabs(slabs) => slabs.iter().map(PinnedDevSlab::view).collect(),
        HostStartArgs::Turn(_) => Vec::new(),
    }
}

pub(super) fn start_env(
    args: &HostStartArgs<'_>,
    vs: &[DevSlabView],
    ops: &DevHostOps,
) -> DevStartEnv {
    DevStartEnv {
        struct_size: size_of::<DevStartEnv>(),
        args_ptr: if vs.is_empty() { null() } else { vs.as_ptr() },
        args_len: vs.len(),
        host: ptr::from_ref(ops),
        turn: match args {
            HostStartArgs::Slabs(_) => DevTurnView::empty(),
            HostStartArgs::Turn(turn) => turn.raw,
        },
    }
}

fn det_to_host_owned_slab(det: DetachedTerm) -> Result<DevOwnedSlab, DevStatus> {
    ffi::with_active_ops(|ops| {
        let pinned = PinnedDevSlab::try_from_detached(det, ops.raw().vm_table_id, false)?;
        let (raw_status, mut out) = ops.alloc(&pinned);
        drop(pinned);
        match DevStatus::from_u32(raw_status) {
            Some(DevStatus::Ok) => Ok(out),
            Some(err) => {
                free_dev_owned_slab(&mut out);
                Err(err)
            }
            None => {
                free_dev_owned_slab(&mut out);
                Err(DevStatus::AbiError)
            }
        }
    })
    .unwrap_or(Err(DevStatus::Cancelled))
}

fn unpack_proper_list(det: &DetachedTerm) -> Result<Vec<DetachedTerm>, DevStatus> {
    if matches!(det, DetachedTerm::Immediate(w) if *w == RawWord::NIL) {
        return Ok(Vec::new());
    }
    let mut temp = RegionOwner::with_capacity(32, 8);
    let mut cur = det.materialize_into(&mut temp);
    let mut out = Vec::new();
    for _ in 0..=MAX_DEV_LIST_LEN {
        if cur == RawWord::NIL {
            return Ok(out);
        }
        let Some((head, tail)) = temp
            .with_turn_read(cur, |read, bw| {
                read.as_cons(bw).map(|(h, t)| (h.raw(), t.raw()))
            })
            .flatten()
        else {
            return Err(DevStatus::BadArg);
        };
        out.try_reserve(1).map_err(|_| DevStatus::OutOfMemory)?;
        out.push(DetachedTerm::from_owner(&mut temp, head));
        cur = tail;
    }
    Err(DevStatus::BadArg)
}

fn encode_with_tables<T: BeamEncode>(
    val: &T,
    atoms: &AtomTable,
    nodes: Option<&NodeIdentityTable>,
    resources: &SharedColdResourceTable,
    local_node: &str,
    creation: u32,
) -> Result<DetachedTerm, CoreEncodeError> {
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        return Err(CoreEncodeError::SystemLimit);
    }
    let mut temp = RegionOwner::with_capacity(16, 8);
    let from = temp.young_top;
    let mark = temp.young_mark();
    let mut err: Option<CoreEncodeError> = None;
    let out = temp.with_heap_mut(|h| {
        let mut sink = HeapMutSink::new(h, atoms)
            .with_shared_cold_table(resources)
            .with_local_node(local_node, creation);
        if let Some(nt) = nodes {
            sink = sink.with_node_table(nt);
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
    let Some((mut word, overflow)) = out else {
        temp.rewind_young(mark);
        return Err(CoreEncodeError::SystemLimit);
    };
    if let Some(ov) = overflow {
        let ov_bytes = ov.words.len().saturating_mul(size_of::<RawWord>());
        let _res = try_reserve_encode_bytes(ov_bytes)?;
        temp.absorb_overflow(ov, from, core::slice::from_mut(&mut word));
    }
    Ok(DetachedTerm::from_owner(&mut temp, word))
}

fn encode_dev_dest(
    dst: &ProcessDest,
    atoms: &AtomTable,
    nodes: Option<&NodeIdentityTable>,
    resources: &SharedColdResourceTable,
    local_node: &str,
    creation: u32,
) -> Result<DetachedTerm, CoreEncodeError> {
    match &dst.0 {
        ProcessDestRepr::RawPid(raw) => Ok(DetachedTerm::immediate(*raw)),
        ProcessDestRepr::Handle(handle) => {
            let triple = (handle.node.inner.vm_id, handle.raw_pid().0, handle.pid());
            encode_with_tables(&triple, atoms, nodes, resources, local_node, creation)
        }
        ProcessDestRepr::VmPid {
            vm_id,
            raw_pid,
            pid,
        } => {
            let triple = (*vm_id, raw_pid.0, pid.clone());
            encode_with_tables(&triple, atoms, nodes, resources, local_node, creation)
        }
        ProcessDestRepr::Pid(pid) => {
            encode_with_tables(pid, atoms, nodes, resources, local_node, creation)
        }
        ProcessDestRepr::Named(name) => {
            encode_with_tables(name, atoms, nodes, resources, local_node, creation)
        }
    }
}

fn decode_dev_dest(det: &DetachedTerm, host: &ReentrantBifHost) -> Result<ProcessDest, DevStatus> {
    if let DetachedTerm::Immediate(w) = det {
        if (w.0 & IMM_BYTE_MASK) == IMM_PID_TAG {
            return Ok(ProcessDest::raw_pid(*w));
        }
        if let Some(atom_id) = w.as_atom() {
            return host
                .atoms
                .resolve(atom_id)
                .map(ProcessDest::named)
                .ok_or(DevStatus::BadArg);
        }
        return Err(DevStatus::BadArg);
    }
    let (local_node, creation) = host.local_identity();
    det.with_read(|read, root| {
        let scratch = TurnByteScratch::new();
        let dec = TurnDecoder::new(read, &host.atoms, &scratch)
            .with_shared_cold_table(&host.resources)
            .with_node_table(&host.nodes)
            .with_local_node(&local_node, creation);
        if let Ok(name) = String::decode_beam(&dec, root) {
            return Ok(ProcessDest::named(name));
        }
        if let Ok(pid) = Pid::decode_beam(&dec, root) {
            return Ok(ProcessDest::pid(pid));
        }
        if let Ok((vm_id, raw_pid, pid)) = <(u64, u64, Pid)>::decode_beam(&dec, root) {
            return Ok(ProcessDest(ProcessDestRepr::VmPid {
                vm_id,
                raw_pid: RawWord(raw_pid),
                pid,
            }));
        }
        Err(DevStatus::BadArg)
    })
}

// ============================================================================
// Host-Side `DevHostOps` Callback Table (Safe Handle-Token Backed)
// ============================================================================

enum HostOpsMode<'a> {
    Start {
        atoms: &'a AtomTable,
        nodes: Option<&'a NodeIdentityTable>,
        resources: &'a SharedColdResourceTable,
    },
    Async {
        handle: &'a AsyncHandle,
        host: &'a Arc<ReentrantBifHost>,
        owner: &'a CoreResourceOwner,
    },
    #[cfg(feature = "fiber")]
    Fiber {
        self_pid: RawWord,
        outbound: &'a mut Vec<(RawWord, DetachedTerm)>,
        traced_sends: Option<&'a mut Vec<(SentTo, DetachedTerm)>>,
        host: &'a Arc<ReentrantBifHost>,
        owner: &'a CoreResourceOwner,
    },
    Thread {
        raw_ctx: &'a ThreadCtx,
        host: &'a Arc<ReentrantBifHost>,
        owner: &'a CoreResourceOwner,
    },
}

pub(super) struct HostOpsCtx<'a> {
    pub(super) dylib_gen: u32,
    pub(super) caller_pid: u64,
    mode: HostOpsMode<'a>,
}

impl HostOpsCtx<'_> {
    fn atoms(&self) -> &AtomTable {
        match &self.mode {
            HostOpsMode::Start { atoms, .. } => atoms,
            HostOpsMode::Async { host, .. } | HostOpsMode::Thread { host, .. } => &host.atoms,
            #[cfg(feature = "fiber")]
            HostOpsMode::Fiber { host, .. } => &host.atoms,
        }
    }

    fn nodes(&self) -> Option<&NodeIdentityTable> {
        match &self.mode {
            HostOpsMode::Start { nodes, .. } => *nodes,
            HostOpsMode::Async { host, .. } | HostOpsMode::Thread { host, .. } => Some(&host.nodes),
            #[cfg(feature = "fiber")]
            HostOpsMode::Fiber { host, .. } => Some(&host.nodes),
        }
    }

    fn resources(&self) -> &SharedColdResourceTable {
        match &self.mode {
            HostOpsMode::Start { resources, .. } => resources,
            HostOpsMode::Async { host, .. } | HostOpsMode::Thread { host, .. } => &host.resources,
            #[cfg(feature = "fiber")]
            HostOpsMode::Fiber { host, .. } => &host.resources,
        }
    }

    pub(super) fn vm_id(&self) -> u64 {
        self.resources().table_id() as u64
    }

    fn quota(&self) -> Option<&Arc<IsolateQuotaAccount>> {
        match &self.mode {
            HostOpsMode::Start { .. } => None,
            HostOpsMode::Async { host, .. } | HostOpsMode::Thread { host, .. } => {
                host.quota.as_ref()
            }
            #[cfg(feature = "fiber")]
            HostOpsMode::Fiber { host, .. } => host.quota.as_ref(),
        }
    }

    fn clone_owner(&self) -> Option<CoreResourceOwner> {
        match &self.mode {
            HostOpsMode::Start { .. } => CoreResourceOwner::current(),
            HostOpsMode::Async { owner, .. } | HostOpsMode::Thread { owner, .. } => {
                Some((*owner).clone())
            }
            #[cfg(feature = "fiber")]
            HostOpsMode::Fiber { owner, .. } => Some((*owner).clone()),
        }
    }

    fn is_cancelled(&self) -> bool {
        match &self.mode {
            HostOpsMode::Start { .. } => false,
            HostOpsMode::Async { handle, host, .. } => {
                host.stopped.load(Ordering::Acquire) || !host.dir.is_alive(handle.pid())
            }
            #[cfg(feature = "fiber")]
            HostOpsMode::Fiber { self_pid, host, .. } => {
                host.stopped.load(Ordering::Acquire) || !host.dir.is_alive(*self_pid)
            }
            HostOpsMode::Thread { raw_ctx, host, .. } => {
                raw_ctx.is_cancelled()
                    || host.stopped.load(Ordering::Acquire)
                    || !host.dir.is_alive(raw_ctx.pid())
            }
        }
    }
}

pub(super) fn make_host_ops(
    host_ctx: *mut c_void,
    dylib_gen: u32,
    caller_pid_raw: u64,
    vm_table_id: u64,
) -> DevHostOps {
    DevHostOps {
        struct_size: size_of::<DevHostOps>(),
        schema_version: DEV_ABI_SCHEMA_VERSION,
        dylib_gen,
        vm_table_id,
        caller_pid_raw,
        host_ctx,
        host_atoms_ptr: host_atoms_ptr_cb,
        host_nodes_ptr: host_nodes_ptr_cb,
        host_resources_ptr: host_resources_ptr_cb,
        clone_owner: host_clone_owner_cb,
        drop_owner: host_drop_owner_cb,
        intern_atom: ffi::host_intern,
        alloc_slab: ffi::host_alloc,
        free_slab: host_free_slab_cb,
        is_cancelled: host_is_cancelled_cb,
        send_sync: host_send_sync_cb,
        thread_apply: host_thread_apply_cb,
        thread_call_gen: host_thread_call_gen_cb,
        thread_sleep: host_thread_sleep_cb,
        thread_pdict_get: host_thread_pdict_get_cb,
        thread_pdict_put: host_thread_pdict_put_cb,
    }
}

extern "C" fn host_atoms_ptr_cb(tok: *mut c_void) -> *const c_void {
    c_guard(
        || ffi::with_host_ctx(tok, |ctx| ptr::from_ref(ctx.atoms()).cast()).unwrap_or(null()),
        |_| null(),
    )
}

extern "C" fn host_nodes_ptr_cb(tok: *mut c_void) -> *const c_void {
    c_guard(
        || {
            ffi::with_host_ctx(tok, |ctx| {
                ctx.nodes().map_or(null(), |n| ptr::from_ref(n).cast())
            })
            .unwrap_or(null())
        },
        |_| null(),
    )
}

extern "C" fn host_resources_ptr_cb(tok: *mut c_void) -> *const c_void {
    c_guard(
        || ffi::with_host_ctx(tok, |ctx| ptr::from_ref(ctx.resources()).cast()).unwrap_or(null()),
        |_| null(),
    )
}

extern "C" fn host_clone_owner_cb(tok: *mut c_void) -> *mut c_void {
    c_guard(
        || {
            let Some(owner) = ffi::with_host_ctx(tok, |ctx| ctx.clone_owner()).flatten() else {
                return null_mut();
            };
            let arc = Arc::new(owner);
            let raw: *mut c_void = Arc::as_ptr(&arc).cast_mut().cast();
            let mut g = OWNER_TABLE.lock().unwrap_or_else(PoisonError::into_inner);
            if g.try_reserve(1).is_err() {
                return null_mut();
            }
            g.insert(raw.addr(), arc);
            raw
        },
        |_| null_mut(),
    )
}

extern "C" fn host_drop_owner_cb(raw: *mut c_void) {
    c_guard(
        || {
            let removed = OWNER_TABLE
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&raw.addr());
            drop(removed);
        },
        |_| {},
    )
}

pub(super) fn host_intern_safe(tok: *mut c_void, bytes: &[u8]) -> u32 {
    let Ok(name) = core::str::from_utf8(bytes) else {
        return u32::MAX;
    };
    ffi::with_host_ctx(tok, |ctx| {
        intern_atom_checked(ctx.atoms(), name)
            .ok()
            .and_then(RawWord::as_atom)
            .unwrap_or(u32::MAX)
    })
    .unwrap_or(u32::MAX)
}

/// Single leaf -> host slab ingestion gate: validates the full reachable graph,
/// charges the active host isolate quota (ignoring leaf `tracked_bin_opaque` via
/// `TrustedView<false>`), and fallibly stores the host-owned `PinnedDevSlab` in `SLAB_TABLE`.
pub(super) fn host_alloc_safe(
    tok: *mut c_void,
    view: &ffi::TrustedView<false>,
) -> (u32, DevOwnedSlab) {
    let Some(res) = ffi::with_host_ctx(tok, |ctx| {
        let resources = ctx.resources();
        let vm_table_id = resources.table_id() as u64;
        let det = with_host_quota(ctx.quota(), || {
            trusted_view_to_detached(view, resources, true)
        })?;
        let pinned = PinnedDevSlab::try_from_detached(det, vm_table_id, false)?;
        try_pinned_to_owned_slab(pinned)
    }) else {
        return (DevStatus::AbiError as u32, DevOwnedSlab::empty());
    };
    match res {
        Ok(owned) => (DevStatus::Ok as u32, owned),
        Err(status) => (status as u32, DevOwnedSlab::empty()),
    }
}

extern "C" fn host_free_slab_cb(_tok: *mut c_void, mut slab: DevOwnedSlab) {
    c_guard(|| free_dev_owned_slab(&mut slab), |_| {});
}

extern "C" fn host_is_cancelled_cb(tok: *mut c_void) -> bool {
    c_guard(
        || ffi::with_host_ctx(tok, |ctx| ctx.is_cancelled()).unwrap_or(true),
        |_| true,
    )
}

extern "C" fn host_send_sync_cb(tok: *mut c_void, dest: DevOwnedSlab, msg: DevOwnedSlab) -> u32 {
    c_guard(
        || {
            let mut dest_g = OwnedSlabGuard(dest);
            let mut msg_g = OwnedSlabGuard(msg);
            ffi::with_host_ctx(tok, |ctx| {
                if matches!(ctx.mode, HostOpsMode::Start { .. }) {
                    return DevStatus::NotSupported as u32;
                }
                if ctx.is_cancelled() {
                    return DevStatus::Cancelled as u32;
                }
                let host = match &ctx.mode {
                    HostOpsMode::Async { host, .. } | HostOpsMode::Thread { host, .. } => {
                        Arc::clone(host)
                    }
                    #[cfg(feature = "fiber")]
                    HostOpsMode::Fiber { host, .. } => Arc::clone(host),
                    HostOpsMode::Start { .. } => return DevStatus::NotSupported as u32,
                };
                if host.check_send_surface().is_err() {
                    return DevStatus::NotSupported as u32;
                }
                let dest_det = match take_host_owned_slab(&mut dest_g.0, &host.resources) {
                    Ok(d) => d,
                    Err(s) => return s as u32,
                };
                let dst = match decode_dev_dest(&dest_det, &host) {
                    Ok(d) => d,
                    Err(s) => return s as u32,
                };
                let route = match host.send_route(&dst) {
                    Ok(r) => r,
                    Err(SendError::NotRegistered { .. }) => return DevStatus::NotRegistered as u32,
                    Err(SendError::VmStopped) => return DevStatus::Cancelled as u32,
                    Err(SendError::Encode(_)) => return DevStatus::SystemLimit as u32,
                    Err(
                        SendError::Destination(_)
                        | SendError::Resolve(_)
                        | SendError::ForeignReplyHandle,
                    ) => {
                        return DevStatus::BadArg as u32;
                    }
                };
                if matches!(route, SendRoute::Dropped) {
                    return DevStatus::Ok as u32;
                }
                let payload = match take_host_owned_slab(&mut msg_g.0, &host.resources) {
                    Ok(p) => p,
                    Err(s) => return s as u32,
                };
                match &mut ctx.mode {
                    HostOpsMode::Async { handle, .. } => match route {
                        SendRoute::Local(to) => handle.send(to, payload),
                        SendRoute::Remote(remote) => {
                            host.send_remote(handle.pid(), &remote, &payload);
                        }
                        SendRoute::Dropped => {}
                    },
                    #[cfg(feature = "fiber")]
                    HostOpsMode::Fiber {
                        self_pid,
                        outbound,
                        traced_sends,
                        ..
                    } => match route {
                        SendRoute::Local(to) => {
                            if let Some(traced) = traced_sends.as_deref_mut() {
                                traced.push((to, payload.clone()));
                            }
                            outbound.push((local_pid(to), payload));
                        }
                        SendRoute::Remote(remote) => host.send_remote(*self_pid, &remote, &payload),
                        SendRoute::Dropped => {}
                    },
                    HostOpsMode::Thread { raw_ctx, .. } => {
                        if raw_ctx.is_cancelled() || host.stopped.load(Ordering::Acquire) {
                            return DevStatus::Cancelled as u32;
                        }
                        match route {
                            SendRoute::Local(to) => raw_ctx.send(to, payload),
                            SendRoute::Remote(remote) => {
                                host.send_remote(raw_ctx.pid(), &remote, &payload);
                            }
                            SendRoute::Dropped => {}
                        }
                    }
                    HostOpsMode::Start { .. } => return DevStatus::NotSupported as u32,
                }
                DevStatus::Ok as u32
            })
            .unwrap_or(DevStatus::AbiError as u32)
        },
        |_| DevStatus::Panicked as u32,
    )
}

fn host_export_slab(det: DetachedTerm, vm_table_id: u64) -> Result<DevOwnedSlab, DevStatus> {
    let pinned = PinnedDevSlab::try_from_detached(det, vm_table_id, false)?;
    try_pinned_to_owned_slab(pinned)
}

extern "C" fn host_thread_apply_cb(
    tok: *mut c_void,
    mod_atom: u32,
    fun_atom: u32,
    args_list: DevOwnedSlab,
    catch_exc: bool,
) -> DevStepOut {
    c_guard(
        || {
            let mut args_g = OwnedSlabGuard(args_list);
            ffi::with_host_ctx(tok, |ctx| {
                let HostOpsMode::Thread { raw_ctx, host, .. } = &ctx.mode else {
                    return thread_err_step(DevStatus::NotSupported);
                };
                if ctx.is_cancelled() {
                    return thread_err_step(DevStatus::Cancelled);
                }
                let (Some(mod_name), Some(fun_name)) =
                    (host.atoms.resolve(mod_atom), host.atoms.resolve(fun_atom))
                else {
                    return thread_err_step(DevStatus::BadArg);
                };
                let args_det = match take_host_owned_slab(&mut args_g.0, &host.resources) {
                    Ok(d) => d,
                    Err(s) => return thread_err_step(s),
                };
                let args = match unpack_proper_list(&args_det) {
                    Ok(v) => v,
                    Err(s) => return thread_err_step(s),
                };
                let vm_id = host.resources.table_id() as u64;
                match raw_ctx.apply_beam(mod_name, fun_name, args, catch_exc) {
                    None => thread_err_step(DevStatus::Cancelled),
                    Some(Ok(ret)) => match host_export_slab(ret, vm_id) {
                        Ok(sa) => thread_ok_step(
                            DevResumeKind::ApplyReturned,
                            0,
                            sa,
                            DevOwnedSlab::empty(),
                        ),
                        Err(s) => thread_err_step(s),
                    },
                    Some(Err(caught)) => {
                        let sa = match host_export_slab(caught.reason, vm_id) {
                            Ok(s) => s,
                            Err(e) => return thread_err_step(e),
                        };
                        let mut ga = OwnedSlabGuard(sa);
                        let sb = match host_export_slab(caught.stacktrace, vm_id) {
                            Ok(s) => s,
                            Err(e) => return thread_err_step(e),
                        };
                        let taken_a = core::mem::replace(&mut ga.0, DevOwnedSlab::empty());
                        thread_ok_step(
                            DevResumeKind::ApplyRaised,
                            caught.class.as_atom().unwrap_or(ATOM_ERROR),
                            taken_a,
                            sb,
                        )
                    }
                }
            })
            .unwrap_or_else(|| thread_err_step(DevStatus::AbiError))
        },
        |_| thread_err_step(DevStatus::Panicked),
    )
}

extern "C" fn host_thread_call_gen_cb(
    tok: *mut c_void,
    dest: DevOwnedSlab,
    req: DevOwnedSlab,
    has_timeout: bool,
    timeout_ms: u64,
) -> DevStepOut {
    c_guard(
        || {
            let mut dest_g = OwnedSlabGuard(dest);
            let mut req_g = OwnedSlabGuard(req);
            ffi::with_host_ctx(tok, |ctx| {
                let HostOpsMode::Thread { raw_ctx, host, .. } = &ctx.mode else {
                    return thread_err_step(DevStatus::NotSupported);
                };
                if ctx.is_cancelled() {
                    return thread_err_step(DevStatus::Cancelled);
                }
                if host.check_send_surface().is_err() {
                    return thread_err_step(DevStatus::NotSupported);
                }
                let dest_det = match take_host_owned_slab(&mut dest_g.0, &host.resources) {
                    Ok(d) => d,
                    Err(s) => return thread_err_step(s),
                };
                let dst = match decode_dev_dest(&dest_det, host) {
                    Ok(d) => d,
                    Err(s) => return thread_err_step(s),
                };
                if host.check_dest_owner(&dst).is_err() {
                    return thread_err_step(DevStatus::BadArg);
                }
                let vm_id = host.resources.table_id() as u64;
                let Some(target_raw) = host.resolve_dest(&dst) else {
                    let noproc =
                        DetachedTerm::immediate(RawWord::atom(host.atoms.intern("noproc")));
                    return match host_export_slab(noproc, vm_id) {
                        Ok(s) => {
                            thread_ok_step(DevResumeKind::CallDown, 0, s, DevOwnedSlab::empty())
                        }
                        Err(e) => thread_err_step(e),
                    };
                };
                if target_raw == raw_ctx.pid() {
                    return thread_err_step(DevStatus::InvalidState);
                }
                let req_det = match take_host_owned_slab(&mut req_g.0, &host.resources) {
                    Ok(d) => d,
                    Err(s) => return thread_err_step(s),
                };
                match raw_ctx.call_gen_server(
                    target_raw,
                    req_det,
                    leaf_call_deadline(host, has_timeout.then_some(timeout_ms)),
                ) {
                    None => thread_err_step(DevStatus::Cancelled),
                    Some(CallWaitOutcome::Reply(reply)) => match host_export_slab(reply, vm_id) {
                        Ok(s) => {
                            thread_ok_step(DevResumeKind::CallReplied, 0, s, DevOwnedSlab::empty())
                        }
                        Err(e) => thread_err_step(e),
                    },
                    Some(CallWaitOutcome::Down(reason)) => match host_export_slab(reason, vm_id) {
                        Ok(s) => {
                            thread_ok_step(DevResumeKind::CallDown, 0, s, DevOwnedSlab::empty())
                        }
                        Err(e) => thread_err_step(e),
                    },
                    Some(CallWaitOutcome::Timeout) => thread_ok_step(
                        DevResumeKind::CallTimeout,
                        0,
                        DevOwnedSlab::empty(),
                        DevOwnedSlab::empty(),
                    ),
                }
            })
            .unwrap_or_else(|| thread_err_step(DevStatus::AbiError))
        },
        |_| thread_err_step(DevStatus::Panicked),
    )
}

extern "C" fn host_thread_sleep_cb(tok: *mut c_void, delay_ms: u64) -> u32 {
    c_guard(
        || {
            ffi::with_host_ctx(tok, |ctx| {
                let HostOpsMode::Thread { raw_ctx, .. } = &ctx.mode else {
                    return DevStatus::NotSupported as u32;
                };
                if ctx.is_cancelled() {
                    return DevStatus::Cancelled as u32;
                }
                if raw_ctx.sleep_with_cancel(Duration::from_millis(delay_ms)) {
                    DevStatus::Ok as u32
                } else {
                    DevStatus::Cancelled as u32
                }
            })
            .unwrap_or(DevStatus::AbiError as u32)
        },
        |_| DevStatus::Panicked as u32,
    )
}

fn host_thread_pdict_common(
    tok: *mut c_void,
    key: DevOwnedSlab,
    val: Option<DevOwnedSlab>,
) -> DevStepOut {
    c_guard(
        || {
            let mut key_g = OwnedSlabGuard(key);
            let mut val_g = val.map(OwnedSlabGuard);
            ffi::with_host_ctx(tok, |ctx| {
                let HostOpsMode::Thread { raw_ctx, host, .. } = &ctx.mode else {
                    return thread_err_step(DevStatus::NotSupported);
                };
                if ctx.is_cancelled() {
                    return thread_err_step(DevStatus::Cancelled);
                }
                let surface = if val_g.is_some() {
                    host.check_pdict_surface("put", 2)
                } else {
                    host.check_pdict_surface("get", 1)
                };
                if surface.is_err() {
                    return thread_err_step(DevStatus::NotSupported);
                }
                let key_det = match take_host_owned_slab(&mut key_g.0, &host.resources) {
                    Ok(d) => d,
                    Err(s) => return thread_err_step(s),
                };
                let val_det = match val_g.as_mut() {
                    Some(vg) => match take_host_owned_slab(&mut vg.0, &host.resources) {
                        Ok(d) => Some(d),
                        Err(s) => return thread_err_step(s),
                    },
                    None => None,
                };
                match raw_ctx.pdict_exact(key_det, val_det) {
                    None => thread_err_step(DevStatus::Cancelled),
                    Some(Some(prev)) => {
                        let vm_id = host.resources.table_id() as u64;
                        match host_export_slab(prev, vm_id) {
                            Ok(s) => thread_ok_step(
                                DevResumeKind::PdictValue,
                                0,
                                s,
                                DevOwnedSlab::empty(),
                            ),
                            Err(e) => thread_err_step(e),
                        }
                    }
                    Some(None) => thread_ok_step(
                        DevResumeKind::PdictAbsent,
                        0,
                        DevOwnedSlab::empty(),
                        DevOwnedSlab::empty(),
                    ),
                }
            })
            .unwrap_or_else(|| thread_err_step(DevStatus::AbiError))
        },
        |_| thread_err_step(DevStatus::Panicked),
    )
}

extern "C" fn host_thread_pdict_get_cb(tok: *mut c_void, key: DevOwnedSlab) -> DevStepOut {
    host_thread_pdict_common(tok, key, None)
}

extern "C" fn host_thread_pdict_put_cb(
    tok: *mut c_void,
    key: DevOwnedSlab,
    val: DevOwnedSlab,
) -> DevStepOut {
    host_thread_pdict_common(tok, key, Some(val))
}

// ============================================================================
// Host-Side `ReentrantStartFn` & Concurrent Async / Fiber / Thread Drivers
// ============================================================================

pub(super) struct ResumeArgs<'a> {
    pub(super) state_tok: usize,
    kind: u32,
    exc_class_atom: u32,
    payload_a: Option<&'a PinnedDevSlab>,
    payload_b: Option<&'a PinnedDevSlab>,
    waker: DevWaker,
}

impl ResumeArgs<'_> {
    pub(super) fn into_raw(self) -> DevResumeIn {
        DevResumeIn {
            struct_size: size_of::<DevResumeIn>(),
            kind: self.kind,
            exc_class_atom: self.exc_class_atom,
            payload_a: self
                .payload_a
                .map_or_else(DevSlabView::empty, PinnedDevSlab::view),
            payload_b: self
                .payload_b
                .map_or_else(DevSlabView::empty, PinnedDevSlab::view),
            waker: self.waker,
        }
    }
}

pub(super) enum HostInvoke<'a> {
    Start(DevStartFn, &'a HostStartArgs<'a>),
    Resume(DevResumeFn, ResumeArgs<'a>),
}

pub(super) enum HostInvokeOut {
    Start(DevStartOut),
    Resume(DevStepOut),
}

enum HostResumeInput {
    Poll,
    ApplyReturned(DetachedTerm),
    ApplyRaised {
        class_atom: u32,
        reason: DetachedTerm,
        stacktrace: DetachedTerm,
    },
    CallReplied(DetachedTerm),
    CallDown {
        code: u32,
        reason: DetachedTerm,
    },
    CallTimeout,
    SleepFired,
    PdictValue(DetachedTerm),
    PdictAbsent,
    #[allow(dead_code)]
    Cancelled,
}

fn invoke_dev_resume(
    state: &DevOwnedState,
    input: HostResumeInput,
    waker: Option<&Waker>,
    ctx: &mut HostOpsCtx<'_>,
) -> StepOutGuard {
    let vm_table_id = ctx.vm_id();
    let pin = |det| PinnedDevSlab::try_from_detached(det, vm_table_id, false);
    let (kind, exc_class_atom, pin_a, pin_b) = match input {
        HostResumeInput::Poll => (DevResumeKind::Poll, 0, None, None),
        HostResumeInput::ApplyReturned(det) => match pin(det) {
            Ok(p) => (DevResumeKind::ApplyReturned, 0, Some(p), None),
            Err(_) => return StepOutGuard(bif_err_step_out(BifErr::SystemLimit)),
        },
        HostResumeInput::ApplyRaised {
            class_atom,
            reason,
            stacktrace,
        } => match (pin(reason), pin(stacktrace)) {
            (Ok(pa), Ok(pb)) => (DevResumeKind::ApplyRaised, class_atom, Some(pa), Some(pb)),
            _ => return StepOutGuard(bif_err_step_out(BifErr::SystemLimit)),
        },
        HostResumeInput::CallReplied(det) => match pin(det) {
            Ok(p) => (DevResumeKind::CallReplied, 0, Some(p), None),
            Err(_) => return StepOutGuard(bif_err_step_out(BifErr::SystemLimit)),
        },
        HostResumeInput::CallDown { code, reason } => match pin(reason) {
            Ok(p) => (DevResumeKind::CallDown, code, Some(p), None),
            Err(_) => return StepOutGuard(bif_err_step_out(BifErr::SystemLimit)),
        },
        HostResumeInput::CallTimeout => (DevResumeKind::CallTimeout, 0, None, None),
        HostResumeInput::SleepFired => (DevResumeKind::SleepFired, 0, None, None),
        HostResumeInput::PdictValue(det) => match pin(det) {
            Ok(p) => (DevResumeKind::PdictValue, 0, Some(p), None),
            Err(_) => return StepOutGuard(bif_err_step_out(BifErr::SystemLimit)),
        },
        HostResumeInput::PdictAbsent => (DevResumeKind::PdictAbsent, 0, None, None),
        HostResumeInput::Cancelled => (DevResumeKind::Cancelled, 0, None, None),
    };
    let waker_guard = match waker {
        Some(w) => match waker_into_dev_waker(w.clone()) {
            Ok(dw) => Some(DevWakerGuard(dw)),
            Err(_) => return StepOutGuard(bif_err_step_out(BifErr::SystemLimit)),
        },
        None => None,
    };
    let borrowed_waker = waker_guard
        .as_ref()
        .map_or_else(DevWaker::empty, |g| DevWaker {
            data: g.0.data,
            wake_fn: g.0.wake_fn,
            clone_fn: g.0.clone_fn,
            drop_fn: g.0.drop_fn,
        });
    let args = ResumeArgs {
        state_tok: state.token,
        kind: kind as u32,
        exc_class_atom,
        payload_a: pin_a.as_ref(),
        payload_b: pin_b.as_ref(),
        waker: borrowed_waker,
    };
    let HostInvokeOut::Resume(out) =
        ffi::invoke_host(ctx, HostInvoke::Resume(state.record.resume_fn, args))
    else {
        return StepOutGuard(bif_err_step_out(BifErr::BadArg));
    };
    drop(waker_guard);
    drop(pin_b);
    drop(pin_a);
    StepOutGuard(out)
}

fn terminal_step_out_to_outcome(
    mut guard: StepOutGuard,
    record: &DevGenerationRecord,
    atoms: &AtomTable,
    resources: &SharedColdResourceTable,
) -> AsyncFunOutcome {
    match DevStepKind::from_u32(guard.0.kind) {
        Some(DevStepKind::Done) => match take_host_owned_slab(&mut guard.0.slab_a, resources) {
            Ok(det) => AsyncFunOutcome::Returned(det),
            Err(_) => AsyncFunOutcome::Raised {
                class_atom: ATOM_ERROR,
                reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
                stacktrace: None,
                error_info_module: record.error_info_module,
            },
        },
        Some(DevStepKind::Raised) => {
            let reason = match take_host_owned_slab(&mut guard.0.slab_a, resources) {
                Ok(det) => det,
                Err(_) => DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
            };
            let stacktrace = if guard.0.aux_u64 == 1 {
                take_host_owned_slab(&mut guard.0.slab_b, resources).ok()
            } else {
                None
            };
            let error_info_module = (stacktrace.is_none() && guard.0.mod_atom != 0)
                .then_some(record.error_info_module)
                .flatten();
            AsyncFunOutcome::Raised {
                class_atom: guard.0.flags,
                reason,
                stacktrace,
                error_info_module,
            }
        }
        Some(DevStepKind::Panicked) => {
            let msg = take_panic_detail_msg(&mut guard.0.slab_a, atoms, resources);
            panic_message_to_outcome(&msg, atoms)
        }
        Some(DevStepKind::BifError) => {
            let err = BifErr::from_code(guard.0.flags as u8);
            AsyncFunOutcome::Raised {
                class_atom: ATOM_ERROR,
                reason: bif_err_reason_detached(atoms, err),
                stacktrace: None,
                error_info_module: record.error_info_module,
            }
        }
        _ => AsyncFunOutcome::Raised {
            class_atom: ATOM_ERROR,
            reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
            stacktrace: None,
            error_info_module: record.error_info_module,
        },
    }
}

fn detach_start_args<'call>(
    env: &CoreBifEnv<'_, 'call, '_>,
    args: &[BifVal<'call>],
) -> Result<Vec<PinnedDevSlab>, ReentrantStartErr> {
    let vm_table_id = env.meta.resources.table_id() as u64;
    let mut slabs = Vec::with_capacity(args.len());
    for &arg in args {
        let raw = arg.raw(BIF_RAW);
        if !raw.is_direct_ptr() && raw.tag() != TAG_OVERFLOW {
            slabs.push(PinnedDevSlab::immediate(raw, vm_table_id));
        } else {
            let slab = DetachedTermSlab::from_heap(&env.ctx.heap, raw)
                .map_err(|_| ReentrantStartErr::Fast(BifErr::SystemLimit))?;
            let det = slab_to_detached_term(&slab)
                .map_err(|_| ReentrantStartErr::Fast(BifErr::SystemLimit))?;
            let pinned = PinnedDevSlab::try_from_detached(det, vm_table_id, false)
                .map_err(|_| ReentrantStartErr::Fast(BifErr::SystemLimit))?;
            slabs.push(pinned);
        }
    }
    Ok(slabs)
}

/// Canonical host `ReentrantStartFn` wired into every dev-reloaded reentrant `CoreBifRegistration`.
/// Leaf decoders borrow arguments without access to the caller's mutable heap.
/// Their results still pass through the leaf resume and finish protocol.
pub(crate) fn host_dev_reentrant_start<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    caller_pid: RawWord,
    dylib_gen: u32,
    dev_entry_id: u64,
) -> Result<ReentrantStartOutcome, ReentrantStartErr> {
    let record =
        get_dev_reentrant_gen(dev_entry_id).ok_or(ReentrantStartErr::Fast(BifErr::BadArg))?;
    let raw_args: Vec<RawWord>;
    let start_args = match record.start_mode {
        DevStartMode::DetachedSlabs => HostStartArgs::Slabs(detach_start_args(env, args)?),
        DevStartMode::ScopedTurn => {
            raw_args = args.iter().map(|arg| arg.raw(BIF_RAW)).collect();
            HostStartArgs::Turn(HostTurnView::new(env, &raw_args))
        }
    };
    if dreamvm_core_heap::quota::is_current_isolate_terminated() {
        return Err(ReentrantStartErr::Fast(BifErr::SystemLimit));
    }
    let effective_gen = if dylib_gen != 0 {
        dylib_gen
    } else {
        record.dylib_gen
    };
    let mut ops_ctx = HostOpsCtx {
        dylib_gen: effective_gen,
        caller_pid: caller_pid.0,
        mode: HostOpsMode::Start {
            atoms: env.meta.atoms,
            nodes: env.meta.atoms.node_table(),
            resources: env.meta.resources,
        },
    };
    let HostInvokeOut::Start(mut out) = ffi::invoke_host(
        &mut ops_ctx,
        HostInvoke::Start(record.start_fn, &start_args),
    ) else {
        return Err(ReentrantStartErr::Fast(BifErr::BadArg));
    };
    drop(start_args);

    match DevStatus::from_u32(out.status) {
        Some(DevStatus::Ok) if !out.state.is_null() => {
            free_dev_owned_slab(&mut out.detail);
            let schedule = record.schedule;
            let owned = DevOwnedState::new(out.state.addr(), record);
            match schedule {
                ReentrantBifSchedule::Async => {
                    Ok(ReentrantStartOutcome::Parked(build_host_async_task(owned)))
                }
                #[cfg(feature = "fiber")]
                ReentrantBifSchedule::Fiber => {
                    Ok(ReentrantStartOutcome::Parked(build_host_fiber_task(owned)))
                }
                #[cfg(not(feature = "fiber"))]
                ReentrantBifSchedule::Fiber => Err(ReentrantStartErr::Fast(BifErr::BadArg)),
                ReentrantBifSchedule::Thread => {
                    Ok(ReentrantStartOutcome::Parked(build_host_thread_task(owned)))
                }
            }
        }
        Some(DevStatus::BadArg) => {
            free_dev_owned_slab(&mut out.detail);
            let err = if out.bif_err_code == 0 {
                BifErr::BadArg
            } else {
                BifErr::from_code(out.bif_err_code)
            };
            Err(ReentrantStartErr::Fast(err))
        }
        Some(DevStatus::SystemLimit | DevStatus::OutOfMemory) => {
            free_dev_owned_slab(&mut out.detail);
            Err(ReentrantStartErr::Fast(BifErr::SystemLimit))
        }
        Some(DevStatus::Panicked) => {
            let msg = take_panic_detail_msg(&mut out.detail, env.meta.atoms, env.meta.resources);
            Err(ReentrantStartErr::Panicked(msg))
        }
        _ => {
            free_dev_owned_slab(&mut out.detail);
            Err(ReentrantStartErr::Fast(BifErr::BadArg))
        }
    }
}

/// The deadline of a leaf's call, whose ABI carries a timeout in milliseconds.
fn leaf_call_deadline(host: &ReentrantBifHost, timeout_ms: Option<u64>) -> CallDeadline {
    host.call_deadline(timeout_ms.map_or(Duration::MAX, Duration::from_millis))
}

enum DecodedAsyncStep {
    ApplyBeam {
        mod_name: String,
        fun_name: String,
        args: Vec<DetachedTerm>,
        catch_exceptions: bool,
    },
    CallGen {
        dest: DetachedTerm,
        req: DetachedTerm,
        deadline: CallDeadline,
    },
    Sleep {
        delay_ms: u64,
    },
    PdictGet {
        key: DetachedTerm,
    },
    PdictPut {
        key: DetachedTerm,
        val: DetachedTerm,
    },
    Finish(AsyncFunOutcome),
}

fn decode_async_step(
    mut guard: StepOutGuard,
    record: &DevGenerationRecord,
    host: &ReentrantBifHost,
) -> DecodedAsyncStep {
    let badarg = || {
        DecodedAsyncStep::Finish(AsyncFunOutcome::Raised {
            class_atom: ATOM_ERROR,
            reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
            stacktrace: None,
            error_info_module: record.error_info_module,
        })
    };
    match DevStepKind::from_u32(guard.0.kind) {
        Some(DevStepKind::ApplyBeam) => {
            let (Some(mod_name), Some(fun_name)) = (
                host.atoms.resolve(guard.0.mod_atom),
                host.atoms.resolve(guard.0.fun_atom),
            ) else {
                return badarg();
            };
            let Ok(args_det) = take_host_owned_slab(&mut guard.0.slab_a, &host.resources) else {
                return badarg();
            };
            let Ok(args) = unpack_proper_list(&args_det) else {
                return badarg();
            };
            DecodedAsyncStep::ApplyBeam {
                mod_name,
                fun_name,
                args,
                catch_exceptions: (guard.0.flags & 1) != 0,
            }
        }
        Some(DevStepKind::CallGen) => {
            let Ok(dest) = take_host_owned_slab(&mut guard.0.slab_a, &host.resources) else {
                return badarg();
            };
            let Ok(req) = take_host_owned_slab(&mut guard.0.slab_b, &host.resources) else {
                return badarg();
            };
            let timeout_ms = ((guard.0.flags & 1) != 0).then_some(guard.0.aux_u64);
            DecodedAsyncStep::CallGen {
                dest,
                req,
                deadline: leaf_call_deadline(host, timeout_ms),
            }
        }
        Some(DevStepKind::Sleep) => DecodedAsyncStep::Sleep {
            delay_ms: guard.0.aux_u64,
        },
        Some(DevStepKind::PdictGet) => {
            let Ok(key) = take_host_owned_slab(&mut guard.0.slab_a, &host.resources) else {
                return badarg();
            };
            DecodedAsyncStep::PdictGet { key }
        }
        Some(DevStepKind::PdictPut) => {
            let Ok(key) = take_host_owned_slab(&mut guard.0.slab_a, &host.resources) else {
                return badarg();
            };
            let Ok(val) = take_host_owned_slab(&mut guard.0.slab_b, &host.resources) else {
                return badarg();
            };
            DecodedAsyncStep::PdictPut { key, val }
        }
        _ => DecodedAsyncStep::Finish(terminal_step_out_to_outcome(
            guard,
            record,
            &host.atoms,
            &host.resources,
        )),
    }
}

/// Waker wrapper tracking leaf-initiated wakes so an in-flight host operation (`CallGen`,
/// `Sleep`, `ApplyBeam`, `Pdict`) never starves a competing branch in a leaf `select!`.
struct LeafWakeSignal {
    woken: AtomicBool,
    host_waker: Mutex<Waker>,
}

impl LeafWakeSignal {
    fn new(waker: Waker) -> Arc<Self> {
        Arc::new(Self {
            woken: AtomicBool::new(false),
            host_waker: Mutex::new(waker),
        })
    }

    fn update_host_waker(&self, waker: &Waker) {
        let mut g = self
            .host_waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !g.will_wake(waker) {
            *g = waker.clone();
        }
    }
}

impl Wake for LeafWakeSignal {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.woken.store(true, Ordering::Release);
        let w = self
            .host_waker
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        w.wake_by_ref();
    }
}

enum ActiveOpDone {
    Resume(HostResumeInput),
    Finish(AsyncFunOutcome),
}

type ActiveHostFuture = Pin<Box<dyn Future<Output = ActiveOpDone> + Send + 'static>>;

#[allow(clippy::result_large_err)]
fn start_async_host_op(
    decoded: DecodedAsyncStep,
    handle: &AsyncHandle,
    host: &Arc<ReentrantBifHost>,
    record: &Arc<DevGenerationRecord>,
    self_pid: RawWord,
) -> Result<ActiveHostFuture, ActiveOpDone> {
    match decoded {
        DecodedAsyncStep::ApplyBeam {
            mod_name,
            fun_name,
            args,
            catch_exceptions,
        } => {
            let h = handle.clone();
            Ok(Box::pin(async move {
                match h.apply_beam_caught(&mod_name, &fun_name, args).await {
                    Ok(ret) => ActiveOpDone::Resume(HostResumeInput::ApplyReturned(ret)),
                    Err(caught) if catch_exceptions => {
                        ActiveOpDone::Resume(HostResumeInput::ApplyRaised {
                            class_atom: caught.class.as_atom().unwrap_or(ATOM_ERROR),
                            reason: caught.reason,
                            stacktrace: caught.stacktrace,
                        })
                    }
                    Err(caught) => ActiveOpDone::Finish(AsyncFunOutcome::Raised {
                        class_atom: caught.class.as_atom().unwrap_or(ATOM_ERROR),
                        reason: caught.reason,
                        stacktrace: Some(caught.stacktrace),
                        error_info_module: None,
                    }),
                }
            }))
        }
        DecodedAsyncStep::CallGen {
            dest,
            req,
            deadline,
        } => {
            if host.check_send_surface().is_err() {
                return Err(ActiveOpDone::Resume(HostResumeInput::CallDown {
                    code: CALL_DOWN_UNDEF,
                    reason: DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)),
                }));
            }
            let Ok(dst) = decode_dev_dest(&dest, host) else {
                return Err(ActiveOpDone::Finish(AsyncFunOutcome::Raised {
                    class_atom: ATOM_ERROR,
                    reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
                    stacktrace: None,
                    error_info_module: record.error_info_module,
                }));
            };
            if host.check_dest_owner(&dst).is_err() {
                return Err(ActiveOpDone::Resume(HostResumeInput::CallDown {
                    code: CALL_DOWN_FOREIGN,
                    reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
                }));
            }
            let Some(target_raw) = host.resolve_dest(&dst) else {
                return Err(ActiveOpDone::Resume(HostResumeInput::CallDown {
                    code: CALL_DOWN_REASON,
                    reason: DetachedTerm::immediate(RawWord::atom(host.atoms.intern("noproc"))),
                }));
            };
            if target_raw == self_pid {
                return Err(ActiveOpDone::Resume(HostResumeInput::CallDown {
                    code: CALL_DOWN_SELF,
                    reason: DetachedTerm::immediate(RawWord::atom(
                        host.atoms.intern("calling_self"),
                    )),
                }));
            }
            let pending = handle.call_gen_server_timeout(target_raw, req, deadline);
            Ok(Box::pin(async move {
                match pending.await {
                    Ok(reply) => ActiveOpDone::Resume(HostResumeInput::CallReplied(reply)),
                    Err(CallWaitErr::Down(reason)) => {
                        ActiveOpDone::Resume(HostResumeInput::CallDown {
                            code: CALL_DOWN_REASON,
                            reason,
                        })
                    }
                    Err(CallWaitErr::Timeout) => ActiveOpDone::Resume(HostResumeInput::CallTimeout),
                }
            }))
        }
        DecodedAsyncStep::Sleep { delay_ms } => {
            let h = handle.clone();
            Ok(Box::pin(async move {
                h.sleep_ms(delay_ms).await;
                ActiveOpDone::Resume(HostResumeInput::SleepFired)
            }))
        }
        DecodedAsyncStep::PdictGet { key } => {
            if host.check_pdict_surface("get", 1).is_err() {
                return Err(ActiveOpDone::Resume(HostResumeInput::ApplyRaised {
                    class_atom: ATOM_ERROR,
                    reason: DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)),
                    stacktrace: DetachedTerm::immediate(RawWord::nil()),
                }));
            }
            let h = handle.clone();
            Ok(Box::pin(async move {
                match h.pdict_exact(key, None).await {
                    Some(val) => ActiveOpDone::Resume(HostResumeInput::PdictValue(val)),
                    None => ActiveOpDone::Resume(HostResumeInput::PdictAbsent),
                }
            }))
        }
        DecodedAsyncStep::PdictPut { key, val } => {
            if host.check_pdict_surface("put", 2).is_err() {
                return Err(ActiveOpDone::Resume(HostResumeInput::ApplyRaised {
                    class_atom: ATOM_ERROR,
                    reason: DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)),
                    stacktrace: DetachedTerm::immediate(RawWord::nil()),
                }));
            }
            let h = handle.clone();
            Ok(Box::pin(async move {
                match h.pdict_exact(key, Some(val)).await {
                    Some(prev) => ActiveOpDone::Resume(HostResumeInput::PdictValue(prev)),
                    None => ActiveOpDone::Resume(HostResumeInput::PdictAbsent),
                }
            }))
        }
        DecodedAsyncStep::Finish(outcome) => Err(ActiveOpDone::Finish(outcome)),
    }
}

fn build_host_async_task(state: DevOwnedState) -> PreparedReentrantBox {
    box_async_task(move |start_args: AsyncBifStartArgs| {
        Box::pin(async move {
            let state = state;
            let (handle, host, owner) = start_args.into_parts();
            let self_pid = handle.pid();
            let signal = LeafWakeSignal::new(Waker::noop().clone());
            let mut active_op: Option<ActiveHostFuture> = None;
            let mut pending_input: Option<HostResumeInput> = Some(HostResumeInput::Poll);
            let mut yields_this_turn = 0u8;

            core::future::poll_fn(|cx| {
                signal.update_host_waker(cx.waker());
                loop {
                    if pending_input.is_none()
                        && let Some(op) = active_op.as_mut()
                    {
                        match op.as_mut().poll(cx) {
                            Poll::Ready(ActiveOpDone::Resume(input)) => {
                                active_op = None;
                                pending_input = Some(input);
                            }
                            Poll::Ready(ActiveOpDone::Finish(outcome)) => {
                                active_op = None;
                                return Poll::Ready(outcome);
                            }
                            Poll::Pending => {
                                if signal.woken.swap(false, Ordering::AcqRel) {
                                    pending_input = Some(HostResumeInput::Poll);
                                } else {
                                    return Poll::Pending;
                                }
                            }
                        }
                    }

                    let input = pending_input.take().unwrap_or(HostResumeInput::Poll);
                    let leaf_waker = Waker::from(Arc::clone(&signal));
                    let mut ops_ctx = HostOpsCtx {
                        dylib_gen: state.record.dylib_gen,
                        caller_pid: self_pid.0,
                        mode: HostOpsMode::Async {
                            handle: &handle,
                            host: &host,
                            owner: &owner,
                        },
                    };
                    let guard = invoke_dev_resume(&state, input, Some(&leaf_waker), &mut ops_ctx);
                    let flags = guard.0.flags;
                    match DevStepKind::from_u32(guard.0.kind) {
                        Some(DevStepKind::Pending) => {
                            drop(guard);
                            if (flags & STEP_FLAG_CANCELLED_OP) != 0 {
                                active_op = None;
                            }
                            yields_this_turn = 0;
                            return Poll::Pending;
                        }
                        Some(DevStepKind::Yield) => {
                            drop(guard);
                            if (flags & STEP_FLAG_CANCELLED_OP) != 0 {
                                active_op = None;
                            }
                            if yields_this_turn < 8 {
                                yields_this_turn += 1;
                                pending_input = Some(HostResumeInput::Poll);
                            } else {
                                yields_this_turn = 0;
                                signal.woken.store(true, Ordering::Release);
                                cx.waker().wake_by_ref();
                                return Poll::Pending;
                            }
                        }
                        _ => {
                            yields_this_turn = 0;
                            let decoded = decode_async_step(guard, &state.record, &host);
                            // Any terminal outcome or new host operation supersedes any prior op.
                            active_op = None;
                            match start_async_host_op(
                                decoded,
                                &handle,
                                &host,
                                &state.record,
                                self_pid,
                            ) {
                                Ok(fut) => {
                                    active_op = Some(fut);
                                }
                                Err(ActiveOpDone::Resume(input)) => {
                                    pending_input = Some(input);
                                }
                                Err(ActiveOpDone::Finish(outcome)) => {
                                    return Poll::Ready(outcome);
                                }
                            }
                        }
                    }
                }
            })
            .await
        })
    })
}

#[cfg(feature = "fiber")]
enum DevFiberWait {
    Ready(HostResumeInput),
    Sleeping,
    WaitingCallOutcome,
    WaitingApplyBeam { catch_exceptions: bool },
    Done,
}

/// Scheduler-pinned `FiberCoroutine` driving a dev-reloaded leaf's single `PinnedCoroutine`.
///
/// Field declaration order guarantees `state` (`drop_fn` unwinding the leaf coroutine stack)
/// runs **before** `_quota_guard` refunds persistent stack bytes to `IsolateQuotaAccount`.
#[cfg(feature = "fiber")]
struct DevFiberCoro {
    state: Option<DevOwnedState>,
    _quota_guard: Option<FiberStackQuotaGuard>,
    host: Arc<ReentrantBifHost>,
    owner: CoreResourceOwner,
    outcome_slot: Arc<Mutex<Option<AsyncFunOutcome>>>,
    wait_state: DevFiberWait,
}

#[cfg(feature = "fiber")]
impl DevFiberCoro {
    fn finish(&mut self, outcome: AsyncFunOutcome) -> FiberStep {
        *self
            .outcome_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        self.state = None;
        self.wait_state = DevFiberWait::Done;
        FiberStep::Done(RawWord::atom(dreamvm_core_word::ATOM_OK))
    }
}

#[cfg(feature = "fiber")]
impl FiberCoroutine for DevFiberCoro {
    #[allow(clippy::too_many_lines)]
    fn resume(&mut self, raw_ctx: &mut FiberCtx<'_>) -> FiberStep {
        let mut next_input = match core::mem::replace(
            &mut self.wait_state,
            DevFiberWait::Ready(HostResumeInput::Poll),
        ) {
            DevFiberWait::Ready(input) => input,
            DevFiberWait::Sleeping => HostResumeInput::SleepFired,
            DevFiberWait::WaitingCallOutcome => match raw_ctx.call_outcome.take() {
                Some(CallWaitOutcome::Reply(det)) => HostResumeInput::CallReplied(det),
                Some(CallWaitOutcome::Down(reason)) => HostResumeInput::CallDown {
                    code: CALL_DOWN_REASON,
                    reason,
                },
                Some(CallWaitOutcome::Timeout) => HostResumeInput::CallTimeout,
                None => {
                    self.wait_state = DevFiberWait::WaitingCallOutcome;
                    return FiberStep::WaitNative;
                }
            },
            DevFiberWait::WaitingApplyBeam { catch_exceptions } => {
                match raw_ctx.apply_outcome.take() {
                    Some(BoundaryOutcome::Returned(w)) => {
                        HostResumeInput::ApplyReturned(DetachedTerm::from_owner(raw_ctx.heap, w))
                    }
                    Some(BoundaryOutcome::Caught {
                        class,
                        reason,
                        stacktrace,
                    }) => {
                        let class_atom = class.as_atom().unwrap_or(ATOM_ERROR);
                        let reason_det = DetachedTerm::from_owner(raw_ctx.heap, reason);
                        let trace_det = DetachedTerm::from_owner(raw_ctx.heap, stacktrace);
                        if catch_exceptions {
                            HostResumeInput::ApplyRaised {
                                class_atom,
                                reason: reason_det,
                                stacktrace: trace_det,
                            }
                        } else {
                            return self.finish(AsyncFunOutcome::Raised {
                                class_atom,
                                reason: reason_det,
                                stacktrace: Some(trace_det),
                                error_info_module: None,
                            });
                        }
                    }
                    None => HostResumeInput::Cancelled,
                }
            }
            DevFiberWait::Done => {
                self.wait_state = DevFiberWait::Done;
                return FiberStep::Done(RawWord::atom(dreamvm_core_word::ATOM_OK));
            }
        };

        for _ in 0..64 {
            let Some(state) = self.state.as_ref() else {
                self.wait_state = DevFiberWait::Done;
                return FiberStep::Done(RawWord::atom(dreamvm_core_word::ATOM_OK));
            };
            let record = Arc::clone(&state.record);
            let guard = {
                let mut ops_ctx = HostOpsCtx {
                    dylib_gen: record.dylib_gen,
                    caller_pid: raw_ctx.self_pid.0,
                    mode: HostOpsMode::Fiber {
                        self_pid: raw_ctx.self_pid,
                        outbound: raw_ctx.outbound,
                        traced_sends: raw_ctx.traced_sends.as_deref_mut(),
                        host: &self.host,
                        owner: &self.owner,
                    },
                };
                invoke_dev_resume(state, next_input, None, &mut ops_ctx)
            };
            match DevStepKind::from_u32(guard.0.kind) {
                Some(DevStepKind::Pending | DevStepKind::Yield) => {
                    drop(guard);
                    self.wait_state = DevFiberWait::Ready(HostResumeInput::Poll);
                    return FiberStep::Yield;
                }
                _ => match decode_async_step(guard, &record, &self.host) {
                    DecodedAsyncStep::ApplyBeam {
                        mod_name,
                        fun_name,
                        args,
                        catch_exceptions,
                    } => {
                        let raw_args = args
                            .iter()
                            .map(|d| d.materialize_into(raw_ctx.heap))
                            .collect();
                        self.wait_state = DevFiberWait::WaitingApplyBeam { catch_exceptions };
                        return FiberStep::ApplyBeam {
                            mod_name,
                            fun_name,
                            args: raw_args,
                            catch_exceptions,
                        };
                    }
                    DecodedAsyncStep::CallGen {
                        dest,
                        req,
                        deadline,
                    } => {
                        if self.host.check_send_surface().is_err() {
                            next_input = HostResumeInput::CallDown {
                                code: CALL_DOWN_UNDEF,
                                reason: DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)),
                            };
                            continue;
                        }
                        let Ok(dst) = decode_dev_dest(&dest, &self.host) else {
                            return self.finish(AsyncFunOutcome::Raised {
                                class_atom: ATOM_ERROR,
                                reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
                                stacktrace: None,
                                error_info_module: record.error_info_module,
                            });
                        };
                        if self.host.check_dest_owner(&dst).is_err() {
                            next_input = HostResumeInput::CallDown {
                                code: CALL_DOWN_FOREIGN,
                                reason: DetachedTerm::immediate(RawWord::atom(ATOM_BADARG)),
                            };
                            continue;
                        }
                        let Some(target_raw) = self.host.resolve_dest(&dst) else {
                            next_input = HostResumeInput::CallDown {
                                code: CALL_DOWN_REASON,
                                reason: DetachedTerm::immediate(RawWord::atom(
                                    self.host.atoms.intern("noproc"),
                                )),
                            };
                            continue;
                        };
                        if target_raw == raw_ctx.self_pid {
                            next_input = HostResumeInput::CallDown {
                                code: CALL_DOWN_SELF,
                                reason: DetachedTerm::immediate(RawWord::atom(
                                    self.host.atoms.intern("calling_self"),
                                )),
                            };
                            continue;
                        }
                        self.wait_state = DevFiberWait::WaitingCallOutcome;
                        return FiberStep::StartCall {
                            target: target_raw,
                            req_payload: req,
                            deadline,
                        };
                    }
                    DecodedAsyncStep::Sleep { delay_ms } => {
                        self.wait_state = DevFiberWait::Sleeping;
                        return FiberStep::WaitSleep { delay_ms };
                    }
                    DecodedAsyncStep::PdictGet { key } => {
                        if self.host.check_pdict_surface("get", 1).is_err() {
                            next_input = HostResumeInput::ApplyRaised {
                                class_atom: ATOM_ERROR,
                                reason: DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)),
                                stacktrace: DetachedTerm::immediate(RawWord::nil()),
                            };
                            continue;
                        }
                        next_input = match dreamvm_core_actor::exchange_pdict_entry_exact(
                            raw_ctx.heap,
                            Some(&self.host.atoms),
                            &key,
                            None,
                        ) {
                            Some(val) => HostResumeInput::PdictValue(val),
                            None => HostResumeInput::PdictAbsent,
                        };
                    }
                    DecodedAsyncStep::PdictPut { key, val } => {
                        if self.host.check_pdict_surface("put", 2).is_err() {
                            next_input = HostResumeInput::ApplyRaised {
                                class_atom: ATOM_ERROR,
                                reason: DetachedTerm::immediate(RawWord::atom(ATOM_UNDEF)),
                                stacktrace: DetachedTerm::immediate(RawWord::nil()),
                            };
                            continue;
                        }
                        next_input = match dreamvm_core_actor::exchange_pdict_entry_exact(
                            raw_ctx.heap,
                            Some(&self.host.atoms),
                            &key,
                            Some(&val),
                        ) {
                            Some(prev) => HostResumeInput::PdictValue(prev),
                            None => HostResumeInput::PdictAbsent,
                        };
                    }
                    DecodedAsyncStep::Finish(outcome) => return self.finish(outcome),
                },
            }
        }
        self.wait_state = DevFiberWait::Ready(next_input);
        FiberStep::Yield
    }
}

#[cfg(feature = "fiber")]
fn build_host_fiber_task(state: DevOwnedState) -> PreparedReentrantBox {
    box_fiber_coro_task(move |host, owner, outcome_slot, quota_guard| {
        Box::new(DevFiberCoro {
            state: Some(state),
            _quota_guard: quota_guard,
            host,
            owner,
            outcome_slot,
            wait_state: DevFiberWait::Ready(HostResumeInput::Poll),
        })
    })
}

fn build_host_thread_task(state: DevOwnedState) -> PreparedReentrantBox {
    box_thread_task(move |start_args: ThreadBifStartArgs| {
        // Owned strictly on the worker OS thread's stack frame so `drop_fn(state)` runs only
        // when this worker physically returns from `resume_fn` (even after detached shutdown).
        let state = state;
        let (raw_ctx, host, owner) = start_args.into_parts();
        let self_pid = raw_ctx.pid();
        let mut ops_ctx = HostOpsCtx {
            dylib_gen: state.record.dylib_gen,
            caller_pid: self_pid.0,
            mode: HostOpsMode::Thread {
                raw_ctx: &raw_ctx,
                host: &host,
                owner: &owner,
            },
        };
        let guard = invoke_dev_resume(&state, HostResumeInput::Poll, None, &mut ops_ctx);
        let outcome =
            terminal_step_out_to_outcome(guard, &state.record, &host.atoms, &host.resources);
        drop(state);
        outcome
    })
}

// ============================================================================
// Leaf Shared Metadata & Safe Codec Helpers (`Send + Sync`, Zero Raw Pointers)
// ============================================================================

fn outcome_to_dev_step_out(outcome: AsyncFunOutcome) -> DevStepOut {
    match outcome {
        AsyncFunOutcome::Returned(det) => match det_to_host_owned_slab(det) {
            Ok(slab_a) => DevStepOut {
                kind: DevStepKind::Done as u32,
                slab_a,
                ..empty_step_out(DevStepKind::Done)
            },
            Err(DevStatus::SystemLimit | DevStatus::OutOfMemory) => {
                bif_err_step_out(BifErr::SystemLimit)
            }
            Err(_) => bif_err_step_out(BifErr::BadArg),
        },
        AsyncFunOutcome::Raised {
            class_atom,
            reason,
            stacktrace,
            error_info_module,
        } => {
            let slab_a = match det_to_host_owned_slab(reason) {
                Ok(s) => s,
                Err(DevStatus::SystemLimit | DevStatus::OutOfMemory) => {
                    return bif_err_step_out(BifErr::SystemLimit);
                }
                Err(_) => return bif_err_step_out(BifErr::BadArg),
            };
            let mut guard_a = OwnedSlabGuard(slab_a);
            let (aux_u64, slab_b) = match stacktrace {
                Some(st) => match det_to_host_owned_slab(st) {
                    Ok(s) => (1, s),
                    Err(DevStatus::SystemLimit | DevStatus::OutOfMemory) => {
                        return bif_err_step_out(BifErr::SystemLimit);
                    }
                    Err(_) => return bif_err_step_out(BifErr::BadArg),
                },
                None => (0, DevOwnedSlab::empty()),
            };
            let taken_a = core::mem::replace(&mut guard_a.0, DevOwnedSlab::empty());
            DevStepOut {
                kind: DevStepKind::Raised as u32,
                flags: class_atom,
                mod_atom: u32::from(error_info_module.is_some()),
                fun_atom: 0,
                aux_u64,
                slab_a: taken_a,
                slab_b,
            }
        }
    }
}

/// Shared metadata retained by leaf `Bif*Ctx` backends without storing `*const DevHostOps`.
pub(crate) struct DevLeafMeta {
    pub(crate) caller_pid_raw: u64,
    #[allow(dead_code)]
    pub(crate) dylib_gen: u32,
    #[allow(dead_code)]
    pub(crate) vm_table_id: u64,
    pub(crate) local_node: Atom,
    pub(crate) creation: u32,
    pub(crate) resources: SharedColdResourceTable,
    import_atoms: OnceLock<Arc<AtomTable>>,
}

impl DevLeafMeta {
    fn from_ops(
        ops: &DevHostOps,
        nodes: Option<&NodeIdentityTable>,
        resources: &SharedColdResourceTable,
    ) -> Self {
        let (local_node, creation) = nodes.and_then(NodeIdentityTable::local).map_or_else(
            || (Atom::known("nonode@nohost"), 0),
            |(name, creation)| {
                let atom = Atom::from_utf8(name.as_bytes())
                    .unwrap_or_else(|_| Atom::known("nonode@nohost"));
                (atom, creation)
            },
        );
        Self {
            caller_pid_raw: ops.caller_pid_raw,
            dylib_gen: ops.dylib_gen,
            vm_table_id: ops.vm_table_id,
            local_node,
            creation,
            resources: resources.clone(),
            import_atoms: OnceLock::new(),
        }
    }

    pub(crate) fn pid(&self) -> Pid {
        local_raw_word_to_erly_pid(
            RawWord(self.caller_pid_raw),
            &self.local_node,
            self.creation,
        )
        .unwrap_or_else(|_| Pid::new(self.local_node.clone(), 0, 0, self.creation))
    }

    fn import_atoms_arc(&self) -> &Arc<AtomTable> {
        self.import_atoms
            .get_or_init(|| Arc::new(AtomTable::with_bootstrap()))
    }

    pub(crate) fn begin_import_args<'a>(
        &'a self,
        arity: usize,
        local_node: &'a Atom,
    ) -> ImportArgBuilder<'a> {
        ImportArgBuilder::new(
            arity,
            self.import_atoms_arc().as_ref(),
            Some(&self.resources),
            None,
            local_node,
            self.creation,
        )
        .with_vm_id(Some(self.vm_table_id))
    }

    pub(crate) fn encode_import_arg<T: BeamEncode>(
        &self,
        value: &T,
        local_node: &Atom,
    ) -> Result<DetachedTermSlab, ImportError> {
        encode_arg_with_vm_tables(
            value,
            Arc::clone(self.import_atoms_arc()),
            Some(Arc::new(self.resources.clone())),
            None,
            local_node,
            self.creation,
        )
    }

    pub(crate) fn is_host_cancelled(&self) -> bool {
        ffi::with_active_ops(|ops| (ops.raw().is_cancelled)(ops.raw().host_ctx)).unwrap_or(true)
    }
}

fn with_active_tables<R>(
    f: impl FnOnce(&AtomTable, Option<&NodeIdentityTable>, &SharedColdResourceTable) -> R,
) -> Option<R> {
    ffi::with_active_ops(|ops| ops.tables().map(|(a, n, r)| f(a, n, r))).flatten()
}

pub(crate) fn dev_leaf_intern_mfa(
    module: &str,
    function: &str,
) -> Result<(u32, u32), BifCallError> {
    validate_mfa_names(module, function)?;
    ffi::with_active_ops(|ops| {
        let m = ops.intern(module);
        let f = ops.intern(function);
        if m == u32::MAX || f == u32::MAX {
            Err(BifCallError::Bif(BifErr::SystemLimit))
        } else {
            Ok((m, f))
        }
    })
    .unwrap_or(Err(BifCallError::Cancelled))
}

/// Why an import a hot-reloaded library made could not be dispatched.
pub(crate) fn dev_leaf_import_error(err: BifCallError) -> ImportError {
    match err {
        BifCallError::Cancelled => ImportError::VmStopped,
        BifCallError::Bif(BifErr::SystemLimit) => ImportError::Encode(CoreEncodeError::SystemLimit),
        other => ImportError::Dispatch {
            source: Box::new(other),
        },
    }
}

pub(crate) fn dev_leaf_encode_value<T: BeamEncode>(
    val: &T,
    meta: &DevLeafMeta,
) -> Result<DetachedTerm, CoreEncodeError> {
    with_active_tables(|atoms, nodes, resources| {
        encode_with_tables(
            val,
            atoms,
            nodes,
            resources,
            meta.local_node.as_str(),
            meta.creation,
        )
    })
    .unwrap_or(Err(CoreEncodeError::SystemLimit))
}

pub(crate) fn dev_leaf_encode_dest(
    dst: &ProcessDest,
    meta: &DevLeafMeta,
) -> Result<DetachedTerm, CoreEncodeError> {
    with_active_tables(|atoms, nodes, resources| {
        encode_dev_dest(
            dst,
            atoms,
            nodes,
            resources,
            meta.local_node.as_str(),
            meta.creation,
        )
    })
    .unwrap_or(Err(CoreEncodeError::SystemLimit))
}

pub(crate) fn dev_leaf_encode_slice_list<A: BeamEncode>(
    args: &[A],
    meta: &DevLeafMeta,
) -> Result<DetachedTerm, CoreEncodeError> {
    if args.is_empty() {
        return Ok(DetachedTerm::immediate(RawWord::NIL));
    }
    with_active_tables(|atoms, nodes, resources| {
        let mut owner = RegionOwner::with_capacity(16 + args.len() * 6, 8);
        let mut roots = Vec::with_capacity(args.len());
        for arg in args {
            let from = owner.young_top;
            let mark = owner.young_mark();
            let mut err = None;
            let out = owner.with_heap_mut(|h| {
                let mut sink = HeapMutSink::new(h, atoms)
                    .with_shared_cold_table(resources)
                    .with_local_node(meta.local_node.as_str(), meta.creation);
                if let Some(nt) = nodes {
                    sink = sink.with_node_table(nt);
                }
                match arg.encode_beam(&mut sink) {
                    Ok(w) => w,
                    Err(e) => {
                        err = Some(e);
                        RawWord::nil()
                    }
                }
            });
            if let Some(e) = err {
                owner.rewind_young(mark);
                return Err(e);
            }
            let Some((mut w, overflow)) = out else {
                owner.rewind_young(mark);
                return Err(CoreEncodeError::SystemLimit);
            };
            if let Some(ov) = overflow {
                owner.absorb_overflow(ov, from, core::slice::from_mut(&mut w));
            }
            roots.push(w);
        }
        owner.reserve_young(roots.len() * 2);
        let mut list_w = RawWord::nil();
        for &w in roots.iter().rev() {
            let idx = owner.young_top;
            owner.young[idx] = w;
            owner.young[idx + 1] = list_w;
            owner.young_top = idx + 2;
            list_w = RawWord::direct(TAG_CONS, SPACE_YOUNG, idx);
        }
        Ok(DetachedTerm::from_owner(&mut owner, list_w))
    })
    .unwrap_or(Err(CoreEncodeError::SystemLimit))
}

pub(crate) fn dev_leaf_encode_cohort_list<Args: EvalArgs>(
    args: &Args,
    meta: &DevLeafMeta,
) -> Result<DetachedTerm, CoreEncodeError> {
    if args.arity() > 255 {
        return Err(CoreEncodeError::SystemLimit);
    }
    if args.arity() == 0 {
        return Ok(DetachedTerm::immediate(RawWord::NIL));
    }
    with_active_tables(|atoms, nodes, resources| {
        let mut owner = RegionOwner::with_capacity(32 + args.arity() * 6, 8);
        with_encoded_eval_args(
            args,
            &mut owner,
            atoms,
            Some(resources),
            nodes,
            meta.local_node.as_str(),
            meta.creation,
            |owner, roots| {
                owner.reserve_young(roots.len() * 2);
                let mut list_w = RawWord::NIL;
                for &w in roots.iter().rev() {
                    let idx = owner.alloc_young(2);
                    owner.young[idx] = w;
                    owner.young[idx + 1] = list_w;
                    list_w = RawWord::direct(TAG_CONS, SPACE_YOUNG, idx);
                }
                Ok(DetachedTerm::from_owner(owner, list_w))
            },
        )
    })
    .unwrap_or(Err(CoreEncodeError::SystemLimit))
}

pub(crate) fn dev_leaf_encode_call_fun_list<F: BeamEncode, Args: EvalArgs>(
    fun: &F,
    args: &Args,
    meta: &DevLeafMeta,
) -> Result<(u32, u32, DetachedTerm), BifCallError> {
    if args.arity() > 255 {
        return Err(BifCallError::from(EvalError::Encode(
            CoreEncodeError::SystemLimit,
        )));
    }
    let (m, f) = dev_leaf_intern_mfa("erlang", "apply")?;
    let fun_det =
        dev_leaf_encode_value(fun, meta).map_err(|e| BifCallError::from(EvalError::Encode(e)))?;
    let args_det = dev_leaf_encode_cohort_list(args, meta)
        .map_err(|e| BifCallError::from(EvalError::Encode(e)))?;
    let mut owner = RegionOwner::with_capacity(32, 8);
    let fun_w = fun_det.materialize_into(&mut owner);
    let args_w = args_det.materialize_into(&mut owner);
    owner.reserve_young(4);
    let i1 = owner.young_top;
    owner.young[i1] = args_w;
    owner.young[i1 + 1] = RawWord::nil();
    let tail = RawWord::direct(TAG_CONS, SPACE_YOUNG, i1);
    owner.young[i1 + 2] = fun_w;
    owner.young[i1 + 3] = tail;
    owner.young_top = i1 + 4;
    let list_w = RawWord::direct(TAG_CONS, SPACE_YOUNG, i1 + 2);
    Ok((m, f, DetachedTerm::from_owner(&mut owner, list_w)))
}

pub(crate) fn dev_leaf_encode_import_pack_list(
    pack: &ImportArgPack,
    meta: &DevLeafMeta,
) -> Result<DetachedTerm, ImportError> {
    if pack.is_empty() {
        return Ok(DetachedTerm::immediate(RawWord::NIL));
    }
    let mut src_owner = RegionOwner::with_capacity(64, 16);
    let src_words = pack
        .materialize_onto(&mut src_owner)
        .ok_or(ImportError::Encode(CoreEncodeError::SystemLimit))?;
    let import_atoms = meta.import_atoms_arc().as_ref();
    let mut owned_args = Vec::with_capacity(src_words.len());
    for w in src_words {
        let decoded = src_owner
            .with_turn_read(w, |read, bw| {
                let scratch = TurnByteScratch::new();
                let dec = TurnDecoder::new(read, import_atoms, &scratch)
                    .with_shared_cold_table(&meta.resources)
                    .with_local_node(&meta.local_node, meta.creation);
                OwnedTerm::decode_beam(&dec, bw)
            })
            .ok_or(ImportError::Encode(CoreEncodeError::SystemLimit))?
            .map_err(ImportError::Decode)?;
        owned_args.push(decoded);
    }
    dev_leaf_encode_slice_list(&owned_args, meta).map_err(ImportError::Encode)
}

fn dev_leaf_owned_term(det: &DetachedTerm, meta: &DevLeafMeta) -> OwnedTerm {
    with_active_tables(|atoms, nodes, resources| {
        det.with_read(|read, root| {
            let scratch = TurnByteScratch::new();
            let mut dec = TurnDecoder::new(read, atoms, &scratch)
                .with_shared_cold_table(resources)
                .with_local_node(&meta.local_node, meta.creation);
            if let Some(nt) = nodes {
                dec = dec.with_node_table(nt);
            }
            OwnedTerm::decode_beam(&dec, root)
                .unwrap_or_else(|_| OwnedTerm::from_atom(Atom::known("system_limit")))
        })
    })
    .unwrap_or_else(|| OwnedTerm::from_atom(Atom::known("system_limit")))
}

pub(crate) fn dev_leaf_decode_detached<T: for<'de> BeamDecode<'de>>(
    det: &DetachedTerm,
    meta: &DevLeafMeta,
) -> Result<T, CoreDecodeError> {
    with_active_tables(|atoms, nodes, resources| {
        det.with_read(|read, root| {
            let scratch = TurnByteScratch::new();
            let mut dec = TurnDecoder::new(read, atoms, &scratch)
                .with_shared_cold_table(resources)
                .with_local_node(&meta.local_node, meta.creation);
            if let Some(nt) = nodes {
                dec = dec.with_node_table(nt);
            }
            T::decode_beam(&dec, root)
        })
    })
    .unwrap_or(Err(CoreDecodeError::WrongType {
        expected: "active dev host context",
        actual: "detached",
    }))
}

pub(crate) fn dev_leaf_decode_reply_detailed<Resp: for<'de> BeamDecode<'de>>(
    det: &DetachedTerm,
    meta: &DevLeafMeta,
) -> Result<Resp, BifCallError> {
    let outcome = with_active_tables(|atoms, nodes, resources| {
        det.with_read(|read, root| {
            let scratch = TurnByteScratch::new();
            let mut dec = TurnDecoder::new(read, atoms, &scratch)
                .with_shared_cold_table(resources)
                .with_local_node(&meta.local_node, meta.creation);
            if let Some(nt) = nodes {
                dec = dec.with_node_table(nt);
            }
            match Resp::decode_beam(&dec, root) {
                Ok(val) => Ok(val),
                Err(error) => {
                    let (path, observed) = dec.take_err_summary(root, &error);
                    Err((path, observed, error))
                }
            }
        })
    });
    match outcome {
        Some(Ok(val)) => Ok(val),
        Some(Err((path, observed, error))) => Err(BifCallError::from(DecodeFailure {
            raw_term: dev_leaf_owned_term(det, meta),
            path,
            observed,
            error,
        })),
        None => Err(BifCallError::Cancelled),
    }
}

pub(crate) fn dev_leaf_raised(
    class_atom: u32,
    reason: &DetachedTerm,
    stacktrace: &DetachedTerm,
    meta: &DevLeafMeta,
) -> BeamRaised {
    BeamRaised {
        class: exception_class_from_atom(Some(class_atom)),
        reason: dev_leaf_owned_term(reason, meta),
        stacktrace: dev_leaf_owned_term(stacktrace, meta),
    }
}

pub(crate) fn dev_leaf_wrap_import_reply(
    det: &DetachedTerm,
    meta: &DevLeafMeta,
) -> Result<ImportReply, ImportError> {
    let owned = dev_leaf_owned_term(det, meta);
    let own_atoms = Arc::new(AtomTable::with_bootstrap());
    let res_arc = Arc::new(meta.resources.clone());
    let slab = encode_to_detached_slab_with_node(
        &owned,
        Arc::clone(&own_atoms),
        Some(Arc::clone(&res_arc)),
        None,
        &meta.local_node,
        meta.creation,
    )
    .map_err(ImportError::Encode)?;
    Ok(ImportReply {
        slab,
        atoms: own_atoms,
        resources: Some(res_arc),
        nodes: None,
        local_node: meta.local_node.clone(),
        creation: meta.creation,
    })
}

pub(crate) fn dev_leaf_dest_foreign_pid(dst: &ProcessDest) -> Option<Pid> {
    match &dst.0 {
        ProcessDestRepr::Handle(h) => Some(h.pid()),
        ProcessDestRepr::VmPid { pid, .. } => Some(pid.clone()),
        _ => None,
    }
}

pub(crate) fn dev_leaf_send_sync<M: BeamEncode>(
    dst: &ProcessDest,
    msg: &M,
    meta: &DevLeafMeta,
) -> Result<(), BifCallError> {
    if meta.is_host_cancelled() {
        return Err(BifCallError::Cancelled);
    }
    let dest_det =
        dev_leaf_encode_dest(dst, meta).map_err(|e| BifCallError::from(SendError::Encode(e)))?;
    let msg_det =
        dev_leaf_encode_value(msg, meta).map_err(|e| BifCallError::from(SendError::Encode(e)))?;
    let map_alloc_err = |e: DevStatus| match e {
        DevStatus::Cancelled => BifCallError::Cancelled,
        DevStatus::SystemLimit | DevStatus::OutOfMemory => {
            BifCallError::from(SendError::Encode(CoreEncodeError::SystemLimit))
        }
        _ => BifCallError::Bif(BifErr::BadArg),
    };
    let mut dest_g = OwnedSlabGuard(det_to_host_owned_slab(dest_det).map_err(map_alloc_err)?);
    let mut msg_g = OwnedSlabGuard(det_to_host_owned_slab(msg_det).map_err(map_alloc_err)?);
    let raw_status = ffi::with_active_ops(|ops| {
        let d = core::mem::replace(&mut dest_g.0, DevOwnedSlab::empty());
        let m = core::mem::replace(&mut msg_g.0, DevOwnedSlab::empty());
        (ops.raw().send_sync)(ops.raw().host_ctx, d, m)
    })
    .ok_or(BifCallError::Cancelled)?;
    match DevStatus::from_u32(raw_status) {
        Some(DevStatus::Ok) => Ok(()),
        Some(DevStatus::NotRegistered) => {
            let name = match &dst.0 {
                ProcessDestRepr::Named(n) => {
                    Atom::from_utf8(n.as_bytes()).unwrap_or_else(|_| Atom::known("undefined"))
                }
                _ => Atom::known("undefined"),
            };
            Err(BifCallError::from(SendError::NotRegistered { name }))
        }
        Some(DevStatus::Cancelled) => Err(BifCallError::Cancelled),
        Some(DevStatus::NotSupported) => Err(BifCallError::from(EvalError::Undef {
            module: "erlang".to_owned(),
            function: "send".to_owned(),
            arity: 2,
            hint: None,
        })),
        Some(DevStatus::SystemLimit | DevStatus::OutOfMemory) => Err(BifCallError::from(
            SendError::Encode(CoreEncodeError::SystemLimit),
        )),
        Some(DevStatus::BadArg) => match &dst.0 {
            ProcessDestRepr::Handle(h) => Err(BifCallError::from(SendError::Destination(
                NodeDestError::ForeignProcessHandle { pid: h.pid() },
            ))),
            ProcessDestRepr::VmPid { pid, .. } => Err(BifCallError::from(SendError::Destination(
                NodeDestError::ForeignProcessHandle { pid: pid.clone() },
            ))),
            ProcessDestRepr::Pid(pid) => Err(BifCallError::from(SendError::Destination(
                NodeDestError::RemotePidUnsupported { pid: pid.clone() },
            ))),
            _ => Err(BifCallError::Bif(BifErr::BadArg)),
        },
        _ => Err(BifCallError::Bif(BifErr::BadArg)),
    }
}

pub(crate) fn map_call_resume<Reply: for<'de> BeamDecode<'de>>(
    res: DevLeafResumeVal,
    meta: &DevLeafMeta,
    foreign_pid: Option<Pid>,
) -> Result<Reply, BifCallError> {
    match res {
        DevLeafResumeVal::CallReplied(reply) => dev_leaf_decode_detached::<Reply>(&reply, meta)
            .map_err(|err| {
                BifCallError::from(CallError::decode(dev_leaf_owned_term(&reply, meta), err))
            }),
        DevLeafResumeVal::CallDown { code, reason } => match code {
            CALL_DOWN_SELF => Err(BifCallError::from(CallError::CallingSelf)),
            CALL_DOWN_UNDEF => Err(BifCallError::from(EvalError::Undef {
                module: "erlang".to_owned(),
                function: "send".to_owned(),
                arity: 2,
                hint: None,
            })),
            CALL_DOWN_FOREIGN => match foreign_pid {
                Some(pid) => Err(BifCallError::from(CallError::Destination(
                    NodeDestError::ForeignProcessHandle { pid },
                ))),
                None => Err(BifCallError::Bif(BifErr::BadArg)),
            },
            _ => Err(BifCallError::from(CallError::ServerDown(
                dev_leaf_owned_term(&reason, meta),
            ))),
        },
        DevLeafResumeVal::CallTimeout => Err(BifCallError::from(CallError::Timeout)),
        _ => Err(BifCallError::Cancelled),
    }
}

// ============================================================================
// Safe Public Macro Support (Zero Raw-Pointer Functions Exported!)
// ============================================================================

/// Static registration metadata supplied by `#[bif]` to [`make_async_reg`],
/// [`make_fiber_reg`], and [`make_thread_reg`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct DevLeafBifMeta {
    /// BEAM module name.
    pub module: &'static str,
    /// BEAM function name.
    pub function: &'static str,
    /// BEAM arity (excluding leading branded context).
    pub arity: u32,
    /// Base reduction cost (`1` when defaulted).
    pub base_cost: u32,
    /// External visibility flag (`true` = public MFA, `false` = private NIF stub).
    pub is_public: bool,
    /// Optional `error_info` companion module name.
    pub error_info_module: Option<&'static str>,
    /// Declaring Cargo package name.
    pub native_impl: &'static str,
    /// Declaring Rust module path.
    pub origin: &'static str,
}

/// Safe macro-implemented entry trait for dev-reloaded `#[bif] async fn` items.
#[doc(hidden)]
pub trait DevLeafAsyncEntry: 'static {
    /// Expected BEAM argument count.
    const ARITY: usize;
    /// Decodes BEAM arguments once and returns the boxed future factory.
    ///
    /// # Errors
    ///
    /// Returns [`ReentrantStartErr`] on decode failure or caught decode panic.
    fn start(dec: &DevLeafArgDecoder<'_>) -> Result<DevLeafAsyncFactory, ReentrantStartErr>;
}

/// Safe macro-implemented entry trait for dev-reloaded `schedule = "fiber"` `#[bif]` items.
#[cfg(feature = "fiber")]
#[doc(hidden)]
pub trait DevLeafFiberEntry: 'static {
    /// Expected BEAM argument count.
    const ARITY: usize;
    /// Decodes BEAM arguments once and returns the boxed fiber body.
    ///
    /// # Errors
    ///
    /// Returns [`ReentrantStartErr`] on decode failure or caught decode panic.
    fn start(dec: &DevLeafArgDecoder<'_>) -> Result<DevLeafFiberFn, ReentrantStartErr>;
}

/// Safe macro-implemented entry trait for dev-reloaded `schedule = "thread"` `#[bif]` items.
#[doc(hidden)]
pub trait DevLeafThreadEntry: 'static {
    /// Expected BEAM argument count.
    const ARITY: usize;
    /// Decodes BEAM arguments once and returns the boxed worker thread body.
    ///
    /// # Errors
    ///
    /// Returns [`ReentrantStartErr`] on decode failure or caught decode panic.
    fn start(dec: &DevLeafArgDecoder<'_>) -> Result<DevLeafThreadFn, ReentrantStartErr>;
}

/// Entry trait for a dev-reloaded async BIF that projects its arguments from
/// the caller's heap in place ([`DevStartMode::ScopedTurn`]).
#[doc(hidden)]
pub trait DevScopedAsyncEntry: 'static {
    /// Expected BEAM argument count.
    const ARITY: usize;
    /// Projects owned values out of the caller's heap and returns the boxed
    /// future factory, which cannot borrow from `dec`.
    ///
    /// # Errors
    ///
    /// Returns [`ReentrantStartErr`] when projection fails.
    fn start(dec: &DevScopedArgDecoder<'_>) -> Result<DevLeafAsyncFactory, ReentrantStartErr>;
}

pub(super) trait SealedLeafStart: 'static {
    const ARITY: usize;
    const MODE: DevStartMode = DevStartMode::DetachedSlabs;
    fn start_and_insert(
        dec: &DevLeafArgDecoder<'_>,
        meta: DevLeafMeta,
        owner: Option<CoreResourceOwner>,
    ) -> Result<usize, Result<ReentrantStartErr, DevStatus>>;
}

struct AsyncAdapter<E>(core::marker::PhantomData<fn() -> E>);
impl<E: DevLeafAsyncEntry> SealedLeafStart for AsyncAdapter<E> {
    const ARITY: usize = E::ARITY;
    fn start_and_insert(
        dec: &DevLeafArgDecoder<'_>,
        meta: DevLeafMeta,
        owner: Option<CoreResourceOwner>,
    ) -> Result<usize, Result<ReentrantStartErr, DevStatus>> {
        let factory = E::start(dec).map_err(Ok)?;
        insert_async_state(factory, meta, owner)
    }
}

struct ScopedAsyncAdapter<E>(core::marker::PhantomData<fn() -> E>);
impl<E: DevScopedAsyncEntry> SealedLeafStart for ScopedAsyncAdapter<E> {
    const ARITY: usize = E::ARITY;
    const MODE: DevStartMode = DevStartMode::ScopedTurn;
    fn start_and_insert(
        dec: &DevLeafArgDecoder<'_>,
        meta: DevLeafMeta,
        owner: Option<CoreResourceOwner>,
    ) -> Result<usize, Result<ReentrantStartErr, DevStatus>> {
        let turn = dec.turn.ok_or(Err(DevStatus::AbiError))?;
        let scoped = DevScopedArgDecoder {
            turn,
            atoms: dec.atoms,
            caller_pid: meta.pid(),
        };
        let factory = E::start(&scoped).map_err(Ok)?;
        insert_async_state(factory, meta, owner)
    }
}

fn insert_async_state(
    factory: DevLeafAsyncFactory,
    meta: DevLeafMeta,
    owner: Option<CoreResourceOwner>,
) -> Result<usize, Result<ReentrantStartErr, DevStatus>> {
    ASYNC_STATES
        .try_insert(DevLeafAsyncState {
            stage: AsyncLeafStage::Unstarted {
                factory,
                meta,
                owner,
            },
            slot: Arc::new(Mutex::new(DevLeafAsyncSlot::default())),
        })
        .map_err(Err)
}

#[cfg(feature = "fiber")]
struct FiberAdapter<E>(core::marker::PhantomData<fn() -> E>);
#[cfg(feature = "fiber")]
impl<E: DevLeafFiberEntry> SealedLeafStart for FiberAdapter<E> {
    const ARITY: usize = E::ARITY;
    fn start_and_insert(
        dec: &DevLeafArgDecoder<'_>,
        meta: DevLeafMeta,
        owner: Option<CoreResourceOwner>,
    ) -> Result<usize, Result<ReentrantStartErr, DevStatus>> {
        let body = E::start(dec).map_err(Ok)?;
        FIBER_STATES
            .try_insert(DevLeafFiberState {
                stage: FiberLeafStage::Unstarted { body, meta, owner },
                slot: Arc::new(Mutex::new(DevLeafFiberSlot::default())),
            })
            .map_err(Err)
    }
}

struct ThreadAdapter<E>(core::marker::PhantomData<fn() -> E>);
impl<E: DevLeafThreadEntry> SealedLeafStart for ThreadAdapter<E> {
    const ARITY: usize = E::ARITY;
    fn start_and_insert(
        dec: &DevLeafArgDecoder<'_>,
        meta: DevLeafMeta,
        owner: Option<CoreResourceOwner>,
    ) -> Result<usize, Result<ReentrantStartErr, DevStatus>> {
        let body = E::start(dec).map_err(Ok)?;
        THREAD_STATES
            .try_insert(DevLeafThreadState {
                pending: Some((body, meta, owner)),
            })
            .map_err(Err)
    }
}

fn build_reg(
    meta: DevLeafBifMeta,
    schedule: ReentrantBifSchedule,
    start_fn: DevStartFn,
    resume_fn: DevResumeFn,
    drop_fn: DevDropFn,
) -> DevReentrantBifRegistration {
    DevReentrantBifRegistration {
        struct_size: size_of::<DevReentrantBifRegistration>(),
        module: DevStaticStr::from_static(meta.module),
        function: DevStaticStr::from_static(meta.function),
        arity: meta.arity,
        base_cost: meta.base_cost,
        schedule: schedule as u8,
        is_public: meta.is_public,
        start_mode: DevStartMode::DetachedSlabs as u8,
        _pad: [0],
        error_info_module: meta
            .error_info_module
            .map_or_else(DevStaticStr::empty, DevStaticStr::from_static),
        native_impl: DevStaticStr::from_static(meta.native_impl),
        origin: DevStaticStr::from_static(meta.origin),
        start_fn,
        resume_fn,
        drop_fn,
    }
}

/// Builds a [`DevReentrantBifRegistration`] for an `async fn` reentrant BIF (safe for `#![forbid(unsafe_code)]` crates).
#[doc(hidden)]
#[must_use]
pub fn make_async_reg<E: DevLeafAsyncEntry>(meta: DevLeafBifMeta) -> DevReentrantBifRegistration {
    build_reg(
        meta,
        ReentrantBifSchedule::Async,
        ffi::leaf_start::<AsyncAdapter<E>>,
        ffi::leaf_resume::<LEAF_KIND_ASYNC>,
        leaf_drop_async_cb,
    )
}

/// Builds a [`DevReentrantBifRegistration`] for a [`DevScopedAsyncEntry`] (safe for `#![forbid(unsafe_code)]` crates).
#[doc(hidden)]
#[must_use]
pub fn make_scoped_async_reg<E: DevScopedAsyncEntry>(
    meta: DevLeafBifMeta,
) -> DevReentrantBifRegistration {
    DevReentrantBifRegistration {
        start_mode: DevStartMode::ScopedTurn as u8,
        ..build_reg(
            meta,
            ReentrantBifSchedule::Async,
            ffi::leaf_start::<ScopedAsyncAdapter<E>>,
            ffi::leaf_resume::<LEAF_KIND_ASYNC>,
            leaf_drop_async_cb,
        )
    }
}

/// Builds a [`DevReentrantBifRegistration`] for a `schedule = "fiber"` reentrant BIF (safe for `#![forbid(unsafe_code)]` crates).
#[cfg(feature = "fiber")]
#[doc(hidden)]
#[must_use]
pub fn make_fiber_reg<E: DevLeafFiberEntry>(meta: DevLeafBifMeta) -> DevReentrantBifRegistration {
    build_reg(
        meta,
        ReentrantBifSchedule::Fiber,
        ffi::leaf_start::<FiberAdapter<E>>,
        ffi::leaf_resume::<LEAF_KIND_FIBER>,
        leaf_drop_fiber_cb,
    )
}

/// Builds a [`DevReentrantBifRegistration`] for a `schedule = "thread"` reentrant BIF (safe for `#![forbid(unsafe_code)]` crates).
#[doc(hidden)]
#[must_use]
pub fn make_thread_reg<E: DevLeafThreadEntry>(meta: DevLeafBifMeta) -> DevReentrantBifRegistration {
    build_reg(
        meta,
        ReentrantBifSchedule::Thread,
        ffi::leaf_start::<ThreadAdapter<E>>,
        ffi::leaf_resume::<LEAF_KIND_THREAD>,
        leaf_drop_thread_cb,
    )
}

pub(crate) enum PendingLeafStep {
    #[allow(dead_code)]
    Yield,
    ApplyBeam {
        mod_atom: u32,
        fun_atom: u32,
        args_list: DetachedTerm,
        catch_exceptions: bool,
    },
    CallGen {
        dest: DetachedTerm,
        req: DetachedTerm,
        timeout_ms: Option<u64>,
    },
    Sleep {
        delay_ms: u64,
    },
    PdictGet {
        key: DetachedTerm,
    },
    PdictPut {
        key: DetachedTerm,
        val: DetachedTerm,
    },
}

impl PendingLeafStep {
    fn into_dev_step_out(self) -> DevStepOut {
        let map_err = |e: DevStatus| match e {
            DevStatus::SystemLimit | DevStatus::OutOfMemory => {
                bif_err_step_out(BifErr::SystemLimit)
            }
            _ => bif_err_step_out(BifErr::BadArg),
        };
        match self {
            Self::Yield => empty_step_out(DevStepKind::Yield),
            Self::ApplyBeam {
                mod_atom,
                fun_atom,
                args_list,
                catch_exceptions,
            } => match det_to_host_owned_slab(args_list) {
                Ok(slab_a) => DevStepOut {
                    kind: DevStepKind::ApplyBeam as u32,
                    flags: u32::from(catch_exceptions),
                    mod_atom,
                    fun_atom,
                    aux_u64: 0,
                    slab_a,
                    slab_b: DevOwnedSlab::empty(),
                },
                Err(e) => map_err(e),
            },
            Self::CallGen {
                dest,
                req,
                timeout_ms,
            } => {
                let slab_a = match det_to_host_owned_slab(dest) {
                    Ok(s) => s,
                    Err(e) => return map_err(e),
                };
                let mut guard_a = OwnedSlabGuard(slab_a);
                let slab_b = match det_to_host_owned_slab(req) {
                    Ok(s) => s,
                    Err(e) => return map_err(e),
                };
                DevStepOut {
                    kind: DevStepKind::CallGen as u32,
                    flags: u32::from(timeout_ms.is_some()),
                    mod_atom: 0,
                    fun_atom: 0,
                    aux_u64: timeout_ms.unwrap_or(0),
                    slab_a: core::mem::replace(&mut guard_a.0, DevOwnedSlab::empty()),
                    slab_b,
                }
            }
            Self::Sleep { delay_ms } => DevStepOut {
                kind: DevStepKind::Sleep as u32,
                aux_u64: delay_ms,
                ..empty_step_out(DevStepKind::Sleep)
            },
            Self::PdictGet { key } => match det_to_host_owned_slab(key) {
                Ok(slab_a) => DevStepOut {
                    kind: DevStepKind::PdictGet as u32,
                    slab_a,
                    ..empty_step_out(DevStepKind::PdictGet)
                },
                Err(e) => map_err(e),
            },
            Self::PdictPut { key, val } => {
                let slab_a = match det_to_host_owned_slab(key) {
                    Ok(s) => s,
                    Err(e) => return map_err(e),
                };
                let mut guard_a = OwnedSlabGuard(slab_a);
                let slab_b = match det_to_host_owned_slab(val) {
                    Ok(s) => s,
                    Err(e) => return map_err(e),
                };
                DevStepOut {
                    kind: DevStepKind::PdictPut as u32,
                    slab_a: core::mem::replace(&mut guard_a.0, DevOwnedSlab::empty()),
                    slab_b,
                    ..empty_step_out(DevStepKind::PdictPut)
                }
            }
        }
    }
}

pub(crate) enum DevLeafResumeVal {
    ApplyReturned(DetachedTerm),
    ApplyRaised {
        class_atom: u32,
        reason: DetachedTerm,
        stacktrace: DetachedTerm,
    },
    CallReplied(DetachedTerm),
    CallDown {
        code: u32,
        reason: DetachedTerm,
    },
    CallTimeout,
    SleepFired,
    PdictValue(DetachedTerm),
    PdictAbsent,
    Cancelled,
}

fn decode_resume_in(
    kind: u32,
    exc_class_atom: u32,
    view_a: &ffi::TrustedView<true>,
    view_b: &ffi::TrustedView<true>,
    resources: &SharedColdResourceTable,
) -> Result<Option<DevLeafResumeVal>, DevStatus> {
    match DevResumeKind::from_u32(kind).ok_or(DevStatus::AbiError)? {
        DevResumeKind::Poll => Ok(None),
        DevResumeKind::ApplyReturned => Ok(Some(DevLeafResumeVal::ApplyReturned(
            trusted_view_to_detached(view_a, resources, false)?,
        ))),
        DevResumeKind::ApplyRaised => Ok(Some(DevLeafResumeVal::ApplyRaised {
            class_atom: exc_class_atom,
            reason: trusted_view_to_detached(view_a, resources, false)?,
            stacktrace: trusted_view_to_detached(view_b, resources, false)?,
        })),
        DevResumeKind::CallReplied => Ok(Some(DevLeafResumeVal::CallReplied(
            trusted_view_to_detached(view_a, resources, false)?,
        ))),
        DevResumeKind::CallDown => Ok(Some(DevLeafResumeVal::CallDown {
            code: exc_class_atom,
            reason: trusted_view_to_detached(view_a, resources, false)?,
        })),
        DevResumeKind::CallTimeout => Ok(Some(DevLeafResumeVal::CallTimeout)),
        DevResumeKind::SleepFired => Ok(Some(DevLeafResumeVal::SleepFired)),
        DevResumeKind::PdictValue => Ok(Some(DevLeafResumeVal::PdictValue(
            trusted_view_to_detached(view_a, resources, false)?,
        ))),
        DevResumeKind::PdictAbsent => Ok(Some(DevLeafResumeVal::PdictAbsent)),
        DevResumeKind::Cancelled => Ok(Some(DevLeafResumeVal::Cancelled)),
    }
}

/// Borrowed `(spaces, overflow, bins, args)` rebuilt from a [`DevTurnView`].
#[derive(Clone, Copy)]
pub(super) struct TurnParts<'a>(
    pub(super) [&'a [RawWord]; 4],
    pub(super) &'a [RawWord],
    pub(super) &'a OffHeapBinTable,
    pub(super) &'a [RawWord],
);

/// Caller-heap view lent to [`DevScopedArgDecoder::with_turn_args`].
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct ScopedTurnArgs<'call> {
    /// Young, old, literal, and detached spaces, indexed by `SpaceId`.
    pub spaces: [&'call [RawWord]; 4],
    /// Words spilled past the young generation during this turn.
    pub overflow: &'call [RawWord],
    /// The caller's off-heap binary table.
    pub bins: &'call OffHeapBinTable,
    /// The VM's atom table.
    pub atoms: &'call AtomTable,
    /// Raw argument words.
    pub args: &'call [RawWord],
}

/// Lends a [`DevStartMode::ScopedTurn`] start its caller's heap.
#[doc(hidden)]
pub struct DevScopedArgDecoder<'a> {
    turn: TurnParts<'a>,
    atoms: &'a AtomTable,
    caller_pid: Pid,
}

impl DevScopedArgDecoder<'_> {
    /// Runs `f` over the caller's heap. `R` cannot name `'call`, so every
    /// borrow of the heap ends before the leaf can poll or re-enter BEAM.
    pub fn with_turn_args<R>(&self, f: impl for<'call> FnOnce(ScopedTurnArgs<'call>) -> R) -> R {
        let TurnParts(spaces, overflow, bins, args) = self.turn;
        f(ScopedTurnArgs {
            spaces,
            overflow,
            bins,
            atoms: self.atoms,
            args,
        })
    }

    /// The calling BEAM process.
    #[must_use]
    pub fn caller_pid(&self) -> &Pid {
        &self.caller_pid
    }
}

/// One-shot call-scoped argument decoder passed to macro-generated `dev_reload` leaf starts.
#[doc(hidden)]
pub struct DevLeafArgDecoder<'a> {
    args: &'a [DetachedTerm],
    atoms: &'a AtomTable,
    nodes: Option<&'a NodeIdentityTable>,
    resources: &'a SharedColdResourceTable,
    local: Option<(Atom, u32)>,
    turn: Option<TurnParts<'a>>,
}

impl DevLeafArgDecoder<'_> {
    /// Decodes argument `idx` inside [`CaughtDispatch`] + `catch_unwind`,
    /// disposing any panic payload safely inside nested `catch_unwind`.
    ///
    /// # Errors
    ///
    /// Returns [`ReentrantStartErr::Fast`] (`BifErr::BadArg`) on mismatch, or
    /// [`ReentrantStartErr::Panicked`] if `BeamDecode` panicked.
    #[doc(hidden)]
    pub fn decode_arg<T: for<'de> BeamDecode<'de>>(
        &self,
        idx: usize,
    ) -> Result<T, ReentrantStartErr> {
        let Some(det) = self.args.get(idx) else {
            return Err(ReentrantStartErr::Fast(BifErr::BadArg));
        };
        let _caught = CaughtDispatch::new();
        match catch_unwind(AssertUnwindSafe(|| {
            det.with_read(|read, root| {
                let scratch = TurnByteScratch::new();
                let mut dec = TurnDecoder::new(read, self.atoms, &scratch)
                    .with_shared_cold_table(self.resources);
                if let Some(nt) = self.nodes {
                    dec = dec.with_node_table(nt);
                }
                if let Some((ref local_atom, creation)) = self.local {
                    dec = dec.with_local_node(local_atom, creation);
                }
                T::decode_beam(&dec, root)
            })
        })) {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(_)) => Err(ReentrantStartErr::Fast(BifErr::BadArg)),
            Err(payload) => Err(ReentrantStartErr::Panicked(extract_and_dispose_panic(
                payload,
            ))),
        }
    }
}

/// Lowers a reentrant BIF return value using the active call-scoped host tables.
#[doc(hidden)]
#[must_use]
pub fn dev_leaf_lower_outcome(
    f: impl FnOnce(&AtomTable, &SharedColdResourceTable) -> AsyncFunOutcome,
) -> Option<AsyncFunOutcome> {
    with_active_tables(|atoms, _, resources| f(atoms, resources))
}

pub(super) fn leaf_start_safe<E: SealedLeafStart>(
    ops: &DevHostOps,
    arg_views: &[ffi::TrustedView<true>],
    turn: Option<TurnParts<'_>>,
) -> DevStartOut {
    c_guard(
        || {
            let arg_count = match E::MODE {
                DevStartMode::DetachedSlabs => arg_views.len(),
                DevStartMode::ScopedTurn => turn.map_or(0, |TurnParts(.., args)| args.len()),
            };
            if arg_count != E::ARITY {
                return start_err(DevStatus::BadArg, BifErr::BadArg as u8);
            }
            let Some(out) = ffi::with_active_ops(|active| {
                let Some((atoms, nodes, resources)) = active.tables() else {
                    return start_err(DevStatus::AbiError, 0);
                };
                let mut det_args = Vec::new();
                if det_args.try_reserve_exact(arg_views.len()).is_err() {
                    return start_err(DevStatus::OutOfMemory, 0);
                }
                for view in arg_views {
                    match trusted_view_to_detached(view, resources, false) {
                        Ok(det) => det_args.push(det),
                        Err(status) => return start_err(status, 0),
                    }
                }
                let owner = active.owner();
                let meta = DevLeafMeta::from_ops(ops, nodes, resources);
                let local = nodes
                    .and_then(NodeIdentityTable::local)
                    .and_then(|(n, c)| Atom::from_utf8(n.as_bytes()).ok().map(|atom| (atom, c)));
                let decoder = DevLeafArgDecoder {
                    args: &det_args,
                    atoms,
                    nodes,
                    resources,
                    local,
                    turn,
                };
                match E::start_and_insert(&decoder, meta, owner) {
                    Ok(tok) => DevStartOut {
                        status: DevStatus::Ok as u32,
                        bif_err_code: 0,
                        _pad: [0; 3],
                        state: ptr::without_provenance_mut(tok),
                        detail: DevOwnedSlab::empty(),
                    },
                    Err(Ok(ReentrantStartErr::Fast(bif_err))) => {
                        let status = if bif_err == BifErr::SystemLimit {
                            DevStatus::SystemLimit
                        } else {
                            DevStatus::BadArg
                        };
                        start_err(status, bif_err as u8)
                    }
                    Err(Ok(ReentrantStartErr::Panicked(msg))) => DevStartOut {
                        status: DevStatus::Panicked as u32,
                        bif_err_code: 0,
                        _pad: [0; 3],
                        state: null_mut(),
                        detail: leaf_panic_detail(&msg),
                    },
                    Err(Err(status)) => start_err(status, 0),
                }
            }) else {
                return start_err(DevStatus::AbiError, 0);
            };
            out
        },
        |msg| DevStartOut {
            status: DevStatus::Panicked as u32,
            bif_err_code: 0,
            _pad: [0; 3],
            state: null_mut(),
            detail: leaf_panic_detail(&msg),
        },
    )
}

pub(super) fn leaf_resume_safe(
    kind_tag: u8,
    state_tok: usize,
    inp: &DevResumeIn,
    views: (&ffi::TrustedView<true>, &ffi::TrustedView<true>),
) -> DevStepOut {
    match kind_tag {
        LEAF_KIND_ASYNC => leaf_resume_async_safe(state_tok, inp, views.0, views.1),
        #[cfg(feature = "fiber")]
        LEAF_KIND_FIBER => leaf_resume_fiber_safe(state_tok, inp, views.0, views.1),
        LEAF_KIND_THREAD => leaf_resume_thread_safe(state_tok, inp),
        _ => bif_err_step_out(BifErr::BadArg),
    }
}

struct StateCheckout<'a, T, const TAG: usize> {
    table: &'a StateTable<T, TAG>,
    tok: usize,
    val: Option<T>,
}

impl<T, const TAG: usize> Drop for StateCheckout<'_, T, TAG> {
    fn drop(&mut self) {
        if let Some(v) = self.val.take() {
            self.table.checkin(self.tok, v);
        }
    }
}

// ============================================================================
// Leaf Async Bridge (`Send + !Sync`, Concurrent `select!` Cancellation Aware)
// ============================================================================

#[derive(Default)]
struct DevLeafAsyncSlot {
    next_op_id: u64,
    pending_step: Option<(u64, PendingLeafStep)>,
    inflight_op_id: Option<u64>,
    inflight_cancelled: bool,
    incoming: Option<(u64, DevLeafResumeVal)>,
    cancelled: bool,
}

/// `Send` async bridge stored inside `BifAsyncBackend::DevLeaf` (zero raw pointers across `.await`).
pub(crate) struct DevLeafAsyncBridge {
    slot: Arc<Mutex<DevLeafAsyncSlot>>,
    pub(crate) meta: DevLeafMeta,
}

impl DevLeafAsyncBridge {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .cancelled
            || self.meta.is_host_cancelled()
    }

    pub(crate) fn await_step(
        &self,
        step: PendingLeafStep,
    ) -> impl Future<Output = DevLeafResumeVal> + Send + use<> {
        DevLeafOpFuture {
            slot: Arc::clone(&self.slot),
            step: Some(step),
            op_id: None,
            completed: false,
        }
    }
}

struct DevLeafOpFuture {
    slot: Arc<Mutex<DevLeafAsyncSlot>>,
    step: Option<PendingLeafStep>,
    op_id: Option<u64>,
    completed: bool,
}

impl Future for DevLeafOpFuture {
    type Output = DevLeafResumeVal;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut g = this.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(step) = this.step.take() {
            if g.cancelled {
                this.completed = true;
                return Poll::Ready(DevLeafResumeVal::Cancelled);
            }
            g.next_op_id = g.next_op_id.wrapping_add(1).max(1);
            let id = g.next_op_id;
            g.incoming = None;
            g.inflight_cancelled = false;
            g.pending_step = Some((id, step));
            this.op_id = Some(id);
            return Poll::Pending;
        }
        if g.incoming
            .as_ref()
            .is_some_and(|(id, _)| Some(*id) == this.op_id)
            && let Some((_, val)) = g.incoming.take()
        {
            this.completed = true;
            this.op_id = None;
            return Poll::Ready(val);
        }
        if g.cancelled {
            this.completed = true;
            this.op_id = None;
            return Poll::Ready(DevLeafResumeVal::Cancelled);
        }
        Poll::Pending
    }
}

impl Drop for DevLeafOpFuture {
    fn drop(&mut self) {
        if !self.completed
            && let Some(id) = self.op_id.take()
        {
            let mut g = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
            if g.pending_step.as_ref().is_some_and(|(cur, _)| *cur == id) {
                g.pending_step = None;
            }
            if g.inflight_op_id == Some(id) {
                g.inflight_op_id = None;
                g.inflight_cancelled = true;
            }
            if g.incoming.as_ref().is_some_and(|(cur, _)| *cur == id) {
                g.incoming = None;
            }
        }
    }
}

/// Start arguments supplied to a macro-generated dev-reload async leaf future factory.
#[doc(hidden)]
pub struct DevLeafAsyncStartArgs {
    pub(crate) owner: CoreResourceOwner,
    pub(crate) bridge: DevLeafAsyncBridge,
}

/// Type-erased async leaf future factory created after one-shot argument decoding.
#[doc(hidden)]
pub type DevLeafAsyncFactory = Box<
    dyn FnOnce(
            DevLeafAsyncStartArgs,
        ) -> Pin<Box<dyn Future<Output = Option<AsyncFunOutcome>> + Send>>
        + Send,
>;

/// Boxes an async leaf future factory for [`DevLeafAsyncEntry`].
#[doc(hidden)]
pub fn box_dev_leaf_async<F>(factory: F) -> DevLeafAsyncFactory
where
    F: FnOnce(
            DevLeafAsyncStartArgs,
        ) -> Pin<Box<dyn Future<Output = Option<AsyncFunOutcome>> + Send>>
        + Send
        + 'static,
{
    Box::new(factory)
}

enum AsyncLeafStage {
    Unstarted {
        factory: DevLeafAsyncFactory,
        meta: DevLeafMeta,
        owner: Option<CoreResourceOwner>,
    },
    Running {
        future: Pin<Box<dyn Future<Output = Option<AsyncFunOutcome>> + Send>>,
        owner: CoreResourceOwner,
    },
    Finished,
}

struct DevLeafAsyncState {
    stage: AsyncLeafStage,
    slot: Arc<Mutex<DevLeafAsyncSlot>>,
}

fn leaf_resume_async_safe(
    state_tok: usize,
    inp: &DevResumeIn,
    view_a: &ffi::TrustedView<true>,
    view_b: &ffi::TrustedView<true>,
) -> DevStepOut {
    let Ok(checked_out) = ASYNC_STATES.checkout(state_tok) else {
        return bif_err_step_out(BifErr::BadArg);
    };
    let mut guard = StateCheckout {
        table: &ASYNC_STATES,
        tok: state_tok,
        val: Some(checked_out),
    };
    let Some(state) = guard.val.as_mut() else {
        return bif_err_step_out(BifErr::BadArg);
    };
    let ran = catch_unwind(AssertUnwindSafe(|| {
        let Some(incoming_res) = with_active_tables(|_, _, resources| {
            decode_resume_in(inp.kind, inp.exc_class_atom, view_a, view_b, resources)
        }) else {
            return bif_err_step_out(BifErr::BadArg);
        };
        let Ok(incoming) = incoming_res else {
            return bif_err_step_out(BifErr::BadArg);
        };
        {
            let mut g = state.slot.lock().unwrap_or_else(PoisonError::into_inner);
            g.pending_step = None;
            match incoming {
                None => {
                    // Concurrent `DevResumeKind::Poll` (e.g. external `select!` branch wake):
                    // preserve `inflight_op_id` so the pending op can stay armed or report drop.
                }
                Some(DevLeafResumeVal::Cancelled) => {
                    g.cancelled = true;
                    g.inflight_op_id = None;
                    g.inflight_cancelled = false;
                    g.incoming = None;
                }
                Some(val) => {
                    g.inflight_cancelled = false;
                    if let Some(id) = g.inflight_op_id.take() {
                        g.incoming = Some((id, val));
                    }
                }
            }
        }
        if matches!(state.stage, AsyncLeafStage::Unstarted { .. }) {
            let AsyncLeafStage::Unstarted {
                factory,
                meta,
                owner,
            } = core::mem::replace(&mut state.stage, AsyncLeafStage::Finished)
            else {
                return bif_err_step_out(BifErr::BadArg);
            };
            let Some(owner) = owner.or_else(|| ffi::with_active_ops(|a| a.owner()).flatten())
            else {
                return bif_err_step_out(BifErr::BadArg);
            };
            let poll_owner = owner.clone();
            let start_args = DevLeafAsyncStartArgs {
                owner,
                bridge: DevLeafAsyncBridge {
                    slot: Arc::clone(&state.slot),
                    meta,
                },
            };
            let future = factory(start_args);
            state.stage = AsyncLeafStage::Running {
                future,
                owner: poll_owner,
            };
        }
        let Ok(waker) = clone_dev_waker_to_std_waker(&inp.waker) else {
            return bif_err_step_out(BifErr::SystemLimit);
        };
        let mut cx = Context::from_waker(&waker);
        let polled = match &mut state.stage {
            AsyncLeafStage::Running { future, owner } => {
                with_core_resource_owner(owner.clone(), || future.as_mut().poll(&mut cx))
            }
            AsyncLeafStage::Unstarted { .. } | AsyncLeafStage::Finished => {
                return bif_err_step_out(BifErr::BadArg);
            }
        };
        match polled {
            Poll::Ready(opt_outcome) => {
                let old = core::mem::replace(&mut state.stage, AsyncLeafStage::Finished);
                if let Err(payload) = catch_unwind(AssertUnwindSafe(move || drop(old))) {
                    dispose_panic_payload(payload);
                }
                opt_outcome
                    .map_or_else(|| bif_err_step_out(BifErr::BadArg), outcome_to_dev_step_out)
            }
            Poll::Pending => {
                let (pending, was_cancelled) = {
                    let mut g = state.slot.lock().unwrap_or_else(PoisonError::into_inner);
                    let was_cancelled = core::mem::replace(&mut g.inflight_cancelled, false);
                    let pending = g.pending_step.take();
                    if let Some((id, _)) = &pending {
                        g.inflight_op_id = Some(*id);
                    }
                    (pending, was_cancelled)
                };
                match pending {
                    Some((_, step)) => step.into_dev_step_out(),
                    None => DevStepOut {
                        flags: if was_cancelled {
                            STEP_FLAG_CANCELLED_OP
                        } else {
                            0
                        },
                        ..empty_step_out(DevStepKind::Pending)
                    },
                }
            }
        }
    }));
    match ran {
        Ok(out) => out,
        Err(payload) => {
            let msg = extract_and_dispose_panic(payload);
            let dead = core::mem::replace(&mut state.stage, AsyncLeafStage::Finished);
            if let Err(dp) = catch_unwind(AssertUnwindSafe(move || drop(dead))) {
                dispose_panic_payload(dp);
            }
            DevStepOut {
                kind: DevStepKind::Panicked as u32,
                slab_a: leaf_panic_detail(&msg),
                ..empty_step_out(DevStepKind::Panicked)
            }
        }
    }
}

extern "C" fn leaf_drop_async_cb(state_tok: *mut c_void) -> u32 {
    c_guard(
        || ASYNC_STATES.remove_or_defer(state_tok.addr()) as u32,
        |_| DevStatus::Panicked as u32,
    )
}

// ============================================================================
// Leaf Fiber Bridge (`#[cfg(feature = "fiber")]`, Single Thread-Pinned Stack)
// ============================================================================

#[cfg(feature = "fiber")]
#[derive(Default)]
struct DevLeafFiberSlot {
    pending_step: Option<PendingLeafStep>,
    incoming: Option<DevLeafResumeVal>,
    terminal: Option<AsyncFunOutcome>,
    panic_msg: Option<String>,
    cancelled: bool,
}

#[cfg(feature = "fiber")]
pub(crate) struct DevLeafFiberBridge<'y> {
    fiber: RawFiber<'y>,
    slot: Arc<Mutex<DevLeafFiberSlot>>,
    pub(crate) meta: DevLeafMeta,
}

#[cfg(feature = "fiber")]
impl DevLeafFiberBridge<'_> {
    pub(crate) fn is_cancelled(&self) -> bool {
        !dreamvm_fiber::channel::is_installed()
            || self
                .slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .cancelled
            || self.meta.is_host_cancelled()
    }

    pub(crate) fn park_step(&mut self, step: PendingLeafStep) -> DevLeafResumeVal {
        {
            let mut g = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
            if g.cancelled {
                return DevLeafResumeVal::Cancelled;
            }
            g.incoming = None;
            g.pending_step = Some(step);
        }
        if self.fiber.park_reentrant(FiberDesire::TryRecv).is_none() {
            return DevLeafResumeVal::Cancelled;
        }
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .incoming
            .take()
            .unwrap_or(DevLeafResumeVal::Cancelled)
    }
}

/// Start arguments supplied to a macro-generated dev-reload fiber leaf coroutine body.
#[cfg(feature = "fiber")]
#[doc(hidden)]
pub struct DevLeafFiberStartArgs<'y> {
    pub(crate) owner: CoreResourceOwner,
    pub(crate) bridge: DevLeafFiberBridge<'y>,
}

/// Type-erased fiber leaf closure created after one-shot argument decoding.
#[cfg(feature = "fiber")]
#[doc(hidden)]
pub type DevLeafFiberFn =
    Box<dyn for<'y> FnOnce(DevLeafFiberStartArgs<'y>) -> Option<AsyncFunOutcome> + Send>;

/// Boxes a fiber leaf closure for [`DevLeafFiberEntry`].
#[cfg(feature = "fiber")]
#[doc(hidden)]
pub fn box_dev_leaf_fiber<F>(body: F) -> DevLeafFiberFn
where
    F: for<'y> FnOnce(DevLeafFiberStartArgs<'y>) -> Option<AsyncFunOutcome> + Send + 'static,
{
    Box::new(body)
}

#[cfg(feature = "fiber")]
enum FiberLeafStage {
    Unstarted {
        body: DevLeafFiberFn,
        meta: DevLeafMeta,
        owner: Option<CoreResourceOwner>,
    },
    Running {
        coro: PinnedCoroutine,
        owner: CoreResourceOwner,
    },
    Finished,
}

#[cfg(feature = "fiber")]
struct DevLeafFiberState {
    stage: FiberLeafStage,
    slot: Arc<Mutex<DevLeafFiberSlot>>,
}

#[cfg(feature = "fiber")]
fn leaf_resume_fiber_safe(
    state_tok: usize,
    inp: &DevResumeIn,
    view_a: &ffi::TrustedView<true>,
    view_b: &ffi::TrustedView<true>,
) -> DevStepOut {
    let Ok(checked_out) = FIBER_STATES.checkout(state_tok) else {
        return bif_err_step_out(BifErr::BadArg);
    };
    let mut guard = StateCheckout {
        table: &FIBER_STATES,
        tok: state_tok,
        val: Some(checked_out),
    };
    let Some(state) = guard.val.as_mut() else {
        return bif_err_step_out(BifErr::BadArg);
    };
    c_guard(
        || {
            let Some(incoming_res) = with_active_tables(|_, _, resources| {
                decode_resume_in(inp.kind, inp.exc_class_atom, view_a, view_b, resources)
            }) else {
                return bif_err_step_out(BifErr::BadArg);
            };
            let Ok(incoming) = incoming_res else {
                return bif_err_step_out(BifErr::BadArg);
            };
            let mut is_first_step = false;
            if matches!(state.stage, FiberLeafStage::Unstarted { .. }) {
                is_first_step = true;
                let FiberLeafStage::Unstarted { body, meta, owner } =
                    core::mem::replace(&mut state.stage, FiberLeafStage::Finished)
                else {
                    return bif_err_step_out(BifErr::BadArg);
                };
                let Some(owner) = owner.or_else(|| ffi::with_active_ops(|a| a.owner()).flatten())
                else {
                    return bif_err_step_out(BifErr::BadArg);
                };
                let host_ctx = FiberHostContext {
                    vm_id: meta.vm_table_id,
                    raw_pid: RawWord(meta.caller_pid_raw),
                    resource_owner: owner.clone(),
                    atoms: Arc::clone(meta.import_atoms_arc()),
                    resources: Arc::new(meta.resources.clone()),
                    nodes: Arc::new(NodeIdentityTable::new()),
                    local_node: meta.local_node.clone(),
                    creation: Arc::new(core::sync::atomic::AtomicU32::new(meta.creation)),
                    beam_enabled: true,
                    timers: None,
                    signals: None,
                };
                let step_owner = owner.clone();
                let slot_for_body = Arc::clone(&state.slot);
                let build = FiberBuild {
                    label: "dream-dev-rbif".to_owned(),
                    stack_bytes: dreamvm_fiber::coroutine::DEFAULT_STACK_BYTES,
                };
                let Ok(coro) = PinnedCoroutine::from_owned_body(build, move |raw_fiber| {
                    let start_args = DevLeafFiberStartArgs {
                        owner,
                        bridge: DevLeafFiberBridge {
                            fiber: raw_fiber,
                            slot: Arc::clone(&slot_for_body),
                            meta,
                        },
                    };
                    match catch_unwind(AssertUnwindSafe(move || body(start_args))) {
                        Ok(opt) => {
                            slot_for_body
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .terminal = opt;
                        }
                        Err(payload) => {
                            if !dreamvm_fiber::channel::is_installed() {
                                std::panic::resume_unwind(payload);
                            }
                            let msg = extract_and_dispose_panic(payload);
                            slot_for_body
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .panic_msg = Some(msg);
                        }
                    }
                    Ok(())
                }) else {
                    return bif_err_step_out(BifErr::SystemLimit);
                };
                coro.set_host_context(host_ctx);
                state.stage = FiberLeafStage::Running {
                    coro,
                    owner: step_owner,
                };
            }
            {
                let mut g = state.slot.lock().unwrap_or_else(PoisonError::into_inner);
                g.pending_step = None;
                if matches!(incoming, Some(DevLeafResumeVal::Cancelled)) {
                    g.cancelled = true;
                }
                g.incoming = incoming;
            }
            let resume_token = if is_first_step {
                FiberResume::Start
            } else {
                FiberResume::MaybeMessage(None)
            };
            let stepped = match &mut state.stage {
                FiberLeafStage::Running { coro, owner } => {
                    with_core_resource_owner(owner.clone(), || coro.step(resume_token))
                }
                FiberLeafStage::Unstarted { .. } | FiberLeafStage::Finished => {
                    return bif_err_step_out(BifErr::BadArg);
                }
            };
            match stepped {
                FiberStepOutcome::Yielded(_) => {
                    let pending = state
                        .slot
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .pending_step
                        .take();
                    pending.map_or_else(
                        || empty_step_out(DevStepKind::Yield),
                        PendingLeafStep::into_dev_step_out,
                    )
                }
                FiberStepOutcome::Completed(terminal) => {
                    let old = core::mem::replace(&mut state.stage, FiberLeafStage::Finished);
                    if let Err(payload) = catch_unwind(AssertUnwindSafe(move || drop(old))) {
                        dispose_panic_payload(payload);
                    }
                    let (panic_msg, outcome) = {
                        let mut g = state.slot.lock().unwrap_or_else(PoisonError::into_inner);
                        (g.panic_msg.take(), g.terminal.take())
                    };
                    if let Some(msg) = panic_msg {
                        return DevStepOut {
                            kind: DevStepKind::Panicked as u32,
                            slab_a: leaf_panic_detail(&msg),
                            ..empty_step_out(DevStepKind::Panicked)
                        };
                    }
                    if let Some(out) = outcome {
                        return outcome_to_dev_step_out(out);
                    }
                    match terminal {
                        FiberTerminal::Panicked(msg) => DevStepOut {
                            kind: DevStepKind::Panicked as u32,
                            slab_a: leaf_panic_detail(&msg),
                            ..empty_step_out(DevStepKind::Panicked)
                        },
                        FiberTerminal::Normal | FiberTerminal::Stopped { .. } => {
                            bif_err_step_out(BifErr::BadArg)
                        }
                    }
                }
            }
        },
        |msg| DevStepOut {
            kind: DevStepKind::Panicked as u32,
            slab_a: leaf_panic_detail(&msg),
            ..empty_step_out(DevStepKind::Panicked)
        },
    )
}

#[cfg(feature = "fiber")]
extern "C" fn leaf_drop_fiber_cb(state_tok: *mut c_void) -> u32 {
    c_guard(
        || FIBER_STATES.remove_or_defer(state_tok.addr()) as u32,
        |_| DevStatus::Panicked as u32,
    )
}

// ============================================================================
// Leaf Thread Bridge (Safe Token-Owned `DevHostOps::thread_*` Calls)
// ============================================================================

pub(super) enum LeafThreadOp {
    Apply {
        mod_atom: u32,
        fun_atom: u32,
        args: DevOwnedSlab,
        catch_exc: bool,
    },
    Call {
        dest: DevOwnedSlab,
        req: DevOwnedSlab,
        timeout_ms: Option<u64>,
    },
    PdictGet {
        key: DevOwnedSlab,
    },
    PdictPut {
        key: DevOwnedSlab,
        val: DevOwnedSlab,
    },
}

impl LeafThreadOp {
    pub(super) fn dispatch(self, o: &DevHostOps) -> DevStepOut {
        match self {
            Self::Apply {
                mod_atom,
                fun_atom,
                args,
                catch_exc,
            } => (o.thread_apply)(o.host_ctx, mod_atom, fun_atom, args, catch_exc),
            Self::Call {
                dest,
                req,
                timeout_ms,
            } => (o.thread_call_gen)(
                o.host_ctx,
                dest,
                req,
                timeout_ms.is_some(),
                timeout_ms.unwrap_or(0),
            ),
            Self::PdictGet { key } => (o.thread_pdict_get)(o.host_ctx, key),
            Self::PdictPut { key, val } => (o.thread_pdict_put)(o.host_ctx, key, val),
        }
    }
}

pub(super) trait ThreadDec<R> {
    fn decode(
        self,
        step: &DevStepOut,
        view_a: &ffi::TrustedView<true>,
        view_b: &ffi::TrustedView<true>,
    ) -> R;
}

impl<F, R> ThreadDec<R> for F
where
    F: FnOnce(&DevStepOut, &ffi::TrustedView<true>, &ffi::TrustedView<true>) -> R,
{
    fn decode(
        self,
        step: &DevStepOut,
        view_a: &ffi::TrustedView<true>,
        view_b: &ffi::TrustedView<true>,
    ) -> R {
        self(step, view_a, view_b)
    }
}

fn map_leaf_alloc_err(e: DevStatus) -> BifCallError {
    match e {
        DevStatus::Cancelled => BifCallError::Cancelled,
        DevStatus::SystemLimit | DevStatus::OutOfMemory => BifCallError::Bif(BifErr::SystemLimit),
        _ => BifCallError::Bif(BifErr::BadArg),
    }
}

/// Leaf backend stored inside `BifThreadBackend::DevLeaf` (reads active host ops per call).
pub(crate) struct DevLeafThreadBridge {
    pub(crate) meta: DevLeafMeta,
}

impl DevLeafThreadBridge {
    pub(crate) fn apply_raw(
        &self,
        mod_atom: u32,
        fun_atom: u32,
        args_list: DetachedTerm,
    ) -> Result<Result<DetachedTerm, BeamRaised>, BifCallError> {
        let mut args_g =
            OwnedSlabGuard(det_to_host_owned_slab(args_list).map_err(map_leaf_alloc_err)?);
        ffi::with_active_ops(|ops| {
            let args = core::mem::replace(&mut args_g.0, DevOwnedSlab::empty());
            ops.thread(
                LeafThreadOp::Apply {
                    mod_atom,
                    fun_atom,
                    args,
                    catch_exc: true,
                },
                |step: &DevStepOut, va: &ffi::TrustedView<true>, vb: &ffi::TrustedView<true>| {
                    match DevStatus::from_u32(step.mod_atom) {
                        Some(DevStatus::Ok) => match DevResumeKind::from_u32(step.kind) {
                            Some(DevResumeKind::ApplyReturned) => {
                                let det = trusted_view_to_detached(va, &self.meta.resources, false)
                                    .map_err(|_| BifCallError::InvalidReply)?;
                                Ok(Ok(det))
                            }
                            Some(DevResumeKind::ApplyRaised) => {
                                let reason =
                                    trusted_view_to_detached(va, &self.meta.resources, false)
                                        .map_err(|_| BifCallError::InvalidReply)?;
                                let trace =
                                    trusted_view_to_detached(vb, &self.meta.resources, false)
                                        .map_err(|_| BifCallError::InvalidReply)?;
                                Ok(Err(dev_leaf_raised(
                                    step.flags, &reason, &trace, &self.meta,
                                )))
                            }
                            _ => Err(BifCallError::InvalidReply),
                        },
                        Some(DevStatus::Cancelled) => Err(BifCallError::Cancelled),
                        Some(DevStatus::SystemLimit | DevStatus::OutOfMemory) => {
                            Err(BifCallError::Bif(BifErr::SystemLimit))
                        }
                        _ => Err(BifCallError::Bif(BifErr::BadArg)),
                    }
                },
            )
        })
        .unwrap_or(Err(BifCallError::Cancelled))
    }

    pub(crate) fn call_raw<Reply: for<'de> BeamDecode<'de>>(
        &self,
        dst: &ProcessDest,
        req_det: DetachedTerm,
        timeout_ms: Option<u64>,
    ) -> Result<Reply, BifCallError> {
        let foreign_pid = dev_leaf_dest_foreign_pid(dst);
        let dest_det = dev_leaf_encode_dest(dst, &self.meta)
            .map_err(|e| BifCallError::from(CallError::Encode(e)))?;
        let mut dest_g =
            OwnedSlabGuard(det_to_host_owned_slab(dest_det).map_err(map_leaf_alloc_err)?);
        let mut req_g =
            OwnedSlabGuard(det_to_host_owned_slab(req_det).map_err(map_leaf_alloc_err)?);
        ffi::with_active_ops(|ops| {
            let dest = core::mem::replace(&mut dest_g.0, DevOwnedSlab::empty());
            let req = core::mem::replace(&mut req_g.0, DevOwnedSlab::empty());
            ops.thread(
                LeafThreadOp::Call {
                    dest,
                    req,
                    timeout_ms,
                },
                |step: &DevStepOut, va: &ffi::TrustedView<true>, _vb: &ffi::TrustedView<true>| {
                    match DevStatus::from_u32(step.mod_atom) {
                        Some(DevStatus::Ok) => match DevResumeKind::from_u32(step.kind) {
                            Some(DevResumeKind::CallReplied) => {
                                let reply =
                                    trusted_view_to_detached(va, &self.meta.resources, false)
                                        .map_err(|_| BifCallError::InvalidReply)?;
                                map_call_resume(
                                    DevLeafResumeVal::CallReplied(reply),
                                    &self.meta,
                                    foreign_pid,
                                )
                            }
                            Some(DevResumeKind::CallDown) => {
                                let reason =
                                    trusted_view_to_detached(va, &self.meta.resources, false)
                                        .map_err(|_| BifCallError::InvalidReply)?;
                                map_call_resume(
                                    DevLeafResumeVal::CallDown {
                                        code: CALL_DOWN_REASON,
                                        reason,
                                    },
                                    &self.meta,
                                    foreign_pid,
                                )
                            }
                            Some(DevResumeKind::CallTimeout) => {
                                Err(BifCallError::from(CallError::Timeout))
                            }
                            _ => Err(BifCallError::InvalidReply),
                        },
                        Some(DevStatus::InvalidState) => {
                            Err(BifCallError::from(CallError::CallingSelf))
                        }
                        Some(DevStatus::NotSupported) => {
                            Err(BifCallError::from(EvalError::Undef {
                                module: "erlang".to_owned(),
                                function: "send".to_owned(),
                                arity: 2,
                                hint: None,
                            }))
                        }
                        Some(DevStatus::Cancelled) => Err(BifCallError::Cancelled),
                        Some(DevStatus::BadArg) => match foreign_pid {
                            Some(pid) => Err(BifCallError::from(CallError::Destination(
                                NodeDestError::ForeignProcessHandle { pid },
                            ))),
                            None => Err(BifCallError::Bif(BifErr::BadArg)),
                        },
                        Some(DevStatus::SystemLimit | DevStatus::OutOfMemory) => {
                            Err(BifCallError::Bif(BifErr::SystemLimit))
                        }
                        _ => Err(BifCallError::Bif(BifErr::BadArg)),
                    }
                },
            )
        })
        .unwrap_or(Err(BifCallError::Cancelled))
    }

    pub(crate) fn sleep_ms(&self, delay_ms: u64) -> Result<(), BifCallError> {
        let status =
            ffi::with_active_ops(|ops| (ops.raw().thread_sleep)(ops.raw().host_ctx, delay_ms))
                .ok_or(BifCallError::Cancelled)?;
        match DevStatus::from_u32(status) {
            Some(DevStatus::Ok) => Ok(()),
            _ => Err(BifCallError::Cancelled),
        }
    }

    pub(crate) fn pdict_get_raw(
        &self,
        key_det: DetachedTerm,
    ) -> Result<Option<DetachedTerm>, BifCallError> {
        let mut key_g =
            OwnedSlabGuard(det_to_host_owned_slab(key_det).map_err(map_leaf_alloc_err)?);
        ffi::with_active_ops(|ops| {
            let key = core::mem::replace(&mut key_g.0, DevOwnedSlab::empty());
            ops.thread(
                LeafThreadOp::PdictGet { key },
                |step: &DevStepOut, va: &ffi::TrustedView<true>, _vb: &ffi::TrustedView<true>| {
                    match DevStatus::from_u32(step.mod_atom) {
                        Some(DevStatus::Ok) => match DevResumeKind::from_u32(step.kind) {
                            Some(DevResumeKind::PdictValue) => {
                                trusted_view_to_detached(va, &self.meta.resources, false)
                                    .map(Some)
                                    .map_err(|_| BifCallError::InvalidReply)
                            }
                            Some(DevResumeKind::PdictAbsent) => Ok(None),
                            _ => Err(BifCallError::InvalidReply),
                        },
                        Some(DevStatus::NotSupported) => {
                            Err(BifCallError::from(EvalError::Undef {
                                module: "erlang".to_owned(),
                                function: "get".to_owned(),
                                arity: 1,
                                hint: None,
                            }))
                        }
                        Some(DevStatus::Cancelled) => Err(BifCallError::Cancelled),
                        Some(DevStatus::SystemLimit | DevStatus::OutOfMemory) => {
                            Err(BifCallError::Bif(BifErr::SystemLimit))
                        }
                        _ => Err(BifCallError::Bif(BifErr::BadArg)),
                    }
                },
            )
        })
        .unwrap_or(Err(BifCallError::Cancelled))
    }

    pub(crate) fn pdict_put_raw(
        &self,
        key_det: DetachedTerm,
        val_det: DetachedTerm,
    ) -> Result<Option<DetachedTerm>, BifCallError> {
        let mut key_g =
            OwnedSlabGuard(det_to_host_owned_slab(key_det).map_err(map_leaf_alloc_err)?);
        let mut val_g =
            OwnedSlabGuard(det_to_host_owned_slab(val_det).map_err(map_leaf_alloc_err)?);
        ffi::with_active_ops(|ops| {
            let key = core::mem::replace(&mut key_g.0, DevOwnedSlab::empty());
            let val = core::mem::replace(&mut val_g.0, DevOwnedSlab::empty());
            ops.thread(
                LeafThreadOp::PdictPut { key, val },
                |step: &DevStepOut, va: &ffi::TrustedView<true>, _vb: &ffi::TrustedView<true>| {
                    match DevStatus::from_u32(step.mod_atom) {
                        Some(DevStatus::Ok) => match DevResumeKind::from_u32(step.kind) {
                            Some(DevResumeKind::PdictValue) => {
                                trusted_view_to_detached(va, &self.meta.resources, false)
                                    .map(Some)
                                    .map_err(|_| BifCallError::InvalidReply)
                            }
                            Some(DevResumeKind::PdictAbsent) => Ok(None),
                            _ => Err(BifCallError::InvalidReply),
                        },
                        Some(DevStatus::NotSupported) => {
                            Err(BifCallError::from(EvalError::Undef {
                                module: "erlang".to_owned(),
                                function: "put".to_owned(),
                                arity: 2,
                                hint: None,
                            }))
                        }
                        Some(DevStatus::Cancelled) => Err(BifCallError::Cancelled),
                        Some(DevStatus::SystemLimit | DevStatus::OutOfMemory) => {
                            Err(BifCallError::Bif(BifErr::SystemLimit))
                        }
                        _ => Err(BifCallError::Bif(BifErr::BadArg)),
                    }
                },
            )
        })
        .unwrap_or(Err(BifCallError::Cancelled))
    }
}

/// Start arguments supplied to a macro-generated dev-reload thread leaf worker body.
#[doc(hidden)]
pub struct DevLeafThreadStartArgs {
    pub(crate) owner: CoreResourceOwner,
    pub(crate) bridge: DevLeafThreadBridge,
}

/// Type-erased thread leaf worker closure created after one-shot argument decoding.
#[doc(hidden)]
pub type DevLeafThreadFn =
    Box<dyn FnOnce(DevLeafThreadStartArgs) -> Option<AsyncFunOutcome> + Send>;

/// Boxes a thread leaf worker closure for [`DevLeafThreadEntry`].
#[doc(hidden)]
pub fn box_dev_leaf_thread<F>(body: F) -> DevLeafThreadFn
where
    F: FnOnce(DevLeafThreadStartArgs) -> Option<AsyncFunOutcome> + Send + 'static,
{
    Box::new(body)
}

struct DevLeafThreadState {
    pending: Option<(DevLeafThreadFn, DevLeafMeta, Option<CoreResourceOwner>)>,
}

fn leaf_resume_thread_safe(state_tok: usize, inp: &DevResumeIn) -> DevStepOut {
    if DevResumeKind::from_u32(inp.kind).is_none() {
        return bif_err_step_out(BifErr::BadArg);
    }
    let Ok(checked_out) = THREAD_STATES.checkout(state_tok) else {
        return bif_err_step_out(BifErr::BadArg);
    };
    let mut guard = StateCheckout {
        table: &THREAD_STATES,
        tok: state_tok,
        val: Some(checked_out),
    };
    let Some(state) = guard.val.as_mut() else {
        return bif_err_step_out(BifErr::BadArg);
    };
    c_guard(
        || {
            let Some((body, meta, owner)) = state.pending.take() else {
                return bif_err_step_out(BifErr::BadArg);
            };
            let Some(owner) = owner.or_else(|| ffi::with_active_ops(|a| a.owner()).flatten())
            else {
                return bif_err_step_out(BifErr::BadArg);
            };
            let run_owner = owner.clone();
            let start_args = DevLeafThreadStartArgs {
                owner,
                bridge: DevLeafThreadBridge { meta },
            };
            let opt_outcome = with_core_resource_owner(run_owner, move || body(start_args));
            opt_outcome.map_or_else(|| bif_err_step_out(BifErr::BadArg), outcome_to_dev_step_out)
        },
        |msg| DevStepOut {
            kind: DevStepKind::Panicked as u32,
            slab_a: leaf_panic_detail(&msg),
            ..empty_step_out(DevStepKind::Panicked)
        },
    )
}

extern "C" fn leaf_drop_thread_cb(state_tok: *mut c_void) -> u32 {
    c_guard(
        || THREAD_STATES.remove_or_defer(state_tok.addr()) as u32,
        |_| DevStatus::Panicked as u32,
    )
}

// ============================================================================
// Focused Unit Tests (Soundness, Handle Tables, Graph Validator, `select!`)
// ============================================================================

#[cfg(test)]
mod tests {
    use dreamvm_core_heap::cold_resources::cold_handle_header;
    use dreamvm_core_word::{HeaderSubtag, IMM_NON_VALUE_TAG, SPACE_LITERAL, SPACE_OLD};

    use super::*;

    #[test]
    fn state_table_rejects_forged_cross_type_and_overlapping_checkouts() {
        let tbl_a: StateTable<u32, 3> = StateTable::new();
        let tbl_b: StateTable<u32, 4> = StateTable::new();
        let tok = tbl_a.try_insert(42).expect("insert");

        // Forged, zero, and cross-type tokens fail cleanly with `AbiError`.
        assert_eq!(tbl_a.checkout(0), Err(DevStatus::AbiError));
        assert_eq!(tbl_a.checkout(0xDEAD_BEEF), Err(DevStatus::AbiError));
        assert_eq!(tbl_b.checkout(tok), Err(DevStatus::AbiError));
        assert_eq!(tbl_b.remove_or_defer(tok), DevStatus::Ok);

        // Concurrent/overlapping checkout returns `InvalidState`; drop while busy is deferred.
        let val = tbl_a.checkout(tok).expect("first checkout");
        assert_eq!(val, 42);
        assert_eq!(tbl_a.checkout(tok), Err(DevStatus::InvalidState));
        assert_eq!(tbl_a.remove_or_defer(tok), DevStatus::InvalidState);

        // Checkin performs deferred removal; subsequent checkout fails and drops are idempotent.
        tbl_a.checkin(tok, val);
        assert_eq!(tbl_a.checkout(tok), Err(DevStatus::AbiError));
        assert_eq!(tbl_a.remove_or_defer(tok), DevStatus::Ok);
        assert_eq!(tbl_a.remove_or_defer(0xDEAD_BEEF), DevStatus::Ok);
    }

    #[test]
    fn dev_waker_allows_recursive_wake_without_deadlock_and_ignores_forged_drops() {
        struct RecWake {
            depth: AtomicUsize,
            slot: Mutex<Option<Waker>>,
        }
        impl Wake for RecWake {
            fn wake_by_ref(self: &Arc<Self>) {
                if self.depth.fetch_add(1, Ordering::SeqCst) == 0
                    && let Some(w) = self
                        .slot
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone()
                {
                    w.wake_by_ref();
                }
            }
            fn wake(self: Arc<Self>) {
                self.wake_by_ref();
            }
        }

        let rec = Arc::new(RecWake {
            depth: AtomicUsize::new(0),
            slot: Mutex::new(None),
        });
        let mut dw = waker_into_dev_waker(Waker::from(Arc::clone(&rec))).expect("waker insert");
        let std_w = clone_dev_waker_to_std_waker(&dw).expect("waker clone");
        *rec.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(std_w.clone());
        std_w.wake_by_ref();
        assert_eq!(rec.depth.load(Ordering::SeqCst), 2);
        *rec.slot.lock().unwrap_or_else(PoisonError::into_inner) = None;
        drop(std_w);
        drop_dev_waker(&mut dw);
        // Repeated and forged drops are safe no-ops.
        drop_dev_waker(&mut dw);
        dev_waker_drop_cb(ptr::without_provenance_mut(0x1234_5678));
    }

    #[test]
    fn slab_graph_validator_accepts_dag_and_rejects_cycles_oob_and_bad_custody() {
        let leaf_tup_hdr = HeaderWord::new(HeaderSubtag::Tuple, 0, 1).0;
        let outer_tup_hdr = HeaderWord::new(HeaderSubtag::Tuple, 0, 2).0;
        let leaf_ptr = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 3);
        let root = RawWord::direct(TAG_TUPLE, SPACE_DETACHED, 0);

        // Legal shared DAG: `{leaf, leaf}` where `leaf = {7}`.
        let dag_words = [
            outer_tup_hdr,
            leaf_ptr.0,
            leaf_ptr.0,
            leaf_tup_hdr,
            RawWord::small(7).0,
        ];
        assert_eq!(validate_slab_graph(root, &dag_words, &[], &[]), Ok(()));

        // Direct self-cycle: `{root, 1}`.
        let cycle_words = [outer_tup_hdr, root.0, RawWord::small(1).0];
        assert_eq!(
            validate_slab_graph(root, &cycle_words, &[], &[]),
            Err(DevStatus::AbiError)
        );

        // Non-detached spaces rejected.
        for bad_space in [SPACE_YOUNG, SPACE_OLD, SPACE_LITERAL] {
            let bad = RawWord::direct(TAG_TUPLE, bad_space, 0);
            assert_eq!(
                validate_slab_graph(bad, &dag_words, &[], &[]),
                Err(DevStatus::AbiError)
            );
        }

        // Interior-word pointer overlap rejected (pointing at index 1 of `{7, 8}`).
        let overlap = [
            outer_tup_hdr,
            RawWord::direct(TAG_CONS, SPACE_DETACHED, 1).0,
            RawWord::NIL.0,
        ];
        assert_eq!(
            validate_slab_graph(root, &overlap, &[], &[]),
            Err(DevStatus::AbiError)
        );

        // Tag/subtag mismatch (`TAG_BOXED` pointing at `HDR_TUPLE`) rejected.
        let boxed_tup = RawWord::direct(TAG_BOXED, SPACE_DETACHED, 0);
        assert_eq!(
            validate_slab_graph(boxed_tup, &dag_words, &[], &[]),
            Err(DevStatus::AbiError)
        );

        // Forbidden non-pointer immediate (`IMM_NON_VALUE_TAG`) rejected.
        assert_eq!(
            validate_slab_graph(RawWord(IMM_NON_VALUE_TAG), &[], &[], &[]),
            Err(DevStatus::AbiError)
        );

        // `HDR_REFC_BIN` OOB slot & byte length > backing rejected.
        let refc_hdr = HeaderWord::new(HeaderSubtag::RefcBin, 0, 10).0;
        let refc_root = RawWord::direct(TAG_BOXED, SPACE_DETACHED, 0);
        assert_eq!(
            validate_slab_graph(refc_root, &[refc_hdr, 0], &[], &[]),
            Err(DevStatus::AbiError)
        );
        assert_eq!(
            validate_slab_graph(refc_root, &[refc_hdr, 0], &[9], &[]),
            Err(DevStatus::AbiError)
        );
        assert_eq!(
            validate_slab_graph(refc_root, &[refc_hdr, 0], &[10], &[]),
            Ok(())
        );

        // `HDR_SUB_BIN` bit window overflow rejected.
        let sub_hdr = HeaderWord::new(HeaderSubtag::SubBin, 1, 0).0; // 1 extra tail bit
        let sub_root = RawWord::direct(TAG_BOXED, SPACE_DETACHED, 2);
        let sub_words = [refc_hdr, 0, sub_hdr, refc_root.0, 0, 10]; // 10*8 + 1 > 10*8
        assert_eq!(
            validate_slab_graph(sub_root, &sub_words, &[10], &[]),
            Err(DevStatus::AbiError)
        );

        // `HDR_COLD_HANDLE` requires matching `DevColdEntry` custody.
        let cold_hdr = cold_handle_header(ColdKind::Resource, 5).0;
        let cold_root = RawWord::direct(TAG_BOXED, SPACE_DETACHED, 0);
        assert_eq!(
            validate_slab_graph(cold_root, &[cold_hdr, 12], &[], &[]),
            Err(DevStatus::AbiError)
        );
        let entry = DevColdEntry {
            slot_idx: 12,
            generation: 5,
            kind: ColdKind::Resource as u8,
            _pad: [0; 7],
        };
        assert_eq!(
            validate_slab_graph(cold_root, &[cold_hdr, 12], &[], &[entry]),
            Ok(())
        );
    }

    #[test]
    fn leaf_op_future_drop_marks_inflight_cancelled_and_rejects_stale_reply() {
        let slot = Arc::new(Mutex::new(DevLeafAsyncSlot::default()));
        let mut fut1 = DevLeafOpFuture {
            slot: Arc::clone(&slot),
            step: Some(PendingLeafStep::Sleep { delay_ms: 60_000 }),
            op_id: None,
            completed: false,
        };
        let w = Waker::noop();
        let mut cx = Context::from_waker(w);
        assert!(Pin::new(&mut fut1).poll(&mut cx).is_pending());

        // Simulate host taking pending step 1 into flight.
        let id1 = {
            let mut g = slot.lock().unwrap_or_else(PoisonError::into_inner);
            let (id, _) = g.pending_step.take().expect("step queued");
            g.inflight_op_id = Some(id);
            id
        };

        // Competing `select!` branch wins and drops `fut1` while op 1 is still in flight.
        drop(fut1);
        {
            let mut g = slot.lock().unwrap_or_else(PoisonError::into_inner);
            assert_eq!(g.inflight_op_id, None);
            assert!(g.inflight_cancelled);
            // A stale reply tagged with `id1` must not wake a newer op `id2`.
            g.incoming = Some((id1, DevLeafResumeVal::SleepFired));
        }

        let mut fut2 = DevLeafOpFuture {
            slot: Arc::clone(&slot),
            step: Some(PendingLeafStep::Sleep { delay_ms: 10 }),
            op_id: None,
            completed: false,
        };
        assert!(Pin::new(&mut fut2).poll(&mut cx).is_pending());
        {
            let mut g = slot.lock().unwrap_or_else(PoisonError::into_inner);
            assert!(!g.inflight_cancelled);
            g.incoming = Some((id1, DevLeafResumeVal::SleepFired));
        }
        assert!(Pin::new(&mut fut2).poll(&mut cx).is_pending());
    }

    #[test]
    fn leaf_wake_signal_sets_woken_and_forwards_to_latest_host_waker() {
        struct CountWaker(AtomicUsize);
        impl Wake for CountWaker {
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn wake(self: Arc<Self>) {
                self.wake_by_ref();
            }
        }
        let c1 = Arc::new(CountWaker(AtomicUsize::new(0)));
        let c2 = Arc::new(CountWaker(AtomicUsize::new(0)));
        let sig = LeafWakeSignal::new(Waker::from(Arc::clone(&c1)));
        let leaf_w = Waker::from(Arc::clone(&sig));
        sig.update_host_waker(&Waker::from(Arc::clone(&c2)));
        leaf_w.wake_by_ref();
        assert!(sig.woken.swap(false, Ordering::AcqRel));
        assert_eq!(c1.0.load(Ordering::SeqCst), 0);
        assert_eq!(c2.0.load(Ordering::SeqCst), 1);
    }
}
