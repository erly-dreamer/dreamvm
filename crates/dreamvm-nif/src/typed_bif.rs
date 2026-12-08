//! Zero-ceremony `#[bif]` runtime helpers: zero-alloc `TurnDecoder` argument
//! projection, autoref return lowering (`BeamEncode`, `Result<T, E>`, `CallbackResult<T>`,
//! `BifRet<'call>`), and `SPACE_DETACHED` `dirty_cpu` / `dirty_io` worker-pool offload.
//!
//! The same worker pools and caller park serve [`run_dirty_job`], which runs a native
//! function's blocking host call off the scheduler and finishes it on the caller's own.

use core::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock, RwLock, mpsc};

use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::term_ops::alloc_tuple_in_heap;
use dreamvm_core_bif::yielding::{ExcClass, await_dirty_bif_ret, raise_cold_raw, trap_to};
use dreamvm_core_bif::{BIF_RAW, BifErr, BifRet, BifVal, CoreBifEnv, CoreBifRegistration};
use dreamvm_core_heap::TurnRead;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::{
    AtomTable, BrandWord, HDR_SUBTAG_MASK, HDR_TUPLE, NodeIdentityTable, NodeSlot, RawWord,
    TAG_TUPLE,
};
use dreamvm_resources::CaughtDispatch;
use erly_symbols::Atom;

use crate::core_codec::{
    BeamDecode, BeamEncode, BifCtxSink, CoreEncodeError, TurnByteScratch, TurnDecoder,
    encode_to_detached_slab_with_node, write_foreign_slab_to_sink,
};

/// Stack-held `(local_node, creation)` resolved from `atoms.node_table()` for a `#[bif]` turn.
#[doc(hidden)]
pub struct TypedBifNodeCtx {
    local: Option<(Atom, u32)>,
}

impl TypedBifNodeCtx {
    /// Extract any attached `(local_node, creation)` from `atoms.node_table()`.
    #[inline]
    #[must_use]
    pub fn from_atoms(atoms: &AtomTable) -> Self {
        let local = atoms
            .node_table()
            .and_then(NodeIdentityTable::local)
            .and_then(|(name, creation)| {
                Atom::from_utf8(name.as_bytes())
                    .ok()
                    .map(|atom| (atom, creation))
            });
        Self { local }
    }
}

/// Construct a [`TurnDecoder`] wired with `atoms`, `resources`, `atoms.node_table()`,
/// and any local `(node_name, creation)` recorded in `node_ctx`.
#[doc(hidden)]
#[inline]
#[must_use]
pub fn make_typed_bif_decoder<'a, 'turn>(
    read: &'a TurnRead<'a, 'turn>,
    atoms: &'a AtomTable,
    resources: &'a SharedColdResourceTable,
    scratch: &'a TurnByteScratch,
    node_ctx: &'a TypedBifNodeCtx,
) -> TurnDecoder<'a, 'turn> {
    let mut dec = TurnDecoder::new(read, atoms, scratch).with_shared_cold_table(resources);
    if let Some(nodes) = atoms.node_table() {
        dec = dec.with_node_table(nodes);
    }
    if let Some((ref local_atom, creation)) = node_ctx.local {
        dec = dec.with_local_node(local_atom, creation);
    }
    dec
}

/// Decode one `BifVal<'turn>` argument using `dec`, mapping any type or range mismatch
/// to `BifErr::BadArg` (`0x7D` sentinel) without interning dynamic atoms.
///
/// # Errors
///
/// Returns [`BifErr::BadArg`] if `arg` does not decode as `T`.
#[doc(hidden)]
#[inline]
pub fn decode_typed_bif_arg<'a, 'turn, T: BeamDecode<'a>>(
    dec: &TurnDecoder<'a, 'turn>,
    arg: BifVal<'turn>,
) -> Result<T, BifErr> {
    T::decode_beam(dec, BrandWord::from_raw_unchecked_brand(arg.raw(BIF_RAW)))
        .map_err(|_| BifErr::BadArg)
}

/// Error types that raise a BEAM BIF exception (`BifErr`) when returned inside `Result<T, E>`
/// from a `#[bif]` function (as opposed to domain `BeamEncode` errors, which encode
/// as `{error, E}`).
///
/// `Result<T, BifErr>` raises a BEAM exception.
/// `Result<T, E>` where `E: Encode` returns `{ok, T}` or `{error, E}` instead.
/// Changing `.map_err(...)` between these changes the BEAM contract.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not implement `TypedBifRaiseError`",
    label = "this error type does not raise a BEAM exception",
    note = "use `BifErr` to raise a BEAM exception from #[bif]",
    note = "`Result<T, E>` where `E: Encode` returns `{{ok, T}} | {{error, E}}` instead of raising; `.map_err(...)` changes which BEAM contract applies"
)]
pub trait TypedBifRaiseError {
    /// Map `self` to a fast `BifErr` sentinel code.
    fn into_bif_err(self) -> BifErr;
}

impl TypedBifRaiseError for BifErr {
    #[inline(always)]
    fn into_bif_err(self) -> BifErr {
        self
    }
}

impl TypedBifRaiseError for CoreEncodeError {
    #[inline(always)]
    fn into_bif_err(self) -> BifErr {
        match self {
            Self::NonFiniteFloat | Self::AtomTooLong | Self::MapDuplicateKey | Self::JsonEncode => {
                BifErr::BadArg
            }
            Self::InlineCapacityExceeded | Self::MissingResourceTable | Self::SystemLimit => {
                BifErr::SystemLimit
            }
        }
    }
}

/// Single-use wrapper enabling zero-overlap autoref dispatch in `#[bif]` return lowering.
#[doc(hidden)]
pub struct TypedBifOut<R>(Cell<Option<R>>);

impl<R> TypedBifOut<R> {
    /// Wrap the user function's return value `val`.
    #[inline(always)]
    pub const fn new(val: R) -> Self {
        Self(Cell::new(Some(val)))
    }

    /// Takes the wrapped return value out of this single-use slot.
    ///
    /// # Panics
    ///
    /// Panics if called more than once on the same `TypedBifOut`.
    #[doc(hidden)]
    #[inline(always)]
    pub fn take(&self) -> R {
        self.0
            .take()
            .expect("TypedBifOut::lower_typed_bif_ret called once")
    }
}

/// Priority-1 return lowering (`BifRet<'call>` pass-through and `Result<T, E: TypedBifRaiseError>`).
#[doc(hidden)]
pub trait TypedBifSpecialReturn<'call> {
    /// Lower into a single-register `BifRet<'call>`.
    fn lower_typed_bif_ret(self, env: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call>;
}

impl<'call> TypedBifSpecialReturn<'call> for &TypedBifOut<BifRet<'call>> {
    #[inline(always)]
    fn lower_typed_bif_ret(self, _env: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
        self.take()
    }
}

impl<'call, T, E> TypedBifSpecialReturn<'call> for &TypedBifOut<Result<T, E>>
where
    T: BeamEncode,
    E: TypedBifRaiseError,
{
    #[inline]
    fn lower_typed_bif_ret(self, env: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
        match self.take() {
            Ok(val) => encode_value_to_bif_ret(&val, env),
            Err(err) => BifRet::err(err.into_bif_err()),
        }
    }
}

/// Priority-2 return lowering for any `R: BeamEncode` (including `Result<T, DomainErr>`
/// where `DomainErr: BeamEncode`, which encodes as `{ok, T} | {error, DomainErr}`).
///
/// `Result<T, E>` where `E: Encode` encodes as `{ok, T}` or `{error, E}`.
/// `Result<T, BifErr>` raises a BEAM exception instead.
/// Changing `.map_err(...)` between these changes the BEAM contract.
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be returned from a `#[bif]` function",
    label = "this return type is not encodable as a BEAM term",
    note = "the return type must implement `Encode` (add `#[derive(Encode)]`)",
    note = "`Result<T, E: Encode>` returns `{{ok, T}} | {{error, E}}`; `Result<T, BifErr>` raises a BEAM exception. `.map_err(...)` changes which BEAM contract applies",
    note = "reentrant typed BIFs also accept `BifCallError` to raise a BEAM exception"
)]
#[doc(hidden)]
pub trait TypedBifEncodeReturn<'call> {
    /// Encode `self` onto `env.ctx` and return `BifRet<'call>`.
    fn lower_typed_bif_ret(&self, env: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call>;
}

impl<'call, R: BeamEncode> TypedBifEncodeReturn<'call> for TypedBifOut<R> {
    #[inline]
    fn lower_typed_bif_ret(&self, env: &mut CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
        let val = self.take();
        encode_value_to_bif_ret(&val, env)
    }
}

#[inline]
fn encode_value_to_bif_ret<'call, T: BeamEncode>(
    val: &T,
    env: &mut CoreBifEnv<'_, 'call, '_>,
) -> BifRet<'call> {
    match crate::BifEnv::from_core(env).encode(val) {
        Ok(value) => BifRet::ok(value),
        Err(err) => BifRet::err(err.into_bif_err()),
    }
}

// ---------------------------------------------------------------------------
// Dirty `#[bif(schedule = "dirty_cpu" | "dirty_io")]` Off-Scheduler Pool
// ---------------------------------------------------------------------------

/// Off-scheduler worker pool class for `#[bif(schedule = "...")]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypedDirtySchedule {
    /// CPU-bound off-scheduler worker pool.
    Cpu,
    /// Blocking I/O off-scheduler worker pool.
    Io,
}

/// Detached outcome produced by a dirty `#[bif]` worker closure.
pub enum DirtyTypedOutcome {
    /// Successfully encoded return value in a `SPACE_DETACHED` slab.
    Value(DetachedTermSlab),
    /// Raised `BifErr` sentinel (`BadArg`, `SystemLimit`, etc.).
    Err(BifErr),
}

/// Internal worker completion transport, keeping caught native panics distinct
/// from user-returned `BifErr` outcomes without expanding [`DirtyTypedOutcome`].
enum DirtyWorkerResult {
    Outcome(DirtyTypedOutcome),
    Panic,
}

/// Disposes of a caught panic payload without unwinding even when the
/// payload's own `Drop` (or a nested panic payload's `Drop`) panics.
fn dispose_panic_payload(payload: Box<dyn std::any::Any + Send>) {
    if let Err(secondary) = catch_unwind(AssertUnwindSafe(move || drop(payload)))
        && let Err(tertiary) = catch_unwind(AssertUnwindSafe(move || drop(secondary)))
    {
        std::mem::forget(tertiary);
    }
}

/// Runs `f` inside a panic boundary, disposing of any caught payload without
/// allowing secondary destructors to unwind.
fn catch_and_discard(f: impl FnOnce()) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(f)) {
        dispose_panic_payload(payload);
    }
}

/// Invokes a dirty worker closure inside a contained panic boundary and
/// disposes of any caught panic payload before returning a terminal result.
fn run_dirty_worker_contained(
    worker: TypedDirtyWorkerFn,
    slabs: &[DetachedTermSlab],
    atoms: &Arc<AtomTable>,
    resources: &Arc<SharedColdResourceTable>,
) -> DirtyWorkerResult {
    match catch_unwind(AssertUnwindSafe(|| worker(slabs, atoms, resources))) {
        Ok(out) => DirtyWorkerResult::Outcome(out),
        Err(payload) => {
            dispose_panic_payload(payload);
            DirtyWorkerResult::Panic
        }
    }
}

fn encode_dirty_value_to_slab<T: BeamEncode>(
    val: &T,
    atoms: &Arc<AtomTable>,
    resources: &Arc<SharedColdResourceTable>,
) -> DirtyTypedOutcome {
    let node_ctx = TypedBifNodeCtx::from_atoms(atoms);
    let default_local = Atom::known("nonode@nohost");
    let (local_atom, creation) = match node_ctx.local {
        Some((ref a, c)) => (a, c),
        None => (&default_local, 0),
    };
    match encode_to_detached_slab_with_node(
        val,
        Arc::clone(atoms),
        Some(Arc::clone(resources)),
        atoms.node_table(),
        local_atom,
        creation,
    ) {
        Ok(slab) => DirtyTypedOutcome::Value(slab),
        Err(e) => DirtyTypedOutcome::Err(e.into_bif_err()),
    }
}

/// Priority-1 dirty return lowering (`Result<T, E: TypedBifRaiseError>`).
#[doc(hidden)]
pub trait TypedDirtySpecialReturn {
    /// Encode into a `SPACE_DETACHED` [`DirtyTypedOutcome`].
    fn lower_dirty_outcome(
        self,
        atoms: &Arc<AtomTable>,
        resources: &Arc<SharedColdResourceTable>,
    ) -> DirtyTypedOutcome;
}

impl<T, E> TypedDirtySpecialReturn for &TypedBifOut<Result<T, E>>
where
    T: BeamEncode,
    E: TypedBifRaiseError,
{
    fn lower_dirty_outcome(
        self,
        atoms: &Arc<AtomTable>,
        resources: &Arc<SharedColdResourceTable>,
    ) -> DirtyTypedOutcome {
        match self.take() {
            Ok(val) => encode_dirty_value_to_slab(&val, atoms, resources),
            Err(err) => DirtyTypedOutcome::Err(err.into_bif_err()),
        }
    }
}

