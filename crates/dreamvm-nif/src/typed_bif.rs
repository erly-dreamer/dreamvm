//! Zero-ceremony `#[bif(typed)]` runtime helpers: zero-alloc `TurnDecoder` argument
//! projection, autoref return lowering (`BeamEncode`, `Result<T, E>`, `CallbackResult<T>`,
//! `BifRet<'call>`), and `SPACE_DETACHED` `dirty_cpu` / `dirty_io` worker-pool offload.
//!
//! The same worker pools and caller park serve [`run_dirty_job`], which runs a native
//! function's blocking host call off the scheduler and finishes it on the caller's own.

use core::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock, RwLock};

use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::term_ops::alloc_tuple_in_heap;
use dreamvm_core_bif::yielding::{ExcClass, await_dirty_bif_ret, raise_cold_raw, trap_to};
use dreamvm_core_bif::{BifErr, BifRet, BifVal, CoreBifEnv, CoreBifRegistration};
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

/// Stack-held `(local_node, creation)` resolved from `atoms.node_table()` for a `#[bif(typed)]` turn.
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
    T::decode_beam(dec, BrandWord::from_raw_unchecked_brand(arg.raw())).map_err(|_| BifErr::BadArg)
}

/// Error types that raise a BEAM BIF exception (`BifErr`) when returned inside `Result<T, E>`
/// from a `#[bif(typed)]` function (as opposed to domain `BeamEncode` errors, which encode
/// as `{error, E}`).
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
            Self::NonFiniteFloat | Self::AtomTooLong | Self::MapDuplicateKey => BifErr::BadArg,
            Self::InlineCapacityExceeded | Self::MissingResourceTable | Self::SystemLimit => {
                BifErr::SystemLimit
            }
        }
    }
}

/// Single-use wrapper enabling zero-overlap autoref dispatch in `#[bif(typed)]` return lowering.
#[doc(hidden)]
pub struct TypedBifOut<R>(Cell<Option<R>>);

impl<R> TypedBifOut<R> {
    /// Wrap the user function's return value `val`.
    #[inline(always)]
    pub const fn new(val: R) -> Self {
        Self(Cell::new(Some(val)))
    }

    #[inline(always)]
    fn take(&self) -> R {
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
    let local_info = env.atoms.node_table().and_then(NodeIdentityTable::local);
    let mut sink = BifCtxSink::new(env.ctx, env.atoms).with_shared_cold_table(env.resources);
    if let Some(nodes) = env.atoms.node_table() {
        sink = sink.with_node_table(nodes);
    }
    if let Some((ref local_name, creation)) = local_info {
        sink = sink.with_local_node(local_name.as_str(), creation);
    }
    match val.encode_beam(&mut sink) {
        Ok(raw) => BifRet::ok(BifVal::from_raw_unchecked_call(raw)),
        Err(err) => BifRet::err(err.into_bif_err()),
    }
}

// ---------------------------------------------------------------------------
// Dirty `#[bif(typed, schedule = "dirty_cpu" | "dirty_io")]` Off-Scheduler Pool
// ---------------------------------------------------------------------------

/// Off-scheduler worker pool class for `#[bif(typed, schedule = "...")]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypedDirtySchedule {
    /// CPU-bound off-scheduler worker pool.
    Cpu,
    /// Blocking I/O off-scheduler worker pool.
    Io,
}

/// Detached outcome produced by a dirty `#[bif(typed)]` worker closure.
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
    /// A native job waiting for its parked caller to submit it.
    Pending(NativeDirtyJob),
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
        RawWord::atom(env.atoms.intern("rust_panic")),
    )
}

struct NativeDirtyJob {
    schedule: TypedDirtySchedule,
    run: Box<dyn FnOnce() -> Box<dyn FinishDirtyJob> + Send>,
}

struct RegisteredDirtyVm {
    atoms: Arc<AtomTable>,
    resources: Arc<SharedColdResourceTable>,
    wake: Arc<dyn Fn(RawWord) -> bool + Send + Sync>,
    /// Jobs submitted and not yet retired, which the VM's idle schedulers read.
    running: Arc<AtomicUsize>,
    in_flight: Mutex<HashMap<RawWord, HashMap<u64, DirtyCallSlot>>>,
}

