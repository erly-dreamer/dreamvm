//! Unified Next-Gen VM (`CoreVm` / `CoreVmBuilder` / `CoreNode`) and all 5
//! same-PID polyglot Rust process homes (`CoreAsyncCtx`, `CoreThreadCtx`,
//! `CoreFiberCtx`, `CoreTypedService`, and `CoreNode::with_process`).

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dreamvm_core_actor::{
    ALIAS_REF_FLAG, AsyncHandle, DetachedTerm, FiberCoroutine, FiberCtx, FiberStep, MigrationError,
    PendingRequest, PidSlotDirectory, ProcessEffect, ScopedProcessCtx, ServiceHomeObj, ThreadCtx,
    ThreadTierPool, alloc_kernel_ref_id, alloc_local_ref_on_owner,
};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
#[cfg(feature = "beam")]
use dreamvm_core_bif::nif_rustler_bridge::{
    CoreVmRustlerCallbacks, CoreVmRustlerLease, attach_core_rustler_vm,
};
#[cfg(feature = "beam")]
use dreamvm_core_code::{
    CodeModule, CodePath, CodeServer, EmbeddedFileType,
    beam_loader::{BeamLoadError, load_beam_module},
};
#[cfg(feature = "beam")]
use dreamvm_core_exec::cluster::{MultiSchedulerPool, SimCluster};
use dreamvm_core_heap::binary::alloc_binary_raw;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::{RegionOwner, ensure_proc_vec_space};
use dreamvm_core_word::erly_bridge::{
    erly_pid_to_local_raw_word, local_raw_word_to_erly_pid, resolve_erly_atom,
};
use dreamvm_core_word::{
    ATOM_DOWN, ATOM_FALSE, ATOM_NORMAL, ATOM_OK, ATOM_TRUE, AtomTable, HDR_LOCAL_REF,
    HDR_SUBTAG_MASK, HDR_TUPLE, NodeIdentityTable, RawWord, SPACE_YOUNG, TAG_BOXED, TAG_TUPLE,
};
use dreamvm_fiber::{
    FiberBuild, FiberCallError, FiberDesire, FiberDest, FiberExit, FiberHostContext, FiberResume,
    FiberSendError, FiberStepOutcome, FiberTerminal, FiberTimerProvider, PinnedCoroutine,
};
use dreamvm_nif::ExceptionClass;
use dreamvm_nif::core_codec::{
    BeamDecode as NifBeamDecode, BeamEncode as NifBeamEncode, CoreDecodeError, CoreEncodeError,
    OwnedTerm,
};
use dreamvm_resources::core_resource::{CorePid, CoreResourceOwner, CoreResourceOwnerRegistry};
use dreamvm_resources::env_store::EnvStore;
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};

use crate::core_host::gen_server::{
    CoreDeferredReply, CoreTypedService, CoreTypedServiceAdapter, decode_nif_on_owner,
    encode_nif_on_owner,
};
use crate::core_host::native_pool::NativeActorPool;
use crate::errors::{CallError, SendError, WaitError};
use crate::sdk::EvalError;

/// Encodes any `dreamvm_nif::core_codec::BeamEncode` value into an actor-transferable
/// [`DetachedTerm`].
pub fn encode_to_detached<T: NifBeamEncode>(
    val: &T,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
) -> Result<DetachedTerm, CoreEncodeError> {
    let mut temp = RegionOwner::with_capacity(16, 8);
    let root = encode_nif_on_owner(val, &mut temp, atoms, resources)?;
    Ok(DetachedTerm::from_owner(&mut temp, root))
}

/// Decodes `T` from a [`DetachedTerm`] using `atoms` and optional `resources`.
pub fn decode_from_detached<T>(
    det: &DetachedTerm,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
) -> Result<T, CoreDecodeError>
where
    T: for<'turn> NifBeamDecode<'turn>,
{
    let mut temp = RegionOwner::with_capacity(16, 8);
    let root = det.materialize_into(&mut temp);
    decode_nif_on_owner(&temp, root, atoms, resources)
}

#[inline]
fn lookup_atom_existing(atoms: &AtomTable, name: &str) -> Option<u32> {
    atoms.with_read_slice(|slice| {
        slice
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(idx, s)| (s == name).then_some(idx as u32))
    })
}

#[inline]
fn duration_to_ms_ceil(dur: Duration) -> u64 {
    let ms = dur.as_millis();
    let rem_nanos = dur.subsec_nanos() % 1_000_000;
    let rounded = if rem_nanos > 0 { ms + 1 } else { ms };
    u64::try_from(rounded).unwrap_or(u64::MAX)
}

struct OwnerDownOnDrop {
    owners: Arc<CoreResourceOwnerRegistry>,
    pid: CorePid,
}

impl Drop for OwnerDownOnDrop {
    fn drop(&mut self) {
        let _ = self.owners.fire_owner_down(self.pid);
    }
}

// ============================================================================
// Errors
// ============================================================================

/// Boot failure when constructing a [`CoreVm`].
#[derive(Debug, thiserror::Error)]
pub enum CoreBootError {
    /// Invalid node name (exceeds OTP's 255-character atom cap).
    #[error("invalid node name '{0}'")]
    InvalidNodeName(String),
    /// The VM's own Tokio runtime could not start.
    #[error("Tokio runtime failed to start: {0}")]
    TokioRuntime(#[source] std::io::Error),
    /// `.beam` module failed validation or translation during boot (`feature = "beam"`).
    #[cfg(feature = "beam")]
    #[error("failed to load .beam module: {0:?}")]
    BeamLoad(BeamLoadError),
}

/// Outcome of [`CoreVm::stop`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CoreShutdownOutcome {
    /// All live actors finished within the shutdown drain timeout.
    Drained,
    /// Drain deadline elapsed before all actors exited; workers were joined cleanly.
    TimedOut,
    /// BEAM code stopped the VM with `init:stop/1` (or `halt/1` through it);
    /// processes stopped at once, as OTP's halt does.
    Halted {
        /// The halt status.
        status: i32,
    },
}

/// Errors produced by [`CoreAsyncCtx::recv_timeout`] and [`CoreThreadCtx::recv`].
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
pub enum CoreRecvTimeoutError {
    /// Deadline elapsed before a message arrived.
    #[error("receive timed out")]
    Timeout,
    /// Actor was killed or VM shut down while waiting.
    #[error("actor mailbox closed")]
    Closed,
    /// Received term failed `BeamDecode`.
    #[error("decode error: {0}")]
    Decode(CoreDecodeError),
}

/// Errors produced by spawning a polyglot process or service.
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
pub enum CoreSpawnError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Requested registered name is invalid (`undefined`) or already bound.
    #[error("name registration failed for '{0}'")]
    NameRegistrationFailed(String),
    /// `ThreadTierPool` ceiling reached and permit acquisition timed out.
    #[error("OS thread tier pool exhausted (system_limit)")]
    ThreadPoolExhausted,
    /// The VM is at its process limit (`+P`).
    #[error("process limit reached (system_limit)")]
    ProcessLimitReached,
    /// `CoreTypedService::init` returned `Err(reason)`.
    #[error("service initialization failed: {0}")]
    InitFailed(String),
}

impl CoreSpawnError {
    /// A pool's refusal to spawn a process that would be registered as `name`.
    fn refused(refusal: dreamvm_core_actor::SpawnRefusal, name: Option<&str>) -> Self {
        match refusal {
            dreamvm_core_actor::SpawnRefusal::ProcessLimit => Self::ProcessLimitReached,
            dreamvm_core_actor::SpawnRefusal::ThreadPoolExhausted => Self::ThreadPoolExhausted,
            dreamvm_core_actor::SpawnRefusal::NameTaken => {
                Self::NameRegistrationFailed(name.unwrap_or_default().to_owned())
            }
        }
    }
}

/// Errors produced by `CoreProcessCtx::register`.
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
pub enum CoreRegisterError {
    /// Reserved atom `undefined` cannot be registered.
    #[error("cannot register reserved atom 'undefined'")]
    InvalidName,
    /// Name is already bound or process already owns a name.
    #[error("name '{0}' is already registered or process already has a name")]
    Conflict(String),
}

// ============================================================================
// Destinations & Process Handles
// ============================================================================

/// Destination accepted by `send` and `call` on [`CoreNode`] and process contexts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoreDest {
    /// Direct immediate local PID `RawWord`.
    RawPid(RawWord),
    /// Canonical `erly_symbols::Pid`.
    Pid(ErlPid),
    /// Locally registered process name.
    Named(String),
}

impl From<RawWord> for CoreDest {
    fn from(w: RawWord) -> Self {
        Self::RawPid(w)
    }
}

impl From<ErlPid> for CoreDest {
    fn from(p: ErlPid) -> Self {
        Self::Pid(p)
    }
}

impl From<&ErlPid> for CoreDest {
    fn from(p: &ErlPid) -> Self {
        Self::Pid(p.clone())
    }
}

impl From<&CoreProcessHandle> for CoreDest {
    fn from(h: &CoreProcessHandle) -> Self {
        Self::RawPid(h.raw_pid)
    }
}

impl From<CoreProcessHandle> for CoreDest {
    fn from(h: CoreProcessHandle) -> Self {
        Self::RawPid(h.raw_pid)
    }
}

impl From<&str> for CoreDest {
    fn from(s: &str) -> Self {
        Self::Named(s.to_owned())
    }
}

impl From<String> for CoreDest {
    fn from(s: String) -> Self {
        Self::Named(s)
    }
}

impl From<Atom> for CoreDest {
    fn from(a: Atom) -> Self {
        Self::Named(a.as_str().to_owned())
    }
}

impl From<&Atom> for CoreDest {
    fn from(a: &Atom) -> Self {
        Self::Named(a.as_str().to_owned())
    }
}

/// Cloneable non-owning handle addressing a spawned process in a [`CoreVm`].
#[derive(Clone)]
pub struct CoreProcessHandle {
    raw_pid: RawWord,
    erly_pid: ErlPid,
    node: CoreNode,
}

impl std::fmt::Debug for CoreProcessHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreProcessHandle")
            .field("pid", &self.erly_pid)
            .finish()
    }
}

impl CoreProcessHandle {
    /// Returns the immediate `RawWord` PID.
    #[inline(always)]
    #[must_use]
    pub const fn raw_pid(&self) -> RawWord {
        self.raw_pid
    }

    /// Returns the canonical `erly_symbols::Pid`.
    #[inline(always)]
    #[must_use]
    pub const fn pid(&self) -> &ErlPid {
        &self.erly_pid
    }

    /// Returns `true` if the target process is currently alive.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.node.is_alive_raw(self.raw_pid)
    }

    /// Sends a typed `BeamEncode` message to this process.
    pub fn send<M: NifBeamEncode>(&self, msg: &M) -> Result<(), SendError> {
        self.node.send(self.raw_pid, msg)
    }

    /// Sends an OTP `$gen_cast` (`{'$gen_cast', Msg}`) to this process.
    pub fn cast<M: NifBeamEncode>(&self, msg: &M) -> Result<(), SendError> {
        self.node.cast(self.raw_pid, msg)
    }

    /// Performs a synchronous host-thread OTP `$gen_call` against this process.
    pub fn call_blocking<Req, Resp>(&self, req: &Req, timeout: Duration) -> Result<Resp, CallError>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        self.node.call_blocking(self.raw_pid, req, timeout)
    }

    /// Delivers an external exit signal (`kill` sets unconditional `SLOT_KILLED`).
    pub fn exit(&self, reason_atom: &str) -> bool {
        self.node.exit_raw(self.raw_pid, reason_atom)
    }
}

// ============================================================================
// Engine Dispatch (`MultiSchedulerPool` when `beam` vs `NativeActorPool`)
// ============================================================================

pub(crate) enum CorePoolBackend {
    #[cfg(feature = "beam")]
    Beam(Mutex<Option<MultiSchedulerPool>>),
    Native(Mutex<Option<NativeActorPool>>),
}

#[cfg(feature = "beam")]
use crate::core_host::boot_beams::{DREAMVM_BOOT_DRIVER_BEAM, DREAMVM_USER_IO_BEAM, HOST_SYS_BEAM};

struct FiberWakeInner {
    stopped: bool,
    deadlines: BinaryHeap<Reverse<(Instant, u64, u64)>>,
}

pub(crate) struct FiberWakeQueue {
    seq: AtomicU64,
    state: Mutex<FiberWakeInner>,
    cvar: Condvar,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl FiberWakeQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            seq: AtomicU64::new(1),
            state: Mutex::new(FiberWakeInner {
                stopped: false,
                deadlines: BinaryHeap::new(),
            }),
            cvar: Condvar::new(),
            worker: Mutex::new(None),
        })
    }

    pub(crate) fn schedule(
        self: &Arc<Self>,
        deadline: Instant,
        pid: RawWord,
        dir: &Arc<PidSlotDirectory>,
    ) {
        let mut w_guard = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if w_guard.is_none() {
            let q = Arc::clone(self);
            let d = Arc::clone(dir);
            let join = std::thread::Builder::new()
                .name("dream-fiber-timer".to_owned())
                .spawn(move || q.run_loop(&d))
                .expect("spawn dream-fiber-timer thread");
            *w_guard = Some(join);
        }
        drop(w_guard);

        let id = self.seq.fetch_add(1, Ordering::Relaxed);
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !g.stopped {
            g.deadlines.push(Reverse((deadline, id, pid.0)));
            self.cvar.notify_one();
        }
    }

    fn run_loop(&self, dir: &PidSlotDirectory) {
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !g.stopped {
            let now = Instant::now();
            if let Some(&Reverse((when, _, pid_raw))) = g.deadlines.peek() {
                if when <= now {
                    g.deadlines.pop();
                    drop(g);
                    let _ = dir.send_signal(
                        RawWord(pid_raw),
                        dreamvm_core_actor::SignalEnvelope::PollHome,
                    );
                    g = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                } else {
                    let wait = when.saturating_duration_since(now);
                    let (ng, _) = self
                        .cvar
                        .wait_timeout(g, wait)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    g = ng;
                }
            } else {
                g = self
                    .cvar
                    .wait(g)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
    }

    fn shutdown_and_join(&self) {
        {
            let mut g = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.stopped = true;
            g.deadlines.clear();
            self.cvar.notify_all();
        }
        if let Some(join) = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = join.join();
        }
    }
}

struct ActiveHostTimer {
    deadline: Instant,
    dest: FiberDest,
    payload: DetachedTermSlab,
    wrap_timeout_tuple: bool,
    timer_ref: ErlRef,
}

struct HostTimerInner {
    stopped: bool,
    deadlines: BinaryHeap<Reverse<(Instant, u64)>>,
    active: HashMap<u64, ActiveHostTimer>,
}

pub(crate) struct HostTimerService {
    atoms: Arc<AtomTable>,
    dir: Arc<PidSlotDirectory>,
    local_node: Atom,
    creation: Arc<AtomicU32>,
    state: Mutex<HostTimerInner>,
    cvar: Condvar,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl HostTimerService {
    fn new(
        atoms: Arc<AtomTable>,
        dir: Arc<PidSlotDirectory>,
        local_node: Atom,
        creation: Arc<AtomicU32>,
    ) -> Arc<Self> {
        Arc::new(Self {
            atoms,
            dir,
            local_node,
            creation,
            state: Mutex::new(HostTimerInner {
                stopped: false,
                deadlines: BinaryHeap::new(),
                active: HashMap::new(),
            }),
            cvar: Condvar::new(),
            worker: Mutex::new(None),
        })
    }

    fn resolve_dest(&self, dest: &FiberDest) -> Option<RawWord> {
        match dest {
            FiberDest::RawPid(raw) => self.dir.is_alive(*raw).then_some(*raw),
            FiberDest::Pid(epid) => {
                let raw = erly_pid_to_local_raw_word(
                    epid,
                    self.local_node.as_str(),
                    self.creation.load(Ordering::Acquire),
                )?;
                self.dir.is_alive(raw).then_some(raw)
            }
            FiberDest::Named(name) => {
                let atom_id = lookup_atom_existing(&self.atoms, name)?;
                self.dir.whereis_name(atom_id)
            }
        }
    }

    fn ref_key(timer_ref: &ErlRef) -> u64 {
        let ids = timer_ref.ids();
        let low = u64::from(ids.first().copied().unwrap_or(0));
        let mid = u64::from(ids.get(1).copied().unwrap_or(0));
        low | (mid << 32)
    }

    fn ensure_worker(self: &Arc<Self>) {
        let mut w_guard = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if w_guard.is_none() {
            let svc = Arc::clone(self);
            let join = std::thread::Builder::new()
                .name("dream-host-timers".to_owned())
                .spawn(move || svc.run_loop())
                .expect("spawn dream-host-timers thread");
            *w_guard = Some(join);
        }
    }

    fn deliver_fired(&self, entry: ActiveHostTimer) {
        let Some(target_raw) = self.resolve_dest(&entry.dest) else {
            return;
        };
        let mut temp = RegionOwner::with_capacity(32, 8);
        let Some(msg_w) = slab_to_raw_word_on_owner(&mut temp, &entry.payload) else {
            return;
        };
        let final_w = if entry.wrap_timeout_tuple {
            let ref_id = Self::ref_key(&entry.timer_ref);
            let ref_w = alloc_local_ref_on_owner(&mut temp, ref_id);
            let timeout_atom = self.atoms.intern("timeout");
            ensure_proc_vec_space(&mut temp.young, temp.young_top, 4);
            let idx = temp.young_top;
            temp.young[idx] = RawWord::tuple_header(3);
            temp.young[idx + 1] = RawWord::atom(timeout_atom);
            temp.young[idx + 2] = ref_w;
            temp.young[idx + 3] = msg_w;
            temp.young_top = idx + 4;
            RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
        } else {
            msg_w
        };
        let det = DetachedTerm::from_owner(&mut temp, final_w);
        let _ = self.dir.send_signal(
            target_raw,
            dreamvm_core_actor::SignalEnvelope::Message {
                from: RawWord::nil(),
                payload: det,
            },
        );
    }

    fn run_loop(&self) {
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !g.stopped {
            let now = Instant::now();
            if let Some(&Reverse((when, ref_id))) = g.deadlines.peek() {
                if when <= now {
                    g.deadlines.pop();
                    if let Some(entry) = g.active.remove(&ref_id) {
                        drop(g);
                        self.deliver_fired(entry);
                        g = self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                } else {
                    let wait = when.saturating_duration_since(now);
                    let (ng, _) = self
                        .cvar
                        .wait_timeout(g, wait)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    g = ng;
                }
            } else {
                g = self
                    .cvar
                    .wait(g)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
        }
    }

    pub(crate) fn arm_for_host(
        self: &Arc<Self>,
        dest: FiberDest,
        delay: Duration,
        payload: DetachedTermSlab,
        wrap_timeout_tuple: bool,
    ) -> Result<ErlRef, FiberSendError> {
        let ref_id = alloc_kernel_ref_id();
        let low = ref_id as u32;
        let mid = (ref_id >> 32) as u32;
        let timer_ref = ErlRef::new(
            self.local_node.clone(),
            self.creation.load(Ordering::Acquire),
            &[low, mid, 0],
        )
        .expect("3-word ErlRef");
        let ms = duration_to_ms_ceil(delay);
        let deadline = Instant::now() + Duration::from_millis(ms);

        self.ensure_worker();
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.stopped {
            return Err(FiberSendError::VmStopped);
        }
        g.active.insert(
            ref_id,
            ActiveHostTimer {
                deadline,
                dest,
                payload,
                wrap_timeout_tuple,
                timer_ref: timer_ref.clone(),
            },
        );
        g.deadlines.push(Reverse((deadline, ref_id)));
        self.cvar.notify_one();
        Ok(timer_ref)
    }

    fn shutdown_and_join(&self) {
        {
            let mut g = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.stopped = true;
            g.deadlines.clear();
            g.active.clear();
            self.cvar.notify_all();
        }
        if let Some(join) = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = join.join();
        }
    }
}

impl FiberTimerProvider for HostTimerService {
    fn arm_timer(
        &self,
        dest: FiberDest,
        delay: Duration,
        payload: DetachedTermSlab,
        wrap_timeout_tuple: bool,
    ) -> Result<ErlRef, FiberSendError> {
        // Re-wrap in temporary Arc-equivalent call path using `state` directly;
        // worker is guaranteed started before first fiber timer or lazily here.
        let ref_id = alloc_kernel_ref_id();
        let low = ref_id as u32;
        let mid = (ref_id >> 32) as u32;
        let timer_ref = ErlRef::new(
            self.local_node.clone(),
            self.creation.load(Ordering::Acquire),
            &[low, mid, 0],
        )
        .expect("3-word ErlRef");
        let ms = duration_to_ms_ceil(delay);
        let deadline = Instant::now() + Duration::from_millis(ms);
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.stopped {
            return Err(FiberSendError::VmStopped);
        }
        g.active.insert(
            ref_id,
            ActiveHostTimer {
                deadline,
                dest,
                payload,
                wrap_timeout_tuple,
                timer_ref: timer_ref.clone(),
            },
        );
        g.deadlines.push(Reverse((deadline, ref_id)));
        self.cvar.notify_one();
        Ok(timer_ref)
    }

    fn read_timer(&self, timer_ref: &ErlRef) -> Result<Option<Duration>, FiberSendError> {
        let g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.stopped {
            return Err(FiberSendError::VmStopped);
        }
        let key = Self::ref_key(timer_ref);
        let Some(entry) = g.active.get(&key) else {
            return Ok(None);
        };
        Ok(Some(
            entry.deadline.saturating_duration_since(Instant::now()),
        ))
    }

    fn cancel_timer(&self, timer_ref: &ErlRef) -> Result<Option<Duration>, FiberSendError> {
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.stopped {
            return Err(FiberSendError::VmStopped);
        }
        let key = Self::ref_key(timer_ref);
        let Some(entry) = g.active.remove(&key) else {
            return Ok(None);
        };
        Ok(Some(
            entry.deadline.saturating_duration_since(Instant::now()),
        ))
    }
}

pub(crate) struct CoreNodeInner {
    pub(crate) node_atom: Atom,
    pub(crate) node_name_obj: NodeName,
    /// Incarnation number; a distribution node can adopt EPMD's after boot.
    pub(crate) creation_cell: Arc<AtomicU32>,
    pub(crate) atoms: Arc<AtomTable>,
    pub(crate) nodes: Arc<NodeIdentityTable>,
    pub(crate) dir: Arc<PidSlotDirectory>,
    pub(crate) resources: Arc<SharedColdResourceTable>,
    pub(crate) owners: Arc<CoreResourceOwnerRegistry>,
    pub(crate) env_store: Arc<EnvStore>,
    pub(crate) thread_pool: Arc<ThreadTierPool>,
    pub(crate) thread_acquire_timeout: Duration,
    pub(crate) stopped: AtomicBool,
    pub(crate) wake_queue: Arc<FiberWakeQueue>,
    pub(crate) timers: Arc<HostTimerService>,
    /// The Tokio runtime async and thread process bodies run inside.
    pub(crate) tokio: tokio::runtime::Handle,
    /// `i64::MIN` until the VM halts itself.
    pub(crate) halt_status: std::sync::atomic::AtomicI64,
    #[cfg(feature = "beam")]
    pub(crate) code_server: Option<Arc<CodeServer>>,
    #[cfg(feature = "beam")]
    pub(crate) code_path: Option<Arc<std::sync::RwLock<CodePath>>>,
    #[cfg(feature = "beam")]
    pub(crate) rustler_lease: Mutex<Option<Arc<dyn CoreVmRustlerLease>>>,
    #[cfg(feature = "beam")]
    pub(crate) _ets_guard: Option<dreamvm_ets::core_rehost::CoreEtsBindingGuard>,
    #[cfg(feature = "beam")]
    pub(crate) subsystems: Option<Arc<HostBeamSubsystems>>,
    pub(crate) backend: CorePoolBackend,
    pub(crate) thread_joins: Mutex<Vec<JoinHandle<()>>>,
}

impl CoreNodeInner {
    /// The local node's incarnation number.
    #[inline]
    pub(crate) fn creation(&self) -> u32 {
        self.creation_cell.load(Ordering::Acquire)
    }

    pub(crate) fn resolve_dest(&self, dest: &CoreDest) -> Option<RawWord> {
        match dest {
            CoreDest::RawPid(raw) => self.dir.is_alive(*raw).then_some(*raw),
            CoreDest::Pid(epid) => {
                let raw =
                    erly_pid_to_local_raw_word(epid, self.node_atom.as_str(), self.creation())?;
                self.dir.is_alive(raw).then_some(raw)
            }
            CoreDest::Named(name) => {
                let atom_id = lookup_atom_existing(&self.atoms, name)?;
                self.dir.whereis_name(atom_id)
            }
        }
    }

    /// The process a send to `dst` reaches: `None` for a dead pid, whose
    /// message OTP drops, and [`SendError::NotRegistered`] for an unregistered name.
    pub(crate) fn send_target(&self, dst: &CoreDest) -> Result<Option<RawWord>, SendError> {
        match (self.resolve_dest(dst), dst) {
            (Some(target), _) => Ok(Some(target)),
            (None, CoreDest::Named(name)) => Err(SendError::NotRegistered {
                name: Atom::from_utf8(name.as_bytes()).unwrap_or_else(|_| Atom::known("undefined")),
            }),
            (None, _) => Ok(None),
        }
    }

    /// Decodes a BEAM reply, keeping the reply term when it does not decode.
    pub(crate) fn decode_reply<Resp>(&self, reply: &DetachedTerm) -> Result<Resp, EvalError>
    where
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        decode_from_detached(reply, &self.atoms, Some(&self.resources)).map_err(|error| {
            EvalError::Decode {
                source: self.owned_term(reply),
                error,
            }
        })
    }

    /// A raised BEAM exception of `class` (an atom id) with `reason`.
    pub(crate) fn raised(&self, class: Option<u32>, reason: &DetachedTerm) -> EvalError {
        let class = class
            .and_then(|id| self.atom_name(id))
            .map_or(ExceptionClass::Error, |name| {
                ExceptionClass::from_class_str(&name)
            });
        EvalError::Raised {
            class,
            reason: self.owned_term(reason),
        }
    }

    /// Whether `module:function/arity` is a BIF or exported by loaded code.
    #[cfg(feature = "beam")]
    pub(crate) fn exported(&self, module: &str, function: &str, arity: usize) -> bool {
        #[cfg(feature = "beam")]
        if u32::try_from(arity)
            .is_ok_and(|arity| dreamvm_bif_erlang::is_canonical_bif(module, function, arity))
        {
            return true;
        }
        if let CorePoolBackend::Beam(pool) = &self.backend
            && let (Some(m), Some(f), Ok(arity)) = (
                lookup_atom_existing(&self.atoms, module),
                lookup_atom_existing(&self.atoms, function),
                u8::try_from(arity),
            )
        {
            return pool
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(|pool| pool.code_server.resolve_export(m, f, arity).is_some());
        }
        false
    }

    /// Stops the VM: waits up to `drain` for processes to finish, then joins
    /// every scheduler and host thread. Only the first call does the work.
    pub(crate) fn shutdown(&self, drain: Option<Duration>) -> CoreShutdownOutcome {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return CoreShutdownOutcome::Drained;
        }
        let drained = match &self.backend {
            #[cfg(feature = "beam")]
            CorePoolBackend::Beam(mtx) => {
                let mut pool_opt = mtx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(ref mut pool) = pool_opt {
                    let idle = drain.is_some_and(|timeout| pool.wait_until_idle(timeout));
                    pool.shutdown_and_join();
                    idle
                } else {
                    true
                }
            }
            CorePoolBackend::Native(mtx) => {
                let mut pool_opt = mtx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(ref mut pool) = pool_opt {
                    let idle = drain.is_some_and(|timeout| pool.wait_until_idle(timeout));
                    pool.shutdown_and_join();
                    idle
                } else {
                    true
                }
            }
        };
        // Only a VM that installed its BEAM subsystems clears them; an attached
        // host leaves the owning runtime's subsystems in place.
        #[cfg(feature = "beam")]
        if let Some(ref subs) = self.subsystems {
            subs.close_all_on_vm_stop(&self.dir);
            self.dir.set_subsystems(None);
        }
        self.wake_queue.shutdown_and_join();
        self.timers.shutdown_and_join();
        self.owners.stop_vm();
        let joins: Vec<JoinHandle<()>> = core::mem::take(
            &mut *self
                .thread_joins
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for j in joins {
            let _ = j.join();
        }
        #[cfg(feature = "beam")]
        {
            if let Some(lease) = self
                .rustler_lease
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                lease.drain_finalizers(usize::MAX);
                drop(lease);
            }
        }
        let _ = self.resources.drain_finalizers();
        if drained {
            CoreShutdownOutcome::Drained
        } else {
            CoreShutdownOutcome::TimedOut
        }
    }