/// Priority-2 dirty return lowering for any `R: BeamEncode`.
#[doc(hidden)]
pub trait TypedDirtyEncodeReturn {
    /// Encode into a `SPACE_DETACHED` [`DirtyTypedOutcome`].
    fn lower_dirty_outcome(
        &self,
        atoms: &Arc<AtomTable>,
        resources: &Arc<SharedColdResourceTable>,
    ) -> DirtyTypedOutcome;
}

impl<R: BeamEncode> TypedDirtyEncodeReturn for TypedBifOut<R> {
    fn lower_dirty_outcome(
        &self,
        atoms: &Arc<AtomTable>,
        resources: &Arc<SharedColdResourceTable>,
    ) -> DirtyTypedOutcome {
        let val = self.take();
        encode_dirty_value_to_slab(&val, atoms, resources)
    }
}

/// Decode one owned argument from a detached `SPACE_DETACHED` slab on a dirty worker.
///
/// # Errors
///
/// Returns [`BifErr::BadArg`] if `slab` does not decode as `T`.
#[doc(hidden)]
pub fn decode_dirty_slab_arg<T: for<'a> BeamDecode<'a>>(
    slab: &DetachedTermSlab,
    atoms: &Arc<AtomTable>,
    resources: &Arc<SharedColdResourceTable>,
) -> Result<T, BifErr> {
    let scratch = TurnByteScratch::new();
    let node_ctx = TypedBifNodeCtx::from_atoms(atoms);
    slab.with_turn_read(&[], |read, root| {
        let dec = make_typed_bif_decoder(read, atoms, resources, &scratch, &node_ctx).with_vm_arcs(
            atoms,
            Some(resources),
            None,
        );
        T::decode_beam(&dec, root).map_err(|_| BifErr::BadArg)
    })
}

enum DirtyCallSlot {
    Running,
    Finished(DirtyWorkerResult),
    /// A native job's output, finished by its caller on resumption.
    FinishedNative(Box<dyn FinishDirtyJob>),
}

/// Finishes a [`run_dirty_job`] job on the caller's scheduler: `args` are the
/// arguments of the native function that started it, and the job's output is
/// the third argument.
pub type DirtyJobFinish<T> = for<'ctx, 'call, 'vm> fn(
    &mut CoreBifEnv<'ctx, 'call, 'vm>,
    &[BifVal<'call>],
    T,
) -> BifRet<'call>;

/// A native job's output paired with the function that finishes it.
trait FinishDirtyJob: Send {
    fn finish<'call>(
        self: Box<Self>,
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call>;
}

struct JobOutput<T> {
    output: T,
    finish: DirtyJobFinish<T>,
}

impl<T: Send> FinishDirtyJob for JobOutput<T> {
    fn finish<'call>(
        self: Box<Self>,
        env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        (self.finish)(env, args, self.output)
    }
}

/// A native job that panicked; its caller raises `error:rust_panic`.
struct PanickedJob;

impl FinishDirtyJob for PanickedJob {
    fn finish<'call>(
        self: Box<Self>,
        env: &mut CoreBifEnv<'_, 'call, '_>,
        _args: &[BifVal<'call>],
    ) -> BifRet<'call> {
        raise_rust_panic(env)
    }
}

fn raise_rust_panic<'call>(env: &CoreBifEnv<'_, 'call, '_>) -> BifRet<'call> {
    raise_cold_raw(
        ExcClass::Error,
        RawWord::atom(env.meta.atoms.intern("rust_panic")),
    )
}

const SLOT_EMPTY: u8 = 0;
const SLOT_RUNNING: u8 = 1;
const SLOT_FINISHED: u8 = 2;

struct ActorDirtySlotState {
    job_id: u64,
    slot: Option<DirtyCallSlot>,
    quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    retired: bool,
}

#[inline]
fn drop_in_quota_scope<T>(
    value: T,
    quota: Option<&Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
) {
    if quota.is_none() || dreamvm_core_heap::quota::has_active_isolate_quota() {
        catch_and_discard(move || drop(value));
    } else {
        dreamvm_core_heap::quota::with_isolate_quota(quota, || {
            catch_and_discard(move || drop(value));
        });
    }
}

/// Reusable per-actor dirty slot cached inside `ColdSuspendedState::dirty_slot`
/// so repeated dirty calls on a live actor pay `0` global waker locks, `0`
/// `HashMap` lookups, and `0` per-call map allocations.
struct ActorDirtySlot {
    vm: Arc<RegisteredDirtyVm>,
    pid: RawWord,
    status: AtomicU8,
    active_job_id: AtomicU64,
    state: Mutex<ActorDirtySlotState>,
}

impl ActorDirtySlot {
    fn new(vm: Arc<RegisteredDirtyVm>, pid: RawWord) -> Self {
        Self {
            vm,
            pid,
            status: AtomicU8::new(SLOT_EMPTY),
            active_job_id: AtomicU64::new(0),
            state: Mutex::new(ActorDirtySlotState {
                job_id: 0,
                slot: None,
                quota: None,
                retired: false,
            }),
        }
    }

    /// Marks this slot as `Running` for `job_id`, returning `false` if the slot
    /// was already retired (actor exited or VM tore down).
    fn arm_running(
        &self,
        job_id: u64,
        quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    ) -> bool {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.retired {
            return false;
        }
        let was_none = st.slot.is_none();
        let prev = st.slot.replace(DirtyCallSlot::Running);
        let prev_quota = core::mem::replace(&mut st.quota, quota);
        st.job_id = job_id;
        if was_none {
            self.vm.in_flight_count.fetch_add(1, Ordering::Relaxed);
        }
        self.active_job_id.store(job_id, Ordering::Release);
        self.status.store(SLOT_RUNNING, Ordering::Release);
        drop(st);
        if let Some(old) = prev {
            let _caught = CaughtDispatch::new();
            drop_in_quota_scope(old, prev_quota.as_ref());
        }
        true
    }

    /// Clears `job_id` if it is still the active entry, returning the removed slot
    /// and its associated isolate quota account.
    fn clear_if_matching(
        &self,
        job_id: u64,
    ) -> Option<(
        DirtyCallSlot,
        Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    )> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.job_id != job_id {
            return None;
        }
        let taken = st.slot.take();
        let quota = st.quota.take();
        if taken.is_some() {
            self.vm.in_flight_count.fetch_sub(1, Ordering::Relaxed);
        }
        st.job_id = 0;
        self.active_job_id.store(0, Ordering::Release);
        self.status.store(SLOT_EMPTY, Ordering::Release);
        taken.map(|s| (s, quota))
    }

    /// Retires the slot on actor exit or VM teardown, returning any held entry
    /// and its associated isolate quota account so the caller can drop it inside
    /// a panic and quota boundary.
    fn retire(
        &self,
    ) -> Option<(
        DirtyCallSlot,
        Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    )> {
        let mut st = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.retired = true;
        st.job_id = 0;
        self.active_job_id.store(0, Ordering::Release);
        self.status.store(SLOT_EMPTY, Ordering::Release);
        let taken = st.slot.take();
        let quota = st.quota.take();
        if taken.is_some() {
            self.vm.in_flight_count.fetch_sub(1, Ordering::Relaxed);
        }
        taken.map(|s| (s, quota))
    }
}

struct RegisteredDirtyVm {
    resources_key: usize,
    atoms: Arc<AtomTable>,
    resources: Arc<SharedColdResourceTable>,
    wake: Arc<dyn Fn(RawWord) -> bool + Send + Sync>,
    /// Jobs submitted and not yet retired, which the VM's idle schedulers read.
    running: Arc<AtomicUsize>,
    /// Live active dirty slots (`Pending`/`Running`/`Finished`), maintained in `O(1)`.
    in_flight_count: AtomicUsize,
    /// Per-PID reusable slots, touched only on an actor's first dirty call,
    /// on actor exit, or on VM teardown.
    actor_slots: Mutex<HashMap<RawWord, Arc<ActorDirtySlot>>>,
}

static DIRTY_VM_WAKERS: LazyLock<RwLock<HashMap<usize, Arc<RegisteredDirtyVm>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn lookup_registered_vm(resources_key: usize) -> Option<Arc<RegisteredDirtyVm>> {
    DIRTY_VM_WAKERS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&resources_key)
        .cloned()
}

/// Whether the VM with this [`SharedColdResourceTable::table_id`] schedules in
/// real time, so that a process of it can park while a dirty worker runs.
#[doc(hidden)]
#[must_use]
pub fn has_registered_vm(resources_key: usize) -> bool {
    DIRTY_VM_WAKERS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(&resources_key)
}

/// Returns the calling actor's reusable [`ActorDirtySlot`], hitting the cached
/// handle on `env.ctx.dirty_slot` (`0` global locks, `0` map lookups) when live.
fn resolve_actor_dirty_slot(env: &mut CoreBifEnv<'_, '_, '_>) -> Option<Arc<ActorDirtySlot>> {
    let res_key = env.meta.resources.table_id();
    let pid = env.meta.self_pid;
    if let Some(cached) = env.ctx.dirty_slot.as_ref()
        && let Some(slot) = cached.downcast_ref::<ActorDirtySlot>()
        && slot.vm.resources_key == res_key
        && slot.pid == pid
    {
        let retired = slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retired;
        if !retired && let Ok(arc) = Arc::downcast::<ActorDirtySlot>(Arc::clone(cached)) {
            return Some(arc);
        }
    }
    let vm = lookup_registered_vm(res_key)?;
    let slot = {
        let mut map = vm
            .actor_slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            map.entry(pid)
                .or_insert_with(|| Arc::new(ActorDirtySlot::new(Arc::clone(&vm), pid))),
        )
    };
    let cloned: Arc<ActorDirtySlot> = Arc::clone(&slot);
    let erased: Arc<dyn core::any::Any + Send + Sync> = cloned;
    env.ctx.dirty_slot = Some(erased);
    Some(slot)
}

/// RAII guard unregistering a VM's dirty `#[bif]` waker on teardown.
pub struct DirtyBifWakerGuard {
    resources_key: usize,
    entry: Arc<RegisteredDirtyVm>,
}

impl Drop for DirtyBifWakerGuard {
    fn drop(&mut self) {
        // Retire only the registration this guard owns.
        let removed = {
            let mut wakers = DIRTY_VM_WAKERS
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match wakers
                .get(&self.resources_key)
                .is_some_and(|current| Arc::ptr_eq(current, &self.entry))
            {
                true => wakers.remove(&self.resources_key),
                false => None,
            }
        };
        let vm = removed.unwrap_or_else(|| Arc::clone(&self.entry));
        let actor_slots: Vec<Arc<ActorDirtySlot>> = vm
            .actor_slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, slot)| slot)
            .collect();
        let drained: Vec<_> = actor_slots
            .into_iter()
            .filter_map(|slot| slot.retire())
            .collect();
        if !drained.is_empty() {
            let _caught = CaughtDispatch::new();
            // A panicking resource `Drop` inside a retired slot must not skip
            // the finalizer sweep or unwind out of this guard.
            for (slot_val, quota) in drained {
                drop_in_quota_scope(slot_val, quota.as_ref());
            }
            let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
                &vm.resources,
            );
        }
    }
}

/// Register a per-VM `dirty_done` signal waker keyed by `resources.table_id()`.
/// `running` counts this VM's jobs from submission until their worker is done
/// with them, for its idle schedulers to read.
///
/// # Panics
///
/// Panics if a live registration already exists for `resources_key`, leaving
/// the existing registration intact so parked continuations cannot lose their
/// in-flight result table.
#[must_use]
pub fn register_dirty_bif_waker(
    resources_key: usize,
    atoms: Arc<AtomTable>,
    resources: Arc<SharedColdResourceTable>,
    wake: Arc<dyn Fn(RawWord) -> bool + Send + Sync>,
    running: Arc<AtomicUsize>,
) -> DirtyBifWakerGuard {
    let entry = Arc::new(RegisteredDirtyVm {
        resources_key,
        atoms,
        resources,
        wake,
        running,
        in_flight_count: AtomicUsize::new(0),
        actor_slots: Mutex::new(HashMap::new()),
    });
    let already_live = {
        let mut wakers = DIRTY_VM_WAKERS
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match wakers.entry(resources_key) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Arc::clone(&entry));
                false
            }
            std::collections::hash_map::Entry::Occupied(_) => true,
        }
    };
    assert!(
        !already_live,
        "dirty typed BIF waker already registered for resource table {resources_key}"
    );
    DirtyBifWakerGuard {
        resources_key,
        entry,
    }
}