static DIRTY_VM_WAKERS: LazyLock<Mutex<HashMap<usize, Arc<RegisteredDirtyVm>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Removes one job slot for `pid`, pruning the per-pid map when it empties.
fn take_dirty_job_slot(vm: &RegisteredDirtyVm, pid: RawWord, job_id: u64) -> Option<DirtyCallSlot> {
    let mut map = vm
        .in_flight
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let taken = map.get_mut(&pid).and_then(|slots| slots.remove(&job_id));
    if map.get(&pid).is_some_and(HashMap::is_empty) {
        map.remove(&pid);
    }
    taken
}

/// RAII guard unregistering a VM's dirty `#[bif(typed)]` waker on teardown.
pub struct DirtyBifWakerGuard {
    resources_key: usize,
    entry: Arc<RegisteredDirtyVm>,
}

impl Drop for DirtyBifWakerGuard {
    fn drop(&mut self) {
        // Retire only the registration this guard owns.
        let removed = {
            let mut wakers = DIRTY_VM_WAKERS
                .lock()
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
        let drained: Vec<DirtyCallSlot> = vm
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .flat_map(|(_, mut slots)| slots.drain().map(|(_, slot)| slot).collect::<Vec<_>>())
            .collect();
        if !drained.is_empty() {
            let _caught = CaughtDispatch::new();
            // A panicking resource `Drop` inside a retired slot must not skip
            // the finalizer sweep or unwind out of this guard.
            catch_and_discard(move || drop(drained));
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
        atoms,
        resources,
        wake,
        running,
        in_flight: Mutex::new(HashMap::new()),
    });
    let already_live = {
        let mut wakers = DIRTY_VM_WAKERS
            .lock()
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

/// Clean up any in-flight or completed dirty `#[bif(typed)]` call slots belonging to
/// `dead_pid` when an actor exits (for example via `exit(Pid, kill)` while parked in
/// `AwaitDirty`).
pub fn on_actor_exit_dirty_bif(resources_key: usize, dead_pid: RawWord) {
    let vm_opt = DIRTY_VM_WAKERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&resources_key)
        .cloned();
    let Some(vm) = vm_opt else {
        return;
    };
    // Only the exiting actor's own call slots are touched; unrelated in-flight
    // work elsewhere in the VM is neither scanned nor removed.
    let extracted: Vec<DirtyCallSlot> = vm
        .in_flight
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&dead_pid)
        .map(|slots| slots.into_values().collect())
        .unwrap_or_default();
    if !extracted.is_empty() {
        let _caught = CaughtDispatch::new();
        catch_and_discard(move || drop(extracted));
    }
}

/// Number of `in_flight` dirty `#[bif(typed)]` call slots currently tracked for `resources_key`.
#[doc(hidden)]
#[must_use]
pub fn in_flight_dirty_bif_count(resources_key: usize) -> usize {
    let vm_opt = DIRTY_VM_WAKERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&resources_key)
        .cloned();
    vm_opt.map_or(0, |vm| {
        vm.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(HashMap::len)
            .sum()
    })
}

/// Hard bound on queued, not-yet-started jobs per typed dirty worker pool.
///
/// Bounds retained detached-argument closures when callers queue faster than
/// workers drain or exit while parked.
const MAX_DIRTY_POOL_PENDING: usize = 1_024;

type DirtyJob = Box<dyn FnOnce() + Send + 'static>;

#[derive(Default)]
struct DirtyPoolQueue {
    jobs: VecDeque<DirtyJob>,
    shutdown: bool,
    /// Workers blocked on `ready`; a submit wakes one only when one sleeps.
    sleeping: usize,
}

struct DirtyPoolState {
    queue: Mutex<DirtyPoolQueue>,
    ready: Condvar,
    /// Jobs queued, readable without the lock by a worker that spins.
    queued: AtomicUsize,
    /// How long a worker polls for the next job after one before it sleeps.
    spin: core::time::Duration,
    max_pending: usize,
}

/// How long a worker that just finished a job polls for the next one before
/// it sleeps, so a caller that submits jobs one after another usually finds
/// it awake.
const DIRTY_WORKER_SPIN: core::time::Duration = core::time::Duration::from_micros(50);