    /// `halt(Status)` for an embedded VM: stops every process at once, as OTP's
    /// halt does, and records `status` for the owner's stop result. Runs on a
    /// host thread, never a scheduler.
    #[cfg(feature = "beam")]
    pub(crate) fn halt(&self, status: i32) {
        let _ = self.halt_status.compare_exchange(
            i64::MIN,
            i64::from(status),
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
        let _ = self.shutdown(None);
    }

    /// The status `init:stop/1` or `halt/1` stopped the VM with, if it did.
    pub(crate) fn halted(&self) -> Option<i32> {
        let status = self.halt_status.load(Ordering::Acquire);
        (status != i64::MIN).then(|| i32::try_from(status).unwrap_or(i32::MAX))
    }

    /// `term` as an [`OwnedTerm`] bound to this VM's tables.
    pub(crate) fn owned_term(&self, term: &DetachedTerm) -> OwnedTerm {
        detached_term_to_slab(term).map_or_else(
            || OwnedTerm::from_atom(Atom::known("system_limit")),
            |slab| {
                OwnedTerm::from_vm_slab(
                    slab,
                    Arc::clone(&self.atoms),
                    Some(Arc::clone(&self.resources)),
                    Some(Arc::clone(&self.nodes)),
                    self.node_atom.clone(),
                    self.creation(),
                )
            },
        )
    }

    pub(crate) fn raw_to_erly_pid(&self, raw: RawWord) -> ErlPid {
        local_raw_word_to_erly_pid(raw, &self.node_atom, self.creation())
            .unwrap_or_else(|_| ErlPid::new(self.node_atom.clone(), 0, 0, self.creation()))
    }

    fn atom_name(&self, atom_id: u32) -> Option<String> {
        resolve_erly_atom(&self.atoms, RawWord::atom(atom_id))
            .ok()
            .map(|a| a.as_str().to_owned())
    }

    #[cfg(feature = "beam")]
    fn kill_raw(&self, raw_pid: RawWord) {
        let _ = self.dir.send_signal(
            raw_pid,
            dreamvm_core_actor::SignalEnvelope::Exit {
                from: RawWord::local_pid(0, 1, 0),
                reason: DetachedTerm::immediate(RawWord::atom(self.dir.atom_kill)),
                linked: false,
                direct_kill: true,
            },
        );
    }

    pub(crate) fn send_detached(
        &self,
        target: RawWord,
        payload: DetachedTerm,
    ) -> Result<(), SendError> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(SendError::VmStopped);
        }
        // As in OTP, a message to a dead pid is dropped.
        let _ = self.dir.send_signal(
            target,
            dreamvm_core_actor::SignalEnvelope::Message {
                from: RawWord::nil(),
                payload,
            },
        );
        Ok(())
    }
}

// ============================================================================
// Home 1: `CoreAsyncCtx` (`AsyncFutureHome` + Drop-safe `CoreCallFuture`)
// ============================================================================

/// Drop-safe typed `$gen_call` future returned by [`CoreAsyncCtx::call`].
///
/// Dropping this future before completion (or when its `LocalTimerWheel` deadline
/// expires) immediately drops the inner [`PendingRequest`], marking its
/// `RequestCancelCell` `CANCELLED` so the owning `Actor` deactivates the one-shot
/// reply alias, demonitors `target_pid`, and flushes any racing `'DOWN'` or reply
/// before reusing its `MailboxQueue`.
pub struct CoreCallFuture<'a, Resp> {
    ctx: &'a CoreAsyncCtx,
    state: CallFutureState<'a>,
    _marker: core::marker::PhantomData<fn() -> Resp>,
}

enum CallFutureState<'a> {
    ImmediateErr(Option<CallError>),
    InFlight {
        pending: PendingRequest,
        sleep_fut: Pin<Box<dyn Future<Output = ()> + Send + 'a>>,
    },
    Done,
}

impl<Resp> Future for CoreCallFuture<'_, Resp>
where
    Resp: for<'turn> NifBeamDecode<'turn>,
{
    type Output = Result<Resp, CallError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match &mut this.state {
            CallFutureState::ImmediateErr(err) => {
                let out = err.take().unwrap_or_else(CallError::noproc);
                this.state = CallFutureState::Done;
                Poll::Ready(Err(out))
            }
            CallFutureState::InFlight { pending, sleep_fut } => {
                if let Poll::Ready(res) = Pin::new(pending).poll(cx) {
                    this.state = CallFutureState::Done;
                    return match res {
                        Ok(det) => Poll::Ready(
                            decode_from_detached(
                                &det,
                                &this.ctx.inner.atoms,
                                Some(&this.ctx.inner.resources),
                            )
                            .map_err(|e| CallError::decode(this.ctx.inner.owned_term(&det), e)),
                        ),
                        Err(down_reason) => Poll::Ready(Err(CallError::ServerDown(
                            this.ctx.inner.owned_term(&down_reason),
                        ))),
                    };
                }
                if sleep_fut.as_mut().poll(cx).is_ready() {
                    // Dropping `InFlight` drops `PendingRequest`, queueing `RetiredRequest`!
                    this.state = CallFutureState::Done;
                    return Poll::Ready(Err(CallError::Timeout));
                }
                Poll::Pending
            }
            CallFutureState::Done => Poll::Pending,
        }
    }
}

/// Execution context for Home 1 (`CoreProcessSpec::async_fn`): async Rust future
/// sharing a first-class `Actor` `Pid`, `MailboxQueue`, `LocalTimerWheel`,
/// one-shot aliases, and same-pid `.beam` `SuspendedContinuation`.
#[derive(Clone)]
pub struct CoreAsyncCtx {
    handle: AsyncHandle,
    inner: Arc<CoreNodeInner>,
    owner: CoreResourceOwner,
}

impl CoreAsyncCtx {
    /// Queues a link, monitor, or exit signal in order with this actor's sends.
    pub(crate) fn effect(&self, effect: ProcessEffect) {
        self.handle.effect(effect);
    }

    pub(crate) const fn node_inner(&self) -> &Arc<CoreNodeInner> {
        &self.inner
    }

    /// Returns this actor's immediate `RawWord` PID.
    #[inline]
    #[must_use]
    pub fn raw_pid(&self) -> RawWord {
        self.handle.self_pid()
    }

    /// Returns this actor's canonical `erly_symbols::Pid`.
    #[must_use]
    pub fn self_pid(&self) -> ErlPid {
        self.inner.raw_to_erly_pid(self.handle.self_pid())
    }

    /// Borrows this actor's `CoreResourceOwner` capability.
    #[inline(always)]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        &self.owner
    }

    /// Registers `name` for this actor in `PidSlotDirectory`.
    pub fn register(&self, name: &str) -> Result<(), CoreRegisterError> {
        if name == "undefined" {
            return Err(CoreRegisterError::InvalidName);
        }
        let atom_id = self.inner.atoms.intern(name);
        if self
            .inner
            .dir
            .register_name(atom_id, self.handle.self_pid())
        {
            Ok(())
        } else {
            Err(CoreRegisterError::Conflict(name.to_owned()))
        }
    }

    /// Looks up a locally registered process name.
    #[must_use]
    pub fn whereis(&self, name: &str) -> Option<ErlPid> {
        let atom_id = lookup_atom_existing(&self.inner.atoms, name)?;
        let raw = self.inner.dir.whereis_name(atom_id)?;
        Some(self.inner.raw_to_erly_pid(raw))
    }

    /// Sends a typed `BeamEncode` message to `target`.
    pub fn send<M: NifBeamEncode>(
        &self,
        target: impl Into<CoreDest>,
        msg: &M,
    ) -> Result<(), SendError> {
        let dst = target.into();
        let Some(target_raw) = self.inner.send_target(&dst)? else {
            return Ok(());
        };
        let payload = encode_to_detached(msg, &self.inner.atoms, Some(&self.inner.resources))
            .map_err(SendError::Encode)?;
        self.handle.send(target_raw, payload);
        Ok(())
    }

    /// Awaits the next raw `DetachedTerm` from this actor's mailbox.
    pub async fn recv_raw(&self) -> DetachedTerm {
        self.handle.recv().await
    }

    /// The next message already in this actor's mailbox, without waiting.
    pub fn try_recv_raw(&self) -> Option<DetachedTerm> {
        self.handle.try_recv()
    }

    /// Awaits and decodes the next message from this actor's mailbox.
    pub async fn recv<M>(&self) -> Result<M, CoreDecodeError>
    where
        M: for<'turn> NifBeamDecode<'turn>,
    {
        let det = self.handle.recv().await;
        decode_from_detached(&det, &self.inner.atoms, Some(&self.inner.resources))
    }

    /// Awaits the next message up to `timeout` and decodes it.
    pub async fn recv_timeout<M>(&self, timeout: Duration) -> Result<M, CoreRecvTimeoutError>
    where
        M: for<'turn> NifBeamDecode<'turn>,
    {
        let det = self
            .recv_raw_timeout(timeout)
            .await
            .ok_or(CoreRecvTimeoutError::Timeout)?;
        decode_from_detached(&det, &self.inner.atoms, Some(&self.inner.resources))
            .map_err(CoreRecvTimeoutError::Decode)
    }

    /// Awaits the next message up to `timeout` backed by `LocalTimerWheel`.
    pub async fn recv_raw_timeout(&self, timeout: Duration) -> Option<DetachedTerm> {
        let ms = duration_to_ms_ceil(timeout);
        let mut recv_fut = Box::pin(self.handle.recv());
        let mut sleep_fut = Box::pin(self.handle.sleep_ms(ms));
        core::future::poll_fn(|cx| {
            if let Poll::Ready(det) = recv_fut.as_mut().poll(cx) {
                return Poll::Ready(Some(det));
            }
            if sleep_fut.as_mut().poll(cx).is_ready() {
                if let Poll::Ready(det) = recv_fut.as_mut().poll(cx) {
                    return Poll::Ready(Some(det));
                }
                return Poll::Ready(None);
            }
            Poll::Pending
        })
        .await
    }

    /// Suspends on `LocalTimerWheel` for `duration`.
    pub async fn sleep(&self, duration: Duration) {
        self.handle.sleep_ms(duration_to_ms_ceil(duration)).await;
    }

    /// Performs a Drop-safe OTP `$gen_call` (`monitor` + one-shot `alias` + `LocalTimerWheel`).
    pub fn call<'a, Req, Resp>(
        &'a self,
        target: impl Into<CoreDest>,
        req: &Req,
        timeout: Duration,
    ) -> CoreCallFuture<'a, Resp>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        if self.inner.stopped.load(Ordering::Acquire) {
            return CoreCallFuture {
                ctx: self,
                state: CallFutureState::ImmediateErr(Some(CallError::VmStopped)),
                _marker: core::marker::PhantomData,
            };
        }
        let dst = target.into();
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return CoreCallFuture {
                ctx: self,
                state: CallFutureState::ImmediateErr(Some(CallError::noproc())),
                _marker: core::marker::PhantomData,
            };
        };
        if target_raw == self.handle.self_pid() {
            return CoreCallFuture {
                ctx: self,
                state: CallFutureState::ImmediateErr(Some(CallError::CallingSelf)),
                _marker: core::marker::PhantomData,
            };
        }
        let req_payload =
            match encode_to_detached(req, &self.inner.atoms, Some(&self.inner.resources)) {
                Ok(p) => p,
                Err(e) => {
                    return CoreCallFuture {
                        ctx: self,
                        state: CallFutureState::ImmediateErr(Some(CallError::Encode(e))),
                        _marker: core::marker::PhantomData,
                    };
                }
            };
        let pending = self.handle.call_gen_server(target_raw, req_payload);
        let sleep_fut = Box::pin(self.handle.sleep_ms(duration_to_ms_ceil(timeout)));
        CoreCallFuture {
            ctx: self,
            state: CallFutureState::InFlight { pending, sleep_fut },
            _marker: core::marker::PhantomData,
        }
    }

    /// Invokes a `.beam` `M:F(Args)` on the **exact same `Pid`** via `SuspendedContinuation`!
    pub async fn apply<A, Resp>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<Resp, EvalError>
    where
        A: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        #[cfg(not(feature = "beam"))]
        if module != "__dreamvm_host" {
            let _ = (function, args);
            return Err(EvalError::Unavailable);
        }
        #[cfg(feature = "beam")]
        if module != "__dreamvm_host" && matches!(self.inner.backend, CorePoolBackend::Native(_)) {
            let _ = (function, args);
            return Err(EvalError::Unavailable);
        }
        let mut det_args = Vec::with_capacity(args.len());
        for a in args {
            det_args.push(
                encode_to_detached(a, &self.inner.atoms, Some(&self.inner.resources))
                    .map_err(EvalError::Encode)?,
            );
        }
        let det = self.handle.apply_beam(module, function, det_args).await;
        self.inner.decode_reply(&det)
    }

    /// Invokes a `.beam` `M:F(Args)` on the **exact same `Pid`**, catching BEAM exceptions!
    pub async fn apply_caught<A, Resp>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<Resp, EvalError>
    where
        A: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        #[cfg(not(feature = "beam"))]
        if module != "__dreamvm_host" {
            let _ = (function, args);
            return Err(EvalError::Unavailable);
        }
        #[cfg(feature = "beam")]
        if module != "__dreamvm_host" && matches!(self.inner.backend, CorePoolBackend::Native(_)) {
            let _ = (function, args);
            return Err(EvalError::Unavailable);
        }
        let mut det_args = Vec::with_capacity(args.len());
        for a in args {
            det_args.push(
                encode_to_detached(a, &self.inner.atoms, Some(&self.inner.resources))
                    .map_err(EvalError::Encode)?,
            );
        }
        match self
            .handle
            .apply_beam_caught(module, function, det_args)
            .await
        {
            Ok(det) => self.inner.decode_reply(&det),
            Err((class_w, reason_det)) => Err(self.inner.raised(class_w.as_atom(), &reason_det)),
        }
    }
}

// ============================================================================
// Home 2: `CoreThreadCtx` (`ThreadHome` + `ThreadTierPool` + `DrainThreadIdle`)
// ============================================================================

/// Execution context for Home 2 (`CoreProcessSpec::thread`): dedicated OS thread
/// bounded by `ThreadTierPool` while retaining a real `Actor` `Pid`, mailbox,
/// links, monitors, and `CoreResourceOwner`.
pub struct CoreThreadCtx<'a> {
    raw_ctx: &'a mut ThreadCtx,
    inner: Arc<CoreNodeInner>,
    owner: CoreResourceOwner,
    unread_stash: VecDeque<DetachedTerm>,
}

impl CoreThreadCtx<'_> {
    /// Returns this actor's immediate `RawWord` PID.
    #[inline(always)]
    #[must_use]
    pub fn raw_pid(&self) -> RawWord {
        self.raw_ctx.self_pid()
    }

    /// Returns this actor's canonical `erly_symbols::Pid`.
    #[must_use]
    pub fn self_pid(&self) -> ErlPid {
        self.inner.raw_to_erly_pid(self.raw_ctx.self_pid())
    }

    /// Borrows this actor's `CoreResourceOwner` capability.
    #[inline(always)]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        &self.owner
    }

    /// Registers `name` for this OS-thread actor.
    pub fn register(&self, name: &str) -> Result<(), CoreRegisterError> {
        if name == "undefined" {
            return Err(CoreRegisterError::InvalidName);
        }
        let atom_id = self.inner.atoms.intern(name);
        if self
            .inner
            .dir
            .register_name(atom_id, self.raw_ctx.self_pid())
        {
            Ok(())
        } else {
            Err(CoreRegisterError::Conflict(name.to_owned()))
        }
    }

    /// Explicitly named blocking round-trip probe returning buffered message count.
    pub fn probe(&mut self) -> usize {
        while let Some(m) = self.raw_ctx.recv_timeout(Duration::ZERO) {
            self.unread_stash.push_back(m);
        }
        self.unread_stash.len()
    }

    /// Sends a `BeamEncode` message to `target`.
    pub fn send<M: NifBeamEncode>(
        &mut self,
        target: impl Into<CoreDest>,
        msg: &M,
    ) -> Result<(), SendError> {
        let dst = target.into();
        let Some(target_raw) = self.inner.send_target(&dst)? else {
            return Ok(());
        };
        let root = encode_nif_on_owner(
            msg,
            &mut self.raw_ctx.local_heap,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(SendError::Encode)?;
        let det = DetachedTerm::from_owner(&mut self.raw_ctx.local_heap, root);
        self.raw_ctx.send(target_raw, det);
        Ok(())
    }

    /// Blocks up to `timeout` waiting for a raw `DetachedTerm`.
    pub fn recv_raw(&mut self, timeout: Duration) -> Option<DetachedTerm> {
        if let Some(stashed) = self.unread_stash.pop_front() {
            return Some(stashed);
        }
        self.raw_ctx.recv_timeout(timeout)
    }

    /// Blocks up to `timeout` waiting for a typed `BeamDecode` message.
    pub fn recv<M>(&mut self, timeout: Duration) -> Result<M, CoreRecvTimeoutError>
    where
        M: for<'turn> NifBeamDecode<'turn>,
    {
        let Some(det) = self.recv_raw(timeout) else {
            return Err(CoreRecvTimeoutError::Timeout);
        };
        decode_from_detached(&det, &self.inner.atoms, Some(&self.inner.resources))
            .map_err(CoreRecvTimeoutError::Decode)
    }

    /// Queues a link, monitor, or exit signal in order with this actor's sends.
    pub(crate) fn effect(&self, effect: ProcessEffect) {
        self.raw_ctx.effect(effect);
    }

    pub(crate) const fn node_inner(&self) -> &Arc<CoreNodeInner> {
        &self.inner
    }

    /// Synchronous OTP `$gen_call` from this OS-thread actor, preserving any
    /// unrelated messages that arrive while waiting.
    pub fn call<Req, Resp>(
        &mut self,
        target: impl Into<CoreDest>,
        req: &Req,
        timeout: Duration,
    ) -> Result<Resp, CallError>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let dst = target.into();
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return Err(CallError::noproc());
        };
        if target_raw == self.raw_ctx.self_pid() {
            return Err(CallError::CallingSelf);
        }
        let mon_ref = self.raw_ctx.monitor(target_raw);
        let tag_ref_id = alloc_kernel_ref_id();
        let req_w = encode_nif_on_owner(
            req,
            &mut self.raw_ctx.local_heap,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(CallError::Encode)?;
        let tag_w = alloc_local_ref_on_owner(&mut self.raw_ctx.local_heap, tag_ref_id);
        let atom_gen_call = self.inner.atoms.intern("$gen_call");
        ensure_proc_vec_space(
            &mut self.raw_ctx.local_heap.young,
            self.raw_ctx.local_heap.young_top,
            7,
        );
        let from_idx = self.raw_ctx.local_heap.young_top;
        self.raw_ctx.local_heap.young[from_idx] = RawWord::tuple_header(2);
        self.raw_ctx.local_heap.young[from_idx + 1] = self.raw_ctx.self_pid();
        self.raw_ctx.local_heap.young[from_idx + 2] = tag_w;
        let from_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, from_idx);
        let call_idx = from_idx + 3;
        self.raw_ctx.local_heap.young[call_idx] = RawWord::tuple_header(3);
        self.raw_ctx.local_heap.young[call_idx + 1] = RawWord::atom(atom_gen_call);
        self.raw_ctx.local_heap.young[call_idx + 2] = from_tup;
        self.raw_ctx.local_heap.young[call_idx + 3] = req_w;
        self.raw_ctx.local_heap.young_top = call_idx + 4;
        let env_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, call_idx);
        let env_det = DetachedTerm::from_owner(&mut self.raw_ctx.local_heap, env_tup);
        self.raw_ctx.send(target_raw, env_det);

        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(CallError::Timeout);
            }
            let Some(msg_det) = self.raw_ctx.recv_timeout(rem) else {
                return Err(CallError::Timeout);
            };
            let matched =
                match_sync_call_msg(&mut self.raw_ctx.local_heap, &msg_det, tag_ref_id, mon_ref);
            match matched {
                Some(SyncCallMatch::Reply(reply_det)) => {
                    return decode_from_detached(
                        &reply_det,
                        &self.inner.atoms,
                        Some(&self.inner.resources),
                    )
                    .map_err(|e| CallError::decode(self.inner.owned_term(&reply_det), e));
                }
                Some(SyncCallMatch::Down(reason_det)) => {
                    return Err(CallError::ServerDown(self.inner.owned_term(&reason_det)));
                }
                None => self.unread_stash.push_back(msg_det),
            }
        }
    }

    /// Synchronous `.beam` `M:F(Args)` execution from this OS-thread actor.
    pub fn apply<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<Resp, EvalError>
    where
        A: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        #[cfg(not(feature = "beam"))]
        {
            let _ = (module, function, args, timeout);
            Err(EvalError::Unavailable)
        }
        #[cfg(feature = "beam")]
        {
            let node = CoreNode {
                inner: Arc::clone(&self.inner),
            };
            node.eval_beam_blocking(module, function, args, timeout)
        }
    }
}