/// Clean up any in-flight or completed dirty `#[bif]` call slots belonging to
/// `dead_pid` when an actor exits (for example via `exit(Pid, kill)` while parked in
/// `AwaitDirty`).
pub fn on_actor_exit_dirty_bif(resources_key: usize, dead_pid: RawWord) {
    let Some(vm) = lookup_registered_vm(resources_key) else {
        return;
    };
    // Only the exiting actor's own slot is removed; unrelated in-flight
    // work elsewhere in the VM is neither scanned nor locked.
    let removed_slot = vm
        .actor_slots
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&dead_pid);
    if let Some(actor_slot) = removed_slot
        && let Some((extracted, quota)) = actor_slot.retire()
    {
        let _caught = CaughtDispatch::new();
        drop_in_quota_scope(extracted, quota.as_ref());
    }
}

/// Number of `in_flight` dirty `#[bif]` call slots currently tracked for `resources_key`.
#[doc(hidden)]
#[must_use]
pub fn in_flight_dirty_bif_count(resources_key: usize) -> usize {
    lookup_registered_vm(resources_key).map_or(0, |vm| vm.in_flight_count.load(Ordering::Relaxed))
}

/// Hard bound on queued, not-yet-started jobs per typed dirty worker pool.
///
/// Bounds retained detached-argument closures when callers queue faster than
/// workers drain or exit while parked.
const MAX_DIRTY_POOL_PENDING: usize = 1_024;

/// How many dirty I/O jobs run at once.
#[doc(hidden)]
pub const DIRTY_IO_WORKERS: usize = 16;

type DirtyJob = Box<dyn FnOnce() + Send + 'static>;

/// A job waiting for a worker.
struct QueuedJob {
    run: DirtyJob,
    /// For a job that its submitter can [cancel](DirtyHostJob::cancel).
    host_job: Option<DirtyHostJob>,
}

#[derive(Default)]
struct DirtyPoolQueue {
    jobs: VecDeque<QueuedJob>,
    shutdown: bool,
    /// Workers blocked on `ready`; a submit wakes one only when one sleeps.
    sleeping: usize,
    /// Total worker threads currently alive (spawned on demand and not yet exited).
    live_workers: usize,
    /// Monotonic suffix for worker thread names (`{prefix}-{idx}`).
    next_worker_id: usize,
    #[cfg(test)]
    handles: Vec<std::thread::JoinHandle<()>>,
}

struct DirtyPoolState {
    prefix: &'static str,
    queue: Mutex<DirtyPoolQueue>,
    ready: Condvar,
    /// Jobs queued, readable without the lock by a worker that spins.
    queued: AtomicUsize,
    /// Workers currently executing a job.
    busy: AtomicUsize,
    /// How long a worker polls for the next job after one before it sleeps.
    spin: core::time::Duration,
    /// How long an excess idle worker (above 1) waits before exiting.
    idle_timeout: core::time::Duration,
    max_workers: usize,
    max_pending: usize,
}

/// How long a worker that just finished a job polls for the next one before
/// it sleeps, so a caller that submits jobs one after another usually finds
/// it awake.
const DIRTY_WORKER_SPIN: core::time::Duration = core::time::Duration::from_micros(50);

/// How long an idle worker beyond the first warm worker waits before exiting
/// so bursty concurrency reclaims thread stacks and allocator arenas.
const DIRTY_WORKER_IDLE_TIMEOUT: core::time::Duration = core::time::Duration::from_secs(30);

/// What the current thread is to the dirty pools.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DirtyWorker {
    No,
    Clean,
    /// A worker stuck in another network namespace. It exits after its job.
    Tainted,
}

thread_local! {
    static DIRTY_WORKER: Cell<DirtyWorker> = const { Cell::new(DirtyWorker::No) };
}

/// The thread that replaces [tainted](mark_current_dirty_worker_tainted)
/// workers. It never changes namespace, and so neither do the workers it starts.
static DIRTY_SPAWNER: Mutex<Option<mpsc::Sender<Arc<DirtyPoolState>>>> = Mutex::new(None);

/// Asks whether the current thread may move to another network namespace for a
/// moment. Only a dirty worker may: one that cannot move back is replaced.
///
/// # Errors
/// The thread that replaces workers could not start.
#[doc(hidden)]
pub fn dirty_worker_may_switch_namespace() -> std::io::Result<bool> {
    if DIRTY_WORKER.get() == DirtyWorker::No {
        return Ok(false);
    }
    let mut spawner = DIRTY_SPAWNER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if spawner.is_none() {
        if DIRTY_WORKER.get() == DirtyWorker::Tainted {
            return Err(std::io::ErrorKind::ResourceBusy.into());
        }
        let (requests, pools) = mpsc::channel::<Arc<DirtyPoolState>>();
        std::thread::Builder::new()
            .name("dirty-pool-spawner".to_owned())
            .spawn(move || pools.iter().for_each(|pool| pool.replace_workers()))?;
        *spawner = Some(requests);
    }
    Ok(true)
}

/// Records that the current dirty worker could not leave the network namespace
/// it moved to. It runs no further job.
#[doc(hidden)]
pub fn mark_current_dirty_worker_tainted() {
    if DIRTY_WORKER.get() == DirtyWorker::Clean {
        DIRTY_WORKER.set(DirtyWorker::Tainted);
    }
}

fn take_current_dirty_worker_tainted() -> bool {
    DIRTY_WORKER.replace(DirtyWorker::Clean) == DirtyWorker::Tainted
}

/// Has the spawner start the workers that `pool`'s queue lacks.
fn request_clean_worker(pool: &Arc<DirtyPoolState>) {
    let spawner = DIRTY_SPAWNER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(requests) = spawner.as_ref() {
        let _ = requests.send(Arc::clone(pool));
    }
}

impl DirtyPoolState {
    /// Starts a worker, which inherits the current thread's network namespace.
    fn spawn_worker(pool: &Arc<Self>, q: &mut DirtyPoolQueue) -> bool {
        let idx = q.next_worker_id;
        let st = Arc::clone(pool);
        let Ok(handle) = std::thread::Builder::new()
            .name(format!("{}-{idx}", pool.prefix))
            .spawn(move || Self::run_worker(&st))
        else {
            return false;
        };
        q.next_worker_id = idx.wrapping_add(1);
        q.live_workers += 1;
        #[cfg(test)]
        q.handles.push(handle);
        #[cfg(not(test))]
        drop(handle);
        true
    }

    fn run_worker(pool: &Arc<Self>) {
        DIRTY_WORKER.set(DirtyWorker::Clean);
        let mut spin = false;
        while let Some(job) = pool.next_job(spin) {
            catch_and_discard(job);
            pool.busy.fetch_sub(1, Ordering::Release);
            if take_current_dirty_worker_tainted() {
                let mut q = pool
                    .queue
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q.live_workers = q.live_workers.saturating_sub(1);
                let waiting = !q.shutdown && !q.jobs.is_empty();
                drop(q);
                if waiting {
                    request_clean_worker(pool);
                }
                return;
            }
            spin = true;
        }
    }

    /// Runs on the spawner: starts workers until the queue has enough.
    fn replace_workers(self: Arc<Self>) {
        const RETRY: core::time::Duration = core::time::Duration::from_millis(10);
        loop {
            let mut q = self
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let needed = self
                .busy
                .load(Ordering::Acquire)
                .saturating_add(q.jobs.len())
                .min(self.max_workers);
            if q.shutdown || q.jobs.is_empty() || q.live_workers >= needed {
                return;
            }
            if !Self::spawn_worker(&self, &mut q) {
                if q.live_workers > 0 {
                    return;
                }
                // Nobody else would run these jobs.
                drop(q);
                std::thread::sleep(RETRY);
            }
        }
    }

    /// Takes the next job, polling for up to `spin` after a job and sleeping
    /// after that; `None` once the pool shuts down or an excess idle worker retires.
    fn next_job(&self, spin: bool) -> Option<DirtyJob> {
        if spin {
            let until = std::time::Instant::now() + self.spin;
            while self.queued.load(Ordering::Acquire) == 0 && std::time::Instant::now() < until {
                core::hint::spin_loop();
            }
        }
        let mut q = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if q.shutdown {
                q.live_workers = q.live_workers.saturating_sub(1);
                return None;
            }
            if let Some(job) = q.jobs.pop_front() {
                self.queued.fetch_sub(1, Ordering::Release);
                self.busy.fetch_add(1, Ordering::AcqRel);
                return Some(job.run);
            }
            if q.live_workers > 1 {
                q.sleeping += 1;
                let (guard, timeout) = self
                    .ready
                    .wait_timeout(q, self.idle_timeout)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q = guard;
                q.sleeping -= 1;
                if timeout.timed_out() && q.jobs.is_empty() && q.live_workers > 1 && !q.shutdown {
                    q.live_workers = q.live_workers.saturating_sub(1);
                    return None;
                }
            } else {
                q.sleeping += 1;
                q = self
                    .ready
                    .wait(q)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                q.sleeping -= 1;
            }
        }
    }
}

struct DirtyPool {
    state: Arc<DirtyPoolState>,
}

#[cfg(test)]
impl Drop for DirtyPool {
    fn drop(&mut self) {
        let handles = {
            let mut q = self
                .state
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.shutdown = true;
            q.jobs.clear();
            self.state.queued.store(0, Ordering::Release);
            std::mem::take(&mut q.handles)
        };
        self.state.ready.notify_all();
        for handle in handles {
            let _ = handle.join();
        }
    }
}

impl DirtyPool {
    /// Creates an on-demand worker pool with `0` OS threads spawned at construction.
    fn new(
        prefix: &'static str,
        max_workers: usize,
        max_pending: usize,
        spin: core::time::Duration,
    ) -> Self {
        Self::new_with_idle_timeout(
            prefix,
            max_workers,
            max_pending,
            spin,
            DIRTY_WORKER_IDLE_TIMEOUT,
        )
    }

    fn new_with_idle_timeout(
        prefix: &'static str,
        max_workers: usize,
        max_pending: usize,
        spin: core::time::Duration,
        idle_timeout: core::time::Duration,
    ) -> Self {
        let state = Arc::new(DirtyPoolState {
            prefix,
            queue: Mutex::new(DirtyPoolQueue::default()),
            ready: Condvar::new(),
            queued: AtomicUsize::new(0),
            busy: AtomicUsize::new(0),
            spin,
            idle_timeout,
            max_workers: max_workers.max(1),
            max_pending,
        });
        Self { state }
    }

    #[cfg(test)]
    fn live_worker_count(&self) -> usize {
        self.state
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .live_workers
    }

    fn try_submit(&self, job: DirtyJob) -> Result<(), DirtyJob> {
        self.try_submit_queued(QueuedJob {
            run: job,
            host_job: None,
        })
    }

    /// Takes `job` back from the queue, if no worker has taken it, and drops it
    /// without the queue's lock.
    fn remove_queued(&self, job: &DirtyHostJob) {
        let removed = {
            let mut q = self
                .state
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let at = q.jobs.iter().position(|queued| {
                let host_job = queued.host_job.as_ref();
                host_job.is_some_and(|other| Arc::ptr_eq(&other.0, &job.0))
            });
            let removed = at.and_then(|at| q.jobs.remove(at));
            if removed.is_some() {
                self.state.queued.fetch_sub(1, Ordering::Release);
            }
            removed
        };
        if let Some(removed) = removed {
            catch_and_discard(move || drop(removed));
        }
    }

    fn try_submit_queued(&self, job: QueuedJob) -> Result<(), DirtyJob> {
        let mut q = self
            .state
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A job cancelled before it got here is not in the queue to be removed.
        let cancelled = job
            .host_job
            .as_ref()
            .is_some_and(|host_job| host_job.0.load(Ordering::Acquire));
        if q.shutdown || cancelled || q.jobs.len() >= self.state.max_pending {
            drop(q);
            return Err(job.run);
        }
        q.jobs.push_back(job);
        self.state.queued.fetch_add(1, Ordering::Release);
        let needed = self
            .state
            .busy
            .load(Ordering::Acquire)
            .saturating_add(q.jobs.len());
        if q.live_workers < self.state.max_workers && needed > q.live_workers {
            if DIRTY_WORKER.get() == DirtyWorker::Tainted {
                // A thread it started would inherit its network namespace.
                drop(q);
                request_clean_worker(&self.state);
                return Ok(());
            }
            if DirtyPoolState::spawn_worker(&self.state, &mut q) {
                return Ok(());
            }
            if q.live_workers == 0 {
                let job = q.jobs.pop_back().expect("just pushed job");
                self.state.queued.fetch_sub(1, Ordering::Release);
                drop(q);
                return Err(job.run);
            }
            // Existing live workers will still drain the queue.
        }
        // A polling worker may take the job, but it can take only one, and
        // a job it is busy with can wait on the host for any time.
        let wake = q.sleeping > 0;
        drop(q);
        if wake {
            self.state.ready.notify_one();
        }
        Ok(())
    }
}

static TYPED_DIRTY_CPU: OnceLock<DirtyPool> = OnceLock::new();
static TYPED_DIRTY_IO: OnceLock<DirtyPool> = OnceLock::new();