impl DirtyPoolState {
    /// Takes the next job, polling for up to `spin` after a job and sleeping
    /// after that; `None` once the pool shuts down.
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
                return None;
            }
            if let Some(job) = q.jobs.pop_front() {
                self.queued.fetch_sub(1, Ordering::Release);
                return Some(job);
            }
            q.sleeping += 1;
            q = self
                .ready
                .wait(q)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.sleeping -= 1;
        }
    }
}

struct DirtyPool {
    state: Arc<DirtyPoolState>,
    #[cfg(test)]
    handles: Vec<std::thread::JoinHandle<()>>,
}

#[cfg(test)]
impl Drop for DirtyPool {
    fn drop(&mut self) {
        {
            let mut q = self
                .state
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.shutdown = true;
            q.jobs.clear();
            self.state.queued.store(0, Ordering::Release);
        }
        self.state.ready.notify_all();
        for handle in self.handles.drain(..) {
            let _ = handle.join();
        }
    }
}

impl DirtyPool {
    fn new(
        prefix: &'static str,
        workers: usize,
        max_pending: usize,
        spin: core::time::Duration,
    ) -> Self {
        let state = Arc::new(DirtyPoolState {
            queue: Mutex::new(DirtyPoolQueue::default()),
            ready: Condvar::new(),
            queued: AtomicUsize::new(0),
            spin,
            max_pending,
        });
        // Startup owns its workers until the whole pool is established, so a
        // partial spawn failure can retire the started workers instead of
        // leaking them into the process.
        let mut handles = Vec::with_capacity(workers);
        for idx in 0..workers {
            let st = Arc::clone(&state);
            let spawned = std::thread::Builder::new()
                .name(format!("{prefix}-{idx}"))
                .spawn(move || {
                    let mut spin = false;
                    while let Some(job) = st.next_job(spin) {
                        catch_and_discard(job);
                        spin = true;
                    }
                });
            match spawned {
                Ok(handle) => handles.push(handle),
                Err(_) => {
                    {
                        let mut q = state
                            .queue
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        q.shutdown = true;
                    }
                    state.ready.notify_all();
                    for handle in handles {
                        let _ = handle.join();
                    }
                    panic!("spawning typed dirty BIF worker failed");
                }
            }
        }
        Self {
            state,
            #[cfg(test)]
            handles,
        }
    }

    fn try_submit(&self, job: DirtyJob) -> Result<(), DirtyJob> {
        let mut q = self
            .state
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if q.shutdown || q.jobs.len() >= self.state.max_pending {
            drop(q);
            return Err(job);
        }
        q.jobs.push_back(job);
        self.state.queued.fetch_add(1, Ordering::Release);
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
                16,
                MAX_DIRTY_POOL_PENDING,
                DIRTY_WORKER_SPIN,
            )
        }),
    }
}

/// Module of the NIF stub that parks `#[bif(typed, schedule = "dirty_...")]` callers on
/// `DIRTY_NIF_WAIT_TRAP` without blocking BEAM scheduler threads; the host runtime loads it
/// as a compiled `.beam`, so it answers `module_info/0,1` like any other loaded module.
#[doc(hidden)]
pub const DIRTY_TYPED_PARK_MOD: &str = "__dreamvm_dirty_typed_park";

/// Function of the park NIF stub (`arity = 3`: `(callsite_id, job_id, args_tuple)`).
#[doc(hidden)]
pub const DIRTY_TYPED_PARK_FUN: &str = "await_slot";

/// Stateless worker entry registered once per `#[bif(typed, schedule = "dirty_...")]` callsite.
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

/// Register a `#[bif(typed, schedule = "dirty_...")]` callsite once and return its 1-based ID.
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

