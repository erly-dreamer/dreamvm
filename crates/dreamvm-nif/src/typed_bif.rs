//! Zero-ceremony `#[bif(typed)]` runtime helpers: zero-alloc `TurnDecoder` argument
//! projection, autoref return lowering (`BeamEncode`, `Result<T, E>`, `CallbackResult<T>`,
//! `BifRet<'call>`), and `SPACE_DETACHED` `dirty_cpu` / `dirty_io` worker-pool offload.

use core::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Condvar, LazyLock, Mutex, OnceLock, RwLock};

use dreamvm_core_bif::compat_v1_shim::{
    CompatBifArgs, CompatNativeCall, CompatOutcome, await_dirty_bif_ret, dispatch_stateless_v1,
};
use dreamvm_core_bif::nif_rustler_bridge::{DetachedTermSlab, ResourceTableRef};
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
        let removed = DIRTY_VM_WAKERS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.resources_key);
        if let Some(vm) = removed {
            let drained: Vec<DirtyCallSlot> = vm
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .drain()
                .map(|(_, slot)| slot)
                .collect();
            if !drained.is_empty() {
                let _caught = CaughtDispatch::new();
                drop(drained);
                let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
                    &vm.resources,
                );
            }
        }
    }
}

/// Register a per-VM `dirty_done` signal waker keyed by `resources.table_id()`.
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
    let mut extracted = Vec::new();
    {
        let mut map = vm
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dead_keys: Vec<(RawWord, u64)> = map
            .keys()
            .filter(|(pid, _)| *pid == dead_pid)
            .copied()
            .collect();
        for k in dead_keys {
            if let Some(slot) = map.remove(&k) {
                extracted.push(slot);
            }
        }
    }
    if !extracted.is_empty() {
        let _caught = CaughtDispatch::new();
        drop(extracted);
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
            .len()
    })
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

/// Synthetic NIF-stub module name used to park `#[bif(typed, schedule = "dirty_...")]` callers
/// on `DIRTY_NIF_WAIT_TRAP` without blocking BEAM scheduler threads.
#[doc(hidden)]
pub const DIRTY_TYPED_PARK_MOD: &str = "__dreamvm_dirty_typed_park";

/// Synthetic NIF-stub function name (`arity = 3`: `(callsite_id, job_id, args_tuple)`).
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

fn trap_to_dirty_park_v1<'c>(
    call: &mut CompatNativeCall<'c>,
    bif_args: CompatBifArgs<'c>,
) -> CompatOutcome<'c> {
    let (Some(cid), Some(jid)) = (bif_args.raw_arg(0), bif_args.raw_arg(1)) else {
        return call.badarg();
    };
    let mut cur = call.begin_young_cursor();
    if cur.begin_tuple().is_err() {
        return CompatOutcome::from_bif_err(BifErr::SystemLimit);
    }
    for idx in 2..bif_args.len() {
        if cur.write_arg(bif_args, idx).is_err() {
            return CompatOutcome::from_bif_err(BifErr::SystemLimit);
        }
    }
    if cur.end_tuple().is_err() {
        return CompatOutcome::from_bif_err(BifErr::SystemLimit);
    }
    let Ok(built_tup) = cur.finish() else {
        return CompatOutcome::from_bif_err(BifErr::SystemLimit);
    };
    call.trap_to(
        DIRTY_TYPED_PARK_MOD,
        DIRTY_TYPED_PARK_FUN,
        &[cid.raw(), jid.raw(), built_tup.raw()],
    )
}