/// Polls `future` inside the VM's Tokio runtime, so Tokio timers, I/O, and
/// `spawn` work in an async process body. Their wakeups reschedule the actor
/// through the waker it polls with; BEAM actors never pay for this.
struct EnterTokio<F> {
    handle: tokio::runtime::Handle,
    future: Pin<Box<F>>,
}

impl<F: Future> Future for EnterTokio<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.get_mut();
        let _entered = this.handle.enter();
        this.future.as_mut().poll(cx)
    }
}

enum SyncCallMatch {
    Reply(DetachedTerm),
    Down(DetachedTerm),
}

fn match_sync_call_msg(
    heap: &mut RegionOwner,
    msg_det: &DetachedTerm,
    expected_tag_ref: u64,
    expected_mon_ref: u64,
) -> Option<SyncCallMatch> {
    let msg_w = msg_det.materialize_into(heap);
    if msg_w.tag() != TAG_TUPLE {
        return None;
    }
    enum RawMatch {
        Reply(RawWord),
        Down(RawWord),
    }
    let found = heap
        .with_turn_read(msg_w, |read, _| {
            let s = read.space_slice(msg_w.0);
            let idx = msg_w.ptr_index();
            let hdr = s.get(idx)?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE {
                return None;
            }
            let arity = RawWord::header_payload(hdr);
            if arity == 2 {
                let tag_w = *s.get(idx + 1)?;
                if tag_w.tag() != TAG_BOXED {
                    return None;
                }
                let rs = read.space_slice(tag_w.0);
                let ri = tag_w.ptr_index();
                if (rs.get(ri)?.0 & HDR_SUBTAG_MASK) != HDR_LOCAL_REF {
                    return None;
                }
                if rs.get(ri + 1)?.0 == expected_tag_ref {
                    return Some(RawMatch::Reply(*s.get(idx + 2)?));
                }
            } else if arity == 5 && s.get(idx + 1)?.as_atom() == Some(ATOM_DOWN) {
                let ref_w = *s.get(idx + 2)?;
                if ref_w.tag() != TAG_BOXED {
                    return None;
                }
                let rs = read.space_slice(ref_w.0);
                let ri = ref_w.ptr_index();
                if (rs.get(ri)?.0 & HDR_SUBTAG_MASK) != HDR_LOCAL_REF {
                    return None;
                }
                if rs.get(ri + 1)?.0 == expected_mon_ref {
                    return Some(RawMatch::Down(*s.get(idx + 5)?));
                }
            }
            None
        })
        .flatten()?;
    Some(match found {
        RawMatch::Reply(w) => SyncCallMatch::Reply(DetachedTerm::from_owner(heap, w)),
        RawMatch::Down(w) => SyncCallMatch::Down(DetachedTerm::from_owner(heap, w)),
    })
}

// ============================================================================
// Home 3: `CoreFiberCtx` & `CoreFiberCoroutine` (`FiberHome` + GC Roots)
// ============================================================================

pub use dreamvm_core_actor::{BoundaryOutcome as CoreBoundaryOutcome, FiberStep as CoreFiberStep};

/// Turn context lent to scheduler-pinned [`CoreFiberCoroutine`] actors.
pub struct CoreFiberCtx<'ctx, 'heap> {
    raw_ctx: &'ctx mut FiberCtx<'heap>,
    atoms: &'ctx AtomTable,
    resources: &'ctx SharedColdResourceTable,
    owner: &'ctx CoreResourceOwner,
}

impl CoreFiberCtx<'_, '_> {
    /// Returns this fiber's immediate `RawWord` PID.
    #[inline(always)]
    #[must_use]
    pub const fn raw_pid(&self) -> RawWord {
        self.raw_ctx.self_pid
    }

    /// Borrows this fiber's `CoreResourceOwner` capability.
    #[inline(always)]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        self.owner
    }

    /// Mutable access to this fiber's `RegionOwner` heap.
    #[inline(always)]
    pub fn heap_mut(&mut self) -> &mut RegionOwner {
        self.raw_ctx.heap
    }

    /// Takes the newly popped mailbox `RawWord` for this turn, if any.
    #[inline(always)]
    pub fn take_raw_message(&mut self) -> Option<RawWord> {
        self.raw_ctx.next_message.take()
    }

    /// Takes and decodes the newly popped mailbox message, if present.
    pub fn take_message<M>(&mut self) -> Option<Result<M, CoreDecodeError>>
    where
        M: for<'turn> NifBeamDecode<'turn>,
    {
        let raw = self.raw_ctx.next_message.take()?;
        Some(decode_nif_on_owner(
            self.raw_ctx.heap,
            raw,
            self.atoms,
            Some(self.resources),
        ))
    }

    /// Takes the outcome of a same-pid `.beam` `ApplyBeam` step when resuming.
    #[inline(always)]
    pub fn take_apply_outcome(&mut self) -> Option<CoreBoundaryOutcome> {
        self.raw_ctx.apply_outcome.take()
    }

    /// Encodes a `BeamEncode` value directly onto this fiber's `RegionOwner` heap.
    pub fn encode_on_heap<T: NifBeamEncode>(
        &mut self,
        val: &T,
    ) -> Result<RawWord, CoreEncodeError> {
        encode_nif_on_owner(val, self.raw_ctx.heap, self.atoms, Some(self.resources))
    }

    /// Decodes a `BeamDecode` value from a `RawWord` on this fiber's `RegionOwner` heap.
    pub fn decode_on_heap<T>(&self, word: RawWord) -> Result<T, CoreDecodeError>
    where
        T: for<'turn> NifBeamDecode<'turn>,
    {
        decode_nif_on_owner(self.raw_ctx.heap, word, self.atoms, Some(self.resources))
    }

    /// Sends a `BeamEncode` message to `target_pid`.
    pub fn send<M: NifBeamEncode>(
        &mut self,
        target_pid: RawWord,
        msg: &M,
    ) -> Result<(), CoreEncodeError> {
        let w = self.encode_on_heap(msg)?;
        self.raw_ctx.send(target_pid, w);
        Ok(())
    }
}

/// Scheduler-pinned (`pinned = true`) cooperative coroutine home (`HomeTag::RustFiber`).
///
/// Any live `RawWord` slots returned from [`Self::pinned_roots_mut`] are traced
/// and relocated across Minor and Major GC cycles. Attempting to migrate a
/// fiber across schedulers returns [`MigrationError::PinnedFiberSystemLimit`].
pub trait CoreFiberCoroutine: Send + 'static {
    /// Advances one cooperative step of the fiber.
    fn resume(&mut self, ctx: &mut CoreFiberCtx<'_, '_>) -> CoreFiberStep;

    /// Exposes heap `RawWord` roots held inside the coroutine's state machine
    /// so Minor/Major GC relocates them in place.
    fn pinned_roots_mut(&mut self) -> &mut [RawWord] {
        &mut []
    }
}

struct CoreFiberAdapter<C: CoreFiberCoroutine> {
    // `_cached_guard` MUST precede `coro` so `OwnerDownOnDrop` fires BEFORE `coro`
    // drops any `CoreResource` handles held inside its struct!
    cached_owner: Option<(CoreResourceOwner, OwnerDownOnDrop)>,
    coro: C,
    atoms: Arc<AtomTable>,
    resources: Arc<SharedColdResourceTable>,
    owners: Arc<CoreResourceOwnerRegistry>,
    finished: Option<RawWord>,
}

impl<C: CoreFiberCoroutine> FiberCoroutine for CoreFiberAdapter<C> {
    fn resume(&mut self, raw_ctx: &mut FiberCtx<'_>) -> FiberStep {
        if let Some(done_val) = self.finished {
            return FiberStep::Done(done_val);
        }
        if self.cached_owner.is_none() {
            let cpid = CorePid::from_raw(raw_ctx.self_pid).unwrap_or_else(|| CorePid::new(0, 1));
            let owner = self.owners.owner_for(cpid);
            let guard = OwnerDownOnDrop {
                owners: Arc::clone(&self.owners),
                pid: cpid,
            };
            self.cached_owner = Some((owner, guard));
        }
        let (owner_ref, _) = self.cached_owner.as_ref().expect("cached_owner populated");
        let mut ctx = CoreFiberCtx {
            raw_ctx,
            atoms: &self.atoms,
            resources: &self.resources,
            owner: owner_ref,
        };
        let step = self.coro.resume(&mut ctx);
        if let FiberStep::Done(done_val) = step {
            self.finished = Some(done_val);
        }
        step
    }

    fn pinned_roots_mut(&mut self) -> &mut [RawWord] {
        self.coro.pinned_roots_mut()
    }
}

// ============================================================================
// Stackful `dreamvm_fiber::PinnedCoroutine` Driver (`ProcessSpec::fiber`)
// ============================================================================

enum StackfulWaitState {
    Initial,
    Ready(FiberResume),
    WaitingRecv {
        deadline: Option<Instant>,
    },
    Sleeping {
        deadline: Instant,
    },
    WaitingCall {
        target_raw: RawWord,
        tag_ref_id: u64,
        mon_ref: u64,
        deadline: Instant,
    },
    WaitingApplyBeam {
        catch_exceptions: bool,
    },
    #[cfg(feature = "beam")]
    WaitingEvalIsolated {
        runner_pid: RawWord,
        module: String,
        function: String,
        arity: u32,
        deadline: Instant,
    },
    PendingTrapExit {
        next_resume: FiberResume,
    },
    Done(RawWord),
}

pub(crate) type FiberInitCallback = Box<dyn FnOnce(Result<(), FiberExit>) + Send>;

struct StackfulFiberDriver {
    // `cached_owner` precedes `coro` so `OwnerDownOnDrop` runs BEFORE `coro` drops
    // any `CoreResource` handles held on its coroutine stack!
    cached_owner: Option<(CoreResourceOwner, OwnerDownOnDrop)>,
    coro: PinnedCoroutine,
    inner: Arc<CoreNodeInner>,
    initial_trap_exit: Option<bool>,
    on_init: Option<FiberInitCallback>,
    unread_stash: VecDeque<DetachedTermSlab>,
    monitored_targets: HashMap<u64, RawWord>,
    wait_state: StackfulWaitState,
}

impl Drop for StackfulFiberDriver {
    fn drop(&mut self) {
        if let Some(cb) = self.on_init.take() {
            cb(Err(FiberExit::stop("killed")));
        }
    }
}

fn raw_word_to_slab_on_owner(owner: &mut RegionOwner, raw: RawWord) -> Option<DetachedTermSlab> {
    owner
        .with_heap_mut(|h| DetachedTermSlab::from_heap(h, raw).ok())
        .and_then(|(opt, _)| opt)
}

fn slab_to_raw_word_on_owner(owner: &mut RegionOwner, slab: &DetachedTermSlab) -> Option<RawWord> {
    loop {
        let saved_top = owner.young_top;
        let saved_vheap = owner.bin_vheap_young;
        let saved_gc = owner.needs_gc;
        let out = owner.with_heap_mut(|h| slab.copy_into_heap(h).ok())?;
        match out {
            (Some(w), None) => return Some(w),
            (_, Some(ov)) => {
                owner.young_top = saved_top;
                owner.bin_vheap_young = saved_vheap;
                owner.needs_gc = saved_gc;
                let needed = owner
                    .young
                    .len()
                    .saturating_sub(saved_top)
                    .saturating_add(ov.words.len())
                    .saturating_add(64);
                ensure_proc_vec_space(&mut owner.young, saved_top, needed);
            }
            (None, None) => return None,
        }
    }
}

fn slab_to_detached_term(slab: &DetachedTermSlab) -> Option<DetachedTerm> {
    let mut temp = RegionOwner::with_capacity(32, 8);
    let w = slab_to_raw_word_on_owner(&mut temp, slab)?;
    Some(DetachedTerm::from_owner(&mut temp, w))
}

pub(crate) fn detached_term_to_slab(det: &DetachedTerm) -> Option<DetachedTermSlab> {
    let mut temp = RegionOwner::with_capacity(32, 8);
    let w = det.materialize_into(&mut temp);
    raw_word_to_slab_on_owner(&mut temp, w)
}

impl StackfulFiberDriver {
    fn resolve_fiber_dest(&self, dest: &FiberDest) -> Option<RawWord> {
        match dest {
            FiberDest::RawPid(raw) => self.inner.dir.is_alive(*raw).then_some(*raw),
            FiberDest::Pid(epid) => {
                let raw = erly_pid_to_local_raw_word(
                    epid,
                    self.inner.node_atom.as_str(),
                    self.inner.creation(),
                )?;
                self.inner.dir.is_alive(raw).then_some(raw)
            }
            FiberDest::Named(name) => {
                let atom_id = lookup_atom_existing(&self.inner.atoms, name)?;
                self.inner.dir.whereis_name(atom_id)
            }
        }
    }

    fn notify_init_ready(&mut self) {
        if let Some(cb) = self.on_init.take() {
            cb(Ok(()));
        }
    }

    fn emit_raise_exit_step(&mut self, heap: &mut RegionOwner, reason_w: RawWord) -> FiberStep {
        self.wait_state = StackfulWaitState::Done(RawWord::atom(ATOM_NORMAL));
        let _ = heap;
        FiberStep::ApplyBeam {
            mod_name: "__dreamvm_host".to_owned(),
            fun_name: "raise_exit".to_owned(),
            args: vec![reason_w],
            catch_exceptions: false,
        }
    }

    fn finish_terminal(&mut self, heap: &mut RegionOwner, terminal: FiberTerminal) -> FiberStep {
        match terminal {
            FiberTerminal::Normal => {
                self.notify_init_ready();
                let normal = RawWord::atom(ATOM_NORMAL);
                self.wait_state = StackfulWaitState::Done(normal);
                FiberStep::Done(normal)
            }
            FiberTerminal::Stopped(reason) => {
                if let Some(cb) = self.on_init.take() {
                    cb(Err(FiberExit::stop(reason.clone())));
                }
                let atom_id = self.inner.atoms.intern(&reason);
                self.emit_raise_exit_step(heap, RawWord::atom(atom_id))
            }
            FiberTerminal::Panicked(msg) => {
                if let Some(cb) = self.on_init.take() {
                    cb(Err(FiberExit::stop(msg.clone())));
                }
                let tag = RawWord::atom(self.inner.atoms.intern("rust_panic"));
                let msg_bytes = msg.into_bytes();
                let (bin_w, _) = heap
                    .with_heap_mut(|h| alloc_binary_raw(h, &msg_bytes))
                    .unwrap_or((RawWord::nil(), None));
                ensure_proc_vec_space(&mut heap.young, heap.young_top, 3);
                let idx = heap.young_top;
                heap.young[idx] = RawWord::tuple_header(2);
                heap.young[idx + 1] = tag;
                heap.young[idx + 2] = bin_w;
                heap.young_top = idx + 3;
                let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
                self.emit_raise_exit_step(heap, tup)
            }
        }
    }
}

