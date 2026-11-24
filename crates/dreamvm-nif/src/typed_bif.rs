//! Zero-ceremony `#[bif(typed)]` runtime helpers: zero-alloc `TurnDecoder` argument
//! projection, autoref return lowering (`BeamEncode`, `Result<T, E>`, `CallbackResult<T>`,
//! `BifRet<'call>`), and `SPACE_DETACHED` `dirty_cpu` / `dirty_io` worker-pool offload.

use core::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock};

use dreamvm_core_bif::compat_v1_shim::await_dirty_bif_ret;
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_bif::{BifErr, BifRet, BifVal, CoreBifEnv};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_word::{AtomTable, BrandWord, RawWord};
use dreamvm_resources::CaughtDispatch;

use crate::core_codec::{
    BeamDecode, BeamEncode, BifCtxSink, CoreEncodeError, TurnByteScratch, TurnDecoder,
    encode_to_detached_slab,
};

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
    let mut sink = BifCtxSink::new(env.ctx, env.atoms).with_shared_cold_table(env.resources);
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
            Ok(val) => {
                match encode_to_detached_slab(&val, Arc::clone(atoms), Some(Arc::clone(resources)))
                {
                    Ok(slab) => DirtyTypedOutcome::Value(slab),
                    Err(e) => DirtyTypedOutcome::Err(e.into_bif_err()),
                }
            }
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
        match encode_to_detached_slab(&val, Arc::clone(atoms), Some(Arc::clone(resources))) {
            Ok(slab) => DirtyTypedOutcome::Value(slab),
            Err(e) => DirtyTypedOutcome::Err(e.into_bif_err()),
        }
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
    slab.with_turn_read(&[], |read, root| {
        let dec = TurnDecoder::new(read, atoms, &scratch)
            .with_shared_cold_table(resources)
            .with_vm_arcs(atoms, Some(resources), None);
        T::decode_beam(&dec, root).map_err(|_| BifErr::BadArg)
    })
}

enum DirtyCallSlot {
    Running,
    Finished(DirtyTypedOutcome),
}

struct RegisteredDirtyVm {
    atoms: Arc<AtomTable>,
    resources: Arc<SharedColdResourceTable>,
    wake: Arc<dyn Fn(RawWord) -> bool + Send + Sync>,
    in_flight: Mutex<HashMap<(RawWord, u64), DirtyCallSlot>>,
}

static DIRTY_VM_WAKERS: LazyLock<Mutex<HashMap<usize, Arc<RegisteredDirtyVm>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// RAII guard unregistering a VM's dirty `#[bif(typed)]` waker on teardown.
pub struct DirtyBifWakerGuard {
    resources_key: usize,
}

impl Drop for DirtyBifWakerGuard {
    fn drop(&mut self) {
        DIRTY_VM_WAKERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.resources_key);
    }
}

/// Register a per-VM `dirty_done` signal waker keyed by `Arc::as_ptr(&resources) as usize`.
#[must_use]
pub fn register_dirty_bif_waker(
    resources_key: usize,
    atoms: Arc<AtomTable>,
    resources: Arc<SharedColdResourceTable>,
    wake: Arc<dyn Fn(RawWord) -> bool + Send + Sync>,
) -> DirtyBifWakerGuard {
    let entry = Arc::new(RegisteredDirtyVm {
        atoms,
        resources,
        wake,
        in_flight: Mutex::new(HashMap::new()),
    });
    DIRTY_VM_WAKERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(resources_key, entry);
    DirtyBifWakerGuard { resources_key }
}

type DirtyJob = Box<dyn FnOnce() + Send + 'static>;

struct DirtyPoolState {
    queue: Mutex<VecDeque<DirtyJob>>,
    ready: Condvar,
}

struct DirtyPool {
    state: Arc<DirtyPoolState>,
}

impl DirtyPool {
    fn new(prefix: &'static str, workers: usize) -> Self {
        let state = Arc::new(DirtyPoolState {
            queue: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
        });
        for idx in 0..workers {
            let st = Arc::clone(&state);
            std::thread::Builder::new()
                .name(format!("{prefix}-{idx}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let mut q = st
                                .queue
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            while q.is_empty() {
                                q = st
                                    .ready
                                    .wait(q)
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                            }
                            q.pop_front()
                        };
                        if let Some(job) = job {
                            let _ = catch_unwind(AssertUnwindSafe(job));
                        }
                    }
                })
                .expect("spawning typed dirty BIF worker succeeded");
        }
        Self { state }
    }

    fn submit(&self, job: DirtyJob) {
        let mut q = self
            .state
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.push_back(job);
        drop(q);
        self.state.ready.notify_one();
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
            DirtyPool::new("dream-typed-dirty-cpu", n)
        }),
        TypedDirtySchedule::Io => {
            TYPED_DIRTY_IO.get_or_init(|| DirtyPool::new("dream-typed-dirty-io", 16))
        }
    }
}