/// Private `nif_start` continuation (`__dreamvm_dirty_typed_park:await_slot/3`) that submits
/// the detached dirty job on first entry, parks the caller on `AwaitDirty`, and materializes
/// the `SPACE_DETACHED` outcome when `SignalEnvelope::DirtyNifDone` wakes the actor.
fn dirty_typed_park_await_slot<'ctx, 'call, 'vm>(
    env: &mut CoreBifEnv<'ctx, 'call, 'vm>,
    args: &[BifVal<'call>],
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
    let Some(entry) = lookup_dirty_callsite(callsite_id) else {
        return BifRet::err(BifErr::BadArg);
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

    let key = (env.self_pid, job_id);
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
        return materialize_dirty_outcome(outcome, &vm.atoms, &vm.resources, env);
    }

    let mut slabs = Vec::with_capacity(entry.expected_arity);
    if entry.expected_arity > 0 {
        let tup_raw = args[2].raw();
        let elem_words: Option<Vec<RawWord>> = env
            .ctx
            .heap
            .object_tail(tup_raw, TAG_TUPLE)
            .and_then(|tail| {
                let &hdr = tail.first()?;
                if (hdr.0 & HDR_SUBTAG_MASK) != HDR_TUPLE {
                    return None;
                }
                let arity = RawWord::header_payload(hdr.0);
                if arity != entry.expected_arity {
                    return None;
                }
                Some(tail.get(1..1 + arity)?.to_vec())
            });
        let Some(elem_words) = elem_words else {
            vm.in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key);
            return BifRet::err(BifErr::BadArg);
        };
        for raw in elem_words {
            match DetachedTermSlab::from_heap(&env.ctx.heap, raw) {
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
    }

    let caller = env.self_pid;
    let worker = entry.worker;
    pool_for(entry.schedule).submit(Box::new(move || {
        let _caught = CaughtDispatch::new();
        let outcome = match catch_unwind(AssertUnwindSafe(|| {
            worker(&slabs, &vm.atoms, &vm.resources)
        })) {
            Ok(out) => out,
            Err(_) => DirtyTypedOutcome::Err(BifErr::BadArg),
        };
        let unclaimed = {
            let mut map = vm
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(slot @ DirtyCallSlot::Running) = map.get_mut(&key) {
                *slot = DirtyCallSlot::Finished(outcome);
                None
            } else {
                Some(outcome)
            }
        };
        if let Some(dropped_out) = unclaimed {
            drop(dropped_out);
            let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
                &vm.resources,
            );
            return;
        }
        if !(vm.wake)(caller) {
            let orphan = vm
                .in_flight
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&key);
            if let Some(orphan_slot) = orphan {
                drop(orphan_slot);
                let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
                    &vm.resources,
                );
            }
        }
    }));
    await_dirty_bif_ret()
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
        // Side-effect-free export trap into `__dreamvm_dirty_typed_park:await_slot/3`,
        // safe even if Cranelift's fast BIF probe runs before the general call path.
        let job_id = next_dirty_job_id();
        let mut trap_in = Vec::with_capacity(2 + args.len());
        trap_in.push(BifVal::small(callsite_id as i64));
        trap_in.push(BifVal::small(job_id as i64));
        trap_in.extend_from_slice(args);
        return dispatch_stateless_v1(
            env.ctx,
            env.atoms,
            ResourceTableRef::None,
            Some(env.self_pid),
            &trap_in,
            None,
            trap_to_dirty_park_v1,
        );
    }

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
    let pair = Arc::new((Mutex::new(None::<DirtyTypedOutcome>), Condvar::new()));
    let pair_bg = Arc::clone(&pair);
    pool_for(entry.schedule).submit(Box::new(move || {
        let _caught = CaughtDispatch::new();
        let outcome = match catch_unwind(AssertUnwindSafe(|| worker(&slabs, &atoms_bg, &res_bg))) {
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
    outcome: DirtyTypedOutcome,
    src_atoms: &AtomTable,
    src_resources: &SharedColdResourceTable,
    env: &mut CoreBifEnv<'_, 'call, '_>,
) -> BifRet<'call> {
    match outcome {
        DirtyTypedOutcome::Value(slab) => {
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
        DirtyTypedOutcome::Err(err) => BifRet::err(err),
    }
}