/// Private `nif_start` continuation (`__dreamvm_dirty_typed_park:await_slot/3`) that submits
/// the detached dirty job on first entry, parks the caller on `AwaitDirty`, and materializes
/// the `SPACE_DETACHED` outcome when `SignalEnvelope::DirtyNifDone` wakes the actor.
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
    if args.len() != 3 {
        return BifRet::err(BifErr::BadArity);
    }
    let (Some(cid_i64), Some(jid_i64)) = (args[0].raw().as_small(), args[1].raw().as_small())
    else {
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
    let res_key = env.resources.table_id();
    let vm_opt = DIRTY_VM_WAKERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&res_key)
        .cloned();
    let Some(vm) = vm_opt else {
        return BifRet::err(BifErr::BadArg);
    };

    let key_pid = env.self_pid;
    let slot = {
        let mut map = vm
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slots = map.entry(key_pid).or_default();
        let taken = match slots.get(&job_id) {
            Some(DirtyCallSlot::Running) => return await_dirty_bif_ret(),
            _ => slots.remove(&job_id),
        };
        // A typed call submits on its first entry, a native job once its
        // caller has parked.
        if matches!(
            (&taken, &entry),
            (None, Some(_)) | (Some(DirtyCallSlot::Pending(_)), _)
        ) {
            slots.insert(job_id, DirtyCallSlot::Running);
        }
        if slots.is_empty() {
            map.remove(&key_pid);
        }
        taken
    };

    let (schedule, work): (TypedDirtySchedule, DirtySlotWork) = match (slot, entry) {
        (Some(DirtyCallSlot::Finished(out)), _) => {
            return materialize_dirty_outcome(out, &vm.atoms, &vm.resources, env);
        }
        (Some(DirtyCallSlot::FinishedNative(done)), _) => {
            let Some(call_args) = park_args(env, args[2].raw(), None) else {
                return BifRet::err(BifErr::BadArg);
            };
            return done.finish(env, &call_args);
        }
        (Some(DirtyCallSlot::Pending(job)), _) => (
            job.schedule,
            Box::new(move || {
                let run = job.run;
                let done = catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|payload| {
                    dispose_panic_payload(payload);
                    Box::new(PanickedJob)
                });
                DirtyCallSlot::FinishedNative(done)
            }),
        ),
        (None, Some(entry)) => {
            let Some(elem_words) = park_args(env, args[2].raw(), Some(entry.expected_arity)) else {
                take_dirty_job_slot(&vm, key_pid, job_id);
                return BifRet::err(BifErr::BadArg);
            };
            let mut slabs = Vec::with_capacity(entry.expected_arity);
            for val in elem_words {
                match DetachedTermSlab::from_heap(&env.ctx.heap, val.raw()) {
                    Ok(s) => slabs.push(s),
                    Err(_) => {
                        take_dirty_job_slot(&vm, key_pid, job_id);
                        return BifRet::err(BifErr::SystemLimit);
                    }
                }
            }
            let worker = entry.worker;
            let vm_bg = Arc::clone(&vm);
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
        // caller's slots were retired, which does not happen while it runs.
        (None, None) | (Some(DirtyCallSlot::Running), _) => return BifRet::err(BifErr::BadArg),
    };

    if let Err(refused) = submit_slot_work(select_pool(schedule), &vm, key_pid, job_id, work) {
        take_dirty_job_slot(&vm, key_pid, job_id);
        let _caught = CaughtDispatch::new();
        catch_and_discard(move || drop(refused));
        return BifRet::err(BifErr::SystemLimit);
    }
    await_dirty_bif_ret()
}

/// The callsite identity that marks a native job in the park arguments.
const NATIVE_JOB_CALLSITE: u64 = 0;

/// Work that produces a job slot's finished state on a dirty worker.
type DirtySlotWork = Box<dyn FnOnce() -> DirtyCallSlot + Send>;

/// The elements of the park's argument tuple, which must have `arity`
/// elements when one is given.
fn park_args<'call>(
    env: &CoreBifEnv<'_, 'call, '_>,
    tuple: RawWord,
    arity: Option<usize>,
) -> Option<Vec<BifVal<'call>>> {
    if arity == Some(0) {
        return Some(Vec::new());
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
    Some(
        tail.get(1..1 + len)?
            .iter()
            .map(|&raw| BifVal::from_raw_unchecked_call(raw))
            .collect(),
    )
}