impl FiberCoroutine for StackfulFiberDriver {
    #[allow(clippy::too_many_lines)]
    fn resume(&mut self, raw_ctx: &mut FiberCtx<'_>) -> FiberStep {
        if let StackfulWaitState::Done(val) = self.wait_state {
            return FiberStep::Done(val);
        }

        if self.cached_owner.is_none() {
            let cpid = CorePid::from_raw(raw_ctx.self_pid).unwrap_or_else(|| CorePid::new(0, 1));
            let owner = self.inner.owners.owner_for(cpid);
            let beam_enabled = {
                #[cfg(feature = "beam")]
                {
                    matches!(self.inner.backend, CorePoolBackend::Beam(_))
                }
                #[cfg(not(feature = "beam"))]
                {
                    false
                }
            };
            self.inner.timers.ensure_worker();
            self.coro.set_host_context(FiberHostContext {
                raw_pid: raw_ctx.self_pid,
                self_pid: self.inner.raw_to_erly_pid(raw_ctx.self_pid),
                resource_owner: owner.clone(),
                atoms: Arc::clone(&self.inner.atoms),
                resources: Arc::clone(&self.inner.resources),
                nodes: Arc::clone(&self.inner.nodes),
                local_node: self.inner.node_atom.clone(),
                creation: self.inner.creation(),
                beam_enabled,
                timers: Some(Arc::clone(&self.inner.timers) as Arc<dyn FiberTimerProvider>),
            });
            let guard = OwnerDownOnDrop {
                owners: Arc::clone(&self.inner.owners),
                pid: cpid,
            };
            self.cached_owner = Some((owner, guard));
        }

        // Apply initial `.trap_exit(true)` before entering the body on first turn.
        if let Some(enabled) = self.initial_trap_exit.take()
            && enabled
        {
            if let Some(msg_w) = raw_ctx.next_message.take()
                && let Some(slab) = raw_word_to_slab_on_owner(raw_ctx.heap, msg_w)
            {
                self.unread_stash.push_back(slab);
            }
            self.wait_state = StackfulWaitState::PendingTrapExit {
                next_resume: FiberResume::Start,
            };
            let arg = RawWord::atom(ATOM_TRUE);
            return FiberStep::ApplyBeam {
                mod_name: "__dreamvm_host".to_owned(),
                fun_name: "set_trap_exit".to_owned(),
                args: vec![arg],
                catch_exceptions: true,
            };
        }

        // Process any newly arrived message on `raw_ctx.next_message`.
        if let Some(msg_w) = raw_ctx.next_message.take() {
            let msg_det = DetachedTerm::from_owner(raw_ctx.heap, msg_w);
            if let StackfulWaitState::WaitingCall {
                target_raw,
                tag_ref_id,
                mon_ref,
                ..
            } = self.wait_state
            {
                match match_sync_call_msg(raw_ctx.heap, &msg_det, tag_ref_id, mon_ref) {
                    Some(SyncCallMatch::Reply(reply_det)) => {
                        let _ = self.inner.dir.send_signal(
                            target_raw,
                            dreamvm_core_actor::SignalEnvelope::Demonitor {
                                observer: raw_ctx.self_pid,
                                monitor_ref: mon_ref,
                            },
                        );
                        if let Some(slab) = detached_term_to_slab(&reply_det) {
                            self.wait_state = StackfulWaitState::Ready(FiberResume::CallResult(
                                Ok(Box::new(slab)),
                            ));
                        } else {
                            self.wait_state = StackfulWaitState::Ready(FiberResume::CallResult(
                                Err(FiberCallError::VmStopped),
                            ));
                        }
                    }
                    Some(SyncCallMatch::Down(reason_det)) => {
                        let reason_atom =
                            reason_det.as_atom().and_then(|id| self.inner.atom_name(id));
                        if reason_atom.as_deref() == Some("noproc") {
                            self.wait_state = StackfulWaitState::Ready(FiberResume::CallResult(
                                Err(FiberCallError::NoProc),
                            ));
                        } else if let Some(slab) = detached_term_to_slab(&reason_det) {
                            self.wait_state = StackfulWaitState::Ready(FiberResume::CallResult(
                                Err(FiberCallError::TargetDown {
                                    reason_atom,
                                    reason: Box::new(slab),
                                }),
                            ));
                        }
                    }
                    None => {
                        if let Some(slab) = detached_term_to_slab(&msg_det) {
                            self.unread_stash.push_back(slab);
                        }
                    }
                }
            } else if let Some(slab) = detached_term_to_slab(&msg_det) {
                self.unread_stash.push_back(slab);
            }
        }

        // Resolve the current wait state into a concrete `FiberResume` (or park again).
        let mut next_resume: FiberResume =
            match core::mem::replace(&mut self.wait_state, StackfulWaitState::Initial) {
                StackfulWaitState::Initial => FiberResume::Start,
                StackfulWaitState::Ready(res) => res,
                StackfulWaitState::PendingTrapExit { next_resume } => {
                    let _ = raw_ctx.apply_outcome.take();
                    next_resume
                }
                StackfulWaitState::WaitingRecv { deadline } => {
                    if let Some(slab) = self.unread_stash.pop_front() {
                        FiberResume::Message(Box::new(slab))
                    } else if let Some(dl) = deadline {
                        if Instant::now() >= dl {
                            FiberResume::TimedOut
                        } else {
                            self.inner
                                .wake_queue
                                .schedule(dl, raw_ctx.self_pid, &self.inner.dir);
                            self.wait_state = StackfulWaitState::WaitingRecv { deadline };
                            return FiberStep::WaitRecv;
                        }
                    } else {
                        self.wait_state = StackfulWaitState::WaitingRecv { deadline: None };
                        return FiberStep::WaitRecv;
                    }
                }
                StackfulWaitState::Sleeping { deadline } => {
                    if Instant::now() >= deadline {
                        FiberResume::Slept
                    } else {
                        self.inner
                            .wake_queue
                            .schedule(deadline, raw_ctx.self_pid, &self.inner.dir);
                        self.wait_state = StackfulWaitState::Sleeping { deadline };
                        return FiberStep::WaitRecv;
                    }
                }
                StackfulWaitState::WaitingCall {
                    target_raw,
                    tag_ref_id,
                    mon_ref,
                    deadline,
                } => {
                    if Instant::now() >= deadline {
                        let _ = self.inner.dir.send_signal(
                            target_raw,
                            dreamvm_core_actor::SignalEnvelope::Demonitor {
                                observer: raw_ctx.self_pid,
                                monitor_ref: mon_ref,
                            },
                        );
                        FiberResume::CallResult(Err(FiberCallError::Timeout))
                    } else {
                        self.inner
                            .wake_queue
                            .schedule(deadline, raw_ctx.self_pid, &self.inner.dir);
                        self.wait_state = StackfulWaitState::WaitingCall {
                            target_raw,
                            tag_ref_id,
                            mon_ref,
                            deadline,
                        };
                        return FiberStep::WaitRecv;
                    }
                }
                StackfulWaitState::WaitingApplyBeam { catch_exceptions } => {
                    match raw_ctx.apply_outcome.take() {
                        Some(dreamvm_core_actor::BoundaryOutcome::Returned(w)) => {
                            match raw_word_to_slab_on_owner(raw_ctx.heap, w) {
                                Some(slab) => FiberResume::ApplyResult(Ok(Box::new(slab))),
                                None => FiberResume::ApplyResult(Err(
                                    dreamvm_fiber::FiberApplyError::VmStopped,
                                )),
                            }
                        }
                        Some(dreamvm_core_actor::BoundaryOutcome::Caught { class, reason }) => {
                            if catch_exceptions {
                                let cls_str = class
                                    .as_atom()
                                    .and_then(|id| self.inner.atom_name(id))
                                    .unwrap_or_else(|| "error".to_owned());
                                let reason_atom =
                                    reason.as_atom().and_then(|id| self.inner.atom_name(id));
                                let reason_slab = raw_word_to_slab_on_owner(raw_ctx.heap, reason)
                                    .unwrap_or_else(|| {
                                        dreamvm_nif::core_codec::encode_to_detached_slab(
                                            &(),
                                            Arc::clone(&self.inner.atoms),
                                            None,
                                        )
                                        .expect("unit slab")
                                    });
                                FiberResume::ApplyResult(Err(
                                    dreamvm_fiber::FiberApplyError::Caught {
                                        class: ExceptionClass::from_class_str(&cls_str),
                                        reason_atom,
                                        reason: Box::new(reason_slab),
                                    },
                                ))
                            } else {
                                return self.emit_raise_exit_step(raw_ctx.heap, reason);
                            }
                        }
                        None => {
                            FiberResume::ApplyResult(Err(dreamvm_fiber::FiberApplyError::VmStopped))
                        }
                    }
                }
                #[cfg(feature = "beam")]
                StackfulWaitState::WaitingEvalIsolated {
                    runner_pid,
                    module,
                    function,
                    arity,
                    deadline,
                } => {
                    let rec = match &self.inner.backend {
                        CorePoolBackend::Beam(mtx) => {
                            let guard = mtx
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            guard.as_ref().and_then(|p| p.completed_record(runner_pid))
                        }
                        CorePoolBackend::Native(_) => None,
                    };
                    if let Some(done) = rec {
                        if let Some(ret_det) = done.normal_return {
                            match detached_term_to_slab(&ret_det) {
                                Some(slab) => FiberResume::ApplyResult(Ok(Box::new(slab))),
                                None => FiberResume::ApplyResult(Err(
                                    dreamvm_fiber::FiberApplyError::VmStopped,
                                )),
                            }
                        } else {
                            let (cls_str, reason_det) = match done.uncaught_exception {
                                Some((cls_id, det)) => (
                                    self.inner
                                        .atom_name(cls_id)
                                        .unwrap_or_else(|| "error".to_owned()),
                                    det,
                                ),
                                None => ("exit".to_owned(), done.exit_reason),
                            };
                            let reason_atom =
                                reason_det.as_atom().and_then(|id| self.inner.atom_name(id));
                            if cls_str == "error" && reason_atom.as_deref() == Some("undef") {
                                FiberResume::ApplyResult(Err(
                                    dreamvm_fiber::FiberApplyError::Undef {
                                        module,
                                        function,
                                        arity,
                                    },
                                ))
                            } else {
                                let slab =
                                    detached_term_to_slab(&reason_det).unwrap_or_else(|| {
                                        dreamvm_nif::core_codec::encode_to_detached_slab(
                                            &(),
                                            Arc::clone(&self.inner.atoms),
                                            None,
                                        )
                                        .expect("unit slab")
                                    });
                                FiberResume::ApplyResult(Err(
                                    dreamvm_fiber::FiberApplyError::Caught {
                                        class: ExceptionClass::from_class_str(&cls_str),
                                        reason_atom,
                                        reason: Box::new(slab),
                                    },
                                ))
                            }
                        }
                    } else if Instant::now() >= deadline {
                        self.inner.kill_raw(runner_pid);
                        FiberResume::ApplyResult(Err(dreamvm_fiber::FiberApplyError::Timeout))
                    } else {
                        let next_poll = (Instant::now() + Duration::from_micros(250)).min(deadline);
                        self.inner.wake_queue.schedule(
                            next_poll,
                            raw_ctx.self_pid,
                            &self.inner.dir,
                        );
                        self.wait_state = StackfulWaitState::WaitingEvalIsolated {
                            runner_pid,
                            module,
                            function,
                            arity,
                            deadline,
                        };
                        return FiberStep::WaitRecv;
                    }
                }
                StackfulWaitState::Done(val) => return FiberStep::Done(val),
            };

        // Drive up to 64 synchronous effects within one scheduler turn before yielding.
        'step_loop: for _ in 0..64 {
            match self.coro.step(next_resume) {
                FiberStepOutcome::Completed(terminal) => {
                    return self.finish_terminal(raw_ctx.heap, terminal);
                }
                FiberStepOutcome::Yielded(desire_box) => match *desire_box {
                    FiberDesire::TryRecv => {
                        self.notify_init_ready();
                        let opt = self.unread_stash.pop_front().map(Box::new);
                        next_resume = FiberResume::MaybeMessage(opt);
                    }
                    FiberDesire::Recv { deadline } => {
                        self.notify_init_ready();
                        if let Some(slab) = self.unread_stash.pop_front() {
                            next_resume = FiberResume::Message(Box::new(slab));
                        } else if let Some(dl) = deadline {
                            if Instant::now() >= dl {
                                next_resume = FiberResume::TimedOut;
                            } else {
                                self.inner.wake_queue.schedule(
                                    dl,
                                    raw_ctx.self_pid,
                                    &self.inner.dir,
                                );
                                self.wait_state = StackfulWaitState::WaitingRecv { deadline };
                                return FiberStep::WaitRecv;
                            }
                        } else {
                            self.wait_state = StackfulWaitState::WaitingRecv { deadline: None };
                            return FiberStep::WaitRecv;
                        }
                    }
                    FiberDesire::Sleep { deadline } => {
                        self.notify_init_ready();
                        if Instant::now() >= deadline {
                            next_resume = FiberResume::Slept;
                        } else {
                            self.inner.wake_queue.schedule(
                                deadline,
                                raw_ctx.self_pid,
                                &self.inner.dir,
                            );
                            self.wait_state = StackfulWaitState::Sleeping { deadline };
                            return FiberStep::WaitRecv;
                        }
                    }
                    FiberDesire::Send { dest, payload } => {
                        let res = match self.resolve_fiber_dest(&dest) {
                            Some(target_raw) => match slab_to_detached_term(&payload) {
                                Some(det) => self
                                    .inner
                                    .send_detached(target_raw, det)
                                    .map_err(|_| FiberSendError::NoProc),
                                None => Err(FiberSendError::VmStopped),
                            },
                            None => Err(FiberSendError::NoProc),
                        };
                        next_resume = FiberResume::SendResult(res);
                    }
                    FiberDesire::Cast { dest, payload } => {
                        let res = match self.resolve_fiber_dest(&dest) {
                            Some(target_raw) => {
                                let mut temp = RegionOwner::with_capacity(32, 8);
                                if let Some(msg_w) = slab_to_raw_word_on_owner(&mut temp, &payload)
                                {
                                    let cast_atom = self.inner.atoms.intern("$gen_cast");
                                    ensure_proc_vec_space(&mut temp.young, temp.young_top, 3);
                                    let idx = temp.young_top;
                                    temp.young[idx] = RawWord::tuple_header(2);
                                    temp.young[idx + 1] = RawWord::atom(cast_atom);
                                    temp.young[idx + 2] = msg_w;
                                    temp.young_top = idx + 3;
                                    let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
                                    let det = DetachedTerm::from_owner(&mut temp, tup);
                                    self.inner
                                        .send_detached(target_raw, det)
                                        .map_err(|_| FiberSendError::NoProc)
                                } else {
                                    Err(FiberSendError::VmStopped)
                                }
                            }
                            None => Err(FiberSendError::NoProc),
                        };
                        next_resume = FiberResume::SendResult(res);
                    }
                    FiberDesire::Reply { to, payload } => {
                        let mut temp = RegionOwner::with_capacity(32, 8);
                        let res = if let Some(reply_w) =
                            slab_to_raw_word_on_owner(&mut temp, &payload)
                            && let Some(tag_w) = slab_to_raw_word_on_owner(&mut temp, &to.tag_slab)
                        {
                            let actual_tag_w = if let Some(ref_id) = to.tag_ref_id {
                                alloc_local_ref_on_owner(&mut temp, ref_id)
                            } else {
                                tag_w
                            };
                            ensure_proc_vec_space(&mut temp.young, temp.young_top, 3);
                            let idx = temp.young_top;
                            temp.young[idx] = RawWord::tuple_header(2);
                            temp.young[idx + 1] = actual_tag_w;
                            temp.young[idx + 2] = reply_w;
                            temp.young_top = idx + 3;
                            let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
                            let det = DetachedTerm::from_owner(&mut temp, tup);
                            if let Some(ref_id) = to.tag_ref_id
                                && (ref_id & ALIAS_REF_FLAG) != 0
                            {
                                let _ =
                                    self.inner
                                        .dir
                                        .send_alias_reply(raw_ctx.self_pid, ref_id, det);
                                Ok(())
                            } else {
                                let target_raw = if to.raw_client.as_pid().is_some() {
                                    Some(to.raw_client)
                                } else {
                                    erly_pid_to_local_raw_word(
                                        &to.client_pid,
                                        self.inner.node_atom.as_str(),
                                        self.inner.creation(),
                                    )
                                };
                                match target_raw {
                                    Some(tr) => self
                                        .inner
                                        .send_detached(tr, det)
                                        .map_err(|_| FiberSendError::NoProc),
                                    None => Err(FiberSendError::NoProc),
                                }
                            }
                        } else {
                            Err(FiberSendError::VmStopped)
                        };
                        next_resume = FiberResume::SendResult(res);
                    }
                    FiberDesire::Call { dest, req, timeout } => {
                        self.notify_init_ready();
                        let Some(target_raw) = self.resolve_fiber_dest(&dest) else {
                            next_resume = FiberResume::CallResult(Err(FiberCallError::NoProc));
                            continue;
                        };
                        if target_raw == raw_ctx.self_pid {
                            next_resume = FiberResume::CallResult(Err(FiberCallError::CallingSelf));
                            continue;
                        }
                        let mon_ref = alloc_kernel_ref_id();
                        if !self.inner.dir.send_signal(
                            target_raw,
                            dreamvm_core_actor::SignalEnvelope::Monitor {
                                observer: raw_ctx.self_pid,
                                monitor_ref: mon_ref,
                                named_target_atom: 0,
                            },
                        ) {
                            next_resume = FiberResume::CallResult(Err(FiberCallError::NoProc));
                            continue;
                        }
                        let tag_ref_id = alloc_kernel_ref_id();
                        let mut temp = RegionOwner::with_capacity(32, 8);
                        let Some(req_w) = slab_to_raw_word_on_owner(&mut temp, &req) else {
                            next_resume = FiberResume::CallResult(Err(FiberCallError::VmStopped));
                            continue;
                        };
                        let tag_w = alloc_local_ref_on_owner(&mut temp, tag_ref_id);
                        let atom_gen_call = self.inner.atoms.intern("$gen_call");
                        ensure_proc_vec_space(&mut temp.young, temp.young_top, 7);
                        let from_idx = temp.young_top;
                        temp.young[from_idx] = RawWord::tuple_header(2);
                        temp.young[from_idx + 1] = raw_ctx.self_pid;
                        temp.young[from_idx + 2] = tag_w;
                        let from_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, from_idx);
                        let call_idx = from_idx + 3;
                        temp.young[call_idx] = RawWord::tuple_header(3);
                        temp.young[call_idx + 1] = RawWord::atom(atom_gen_call);
                        temp.young[call_idx + 2] = from_tup;
                        temp.young[call_idx + 3] = req_w;
                        temp.young_top = call_idx + 4;
                        let env_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, call_idx);
                        let env_det = DetachedTerm::from_owner(&mut temp, env_tup);
                        let _ = self.inner.send_detached(target_raw, env_det);

                        let deadline = Instant::now() + timeout;
                        self.inner
                            .wake_queue
                            .schedule(deadline, raw_ctx.self_pid, &self.inner.dir);
                        self.wait_state = StackfulWaitState::WaitingCall {
                            target_raw,
                            tag_ref_id,
                            mon_ref,
                            deadline,
                        };
                        return FiberStep::WaitRecv;
                    }
                    FiberDesire::Link { dest } => {
                        let res = match self.resolve_fiber_dest(&dest) {
                            Some(target_raw) => {
                                let _ = self.inner.dir.send_signal(
                                    raw_ctx.self_pid,
                                    dreamvm_core_actor::SignalEnvelope::Link { from: target_raw },
                                );
                                if !self.inner.dir.send_signal(
                                    target_raw,
                                    dreamvm_core_actor::SignalEnvelope::Link {
                                        from: raw_ctx.self_pid,
                                    },
                                ) {
                                    let noproc = DetachedTerm::immediate(RawWord::atom(
                                        self.inner.dir.atom_noproc,
                                    ));
                                    let _ = self.inner.dir.send_signal(
                                        raw_ctx.self_pid,
                                        dreamvm_core_actor::SignalEnvelope::Exit {
                                            from: target_raw,
                                            reason: noproc,
                                            linked: true,
                                            direct_kill: false,
                                        },
                                    );
                                }
                                Ok(())
                            }
                            None => Err(FiberSendError::NoProc),
                        };
                        next_resume = FiberResume::SendResult(res);
                    }
                    FiberDesire::Unlink { dest } => {
                        if let Some(target_raw) = self.resolve_fiber_dest(&dest) {
                            let _ = self.inner.dir.send_signal(
                                raw_ctx.self_pid,
                                dreamvm_core_actor::SignalEnvelope::Unlink {
                                    from: target_raw,
                                    unlink_id: 0,
                                },
                            );
                            let _ = self.inner.dir.send_signal(
                                target_raw,
                                dreamvm_core_actor::SignalEnvelope::Unlink {
                                    from: raw_ctx.self_pid,
                                    unlink_id: 0,
                                },
                            );
                        }
                        next_resume = FiberResume::SendResult(Ok(()));
                    }
                    FiberDesire::Monitor { dest } => {
                        let mon_ref = alloc_kernel_ref_id();
                        let low = mon_ref as u32;
                        let mid = (mon_ref >> 32) as u32;
                        let erly_ref = ErlRef::new(
                            self.inner.node_atom.clone(),
                            self.inner.creation(),
                            &[low, mid, 0],
                        )
                        .expect("3-word ErlRef");
                        match self.resolve_fiber_dest(&dest) {
                            Some(target_raw) => {
                                self.monitored_targets.insert(mon_ref, target_raw);
                                if !self.inner.dir.send_signal(
                                    target_raw,
                                    dreamvm_core_actor::SignalEnvelope::Monitor {
                                        observer: raw_ctx.self_pid,
                                        monitor_ref: mon_ref,
                                        named_target_atom: 0,
                                    },
                                ) {
                                    let noproc = DetachedTerm::immediate(RawWord::atom(
                                        self.inner.dir.atom_noproc,
                                    ));
                                    let _ = self.inner.dir.send_signal(
                                        raw_ctx.self_pid,
                                        dreamvm_core_actor::SignalEnvelope::Down {
                                            monitor_ref: mon_ref,
                                            dead_pid: target_raw,
                                            named_target_atom: 0,
                                            reason: noproc,
                                        },
                                    );
                                }
                            }
                            None => {
                                let noproc = DetachedTerm::immediate(RawWord::atom(
                                    self.inner.dir.atom_noproc,
                                ));
                                let _ = self.inner.dir.send_signal(
                                    raw_ctx.self_pid,
                                    dreamvm_core_actor::SignalEnvelope::Down {
                                        monitor_ref: mon_ref,
                                        dead_pid: raw_ctx.self_pid,
                                        named_target_atom: 0,
                                        reason: noproc,
                                    },
                                );
                            }
                        }
                        next_resume = FiberResume::Monitored(Ok(erly_ref));
                    }
                    FiberDesire::Demonitor { mref } => {
                        let ids = mref.ids();
                        let low = u64::from(ids.first().copied().unwrap_or(0));
                        let mid = u64::from(ids.get(1).copied().unwrap_or(0));
                        let mon_ref = low | (mid << 32);
                        if let Some(target_raw) = self.monitored_targets.remove(&mon_ref) {
                            let _ = self.inner.dir.send_signal(
                                target_raw,
                                dreamvm_core_actor::SignalEnvelope::Demonitor {
                                    observer: raw_ctx.self_pid,
                                    monitor_ref: mon_ref,
                                },
                            );
                        }
                        next_resume = FiberResume::EffectDone;
                    }
                    FiberDesire::Exit { dest, reason_atom } => {
                        let res = match self.resolve_fiber_dest(&dest) {
                            Some(target_raw) => {
                                let atom_id = self.inner.atoms.intern(&reason_atom);
                                let direct_kill = atom_id == self.inner.dir.atom_kill;
                                let _ = self.inner.dir.send_signal(
                                    target_raw,
                                    dreamvm_core_actor::SignalEnvelope::Exit {
                                        from: raw_ctx.self_pid,
                                        reason: DetachedTerm::immediate(RawWord::atom(atom_id)),
                                        linked: false,
                                        direct_kill,
                                    },
                                );
                                Ok(())
                            }
                            None => Err(FiberSendError::NoProc),
                        };
                        next_resume = FiberResume::SendResult(res);
                    }
                    FiberDesire::TrapExit { enabled } => {
                        self.wait_state = StackfulWaitState::PendingTrapExit {
                            next_resume: FiberResume::EffectDone,
                        };
                        let arg = RawWord::atom(if enabled { ATOM_TRUE } else { ATOM_FALSE });
                        return FiberStep::ApplyBeam {
                            mod_name: "__dreamvm_host".to_owned(),
                            fun_name: "set_trap_exit".to_owned(),
                            args: vec![arg],
                            catch_exceptions: true,
                        };
                    }
                    FiberDesire::Register { name } => {
                        let res = if name == "undefined" {
                            Err("cannot register reserved atom 'undefined'".to_owned())
                        } else {
                            let atom_id = self.inner.atoms.intern(&name);
                            if self.inner.dir.register_name(atom_id, raw_ctx.self_pid) {
                                Ok(())
                            } else {
                                Err(format!("name '{name}' is already registered"))
                            }
                        };
                        next_resume = FiberResume::Registered(res);
                    }
                    FiberDesire::ApplyBeam {
                        module,
                        function,
                        args,
                        catch_exceptions,
                    } => {
                        self.notify_init_ready();
                        let mut raw_args = Vec::with_capacity(args.len());
                        for slab in &args {
                            if let Some(w) = slab_to_raw_word_on_owner(raw_ctx.heap, slab) {
                                raw_args.push(w);
                            } else {
                                next_resume = FiberResume::ApplyResult(Err(
                                    dreamvm_fiber::FiberApplyError::VmStopped,
                                ));
                                continue 'step_loop;
                            }
                        }
                        self.wait_state = StackfulWaitState::WaitingApplyBeam { catch_exceptions };
                        return FiberStep::ApplyBeam {
                            mod_name: module,
                            fun_name: function,
                            args: raw_args,
                            catch_exceptions,
                        };
                    }
                    FiberDesire::EvalIsolated {
                        module,
                        function,
                        args,
                        timeout,
                    } => {
                        self.notify_init_ready();
                        #[cfg(not(feature = "beam"))]
                        {
                            let _ = (module, function, args, timeout);
                            next_resume = FiberResume::ApplyResult(Err(
                                dreamvm_fiber::FiberApplyError::BeamUnavailable,
                            ));
                        }
                        #[cfg(feature = "beam")]
                        {
                            let mut det_args = Vec::with_capacity(args.len());
                            for slab in &args {
                                if let Some(d) = slab_to_detached_term(slab) {
                                    det_args.push(d);
                                }
                            }
                            let arity = det_args.len() as u32;
                            let spawned = match &self.inner.backend {
                                CorePoolBackend::Beam(mtx) => {
                                    let guard = mtx
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                                    guard
                                        .as_ref()
                                        .map(|p| p.spawn_beam_mfa(&module, &function, &det_args))
                                }
                                CorePoolBackend::Native(_) => None,
                            };
                            if let Some(runner_pid) = spawned {
                                let deadline = Instant::now() + timeout;
                                let next_poll =
                                    (Instant::now() + Duration::from_micros(250)).min(deadline);
                                self.inner.wake_queue.schedule(
                                    next_poll,
                                    raw_ctx.self_pid,
                                    &self.inner.dir,
                                );
                                self.wait_state = StackfulWaitState::WaitingEvalIsolated {
                                    runner_pid,
                                    module,
                                    function,
                                    arity,
                                    deadline,
                                };
                                return FiberStep::WaitRecv;
                            }
                            next_resume = FiberResume::ApplyResult(Err(
                                dreamvm_fiber::FiberApplyError::BeamUnavailable,
                            ));
                        }
                    }
                },
            }
        }

        self.wait_state = StackfulWaitState::Ready(next_resume);
        FiberStep::Yield
    }
}

// ============================================================================
// Home 5: `CoreScopedCtx` (`CoreNode::with_process`, `!Send + !'static`)
// ============================================================================

/// Caller-stack process context lent to [`CoreNode::with_process`].
///
/// Deliberately `!Send` (`PhantomData<&'scope mut ()>`): closures passed to
/// `with_process` run on the caller's stack/executor and may freely borrow
/// `!Send` (`Rc<RefCell<_>>`) and `!'static` (`&mut local`) values while
/// operating as a real BEAM `Pid` with its own mailbox, process dictionary,
/// links/monitors, and `CoreResourceOwner`.
pub struct CoreScopedCtx<'scope, 'ctx> {
    raw_ctx: &'ctx mut ScopedProcessCtx<'scope>,
    inner: &'ctx Arc<CoreNodeInner>,
    owner: CoreResourceOwner,
    pdict: HashMap<String, DetachedTerm>,
    unread_stash: VecDeque<DetachedTerm>,
}

impl<'scope, 'ctx> CoreScopedCtx<'scope, 'ctx> {
    /// Returns the borrowed process's immediate `RawWord` PID.
    #[inline(always)]
    #[must_use]
    pub fn raw_pid(&self) -> RawWord {
        self.raw_ctx.self_pid()
    }

    /// Returns the borrowed process's canonical `erly_symbols::Pid`.
    #[must_use]
    pub fn self_pid(&self) -> ErlPid {
        self.inner.raw_to_erly_pid(self.raw_ctx.self_pid())
    }