fn pool_for(schedule: TypedDirtySchedule) -> &'static DirtyPool {
    match schedule {
        TypedDirtySchedule::Cpu => TYPED_DIRTY_CPU.get_or_init(|| {
            let n = std::thread::available_parallelism()
                .map(core::num::NonZeroUsize::get)
                .unwrap_or(4)
                .clamp(1, 64);
            DirtyPool::new(
                "dream-typed-dirty-cpu",
                n,
                MAX_DIRTY_POOL_PENDING,
                DIRTY_WORKER_SPIN,
            )
        }),
        TypedDirtySchedule::Io => TYPED_DIRTY_IO.get_or_init(|| {
            DirtyPool::new(
                "dream-typed-dirty-io",
                DIRTY_IO_WORKERS,
                MAX_DIRTY_POOL_PENDING,
                DIRTY_WORKER_SPIN,
            )
        }),
    }
}

/// Module of the NIF stub that parks `#[bif(schedule = "dirty_...")]` callers on
/// `DIRTY_NIF_WAIT_TRAP` without blocking BEAM scheduler threads; the host runtime loads it
/// as a compiled `.beam`, so it answers `module_info/0,1` like any other loaded module.
#[doc(hidden)]
pub const DIRTY_TYPED_PARK_MOD: &str = "__dreamvm_dirty_typed_park";

/// Function of the park NIF stub (`arity = 3`: `(callsite_id, job_id, args_tuple)`).
#[doc(hidden)]
pub const DIRTY_TYPED_PARK_FUN: &str = "await_slot";

/// Stateless worker entry registered once per `#[bif(schedule = "dirty_...")]` callsite.
#[doc(hidden)]
pub type TypedDirtyWorkerFn =
    fn(&[DetachedTermSlab], &Arc<AtomTable>, &Arc<SharedColdResourceTable>) -> DirtyTypedOutcome;

#[derive(Clone, Copy)]
struct DirtyCallsiteEntry {
    schedule: TypedDirtySchedule,
    expected_arity: usize,
    worker: TypedDirtyWorkerFn,
}

static DIRTY_CALLSITES: LazyLock<RwLock<Vec<DirtyCallsiteEntry>>> =
    LazyLock::new(|| RwLock::new(Vec::new()));

/// Register a `#[bif(schedule = "dirty_...")]` callsite once and return its 1-based ID.
#[doc(hidden)]
pub fn register_dirty_callsite(
    schedule: TypedDirtySchedule,
    expected_arity: usize,
    worker: TypedDirtyWorkerFn,
) -> u64 {
    let mut table = DIRTY_CALLSITES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    table.push(DirtyCallsiteEntry {
        schedule,
        expected_arity,
        worker,
    });
    table.len() as u64
}

fn lookup_dirty_callsite(callsite_id: u64) -> Option<DirtyCallsiteEntry> {
    let idx = usize::try_from(callsite_id.checked_sub(1)?).ok()?;
    DIRTY_CALLSITES
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(idx)
        .copied()
}

fn next_dirty_job_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Private `nif_start` continuation (`__dreamvm_dirty_typed_park:await_slot/3`) that parks
/// the caller on `AwaitDirty` while its dirty job runs and finishes/materializes the outcome
/// when `SignalEnvelope::DirtyNifDone` wakes the actor (or immediately on first entry if the
/// job already finished during the trap dispatch).
fn dirty_typed_park_await_slot<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
) -> BifRet<'call> {
    dirty_typed_park_await_slot_with_pool(env, args, pool_for)
}

fn dirty_typed_park_await_slot_with_pool<'ctx, 'call, 'vm, 'p>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    select_pool: impl FnOnce(TypedDirtySchedule) -> &'p DirtyPool,
) -> BifRet<'call> {
    if !env.can_park() {
        return dreamvm_core_bif::yielding::decline_call();
    }
    if args.len() != 3 {
        return BifRet::err(BifErr::BadArity);
    }
    let (Some(cid_i64), Some(jid_i64)) = (
        args[0].raw(BIF_RAW).as_small(),
        args[1].raw(BIF_RAW).as_small(),
    ) else {
        return BifRet::err(BifErr::BadArg);
    };
    let (Ok(callsite_id), Ok(job_id)) = (u64::try_from(cid_i64), u64::try_from(jid_i64)) else {
        return BifRet::err(BifErr::BadArg);
    };
    // Callsite 0 marks a native job started by `run_dirty_job`.
    let entry = match callsite_id {
        NATIVE_JOB_CALLSITE => None,
        id => match lookup_dirty_callsite(id) {
            Some(entry) => Some(entry),
            None => return BifRet::err(BifErr::BadArg),
        },
    };
    let Some(actor_slot) = resolve_actor_dirty_slot(env) else {
        return BifRet::err(BifErr::BadArg);
    };

    // Fast path: if the job is still running, park immediately with 0 mutex locks.
    if actor_slot.status.load(Ordering::Acquire) == SLOT_RUNNING
        && actor_slot.active_job_id.load(Ordering::Acquire) == job_id
    {
        return await_dirty_bif_ret();
    }

    let taken = {
        let mut st = actor_slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if st.retired {
            return BifRet::err(BifErr::BadArg);
        }
        if st.job_id == job_id {
            match st.slot.as_ref() {
                Some(DirtyCallSlot::Running) => return await_dirty_bif_ret(),
                Some(DirtyCallSlot::Finished(_) | DirtyCallSlot::FinishedNative(_)) => {
                    let out = st.slot.take();
                    st.quota = None;
                    st.job_id = 0;
                    actor_slot.active_job_id.store(0, Ordering::Release);
                    actor_slot.status.store(SLOT_EMPTY, Ordering::Release);
                    actor_slot
                        .vm
                        .in_flight_count
                        .fetch_sub(1, Ordering::Relaxed);
                    out
                }
                None => None,
            }
        } else if st.slot.is_none() && entry.is_some() {
            // Direct `await_slot` entry for a typed dirty callsite (unit tests or
            // legacy trap callers): arm the slot here and submit below.
            st.job_id = job_id;
            st.slot = Some(DirtyCallSlot::Running);
            st.quota = dreamvm_core_heap::quota::with_current_isolate_quota(Arc::clone);
            actor_slot
                .vm
                .in_flight_count
                .fetch_add(1, Ordering::Relaxed);
            actor_slot.active_job_id.store(job_id, Ordering::Release);
            actor_slot.status.store(SLOT_RUNNING, Ordering::Release);
            None
        } else {
            return BifRet::err(BifErr::BadArg);
        }
    };

    let (schedule, work): (TypedDirtySchedule, DirtySlotWork) = match (taken, entry) {
        (Some(DirtyCallSlot::Finished(out)), _) => {
            return materialize_dirty_outcome(
                out,
                &actor_slot.vm.atoms,
                &actor_slot.vm.resources,
                env,
            );
        }
        (Some(DirtyCallSlot::FinishedNative(done)), _) => {
            return with_park_args(env, args[2].raw(BIF_RAW), None, |env, call_args| {
                done.finish(env, call_args)
            })
            .unwrap_or_else(|| BifRet::err(BifErr::BadArg));
        }
        (None, Some(entry)) => {
            let Some(slabs_res) = with_park_args(
                env,
                args[2].raw(BIF_RAW),
                Some(entry.expected_arity),
                |env, elem_words| {
                    let mut slabs = Vec::with_capacity(entry.expected_arity);
                    for val in elem_words {
                        match DetachedTermSlab::from_heap(&env.ctx.heap, val.raw(BIF_RAW)) {
                            Ok(s) => slabs.push(s),
                            Err(_) => return Err(BifErr::SystemLimit),
                        }
                    }
                    Ok(slabs)
                },
            ) else {
                actor_slot.clear_if_matching(job_id);
                return BifRet::err(BifErr::BadArg);
            };
            let slabs = match slabs_res {
                Ok(slabs) => slabs,
                Err(err) => {
                    actor_slot.clear_if_matching(job_id);
                    return BifRet::err(err);
                }
            };
            let worker = entry.worker;
            let vm_bg = Arc::clone(&actor_slot.vm);
            (
                entry.schedule,
                Box::new(move || {
                    let outcome =
                        run_dirty_worker_contained(worker, &slabs, &vm_bg.atoms, &vm_bg.resources);
                    catch_and_discard(move || drop(slabs));
                    DirtyCallSlot::Finished(outcome)
                }),
            )
        }
        // A running slot parks above. A native job's slot is gone only if its
        // caller's slot was retired, which does not happen while it runs.
        (None, None) | (Some(DirtyCallSlot::Running), _) => return BifRet::err(BifErr::BadArg),
    };

    let quota = dreamvm_core_heap::quota::with_current_isolate_quota(Arc::clone);
    if let Err(refused) = submit_slot_work(
        select_pool(schedule),
        &actor_slot,
        job_id,
        quota.clone(),
        work,
    ) {
        let _ = actor_slot.clear_if_matching(job_id);
        let _caught = CaughtDispatch::new();
        drop_in_quota_scope(refused, quota.as_ref());
        return BifRet::err(BifErr::SystemLimit);
    }
    await_dirty_bif_ret()
}

/// The callsite identity that marks a native job in the park arguments.
const NATIVE_JOB_CALLSITE: u64 = 0;

/// Work that produces a job slot's finished state on a dirty worker.
type DirtySlotWork = Box<dyn FnOnce() -> DirtyCallSlot + Send>;

fn alloc_args_tuple<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, args: &[BifVal<'call>]) -> RawWord {
    if args.len() <= 6 {
        let mut stack_buf = [RawWord::NIL; 6];
        for (dst, src) in stack_buf.iter_mut().zip(args.iter()) {
            *dst = src.raw(BIF_RAW);
        }
        alloc_tuple_in_heap(&mut env.ctx.heap, &stack_buf[..args.len()])
    } else {
        let raw_args: Vec<RawWord> = args.iter().map(|v| v.raw(BIF_RAW)).collect();
        alloc_tuple_in_heap(&mut env.ctx.heap, &raw_args)
    }
}

/// Invokes `f` with the elements of the park's argument tuple (stack-allocated
/// when `len <= 6`, avoiding a heap `Vec` on every dirty completion).
fn with_park_args<'ctx, 'call, 'vm, R>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    tuple: RawWord,
    arity: Option<usize>,
    f: impl FnOnce(&mut CoreBifEnv<'ctx, 'call, 'vm>, &[BifVal<'call>]) -> R,
) -> Option<R> {
    if tuple == RawWord::EMPTY_TUPLE {
        return arity.is_none_or(|a| a == 0).then(|| f(env, &[]));
    }
    if arity == Some(0) {
        return Some(f(env, &[]));
    }
    let tail = env.ctx.heap.object_tail(tuple, TAG_TUPLE)?;
    let &hdr = tail.first()?;
    if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
        return None;
    }
    let len = RawWord::header_payload(hdr.0);
    if arity.is_some_and(|arity| arity != len) {
        return None;
    }
    let elems = tail.get(1..1 + len)?;
    if len <= 6 {
        let mut stack_buf = [BifVal::nil(); 6];
        for (dst, &raw) in stack_buf.iter_mut().zip(elems.iter()) {
            *dst = BifVal::from_raw_unchecked_call(BIF_RAW, raw);
        }
        Some(f(env, &stack_buf[..len]))
    } else {
        let heap_buf: Vec<BifVal<'call>> = elems
            .iter()
            .map(|&raw| BifVal::from_raw_unchecked_call(BIF_RAW, raw))
            .collect();
        Some(f(env, &heap_buf))
    }
}

/// Submits `work` for `actor_slot` (`job_id`). The worker skips work whose
/// caller has exited (`0` mutex locks on pre-check), stores the finished slot
/// under the actor's private slot mutex, and wakes the caller; a result nobody
/// can take is dropped on the worker inside a panic boundary.
fn submit_slot_work(
    pool: &DirtyPool,
    actor_slot: &Arc<ActorDirtySlot>,
    job_id: u64,
    quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    work: DirtySlotWork,
) -> Result<(), DirtyJob> {
    let slot_bg = Arc::clone(actor_slot);
    let running = RunningJob::start(&actor_slot.vm.running);
    pool.try_submit(Box::new(move || {
        // Retired last, once the caller has been woken or the result dropped.
        let _running = running;
        let _caught = CaughtDispatch::new();
        dreamvm_core_heap::quota::with_isolate_quota(quota.as_ref(), move || {
            if slot_bg.active_job_id.load(Ordering::Acquire) != job_id {
                catch_and_discard(move || drop(work));
                let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
                    &slot_bg.vm.resources,
                );
                return;
            }
            let finished = work();
            let unclaimed = {
                let mut st = slot_bg
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !st.retired
                    && st.job_id == job_id
                    && matches!(st.slot, Some(DirtyCallSlot::Running))
                {
                    st.slot = Some(finished);
                    slot_bg.status.store(SLOT_FINISHED, Ordering::Release);
                    None
                } else {
                    Some(finished)
                }
            };
            if let Some(dropped_out) = unclaimed {
                // The caller already left; retiring the orphaned result must
                // survive a panicking resource `Drop`.
                catch_and_discard(move || drop(dropped_out));
                let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
                    &slot_bg.vm.resources,
                );
                return;
            }
            if slot_bg.active_job_id.load(Ordering::Acquire) == job_id
                && !(slot_bg.vm.wake)(slot_bg.pid)
                && let Some((orphan_slot, _)) = slot_bg.clear_if_matching(job_id)
            {
                catch_and_discard(move || drop(orphan_slot));
                let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
                    &slot_bg.vm.resources,
                );
            }
        });
    }))
}