/// Submits `work` for the running slot `(caller, job_id)`. The worker skips
/// work whose caller has gone, stores the finished slot, and wakes the caller;
/// a result nobody can take is dropped on the worker.
fn submit_slot_work(
    pool: &DirtyPool,
    vm: &Arc<RegisteredDirtyVm>,
    caller: RawWord,
    job_id: u64,
    work: DirtySlotWork,
) -> Result<(), DirtyJob> {
    let vm_bg = Arc::clone(vm);
    let running = RunningJob::start(&vm.running);
    pool.try_submit(Box::new(move || {
        // Retired last, once the caller has been woken or the result dropped.
        let _running = running;
        let _caught = CaughtDispatch::new();
        let still_running = {
            let map = vm_bg
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            matches!(
                map.get(&caller).and_then(|slots| slots.get(&job_id)),
                Some(DirtyCallSlot::Running)
            )
        };
        if !still_running {
            catch_and_discard(move || drop(work));
            let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
                &vm_bg.resources,
            );
            return;
        }
        let finished = work();
        let unclaimed = {
            let mut map = vm_bg
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match map
                .get_mut(&caller)
                .and_then(|slots| slots.get_mut(&job_id))
            {
                Some(slot @ DirtyCallSlot::Running) => {
                    *slot = finished;
                    None
                }
                _ => Some(finished),
            }
        };
        if let Some(dropped_out) = unclaimed {
            // The caller already left; retiring the orphaned result must
            // survive a panicking resource `Drop`.
            catch_and_discard(move || drop(dropped_out));
            let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
                &vm_bg.resources,
            );
            return;
        }
        if !(vm_bg.wake)(caller) {
            let orphan = take_dirty_job_slot(&vm_bg, caller, job_id);
            if let Some(orphan_slot) = orphan {
                catch_and_discard(move || drop(orphan_slot));
                let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
                    &vm_bg.resources,
                );
            }
        }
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

/// Runs `job`, a blocking host call that holds no VM state, on the `schedule`
/// worker pool without holding the caller's scheduler, then `finish`es its
/// output on the caller's own scheduler, where it can read the process heap,
/// arm selects, update counters, and build the reply.
///
/// The caller parks while the job runs, so other processes, signals, and
/// exits proceed. A caller that exits meanwhile drops the job or its output,
/// so what the job owns (such as duplicated descriptors) is released.
///
/// Only a VM that schedules in real time registers the waker a parked caller
/// needs. Without one the job runs inline: in a bare native-function
/// environment, and in a VM that steps a deterministic simulation (a seeded
/// cluster, as `dreamvm test --sim` runs, or a VM whose clock is not yet real
/// time), whose schedule a job finishing on wall-clock time would make
/// nondeterministic. A full worker queue raises `system_limit`, and a
/// panicking job raises `error:rust_panic` in the caller.
///
/// Starting a job changes state before the trap to the park, so the native
/// function that calls this must be marked
/// [`dreamvm_core_bif::CoreBifParksCaller`] to keep it out of the JIT's
/// fast probe, which may discard a trap and run the function again. Whatever
/// `job` owns is dropped without `finish` when the caller exits first or the
/// pool refuses the job, so a job that holds shared state releases it in its
/// own `Drop`.
#[doc(hidden)]
pub fn run_dirty_job<'ctx, 'call, 'vm, T: Send + 'static>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    schedule: TypedDirtySchedule,
    job: impl FnOnce() -> T + Send + 'static,
    finish: DirtyJobFinish<T>,
) -> BifRet<'call> {
    let vm_opt = match env.self_pid.as_pid() {
        Some(_) => DIRTY_VM_WAKERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&env.resources.table_id())
            .cloned(),
        None => None,
    };
    let Some(vm) = vm_opt else {
        let output = job();
        return finish(env, args, output);
    };
    let job_id = next_dirty_job_id();
    let Some(job_word) = i64::try_from(job_id).ok().and_then(RawWord::try_from_i64) else {
        return BifRet::err(BifErr::SystemLimit);
    };
    let run: Box<dyn FnOnce() -> Box<dyn FinishDirtyJob> + Send> = Box::new(move || {
        Box::new(JobOutput {
            output: job(),
            finish,
        })
    });
    vm.in_flight
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(env.self_pid)
        .or_default()
        .insert(
            job_id,
            DirtyCallSlot::Pending(NativeDirtyJob { schedule, run }),
        );
    // The park submits the job on its first entry, so a job cannot finish
    // before its caller parks.
    let raw_args: Vec<RawWord> = args.iter().map(|v| v.raw()).collect();
    let args_tuple = alloc_tuple_in_heap(&mut env.ctx.heap, &raw_args);
    trap_to(
        DIRTY_TYPED_PARK_MOD,
        DIRTY_TYPED_PARK_FUN,
        &[RawWord::small(0), job_word, args_tuple],
    )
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

    let res_key = env.resources.table_id();
    let has_vm_waker = DIRTY_VM_WAKERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains_key(&res_key);

    if has_vm_waker && env.self_pid.as_pid().is_some() {
        // Trap into `__dreamvm_dirty_typed_park:await_slot/3`, which submits the
        // job on its first entry and re-runs on wake. Both identities travel as small immediates, so publish them in the
        // checked signed immediate domain rather than an unchecked cast.
        let job_id = next_dirty_job_id();
        let (Some(callsite_id), Some(job_id)) = (
            i64::try_from(callsite_id)
                .ok()
                .and_then(RawWord::try_from_i64),
            i64::try_from(job_id).ok().and_then(RawWord::try_from_i64),
        ) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        let raw_args: Vec<RawWord> = args.iter().map(|v| v.raw()).collect();
        let built_tup = alloc_tuple_in_heap(&mut env.ctx.heap, &raw_args);
        return trap_to(
            DIRTY_TYPED_PARK_MOD,
            DIRTY_TYPED_PARK_FUN,
            &[callsite_id, job_id, built_tup],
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
        let Ok(s) = DetachedTermSlab::from_heap(&env.ctx.heap, a.raw()) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        slabs.push(s);
    }
    let atoms_arc = copy_atom_table_for_standalone(env.atoms);
    let res_arc = Arc::new(env.resources.clone());
    let atoms_bg = Arc::clone(&atoms_arc);
    let res_bg = Arc::clone(&res_arc);
    let worker = entry.worker;
    let pair = Arc::new((Mutex::new(None::<DirtyWorkerResult>), Condvar::new()));
    let pair_bg = Arc::clone(&pair);
    if let Err(refused_job) = pool.try_submit(Box::new(move || {
        let _caught = CaughtDispatch::new();
        let outcome = run_dirty_worker_contained(worker, &slabs, &atoms_bg, &res_bg);
        *pair_bg
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
        pair_bg.1.notify_one();
        catch_and_discard(move || drop(slabs));
    })) {
        let _caught = CaughtDispatch::new();
        catch_and_discard(move || drop(refused_job));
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
            let local_info = env.atoms.node_table().and_then(NodeIdentityTable::local);
            let mut sink =
                BifCtxSink::new(env.ctx, env.atoms).with_shared_cold_table(env.resources);
            if let Some(nodes) = env.atoms.node_table() {
                sink = sink.with_node_table(nodes);
            }
            if let Some((ref local_name, creation)) = local_info {
                sink = sink.with_local_node(local_name.as_str(), creation);
            }
            match write_foreign_slab_to_sink(&slab, src_atoms, src_resources, &mut sink) {
                Ok(raw) => BifRet::ok(BifVal::from_raw_unchecked_call(raw)),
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
    use std::sync::mpsc;
    use std::time::Duration;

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
        env.resources = resources;
        env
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
        let entry_a = DIRTY_VM_WAKERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
            .expect("first registration");
        let pid = RawWord::small(7);
        let job_id = 41_u64;
        entry_a
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                pid,
                HashMap::from([(
                    job_id,
                    DirtyCallSlot::Finished(DirtyWorkerResult::Outcome(DirtyTypedOutcome::Err(
                        BifErr::BadArg,
                    ))),
                )]),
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
            let wakers = DIRTY_VM_WAKERS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current = wakers
                .get(&key)
                .expect("original registration must stay live");
            assert!(Arc::ptr_eq(current, &entry_a));
        }

        // The parked continuation must consume the existing finished result
        // without resubmitting the job, and prune the now-empty PID bucket.
        let mut region = RegionOwner::with_capacity(4096, 256);
        let (err_code, _) = region
            .with_bif_ctx(|ctx| {
                let mut env = make_env_with_resources(ctx, pid, &atoms, &resources);
                let args = [
                    BifVal::from_raw_unchecked_call(RawWord::small(callsite as i64)),
                    BifVal::from_raw_unchecked_call(RawWord::small(job_id as i64)),
                    BifVal::from_raw_unchecked_call(RawWord::NIL),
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
        assert!(
            entry_a
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty(),
            "consuming the last finished slot must prune the empty PID bucket"
        );

        drop(guard_a);
        assert!(
            DIRTY_VM_WAKERS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&key)
                .is_none(),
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
        let entry = DIRTY_VM_WAKERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
            .expect("registered");
        let pid_a = RawWord::small(11);
        let pid_b = RawWord::small(22);
        let pid_c = RawWord::small(33);
        {
            let mut map = entry
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.insert(
                pid_a,
                HashMap::from([
                    (1_u64, DirtyCallSlot::Running),
                    (
                        2_u64,
                        DirtyCallSlot::Finished(DirtyWorkerResult::Outcome(
                            DirtyTypedOutcome::Err(BifErr::BadArg),
                        )),
                    ),
                ]),
            );
            map.insert(
                pid_b,
                HashMap::from([
                    (10_u64, DirtyCallSlot::Running),
                    (
                        20_u64,
                        DirtyCallSlot::Finished(DirtyWorkerResult::Outcome(
                            DirtyTypedOutcome::Err(BifErr::SystemLimit),
                        )),
                    ),
                ]),
            );
            map.insert(pid_c, HashMap::from([(30_u64, DirtyCallSlot::Running)]));
        }

        on_actor_exit_dirty_bif(key, pid_a);

        let remaining = entry
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            !remaining.contains_key(&pid_a),
            "exiting pid bucket must be removed"
        );
        assert_eq!(remaining.len(), 2, "other pid buckets must remain");
        let b_slots = remaining.get(&pid_b).expect("pid_b bucket intact");
        assert!(matches!(b_slots.get(&10), Some(DirtyCallSlot::Running)));
        assert!(matches!(
            b_slots.get(&20),
            Some(DirtyCallSlot::Finished(DirtyWorkerResult::Outcome(
                DirtyTypedOutcome::Err(BifErr::SystemLimit)
            )))
        ));
        let c_slots = remaining.get(&pid_c).expect("pid_c bucket intact");
        assert!(matches!(c_slots.get(&30), Some(DirtyCallSlot::Running)));
        drop(remaining);
        assert_eq!(in_flight_dirty_bif_count(key), 3);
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
        let vm = DIRTY_VM_WAKERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
            .expect("registered");
        let pid = RawWord::small(99);
        let mut region = RegionOwner::with_capacity(4096, 256);
        let (parked_err, _) = region
            .with_bif_ctx(|ctx| {
                let mut env = make_env_with_resources(ctx, pid, &atoms, &resources);
                let args = [
                    BifVal::from_raw_unchecked_call(RawWord::small(callsite as i64)),
                    BifVal::from_raw_unchecked_call(RawWord::small(1)),
                    BifVal::from_raw_unchecked_call(RawWord::NIL),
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
        assert!(
            vm.in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty(),
            "refused parked submission must prune empty PID bucket"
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
        let vm = DIRTY_VM_WAKERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
            .expect("registered");
        let pid = RawWord::small(77);
        let job_id = 777_i64;
        let mut region = RegionOwner::with_capacity(4096, 256);

        // First call submits and parks on AwaitDirty.
        let (first_cold, _) = region
            .with_bif_ctx(|ctx| {
                let mut env = make_env_with_resources(ctx, pid, &atoms, &resources);
                let args = [
                    BifVal::from_raw_unchecked_call(RawWord::small(callsite as i64)),
                    BifVal::from_raw_unchecked_call(RawWord::small(job_id)),
                    BifVal::from_raw_unchecked_call(RawWord::NIL),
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

        // Second call materializes error:rust_panic and prunes the empty PID bucket.
        let ((second_cold, raises_rust_panic), _) = region
            .with_bif_ctx(|ctx| {
                let mut env = make_env_with_resources(ctx, pid, &atoms, &resources);
                let args = [
                    BifVal::from_raw_unchecked_call(RawWord::small(callsite as i64)),
                    BifVal::from_raw_unchecked_call(RawWord::small(job_id)),
                    BifVal::from_raw_unchecked_call(RawWord::NIL),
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
        assert!(
            vm.in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty(),
            "empty PID bucket must be pruned after consuming Finished"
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
        let base = args[0].raw().as_small().expect("small argument");
        BifRet::ok(BifVal::from_raw_unchecked_call(RawWord::small(
            base + output,
        )))
    }

    fn pending_job(run: impl FnOnce() -> i64 + Send + 'static) -> DirtyCallSlot {
        DirtyCallSlot::Pending(NativeDirtyJob {
            schedule: TypedDirtySchedule::Io,
            run: Box::new(move || {
                Box::new(JobOutput {
                    output: run(),
                    finish: finish_sum,
                })
            }),
        })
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
                    BifVal::from_raw_unchecked_call(RawWord::small(0)),
                    BifVal::from_raw_unchecked_call(RawWord::small(job_id)),
                    BifVal::from_raw_unchecked_call(tuple),
                ];
                let ret = dirty_typed_park_await_slot(&mut env, &args);
                if ret.is_cold_outcome() {
                    let stash = take_pending_cold_outcome();
                    assert!(matches!(stash.as_deref(), Some(BifColdOutcome::AwaitDirty)));
                    return None;
                }
                Some(ret.into_result().map(|v| v.raw()).map_err(|e| e as u8))
            })
            .expect("bif ctx");
        out
    }

    #[test]
    fn a_native_job_runs_once_its_caller_parks_and_finishes_on_resumption() {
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
        let vm = DIRTY_VM_WAKERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
            .expect("registered");
        let pid = RawWord::small(51);
        let job_id = 5_100_i64;
        let (ran_tx, ran_rx) = mpsc::channel();
        vm.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(pid)
            .or_default()
            .insert(
                job_id as u64,
                pending_job(move || {
                    let _ = ran_tx.send(std::thread::current().name().map(str::to_owned));
                    40
                }),
            );
        assert!(
            ran_rx.try_recv().is_err(),
            "a pending job waits for its caller to park"
        );

        let mut region = RegionOwner::with_capacity(4096, 256);
        assert_eq!(
            await_native_job(&mut region, pid, job_id, 2, &atoms, &resources),
            None,
            "the first entry submits the job and parks"
        );
        let worker = ran_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("job ran");
        assert!(
            worker.is_some_and(|name| name.starts_with("dream-typed-dirty-io")),
            "the job runs on the dirty I/O pool"
        );
        assert_eq!(woke_rx.recv_timeout(Duration::from_secs(5)), Ok(pid));

        assert_eq!(
            await_native_job(&mut region, pid, job_id, 2, &atoms, &resources),
            Some(Ok(RawWord::small(42))),
            "the resumed caller finishes with the job's output and its own arguments"
        );
        assert_eq!(in_flight_dirty_bif_count(key), 0);
    }

    #[test]
    fn an_exiting_caller_drops_its_pending_native_job() {
        struct DropFlag(Arc<AtomicUsize>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let resources = Arc::new(SharedColdResourceTable::new());
        let key = resources.table_id();
        let _guard = register_dirty_bif_waker(key, atoms, resources, test_waker(), Arc::default());
        let vm = DIRTY_VM_WAKERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned()
            .expect("registered");
        let pid = RawWord::small(52);
        let dropped = Arc::new(AtomicUsize::new(0));
        let held = DropFlag(Arc::clone(&dropped));
        vm.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(pid)
            .or_default()
            .insert(
                1,
                pending_job(move || {
                    drop(held);
                    0
                }),
            );

        on_actor_exit_dirty_bif(key, pid);

        assert_eq!(
            dropped.load(Ordering::SeqCst),
            1,
            "what the job held is released"
        );
        assert_eq!(in_flight_dirty_bif_count(key), 0);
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
                let args = [BifVal::from_raw_unchecked_call(RawWord::small(1))];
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
                ret.into_result().map(|v| v.raw()).ok()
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
}