    /// Borrows this scope's `CoreResourceOwner` capability; any resource bound
    /// to it fires `on_owner_down` when `with_process` returns, panics, or drops.
    #[inline(always)]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        &self.owner
    }

    /// Stores a typed value in this scoped process's process dictionary, returning
    /// the previous value if present.
    pub fn pdict_put<V, Prev>(&mut self, key: &str, val: &V) -> Result<Option<Prev>, CallError>
    where
        V: NifBeamEncode,
        Prev: for<'turn> NifBeamDecode<'turn>,
    {
        let det = encode_to_detached(val, &self.inner.atoms, Some(&self.inner.resources))
            .map_err(CallError::Encode)?;
        let prev = self.pdict.insert(key.to_owned(), det);
        match prev {
            Some(old) => decode_from_detached(&old, &self.inner.atoms, Some(&self.inner.resources))
                .map(Some)
                .map_err(|e| CallError::decode(self.inner.owned_term(&old), e)),
            None => Ok(None),
        }
    }

    /// Reads a typed value from this scoped process's process dictionary.
    pub fn pdict_get<V>(&self, key: &str) -> Result<Option<V>, CoreDecodeError>
    where
        V: for<'turn> NifBeamDecode<'turn>,
    {
        let Some(det) = self.pdict.get(key) else {
            return Ok(None);
        };
        decode_from_detached(det, &self.inner.atoms, Some(&self.inner.resources)).map(Some)
    }

    /// Sends a typed `BeamEncode` message to `target`.
    pub fn send<M: NifBeamEncode>(
        &mut self,
        target: impl Into<CoreDest>,
        msg: &M,
    ) -> Result<(), SendError> {
        let dst = target.into();
        let Some(target_raw) = self.inner.send_target(&dst)? else {
            return Ok(());
        };
        let w = encode_nif_on_owner(
            msg,
            &mut self.raw_ctx.heap,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(SendError::Encode)?;
        let det = DetachedTerm::from_owner(&mut self.raw_ctx.heap, w);
        self.raw_ctx.send(target_raw, det);
        Ok(())
    }

    /// Receives a typed `BeamDecode` message within `timeout`.
    pub fn recv_timeout<M>(&mut self, timeout: Duration) -> Result<M, CoreRecvTimeoutError>
    where
        M: for<'turn> NifBeamDecode<'turn>,
    {
        let det_opt = if let Some(stashed) = self.unread_stash.pop_front() {
            Some(stashed)
        } else {
            self.raw_ctx.recv_timeout(timeout)
        };
        let Some(det) = det_opt else {
            return Err(CoreRecvTimeoutError::Timeout);
        };
        decode_from_detached(&det, &self.inner.atoms, Some(&self.inner.resources))
            .map_err(CoreRecvTimeoutError::Decode)
    }

    /// Synchronous OTP `$gen_call` using this borrowed process's real `Pid` & mailbox!
    pub fn call<Req, Resp>(
        &mut self,
        target: impl Into<CoreDest>,
        req: &Req,
        timeout: Duration,
    ) -> Result<Resp, CallError>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let dst = target.into();
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return Err(CallError::noproc());
        };
        if target_raw == self.raw_ctx.self_pid() {
            return Err(CallError::CallingSelf);
        }
        let mon_ref = self.raw_ctx.monitor(target_raw);
        let tag_ref_id = alloc_kernel_ref_id();
        let req_w = encode_nif_on_owner(
            req,
            &mut self.raw_ctx.heap,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(CallError::Encode)?;
        let tag_w = alloc_local_ref_on_owner(&mut self.raw_ctx.heap, tag_ref_id);
        let atom_gen_call = self.inner.atoms.intern("$gen_call");
        ensure_proc_vec_space(&mut self.raw_ctx.heap.young, self.raw_ctx.heap.young_top, 7);
        let from_idx = self.raw_ctx.heap.young_top;
        self.raw_ctx.heap.young[from_idx] = RawWord::tuple_header(2);
        self.raw_ctx.heap.young[from_idx + 1] = self.raw_ctx.self_pid();
        self.raw_ctx.heap.young[from_idx + 2] = tag_w;
        let from_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, from_idx);
        let call_idx = from_idx + 3;
        self.raw_ctx.heap.young[call_idx] = RawWord::tuple_header(3);
        self.raw_ctx.heap.young[call_idx + 1] = RawWord::atom(atom_gen_call);
        self.raw_ctx.heap.young[call_idx + 2] = from_tup;
        self.raw_ctx.heap.young[call_idx + 3] = req_w;
        self.raw_ctx.heap.young_top = call_idx + 4;
        let env_tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, call_idx);
        let env_det = DetachedTerm::from_owner(&mut self.raw_ctx.heap, env_tup);
        self.raw_ctx.send(target_raw, env_det);

        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(CallError::Timeout);
            }
            let Some(msg_det) = self.raw_ctx.recv_timeout(rem) else {
                return Err(CallError::Timeout);
            };
            match match_sync_call_msg(&mut self.raw_ctx.heap, &msg_det, tag_ref_id, mon_ref) {
                Some(SyncCallMatch::Reply(reply_det)) => {
                    return decode_from_detached(
                        &reply_det,
                        &self.inner.atoms,
                        Some(&self.inner.resources),
                    )
                    .map_err(|e| CallError::decode(self.inner.owned_term(&reply_det), e));
                }
                Some(SyncCallMatch::Down(reason_det)) => {
                    return Err(CallError::ServerDown(self.inner.owned_term(&reason_det)));
                }
                None => self.unread_stash.push_back(msg_det),
            }
        }
    }
}

// ============================================================================
// `CoreProcessSpec` Builders
// ============================================================================

type AsyncFactoryFn = Box<
    dyn FnOnce(CoreAsyncCtx) -> Pin<Box<dyn Future<Output = RawWord> + Send + 'static>>
        + Send
        + 'static,
>;
type ThreadBodyFn =
    Box<dyn FnOnce(&mut CoreThreadCtx<'_>) -> Result<DetachedTerm, DetachedTerm> + Send + 'static>;
type ThreadFinalizerFn = Box<dyn FnOnce() + Send + 'static>;

enum CoreProcessSpecKind {
    Async(AsyncFactoryFn),
    Thread {
        body: ThreadBodyFn,
        finalizer: Option<ThreadFinalizerFn>,
    },
    Fiber(Box<dyn FnOnce(Arc<CoreNodeInner>) -> Box<dyn FiberCoroutine> + Send + 'static>),
}

/// Unified process specification builder for `CoreNode::spawn_process`.
pub struct CoreProcessSpec {
    registered_name: Option<String>,
    initial_link: Option<RawWord>,
    kind: CoreProcessSpecKind,
}

impl CoreProcessSpec {
    /// Builds an `AsyncFutureHome` process specification (`HomeTag::RustAsync`).
    pub fn async_fn<F, Fut>(factory: F) -> Self
    where
        F: FnOnce(CoreAsyncCtx) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self {
            registered_name: None,
            initial_link: None,
            kind: CoreProcessSpecKind::Async(Box::new(move |ctx| {
                Box::pin(async move {
                    factory(ctx).await;
                    RawWord::atom(ATOM_OK)
                })
            })),
        }
    }

    /// Builds a bounded OS-thread process specification (`HomeTag::RustThread`).
    pub fn thread<F>(body: F) -> Self
    where
        F: FnOnce(&mut CoreThreadCtx<'_>) -> Result<(), String> + Send + 'static,
    {
        Self {
            registered_name: None,
            initial_link: None,
            kind: CoreProcessSpecKind::Thread {
                body: Box::new(move |ctx| {
                    let atoms = Arc::clone(&ctx.inner.atoms);
                    match body(ctx) {
                        Ok(()) => Ok(DetachedTerm::immediate(RawWord::atom(ATOM_OK))),
                        Err(reason) => {
                            let id = atoms.intern(&reason);
                            Err(DetachedTerm::immediate(RawWord::atom(id)))
                        }
                    }
                }),
                finalizer: None,
            },
        }
    }

    /// Attaches a teardown finalizer to a `CoreProcessSpec::thread` spec.
    /// The finalizer executes synchronously before `DrainThreadIdle` releases
    /// the `ThreadTierPool` permit!
    #[must_use]
    pub fn with_finalizer<Fin>(mut self, finalizer: Fin) -> Self
    where
        Fin: FnOnce() + Send + 'static,
    {
        if let CoreProcessSpecKind::Thread {
            finalizer: slot, ..
        } = &mut self.kind
        {
            *slot = Some(Box::new(finalizer));
        }
        self
    }

    /// Builds a scheduler-pinned cooperative fiber specification (`HomeTag::RustFiber`).
    pub fn fiber<C: CoreFiberCoroutine>(coro: C) -> Self {
        Self {
            registered_name: None,
            initial_link: None,
            kind: CoreProcessSpecKind::Fiber(Box::new(move |inner| {
                Box::new(CoreFiberAdapter {
                    cached_owner: None,
                    coro,
                    atoms: Arc::clone(&inner.atoms),
                    resources: Arc::clone(&inner.resources),
                    owners: Arc::clone(&inner.owners),
                    finished: None,
                })
            })),
        }
    }

    /// Builds a straight-line stackful `dreamvm_fiber::Fiber` specification (`ADR 0033`).
    pub fn stackful_fiber<F>(stack_bytes: usize, trap_exit: bool, body: F) -> Self
    where
        F: FnOnce(&mut dreamvm_fiber::Fiber<'_>) -> Result<(), FiberExit> + Send + 'static,
    {
        Self::stackful_fiber_with_init(stack_bytes, trap_exit, None, body)
    }

    pub(crate) fn stackful_fiber_with_init<F>(
        stack_bytes: usize,
        trap_exit: bool,
        on_init: Option<FiberInitCallback>,
        body: F,
    ) -> Self
    where
        F: FnOnce(&mut dreamvm_fiber::Fiber<'_>) -> Result<(), FiberExit> + Send + 'static,
    {
        Self {
            registered_name: None,
            initial_link: None,
            kind: CoreProcessSpecKind::Fiber(Box::new(move |inner| {
                let coro = PinnedCoroutine::from_body(
                    FiberBuild {
                        label: "fiber".to_owned(),
                        stack_bytes,
                    },
                    body,
                )
                .expect("allocate stackful fiber coroutine stack");
                Box::new(StackfulFiberDriver {
                    cached_owner: None,
                    coro,
                    inner,
                    initial_trap_exit: trap_exit.then_some(true),
                    on_init,
                    unread_stash: VecDeque::new(),
                    monitored_targets: HashMap::new(),
                    wait_state: StackfulWaitState::Initial,
                })
            })),
        }
    }

    /// Atomically links the spawned process with `parent_raw_pid`.
    #[must_use]
    pub const fn link_to(mut self, parent_raw_pid: RawWord) -> Self {
        self.initial_link = Some(parent_raw_pid);
        self
    }

    /// Atomically registers `name` for the spawned process.
    #[must_use]
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.registered_name = Some(name.into());
        self
    }
}

// ============================================================================
// `CoreNode`, `CoreVmConfig`, `CoreVmBuilder`, `CoreVm`, & `CoreSimVm`
// ============================================================================

/// Cloneable off-scheduler handle into a running [`CoreVm`].
#[derive(Clone)]
pub struct CoreNode {
    pub(crate) inner: Arc<CoreNodeInner>,
}

impl std::fmt::Debug for CoreNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreNode")
            .field("name", &self.inner.node_name_obj)
            .field("creation", &self.inner.creation())
            .finish()
    }
}

impl CoreNode {
    /// Returns the node's [`NodeName`].
    #[inline(always)]
    #[must_use]
    pub fn name(&self) -> &NodeName {
        &self.inner.node_name_obj
    }

    /// Returns the node's shared [`AtomTable`].
    #[inline(always)]
    #[must_use]
    pub fn atoms(&self) -> &Arc<AtomTable> {
        &self.inner.atoms
    }

    /// Returns the node's shared [`PidSlotDirectory`].
    #[inline(always)]
    #[must_use]
    pub fn directory(&self) -> &Arc<PidSlotDirectory> {
        &self.inner.dir
    }

    /// Returns the node's shared [`SharedColdResourceTable`].
    #[inline(always)]
    #[must_use]
    pub fn resource_table(&self) -> &Arc<SharedColdResourceTable> {
        &self.inner.resources
    }

    /// Returns the node's [`NodeIdentityTable`].
    #[inline(always)]
    #[must_use]
    pub fn node_table(&self) -> &Arc<NodeIdentityTable> {
        &self.inner.nodes
    }

    /// Returns the node's [`CoreResourceOwnerRegistry`].
    #[inline(always)]
    #[must_use]
    pub fn owner_registry(&self) -> &Arc<CoreResourceOwnerRegistry> {
        &self.inner.owners
    }

    /// Returns the node's [`ThreadTierPool`].
    #[inline(always)]
    #[must_use]
    pub fn thread_pool(&self) -> &Arc<ThreadTierPool> {
        &self.inner.thread_pool
    }

    /// Returns the VM's isolated [`EnvStore`].
    #[inline(always)]
    #[must_use]
    pub fn env_store(&self) -> &Arc<EnvStore> {
        &self.inner.env_store
    }

    /// Returns the VM's [`CodePath`] handle when running in `beam` mode.
    #[cfg(feature = "beam")]
    #[inline(always)]
    #[must_use]
    pub fn code_path(&self) -> Option<&Arc<std::sync::RwLock<CodePath>>> {
        self.inner.code_path.as_ref()
    }

    /// Interns a runtime atom in this VM's `AtomTable`.
    #[inline]
    #[must_use]
    pub fn intern_atom(&self, name: &str) -> u32 {
        self.inner.atoms.intern(name)
    }

    /// Resolves a locally registered process name to its live [`CoreProcessHandle`].
    #[must_use]
    pub fn whereis(&self, name: &str) -> Option<CoreProcessHandle> {
        let atom_id = lookup_atom_existing(&self.inner.atoms, name)?;
        let raw_pid = self.inner.dir.whereis_name(atom_id)?;
        Some(CoreProcessHandle {
            raw_pid,
            erly_pid: self.inner.raw_to_erly_pid(raw_pid),
            node: self.clone(),
        })
    }

    pub(crate) fn handle_for_raw(&self, raw_pid: RawWord) -> CoreProcessHandle {
        CoreProcessHandle {
            raw_pid,
            erly_pid: self.inner.raw_to_erly_pid(raw_pid),
            node: self.clone(),
        }
    }

    pub(crate) fn send_raw_detached(
        &self,
        target: RawWord,
        payload: DetachedTerm,
    ) -> Result<(), SendError> {
        self.inner.send_detached(target, payload)
    }

    /// Checks whether `raw_pid` is currently alive in `PidSlotDirectory`.
    #[inline]
    #[must_use]
    pub fn is_alive_raw(&self, raw_pid: RawWord) -> bool {
        self.inner.dir.is_alive(raw_pid)
    }

    /// Validates fiber scheduler pinning (`MigrationError::PinnedFiberSystemLimit`).
    pub const fn try_migrate_pinned_fiber(&self) -> Result<(), MigrationError> {
        Err(MigrationError::PinnedFiberSystemLimit)
    }

    /// Sends a typed `BeamEncode` message to `target`.
    pub fn send<M: NifBeamEncode>(
        &self,
        target: impl Into<CoreDest>,
        msg: &M,
    ) -> Result<(), SendError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(SendError::VmStopped);
        }
        let dst = target.into();
        let Some(target_raw) = self.inner.send_target(&dst)? else {
            return Ok(());
        };
        let payload = encode_to_detached(msg, &self.inner.atoms, Some(&self.inner.resources))
            .map_err(SendError::Encode)?;
        self.inner.send_detached(target_raw, payload)
    }

    /// Sends an OTP `$gen_cast` (`{'$gen_cast', Msg}`) to `target`.
    pub fn cast<M: NifBeamEncode>(
        &self,
        target: impl Into<CoreDest>,
        msg: &M,
    ) -> Result<(), SendError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(SendError::VmStopped);
        }
        let dst = target.into();
        let Some(target_raw) = self.inner.send_target(&dst)? else {
            return Ok(());
        };
        let mut temp = RegionOwner::with_capacity(16, 8);
        let msg_w = encode_nif_on_owner(
            msg,
            &mut temp,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(SendError::Encode)?;
        let cast_atom = self.inner.atoms.intern("$gen_cast");
        ensure_proc_vec_space(&mut temp.young, temp.young_top, 3);
        let idx = temp.young_top;
        temp.young[idx] = RawWord::tuple_header(2);
        temp.young[idx + 1] = RawWord::atom(cast_atom);
        temp.young[idx + 2] = msg_w;
        temp.young_top = idx + 3;
        let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
        let det = DetachedTerm::from_owner(&mut temp, tup);
        self.inner.send_detached(target_raw, det)
    }

    /// Answers a [`CoreDeferredReply`] from any off-scheduler task or thread,
    /// routing through the caller's one-shot alias when present so timed-out
    /// callers never receive stale mailbox messages!
    pub fn reply_deferred<R: NifBeamEncode>(
        &self,
        deferred: CoreDeferredReply,
        reply: &R,
    ) -> Result<(), SendError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(SendError::VmStopped);
        }
        let mut temp = RegionOwner::with_capacity(16, 8);
        let reply_w = encode_nif_on_owner(
            reply,
            &mut temp,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(SendError::Encode)?;
        let tag_w = if let Some(ref_id) = deferred.from.tag_ref_id {
            alloc_local_ref_on_owner(&mut temp, ref_id)
        } else {
            deferred.from.raw_tag
        };
        ensure_proc_vec_space(&mut temp.young, temp.young_top, 3);
        let idx = temp.young_top;
        temp.young[idx] = RawWord::tuple_header(2);
        temp.young[idx + 1] = tag_w;
        temp.young[idx + 2] = reply_w;
        temp.young_top = idx + 3;
        let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
        let det = DetachedTerm::from_owner(&mut temp, tup);
        if let Some(ref_id) = deferred.from.tag_ref_id
            && (ref_id & ALIAS_REF_FLAG) != 0
        {
            let _ = self.inner.dir.send_alias_reply(RawWord::nil(), ref_id, det);
            Ok(())
        } else {
            self.inner.send_detached(deferred.from.client_pid, det)
        }
    }

    /// Delivers an external exit signal to `raw_pid`.
    pub fn exit_raw(&self, raw_pid: RawWord, reason_atom: &str) -> bool {
        let synthetic_from = RawWord::local_pid(0, 1, 0);
        self.exit_raw_from(synthetic_from, raw_pid, reason_atom)
    }

    /// Delivers an exit signal from `from_pid` to `raw_pid`.
    pub fn exit_raw_from(&self, from_pid: RawWord, raw_pid: RawWord, reason_atom: &str) -> bool {
        let atom_id = self.inner.atoms.intern(reason_atom);
        let reason = DetachedTerm::immediate(RawWord::atom(atom_id));
        let direct_kill = atom_id == self.inner.dir.atom_kill;
        self.inner.dir.send_signal(
            raw_pid,
            dreamvm_core_actor::SignalEnvelope::Exit {
                from: from_pid,
                reason,
                linked: false,
                direct_kill,
            },
        )
    }

    /// Spawns any [`CoreProcessSpec`] (`async_fn`, `thread`, or `fiber`) on this VM.
    pub fn spawn_process(
        &self,
        spec: CoreProcessSpec,
    ) -> Result<CoreProcessHandle, CoreSpawnError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CoreSpawnError::VmStopped);
        }
        if let Some(ref name) = spec.registered_name {
            if name == "undefined" {
                return Err(CoreSpawnError::NameRegistrationFailed(name.clone()));
            }
            if let Some(atom_id) = lookup_atom_existing(&self.inner.atoms, name)
                && self.inner.dir.whereis_name(atom_id).is_some()
            {
                return Err(CoreSpawnError::NameRegistrationFailed(name.clone()));
            }
        }

        // The pools register the name before the body runs.
        let name_atom = spec
            .registered_name
            .as_deref()
            .map(|name| self.inner.atoms.intern(name));
        let raw_pid = match spec.kind {
            CoreProcessSpecKind::Async(factory) => {
                let inner_c = Arc::clone(&self.inner);
                let tokio_handle = self.inner.tokio.clone();
                match &self.inner.backend {
                    #[cfg(feature = "beam")]
                    CorePoolBackend::Beam(mtx) => {
                        let guard = mtx
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(pool) = guard.as_ref() else {
                            return Err(CoreSpawnError::VmStopped);
                        };
                        pool.spawn_async_future(name_atom, move |handle| {
                            let cpid = CorePid::from_raw(handle.self_pid())
                                .unwrap_or_else(|| CorePid::new(0, 1));
                            let owner = inner_c.owners.owner_for(cpid);
                            let drop_guard = OwnerDownOnDrop {
                                owners: Arc::clone(&inner_c.owners),
                                pid: cpid,
                            };
                            let ctx = CoreAsyncCtx {
                                handle,
                                inner: inner_c,
                                owner,
                            };
                            EnterTokio {
                                handle: tokio_handle,
                                future: Box::pin(async move {
                                    let _keep = drop_guard;
                                    factory(ctx).await
                                }),
                            }
                        })
                    }
                    CorePoolBackend::Native(mtx) => {
                        let guard = mtx
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(pool) = guard.as_ref() else {
                            return Err(CoreSpawnError::VmStopped);
                        };
                        pool.spawn_async_future(name_atom, move |handle| {
                            let cpid = CorePid::from_raw(handle.self_pid())
                                .unwrap_or_else(|| CorePid::new(0, 1));
                            let owner = inner_c.owners.owner_for(cpid);
                            let drop_guard = OwnerDownOnDrop {
                                owners: Arc::clone(&inner_c.owners),
                                pid: cpid,
                            };
                            let ctx = CoreAsyncCtx {
                                handle,
                                inner: inner_c,
                                owner,
                            };
                            EnterTokio {
                                handle: tokio_handle,
                                future: Box::pin(async move {
                                    let _keep = drop_guard;
                                    factory(ctx).await
                                }),
                            }
                        })
                    }
                }
            }
            CoreProcessSpecKind::Thread { body, finalizer } => {
                let inner_c = Arc::clone(&self.inner);
                let timeout = self.inner.thread_acquire_timeout;
                match &self.inner.backend {
                    #[cfg(feature = "beam")]
                    CorePoolBackend::Beam(mtx) => {
                        let guard = mtx
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(pool) = guard.as_ref() else {
                            return Err(CoreSpawnError::VmStopped);
                        };
                        let spawned = pool.spawn_thread(
                            name_atom,
                            &self.inner.thread_pool,
                            timeout,
                            move |tctx| {
                                let cpid = CorePid::from_raw(tctx.self_pid())
                                    .unwrap_or_else(|| CorePid::new(0, 1));
                                let owner = inner_c.owners.owner_for(cpid);
                                let _drop_guard = OwnerDownOnDrop {
                                    owners: Arc::clone(&inner_c.owners),
                                    pid: cpid,
                                };
                                let panic_atom = inner_c.atoms.intern("rust_panic");
                                let _tokio = inner_c.tokio.enter();
                                let mut wrapped = CoreThreadCtx {
                                    raw_ctx: tctx,
                                    inner: Arc::clone(&inner_c),
                                    owner,
                                    unread_stash: VecDeque::new(),
                                };
                                let res = catch_unwind(AssertUnwindSafe(|| body(&mut wrapped)));
                                drop(wrapped);
                                if let Some(fin) = finalizer {
                                    let _ = catch_unwind(AssertUnwindSafe(fin));
                                }
                                match res {
                                    Ok(r) => r,
                                    Err(_) => {
                                        Err(DetachedTerm::immediate(RawWord::atom(panic_atom)))
                                    }
                                }
                            },
                        );
                        spawned.map(|(pid, join, _)| {
                            self.inner
                                .thread_joins
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push(join);
                            pid
                        })
                    }
                    CorePoolBackend::Native(mtx) => {
                        let guard = mtx
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(pool) = guard.as_ref() else {
                            return Err(CoreSpawnError::VmStopped);
                        };
                        let spawned = pool.spawn_thread(
                            name_atom,
                            &self.inner.thread_pool,
                            timeout,
                            move |tctx| {
                                let cpid = CorePid::from_raw(tctx.self_pid())
                                    .unwrap_or_else(|| CorePid::new(0, 1));
                                let owner = inner_c.owners.owner_for(cpid);
                                let _drop_guard = OwnerDownOnDrop {
                                    owners: Arc::clone(&inner_c.owners),
                                    pid: cpid,
                                };
                                let _tokio = inner_c.tokio.enter();
                                let mut wrapped = CoreThreadCtx {
                                    raw_ctx: tctx,
                                    inner: Arc::clone(&inner_c),
                                    owner,
                                    unread_stash: VecDeque::new(),
                                };
                                body(&mut wrapped)
                            },
                            finalizer,
                        );
                        spawned.map(|(pid, join, _)| {
                            self.inner
                                .thread_joins
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .push(join);
                            pid
                        })
                    }
                }
            }
            CoreProcessSpecKind::Fiber(coro_builder) => {
                let coro = coro_builder(Arc::clone(&self.inner));
                struct BoxedCoro(Box<dyn FiberCoroutine>);
                impl FiberCoroutine for BoxedCoro {
                    fn resume(&mut self, ctx: &mut FiberCtx<'_>) -> FiberStep {
                        self.0.resume(ctx)
                    }
                    fn pinned_roots_mut(&mut self) -> &mut [RawWord] {
                        self.0.pinned_roots_mut()
                    }
                }
                match &self.inner.backend {
                    #[cfg(feature = "beam")]
                    CorePoolBackend::Beam(mtx) => {
                        let guard = mtx
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(pool) = guard.as_ref() else {
                            return Err(CoreSpawnError::VmStopped);
                        };
                        pool.spawn_fiber(name_atom, BoxedCoro(coro))
                    }
                    CorePoolBackend::Native(mtx) => {
                        let guard = mtx
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(pool) = guard.as_ref() else {
                            return Err(CoreSpawnError::VmStopped);
                        };
                        pool.spawn_fiber(name_atom, BoxedCoro(coro))
                    }
                }
            }
        }
        .map_err(|refusal| CoreSpawnError::refused(refusal, spec.registered_name.as_deref()))?;

        if let Some(parent_raw) = spec.initial_link {
            let _ = self.inner.dir.send_signal(
                raw_pid,
                dreamvm_core_actor::SignalEnvelope::Link { from: parent_raw },
            );
            if !self.inner.dir.send_signal(
                parent_raw,
                dreamvm_core_actor::SignalEnvelope::Link { from: raw_pid },
            ) {
                let noproc = DetachedTerm::immediate(RawWord::atom(self.inner.dir.atom_noproc));
                let _ = self.inner.dir.send_signal(
                    raw_pid,
                    dreamvm_core_actor::SignalEnvelope::Exit {
                        from: parent_raw,
                        reason: noproc,
                        linked: true,
                        direct_kill: false,
                    },
                );
            }
        }

        Ok(CoreProcessHandle {
            raw_pid,
            erly_pid: self.inner.raw_to_erly_pid(raw_pid),
            node: self.clone(),
        })
    }

    /// Spawns a [`CoreTypedService`] actor (optionally registered under `name`),
    /// executing [`CoreTypedService::init`] before publishing the service!
    pub fn spawn_service<S: CoreTypedService>(
        &self,
        state: S,
        name: Option<&str>,
    ) -> Result<CoreProcessHandle, CoreSpawnError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CoreSpawnError::VmStopped);
        }
        if let Some(reg_name) = name {
            if reg_name == "undefined" {
                return Err(CoreSpawnError::NameRegistrationFailed(reg_name.to_owned()));
            }
            if let Some(atom_id) = lookup_atom_existing(&self.inner.atoms, reg_name)
                && self.inner.dir.whereis_name(atom_id).is_some()
            {
                return Err(CoreSpawnError::NameRegistrationFailed(reg_name.to_owned()));
            }
        }

        let (sched_id, raw_pid, slot_idx) = self
            .inner
            .dir
            .try_reserve_pid_round_robin()
            .ok_or(CoreSpawnError::ProcessLimitReached)?;
        let mut adapter = CoreTypedServiceAdapter::new(
            state,
            Arc::clone(&self.inner.atoms),
            Arc::clone(&self.inner.resources),
            Arc::clone(&self.inner.owners),
        );
        if let Err(reason) = adapter.run_init(raw_pid) {
            self.inner.dir.release_pid(raw_pid);
            return Err(CoreSpawnError::InitFailed(reason));
        }

        if let Some(reg_name) = name {
            let name_atom = self.inner.atoms.intern(reg_name);
            if !self.inner.dir.register_name(name_atom, raw_pid) {
                self.inner.dir.release_pid(raw_pid);
                return Err(CoreSpawnError::NameRegistrationFailed(reg_name.to_owned()));
            }
        }

        let cpid = CorePid::from_raw(raw_pid).unwrap_or_else(|| CorePid::new(0, 1));
        struct GuardedSvc {
            // `_guard` MUST precede `inner` so `OwnerDownOnDrop` fires while `inner`'s
            // `CoreResource` handles are still alive!
            _guard: OwnerDownOnDrop,
            inner: Box<dyn ServiceHomeObj>,
        }
        impl ServiceHomeObj for GuardedSvc {
            fn step_message(
                &mut self,
                self_pid: RawWord,
                msg: RawWord,
                atom_gen_call: u32,
                atom_gen_cast: u32,
                heap: &mut RegionOwner,
                outbound: &mut Vec<(RawWord, DetachedTerm)>,
                alias_outbound: &mut Vec<(u64, DetachedTerm)>,
            ) -> dreamvm_core_actor::ServiceTurnStep {
                self.inner.step_message(
                    self_pid,
                    msg,
                    atom_gen_call,
                    atom_gen_cast,
                    heap,
                    outbound,
                    alias_outbound,
                )
            }

            fn resume_after_apply(
                &mut self,
                self_pid: RawWord,
                outcome: dreamvm_core_actor::BoundaryOutcome,
                heap: &mut RegionOwner,
                outbound: &mut Vec<(RawWord, DetachedTerm)>,
                alias_outbound: &mut Vec<(u64, DetachedTerm)>,
            ) -> dreamvm_core_actor::ServiceTurnStep {
                self.inner
                    .resume_after_apply(self_pid, outcome, heap, outbound, alias_outbound)
            }

            fn trap_exit(&self) -> bool {
                self.inner.trap_exit()
            }
        }

        let svc_box: Box<dyn ServiceHomeObj> = Box::new(GuardedSvc {
            inner: Box::new(adapter),
            _guard: OwnerDownOnDrop {
                owners: Arc::clone(&self.inner.owners),
                pid: cpid,
            },
        });

        self.inner.dir.shards[sched_id as usize].enqueue_spawn(dreamvm_core_actor::PendingSpawn {
            pid: raw_pid,
            slot_idx,
            target: dreamvm_core_actor::SpawnTarget::RustService(svc_box),
            initial_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: dreamvm_core_actor::SpawnMemOpts::default(),
        });

        Ok(CoreProcessHandle {
            raw_pid,
            erly_pid: self.inner.raw_to_erly_pid(raw_pid),
            node: self.clone(),
        })
    }

    /// Lends a reusable real `Actor` `Pid`, mailbox, process dictionary, and
    /// `CoreResourceOwner` to a caller-stack closure (`!Send + !'static` allowed!).
    ///
    /// Normal return closes the actor with `:normal` and fires `on_owner_down`;
    /// panicking or dropping early emits `AbortKilled` and fires `on_owner_down`
    /// before resuming unwind!
    pub fn with_process<F, R>(&self, f: F) -> Result<R, CoreSpawnError>
    where
        F: FnOnce(&mut CoreScopedCtx<'_, '_>) -> R,
    {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CoreSpawnError::VmStopped);
        }
        let inner_ref = &self.inner;
        let run_scoped = |raw_ctx: &mut ScopedProcessCtx<'_>| -> R {
            let cpid = CorePid::from_raw(raw_ctx.self_pid()).unwrap_or_else(|| CorePid::new(0, 1));
            let owner = inner_ref.owners.owner_for(cpid);
            let _owner_guard = OwnerDownOnDrop {
                owners: Arc::clone(&inner_ref.owners),
                pid: cpid,
            };
            let mut scoped = CoreScopedCtx {
                raw_ctx,
                inner: inner_ref,
                owner,
                pdict: HashMap::new(),
                unread_stash: VecDeque::new(),
            };
            f(&mut scoped)
        };

        let unwind_res = match &self.inner.backend {
            #[cfg(feature = "beam")]
            CorePoolBackend::Beam(mtx) => {
                let pool_guard = mtx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(pool) = pool_guard.as_ref() else {
                    return Err(CoreSpawnError::VmStopped);
                };
                let (sched_id, pid, slot_idx) = pool
                    .dir
                    .try_reserve_pid_round_robin()
                    .ok_or(CoreSpawnError::ProcessLimitReached)?;
                let bridge = Arc::new(dreamvm_core_actor::ScopedBridge::new());
                let dir_wake = Arc::clone(&pool.dir);
                let wake_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                    let _ = dir_wake.send_signal(pid, dreamvm_core_actor::SignalEnvelope::PollHome);
                });
                pool.dir.shards[sched_id as usize].enqueue_spawn(
                    dreamvm_core_actor::PendingSpawn {
                        pid,
                        slot_idx,
                        target: dreamvm_core_actor::SpawnTarget::RustScoped(Arc::clone(&bridge)),
                        initial_link: None,
                        initial_monitor: None,
                        young_cap: 128,
                        old_cap: 128,
                        mem_opts: dreamvm_core_actor::SpawnMemOpts::default(),
                    },
                );
                drop(pool_guard);
                let mut raw_ctx = ScopedProcessCtx::new(pid, bridge, wake_fn);
                let res = catch_unwind(AssertUnwindSafe(|| run_scoped(&mut raw_ctx)));
                if res.is_ok() {
                    raw_ctx.finish_cleanly(DetachedTerm::immediate(RawWord::atom(ATOM_OK)));
                }
                res
            }
            CorePoolBackend::Native(mtx) => {
                let pool_guard = mtx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(pool) = pool_guard.as_ref() else {
                    return Err(CoreSpawnError::VmStopped);
                };
                let (sched_id, pid, slot_idx) = pool
                    .dir
                    .try_reserve_pid_round_robin()
                    .ok_or(CoreSpawnError::ProcessLimitReached)?;
                let bridge = Arc::new(dreamvm_core_actor::ScopedBridge::new());
                let dir_wake = Arc::clone(&pool.dir);
                let wake_fn: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                    let _ = dir_wake.send_signal(pid, dreamvm_core_actor::SignalEnvelope::PollHome);
                });
                pool.dir.shards[sched_id as usize].enqueue_spawn(
                    dreamvm_core_actor::PendingSpawn {
                        pid,
                        slot_idx,
                        target: dreamvm_core_actor::SpawnTarget::RustScoped(Arc::clone(&bridge)),
                        initial_link: None,
                        initial_monitor: None,
                        young_cap: 128,
                        old_cap: 128,
                        mem_opts: dreamvm_core_actor::SpawnMemOpts::default(),
                    },
                );
                drop(pool_guard);
                let mut raw_ctx = ScopedProcessCtx::new(pid, bridge, wake_fn);
                let res = catch_unwind(AssertUnwindSafe(|| run_scoped(&mut raw_ctx)));
                if res.is_ok() {
                    raw_ctx.finish_cleanly(DetachedTerm::immediate(RawWord::atom(ATOM_OK)));
                }
                res
            }
        };

        match unwind_res {
            Ok(val) => Ok(val),
            Err(payload) => resume_unwind(payload),
        }
    }

    /// Synchronous host-thread OTP `$gen_call` executed via [`Self::with_process`].
    pub fn call_blocking<Req, Resp>(
        &self,
        target: impl Into<CoreDest>,
        req: &Req,
        timeout: Duration,
    ) -> Result<Resp, CallError>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let dst = target.into();
        self.with_process(|ctx| ctx.call(dst, req, timeout))
            .map_err(|_| CallError::VmStopped)?
    }

    /// Waits for `raw_pid` to exit, up to `timeout` when one is given, and
    /// returns its exit reason; `noproc` when it is already gone.
    pub fn wait_raw_blocking(
        &self,
        raw_pid: RawWord,
        timeout: Option<Duration>,
    ) -> Result<OwnedTerm, WaitError> {
        self.with_process(|ctx| {
            let mon_ref = ctx.raw_ctx.monitor(raw_pid);
            let deadline = timeout.map(|timeout| Instant::now() + timeout);
            loop {
                // Without a deadline, wake periodically to notice a VM stop.
                let slice = deadline.map_or(Duration::from_millis(250), |deadline| {
                    deadline.saturating_duration_since(Instant::now())
                });
                if slice.is_zero() {
                    return Err(WaitError::Timeout);
                }
                let Some(msg_det) = ctx.raw_ctx.recv_timeout(slice) else {
                    if self.inner.stopped.load(Ordering::Acquire) {
                        return Err(WaitError::VmStopped);
                    }
                    continue;
                };
                if let Some(SyncCallMatch::Down(reason)) =
                    match_sync_call_msg(&mut ctx.raw_ctx.heap, &msg_det, u64::MAX, mon_ref)
                {
                    return Ok(self.inner.owned_term(&reason));
                }
            }
        })
        .map_err(|_| WaitError::VmStopped)?
    }

    /// Evaluates pre-encoded `DetachedTermSlab` arguments on an isolated `.beam` runner actor.
    #[cfg(feature = "beam")]
    pub fn eval_slab_blocking(
        &self,
        module: &str,
        function: &str,
        args: &[DetachedTermSlab],
        timeout: Duration,
    ) -> Result<DetachedTermSlab, EvalError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(EvalError::VmStopped);
        }
        let mut det_args = Vec::with_capacity(args.len());
        for slab in args {
            let det = slab_to_detached_term(slab).ok_or(EvalError::VmStopped)?;
            det_args.push(det);
        }
        let runner_pid = match &self.inner.backend {
            CorePoolBackend::Beam(mtx) => {
                let guard = mtx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(pool) = guard.as_ref() else {
                    return Err(EvalError::VmStopped);
                };
                pool.spawn_beam_mfa(module, function, &det_args)
            }
            CorePoolBackend::Native(_) => return Err(EvalError::Unavailable),
        };

        let deadline = Instant::now() + timeout;
        loop {
            let rec = match &self.inner.backend {
                CorePoolBackend::Beam(mtx) => {
                    let guard = mtx
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.as_ref().and_then(|p| p.completed_record(runner_pid))
                }
                CorePoolBackend::Native(_) => None,
            };
            if let Some(done) = rec {
                if let Some(ret_det) = done.normal_return {
                    return detached_term_to_slab(&ret_det).ok_or(EvalError::VmStopped);
                }
                let (class, reason) = match done.uncaught_exception {
                    Some((class, reason)) => (Some(class), reason),
                    None => (Some(dreamvm_core_word::ATOM_EXIT), done.exit_reason),
                };
                // `undef` names the evaluated function only when it is not exported.
                if reason.as_atom() == Some(dreamvm_core_word::ATOM_UNDEF)
                    && !self.inner.exported(module, function, args.len())
                {
                    return Err(EvalError::Undef {
                        module: module.to_owned(),
                        function: function.to_owned(),
                        arity: args.len() as u32,
                    });
                }
                return Err(self.inner.raised(class, &reason));
            }
            if self.inner.stopped.load(Ordering::Acquire) {
                return Err(EvalError::VmStopped);
            }
            if Instant::now() >= deadline {
                let _ = self.exit_raw(runner_pid, "kill");
                return Err(EvalError::Timeout);
            }
            std::thread::sleep(Duration::from_micros(250));
        }
    }

    /// Evaluates a loaded `.beam` `M:F(Args)` on an isolated runner actor (`feature = "beam"`).
    #[cfg(feature = "beam")]
    pub fn eval_beam_blocking<A, Resp>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<Resp, EvalError>
    where
        A: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let mut slabs = Vec::with_capacity(args.len());
        for a in args {
            let det = encode_to_detached(a, &self.inner.atoms, Some(&self.inner.resources))
                .map_err(EvalError::Encode)?;
            slabs.push(detached_term_to_slab(&det).ok_or(EvalError::VmStopped)?);
        }
        let reply = self.eval_slab_blocking(module, function, &slabs, timeout)?;
        let reply = slab_to_detached_term(&reply).ok_or(EvalError::VmStopped)?;
        self.inner.decode_reply(&reply)
    }
}