/// One job counted in [`RegisteredDirtyVm::running`] until it drops.
struct RunningJob(Arc<AtomicUsize>);

impl RunningJob {
    fn start(running: &Arc<AtomicUsize>) -> Self {
        running.fetch_add(1, Ordering::Relaxed);
        Self(Arc::clone(running))
    }
}

impl Drop for RunningJob {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// The dirty I/O queue did not take a job ([`try_submit_dirty_io_host_job`]).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirtyHostJobRefused;

/// One job of [`try_submit_dirty_io_host_job`], for its submitter to cancel.
/// The flag is set once the job has started or is cancelled.
#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct DirtyHostJob(Arc<AtomicBool>);

impl DirtyHostJob {
    /// Whether the caller is the first to start or cancel the job.
    fn claim(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }

    /// Keeps the job from starting, unless it has. This only sets the flag, so
    /// it may run under any lock; [`Self::cancel`] then drops a queued job.
    pub fn revoke(&self) {
        self.claim();
    }

    /// Drops the job without running it and frees its place in the queue,
    /// unless it has started. Dropping it runs what the job does when dropped.
    pub fn cancel(&self) {
        self.revoke();
        pool_for(TypedDirtySchedule::Io).remove_queued(self);
    }
}

/// Queues `job`, a blocking host call for a port of the VM whose
/// [`SharedColdResourceTable::table_id`] is `resources_key`, on the dirty I/O
/// pool. It tells its caller the outcome itself. It may be dropped without
/// running, so what it owns must tell the caller about that too. `host_job`
/// names this job alone, and can cancel it from before this call on.
///
/// # Errors
/// [`DirtyHostJobRefused`] if the VM does not schedule in real time
/// ([`has_registered_vm`]), the queue is full or `host_job` is cancelled. `job`
/// is dropped by then.
#[doc(hidden)]
pub fn try_submit_dirty_io_host_job(
    resources_key: usize,
    host_job: &DirtyHostJob,
    job: impl FnOnce() + Send + 'static,
) -> Result<(), DirtyHostJobRefused> {
    let Some(vm) = lookup_registered_vm(resources_key) else {
        catch_and_discard(move || drop(job));
        return Err(DirtyHostJobRefused);
    };
    let running = RunningJob::start(&vm.running);
    let started = host_job.clone();
    let run: DirtyJob = Box::new(move || {
        let _running = running;
        let _caught = CaughtDispatch::new();
        catch_and_discard(move || {
            if started.claim() {
                job();
            }
        });
    });
    pool_for(TypedDirtySchedule::Io)
        .try_submit_queued(QueuedJob {
            run,
            host_job: Some(host_job.clone()),
        })
        .map_err(|refused| {
            catch_and_discard(move || drop(refused));
            DirtyHostJobRefused
        })
}

/// Runs `job`, a blocking host call that holds no VM state, on the `schedule`
/// worker pool without holding the caller's scheduler, then `finish`es its
/// output on the caller's own scheduler, where it can read the process heap,
/// arm selects, update counters, and build the reply.
///
/// The caller submits the job immediately before trapping to `await_slot/3`,
/// so fast jobs that finish during the trap dispatch complete on first entry
/// without parking, and slower jobs park until `DirtyNifDone` wakes the caller
/// (2 turns instead of 3). A caller that exits meanwhile drops the job or its
/// output, so what the job owns (such as duplicated descriptors) is released.
///
/// Only a VM that schedules in real time registers the waker a parked caller
/// needs. Without one the job runs inline: in a bare native-function
/// environment, and in a VM that steps a deterministic simulation (a seeded
/// cluster, as `dreamvm test --sim` runs, or a VM whose clock is not yet real
/// time), whose schedule a job finishing on wall-clock time would make
/// nondeterministic. A full worker queue raises `system_limit`, and a
/// panicking job raises `error:rust_panic` in the caller.
///
/// When called from an unsynchronized JIT fast-BIF probe (`!env.can_park()`)
/// on a real-time VM, this declines cleanly (`BifColdOutcome::NotHandled`) so
/// the runtime falls back to synchronized dispatch without starting a job.
#[doc(hidden)]
pub fn run_dirty_job<'ctx, 'call, 'vm, T: Send + 'static>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    schedule: TypedDirtySchedule,
    job: impl FnOnce() -> T + Send + 'static,
    finish: DirtyJobFinish<T>,
) -> BifRet<'call> {
    if !env.can_park() {
        if env.meta.self_pid.as_pid().is_some()
            && (env.ctx.dirty_slot.is_some() || has_registered_vm(env.meta.resources.table_id()))
        {
            return dreamvm_core_bif::yielding::decline_call();
        }
        let output = job();
        return finish(env, args, output);
    }
    let actor_slot = if env.meta.self_pid.as_pid().is_some() {
        resolve_actor_dirty_slot(env)
    } else {
        None
    };
    let Some(actor_slot) = actor_slot else {
        let output = job();
        return finish(env, args, output);
    };
    let job_id = next_dirty_job_id();
    let Some(job_word) = i64::try_from(job_id).ok().and_then(RawWord::try_from_i64) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let quota = dreamvm_core_heap::quota::with_current_isolate_quota(Arc::clone);
    if !actor_slot.arm_running(job_id, quota.clone()) {
        return BifRet::err(BifErr::BadArg);
    }
    let work: DirtySlotWork = Box::new(move || {
        let done = catch_unwind(AssertUnwindSafe(move || -> Box<dyn FinishDirtyJob> {
            Box::new(JobOutput {
                output: job(),
                finish,
            })
        }))
        .unwrap_or_else(|payload| {
            dispose_panic_payload(payload);
            Box::new(PanickedJob)
        });
        DirtyCallSlot::FinishedNative(done)
    });
    if let Err(refused) =
        submit_slot_work(pool_for(schedule), &actor_slot, job_id, quota.clone(), work)
    {
        let _ = actor_slot.clear_if_matching(job_id);
        let _caught = CaughtDispatch::new();
        drop_in_quota_scope(refused, quota.as_ref());
        return BifRet::err(BifErr::SystemLimit);
    }
    let args_tuple = alloc_args_tuple(env, args);
    trap_to(
        DIRTY_TYPED_PARK_MOD,
        DIRTY_TYPED_PARK_FUN,
        &[RawWord::small(0), job_word, args_tuple],
    )
}

::inventory::submit! {
    dreamvm_core_bif::CoreBifParksCaller {
        module: DIRTY_TYPED_PARK_MOD,
        function: DIRTY_TYPED_PARK_FUN,
        arity: 3,
    }
}

::inventory::submit! {
    CoreBifRegistration {
        module: DIRTY_TYPED_PARK_MOD,
        function: DIRTY_TYPED_PARK_FUN,
        arity: 3,
        base_cost: 1,
        capability: None,
        is_public: false,
        wants_process: true,
        func: dirty_typed_park_await_slot,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
        reentrant: None,
    }
}

/// Execute `callsite_id` on the `dirty_cpu` or `dirty_io` worker pool via `SPACE_DETACHED`
/// slabs, trapping into [`DIRTY_TYPED_PARK_MOD`] (`AwaitDirty`) when a VM waker is attached
/// and running to completion on the dirty pool when invoked standalone (`dreamvm::CoreVm`).
#[doc(hidden)]
pub fn run_typed_dirty_bif<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    callsite_id: u64,
) -> BifRet<'call> {
    let Some(entry) = lookup_dirty_callsite(callsite_id) else {
        return BifRet::err(BifErr::BadArg);
    };
    if args.len() != entry.expected_arity {
        return BifRet::err(BifErr::BadArity);
    }

    if !env.can_park()
        && env.meta.self_pid.as_pid().is_some()
        && (env.ctx.dirty_slot.is_some() || has_registered_vm(env.meta.resources.table_id()))
    {
        return dreamvm_core_bif::yielding::decline_call();
    }

    let actor_slot = if env.meta.self_pid.as_pid().is_some() {
        resolve_actor_dirty_slot(env)
    } else {
        None
    };

    if let Some(actor_slot) = actor_slot {
        let job_id = next_dirty_job_id();
        let (Some(callsite_word), Some(job_word)) = (
            i64::try_from(callsite_id)
                .ok()
                .and_then(RawWord::try_from_i64),
            i64::try_from(job_id).ok().and_then(RawWord::try_from_i64),
        ) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        let mut slabs = Vec::with_capacity(entry.expected_arity);
        for val in args {
            match DetachedTermSlab::from_heap(&env.ctx.heap, val.raw(BIF_RAW)) {
                Ok(s) => slabs.push(s),
                Err(_) => return BifRet::err(BifErr::SystemLimit),
            }
        }
        let quota = dreamvm_core_heap::quota::with_current_isolate_quota(Arc::clone);
        if !actor_slot.arm_running(job_id, quota.clone()) {
            return BifRet::err(BifErr::BadArg);
        }
        let worker = entry.worker;
        let vm_bg = Arc::clone(&actor_slot.vm);
        let work: DirtySlotWork = Box::new(move || {
            let outcome =
                run_dirty_worker_contained(worker, &slabs, &vm_bg.atoms, &vm_bg.resources);
            catch_and_discard(move || drop(slabs));
            DirtyCallSlot::Finished(outcome)
        });
        if let Err(refused) = submit_slot_work(
            pool_for(entry.schedule),
            &actor_slot,
            job_id,
            quota.clone(),
            work,
        ) {
            let _ = actor_slot.clear_if_matching(job_id);
            let _caught = CaughtDispatch::new();
            drop_in_quota_scope(refused, quota.as_ref());
            return BifRet::err(BifErr::SystemLimit);
        }
        return trap_to(
            DIRTY_TYPED_PARK_MOD,
            DIRTY_TYPED_PARK_FUN,
            &[callsite_word, job_word, RawWord::NIL],
        );
    }

    run_typed_dirty_bif_standalone_on(env, args, entry, pool_for(entry.schedule))
}

fn run_typed_dirty_bif_standalone_on<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    entry: DirtyCallsiteEntry,
    pool: &DirtyPool,
) -> BifRet<'call> {
    // Standalone / stepped-simulation (`dreamvm::CoreVm` / `SimCluster`) fallback:
    // detach args into `SPACE_DETACHED`, preserve `FrozenAtomBase` + dynamic delta atoms
    // + `NodeIdentityTable` + `SharedColdResourceTable`, run on the dirty pool thread,
    // and remap any newly interned atoms or node slots back onto `env` on completion.
    let mut slabs = Vec::with_capacity(args.len());
    for a in args {
        let Ok(s) = DetachedTermSlab::from_heap(&env.ctx.heap, a.raw(BIF_RAW)) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        slabs.push(s);
    }
    let atoms_arc = copy_atom_table_for_standalone(env.meta.atoms);
    let res_arc = Arc::new(env.meta.resources.clone());
    let atoms_bg = Arc::clone(&atoms_arc);
    let res_bg = Arc::clone(&res_arc);
    let worker = entry.worker;
    let quota = dreamvm_core_heap::quota::with_current_isolate_quota(Arc::clone);
    let quota_bg = quota.clone();
    let pair = Arc::new((Mutex::new(None::<DirtyWorkerResult>), Condvar::new()));
    let pair_bg = Arc::clone(&pair);
    if let Err(refused_job) = pool.try_submit(Box::new(move || {
        let _caught = CaughtDispatch::new();
        dreamvm_core_heap::quota::with_isolate_quota(quota_bg.as_ref(), move || {
            let outcome = run_dirty_worker_contained(worker, &slabs, &atoms_bg, &res_bg);
            *pair_bg
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
            pair_bg.1.notify_one();
            catch_and_discard(move || drop(slabs));
        });
    })) {
        let _caught = CaughtDispatch::new();
        drop_in_quota_scope(refused_job, quota.as_ref());
        return BifRet::err(BifErr::SystemLimit);
    }

    let mut guard = pair
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let outcome = loop {
        if let Some(out) = guard.take() {
            break out;
        }
        guard = pair
            .1
            .wait(guard)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
    };
    drop(guard);
    materialize_dirty_outcome(outcome, &atoms_arc, &res_arc, env)
}