/// Mint a unique static callsite ID for a `#[bif(typed, schedule = "dirty_...")]` shim.
#[doc(hidden)]
pub fn next_dirty_callsite_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Execute `worker` on the `dirty_cpu` or `dirty_io` worker pool via `SPACE_DETACHED`
/// slabs, parking the calling BEAM actor with `AwaitDirty` when a VM waker is attached
/// and running to completion on the dirty pool when invoked standalone.
#[doc(hidden)]
pub fn run_typed_dirty_bif<'ctx, 'call, 'vm, F>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
    expected_arity: usize,
    callsite_id: u64,
    schedule: TypedDirtySchedule,
    worker: F,
) -> BifRet<'call>
where
    F: FnOnce(
            &[DetachedTermSlab],
            &Arc<AtomTable>,
            &Arc<SharedColdResourceTable>,
        ) -> DirtyTypedOutcome
        + Send
        + 'static,
{
    if args.len() != expected_arity {
        return BifRet::err(BifErr::BadArity);
    }

    let res_key = core::ptr::from_ref::<SharedColdResourceTable>(env.resources) as usize;
    let vm_opt = DIRTY_VM_WAKERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&res_key)
        .cloned();

    if let Some(vm) = vm_opt
        && env.self_pid.as_pid().is_some()
    {
        let key = (env.self_pid, callsite_id);
        let ready_outcome = {
            let mut map = vm
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match map.remove(&key) {
                Some(DirtyCallSlot::Finished(out)) => Some(out),
                Some(DirtyCallSlot::Running) => {
                    map.insert(key, DirtyCallSlot::Running);
                    return await_dirty_bif_ret();
                }
                None => {
                    map.insert(key, DirtyCallSlot::Running);
                    None
                }
            }
        };

        if let Some(outcome) = ready_outcome {
            return materialize_dirty_outcome(outcome, env);
        }

        let mut slabs = Vec::with_capacity(args.len());
        for a in args {
            match DetachedTermSlab::from_heap(&env.ctx.heap, a.raw()) {
                Ok(s) => slabs.push(s),
                Err(_) => {
                    vm.in_flight
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .remove(&key);
                    return BifRet::err(BifErr::SystemLimit);
                }
            }
        }

        let caller = env.self_pid;
        let pool = pool_for(schedule);
        pool.submit(Box::new(move || {
            let _caught = CaughtDispatch::new();
            let outcome = match catch_unwind(AssertUnwindSafe(|| {
                worker(&slabs, &vm.atoms, &vm.resources)
            })) {
                Ok(out) => out,
                Err(_) => DirtyTypedOutcome::Err(BifErr::BadArg),
            };
            let should_wake = {
                let mut map = vm
                    .in_flight
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(slot @ DirtyCallSlot::Running) = map.get_mut(&key) {
                    *slot = DirtyCallSlot::Finished(outcome);
                    true
                } else {
                    false
                }
            };
            if should_wake {
                let _ = (vm.wake)(caller);
            }
        }));
        return await_dirty_bif_ret();
    }

    // Standalone / stepped-simulation fallback: detach args into `SPACE_DETACHED`,
    // run on the dirty pool thread, and copy the result back onto `env.ctx.heap`.
    let mut slabs = Vec::with_capacity(args.len());
    for a in args {
        let Ok(s) = DetachedTermSlab::from_heap(&env.ctx.heap, a.raw()) else {
            return BifRet::err(BifErr::SystemLimit);
        };
        slabs.push(s);
    }
    // Clone the caller's atom table snapshot for standalone execution.
    let atoms_arc = copy_atom_table_for_standalone(env.atoms);
    let res_arc = Arc::new(SharedColdResourceTable::new());
    let pair = Arc::new((Mutex::new(None::<DirtyTypedOutcome>), Condvar::new()));
    let pair_bg = Arc::clone(&pair);
    pool_for(schedule).submit(Box::new(move || {
        let _caught = CaughtDispatch::new();
        let outcome = match catch_unwind(AssertUnwindSafe(|| worker(&slabs, &atoms_arc, &res_arc)))
        {
            Ok(out) => out,
            Err(_) => DirtyTypedOutcome::Err(BifErr::BadArg),
        };
        *pair_bg
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
        pair_bg.1.notify_one();
    }));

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
    materialize_dirty_outcome(outcome, env)
}

fn copy_atom_table_for_standalone(src: &AtomTable) -> Arc<AtomTable> {
    let dst = AtomTable::with_bootstrap();
    let total = src.len();
    for id in 0..total as u32 {
        if let Some(name) = src.resolve(id) {
            let _ = dst.intern(&name);
        }
    }
    Arc::new(dst)
}

fn materialize_dirty_outcome<'call>(
    outcome: DirtyTypedOutcome,
    env: &mut CoreBifEnv<'_, 'call, '_>,
) -> BifRet<'call> {
    match outcome {
        DirtyTypedOutcome::Value(slab) => match slab.copy_into_heap(&mut env.ctx.heap) {
            Ok(raw) => BifRet::ok(BifVal::from_raw_unchecked_call(raw)),
            Err(_) => BifRet::err(BifErr::SystemLimit),
        },
        DirtyTypedOutcome::Err(err) => BifRet::err(err),
    }
}