#[cfg(feature = "beam")]
fn install_host_code_path_hooks(cs: &mut CodeServer, code_path: &Arc<std::sync::RwLock<CodePath>>) {
    let cp_loader = Arc::clone(code_path);
    cs.set_autoloader(Arc::new(move |mod_name: &str, dyn_paths: &[String]| {
        let cp = cp_loader.read().unwrap_or_else(|e| e.into_inner());
        for dir_str in dyn_paths {
            let dir = std::path::Path::new(dir_str);
            for archive in cp.embedded_archives() {
                if let Some(bytes) = archive.read_module_bytes(dir, mod_name) {
                    return Some(bytes);
                }
            }
            if !cp.embedded_owns(dir) {
                let candidate = dir.join(format!("{mod_name}.beam"));
                if let Ok(bytes) = std::fs::read(&candidate) {
                    return Some(bytes);
                }
            }
        }
        let atom = Atom::from_utf8(mod_name.as_bytes()).ok()?;
        cp.resolve_module(&atom)
            .ok()
            .flatten()
            .map(|resolved| resolved.bytes)
    }));

    let cp_read = Arc::clone(code_path);
    let cp_stat = Arc::clone(code_path);
    cs.set_virtual_fs(
        Arc::new(move |path_str: &str| {
            let cp = cp_read.read().unwrap_or_else(|e| e.into_inner());
            cp.read_loader_virtual_file(std::path::Path::new(path_str))
        }),
        Arc::new(move |path_str: &str| {
            let cp = cp_stat.read().unwrap_or_else(|e| e.into_inner());
            let meta = cp.embedded_metadata(std::path::Path::new(path_str))?;
            let is_dir = meta.file_type == EmbeddedFileType::Directory;
            Some((meta.size, is_dir, meta.mode))
        }),
    );
}

/// Configuration for booting a [`CoreVm`].
pub struct CoreVmConfig {
    node_name: String,
    creation: u32,
    num_schedulers: usize,
    max_threads: usize,
    thread_acquire_timeout: Duration,
    reduction_budget: u32,
    drain_timeout: Duration,
    env_store: EnvStore,
    process_limit: dreamvm_core_actor::ProcessLimit,
    atom_limit: dreamvm_core_word::AtomLimit,
    tokio_handle: Option<tokio::runtime::Handle>,
    #[cfg(feature = "beam")]
    beam_modules: Vec<Vec<u8>>,
    #[cfg(feature = "beam")]
    code_path: Option<CodePath>,
}

impl Default for CoreVmConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreVmConfig {
    /// Creates a default standalone configuration (`nonode@nohost`, 2 schedulers, 16 max threads).
    #[must_use]
    pub fn new() -> Self {
        Self {
            node_name: "nonode@nohost".to_owned(),
            creation: 1,
            num_schedulers: 2,
            max_threads: 16,
            thread_acquire_timeout: Duration::from_millis(200),
            reduction_budget: 2_000,
            drain_timeout: Duration::from_secs(2),
            env_store: EnvStore::from_host(),
            process_limit: dreamvm_core_actor::ProcessLimit::DEFAULT,
            atom_limit: dreamvm_core_word::AtomLimit::DEFAULT,
            tokio_handle: None,
            #[cfg(feature = "beam")]
            beam_modules: Vec::new(),
            #[cfg(feature = "beam")]
            code_path: None,
        }
    }

    /// Sets the local node name (default: `"nonode@nohost"`).
    #[must_use]
    pub fn node_name(mut self, name: impl Into<String>) -> Self {
        self.node_name = name.into();
        self
    }

    /// Sets the local node creation number (default: `1`).
    #[must_use]
    pub const fn creation(mut self, creation: u32) -> Self {
        self.creation = creation;
        self
    }

    /// Sets the number of scheduler worker threads.
    #[must_use]
    pub fn schedulers(mut self, count: usize) -> Self {
        self.num_schedulers = count.max(1);
        self
    }

    /// Returns the configured `ThreadTierPool` ceiling.
    #[must_use]
    pub const fn max_threads_limit(&self) -> usize {
        self.max_threads
    }

    /// Sets the maximum concurrent `ThreadHome` OS threads (`ThreadTierPool` ceiling).
    #[must_use]
    pub fn max_threads(mut self, max_threads: usize) -> Self {
        self.max_threads = max_threads.max(1);
        self
    }

    /// Sets the timeout when acquiring a `ThreadTierPool` permit during `spawn_process`.
    #[must_use]
    pub const fn thread_acquire_timeout(mut self, timeout: Duration) -> Self {
        self.thread_acquire_timeout = timeout;
        self
    }

    /// Sets the graceful shutdown drain timeout used by [`CoreVm::stop`].
    #[must_use]
    pub const fn drain_timeout(mut self, timeout: Duration) -> Self {
        self.drain_timeout = timeout;
        self
    }

    /// Lends a Tokio runtime to async and thread process bodies instead of the
    /// VM creating its own.
    #[must_use]
    pub fn tokio_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.tokio_handle = Some(handle);
        self
    }

    /// Sets the live-process limit (`+P`), applied before the first spawn.
    #[must_use]
    pub const fn process_limit(mut self, limit: dreamvm_core_actor::ProcessLimit) -> Self {
        self.process_limit = limit;
        self
    }

    /// Sets the atom table limit (`+t`), applied before any code loads.
    #[must_use]
    pub const fn atom_limit(mut self, limit: dreamvm_core_word::AtomLimit) -> Self {
        self.atom_limit = limit;
        self
    }

    /// Returns the configured graceful shutdown drain timeout.
    #[must_use]
    pub const fn drain_timeout_limit(&self) -> Duration {
        self.drain_timeout
    }

    /// Replaces the VM's isolated [`EnvStore`].
    #[must_use]
    pub fn with_env_store(mut self, env_store: EnvStore) -> Self {
        self.env_store = env_store;
        self
    }

    pub(crate) const fn env_store(&self) -> &EnvStore {
        &self.env_store
    }

    /// Pre-loads a `.beam` module's raw bytes into `CodeServer` at VM boot (`feature = "beam"`).
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn with_beam_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.beam_modules.push(bytes.into());
        self
    }

    /// Configures a [`CodePath`] for lazy `.beam` autoloading and virtual archive reads (`feature = "beam"`).
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn with_code_path(mut self, path: CodePath) -> Self {
        self.code_path = Some(path);
        self
    }
}

/// Fluent builder alias for [`CoreVm`].
pub struct CoreVmBuilder {
    config: CoreVmConfig,
}

impl Default for CoreVmBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreVmBuilder {
    /// Creates a new [`CoreVmBuilder`] with default settings.
    #[must_use]
    pub fn new() -> Self {
        Self {
            config: CoreVmConfig::new(),
        }
    }

    /// Sets the local node name.
    #[must_use]
    pub fn node_name(mut self, name: impl Into<String>) -> Self {
        self.config = self.config.node_name(name);
        self
    }

    /// Sets the scheduler thread count.
    #[must_use]
    pub fn schedulers(mut self, count: usize) -> Self {
        self.config = self.config.schedulers(count);
        self
    }