fn copy_atom_table_for_standalone(src: &AtomTable) -> Arc<AtomTable> {
    let dst = AtomTable::with_frozen_base(Arc::clone(src.frozen_base()));
    for (expected_id, name) in src.delta_atoms() {
        let got_id = dst.intern(&name);
        debug_assert_eq!(got_id, expected_id);
    }
    if let Some(src_nodes) = src.node_table() {
        let dst_nodes = Arc::new(NodeIdentityTable::new());
        if let Some((local_name, creation)) = src_nodes.local() {
            dst_nodes.set_local(&local_name, creation);
        }
        let mut slot_idx = 0_u32;
        while let Some((peer_name, creation)) = src_nodes.resolve(NodeSlot(slot_idx)) {
            let minted = dst_nodes.intern(&peer_name, creation);
            debug_assert_eq!(minted.0, slot_idx);
            slot_idx += 1;
        }
        dst.attach_node_table(dst_nodes);
    }
    Arc::new(dst)
}

fn materialize_dirty_outcome<'call>(
    outcome: DirtyWorkerResult,
    src_atoms: &AtomTable,
    src_resources: &SharedColdResourceTable,
    env: &mut CoreBifEnv<'_, 'call, '_>,
) -> BifRet<'call> {
    match outcome {
        DirtyWorkerResult::Outcome(DirtyTypedOutcome::Value(slab)) => {
            let local_info = env
                .meta
                .atoms
                .node_table()
                .and_then(NodeIdentityTable::local);
            let mut sink =
                BifCtxSink::new(env.ctx, env.meta.atoms).with_shared_cold_table(env.meta.resources);
            if let Some(nodes) = env.meta.atoms.node_table() {
                sink = sink.with_node_table(nodes);
            }
            if let Some((ref local_name, creation)) = local_info {
                sink = sink.with_local_node(local_name.as_str(), creation);
            }
            match write_foreign_slab_to_sink(&slab, src_atoms, src_resources, &mut sink) {
                Ok(raw) => BifRet::ok(BifVal::from_raw_unchecked_call(BIF_RAW, raw)),
                Err(err) => BifRet::err(err.into_bif_err()),
            }
        }
        DirtyWorkerResult::Outcome(DirtyTypedOutcome::Err(err)) => BifRet::err(err),
        DirtyWorkerResult::Panic => raise_rust_panic(env),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_core_bif::RegionOwnerBifExt;
    use dreamvm_core_bif::registry::{CoreBifEnv, fallback_ets_registry};
    use dreamvm_core_bif::yielding::{BifColdOutcome, take_pending_cold_outcome};
    use dreamvm_core_heap::region::RegionOwner;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    /// Queues a job that says which thread ran it, and whether that thread may
    /// switch namespaces.
    fn submit_probe(pool: &DirtyPool, ran: &mpsc::Sender<(String, bool)>) {
        let ran = ran.clone();
        let job: DirtyJob = Box::new(move || {
            let name = std::thread::current().name().unwrap_or("").to_owned();
            let may = dirty_worker_may_switch_namespace().expect("spawner");
            let _ = ran.send((name, may));
        });
        assert!(pool.try_submit(job).is_ok());
    }

    #[test]
    fn tainted_worker_exits_and_the_clean_spawner_replaces_it() {
        let pool = DirtyPool::new("taint-test", 1, 8, Duration::ZERO);
        let (ran, results) = mpsc::channel();
        let (go, gate) = mpsc::channel::<()>();
        let first = ran.clone();
        let job: DirtyJob = Box::new(move || {
            assert!(dirty_worker_may_switch_namespace().expect("spawner"));
            gate.recv().expect("gate");
            mark_current_dirty_worker_tainted();
            let name = std::thread::current().name().unwrap_or("").to_owned();
            let _ = first.send((name, true));
        });
        assert!(pool.try_submit(job).is_ok());
        // Queued behind the only worker: nobody submits after it is gone.
        submit_probe(&pool, &ran);
        go.send(()).expect("worker waits");
        let wait = Duration::from_secs(20);
        let tainted = results.recv_timeout(wait).expect("tainted job");
        let replaced = results.recv_timeout(wait).expect("queued job");
        assert_eq!(tainted, ("taint-test-0".to_owned(), true));
        assert_eq!(replaced, ("taint-test-1".to_owned(), true));
        assert_eq!(pool.live_worker_count(), 1);
    }

    #[test]
    fn tainted_worker_leaves_spawning_to_the_clean_spawner() {
        let pool = Arc::new(DirtyPool::new("taint-submit", 2, 8, Duration::ZERO));
        let (ran, results) = mpsc::channel();
        let (held, holds) = mpsc::channel();
        let submitter = Arc::clone(&pool);
        let job: DirtyJob = Box::new(move || {
            dirty_worker_may_switch_namespace().expect("spawner");
            mark_current_dirty_worker_tainted();
            submit_probe(&submitter, &ran);
            drop(submitter);
            let _ = held.send(());
        });
        assert!(pool.try_submit(job).is_ok());
        let wait = Duration::from_secs(20);
        holds.recv_timeout(wait).expect("tainted job");
        let (name, _) = results.recv_timeout(wait).expect("nested job");
        assert_eq!(name, "taint-submit-1");
    }

    #[test]
    fn only_dirty_workers_may_switch_namespace() {
        assert!(!dirty_worker_may_switch_namespace().expect("no spawner needed"));
        mark_current_dirty_worker_tainted();
        assert!(!take_current_dirty_worker_tainted());
        DIRTY_WORKER.set(DirtyWorker::No);
    }

    #[test]
    fn refused_host_job_is_dropped_before_the_refusal() {
        struct Dropped(mpsc::Sender<()>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let (tx, rx) = mpsc::channel();
        let owned = Dropped(tx);
        let unregistered = usize::MAX;
        let host_job = DirtyHostJob::default();
        let refused = try_submit_dirty_io_host_job(unregistered, &host_job, move || drop(owned));
        assert_eq!(refused, Err(DirtyHostJobRefused));
        assert_eq!(rx.try_recv(), Ok(()));
    }

    #[test]
    fn a_removed_job_is_dropped_and_frees_its_place() {
        let pool = DirtyPool::new("remove-test", 1, 1, Duration::ZERO);
        let (go, gate) = mpsc::channel::<()>();
        let (started, starts) = mpsc::channel();
        let hold: DirtyJob = Box::new(move || {
            let _ = started.send(());
            let _ = gate.recv();
        });
        assert!(pool.try_submit(hold).is_ok());
        let wait = Duration::from_secs(20);
        starts.recv_timeout(wait).expect("the only worker is held");
        let (ran, runs) = mpsc::channel::<()>();
        let (removed, other) = (DirtyHostJob::default(), DirtyHostJob::default());
        let queue = |host_job: &DirtyHostJob, ran: mpsc::Sender<()>| {
            let run: DirtyJob = Box::new(move || {
                let _ = ran.send(());
            });
            let host_job = Some(host_job.clone());
            pool.try_submit_queued(QueuedJob { run, host_job }).is_ok()
        };
        assert!(queue(&removed, ran.clone()));
        assert!(!queue(&other, ran.clone()), "the queue is full");
        pool.remove_queued(&other);
        assert!(!queue(&other, ran.clone()), "another job keeps its place");
        pool.remove_queued(&removed);
        assert!(removed.claim());
        assert!(!queue(&removed, ran.clone()), "cancelled before it queued");
        assert!(queue(&other, ran));
        go.send(()).expect("worker waits");
        runs.recv_timeout(wait).expect("the later job");
        // Its sender is gone: the removed job was dropped, not run.
        assert_eq!(
            runs.recv_timeout(wait),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn a_host_job_starts_or_is_cancelled_but_never_both() {
        let job = DirtyHostJob::default();
        assert!(job.claim());
        job.cancel();
        assert!(!job.claim());
    }

    fn test_waker() -> Arc<dyn Fn(RawWord) -> bool + Send + Sync> {
        Arc::new(|_pid| false)
    }

    fn make_env_with_resources<'ctx, 'call, 'vm>(
        ctx: &'ctx mut dreamvm_core_bif::BifCtx<'call>,
        self_pid: RawWord,
        atoms: &'vm AtomTable,
        resources: &'vm SharedColdResourceTable,
    ) -> CoreBifEnv<'ctx, 'call, 'vm> {
        let mut env = CoreBifEnv::with_defaults(ctx, self_pid, atoms, fallback_ets_registry());
        env.meta.resources = resources;
        env
    }

    fn insert_test_slot(
        vm: &Arc<RegisteredDirtyVm>,
        pid: RawWord,
        job_id: u64,
        slot: DirtyCallSlot,
    ) -> Arc<ActorDirtySlot> {
        let actor_slot = {
            let mut map = vm
                .actor_slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(
                map.entry(pid)
                    .or_insert_with(|| Arc::new(ActorDirtySlot::new(Arc::clone(vm), pid))),
            )
        };
        let status = match &slot {
            DirtyCallSlot::Running => SLOT_RUNNING,
            DirtyCallSlot::Finished(_) | DirtyCallSlot::FinishedNative(_) => SLOT_FINISHED,
        };
        {
            let mut st = actor_slot
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let was_none = st.slot.is_none();
            st.job_id = job_id;
            st.slot = Some(slot);
            if was_none {
                vm.in_flight_count.fetch_add(1, Ordering::Relaxed);
            }
            actor_slot.active_job_id.store(job_id, Ordering::Release);
            actor_slot.status.store(status, Ordering::Release);
        }
        actor_slot
    }

    #[test]
    fn dirty_waker_refuses_replacement_while_live_and_preserves_parked_result() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn counting_worker(
            _slabs: &[DetachedTermSlab],
            _atoms: &Arc<AtomTable>,
            _resources: &Arc<SharedColdResourceTable>,
        ) -> DirtyTypedOutcome {
            CALLS.fetch_add(1, Ordering::SeqCst);
            DirtyTypedOutcome::Err(BifErr::BadArg)
        }

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = Arc::new(SharedColdResourceTable::new());
        let key = resources.table_id();
        let callsite = register_dirty_callsite(TypedDirtySchedule::Cpu, 0, counting_worker);

        let guard_a = register_dirty_bif_waker(
            key,
            Arc::clone(&atoms),
            Arc::clone(&resources),
            test_waker(),
            Arc::default(),
        );
        let entry_a = lookup_registered_vm(key).expect("first registration");
        let pid = RawWord::small(7);
        let job_id = 41_u64;
        let actor_slot = insert_test_slot(
            &entry_a,
            pid,
            job_id,
            DirtyCallSlot::Finished(DirtyWorkerResult::Outcome(DirtyTypedOutcome::Err(
                BifErr::BadArg,
            ))),
        );

        // Registering a second waker while `guard_a` is live must be refused
        // without displacing `entry_a`.
        let duplicate = catch_unwind(AssertUnwindSafe(|| {
            register_dirty_bif_waker(
                key,
                Arc::clone(&atoms),
                Arc::clone(&resources),
                test_waker(),
                Arc::default(),
            )
        }));
        assert!(
            duplicate.is_err(),
            "a second registration for the same live key must be refused"
        );
        {
            let current = lookup_registered_vm(key).expect("original registration must stay live");
            assert!(Arc::ptr_eq(&current, &entry_a));
        }

        // The parked continuation must consume the existing finished result
        // without resubmitting the job, leaving the reusable slot empty.
        let mut region = RegionOwner::with_capacity(4096, 256);
        let (err_code, _) = region
            .with_bif_ctx(|ctx| {
                let mut env = make_env_with_resources(ctx, pid, &atoms, &resources);
                let args = [
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(callsite as i64)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(job_id as i64)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::NIL),
                ];
                dirty_typed_park_await_slot(&mut env, &args).err_code()
            })
            .expect("bif ctx");
        assert_eq!(err_code, Some(BifErr::BadArg as u8));
        assert_eq!(
            CALLS.load(Ordering::SeqCst),
            0,
            "finished slot must be consumed rather than resubmitted"
        );
        assert_eq!(in_flight_dirty_bif_count(key), 0);
        assert_eq!(actor_slot.status.load(Ordering::Acquire), SLOT_EMPTY);

        drop(guard_a);
        assert!(
            lookup_registered_vm(key).is_none(),
            "dropping the live guard removes the registration"
        );

        // Once the first guard has dropped, registering again for the key succeeds.
        let guard_b = register_dirty_bif_waker(key, atoms, resources, test_waker(), Arc::default());
        drop(guard_b);
    }

    #[test]
    fn actor_exit_removes_only_the_exiting_pid_bucket() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = Arc::new(SharedColdResourceTable::new());
        let key = resources.table_id();
        let _guard = register_dirty_bif_waker(
            key,
            Arc::clone(&atoms),
            resources,
            test_waker(),
            Arc::default(),
        );
        let entry = lookup_registered_vm(key).expect("registered");
        let pid_a = RawWord::small(11);
        let pid_b = RawWord::small(22);
        let pid_c = RawWord::small(33);
        let slot_a = insert_test_slot(
            &entry,
            pid_a,
            1_u64,
            DirtyCallSlot::Finished(DirtyWorkerResult::Outcome(DirtyTypedOutcome::Err(
                BifErr::BadArg,
            ))),
        );
        let _slot_b = insert_test_slot(
            &entry,
            pid_b,
            20_u64,
            DirtyCallSlot::Finished(DirtyWorkerResult::Outcome(DirtyTypedOutcome::Err(
                BifErr::SystemLimit,
            ))),
        );
        let _slot_c = insert_test_slot(&entry, pid_c, 30_u64, DirtyCallSlot::Running);
        assert_eq!(in_flight_dirty_bif_count(key), 3);

        on_actor_exit_dirty_bif(key, pid_a);

        assert!(
            slot_a
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retired,
            "exiting pid slot must be retired"
        );
        let remaining = entry
            .actor_slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            !remaining.contains_key(&pid_a),
            "exiting pid slot must be removed"
        );
        assert_eq!(remaining.len(), 2, "other pid slots must remain");
        let b_slot = remaining.get(&pid_b).expect("pid_b slot intact");
        assert!(matches!(
            b_slot
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .slot,
            Some(DirtyCallSlot::Finished(DirtyWorkerResult::Outcome(
                DirtyTypedOutcome::Err(BifErr::SystemLimit)
            )))
        ));
        let c_slot = remaining.get(&pid_c).expect("pid_c slot intact");
        assert!(matches!(
            c_slot
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .slot,
            Some(DirtyCallSlot::Running)
        ));
        drop(remaining);
        assert_eq!(in_flight_dirty_bif_count(key), 2);
    }

    #[test]
    fn dirty_pool_refuses_pending_overflow_with_system_limit_on_both_paths() {
        let pool = DirtyPool::new("test-dirty-bound", 1, 1, DIRTY_WORKER_SPIN);
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));

        // Occupy the single worker thread.
        let release_bg = Arc::clone(&release_rx);
        assert!(
            pool.try_submit(Box::new(move || {
                let _ = started_tx.send(());
                let _ = release_bg
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv_timeout(Duration::from_secs(5));
            }))
            .is_ok(),
            "occupy worker"
        );
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("worker started");

        // Fill the single pending queue slot.
        assert!(
            pool.try_submit(Box::new(|| {})).is_ok(),
            "fill pending queue slot"
        );

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = Arc::new(SharedColdResourceTable::new());
        let key = resources.table_id();
        let callsite = register_dirty_callsite(TypedDirtySchedule::Cpu, 0, dirty_ok_worker);
        let entry = lookup_dirty_callsite(callsite).expect("registered callsite");

        // Path 1: parked continuation submission returns SystemLimit and
        // cleans up its in-flight slot and PID bucket.
        let _guard = register_dirty_bif_waker(
            key,
            Arc::clone(&atoms),
            Arc::clone(&resources),
            test_waker(),
            Arc::default(),
        );
        let pid = RawWord::small(99);
        let mut region = RegionOwner::with_capacity(4096, 256);
        let (parked_err, _) = region
            .with_bif_ctx(|ctx| {
                let mut env = make_env_with_resources(ctx, pid, &atoms, &resources);
                let args = [
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(callsite as i64)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(1)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::NIL),
                ];
                dirty_typed_park_await_slot_with_pool(&mut env, &args, |_| &pool).err_code()
            })
            .expect("bif ctx");
        assert_eq!(
            parked_err,
            Some(BifErr::SystemLimit as u8),
            "parked submission must return system_limit when queue is full"
        );
        assert_eq!(
            in_flight_dirty_bif_count(key),
            0,
            "refused parked submission must clean up its in-flight slot"
        );

        // Path 2: standalone submission returns SystemLimit without blocking.
        let (standalone_err, _) = region
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(
                    ctx,
                    RawWord::small(1),
                    &atoms,
                    fallback_ets_registry(),
                );
                run_typed_dirty_bif_standalone_on(&mut env, &[], entry, &pool).err_code()
            })
            .expect("bif ctx");
        assert_eq!(
            standalone_err,
            Some(BifErr::SystemLimit as u8),
            "standalone submission must return system_limit when queue is full"
        );

        let _ = release_tx.send(());
        drop(pool);
    }

    fn dirty_panic_worker(
        _slabs: &[DetachedTermSlab],
        _atoms: &Arc<AtomTable>,
        _resources: &Arc<SharedColdResourceTable>,
    ) -> DirtyTypedOutcome {
        panic!("worker boom");
    }

    fn dirty_nested_drop_panic_worker(
        _slabs: &[DetachedTermSlab],
        _atoms: &Arc<AtomTable>,
        _resources: &Arc<SharedColdResourceTable>,
    ) -> DirtyTypedOutcome {
        struct InnerBoom;
        impl Drop for InnerBoom {
            fn drop(&mut self) {
                panic!("inner payload drop boom");
            }
        }
        struct OuterBoom;
        impl Drop for OuterBoom {
            fn drop(&mut self) {
                std::panic::panic_any(InnerBoom);
            }
        }
        std::panic::panic_any(OuterBoom);
    }

    fn dirty_ok_worker(
        _slabs: &[DetachedTermSlab],
        _atoms: &Arc<AtomTable>,
        _resources: &Arc<SharedColdResourceTable>,
    ) -> DirtyTypedOutcome {
        DirtyTypedOutcome::Err(BifErr::BadArg)
    }

    #[test]
    fn parked_dirty_worker_wakes_caller_when_panic_payload_drop_panics() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = Arc::new(SharedColdResourceTable::new());
        let key = resources.table_id();
        let callsite =
            register_dirty_callsite(TypedDirtySchedule::Cpu, 0, dirty_nested_drop_panic_worker);
        let (woke_tx, woke_rx) = mpsc::channel();
        let woke_tx = Mutex::new(woke_tx);
        let _guard = register_dirty_bif_waker(
            key,
            Arc::clone(&atoms),
            Arc::clone(&resources),
            Arc::new(move |pid| {
                let _ = woke_tx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .send(pid);
                true
            }),
            Arc::default(),
        );
        let pid = RawWord::small(77);
        let job_id = 777_i64;
        let mut region = RegionOwner::with_capacity(4096, 256);

        // First call submits and parks on AwaitDirty.
        let (first_cold, _) = region
            .with_bif_ctx(|ctx| {
                let mut env = make_env_with_resources(ctx, pid, &atoms, &resources);
                let args = [
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(callsite as i64)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(job_id)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::NIL),
                ];
                let ret = dirty_typed_park_await_slot(&mut env, &args);
                let stash = take_pending_cold_outcome();
                assert!(matches!(stash.as_deref(), Some(BifColdOutcome::AwaitDirty)));
                ret.is_cold_outcome()
            })
            .expect("bif ctx");
        assert!(first_cold);

        // Worker must contain panic payload disposal and still publish + wake.
        let woken_pid = woke_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("parked caller must wake even when panic payload Drop panics");
        assert_eq!(woken_pid, pid);

        // Second call materializes error:rust_panic and clears the reusable slot.
        let ((second_cold, raises_rust_panic), _) = region
            .with_bif_ctx(|ctx| {
                let mut env = make_env_with_resources(ctx, pid, &atoms, &resources);
                let args = [
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(callsite as i64)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(job_id)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::NIL),
                ];
                let ret = dirty_typed_park_await_slot(&mut env, &args);
                let stash = take_pending_cold_outcome();
                let panic_atom = RawWord::atom(atoms.intern("rust_panic"));
                let raises_rust_panic = matches!(
                    stash.as_deref(),
                    Some(BifColdOutcome::Exception {
                        class: ExcClass::Error,
                        reason_raw,
                        is_nif_error: false,
                    }) if *reason_raw == panic_atom
                );
                (ret.is_cold_outcome(), raises_rust_panic)
            })
            .expect("bif ctx");
        assert!(second_cold);
        assert!(raises_rust_panic, "expected error:rust_panic");
        assert_eq!(
            in_flight_dirty_bif_count(key),
            0,
            "in_flight count must return to 0 after consuming Finished"
        );
    }

    #[test]
    fn dirty_worker_panic_raises_rust_panic_on_the_standalone_path() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        for worker in [
            dirty_panic_worker as TypedDirtyWorkerFn,
            dirty_nested_drop_panic_worker as TypedDirtyWorkerFn,
        ] {
            let callsite = register_dirty_callsite(TypedDirtySchedule::Cpu, 0, worker);

            let mut region = RegionOwner::with_capacity(4096, 256);
            let ((is_cold, raises_rust_panic), _) = region
                .with_bif_ctx(|ctx| {
                    let mut env = CoreBifEnv::with_defaults(
                        ctx,
                        RawWord::small(1),
                        &atoms,
                        fallback_ets_registry(),
                    );
                    let ret = run_typed_dirty_bif(&mut env, &[], callsite);
                    let stash = take_pending_cold_outcome();
                    let panic_atom = RawWord::atom(atoms.intern("rust_panic"));
                    let raises_rust_panic = matches!(
                        stash.as_deref(),
                        Some(BifColdOutcome::Exception {
                            class: ExcClass::Error,
                            reason_raw,
                            is_nif_error: false,
                        }) if *reason_raw == panic_atom
                    );
                    (ret.is_cold_outcome(), raises_rust_panic)
                })
                .expect("bif ctx");

            assert!(is_cold, "a worker panic raises, not badarg");
            assert!(raises_rust_panic, "expected error:rust_panic");
        }
    }

    #[test]
    fn dirty_worker_bif_err_stays_a_sentinel_error() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let callsite = register_dirty_callsite(TypedDirtySchedule::Cpu, 0, dirty_ok_worker);

        let mut region = RegionOwner::with_capacity(4096, 256);
        let ((is_cold, err_code), _) = region
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(
                    ctx,
                    RawWord::small(1),
                    &atoms,
                    fallback_ets_registry(),
                );
                let ret = run_typed_dirty_bif(&mut env, &[], callsite);
                let stash = take_pending_cold_outcome();
                let is_cold = ret.is_cold_outcome();
                let err_code = ret.err_code();
                assert!(
                    stash.is_none(),
                    "a BifErr outcome is not a cold raise: {stash:?}"
                );
                (is_cold, err_code)
            })
            .expect("bif ctx");

        assert!(!is_cold);
        assert_eq!(err_code, Some(BifErr::BadArg as u8));
    }

    /// Adds the job's output to the native function's first argument.
    fn finish_sum<'call>(
        _env: &mut CoreBifEnv<'_, 'call, '_>,
        args: &[BifVal<'call>],
        output: i64,
    ) -> BifRet<'call> {
        let base = args[0]
            .raw(dreamvm_core_bif::BIF_RAW)
            .as_small()
            .expect("small argument");
        BifRet::ok(BifVal::from_raw_unchecked_call(
            BIF_RAW,
            RawWord::small(base + output),
        ))
    }

    /// Calls the park for native job `job_id` with the native function's
    /// arguments `[base]`, answering the result or `None` when it parked.
    fn await_native_job(
        region: &mut RegionOwner,
        pid: RawWord,
        job_id: i64,
        base: i64,
        atoms: &AtomTable,
        resources: &SharedColdResourceTable,
    ) -> Option<Result<RawWord, u8>> {
        let (out, _) = region
            .with_bif_ctx(|ctx| {
                let tuple = alloc_tuple_in_heap(&mut ctx.heap, &[RawWord::small(base)]);
                let mut env = make_env_with_resources(ctx, pid, atoms, resources);
                let args = [
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(0)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(job_id)),
                    BifVal::from_raw_unchecked_call(BIF_RAW, tuple),
                ];
                let ret = dirty_typed_park_await_slot(&mut env, &args);
                if ret.is_cold_outcome() {
                    let stash = take_pending_cold_outcome();
                    assert!(matches!(stash.as_deref(), Some(BifColdOutcome::AwaitDirty)));
                    return None;
                }
                Some(
                    ret.into_result()
                        .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
                        .map_err(|e| e as u8),
                )
            })
            .expect("bif ctx");
        out
    }

    #[test]
    fn a_native_job_runs_off_scheduler_and_finishes_on_resumption() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = Arc::new(SharedColdResourceTable::new());
        let key = resources.table_id();
        let (woke_tx, woke_rx) = mpsc::channel();
        let woke_tx = Mutex::new(woke_tx);
        let _guard = register_dirty_bif_waker(
            key,
            Arc::clone(&atoms),
            Arc::clone(&resources),
            Arc::new(move |pid| {
                let _ = woke_tx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .send(pid);
                true
            }),
            Arc::default(),
        );
        let pid = RawWord::pid(51, 0);
        let (ran_tx, ran_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let mut region = RegionOwner::with_capacity(4096, 256);

        let (job_id, _) = region
            .with_bif_ctx(|ctx| {
                let mut env = make_env_with_resources(ctx, pid, &atoms, &resources);
                let args = [BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(2))];
                let ret = run_dirty_job(
                    &mut env,
                    &args,
                    TypedDirtySchedule::Io,
                    move || {
                        let _ = ran_tx.send(std::thread::current().name().map(str::to_owned));
                        let _ = release_rx.recv_timeout(Duration::from_secs(5));
                        40
                    },
                    finish_sum,
                );
                assert!(ret.is_cold_outcome());
                let stash = take_pending_cold_outcome().expect("trap outcome");
                match *stash {
                    BifColdOutcome::Trap { args, .. } => args[1].as_small().expect("job_id small"),
                    other => panic!("expected Trap, got {other:?}"),
                }
            })
            .expect("bif ctx");

        let worker = ran_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("job ran immediately after Turn-1 submission");
        assert!(
            worker.is_some_and(|name| name.starts_with("dream-typed-dirty-io")),
            "the job runs on the dirty I/O pool"
        );
        assert_eq!(
            await_native_job(&mut region, pid, job_id, 2, &atoms, &resources),
            None,
            "an in-flight job parks on AwaitDirty"
        );
        let _ = release_tx.send(());
        assert_eq!(woke_rx.recv_timeout(Duration::from_secs(5)), Ok(pid));

        assert_eq!(
            await_native_job(&mut region, pid, job_id, 2, &atoms, &resources),
            Some(Ok(RawWord::small(42))),
            "the resumed caller finishes with the job's output and its own arguments"
        );
        assert_eq!(in_flight_dirty_bif_count(key), 0);
    }

    #[test]
    fn an_exiting_caller_drops_its_finished_native_job_output() {
        struct DropFlag(Arc<AtomicUsize>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn finish_drop_flag<'call>(
            _env: &mut CoreBifEnv<'_, 'call, '_>,
            _args: &[BifVal<'call>],
            _output: DropFlag,
        ) -> BifRet<'call> {
            BifRet::ok(BifVal::nil())
        }
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = Arc::new(SharedColdResourceTable::new());
        let key = resources.table_id();
        let _guard = register_dirty_bif_waker(key, atoms, resources, test_waker(), Arc::default());
        let vm = lookup_registered_vm(key).expect("registered");
        let pid = RawWord::small(52);
        let dropped = Arc::new(AtomicUsize::new(0));
        let held = DropFlag(Arc::clone(&dropped));
        insert_test_slot(
            &vm,
            pid,
            1,
            DirtyCallSlot::FinishedNative(Box::new(JobOutput {
                output: held,
                finish: finish_drop_flag,
            })),
        );

        on_actor_exit_dirty_bif(key, pid);

        assert_eq!(
            dropped.load(Ordering::SeqCst),
            1,
            "what the finished job held is released"
        );
        assert_eq!(in_flight_dirty_bif_count(key), 0);
    }

    #[test]
    fn run_dirty_job_submits_in_turn_one_and_declines_when_can_park_is_false() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = Arc::new(SharedColdResourceTable::new());
        let key = resources.table_id();
        let (woke_tx, woke_rx) = mpsc::channel();
        let woke_tx = Mutex::new(woke_tx);
        let _guard = register_dirty_bif_waker(
            key,
            Arc::clone(&atoms),
            Arc::clone(&resources),
            Arc::new(move |pid| {
                let _ = woke_tx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .send(pid);
                true
            }),
            Arc::default(),
        );
        let pid = RawWord::pid(42, 0);
        let mut region = RegionOwner::with_capacity(4096, 256);

        // With `can_park == false` (JIT fast probe), `run_dirty_job` declines
        // cleanly with `NotHandled` without starting any worker job.
        let (declined, _) = region
            .with_bif_ctx(|ctx| {
                ctx.can_park = false;
                let mut env = make_env_with_resources(ctx, pid, &atoms, &resources);
                let args = [BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(2))];
                let ret = run_dirty_job(
                    &mut env,
                    &args,
                    TypedDirtySchedule::Io,
                    || panic!("probe must decline before submitting"),
                    finish_sum,
                );
                let stash = take_pending_cold_outcome();
                ret.is_cold_outcome()
                    && matches!(stash.as_deref(), Some(BifColdOutcome::NotHandled))
            })
            .expect("bif ctx");
        assert!(declined, "can_park=false must decline via NotHandled");
        assert_eq!(in_flight_dirty_bif_count(key), 0);

        // With `can_park == true`, `run_dirty_job` submits immediately in Turn 1;
        // once the job finishes, the very first `await_slot` entry returns the
        // finished value without parking.
        let (trap_job_id, _) = region
            .with_bif_ctx(|ctx| {
                let mut env = make_env_with_resources(ctx, pid, &atoms, &resources);
                let args = [BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(2))];
                let ret = run_dirty_job(
                    &mut env,
                    &args,
                    TypedDirtySchedule::Io,
                    || 40_i64,
                    finish_sum,
                );
                assert!(ret.is_cold_outcome());
                let stash = take_pending_cold_outcome().expect("trap outcome");
                match *stash {
                    BifColdOutcome::Trap { args, .. } => args[1].as_small().expect("job_id small"),
                    other => panic!("expected Trap, got {other:?}"),
                }
            })
            .expect("bif ctx");
        assert_eq!(
            woke_rx.recv_timeout(Duration::from_secs(5)),
            Ok(pid),
            "Turn-1 submission must run immediately on DirtyPool without waiting for await_slot"
        );
        assert_eq!(
            await_native_job(&mut region, pid, trap_job_id, 2, &atoms, &resources),
            Some(Ok(RawWord::small(42))),
            "first await_slot entry must finish immediately without parking once Turn-1 job is done"
        );
        assert_eq!(in_flight_dirty_bif_count(key), 0);
    }

    #[test]
    fn dirty_pool_spawns_strictly_on_demand_and_retires_excess_idle_workers() {
        let pool = DirtyPool::new_with_idle_timeout(
            "test-dirty-ondemand",
            4,
            16,
            Duration::from_micros(10),
            Duration::from_millis(40),
        );
        assert_eq!(
            pool.live_worker_count(),
            0,
            "DirtyPool must spawn 0 OS threads before the first job"
        );

        // Single job spawns exactly 1 worker.
        let (done_tx, done_rx) = mpsc::channel();
        assert!(
            pool.try_submit(Box::new(move || {
                let _ = done_tx.send(());
            }))
            .is_ok()
        );
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first job ran");
        assert_eq!(
            pool.live_worker_count(),
            1,
            "sequential work must keep exactly 1 worker"
        );

        // Two concurrent blocking jobs scale up to 2 workers.
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let release_bg = Arc::clone(&release_rx);
        assert!(
            pool.try_submit(Box::new(move || {
                let _ = started_tx.send(());
                let _ = release_bg
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv_timeout(Duration::from_secs(5));
            }))
            .is_ok()
        );
        started_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("blocking job started");

        let (second_tx, second_rx) = mpsc::channel();
        assert!(
            pool.try_submit(Box::new(move || {
                let _ = second_tx.send(());
            }))
            .is_ok()
        );
        second_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("second concurrent job ran");
        assert_eq!(pool.live_worker_count(), 2);
        let _ = release_tx.send(());

        // Excess idle worker above 1 retires after idle_timeout.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while pool.live_worker_count() > 1 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            pool.live_worker_count(),
            1,
            "excess idle worker must retire back to 1 warm worker"
        );
    }

    #[test]
    fn without_a_vm_a_native_job_runs_inline() {
        let atoms = AtomTable::with_bootstrap();
        let mut region = RegionOwner::with_capacity(4096, 256);
        let (out, _) = region
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(
                    ctx,
                    RawWord::small(1),
                    &atoms,
                    fallback_ets_registry(),
                );
                let args = [BifVal::from_raw_unchecked_call(BIF_RAW, RawWord::small(1))];
                let caller = std::thread::current().id();
                let ret = run_dirty_job(
                    &mut env,
                    &args,
                    TypedDirtySchedule::Io,
                    move || {
                        assert_eq!(std::thread::current().id(), caller);
                        6
                    },
                    finish_sum,
                );
                ret.into_result()
                    .map(|v| v.raw(dreamvm_core_bif::BIF_RAW))
                    .ok()
            })
            .expect("bif ctx");
        assert_eq!(out, Some(RawWord::small(7)));
    }

    #[test]
    fn a_job_queued_behind_a_polling_worker_still_runs() {
        // A long poll keeps the first worker polling while both jobs queue.
        let pool = DirtyPool::new("test-dirty-poll", 2, 8, Duration::from_secs(1));
        let (done_tx, done_rx) = mpsc::channel();
        assert!(
            pool.try_submit(Box::new(move || {
                let _ = done_tx.send(());
            }))
            .is_ok()
        );
        done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first job ran");
        // The polling worker takes the first of these and blocks in it; the
        // second must wake the sleeping worker.
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (second_tx, second_rx) = mpsc::channel();
        assert!(
            pool.try_submit(Box::new(move || {
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            }))
            .is_ok()
        );
        assert!(
            pool.try_submit(Box::new(move || {
                let _ = second_tx.send(());
            }))
            .is_ok()
        );
        let second = second_rx.recv_timeout(Duration::from_secs(2));
        let _ = release_tx.send(());
        assert!(
            second.is_ok(),
            "a queued job waited behind a blocked worker"
        );
    }

    #[test]
    fn dirty_job_propagates_isolate_quota_across_worker_alloc_and_caller_drop() {
        use dreamvm_core_heap::binary::alloc_shared_refc_bin_raw;
        use dreamvm_core_heap::quota::{
            IsolateMemoryQuota, IsolateQuotaAccount, with_isolate_quota,
        };
        use dreamvm_core_heap::region::{TrackedBinBox, TrackedBinVec, alloc_tracked_bin_vec};

        fn finish_tracked<'call>(
            env: &mut CoreBifEnv<'_, 'call, '_>,
            _args: &[BifVal<'call>],
            bytes: TrackedBinVec,
        ) -> BifRet<'call> {
            let w =
                alloc_shared_refc_bin_raw(&mut env.ctx.heap, Arc::new(TrackedBinBox::from(bytes)));
            BifRet::ok(env.ctx.brand_raw(w))
        }

        let quota = IsolateQuotaAccount::new(IsolateMemoryQuota {
            max_total_bytes: 16 * 1024 * 1024,
            max_binary_bytes: 8 * 1024 * 1024,
            ..IsolateMemoryQuota::default()
        });
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = Arc::new(SharedColdResourceTable::new());
        let key = resources.table_id();
        let (woke_tx, woke_rx) = mpsc::channel();
        let woke_tx = Mutex::new(woke_tx);
        let _guard = register_dirty_bif_waker(
            key,
            Arc::clone(&atoms),
            Arc::clone(&resources),
            Arc::new(move |pid| {
                let _ = woke_tx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .send(pid);
                true
            }),
            Arc::default(),
        );

        let pid = RawWord::pid(303, 0);
        with_isolate_quota(Some(&quota), || {
            let mut region = RegionOwner::with_capacity(512, 64);
            let (trap_args, _) = region
                .with_bif_ctx(|ctx| {
                    let mut env =
                        CoreBifEnv::with_defaults(ctx, pid, &atoms, fallback_ets_registry());
                    env.meta.resources = &resources;
                    let ret = run_dirty_job(
                        &mut env,
                        &[],
                        TypedDirtySchedule::Io,
                        || alloc_tracked_bin_vec(&[0xAB; 8192], 0),
                        finish_tracked,
                    );
                    assert!(ret.is_cold_outcome());
                    match take_pending_cold_outcome().map(|b| *b) {
                        Some(BifColdOutcome::Trap { args, .. }) => args,
                        other => panic!("expected Trap, got {other:?}"),
                    }
                })
                .expect("bif ctx");

            assert_eq!(woke_rx.recv_timeout(Duration::from_secs(5)), Ok(pid));

            let _ = region
                .with_bif_ctx(|ctx| {
                    // Also verify `await_slot` with `can_park = false` declines cleanly.
                    ctx.can_park = false;
                    let vals = [
                        ctx.brand_raw(trap_args[0]),
                        ctx.brand_raw(trap_args[1]),
                        ctx.brand_raw(trap_args[2]),
                    ];
                    let mut probe_env =
                        CoreBifEnv::with_defaults(ctx, pid, &atoms, fallback_ets_registry());
                    probe_env.meta.resources = &resources;
                    let probe_ret = dirty_typed_park_await_slot(&mut probe_env, &vals);
                    assert!(probe_ret.is_cold_outcome());
                    assert!(matches!(
                        take_pending_cold_outcome().as_deref(),
                        Some(BifColdOutcome::NotHandled)
                    ));

                    ctx.can_park = true;
                    let mut env =
                        CoreBifEnv::with_defaults(ctx, pid, &atoms, fallback_ets_registry());
                    env.meta.resources = &resources;
                    let ret = dirty_typed_park_await_slot(&mut env, &vals);
                    assert!(ret.into_result().is_ok());
                })
                .expect("await_slot");
            assert!(
                quota.snapshot().binary_bytes >= 8192,
                "DirtyPool TrackedBinVec allocation must charge active IsolateQuotaAccount"
            );
            drop(region);
        });

        let snap = quota.snapshot();
        assert_eq!(
            snap.binary_bytes, 0,
            "binary_bytes must return to 0 on drop"
        );
        assert_eq!(
            snap.total_bytes(),
            0,
            "total_bytes must return to 0 on drop"
        );
    }
}