    /// Sets the `ThreadTierPool` OS-thread ceiling.
    #[must_use]
    pub fn max_threads(mut self, max_threads: usize) -> Self {
        self.config = self.config.max_threads(max_threads);
        self
    }

    /// Sets the `ThreadTierPool` permit acquire timeout.
    #[must_use]
    pub fn thread_acquire_timeout(mut self, timeout: Duration) -> Self {
        self.config = self.config.thread_acquire_timeout(timeout);
        self
    }

    /// Sets the graceful `CoreVm::stop` drain timeout.
    #[must_use]
    pub fn drain_timeout(mut self, timeout: Duration) -> Self {
        self.config = self.config.drain_timeout(timeout);
        self
    }

    /// Adds a `.beam` module byte slice to load at startup (`feature = "beam"`).
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn with_beam_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.config = self.config.with_beam_bytes(bytes);
        self
    }

    /// Boots the [`CoreVm`].
    pub fn start(self) -> Result<CoreVm, CoreBootError> {
        CoreVm::start(self.config)
    }
}

#[cfg(feature = "beam")]
fn retain_host_beam_bifs() -> usize {
    dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_logging::core_bif_link_anchor()
        + dreamvm_bif_lists::core_bif_link_anchor()
        + dreamvm_bif_maps::core_bif_link_anchor()
        + dreamvm_bif_crypto::core_bif_link_anchor()
        + dreamvm_bif_erlang::core_bif_link_anchor()
        + dreamvm_ets::core_bif_link_anchor()
        + dreamvm_bif_file::core_bif_link_anchor()
        + dreamvm_bif_inet::core_bif_link_anchor()
        + crate::native_children::native_child_bif_link_anchor()
}

/// An atom, or a 2-tuple of atoms when the second name is present.
#[cfg(feature = "beam")]
type AtomOrPair<'a> = (&'a str, Option<&'a str>);

#[cfg(feature = "beam")]
fn seed_host_persistent_terms(cs: &CodeServer, atoms: &AtomTable) {
    let mut owner = RegionOwner::with_literals(128, 32, Arc::clone(cs.global_literals()));
    let pairs: [(AtomOrPair<'_>, AtomOrPair<'_>); 3] = [
        (("kernel", Some("inet_backend")), ("socket", None)),
        (("erl_prim_loader", None), ("efile", Some("undefined"))),
        (("dreamvm_user_io", Some("encoding")), ("unicode", None)),
    ];
    for ((k1, k2), (v1, v2)) in pairs {
        let kw = if let Some(k2_str) = k2 {
            let a1 = RawWord::atom(atoms.intern(k1));
            let a2 = RawWord::atom(atoms.intern(k2_str));
            owner
                .with_heap_mut(|h| h.overflow_mut().alloc_tuple(&[a1, a2]))
                .map(|(mut tw, ov)| {
                    if ov.is_some() {
                        owner.collect_minor(core::slice::from_mut(&mut tw), ov.as_ref());
                    }
                    tw
                })
                .unwrap_or(RawWord::nil())
        } else {
            RawWord::atom(atoms.intern(k1))
        };
        let vw = if let Some(v2_str) = v2 {
            let a1 = RawWord::atom(atoms.intern(v1));
            let a2 = RawWord::atom(atoms.intern(v2_str));
            owner
                .with_heap_mut(|h| h.overflow_mut().alloc_tuple(&[a1, a2]))
                .map(|(mut tw, ov)| {
                    if ov.is_some() {
                        owner.collect_minor(core::slice::from_mut(&mut tw), ov.as_ref());
                    }
                    tw
                })
                .unwrap_or(RawWord::nil())
        } else {
            RawWord::atom(atoms.intern(v1))
        };
        let _ = owner.with_heap_mut(|h| cs.persistent_terms.put(h, kw, vw));
    }
}

#[cfg(feature = "beam")]
pub(crate) struct HostBeamSubsystems {
    ets_registry: Arc<dreamvm_ets::core_rehost::CoreEtsRegistry>,
    file_registry: Arc<dreamvm_bif_file::core_file::CoreFileRegistry>,
    socket_registry: Arc<dreamvm_bif_inet::core_inet::CoreSocketRegistry>,
    port_host: Arc<dreamvm_port::core_port_host::CorePortHost>,
    rustler_lease: Option<Arc<dyn CoreVmRustlerLease>>,
    atoms: Arc<AtomTable>,
    resources: SharedColdResourceTable,
    /// An upper layer's hooks, such as distribution, consulted after these.
    external: std::sync::RwLock<Option<Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>>>,
}

#[cfg(feature = "beam")]
impl HostBeamSubsystems {
    fn with_ext<R>(
        &self,
        default: R,
        f: impl FnOnce(&dyn dreamvm_core_actor::CoreSubsystemHooks) -> R,
    ) -> R {
        let guard = self.external.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => f(ext),
            None => default,
        }
    }

    fn close_all_on_vm_stop(&self, dir: &PidSlotDirectory) {
        for raw in dir.all_live_pids() {
            let _ = self.ets_registry.notify_owner_exit(raw);
            let _ = self.file_registry.on_process_exit(raw);
            let _ = self.socket_registry.on_process_exit(raw);
            let _ = self.port_host.on_linked_process_exit(raw, ATOM_NORMAL);
        }
        for port in self.port_host.live_ports() {
            let _ = self.port_host.close_port(port, ATOM_NORMAL);
        }
        let _ = self.socket_registry.cold_table().drain_finalizers();
    }

    fn map_port_err(&self, err: dreamvm_port::core_port_host::CorePortErr) -> u32 {
        use dreamvm_port::core_port_host::CorePortErr;
        match err {
            CorePortErr::BadArg
            | CorePortErr::NotOwner
            | CorePortErr::Closed
            | CorePortErr::NoProc => dreamvm_core_word::ATOM_BADARG,
            CorePortErr::BadOpt => self.atoms.intern("badopt"),
            CorePortErr::SystemLimit => self.atoms.intern("system_limit"),
            CorePortErr::Io(io_err) => {
                let name = match io_err.kind() {
                    std::io::ErrorKind::NotFound => "enoent",
                    std::io::ErrorKind::PermissionDenied => "eacces",
                    _ => "einval",
                };
                self.atoms.intern(name)
            }
        }
    }
}

#[cfg(feature = "beam")]
impl dreamvm_core_actor::CoreSubsystemHooks for HostBeamSubsystems {
    fn on_scheduler_thread_start(&self, sched_id: u16) {
        dreamvm_bif_file::core_file::set_thread_core_file_registry(Some(Arc::clone(
            &self.file_registry,
        )));
        dreamvm_bif_inet::core_inet::set_thread_core_socket_registry(Some(Arc::clone(
            &self.socket_registry,
        )));
        self.with_ext((), |ext| ext.on_scheduler_thread_start(sched_id));
    }

    fn on_scheduler_thread_stop(&self, sched_id: u16) {
        self.with_ext((), |ext| ext.on_scheduler_thread_stop(sched_id));
        dreamvm_bif_file::core_file::set_thread_core_file_registry(None);
        dreamvm_bif_inet::core_inet::set_thread_core_socket_registry(None);
    }

    fn on_actor_exit(&self, dead_pid: RawWord, reason_atom: u32, reason: &DetachedTerm) {
        let _ = self.ets_registry.notify_owner_exit(dead_pid);
        let _ = self.file_registry.on_process_exit(dead_pid);
        let _ = self.socket_registry.on_process_exit(dead_pid);
        let _ = self.port_host.on_linked_process_exit(dead_pid, reason_atom);
        if let Some(lease) = &self.rustler_lease {
            lease.on_actor_exit(dead_pid);
        }
        let _ =
            dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(&self.resources);
        self.with_ext((), |ext| ext.on_actor_exit(dead_pid, reason_atom, reason));
    }

    fn open_port(
        &self,
        sched_home: u16,
        caller_pid: RawWord,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
        name_w: RawWord,
        opts_w: RawWord,
    ) -> Result<RawWord, u32> {
        let res = heap
            .with_turn_read(name_w, |read, _| {
                self.port_host
                    .open_port_raw(sched_home, caller_pid, read, name_w, opts_w, atoms)
            })
            .ok_or(dreamvm_core_word::ATOM_BADARG)?;
        res.map_err(|e| self.map_port_err(e))
    }

    fn port_command(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        data: &[u8],
        flags: u32,
    ) -> Result<bool, u32> {
        use dreamvm_core_actor::io_port_driver::PortCmdResult;
        match self.port_host.port_command(port, caller_pid, data, flags) {
            Ok(
                PortCmdResult::SyncOk
                | PortCmdResult::QueuedAsync { .. }
                | PortCmdResult::BusySuspend,
            ) => Ok(true),
            Ok(PortCmdResult::BusyFalse) => Ok(false),
            Err(e) => Err(self.map_port_err(e)),
        }
    }

    fn port_close(&self, port: RawWord, caller_pid: RawWord, via_msg: bool) -> Result<(), u32> {
        if via_msg {
            self.port_host
                .port_close_msg(port, caller_pid)
                .map_err(|e| self.map_port_err(e))
        } else {
            self.port_host
                .close_port(port, ATOM_NORMAL)
                .map_err(|e| self.map_port_err(e))
        }
    }

    fn port_connect(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        new_owner: RawWord,
        _via_msg: bool,
    ) -> Result<(), u32> {
        self.port_host
            .connect_owner(port, caller_pid, new_owner)
            .map_err(|e| self.map_port_err(e))
    }

    fn port_control(&self, port: RawWord, cmd: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.port_host
            .port_control(port, cmd, data)
            .map_err(|e| self.map_port_err(e))
    }

    fn port_control_returns_binary(&self, port: RawWord) -> bool {
        self.port_host.port_control_returns_binary(port)
    }

    fn port_call(&self, port: RawWord, cmd: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.port_host
            .port_call(port, cmd, data)
            .map_err(|e| self.map_port_err(e))
    }

    fn port_info(
        &self,
        port: RawWord,
        item_atom: Option<u32>,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<RawWord, u32> {
        let Some(info) = self.port_host.port_info(port) else {
            return Ok(RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED));
        };
        let (name_label, os_pid) = self
            .port_host
            .port_name_and_os_pid(port)
            .unwrap_or_else(|| ("port".to_owned(), None));
        let charlist = |h: &mut RegionOwner, s: &str| -> RawWord {
            let mut cur = RawWord::nil();
            for &b in s.as_bytes().iter().rev() {
                cur = h
                    .with_heap_mut(|hm| {
                        hm.overflow_mut()
                            .alloc_cons(RawWord::small(i64::from(b)), cur)
                    })
                    .map(|(mut w, ov)| {
                        if ov.is_some() {
                            h.collect_minor(core::slice::from_mut(&mut w), ov.as_ref());
                        }
                        w
                    })
                    .unwrap_or(RawWord::nil());
            }
            cur
        };
        let tup2 = |h: &mut RegionOwner, k: &str, vw: RawWord| -> RawWord {
            let kw = RawWord::atom(atoms.intern(k));
            h.with_heap_mut(|hm| hm.overflow_mut().alloc_tuple(&[kw, vw]))
                .map(|(mut w, ov)| {
                    if ov.is_some() {
                        h.collect_minor(core::slice::from_mut(&mut w), ov.as_ref());
                    }
                    w
                })
                .unwrap_or(RawWord::nil())
        };
        let build_links = |h: &mut RegionOwner| -> RawWord {
            let mut cur = RawWord::nil();
            for &p in info.links.iter().rev() {
                cur = h
                    .with_heap_mut(|hm| hm.overflow_mut().alloc_cons(p, cur))
                    .map(|(mut w, ov)| {
                        if ov.is_some() {
                            h.collect_minor(core::slice::from_mut(&mut w), ov.as_ref());
                        }
                        w
                    })
                    .unwrap_or(RawWord::nil());
            }
            cur
        };
        if let Some(ia) = item_atom {
            let item_str = atoms.resolve(ia).ok_or(dreamvm_core_word::ATOM_BADARG)?;
            return match item_str.as_str() {
                "name" => {
                    let v = charlist(heap, &name_label);
                    Ok(tup2(heap, "name", v))
                }
                "id" => Ok(tup2(heap, "id", RawWord::small(info.local_id as i64))),
                "connected" => Ok(tup2(heap, "connected", info.connected_owner)),
                "links" => {
                    let v = build_links(heap);
                    Ok(tup2(heap, "links", v))
                }
                "registered_name" => Ok(RawWord::nil()),
                "input" => Ok(tup2(heap, "input", RawWord::small(info.input_bytes as i64))),
                "output" => Ok(tup2(
                    heap,
                    "output",
                    RawWord::small(info.output_bytes as i64),
                )),
                "queue_size" => Ok(tup2(
                    heap,
                    "queue_size",
                    RawWord::small(info.pending_output_bytes as i64),
                )),
                "os_pid" => {
                    let v = match os_pid {
                        Some(pid) => RawWord::small(i64::from(pid)),
                        None => RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED),
                    };
                    Ok(tup2(heap, "os_pid", v))
                }
                "memory" => Ok(tup2(heap, "memory", RawWord::small(64))),
                "monitors" => Ok(tup2(heap, "monitors", RawWord::nil())),
                "locking" => Ok(tup2(heap, "locking", RawWord::atom(ATOM_FALSE))),
                _ => Err(dreamvm_core_word::ATOM_BADARG),
            };
        }
        let n_v = charlist(heap, &name_label);
        let l_v = build_links(heap);
        let os_v = match os_pid {
            Some(pid) => RawWord::small(i64::from(pid)),
            None => RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED),
        };
        let items = [
            tup2(heap, "name", n_v),
            tup2(heap, "links", l_v),
            tup2(heap, "id", RawWord::small(info.local_id as i64)),
            tup2(heap, "connected", info.connected_owner),
            tup2(heap, "input", RawWord::small(info.input_bytes as i64)),
            tup2(heap, "output", RawWord::small(info.output_bytes as i64)),
            tup2(heap, "os_pid", os_v),
        ];
        let mut cur = RawWord::nil();
        for &it in items.iter().rev() {
            cur = heap
                .with_heap_mut(|hm| hm.overflow_mut().alloc_cons(it, cur))
                .map(|(mut w, ov)| {
                    if ov.is_some() {
                        heap.collect_minor(core::slice::from_mut(&mut w), ov.as_ref());
                    }
                    w
                })
                .unwrap_or(RawWord::nil());
        }
        Ok(cur)
    }

    fn live_ports(&self) -> Vec<RawWord> {
        self.port_host.live_ports()
    }

    fn link_port(&self, port: RawWord, pid: RawWord) -> Result<(), u32> {
        self.port_host
            .link_port(port, pid)
            .map_err(|e| self.map_port_err(e))
    }

    fn unlink_port(&self, port: RawWord, pid: RawWord) -> Result<(), u32> {
        self.port_host
            .unlink_port(port, pid)
            .map_err(|e| self.map_port_err(e))
    }

    fn monitor_port(&self, port: RawWord, watcher_pid: RawWord, mon_ref_id: u64) -> bool {
        self.port_host.monitor_port(port, watcher_pid, mon_ref_id)
    }

    fn demonitor_port(&self, port: RawWord, watcher_pid: RawWord, mon_ref_id: u64) -> bool {
        self.port_host.demonitor_port(port, watcher_pid, mon_ref_id)
    }

    fn monitor_socket(
        &self,
        sock_word: RawWord,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(u32, u32), u32> {
        let dollar_socket = atoms.intern("$socket");
        let id = heap
            .with_turn_read(sock_word, |read, _| {
                let handle_w = if sock_word.tag() == TAG_TUPLE {
                    let s = read.space_slice(sock_word.0);
                    let idx = sock_word.ptr_index();
                    let hdr = dreamvm_core_word::HeaderWord(s.get(idx)?.0);
                    if hdr.payload() != 2 || s.get(idx + 1)?.as_atom() != Some(dollar_socket) {
                        return None;
                    }
                    *s.get(idx + 2)?
                } else {
                    sock_word
                };
                dreamvm_core_heap::cold_resources::read_cold_handle(read, read.brand(handle_w))
            })
            .flatten()
            .ok_or(dreamvm_core_word::ATOM_BADARG)?;
        let _ = self
            .socket_registry
            .monitor_socket(id, watcher_pid, mon_ref_id);
        Ok((id.slot_idx, id.generation))
    }

    fn demonitor_socket(&self, sock_handle: (u32, u32), mon_ref_id: u64) {
        let id = dreamvm_core_heap::cold_resources::ColdHandleId {
            kind: dreamvm_core_heap::cold_resources::ColdKind::Resource,
            slot_idx: sock_handle.0,
            generation: sock_handle.1,
        };
        let _ = self.socket_registry.demonitor_socket(id, mon_ref_id);
    }

    fn dist_is_alive(&self) -> bool {
        self.with_ext(false, |ext| ext.dist_is_alive())
    }

    fn dist_longnames(&self) -> Option<bool> {
        self.with_ext(None, |ext| ext.dist_longnames())
    }

    fn dist_get_net_ticktime(&self) -> u64 {
        self.with_ext(60, |ext| ext.dist_get_net_ticktime())
    }

    fn dist_set_net_ticktime(&self, secs: u64) -> &'static str {
        self.with_ext("ignored", |ext| ext.dist_set_net_ticktime(secs))
    }

    fn dist_nodes(
        &self,
        filter_words: Option<&[RawWord]>,
        atoms: &AtomTable,
    ) -> Result<Vec<u32>, u32> {
        self.with_ext(Ok(Vec::new()), |ext| ext.dist_nodes(filter_words, atoms))
    }

    fn dist_connect_node(&self, node_atom: u32, atoms: &AtomTable) -> Result<u32, u32> {
        self.with_ext(Ok(atoms.intern("ignored")), |ext| {
            ext.dist_connect_node(node_atom, atoms)
        })
    }

    fn dist_disconnect_node(&self, node_atom: u32, atoms: &AtomTable) -> Result<u32, u32> {
        self.with_ext(Ok(atoms.intern("ignored")), |ext| {
            ext.dist_disconnect_node(node_atom, atoms)
        })
    }

    fn dist_monitor_nodes(
        &self,
        caller_pid: RawWord,
        flag: bool,
        opts: &[RawWord],
        heap: &RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.with_ext(Ok(()), |ext| {
            ext.dist_monitor_nodes(caller_pid, flag, opts, heap, atoms)
        })
    }

    fn dist_monitor_node(
        &self,
        caller_pid: RawWord,
        node_atom: u32,
        flag: bool,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.with_ext(
            dreamvm_core_actor::monitor_node_when_not_alive(node_atom, atoms),
            |ext| ext.dist_monitor_node(caller_pid, node_atom, flag, atoms),
        )
    }

    fn dist_monitor_node_opts(
        &self,
        caller_pid: RawWord,
        node_atom: u32,
        flag: bool,
        allow_passive_connect: bool,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.with_ext(
            dreamvm_core_actor::monitor_node_when_not_alive(node_atom, atoms),
            |ext| {
                ext.dist_monitor_node_opts(
                    caller_pid,
                    node_atom,
                    flag,
                    allow_passive_connect,
                    atoms,
                )
            },
        )
    }

    fn dist_send_remote_pid(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let guard = self.external.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_send_remote_pid(
                caller_pid,
                remote_pid_word,
                msg_word,
                noconnect,
                nosuspend,
                heap,
                atoms,
            ),
            None => Ok("ok"),
        }
    }

    fn dist_send_remote_alias(
        &self,
        caller_pid: RawWord,
        remote_alias_ref_word: RawWord,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let guard = self.external.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_send_remote_alias(
                caller_pid,
                remote_alias_ref_word,
                msg_word,
                noconnect,
                nosuspend,
                heap,
                atoms,
            ),
            None => Ok("ok"),
        }
    }

    fn dist_send_remote_reg(
        &self,
        caller_pid: RawWord,
        reg_atom: u32,
        node_atom: u32,
        msg_word: RawWord,
        noconnect: bool,
        nosuspend: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<&'static str, u32> {
        let guard = self.external.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_send_remote_reg(
                caller_pid, reg_atom, node_atom, msg_word, noconnect, nosuspend, heap, atoms,
            ),
            None => Ok("ok"),
        }
    }

    fn dist_link_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        trap_exit: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let guard = self.external.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_link_remote(caller_pid, remote_pid_word, trap_exit, heap, atoms),
            None => Ok(()),
        }
    }

    fn dist_unlink_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        heap: &RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.with_ext(Ok(()), |ext| {
            ext.dist_unlink_remote(caller_pid, remote_pid_word, heap, atoms)
        })
    }

    fn dist_monitor_remote(
        &self,
        caller_pid: RawWord,
        target_word: RawWord,
        mon_ref_id: u64,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let guard = self.external.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_monitor_remote(caller_pid, target_word, mon_ref_id, heap, atoms),
            None => Ok(()),
        }
    }

    fn dist_demonitor_remote(&self, caller_pid: RawWord, mon_ref_id: u64) {
        self.with_ext((), |ext| ext.dist_demonitor_remote(caller_pid, mon_ref_id));
    }

    fn dist_exit_remote(
        &self,
        caller_pid: RawWord,
        remote_pid_word: RawWord,
        reason_word: RawWord,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        let guard = self.external.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => {
                ext.dist_exit_remote(caller_pid, remote_pid_word, reason_word, heap, atoms)
            }
            None => Ok(()),
        }
    }

    fn dist_get_cookie(&self, peer_node_atom: Option<u32>, atoms: &AtomTable) -> Result<u32, u32> {
        self.with_ext(Ok(atoms.intern("nocookie")), |ext| {
            ext.dist_get_cookie(peer_node_atom, atoms)
        })
    }

    fn dist_set_cookie(
        &self,
        peer_node_atom: Option<u32>,
        cookie_atom: u32,
        atoms: &AtomTable,
    ) -> Result<(), u32> {
        self.with_ext(Err(atoms.intern("distribution_not_started")), |ext| {
            ext.dist_set_cookie(peer_node_atom, cookie_atom, atoms)
        })
    }

    fn dist_spawn_request(
        &self,
        caller_pid: RawWord,
        group_leader: RawWord,
        node_atom: u32,
        mod_atom: u32,
        fun_atom: u32,
        arg_list_word: RawWord,
        opts_list_word: RawWord,
        is_spawn_opt: bool,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<(u64, bool), u32> {
        let guard = self.external.read().unwrap_or_else(|e| e.into_inner());
        match guard.as_deref() {
            Some(ext) => ext.dist_spawn_request(
                caller_pid,
                group_leader,
                node_atom,
                mod_atom,
                fun_atom,
                arg_list_word,
                opts_list_word,
                is_spawn_opt,
                heap,
                atoms,
            ),
            None => Err(dreamvm_core_word::ATOM_BADARG),
        }
    }
}

/// Shared state of a BEAM VM that [`CoreVm::attach`] hosts Rust processes on.
#[cfg(feature = "beam")]
pub struct AttachedVm {
    /// Local node name, such as `nonode@nohost`.
    pub node_name: String,
    /// Local node creation.
    pub creation: u32,
    /// The VM's process directory.
    pub dir: Arc<PidSlotDirectory>,
    /// The VM's atom table.
    pub atoms: Arc<AtomTable>,
    /// The VM's external node identity table.
    pub nodes: Arc<NodeIdentityTable>,
    /// The VM's cold resource table.
    pub resources: SharedColdResourceTable,
}

/// Persistent owner of a Next-Gen DREAM virtual machine (`MultiSchedulerPool`
/// when `beam` is enabled, or pure-Rust `NativeActorPool` in `native-processes` mode).
pub struct CoreVm {
    node: CoreNode,
    drain_timeout: Duration,
    /// The Tokio runtime this VM created, when the host lent none.
    tokio_runtime: Option<tokio::runtime::Runtime>,
}

/// The lent Tokio handle, or a small multi-thread runtime the VM owns, whose
/// threads drive Tokio timers and I/O for async process bodies.
fn vm_tokio(
    lent: Option<tokio::runtime::Handle>,
) -> Result<(tokio::runtime::Handle, Option<tokio::runtime::Runtime>), CoreBootError> {
    if let Some(handle) = lent {
        return Ok((handle, None));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_name("dream-tokio")
        .enable_all()
        .build()
        .map_err(CoreBootError::TokioRuntime)?;
    Ok((runtime.handle().clone(), Some(runtime)))
}

impl CoreVm {
    /// Creates a [`CoreVmBuilder`].
    #[must_use]
    pub fn builder() -> CoreVmBuilder {
        CoreVmBuilder::new()
    }

    /// Boots a [`CoreVm`] from `config`.
    pub fn start(config: CoreVmConfig) -> Result<Self, CoreBootError> {
        let node_atom = Atom::from_utf8(config.node_name.as_bytes())
            .map_err(|_| CoreBootError::InvalidNodeName(config.node_name.clone()))?;
        let node_name_obj = NodeName::from_atom(node_atom.clone())
            .unwrap_or_else(|_| NodeName::from_atom(Atom::known("nonode@nohost")).expect("valid"));

        let atoms = Arc::new(AtomTable::with_limit(config.atom_limit));
        let (tokio_handle, tokio_runtime) = vm_tokio(config.tokio_handle.clone())?;
        let nodes = Arc::new(NodeIdentityTable::new());
        let owners = Arc::new(CoreResourceOwnerRegistry::new());
        let env_store = Arc::new(config.env_store);
        let thread_pool = ThreadTierPool::new(config.max_threads);
        let wake_queue = FiberWakeQueue::new();

        #[cfg(feature = "beam")]
        let (dir, resources, cs_arc, cp_arc, rustler_lease, ets_guard, subsystems_opt, backend) = {
            let _ = retain_host_beam_bifs();
            dreamvm_rustler_shim::__private::retain_rustler_runtime_adapter();

            let mut cs = CodeServer::new();
            cs.printable_range_unicode.store(true, Ordering::Release);
            // BEAM code reads the node's identity from the code server; an
            // unnamed VM keeps OTP's `nonode@nohost` with creation 0.
            if node_atom.as_str() != "nonode@nohost" {
                cs.set_local_vm_identity(dreamvm_core_heap::etf_wire::VmIdentity::new(
                    &atoms,
                    node_atom.as_str(),
                    config.creation,
                ));
            }
            let cp = Arc::new(std::sync::RwLock::new(config.code_path.unwrap_or_default()));
            let initial_dirs: Vec<String> = cp
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .get_path()
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            install_host_code_path_hooks(&mut cs, &cp);
            seed_host_persistent_terms(&cs, &atoms);
            for d in initial_dirs {
                cs.add_dynamic_code_path(d, false);
            }

            for support_beam in [
                HOST_SYS_BEAM,
                DREAMVM_USER_IO_BEAM,
                DREAMVM_BOOT_DRIVER_BEAM,
                dreamvm_logging::DREAMVM_LOG_HANDLER_BEAM,
            ]
            .into_iter()
            .chain(crate::support_modules::SUPPORT_MODULES.iter().copied())
            {
                if let Ok(m) = load_beam_module(support_beam, &atoms) {
                    let _ = cs.register_module(m);
                }
            }
            for beam_bytes in &config.beam_modules {
                let code_mod =
                    load_beam_module(beam_bytes, &atoms).map_err(CoreBootError::BeamLoad)?;
                let _ = cs.register_module(code_mod);
            }

            let shared_resources = Arc::new(cs.resources.clone());
            let shared_lits = Arc::clone(cs.global_literals());
            let ets_registry = Arc::new(dreamvm_ets::core_rehost::CoreEtsRegistry::with_atoms(
                Arc::clone(&atoms),
            ));
            let ets_guard = dreamvm_ets::core_rehost::bind_core_ets_registry(
                &cs.ets,
                Arc::clone(&ets_registry),
            );
            let cs_arc = Arc::new(cs);
            let sched_count = config.num_schedulers.max(1);
            let pool = MultiSchedulerPool::new(
                sched_count,
                Arc::clone(&cs_arc),
                Arc::clone(&atoms),
                config.reduction_budget,
            );
            pool.dir
                .set_local_node_atom(atoms.intern(node_atom.as_str()));
            pool.dir.enable_real_time_clock();
            pool.dir.set_process_limit(config.process_limit);
            let dir = Arc::clone(&pool.dir);

            // ETS host hooks (`give_away` / `heir` transfer messages).
            {
                let dir_alive = Arc::clone(&dir);
                let dir_transfer = Arc::clone(&dir);
                let atoms_transfer = Arc::clone(&atoms);
                let lits_transfer = Arc::clone(&shared_lits);
                let dir_self = Arc::clone(&dir);
                let lits_self = Arc::clone(&shared_lits);
                ets_registry.set_host_hooks(dreamvm_ets::core_rehost::CoreEtsHostHooks {
                    is_alive: Some(Arc::new(move |pid| dir_alive.is_alive(pid))),
                    on_transfer: Some(Arc::new(move |transfer| {
                        let mut owner =
                            RegionOwner::with_literals(256, 64, Arc::clone(&lits_transfer));
                        let Some((mut msg_w, ov)) = owner.with_heap_mut(|heap| {
                            transfer.build_transfer_message_in_heap(heap, &atoms_transfer)
                        }) else {
                            return;
                        };
                        if ov.is_some() {
                            owner.collect_minor(core::slice::from_mut(&mut msg_w), ov.as_ref());
                        }
                        let payload = DetachedTerm::from_owner(&mut owner, msg_w);
                        let _ = dir_transfer.send_signal(
                            transfer.recipient,
                            dreamvm_core_actor::SignalEnvelope::Message {
                                from: transfer.previous_owner,
                                payload,
                            },
                        );
                    })),
                    on_self_message: Some(Arc::new(move |target_pid, row| {
                        let mut owner = RegionOwner::with_literals(256, 64, Arc::clone(&lits_self));
                        let Some((mut msg_w, ov)) =
                            owner.with_heap_mut(|heap| row.copy_to_heap(heap, row.root))
                        else {
                            return;
                        };
                        if ov.is_some() {
                            owner.collect_minor(core::slice::from_mut(&mut msg_w), ov.as_ref());
                        }
                        let payload = DetachedTerm::from_owner(&mut owner, msg_w);
                        let _ = dir_self.send_signal(
                            target_pid,
                            dreamvm_core_actor::SignalEnvelope::Message {
                                from: target_pid,
                                payload,
                            },
                        );
                    })),
                    scheduler_count: sched_count,
                });
            }

            // File virtual FS hooks (embedded archive reads/stats).
            let file_registry = Arc::new(dreamvm_bif_file::core_file::CoreFileRegistry::new());
            {
                let cp1 = Arc::clone(&cp);
                let cp2 = Arc::clone(&cp);
                let cp3 = Arc::clone(&cp);
                let cp4 = Arc::clone(&cp);
                let cp5 = Arc::clone(&cp);
                file_registry.set_virtual_fs(dreamvm_bif_file::core_file::CoreVirtualFsHooks {
                    owns: Some(Arc::new(move |path| {
                        cp1.read()
                            .unwrap_or_else(|e| e.into_inner())
                            .embedded_owns(path)
                    })),
                    read_file: Some(Arc::new(move |path| {
                        cp2.read()
                            .unwrap_or_else(|e| e.into_inner())
                            .read_loader_virtual_file(path)
                    })),
                    stat_file: Some(Arc::new(move |path| {
                        let meta = cp3
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .embedded_metadata(path)?;
                        Some((
                            meta.size,
                            meta.file_type == EmbeddedFileType::Directory,
                            meta.mode,
                        ))
                    })),
                    list_dir: Some(Arc::new(move |path| {
                        cp4.read()
                            .unwrap_or_else(|e| e.into_inner())
                            .loader_virtual_list_dir(path)
                    })),
                    materialize_file: Some(Arc::new(move |path| {
                        cp5.read()
                            .unwrap_or_else(|e| e.into_inner())
                            .materialize_embedded_file(path)
                    })),
                });
            }

            // Socket notification sink.
            let socket_registry = Arc::new(dreamvm_bif_inet::core_inet::CoreSocketRegistry::new());
            {
                let dir_sink = Arc::clone(&dir);
                let atoms_sink = Arc::clone(&atoms);
                let lits_sink = Arc::clone(&shared_lits);
                socket_registry.set_notification_sink(Some(Arc::new(move |note| {
                    let (target_pid, from_pid) = match note {
                        dreamvm_bif_inet::core_inet::CoreSocketNotification::Select {
                            target_pid,
                            ..
                        }
                        | dreamvm_bif_inet::core_inet::CoreSocketNotification::Abort {
                            target_pid,
                            ..
                        }
                        | dreamvm_bif_inet::core_inet::CoreSocketNotification::Down {
                            target_pid,
                            ..
                        } => (target_pid, RawWord::nil()),
                        dreamvm_bif_inet::core_inet::CoreSocketNotification::Registry {
                            from_pid,
                            ..
                        } => {
                            let reg_atom = atoms_sink.intern("socket_registry");
                            let Some(reg_pid) = dir_sink.whereis_name(reg_atom) else {
                                return;
                            };
                            (reg_pid, from_pid)
                        }
                    };
                    let mut owner = RegionOwner::with_literals(128, 32, Arc::clone(&lits_sink));
                    let msg_w = dreamvm_bif_inet::core_inet::build_socket_notification_on_owner(
                        &mut owner,
                        &atoms_sink,
                        note,
                    );
                    if msg_w != RawWord::NIL {
                        let payload = DetachedTerm::from_owner(&mut owner, msg_w);
                        let _ = dir_sink.send_signal(
                            target_pid,
                            dreamvm_core_actor::SignalEnvelope::Message {
                                from: from_pid,
                                payload,
                            },
                        );
                    }
                })));
            }

            // Port host.
            let port_host = Arc::new(dreamvm_port::core_port_host::CorePortHost::new(
                Arc::clone(&dir),
                &atoms,
                65_536,
                64 * 1024 * 1024,
            ));

            let dir_alive = Arc::clone(&dir);
            let dir_whereis = Arc::clone(&dir);
            let atoms_whereis = Arc::clone(&atoms);
            let dir_send = Arc::clone(&dir);
            let node_str = node_atom.as_str().to_owned();
            let res_key = shared_resources.table_id();
            let lease: Option<Arc<dyn CoreVmRustlerLease>> = attach_core_rustler_vm(
                res_key,
                CoreVmRustlerCallbacks {
                    atoms: Arc::clone(&atoms),
                    resources: (*shared_resources).clone(),
                    is_alive: Arc::new(move |pid| dir_alive.is_alive(pid)),
                    whereis: Arc::new(move |name| {
                        let id = lookup_atom_existing(&atoms_whereis, name)?;
                        dir_whereis.whereis_name(id)
                    }),
                    send_slab: Arc::new(move |target, slab| {
                        let Some(det) = slab_to_detached_term(&slab) else {
                            return false;
                        };
                        dir_send.send_signal(
                            target,
                            dreamvm_core_actor::SignalEnvelope::Message {
                                from: RawWord::nil(),
                                payload: det,
                            },
                        )
                    }),
                    local_node: Arc::new(move || node_str.clone()),
                },
            )
            .map(Arc::from);
            if let Some(ref lease_arc) = lease {
                let lease_on_load = Arc::clone(lease_arc);
                cs_arc.set_nif_on_load(Arc::new(
                    move |module_name, caller_pid, owner, load_info_raw| {
                        lease_on_load.on_module_load(module_name, caller_pid, owner, load_info_raw)
                    },
                ));
            }

            let subsystems = Arc::new(HostBeamSubsystems {
                ets_registry,
                file_registry,
                socket_registry,
                port_host,
                rustler_lease: lease.clone(),
                atoms: Arc::clone(&atoms),
                resources: (*shared_resources).clone(),
                external: std::sync::RwLock::new(None),
            });
            dir.set_subsystems(Some(
                Arc::clone(&subsystems) as Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>
            ));

            (
                dir,
                shared_resources,
                Some(cs_arc),
                Some(cp),
                lease,
                Some(ets_guard),
                Some(subsystems),
                CorePoolBackend::Beam(Mutex::new(Some(pool))),
            )
        };

        #[cfg(not(feature = "beam"))]
        let (dir, resources, backend) = {
            let _ = config.reduction_budget;
            let resources = Arc::new(SharedColdResourceTable::new());
            let pool = NativeActorPool::new(
                config.num_schedulers,
                Arc::clone(&atoms),
                Arc::clone(&owners),
                node_atom.as_str(),
            );
            pool.dir.set_process_limit(config.process_limit);
            let dir = Arc::clone(&pool.dir);
            (
                dir,
                resources,
                CorePoolBackend::Native(Mutex::new(Some(pool))),
            )
        };

        let creation_cell = Arc::new(AtomicU32::new(config.creation));
        let timers = HostTimerService::new(
            Arc::clone(&atoms),
            Arc::clone(&dir),
            node_atom.clone(),
            Arc::clone(&creation_cell),
        );
        let inner = Arc::new(CoreNodeInner {
            node_atom,
            node_name_obj,
            creation_cell,
            atoms,
            nodes,
            dir,
            resources,
            owners,
            env_store,
            thread_pool,
            thread_acquire_timeout: config.thread_acquire_timeout,
            stopped: AtomicBool::new(false),
            wake_queue,
            timers,
            halt_status: std::sync::atomic::AtomicI64::new(i64::MIN),
            tokio: tokio_handle.clone(),
            #[cfg(feature = "beam")]
            code_server: cs_arc,
            #[cfg(feature = "beam")]
            code_path: cp_arc,
            #[cfg(feature = "beam")]
            rustler_lease: Mutex::new(rustler_lease),
            #[cfg(feature = "beam")]
            _ets_guard: ets_guard,
            #[cfg(feature = "beam")]
            subsystems: subsystems_opt,
            backend,
            thread_joins: Mutex::new(Vec::new()),
        });
        Ok(Self {
            node: CoreNode { inner },
            drain_timeout: config.drain_timeout,
            tokio_runtime,
        })
    }

    /// Boots a pure-Rust [`NativeActorPool`]-backed [`CoreVm`] (usable even when
    /// `feature = "beam"` is unified across a workspace).
    pub fn start_native(config: CoreVmConfig) -> Result<Self, CoreBootError> {
        let node_atom = Atom::from_utf8(config.node_name.as_bytes())
            .map_err(|_| CoreBootError::InvalidNodeName(config.node_name.clone()))?;
        let node_name_obj = NodeName::from_atom(node_atom.clone())
            .unwrap_or_else(|_| NodeName::from_atom(Atom::known("nonode@nohost")).expect("valid"));

        let atoms = Arc::new(AtomTable::with_limit(config.atom_limit));
        let (tokio_handle, tokio_runtime) = vm_tokio(config.tokio_handle.clone())?;
        let nodes = Arc::new(NodeIdentityTable::new());
        let resources = Arc::new(SharedColdResourceTable::new());
        let owners = Arc::new(CoreResourceOwnerRegistry::new());
        let env_store = Arc::new(config.env_store);
        let thread_pool = ThreadTierPool::new(config.max_threads);
        let wake_queue = FiberWakeQueue::new();
        let pool = NativeActorPool::new(
            config.num_schedulers,
            Arc::clone(&atoms),
            Arc::clone(&owners),
            node_atom.as_str(),
        );
        pool.dir.set_process_limit(config.process_limit);
        let dir = Arc::clone(&pool.dir);
        let creation_cell = Arc::new(AtomicU32::new(config.creation));
        let timers = HostTimerService::new(
            Arc::clone(&atoms),
            Arc::clone(&dir),
            node_atom.clone(),
            Arc::clone(&creation_cell),
        );
        let inner = Arc::new(CoreNodeInner {
            node_atom,
            node_name_obj,
            creation_cell,
            atoms,
            nodes,
            dir,
            resources,
            owners,
            env_store,
            thread_pool,
            thread_acquire_timeout: config.thread_acquire_timeout,
            stopped: AtomicBool::new(false),
            wake_queue,
            timers,
            halt_status: std::sync::atomic::AtomicI64::new(i64::MIN),
            tokio: tokio_handle.clone(),
            #[cfg(feature = "beam")]
            code_server: None,
            #[cfg(feature = "beam")]
            code_path: None,
            #[cfg(feature = "beam")]
            rustler_lease: Mutex::new(None),
            #[cfg(feature = "beam")]
            _ets_guard: None,
            #[cfg(feature = "beam")]
            subsystems: None,
            backend: CorePoolBackend::Native(Mutex::new(Some(pool))),
            thread_joins: Mutex::new(Vec::new()),
        });
        Ok(Self {
            node: CoreNode { inner },
            drain_timeout: config.drain_timeout,
            tokio_runtime,
        })
    }

    /// Hosts Rust processes on a BEAM VM whose schedulers another runtime owns.
    ///
    /// The returned [`CoreVm`] shares `vm`'s process directory, atoms, node
    /// table, and resources, so its Rust processes are ordinary peers of that
    /// VM's BEAM processes. Stopping it stops only its own timers, thread homes,
    /// and resource owners; the owning runtime keeps its schedulers and BEAM
    /// subsystems.
    #[cfg(feature = "beam")]
    pub fn attach(vm: AttachedVm) -> Result<Self, CoreBootError> {
        let config = CoreVmConfig::new();
        let (tokio_handle, tokio_runtime) = vm_tokio(None)?;
        let node_atom = Atom::from_utf8(vm.node_name.as_bytes())
            .map_err(|_| CoreBootError::InvalidNodeName(vm.node_name.clone()))?;
        let node_name_obj = NodeName::from_atom(node_atom.clone())
            .map_err(|_| CoreBootError::InvalidNodeName(vm.node_name.clone()))?;
        let creation_cell = Arc::new(AtomicU32::new(vm.creation));
        let timers = HostTimerService::new(
            Arc::clone(&vm.atoms),
            Arc::clone(&vm.dir),
            node_atom.clone(),
            Arc::clone(&creation_cell),
        );
        let inner = Arc::new(CoreNodeInner {
            node_atom,
            node_name_obj,
            creation_cell,
            atoms: vm.atoms,
            nodes: vm.nodes,
            dir: vm.dir,
            resources: Arc::new(vm.resources),
            owners: Arc::new(CoreResourceOwnerRegistry::new()),
            env_store: Arc::new(config.env_store),
            thread_pool: ThreadTierPool::new(config.max_threads),
            thread_acquire_timeout: config.thread_acquire_timeout,
            stopped: AtomicBool::new(false),
            wake_queue: FiberWakeQueue::new(),
            timers,
            halt_status: std::sync::atomic::AtomicI64::new(i64::MIN),
            tokio: tokio_handle.clone(),
            code_server: None,
            code_path: None,
            rustler_lease: Mutex::new(None),
            _ets_guard: None,
            subsystems: None,
            backend: CorePoolBackend::Beam(Mutex::new(None)),
            thread_joins: Mutex::new(Vec::new()),
        });
        Ok(Self {
            node: CoreNode { inner },
            drain_timeout: config.drain_timeout,
            tokio_runtime,
        })
    }

    /// Borrows the cloneable [`CoreNode`] handle for this VM.
    #[inline(always)]
    #[must_use]
    pub const fn node(&self) -> &CoreNode {
        &self.node
    }

    /// The process directory this VM's schedulers and Rust homes share.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn dir(&self) -> &Arc<PidSlotDirectory> {
        &self.node.inner.dir
    }

    /// The VM's atom table.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn atoms(&self) -> &Arc<AtomTable> {
        &self.node.inner.atoms
    }

    /// The VM's table of remote node identities.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn nodes(&self) -> &Arc<NodeIdentityTable> {
        &self.node.inner.nodes
    }

    /// Adopts the incarnation number a distribution node registered under.
    ///
    /// EPMD assigns the creation when the node starts listening, after the VM
    /// has booted with its name. Pids, ports, and references this VM creates
    /// afterwards carry the new creation, from Rust and BEAM code alike, as a
    /// node that goes alive with `net_kernel:start/2` does.
    #[cfg(feature = "beam")]
    pub fn adopt_creation(&self, creation: u32) {
        let inner = &self.node.inner;
        inner.creation_cell.store(creation, Ordering::Release);
        if let Some(cs) = &inner.code_server {
            cs.set_local_vm_identity(dreamvm_core_heap::etf_wire::VmIdentity::new(
                &inner.atoms,
                inner.node_atom.as_str(),
                creation,
            ));
        }
    }

    /// Installs or clears an upper layer's subsystem hooks, such as a
    /// distribution node's remote send, link, and monitor routing.
    ///
    /// These run after the VM's own ETS, file, socket, and port hooks. A VM
    /// attached to another runtime's schedulers has no hooks of its own and
    /// ignores this.
    #[cfg(feature = "beam")]
    pub fn set_external_subsystem_hooks(
        &self,
        hooks: Option<Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>>,
    ) {
        let inner = &self.node.inner;
        if let Some(subsystems) = &inner.subsystems {
            *subsystems
                .external
                .write()
                .unwrap_or_else(|e| e.into_inner()) = hooks;
            inner.dir.bump_subsystems_epoch();
        }
    }

    /// Performs a bounded graceful drain and joins all scheduler and `ThreadHome` threads.
    pub fn stop(mut self) -> CoreShutdownOutcome {
        self.shutdown_inner(true)
    }

    fn shutdown_inner(&mut self, wait_idle: bool) -> CoreShutdownOutcome {
        let drain = wait_idle.then_some(self.drain_timeout);
        self.node.inner.shutdown(drain)
    }
}

impl Drop for CoreVm {
    fn drop(&mut self) {
        let _ = self.shutdown_inner(false);
        // A runtime cannot be dropped inside another runtime's context.
        if let Some(runtime) = self.tokio_runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Deterministic single-seed `SimCluster` wrapper for repeatable polyglot
/// Rust + `.beam` tests (`feature = "beam"`).
#[cfg(feature = "beam")]
pub struct CoreSimVm {
    /// Underlying deterministic `SimCluster`.
    pub cluster: SimCluster,
}

#[cfg(feature = "beam")]
impl CoreSimVm {
    /// Creates a deterministic `CoreSimVm` with `num_schedulers` shards and `seed`.
    #[must_use]
    pub fn new(num_schedulers: usize, seed: u64) -> Self {
        Self {
            cluster: SimCluster::new(num_schedulers.max(1), seed),
        }
    }

    /// Parses and loads `.beam` bytes (including `-on_load` hooks) into `SimCluster`.
    pub fn load_beam_bytes(&mut self, bytes: &[u8]) -> Result<Arc<CodeModule>, BeamLoadError> {
        let code_mod = load_beam_module(bytes, &self.cluster.atoms)?;
        let _ = self.cluster.load_beam_module(code_mod, 4_000, 10_000);
        let mod_atom = load_beam_module(bytes, &self.cluster.atoms)?.name_atom;
        Ok(Arc::clone(
            self.cluster
                .code_server
                .get_active(mod_atom)
                .expect("module active after load_beam_bytes"),
        ))
    }

    /// Runs deterministic cluster turns until quiescent or `max_turns` is reached.
    pub fn run_until_quiescent(&mut self, max_turns: usize) -> usize {
        self.cluster.run_until_quiescent(2_000, max_turns)
    }
}
