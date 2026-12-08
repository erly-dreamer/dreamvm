#![forbid(unsafe_code)]

//! Embedded VM and process-home runtime (`CoreVm` / `CoreVmBuilder` /
//! `CoreNode`) across async, thread, fiber, typed service, and `with_process`
//! process homes.

use core::future::Future;
use core::num::NonZeroU32;
use core::pin::Pin;
use core::task::{Context, Poll};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
#[cfg(feature = "fiber")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::fiber_types::FiberDest;
#[cfg(feature = "fiber")]
use crate::fiber_types::FiberTimerProvider;
#[cfg(feature = "fiber")]
use crate::fiber_types::{FiberCallError, FiberSendError, ProcessEffectError, ProcessExit};
#[cfg(feature = "fiber")]
use crate::process_effects::{
    EffectTarget, effect_target, exit_remote, link_remote, monitor_remote, unlink_remote,
};
#[cfg(feature = "beam-core")]
use dreamvm_bif_stdlib::prim_tty_nif::{TtySelect, TtySelectDelivery};
#[cfg(all(feature = "beam-core", feature = "ports"))]
use dreamvm_core_actor::port_trace::{AlreadyTraced, PortTraceSink, PortTracer};
use dreamvm_core_actor::{
    ALIAS_REF_FLAG, AsyncFutureHome, AsyncHandle, CallDeadline, DetachedTerm, FiberCoroutine,
    FiberCtx, FiberStep, GenReplyRoute, PendingRequest, PendingSpawn, PidReservationGuard,
    PidSlotDirectory, ProcessEffect, SentTo, ServiceHomeObj, SpawnCustody, SpawnMemOpts,
    SpawnTarget, ThreadBridge, ThreadCtx, ThreadOutboundEffect, ThreadTierPool,
    alloc_kernel_ref_id, alloc_local_ref_on_owner, duration_to_ms_ceil, rust_panic_exit_reason,
};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
#[cfg(feature = "beam-core")]
use dreamvm_core_bif::nif_rustler_bridge::{
    CoreVmRustlerCallbacks, CoreVmRustlerLease, attach_core_rustler_vm,
};
use dreamvm_core_bif::{InitialExtensions, VmExtensions};
#[cfg(feature = "beam-core")]
use dreamvm_core_code::{
    CodeModule, CodePath, CodeServer, EmbeddedFileType,
    beam_loader::{BeamLoadError, load_beam_module, load_beam_module_with},
};
#[cfg(feature = "beam-core")]
use dreamvm_core_exec::cluster::{MultiSchedulerPool, SimCluster};
#[cfg(feature = "fiber")]
use dreamvm_core_heap::binary::alloc_binary_raw;
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::erly_bridge::{
    erly_pid_to_local_raw_word, local_raw_word_to_erly_pid, resolve_erly_atom,
};
use dreamvm_core_word::{
    ATOM_DOWN, ATOM_OK, AtomTable, HDR_SUBTAG_MASK, HDR_TUPLE, NodeIdentityTable, RawWord,
    SPACE_YOUNG, TAG_BOXED, TAG_TUPLE,
};
#[cfg(any(feature = "beam-core", feature = "fiber"))]
#[allow(unused_imports)]
use dreamvm_core_word::{ATOM_FALSE, ATOM_NORMAL, ATOM_TRUE};
#[cfg(feature = "fiber")]
use dreamvm_fiber::{
    FiberBuild, FiberDesire, FiberHostContext, FiberResume, FiberStepOutcome, FiberTerminal,
    PinnedCoroutine,
};
use dreamvm_nif::ExceptionClass;
use dreamvm_nif::core_codec::{
    BeamDecode as NifBeamDecode, BeamEncode as NifBeamEncode, CoreDecodeError, CoreEncodeError,
    OwnedTerm,
};
use dreamvm_resources::core_resource::{CorePid, CoreResourceOwner, CoreResourceOwnerRegistry};
use dreamvm_resources::env_store::EnvStore;
use dreamvm_resources::native_panic::CaughtDispatch;
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};

use crate::core_host::gen_server::{
    CoreDeferredReply, CoreTypedService, CoreTypedServiceAdapter, LocalNode, decode_nif_on_owner,
    encode_nif_on_owner,
};
use crate::core_host::native_pool::NativeActorPool;
use crate::errors::{CallError, NodeDestError, SendError, SlabTransferError, WaitError};
use crate::sdk::EvalError;

/// Encodes any `dreamvm_nif::core_codec::BeamEncode` value into an actor-transferable
/// [`DetachedTerm`].
pub fn encode_to_detached<T: NifBeamEncode>(
    val: &T,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
) -> Result<DetachedTerm, CoreEncodeError> {
    let mut temp = RegionOwner::with_capacity(16, 8);
    let root = encode_nif_on_owner(val, &mut temp, atoms, resources, None)?;
    Ok(DetachedTerm::from_owner(&mut temp, root))
}

/// [`encode_to_detached`] with the code server's local node identity so that
/// PIDs, ports, and references encode with the correct node and creation.
#[cfg(feature = "beam-core")]
pub fn encode_to_detached_for_node<T: NifBeamEncode>(
    val: &T,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
    code_server: &CodeServer,
) -> Result<DetachedTerm, CoreEncodeError> {
    let vm_id = code_server.local_vm_identity();
    let node_atom: Atom = vm_id
        .node_name
        .parse()
        .unwrap_or_else(|_| Atom::from_static("nonode@nohost"));
    let local = LocalNode {
        nodes: &code_server.nodes,
        name: &node_atom,
        creation: vm_id.creation,
    };
    let mut temp = RegionOwner::with_capacity(16, 8);
    let root = encode_nif_on_owner(val, &mut temp, atoms, resources, Some(local))?;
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
    decode_nif_on_owner(&temp, root, atoms, resources, None)
}

pub(crate) fn encode_exit_reason(
    atoms: &AtomTable,
    reason: &str,
    shutdown_detail: Option<&str>,
) -> DetachedTerm {
    let Some(detail) = shutdown_detail else {
        let reason = dreamvm_core_word::erly_bridge::intern_atom_checked(atoms, reason)
            .unwrap_or(RawWord::atom(dreamvm_core_word::ATOM_BADARG));
        return DetachedTerm::immediate(reason);
    };
    let tag = Atom::known("shutdown");
    let encoded = match Atom::from_utf8(detail.as_bytes()) {
        Ok(detail) => encode_to_detached(&(tag, detail), atoms, None),
        Err(_) => encode_to_detached(&(tag, detail), atoms, None),
    };
    encoded.unwrap_or_else(|_| DetachedTerm::immediate(RawWord::atom(atoms.intern("system_limit"))))
}

/// [`decode_from_detached`] with the code server's local node identity so that
/// PIDs, ports, and references decode as local when they belong to this node.
#[cfg(feature = "beam-core")]
pub fn decode_from_detached_for_node<T>(
    det: &DetachedTerm,
    atoms: &AtomTable,
    resources: Option<&SharedColdResourceTable>,
    code_server: &CodeServer,
) -> Result<T, CoreDecodeError>
where
    T: for<'turn> NifBeamDecode<'turn>,
{
    let vm_id = code_server.local_vm_identity();
    let node_atom: Atom = vm_id
        .node_name
        .parse()
        .unwrap_or_else(|_| Atom::from_static("nonode@nohost"));
    let local = LocalNode {
        nodes: &code_server.nodes,
        name: &node_atom,
        creation: vm_id.creation,
    };
    let mut temp = RegionOwner::with_capacity(16, 8);
    let root = det.materialize_into(&mut temp);
    decode_nif_on_owner(&temp, root, atoms, resources, Some(local))
}

#[inline]
/// The reference this node mints for kernel reference `id`. It carries the
/// OTP reference numbers the VM's own reference term for `id` has, so the two
/// compare equal and encode back to the same term.
pub(crate) fn local_erl_ref(node: &Atom, creation: u32, id: u64) -> ErlRef {
    ErlRef::new(
        node.clone(),
        creation,
        &dreamvm_core_word::local_ref_numbers(0, id),
    )
    .expect("a three-number local reference is valid")
}

/// The kernel reference id of a reference [`local_erl_ref`] minted, or `None`
/// for a reference with other numbers. Trailing zero numbers do not count, as
/// OTP compares references; a number outside a minted id's image, or a
/// nonzero fourth one, means another reference.
pub(crate) fn local_erl_ref_id(reference: &ErlRef) -> Option<u64> {
    let ids = reference.ids();
    if ids.iter().skip(3).any(|&number| number != 0) {
        return None;
    }
    let numbers = [
        ids.first().copied().unwrap_or(0),
        ids.get(1).copied().unwrap_or(0),
        ids.get(2).copied().unwrap_or(0),
    ];
    match dreamvm_core_word::local_ref_from_numbers(numbers) {
        Some((0, id)) => Some(id),
        _ => None,
    }
}

pub(crate) fn lookup_atom_existing(atoms: &AtomTable, name: &str) -> Option<u32> {
    atoms.lookup(name)
}

/// Origin of a worker thread tracked in `thread_joins`.
pub(crate) enum ThreadJoinKind {
    /// A `CoreProcessSpec::thread` process whose shutdown may be unblocked by
    /// `on_vm_stop` hooks; always joined before shutdown completes.
    ThreadHome,
    /// A reentrant `#[bif(typed, home = "thread")]` worker bounded by the
    /// single shutdown deadline so wedged native code cannot hang `stop()`.
    /// Carries the exit signal set by the worker's outermost `Drop` guard
    /// after releasing its `ThreadPermit`.
    #[cfg(feature = "beam-core")]
    ReentrantBif(Arc<(Mutex<bool>, Condvar)>),
}

/// Join handle paired with its shutdown join policy.
pub(crate) struct ThreadJoinEntry {
    pub(crate) handle: JoinHandle<()>,
    pub(crate) kind: ThreadJoinKind,
}

/// Thread homes between their admission and the retention of their join handle.
///
/// The thread may run before its handle is retained, so a stop first refuses
/// further thread homes and waits for these, and only then stops the schedulers.
#[derive(Default)]
pub(crate) struct ThreadHomeHandoffs {
    state: Mutex<ThreadHomeHandoffState>,
    settled: Condvar,
}

#[derive(Default)]
struct ThreadHomeHandoffState {
    in_flight: usize,
    closed: bool,
}

impl ThreadHomeHandoffs {
    /// Admits one thread home, or `None` once a stop has begun.
    fn begin(&self) -> Option<ThreadHomeHandoff<'_>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.closed {
            return None;
        }
        state.in_flight += 1;
        Some(ThreadHomeHandoff(self))
    }

    fn close_and_settle(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.closed = true;
        while state.in_flight > 0 {
            state = self
                .settled
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// Ends when the join handle is retained, or when the spawn is rolled back and
/// its thread joined.
struct ThreadHomeHandoff<'a>(&'a ThreadHomeHandoffs);

impl Drop for ThreadHomeHandoff<'_> {
    fn drop(&mut self) {
        let mut state = self
            .0
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.in_flight -= 1;
        if state.in_flight == 0 {
            self.0.settled.notify_all();
        }
    }
}

/// Monotonic deadline shared across every phase of a VM or isolate shutdown.
///
/// The outermost stop fixes it once, so no later phase starts a budget of its own.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ShutdownDeadline {
    /// No timeout, or [`Duration::MAX`].
    Unbounded,
    At(Instant),
}

impl ShutdownDeadline {
    pub(crate) fn from_timeout(timeout: Option<Duration>) -> Self {
        match timeout {
            None | Some(Duration::MAX) => Self::Unbounded,
            Some(timeout) => Self::At(dreamvm_core_actor::instant_after(timeout)),
        }
    }

    pub(crate) fn remaining(self) -> Option<Duration> {
        match self {
            Self::Unbounded => None,
            Self::At(dl) => Some(dl.saturating_duration_since(Instant::now())),
        }
    }

    /// [`Self::remaining`] for a wait that takes [`Duration::MAX`] as no limit.
    pub(crate) fn time_left(self) -> Duration {
        self.remaining().unwrap_or(Duration::MAX)
    }
}

/// Joins worker threads in `joins` (skipping `me`) against a single monotonic `deadline`.
///
/// `ThreadHome` workers are always joined directly because `on_vm_stop` hooks may
/// unblock them after scheduler drain. `ReentrantBif` workers under
/// `ShutdownDeadline::At(dl)` wait on their `done` condvar up to `dl` and detach
/// without blocking `JoinHandle::join`, so slow TLS destructors or wedged C FFI
/// cannot overrun `dl`. Returns `true` iff every non-self worker finished within
/// `deadline`.
pub(crate) fn join_threads_with_deadline(
    joins: Vec<ThreadJoinEntry>,
    me: std::thread::ThreadId,
    #[cfg_attr(not(feature = "beam-core"), allow(unused_variables))] deadline: ShutdownDeadline,
) -> bool {
    #[cfg_attr(not(feature = "beam-core"), allow(unused_mut))]
    let mut all_joined = true;
    for entry in joins {
        if entry.handle.thread().id() == me {
            continue;
        }
        match entry.kind {
            ThreadJoinKind::ThreadHome => {
                let _ = entry.handle.join();
            }
            #[cfg(feature = "beam-core")]
            ThreadJoinKind::ReentrantBif(done) => match deadline {
                ShutdownDeadline::Unbounded => {
                    let _ = entry.handle.join();
                }
                ShutdownDeadline::At(dl) => {
                    let mut finished = done
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    while !*finished {
                        let rem = dl.saturating_duration_since(Instant::now());
                        if rem.is_zero() {
                            break;
                        }
                        let (guard, _) = done
                            .1
                            .wait_timeout(finished, rem)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        finished = guard;
                    }
                    if !*finished {
                        all_joined = false;
                    }
                    drop(finished);
                    drop(entry.handle);
                }
            },
        }
    }
    all_joined
}

struct OwnerDownOnDrop {
    owners: Arc<CoreResourceOwnerRegistry>,
    pid: CorePid,
    _account: dreamvm_alloc::NativeAccount,
}

impl Drop for OwnerDownOnDrop {
    fn drop(&mut self) {
        let _ = self.owners.fire_owner_down(self.pid);
    }
}

// ============================================================================
// Errors
// ============================================================================

#[cfg(feature = "beam-core")]
pub use crate::core_vm::{DEFAULT_SLICE_REDUCTIONS, SliceBudgetHandle, SlicePolicy};

#[cfg(not(feature = "beam-core"))]
/// Default preemption slice reduction budget per scheduler turn (`4000`).
pub const DEFAULT_SLICE_REDUCTIONS: u32 = 4_000;

#[cfg(not(feature = "beam-core"))]
/// Per-VM scheduler preemption slice policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlicePolicy {
    /// Preempt processes after `N` reductions per turn (default `4000`).
    Preemptive(NonZeroU32),
    /// Run cooperatively until yield, wait, exit, or halt (`u32::MAX` turn budget).
    Cooperative,
}

#[cfg(not(feature = "beam-core"))]
impl Default for SlicePolicy {
    fn default() -> Self {
        Self::Preemptive(NonZeroU32::new(DEFAULT_SLICE_REDUCTIONS).expect("4000 is non-zero"))
    }
}

#[cfg(not(feature = "beam-core"))]
impl SlicePolicy {
    /// Returns `true` when cooperative scheduling is selected.
    #[must_use]
    pub const fn is_cooperative(self) -> bool {
        matches!(self, Self::Cooperative)
    }

    /// Returns the turn reduction budget (`u32::MAX` for cooperative scheduling).
    #[must_use]
    pub const fn turn_budget_or_max(self) -> u32 {
        match self {
            Self::Preemptive(n) => n.get(),
            Self::Cooperative => u32::MAX,
        }
    }

    #[inline]
    const fn as_encoded_u32(self) -> u32 {
        match self {
            Self::Preemptive(n) => n.get(),
            Self::Cooperative => 0,
        }
    }
}

#[cfg(not(feature = "beam-core"))]
/// Thread-safe read-only view of a VM's live scheduler slice policy.
///
/// Change the policy through the VM's `set_slice_policy` or
/// `set_slice_reductions`; every clone of the handle sees the update.
#[derive(Clone, Debug)]
pub struct SliceBudgetHandle {
    raw: Arc<AtomicU32>,
}

#[cfg(not(feature = "beam-core"))]
impl Default for SliceBudgetHandle {
    fn default() -> Self {
        Self::new(SlicePolicy::default())
    }
}

#[cfg(not(feature = "beam-core"))]
impl SliceBudgetHandle {
    /// Creates a new handle initialized from `policy`.
    #[must_use]
    pub fn new(policy: SlicePolicy) -> Self {
        Self {
            raw: Arc::new(AtomicU32::new(policy.as_encoded_u32())),
        }
    }

    /// Loads the effective reduction budget for a single scheduler turn (`u32::MAX` when cooperative).
    #[inline]
    #[must_use]
    pub fn load_turn_budget(&self) -> u32 {
        let v = self.raw.load(Ordering::Relaxed);
        if v == 0 { u32::MAX } else { v }
    }

    /// Returns the active [`SlicePolicy`].
    #[inline]
    #[must_use]
    pub fn policy(&self) -> SlicePolicy {
        NonZeroU32::new(self.raw.load(Ordering::Relaxed))
            .map_or(SlicePolicy::Cooperative, SlicePolicy::Preemptive)
    }

    /// Updates the live slice policy. Only the owning VM's `set_slice_policy`
    /// calls this, because the schedulers also take the change from there.
    #[inline]
    pub(crate) fn store_policy(&self, policy: SlicePolicy) {
        self.raw.store(policy.as_encoded_u32(), Ordering::Relaxed);
    }
}

/// Errors produced when configuring or updating a VM's [`SlicePolicy`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SlicePolicyError {
    /// Cooperative scheduling cannot be combined with a finite-fuel sandboxed isolate.
    #[error("cooperative scheduling is incompatible with a sandboxed isolate's finite fuel budget")]
    CooperativeUnsupportedInIsolate,
    /// The target VM has already stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// This host is attached to a VM whose schedulers another runtime owns;
    /// that runtime sets the slice policy.
    #[error("an attached host cannot change the slice policy of the VM it attaches to")]
    AttachedHost,
}

/// Boot failure when constructing a [`CoreVm`].
#[derive(Debug, thiserror::Error)]
pub enum CoreBootError {
    /// Invalid node name (exceeds OTP's 255-character atom cap).
    #[error("invalid node name '{0}'")]
    InvalidNodeName(String),
    /// The VM's own Tokio runtime could not start.
    #[error("Tokio runtime failed to start: {0}")]
    TokioRuntime(#[source] std::io::Error),
    /// The process's OS signals could not be claimed.
    #[error(transparent)]
    OsSignals(dreamvm_resources::os_signal::ClaimError),
    /// `.beam` module failed validation or translation during boot (`feature = "beam-core"`).
    #[cfg(feature = "beam-core")]
    #[error("failed to load .beam module: {0:?}")]
    BeamLoad(BeamLoadError),
    /// An embedded support module failed to load, so the VM cannot run BEAM
    /// code reliably (`feature = "beam-core"`).
    #[cfg(feature = "beam-core")]
    #[error("failed to load embedded support module `{module}`: {error:?}")]
    SupportModuleLoad {
        /// The support module's name.
        module: &'static str,
        /// The loader's failure.
        error: BeamLoadError,
    },
    /// Another native child host already serves the VM this host would attach
    /// to; drop that attachment first.
    #[error("a native child host already serves this VM; drop its attachment first")]
    NativeChildHostAlreadyAttached,
    /// VM boot exceeded the configured `max_memory` byte ceiling.
    #[error(
        "VM memory usage ({used_bytes} bytes) exceeds configured max_memory limit ({limit_bytes} bytes)"
    )]
    MemoryLimitExceeded {
        /// Sampled VM live bytes.
        used_bytes: u64,
        /// Configured byte ceiling.
        limit_bytes: u64,
    },
}

/// Outcome of [`CoreVm::stop`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[must_use]
pub enum CoreShutdownOutcome {
    /// All live actors finished within the shutdown drain timeout.
    Drained,
    /// Drain deadline elapsed before all actors exited.
    TimedOut,
    /// BEAM code stopped the VM with `init:stop/1` (or `halt/1` through it);
    /// processes stopped at once, as OTP's halt does.
    Halted {
        /// The halt status.
        status: i32,
    },
}

/// The blocking task stopping a [`CoreVm`] failed, so how the stop ended is
/// unknown. It is not [`CoreShutdownOutcome::TimedOut`], which reports a drain
/// that ran out of time.
#[derive(Debug, thiserror::Error)]
#[error("the VM's shutdown task failed: {reason}")]
pub struct CoreShutdownError {
    reason: String,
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
    /// The OS refused to create a thread for a thread-home process.
    #[error("OS thread creation failed ({kind:?}): {message}")]
    ThreadSpawnFailed {
        /// Underlying OS I/O error kind.
        kind: std::io::ErrorKind,
        /// Underlying OS error description.
        message: String,
    },
    /// The VM is at its process limit (`+P`).
    #[error("process limit reached (system_limit)")]
    ProcessLimitReached,
    /// `CoreTypedService::init` returned `Err(reason)`.
    #[error("service initialization failed: {0}")]
    InitFailed(String),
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
    /// The calling process has exited, as an OS thread's callback can outlive
    /// its process; a dead process owns no name.
    #[error("the calling process has exited")]
    ProcessExited,
}

// ============================================================================
// Destinations & Process Handles
// ============================================================================

thread_local! {
    static ACTIVE_THREAD_HOME_VM: std::cell::Cell<Option<u64>> =
        const { std::cell::Cell::new(None) };
}

pub(crate) struct ActiveThreadHomeGuard {
    prev: Option<u64>,
}

impl ActiveThreadHomeGuard {
    pub(crate) fn enter(vm_id: u64) -> Self {
        let prev = ACTIVE_THREAD_HOME_VM.with(|cell| cell.replace(Some(vm_id)));
        Self { prev }
    }
}

impl Drop for ActiveThreadHomeGuard {
    fn drop(&mut self) {
        ACTIVE_THREAD_HOME_VM.with(|cell| cell.set(self.prev));
    }
}

fn is_active_thread_home_of(vm_id: u64) -> bool {
    ACTIVE_THREAD_HOME_VM.with(|cell| cell.get() == Some(vm_id))
}

/// The process `dest` names on this VM, if it is alive.
fn resolve_local_dest(
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    local_node: &Atom,
    creation: u32,
    owner: Option<&CoreNodeInner>,
    dest: &ProcessDest,
) -> Option<RawWord> {
    match &dest.0 {
        ProcessDestRepr::RawPid(raw) => dir.is_alive(*raw).then_some(*raw),
        ProcessDestRepr::Handle(handle) => {
            if !owner.is_some_and(|o| core::ptr::eq(o, Arc::as_ptr(&handle.node.inner))) {
                return None;
            }
            dir.is_alive(handle.raw_pid).then_some(handle.raw_pid)
        }
        ProcessDestRepr::VmPid { vm_id, raw_pid, .. } => {
            if !owner.is_some_and(|o| o.vm_id == *vm_id) {
                return None;
            }
            dir.is_alive(*raw_pid).then_some(*raw_pid)
        }
        ProcessDestRepr::Pid(epid) => {
            let raw = erly_pid_to_local_raw_word(epid, local_node.as_str(), creation)?;
            dir.is_alive(raw).then_some(raw)
        }
        ProcessDestRepr::Named(name) => dir.whereis_name(lookup_atom_existing(atoms, name)?),
    }
}

/// Where a send goes.
pub(crate) enum SendRoute {
    /// A live process on this VM, by pid or by the registered name it has
    /// (never an alias).
    Local(SentTo),
    /// A dead pid: the message is dropped, as in OTP.
    Dropped,
    /// Another node, through distribution.
    Remote(RemoteDest),
}

/// The external reference of a call's reply `tag` when it is `[alias | Ref]`
/// (or the `multi_call` form `[[alias | Ref] | _]`) and `Ref` was minted on
/// another node.
fn external_alias_ref<'turn>(
    read: &dreamvm_core_heap::TurnRead<'_, 'turn>,
    tag: dreamvm_core_word::BrandWord<'turn>,
    alias_atom: u32,
) -> Option<RawWord> {
    let (head, tail) = read.as_cons(tag)?;
    let reference = if head.as_atom() == Some(alias_atom) {
        tail
    } else {
        let (inner_head, inner_tail) = read.as_cons(head)?;
        (inner_head.as_atom() == Some(alias_atom)).then_some(inner_tail)?
    };
    let raw = reference.raw();
    if raw.tag() != TAG_BOXED {
        return None;
    }
    let header = read.space_slice(raw.0).get(raw.ptr_index())?.0;
    let external_ref = (header & HDR_SUBTAG_MASK) == dreamvm_core_word::HDR_EXTERNAL_ID
        && dreamvm_core_word::HeaderWord(header).flags() & 0b11
            == dreamvm_core_heap::etf_wire::EXT_KIND_REF;
    external_ref.then_some(raw)
}

/// The process a [`SendRoute::Local`] destination names.
pub(crate) fn local_pid(to: SentTo) -> RawWord {
    match to {
        SentTo::Process(pid) | SentTo::Name { pid, .. } => pid,
        SentTo::Alias(_) => unreachable!("a local send route names a process"),
    }
}

/// Where a reply to a `gen_server` call goes.
pub(crate) enum ReplyRoute {
    /// The caller's reply alias, which drops a reply after the call gave up.
    Alias(u64),
    /// A reply alias minted on another node, reached through distribution so
    /// that node drops a reply after the call gave up.
    ExternalAlias,
    /// The caller's pid.
    Process(SendRoute),
}

/// A destination on another node.
pub(crate) enum RemoteDest {
    Pid(ErlPid),
    Name { name: Atom, node: NodeName },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProcessDestRepr {
    RawPid(RawWord),
    Handle(CoreProcessHandle),
    VmPid {
        vm_id: u64,
        raw_pid: RawWord,
        pid: ErlPid,
    },
    Pid(ErlPid),
    Named(String),
}

/// Destination accepted by `send`, `call`, and timer operations on process contexts.
///
/// Convert from a [`ProcessHandle`](crate::ProcessHandle), [`Pid`](erly_symbols::Pid),
/// [`Atom`], `&str`, or `String`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessDest(pub(crate) ProcessDestRepr);

impl ProcessDest {
    #[inline]
    pub(crate) const fn raw_pid(raw: RawWord) -> Self {
        Self(ProcessDestRepr::RawPid(raw))
    }

    #[inline]
    pub(crate) const fn handle(handle: CoreProcessHandle) -> Self {
        Self(ProcessDestRepr::Handle(handle))
    }

    #[inline]
    pub(crate) const fn pid(pid: ErlPid) -> Self {
        Self(ProcessDestRepr::Pid(pid))
    }

    #[inline]
    pub(crate) const fn named(name: String) -> Self {
        Self(ProcessDestRepr::Named(name))
    }

    #[cfg(feature = "fiber")]
    pub(crate) fn into_fiber_dest(self) -> FiberDest {
        match self.0 {
            ProcessDestRepr::RawPid(raw) => FiberDest::RawPid(raw),
            ProcessDestRepr::Handle(handle) => FiberDest::VmPid {
                raw_pid: handle.raw_pid(),
                pid: handle.pid().clone(),
                vm_id: handle.node.inner.vm_id,
            },
            ProcessDestRepr::VmPid {
                vm_id,
                raw_pid,
                pid,
            } => FiberDest::VmPid {
                raw_pid,
                pid,
                vm_id,
            },
            ProcessDestRepr::Pid(pid) => FiberDest::Pid(pid),
            ProcessDestRepr::Named(name) => FiberDest::Named(name),
        }
    }
}

impl From<FiberDest> for ProcessDest {
    fn from(dest: FiberDest) -> Self {
        match dest {
            FiberDest::RawPid(raw) => Self(ProcessDestRepr::RawPid(raw)),
            FiberDest::Pid(pid) => Self(ProcessDestRepr::Pid(pid)),
            FiberDest::Named(name) => Self(ProcessDestRepr::Named(name)),
            FiberDest::VmPid {
                raw_pid,
                pid,
                vm_id,
            } => Self(ProcessDestRepr::VmPid {
                vm_id,
                raw_pid,
                pid,
            }),
        }
    }
}

#[doc(hidden)]
impl From<RawWord> for ProcessDest {
    fn from(w: RawWord) -> Self {
        Self(ProcessDestRepr::RawPid(w))
    }
}

impl From<ErlPid> for ProcessDest {
    fn from(p: ErlPid) -> Self {
        Self(ProcessDestRepr::Pid(p))
    }
}

impl From<&ErlPid> for ProcessDest {
    fn from(p: &ErlPid) -> Self {
        Self(ProcessDestRepr::Pid(p.clone()))
    }
}

#[doc(hidden)]
impl From<&CoreProcessHandle> for ProcessDest {
    fn from(h: &CoreProcessHandle) -> Self {
        Self(ProcessDestRepr::Handle(h.clone()))
    }
}

#[doc(hidden)]
impl From<CoreProcessHandle> for ProcessDest {
    fn from(h: CoreProcessHandle) -> Self {
        Self(ProcessDestRepr::Handle(h))
    }
}

impl From<&str> for ProcessDest {
    fn from(s: &str) -> Self {
        Self(ProcessDestRepr::Named(s.to_owned()))
    }
}

impl From<String> for ProcessDest {
    fn from(s: String) -> Self {
        Self(ProcessDestRepr::Named(s))
    }
}

impl From<Atom> for ProcessDest {
    fn from(a: Atom) -> Self {
        Self(ProcessDestRepr::Named(a.as_str().to_owned()))
    }
}

impl From<&Atom> for ProcessDest {
    fn from(a: &Atom) -> Self {
        Self(ProcessDestRepr::Named(a.as_str().to_owned()))
    }
}

/// Cloneable non-owning handle addressing a spawned process in a [`CoreVm`].
#[derive(Clone)]
pub struct CoreProcessHandle {
    pub(crate) raw_pid: RawWord,
    pub(crate) node: CoreNode,
}

impl PartialEq for CoreProcessHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.node.inner, &other.node.inner) && self.raw_pid == other.raw_pid
    }
}

impl Eq for CoreProcessHandle {}

impl std::fmt::Debug for CoreProcessHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreProcessHandle")
            .field("pid", &self.pid())
            .finish()
    }
}

impl CoreProcessHandle {
    pub(crate) const fn new_raw(raw_pid: RawWord, node: CoreNode) -> Self {
        Self { raw_pid, node }
    }

    /// Returns the immediate `RawWord` PID.
    #[inline(always)]
    #[must_use]
    pub const fn raw_pid(&self) -> RawWord {
        self.raw_pid
    }

    /// Returns the canonical `erly_symbols::Pid`, with the node's current
    /// creation: a handle kept from before the node registered with EPMD
    /// names the process as it is now.
    #[inline]
    #[must_use]
    pub fn pid(&self) -> ErlPid {
        self.node.inner.raw_to_erly_pid(self.raw_pid)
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
    #[cfg(feature = "beam-core")]
    Beam(Mutex<Option<MultiSchedulerPool>>),
    Native(Mutex<Option<NativeActorPool>>),
}

#[cfg(feature = "fiber")]
struct FiberWakeInner {
    stopped: bool,
    worker: Option<JoinHandle<()>>,
    active: HashMap<(u64, u64), (Instant, u64)>,
    deadlines: BinaryHeap<Reverse<(Instant, u64, u64, u64)>>,
}

#[cfg(feature = "fiber")]
pub(crate) struct FiberWakeQueue {
    seq: AtomicU64,
    state: Mutex<FiberWakeInner>,
    cvar: Condvar,
}

#[cfg(feature = "fiber")]
impl FiberWakeQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            seq: AtomicU64::new(1),
            state: Mutex::new(FiberWakeInner {
                stopped: false,
                worker: None,
                active: HashMap::new(),
                deadlines: BinaryHeap::new(),
            }),
            cvar: Condvar::new(),
        })
    }

    fn compact_deadlines(g: &mut FiberWakeInner) {
        if g.deadlines.len() > g.active.len().saturating_mul(2).saturating_add(64) {
            g.deadlines.retain(|Reverse((when, id, pid, act_id))| {
                g.active.get(&(*pid, *act_id)) == Some(&(*when, *id))
            });
        }
    }

    pub(crate) fn schedule(
        self: &Arc<Self>,
        deadline: Instant,
        pid: RawWord,
        activation_id: u64,
        dir: &Arc<PidSlotDirectory>,
    ) -> Result<(), std::io::Error> {
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.stopped {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "fiber wake queue stopped",
            ));
        }
        let key = (pid.0, activation_id);
        if g.active
            .get(&key)
            .is_some_and(|&(existing, _)| existing == deadline)
        {
            return Ok(());
        }
        if g.worker.is_none() {
            let q = Arc::clone(self);
            let d = Arc::clone(dir);
            let join = std::thread::Builder::new()
                .name("dream-fiber-timer".to_owned())
                .spawn(move || q.run_loop(&d))?;
            g.worker = Some(join);
        }
        let id = self.seq.fetch_add(1, Ordering::Relaxed);
        g.active.insert(key, (deadline, id));
        g.deadlines
            .push(Reverse((deadline, id, pid.0, activation_id)));
        Self::compact_deadlines(&mut g);
        self.cvar.notify_one();
        Ok(())
    }

    pub(crate) fn cancel(&self, pid: RawWord, activation_id: u64) {
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.active.remove(&(pid.0, activation_id)).is_some() {
            Self::compact_deadlines(&mut g);
        }
    }

    fn run_loop(&self, dir: &PidSlotDirectory) {
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !g.stopped {
            while let Some(&Reverse((when, id, pid_raw, act_id))) = g.deadlines.peek() {
                if g.active.get(&(pid_raw, act_id)) == Some(&(when, id)) {
                    break;
                }
                g.deadlines.pop();
            }
            let now = Instant::now();
            if let Some(&Reverse((when, id, pid_raw, act_id))) = g.deadlines.peek() {
                if when <= now {
                    g.deadlines.pop();
                    if g.active.get(&(pid_raw, act_id)) == Some(&(when, id)) {
                        g.active.remove(&(pid_raw, act_id));
                        drop(g);
                        let _ = dir.send_signal(
                            RawWord(pid_raw),
                            dreamvm_core_actor::SignalEnvelope::WakeActivation {
                                activation_id: act_id,
                            },
                        );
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

    fn shutdown_and_join(&self) {
        let join = {
            let mut g = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.stopped = true;
            g.deadlines.clear();
            g.active.clear();
            self.cvar.notify_all();
            g.worker.take()
        };
        if let Some(join) = join {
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
    worker: Option<JoinHandle<()>>,
    deadlines: BinaryHeap<Reverse<(Instant, u64)>>,
    active: HashMap<u64, ActiveHostTimer>,
    /// The size `active` reaches before the next sweep for timers whose
    /// destination exited.
    sweep_at: usize,
}

/// Timers armed before the first sweep for timers whose destination exited.
const TIMER_SWEEP_FLOOR: usize = 64;

#[derive(Debug, thiserror::Error)]
pub(crate) enum HostTimerError {
    #[error("host timer service is stopped")]
    Stopped,
    #[error("process {0} belongs to a different VM")]
    ForeignHandle(ErlPid),
    #[error("host timer worker thread failed to start: {0}")]
    WorkerSpawn(#[source] std::io::Error),
}

pub(crate) struct HostTimerService {
    vm_id: u64,
    atoms: Arc<AtomTable>,
    dir: Arc<PidSlotDirectory>,
    local_node: Atom,
    creation: Arc<AtomicU32>,
    state: Mutex<HostTimerInner>,
    cvar: Condvar,
}

#[cfg(feature = "fiber")]
struct ArcHostTimerProvider(Arc<HostTimerService>);

impl HostTimerService {
    fn new(
        vm_id: u64,
        atoms: Arc<AtomTable>,
        dir: Arc<PidSlotDirectory>,
        local_node: Atom,
        creation: Arc<AtomicU32>,
    ) -> Arc<Self> {
        Arc::new(Self {
            vm_id,
            atoms,
            dir,
            local_node,
            creation,
            state: Mutex::new(HostTimerInner {
                stopped: false,
                worker: None,
                deadlines: BinaryHeap::new(),
                active: HashMap::new(),
                sweep_at: TIMER_SWEEP_FLOOR,
            }),
            cvar: Condvar::new(),
        })
    }

    fn compact_deadlines(g: &mut HostTimerInner) {
        while let Some(&Reverse((_, id))) = g.deadlines.peek() {
            if g.active.contains_key(&id) {
                break;
            }
            g.deadlines.pop();
        }
        if g.deadlines.len() > g.active.len().saturating_mul(2).saturating_add(64) {
            g.deadlines
                .retain(|Reverse((_, id))| g.active.contains_key(id));
        }
    }

    fn resolve_dest(&self, dest: &FiberDest) -> Option<RawWord> {
        if let FiberDest::VmPid { raw_pid, vm_id, .. } = dest {
            return (*vm_id == self.vm_id && self.dir.is_alive(*raw_pid)).then_some(*raw_pid);
        }
        resolve_local_dest(
            &self.dir,
            &self.atoms,
            &self.local_node,
            self.creation.load(Ordering::Acquire),
            None,
            &ProcessDest::from(dest.clone()),
        )
    }

    /// Whether `dest` is a process that has exited. OTP cancels a timer whose
    /// destination pid exits (`erlang:send_after/3`); a timer addressed to a
    /// name is kept.
    fn dest_exited(&self, dest: &FiberDest) -> bool {
        !matches!(dest, FiberDest::Named(_))
            && self
                .resolve_dest(dest)
                .is_none_or(|raw| !self.dir.is_alive(raw))
    }

    /// Drops the timers whose destination process exited, with their payloads,
    /// as OTP cancels them with the process. The sweep runs each time the
    /// active timers double, so a timer to an exited process cannot pile up
    /// past twice the live timers while its delay runs out. A native-only VM
    /// installs no kernel exit hooks and an attached one borrows its owning
    /// runtime's, so only a VM that boots its own BEAM subsystems cancels by
    /// [`Self::cancel_for_pid`] at the exit; the others rely on this sweep.
    fn sweep_exited_destinations(&self, g: &mut HostTimerInner) {
        if g.active.len() < g.sweep_at {
            return;
        }
        g.active.retain(|_, entry| !self.dest_exited(&entry.dest));
        Self::compact_deadlines(g);
        g.sweep_at = g.active.len().saturating_mul(2).max(TIMER_SWEEP_FLOOR);
    }

    /// Drops the timers addressed to the process `pid`, with their payloads,
    /// as OTP cancels them when the process exits (`erts_cancel_bif_timers` in `erts_continue_exit_process`),
    /// so a quiet VM does not hold them until their delay runs out. A timer
    /// to a registered name is kept.
    #[cfg(feature = "beam-core")]
    fn cancel_for_pid(&self, pid: RawWord) {
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.stopped || g.active.is_empty() {
            return;
        }
        let creation = self.creation.load(Ordering::Acquire);
        let before = g.active.len();
        g.active.retain(|_, entry| match &entry.dest {
            FiberDest::RawPid(raw) | FiberDest::VmPid { raw_pid: raw, .. } => *raw != pid,
            FiberDest::Pid(epid) => {
                erly_pid_to_local_raw_word(epid, self.local_node.as_str(), creation) != Some(pid)
            }
            FiberDest::Named(_) => true,
        });
        if g.active.len() != before {
            Self::compact_deadlines(&mut g);
        }
    }

    /// A timer's key: its kernel reference id, or `0`, which no timer has,
    /// for a reference this service did not mint.
    fn ref_key(timer_ref: &ErlRef) -> u64 {
        local_erl_ref_id(timer_ref).unwrap_or(0)
    }

    fn ensure_worker_locked_with<F>(
        self: &Arc<Self>,
        g: &mut HostTimerInner,
        spawn_worker: F,
    ) -> Result<(), std::io::Error>
    where
        F: FnOnce(Box<dyn FnOnce() + Send + 'static>) -> Result<JoinHandle<()>, std::io::Error>,
    {
        if g.worker.is_none() {
            let svc = Arc::clone(self);
            let join = spawn_worker(Box::new(move || svc.run_loop()))?;
            g.worker = Some(join);
        }
        Ok(())
    }

    fn deliver_fired(&self, entry: ActiveHostTimer) {
        let Some(target_raw) = self.resolve_dest(&entry.dest) else {
            return;
        };
        let mut temp = RegionOwner::with_capacity(32, 8);
        let Ok(msg_w) = slab_to_raw_word_on_owner(&mut temp, &entry.payload) else {
            return;
        };
        let final_w = if entry.wrap_timeout_tuple {
            let ref_id = Self::ref_key(&entry.timer_ref);
            let ref_w = alloc_local_ref_on_owner(&mut temp, ref_id);
            let timeout_atom = self.atoms.intern("timeout");
            temp.reserve_young(4);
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
            while let Some(&Reverse((_, ref_id))) = g.deadlines.peek() {
                if g.active.contains_key(&ref_id) {
                    break;
                }
                g.deadlines.pop();
            }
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
    ) -> Result<ErlRef, HostTimerError> {
        self.arm_for_host_with_spawner(dest, delay, payload, wrap_timeout_tuple, |entry| {
            std::thread::Builder::new()
                .name("dream-host-timers".to_owned())
                .spawn(entry)
        })
    }

    fn arm_for_host_with_spawner<F>(
        self: &Arc<Self>,
        dest: FiberDest,
        delay: Duration,
        payload: DetachedTermSlab,
        wrap_timeout_tuple: bool,
        spawn_worker: F,
    ) -> Result<ErlRef, HostTimerError>
    where
        F: FnOnce(Box<dyn FnOnce() + Send + 'static>) -> Result<JoinHandle<()>, std::io::Error>,
    {
        if let FiberDest::VmPid { ref pid, vm_id, .. } = dest
            && vm_id != self.vm_id
        {
            return Err(HostTimerError::ForeignHandle(pid.clone()));
        }
        let ref_id = alloc_kernel_ref_id();
        let timer_ref = local_erl_ref(
            &self.local_node,
            self.creation.load(Ordering::Acquire),
            ref_id,
        );
        let ms = duration_to_ms_ceil(delay);
        let deadline = dreamvm_core_actor::instant_after(Duration::from_millis(ms));

        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.stopped {
            return Err(HostTimerError::Stopped);
        }
        // A destination that exited before the timer was armed is past its
        // exit hook's `cancel_for_pid`; the reference is still returned, as
        // `erlang:send_after/3` does for a dead pid, but nothing is retained.
        // The check runs under the state lock, so an exit that follows it
        // reaches the timer through the hook.
        if self.dest_exited(&dest) {
            return Ok(timer_ref);
        }
        self.ensure_worker_locked_with(&mut g, spawn_worker)
            .map_err(HostTimerError::WorkerSpawn)?;
        self.sweep_exited_destinations(&mut g);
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

    pub(crate) fn read_timer_entry(
        &self,
        timer_ref: &ErlRef,
    ) -> Result<Option<Duration>, HostTimerError> {
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.stopped {
            return Err(HostTimerError::Stopped);
        }
        let key = Self::ref_key(timer_ref);
        let Some(entry) = g.active.get(&key) else {
            return Ok(None);
        };
        if &entry.timer_ref != timer_ref {
            return Ok(None);
        }
        if self.dest_exited(&entry.dest) {
            g.active.remove(&key);
            Self::compact_deadlines(&mut g);
            return Ok(None);
        }
        Ok(Some(
            entry.deadline.saturating_duration_since(Instant::now()),
        ))
    }

    pub(crate) fn cancel_timer_entry(
        &self,
        timer_ref: &ErlRef,
    ) -> Result<Option<Duration>, HostTimerError> {
        let mut g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if g.stopped {
            return Err(HostTimerError::Stopped);
        }
        let key = Self::ref_key(timer_ref);
        if !g
            .active
            .get(&key)
            .is_some_and(|entry| &entry.timer_ref == timer_ref)
        {
            return Ok(None);
        }
        let Some(entry) = g.active.remove(&key) else {
            return Ok(None);
        };
        Self::compact_deadlines(&mut g);
        if self.dest_exited(&entry.dest) {
            return Ok(None);
        }
        Ok(Some(
            entry.deadline.saturating_duration_since(Instant::now()),
        ))
    }

    fn shutdown_and_join(&self) {
        let join = {
            let mut g = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.stopped = true;
            g.deadlines.clear();
            g.active.clear();
            self.cvar.notify_all();
            g.worker.take()
        };
        if let Some(join) = join {
            let _ = join.join();
        }
    }
}

#[cfg(feature = "fiber")]
impl FiberTimerProvider for ArcHostTimerProvider {
    fn arm_timer(
        &self,
        dest: FiberDest,
        delay: Duration,
        payload: DetachedTermSlab,
        wrap_timeout_tuple: bool,
    ) -> Result<ErlRef, FiberSendError> {
        self.0
            .arm_for_host(dest, delay, payload, wrap_timeout_tuple)
            .map_err(|err| match err {
                HostTimerError::Stopped => FiberSendError::VmStopped,
                HostTimerError::ForeignHandle(pid) => FiberSendError::ForeignProcessHandle { pid },
                HostTimerError::WorkerSpawn(io) => FiberSendError::TimerWorkerSpawn(io.to_string()),
            })
    }

    fn read_timer(&self, timer_ref: &ErlRef) -> Result<Option<Duration>, FiberSendError> {
        self.0
            .read_timer_entry(timer_ref)
            .map_err(|_| FiberSendError::VmStopped)
    }

    fn cancel_timer(&self, timer_ref: &ErlRef) -> Result<Option<Duration>, FiberSendError> {
        self.0
            .cancel_timer_entry(timer_ref)
            .map_err(|_| FiberSendError::VmStopped)
    }
}

impl HostTimerService {
    pub(crate) fn read_timer(
        &self,
        timer_ref: &ErlRef,
    ) -> Result<Option<Duration>, HostTimerError> {
        self.read_timer_entry(timer_ref)
    }

    pub(crate) fn cancel_timer(
        &self,
        timer_ref: &ErlRef,
    ) -> Result<Option<Duration>, HostTimerError> {
        self.cancel_timer_entry(timer_ref)
    }

    /// How many timers are armed and not yet delivered or cancelled.
    #[cfg(test)]
    pub(crate) fn armed_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
            .len()
    }
}

type StopHook = Box<dyn FnOnce() + Send>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShutdownPhase {
    Running,
    InProgress(std::thread::ThreadId),
    Completed(CoreShutdownOutcome),
}

static NEXT_VM_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn alloc_vm_id() -> u64 {
    NEXT_VM_ID.fetch_add(1, Ordering::Relaxed)
}

type BirthWaiterEntry = (RawWord, std::sync::Weak<BirthMonitorSharedState>);

pub(crate) struct CoreNodeInner {
    pub(crate) vm_id: u64,
    pub(crate) node_atom: Atom,
    pub(crate) node_name_obj: NodeName,
    /// Incarnation number; a distribution node can adopt EPMD's after boot.
    pub(crate) creation_cell: Arc<AtomicU32>,
    pub(crate) atoms: Arc<AtomTable>,
    pub(crate) nodes: Arc<NodeIdentityTable>,
    pub(crate) dir: Arc<PidSlotDirectory>,
    pub(crate) resources: Arc<SharedColdResourceTable>,
    pub(crate) owners: Arc<CoreResourceOwnerRegistry>,
    /// Shared with the code server of a VM that runs BEAM code.
    pub(crate) extensions: Arc<VmExtensions>,
    pub(crate) env_store: Arc<EnvStore>,
    pub(crate) thread_pool: Arc<ThreadTierPool>,
    pub(crate) thread_acquire_timeout: Duration,
    pub(crate) stopped: Arc<AtomicBool>,
    #[cfg(feature = "fiber")]
    pub(crate) wake_queue: Arc<FiberWakeQueue>,
    pub(crate) timers: Arc<HostTimerService>,
    /// The Tokio runtime async and thread process bodies run inside.
    #[cfg(feature = "tokio")]
    pub(crate) tokio: tokio::runtime::Handle,
    /// This VM's claim on the process's OS signals, released at shutdown.
    pub(crate) os_signals: Mutex<Option<dreamvm_resources::os_signal::OsSignalOwner>>,
    /// OS signals trapped by this VM's processes.
    pub(crate) signal_traps: ProcessSignalTraps,
    /// `i64::MIN` until the VM halts itself.
    pub(crate) halt_status: std::sync::atomic::AtomicI64,
    #[cfg(feature = "beam-core")]
    pub(crate) attached_code_view: Option<dreamvm_core_exec::CodeServerView>,
    #[cfg(feature = "beam-core")]
    pub(crate) code_server: Option<Arc<CodeServer>>,
    #[cfg(feature = "beam-core")]
    pub(crate) code_path: Option<Arc<std::sync::RwLock<CodePath>>>,
    #[cfg(feature = "beam-core")]
    pub(crate) rustler_lease: Mutex<Option<Arc<dyn CoreVmRustlerLease>>>,
    #[cfg(all(feature = "beam-core", feature = "ets"))]
    pub(crate) _ets_guard: Option<dreamvm_ets::registry::CoreEtsBindingGuard>,
    #[cfg(feature = "beam-core")]
    pub(crate) subsystems: Option<Arc<HostBeamSubsystems>>,
    /// Set by [`CoreVm::attach`]: the runtime that owns the shared resource
    /// table closes its native callables, closes the table, and releases its
    /// grain attachment.
    pub(crate) attached: bool,
    pub(crate) external_native_hooks: std::sync::OnceLock<()>,
    pub(crate) boot_reports: Mutex<Vec<Box<dyn std::any::Any + Send + Sync>>>,
    pub(crate) on_stop_hooks: Mutex<Option<Vec<StopHook>>>,
    birth_waiters: Mutex<Option<Vec<BirthWaiterEntry>>>,
    shutdown_state: Mutex<ShutdownPhase>,
    shutdown_cvar: Condvar,
    pub(crate) backend: CorePoolBackend,
    pub(crate) slice_budget: SliceBudgetHandle,
    #[cfg_attr(not(feature = "beam-core"), allow(dead_code))]
    pub(crate) initial_beam_slice_budget: u32,
    pub(crate) thread_joins: Arc<Mutex<Vec<ThreadJoinEntry>>>,
    thread_home_handoffs: ThreadHomeHandoffs,
    pub(crate) cohort_accounts: Mutex<HashMap<u32, Arc<dreamvm_alloc::NativeAccount>>>,
    pub(crate) memory_quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    pub(crate) charged_atom_bytes: core::sync::atomic::AtomicUsize,
}

impl Drop for CoreNodeInner {
    fn drop(&mut self) {
        if !self.attached {
            self.extensions.close();
        }
    }
}

impl CoreNodeInner {
    #[cfg(feature = "beam-core")]
    pub(crate) fn run_with_memory_quota<R>(&self, f: impl FnOnce() -> R) -> R {
        if let Some(ref quota) = self.memory_quota
            && !dreamvm_core_heap::quota::has_active_isolate_quota()
        {
            dreamvm_core_heap::quota::with_isolate_quota(Some(quota), f)
        } else {
            f()
        }
    }

    pub(crate) fn check_memory_limit(&self) -> Result<(), CoreBootError> {
        let Some(ref q) = self.memory_quota else {
            return Ok(());
        };
        let cur_atom = self.atoms.memory().allocated;
        let mut prev_atom = self.charged_atom_bytes.load(Ordering::Relaxed);
        while cur_atom > prev_atom {
            match self.charged_atom_bytes.compare_exchange_weak(
                prev_atom,
                cur_atom,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    q.record_cat_alloc(
                        dreamvm_core_heap::quota::QuotaCategory::Atom,
                        cur_atom - prev_atom,
                    );
                    break;
                }
                Err(actual) => prev_atom = actual,
            }
        }
        let used = q.total_live_bytes();
        let limit = q.quota().max_total_bytes;
        if used > limit {
            Err(CoreBootError::MemoryLimitExceeded {
                used_bytes: used as u64,
                limit_bytes: limit as u64,
            })
        } else {
            Ok(())
        }
    }
    /// Leases a per-process `OriginAlloc` `NativeAccount` (`u16` slot) and publishes it
    /// on `PidSlot`, falling back to a shared cohort account keyed by `cohort_atom`
    /// when `4,094` distinct accounts are active simultaneously.
    pub(crate) fn lease_native_account(
        &self,
        raw_pid: RawWord,
        cohort_atom: u32,
    ) -> (u16, dreamvm_alloc::NativeAccount) {
        if let Ok(acct) = dreamvm_alloc::NativeAccount::try_new() {
            let slot_id = acct.slot();
            if let Some(slot) = self.dir.slot_for_pid(raw_pid) {
                slot.set_native_origin_slot(slot_id);
            }
            return (slot_id, acct);
        }
        (
            self.publish_cohort_account(raw_pid, cohort_atom),
            dreamvm_alloc::NativeAccount::none(),
        )
    }

    /// Keeps a running thread home's join handle for shutdown, which ends its
    /// `handoff`, and joins the threads that have finished since.
    fn retain_thread_home(&self, join: JoinHandle<()>, handoff: ThreadHomeHandoff<'_>) {
        let mut finished = Vec::new();
        {
            let mut joins = self
                .thread_joins
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut idx = 0;
            while idx < joins.len() {
                if joins[idx].handle.is_finished() {
                    finished.push(joins.swap_remove(idx));
                } else {
                    idx += 1;
                }
            }
            joins.push(ThreadJoinEntry {
                handle: join,
                kind: ThreadJoinKind::ThreadHome,
            });
        }
        drop(handoff);
        for done in finished {
            let _ = done.handle.join();
        }
    }

    /// Drops the processes still queued for the stopped schedulers.
    fn drop_queued_spawns(&self) {
        for shard in &self.dir.shards {
            let mut spawns = Vec::new_in(dreamvm_core_heap::origin_alloc::OriginAlloc::new());
            shard.drain_spawns(&mut spawns);
            drop(spawns);
            drop(shard.take_immigrants());
        }
    }

    /// The deadline of a call made now with `timeout`. Only a node attached to a
    /// simulated VM runs on a virtual clock.
    fn call_deadline(&self, timeout: Duration) -> CallDeadline {
        let virtual_clock = self.attached && !self.dir.is_real_time_clock();
        CallDeadline::for_clock(timeout, virtual_clock)
    }

    /// Publishes the shared `NativeAccount` of `cohort_atom` on `raw_pid`'s
    /// `PidSlot`. The VM holds cohort accounts for its lifetime, so this suits a
    /// process whose home has no owner to keep a per-process lease alive.
    pub(crate) fn publish_cohort_account(&self, raw_pid: RawWord, cohort_atom: u32) -> u16 {
        let mut cohorts = self
            .cohort_accounts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let shared = cohorts
            .entry(cohort_atom)
            .or_insert_with(|| Arc::new(dreamvm_alloc::NativeAccount::none()));
        // An unattributed cohort (slot `0`) tries again for a lease, since origin
        // slots free up as processes exit.
        if shared.slot() == 0
            && let Ok(account) = dreamvm_alloc::NativeAccount::try_new()
        {
            *shared = Arc::new(account);
        }
        let slot_id = shared.slot();
        if let Some(slot) = self.dir.slot_for_pid(raw_pid) {
            slot.set_native_origin_slot(slot_id);
        }
        slot_id
    }

    /// The local node's incarnation number.
    #[inline]
    pub(crate) fn creation(&self) -> u32 {
        self.creation_cell.load(Ordering::Acquire)
    }

    /// This VM's identity for the codec, so its own pids, ports and references
    /// encode as local terms.
    pub(crate) fn local_node(&self) -> LocalNode<'_> {
        LocalNode {
            nodes: &self.nodes,
            name: &self.node_atom,
            creation: self.creation(),
        }
    }

    /// Encodes `val` onto `owner` as this VM writes terms.
    pub(crate) fn encode_on<T: NifBeamEncode>(
        &self,
        val: &T,
        owner: &mut RegionOwner,
    ) -> Result<RawWord, CoreEncodeError> {
        encode_nif_on_owner(
            val,
            owner,
            &self.atoms,
            Some(&self.resources),
            Some(self.local_node()),
        )
    }

    /// Decodes `word` on `owner` as this VM reads terms.
    pub(crate) fn decode_on<T>(
        &self,
        owner: &RegionOwner,
        word: RawWord,
    ) -> Result<T, CoreDecodeError>
    where
        T: for<'turn> NifBeamDecode<'turn>,
    {
        crate::core_host::gen_server::decode_nif_on_owner_with_arcs(
            owner,
            word,
            &self.atoms,
            Some(&self.resources),
            Some(self.local_node()),
            Some((&self.atoms, Some(&self.resources), Some(&self.nodes))),
        )
    }

    /// Decodes an owned term as this VM reads terms.
    pub(crate) fn decode_detached<T>(&self, det: &DetachedTerm) -> Result<T, CoreDecodeError>
    where
        T: for<'turn> NifBeamDecode<'turn>,
    {
        let mut temp = RegionOwner::with_capacity(16, 8);
        let root = det.materialize_into(&mut temp);
        self.decode_on(&temp, root)
    }

    /// Encodes `val` into an owned term as this VM writes terms.
    pub(crate) fn encode_detached<T: NifBeamEncode>(
        &self,
        val: &T,
    ) -> Result<DetachedTerm, CoreEncodeError> {
        let mut temp = RegionOwner::with_capacity(16, 8);
        let root = self.encode_on(val, &mut temp)?;
        Ok(DetachedTerm::from_owner(&mut temp, root))
    }

    pub(crate) fn check_dest_owner(&self, dst: &ProcessDest) -> Result<(), NodeDestError> {
        match &dst.0 {
            ProcessDestRepr::Handle(handle)
                if !core::ptr::eq(self, Arc::as_ptr(&handle.node.inner)) =>
            {
                Err(NodeDestError::ForeignProcessHandle { pid: handle.pid() })
            }
            ProcessDestRepr::VmPid { vm_id, pid, .. } if *vm_id != self.vm_id => {
                Err(NodeDestError::ForeignProcessHandle { pid: pid.clone() })
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn resolve_dest(&self, dest: &ProcessDest) -> Option<RawWord> {
        resolve_local_dest(
            &self.dir,
            &self.atoms,
            &self.node_atom,
            self.creation(),
            Some(self),
            dest,
        )
    }

    /// Where a send to `dst` goes: a pid of another node needs distribution.
    pub(crate) fn send_route(&self, dst: &ProcessDest) -> Result<SendRoute, SendError> {
        self.check_dest_owner(dst).map_err(SendError::Destination)?;
        if let ProcessDestRepr::Pid(pid) = &dst.0
            && pid.node() != &self.node_atom
        {
            return self.remote_route(RemoteDest::Pid(pid.clone()));
        }
        Ok(match self.send_target(dst)? {
            Some(pid) => SendRoute::Local(match &dst.0 {
                ProcessDestRepr::Named(name) => lookup_atom_existing(&self.atoms, name)
                    .map_or(SentTo::Process(pid), |name| SentTo::Name { name, pid }),
                _ => SentTo::Process(pid),
            }),
            None => SendRoute::Dropped,
        })
    }

    /// The route to `to` on another node, or why this VM cannot reach it.
    pub(crate) fn remote_route(&self, to: RemoteDest) -> Result<SendRoute, SendError> {
        if self
            .dir
            .subsystems()
            .is_some_and(|hooks| hooks.dist_is_alive())
        {
            return Ok(SendRoute::Remote(to));
        }
        Err(SendError::Destination(match to {
            RemoteDest::Pid(pid) => NodeDestError::RemotePidUnsupported { pid },
            RemoteDest::Name { name, node } => NodeDestError::RemoteUnsupported { name, node },
        }))
    }

    /// Sends the message `encode` builds from `from` along `route`: a local
    /// process through `local`, which keeps the caller's own send order, or
    /// another node through distribution. `encode` runs only when the message
    /// goes somewhere.
    pub(crate) fn deliver(
        &self,
        from: RawWord,
        route: SendRoute,
        encode: impl FnOnce() -> Result<DetachedTerm, SendError>,
        local: impl FnOnce(SentTo, DetachedTerm) -> Result<(), SendError>,
    ) -> Result<(), SendError> {
        match route {
            SendRoute::Dropped => Ok(()),
            SendRoute::Local(to) => local(to, encode()?),
            SendRoute::Remote(to) => {
                self.send_remote(from, &to, &encode()?);
                Ok(())
            }
        }
    }

    /// `{Tag, Reply}` for the call `to` came from, with the caller's exact tag:
    /// `gen:call` waits for `{[alias | Mref], Reply}`.
    pub(crate) fn reply_message(
        temp: &mut RegionOwner,
        to: &crate::fiber_types::ReplyTo,
        reply: RawWord,
    ) -> DetachedTerm {
        let tag = to.tag.materialize_into(temp);
        temp.reserve_young(3);
        let idx = temp.young_top;
        temp.young[idx] = RawWord::tuple_header(2);
        temp.young[idx + 1] = tag;
        temp.young[idx + 2] = reply;
        temp.young_top = idx + 3;
        let tuple = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
        DetachedTerm::from_owner(temp, tuple)
    }

    /// Where the reply to `to` goes, or `None` for a caller this VM cannot
    /// reach, whose reply is dropped as `gen:reply/2` drops one to a gone caller.
    pub(crate) fn reply_route(&self, to: &crate::fiber_types::ReplyTo) -> Option<ReplyRoute> {
        match to.tag_ref_id {
            Some(alias) if alias & ALIAS_REF_FLAG != 0 => Some(ReplyRoute::Alias(alias)),
            // `gen:reply/2` answers an `[alias | Ref]` tag through the alias
            // even when the caller pid is local (a forwarded call).
            None if self.names_external_alias(&to.tag) => Some(ReplyRoute::ExternalAlias),
            _ if to.raw_client.as_pid().is_some() => Some(ReplyRoute::Process(SendRoute::Local(
                SentTo::Process(to.raw_client),
            ))),
            _ => self
                .send_route(&ProcessDest::pid(to.client_pid.clone()))
                .ok()
                .map(ReplyRoute::Process),
        }
    }

    /// Registers `name` for `pid`. A name that is taken, or a process that
    /// owns one already, is a conflict; a process that exited is not.
    pub(crate) fn register_name_for(
        &self,
        name: &str,
        pid: RawWord,
    ) -> Result<(), CoreRegisterError> {
        let atom_id = self.atoms.intern(name);
        if self.dir.register_name(atom_id, pid) {
            Ok(())
        } else if self.dir.is_alive(pid) {
            Err(CoreRegisterError::Conflict(name.to_owned()))
        } else {
            Err(CoreRegisterError::ProcessExited)
        }
    }

    /// Whether a call's reply `tag` is `[alias | Ref]` (or the `multi_call`
    /// form `[[alias | Ref] | _]`) with `Ref` minted on another node.
    pub(crate) fn names_external_alias(&self, tag: &DetachedTerm) -> bool {
        let Some(alias_atom) = self.atoms.lookup("alias") else {
            return false;
        };
        let mut heap = RegionOwner::with_capacity(16, 8);
        let tag = tag.materialize_into(&mut heap);
        heap.with_turn_read(tag, |read, bw| {
            external_alias_ref(read, bw, alias_atom).is_some()
        })
        .unwrap_or(false)
    }

    /// Sends a call's reply `{Tag, Reply}` to the alias another node minted
    /// for the call, as `gen:reply/2` does with `Alias ! {Tag, Reply}`: that
    /// node drops it once the call timed out or the connection was lost. Like
    /// `erlang:send/2`, it never fails, and an unconnected node drops the
    /// message. Returns whether `Tag` names such an alias.
    pub(crate) fn send_external_alias_reply(&self, from: RawWord, reply: &DetachedTerm) -> bool {
        let Some(alias_atom) = self.atoms.lookup("alias") else {
            return false;
        };
        let mut heap = RegionOwner::with_capacity(32, 8);
        let message = reply.materialize_into(&mut heap);
        let Some(alias) = heap
            .with_turn_read(message, |read, bw| {
                let tag = read.tuple_element_1based(bw, 1)?;
                external_alias_ref(read, tag, alias_atom)
            })
            .flatten()
        else {
            return false;
        };
        if let Some(hooks) = self.dir.subsystems() {
            let _ = hooks.dist_send_remote_alias(
                from,
                alias,
                message,
                false,
                false,
                None,
                &mut heap,
                &self.atoms,
            );
        }
        true
    }

    /// Hands `payload` to distribution for `to`. Like `erlang:send/2` to another
    /// node, it never fails: an unconnected node drops the message.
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

    /// The process a send to `dst` reaches: `None` for a dead pid, whose
    /// message OTP drops, and [`SendError::NotRegistered`] for an unregistered name.
    pub(crate) fn send_target(&self, dst: &ProcessDest) -> Result<Option<RawWord>, SendError> {
        match (self.resolve_dest(dst), &dst.0) {
            (Some(target), _) => Ok(Some(target)),
            (None, ProcessDestRepr::Named(name)) => Err(SendError::NotRegistered {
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
        self.decode_detached(reply)
            .map_err(|error| EvalError::Decode {
                source: self.owned_term(reply),
                error,
            })
    }

    /// Decodes a BEAM reply, returning a source-preserving [`DecodeFailure`] with
    /// bounded field/index path and `OwnedTerm` when decoding fails.
    pub(crate) fn decode_reply_detailed<Resp>(
        &self,
        reply: &DetachedTerm,
    ) -> Result<Resp, EvalError>
    where
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let mut temp = RegionOwner::with_capacity(16, 8);
        let root = reply.materialize_into(&mut temp);
        let outcome = temp.with_turn_read(root, |read, bw| {
            let scratch = dreamvm_nif::core_codec::TurnByteScratch::new();
            let dec = dreamvm_nif::core_codec::TurnDecoder::new(read, &self.atoms, &scratch)
                .with_shared_cold_table(&self.resources)
                .with_local_node(&self.node_atom, self.creation())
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
            Some(Err((path, observed, error))) => {
                Err(EvalError::ResultDecode(dreamvm_nif::DecodeFailure {
                    raw_term: self.owned_term(reply),
                    path,
                    observed,
                    error,
                }))
            }
            None => Err(EvalError::ResultDecode(dreamvm_nif::DecodeFailure {
                raw_term: self.owned_term(reply),
                path: String::new(),
                observed: "invalid pointer".to_owned(),
                error: CoreDecodeError::WrongType {
                    expected: "valid turn term",
                    actual: "invalid pointer",
                },
            })),
        }
    }

    /// Encode a heterogeneous [`BeamCohortEncode`] argument tuple onto a temporary
    /// `SPACE_YOUNG` `RegionOwner` (`OverflowScratch` fallback absorbed in place) and
    /// extract each argument's `DetachedTerm` without intermediate AST staging.
    pub(crate) fn encode_cohort_detached<Args: dreamvm_nif::BeamCohortEncode>(
        &self,
        cohort: &Args,
    ) -> Result<Vec<DetachedTerm>, CoreEncodeError> {
        if Args::ARITY == 0 {
            return Ok(Vec::new());
        }
        let mut owner = RegionOwner::with_capacity(32 + Args::ARITY * 4, 8);
        let mut roots = [RawWord::NIL; dreamvm_nif::core_codec::MAX_BEAM_COHORT_ARITY];
        let len = dreamvm_nif::encode_cohort_onto_owner(
            cohort,
            &mut owner,
            &self.atoms,
            Some(&self.resources),
            Some(&self.nodes),
            self.node_atom.as_str(),
            self.creation(),
            &mut roots,
        )?;
        let mut out = Vec::with_capacity(len);
        for &w in &roots[..len] {
            out.push(DetachedTerm::from_owner(&mut owner, w));
        }
        Ok(out)
    }

    /// Verifies a slice/iterator of [`dreamvm_nif::BeamModuleImportDeclaration`]s against
    /// this VM's `CodeServer` and linked `CoreBifRegistration`s.
    pub(crate) fn verify_imports<'a>(
        &self,
        declarations: impl IntoIterator<Item = &'a dreamvm_nif::BeamModuleImportDeclaration>,
    ) -> Result<(), dreamvm_nif::BeamExportVerificationError> {
        #[cfg(not(feature = "beam-core"))]
        {
            let mut mismatches = Vec::new();
            for decl in declarations {
                mismatches.push(dreamvm_nif::BeamExportMismatch::MissingModule {
                    module: decl.module.to_owned(),
                    function: decl.function.to_owned(),
                    arity: decl.arity,
                });
            }
            if mismatches.is_empty() {
                Ok(())
            } else {
                Err(dreamvm_nif::BeamExportVerificationError::new(mismatches))
            }
        }
        #[cfg(feature = "beam-core")]
        {
            let cs_view: Option<Arc<dreamvm_core_code::CodeServer>> = match &self.backend {
                CorePoolBackend::Beam(mtx) => mtx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                    .map(|p| p.latest_code_server().clone())
                    .or_else(|| self.code_server.clone())
                    .or_else(|| self.attached_code_view.as_ref().map(|v| v.current())),
                CorePoolBackend::Native(_) => None,
            };
            crate::core_vm::verify_beam_imports(
                cs_view.as_deref(),
                &self.atoms,
                declarations
                    .into_iter()
                    .map(|decl| (decl.module, decl.function, decl.arity)),
            )
        }
    }

    /// A raised BEAM exception of `class` (an atom id) with `reason` (and empty stacktrace).
    #[cfg(feature = "beam-core")]
    pub(crate) fn raised(&self, class: Option<u32>, reason: &DetachedTerm) -> EvalError {
        self.raised_with_stacktrace(class, reason, None)
    }

    /// Projects a finished runner record into its [`EvalError`]: the record has
    /// no normal return here, so an absent exception is an ordinary exit.
    #[cfg(feature = "beam-core")]
    pub(crate) fn raise_completed(
        &self,
        done: dreamvm_core_exec::CompletedActorRecord,
    ) -> EvalError {
        let (class, reason) = match done.uncaught_exception {
            Some((class, reason)) => (Some(class), reason),
            None => (Some(dreamvm_core_word::ATOM_EXIT), done.exit_reason),
        };
        self.raised(class, &reason)
    }

    /// A raised BEAM exception of `class` (an atom id) with `reason` and optional `stacktrace`.
    pub(crate) fn raised_with_stacktrace(
        &self,
        class: Option<u32>,
        reason: &DetachedTerm,
        stacktrace: Option<&DetachedTerm>,
    ) -> EvalError {
        let class = class
            .and_then(|id| self.atom_name(id))
            .map_or(ExceptionClass::Error, |name| {
                ExceptionClass::from_class_str(&name)
            });
        EvalError::Raised {
            class,
            reason: self.owned_term(reason),
            stacktrace: stacktrace.map_or_else(dreamvm_nif::core_codec::OwnedTerm::nil, |st| {
                self.owned_term(st)
            }),
        }
    }

    /// Whether `module:function/arity` is a canonical or registered BIF.
    #[cfg(feature = "beam-core")]
    pub(crate) fn is_builtin_bif(module: &str, function: &str, arity: usize) -> bool {
        let Ok(arity_u32) = u32::try_from(arity) else {
            return false;
        };
        dreamvm_bif_stdlib::is_canonical_bif(module, function, arity_u32)
            || dreamvm_core_code::inventory::iter::<dreamvm_core_bif::CoreBifRegistration>
                .into_iter()
                .any(|r| {
                    r.is_public
                        && r.module == module
                        && r.function == function
                        && r.arity == arity_u32
                })
    }

    /// Whether `module:function/arity` is a BIF or exported by loaded code.
    #[cfg(feature = "beam-core")]
    pub(crate) fn exported(&self, module: &str, function: &str, arity: usize) -> bool {
        // `erlang:is_alive/0` is Erlang code in OTP (`erlang:is_builtin/3` is
        // `false`), and `dreamvm-core-exec` also evaluates it natively when an
        // SDK VM runs without `erlang.beam` loaded.
        if Self::is_builtin_bif(module, function, arity)
            || dreamvm_core_exec::beam_ops::is_standalone_erlang_export(module, function, arity)
        {
            return true;
        }
        if let (Some(m), Some(f), Ok(arity)) = (
            lookup_atom_existing(&self.atoms, module),
            lookup_atom_existing(&self.atoms, function),
            u8::try_from(arity),
        ) {
            return self
                .current_code_server()
                .is_some_and(|cs| cs.resolve_export(m, f, arity).is_some());
        }
        false
    }

    #[cfg(feature = "beam-core")]
    fn eval_undef(&self, module: &str, function: &str, arity: usize) -> EvalError {
        let hint = (|| {
            let code = self.current_code_server()?;
            if let Some(loaded) =
                lookup_atom_existing(&self.atoms, module).and_then(|atom| code.get_active(atom))
            {
                let function = lookup_atom_existing(&self.atoms, function)?;
                let mut arities: Vec<_> = loaded
                    .exports
                    .keys()
                    .filter(|&&(name, n)| name == function && usize::from(n) != arity)
                    .map(|&(_, n)| n)
                    .collect();
                arities.sort_unstable();
                return (!arities.is_empty()).then(|| {
                    let arities: Vec<_> = arities.iter().map(u8::to_string).collect();
                    format!("available arities: {}", arities.join(", "))
                });
            }
            if module.starts_with("Elixir.") {
                return None;
            }
            let elixir = format!("Elixir.{module}");
            lookup_atom_existing(&self.atoms, &elixir)
                .and_then(|atom| code.get_active(atom))
                .map(|_| format!("did you mean '{elixir}'?"))
        })();
        EvalError::Undef {
            module: module.to_owned(),
            function: function.to_owned(),
            arity: arity as u32,
            hint,
        }
    }

    /// Builds the `[Mod, Fun, Arity]` argument list for `__dreamvm_host:ensure_exported/3`
    /// when that helper is loaded and the target names are valid atoms.
    #[cfg(feature = "beam-core")]
    fn ensure_exported_args(
        &self,
        module: &str,
        function: &str,
        arity: usize,
    ) -> Option<[DetachedTerm; 3]> {
        let arity_i64 = i64::try_from(arity).ok()?;
        if module.chars().count() > 255
            || function.chars().count() > 255
            || !self.exported("__dreamvm_host", "ensure_exported", 3)
        {
            return None;
        }
        Some([
            DetachedTerm::immediate(RawWord::atom(self.atoms.intern(module))),
            DetachedTerm::immediate(RawWord::atom(self.atoms.intern(function))),
            DetachedTerm::immediate(RawWord::small(arity_i64)),
        ])
    }

    /// Whether an isolated runner exited with `undef` before executing any code.
    #[cfg(feature = "beam-core")]
    pub(crate) fn is_spawn_refused_undef(done: &dreamvm_core_exec::CompletedActorRecord) -> bool {
        done.total_reds == 0 && done.exit_reason.as_atom() == Some(dreamvm_core_word::ATOM_UNDEF)
    }

    /// Reserves a pid for a new native process. A pid used before starts with a
    /// resource owner of its own.
    pub(crate) fn reserve_pid(&self) -> Option<(u16, RawWord, u32)> {
        let reserved = self.dir.try_reserve_pid_round_robin()?;
        if let Some(pid) = CorePid::from_raw(reserved.1) {
            self.owners.mark_owner_born(pid);
        }
        Some(reserved)
    }

    /// Why a call that [`CoreNode::with_process`] drove has no result. Resumes
    /// a panic of its body.
    fn call_scope_error(&self, err: CoreScopeError) -> CallError {
        match err {
            CoreScopeError::Panicked(payload) => resume_unwind(payload),
            CoreScopeError::Spawn(CoreSpawnError::VmStopped) => CallError::VmStopped,
            _ if self.stopped.load(Ordering::Acquire) => CallError::VmStopped,
            other => CallError::WorkerUnavailable(other.to_string()),
        }
    }

    /// [`Self::call_scope_error`] for a wait.
    fn wait_scope_error(&self, err: CoreScopeError) -> WaitError {
        match err {
            CoreScopeError::Panicked(payload) => resume_unwind(payload),
            CoreScopeError::Spawn(CoreSpawnError::VmStopped) => WaitError::VmStopped,
            _ if self.stopped.load(Ordering::Acquire) => WaitError::VmStopped,
            CoreScopeError::Closed => WaitError::ProcessClosed,
            CoreScopeError::Spawn(CoreSpawnError::ThreadSpawnFailed { kind, message }) => {
                WaitError::WorkerSpawn(std::io::Error::new(kind, message))
            }
            CoreScopeError::Spawn(limit) => WaitError::WorkerLimit(limit.to_string()),
        }
    }

    /// Why a thread process got no answer from its scheduler: the VM stopped,
    /// or the process itself has exited.
    fn closed_call_error(&self) -> CallError {
        if self.stopped.load(Ordering::Acquire) {
            CallError::VmStopped
        } else {
            CallError::WorkerUnavailable(PROCESS_EXITED.to_owned())
        }
    }

    /// [`Self::closed_call_error`] for same-pid BEAM code.
    fn closed_eval_error(&self) -> EvalError {
        if self.stopped.load(Ordering::Acquire) {
            EvalError::VmStopped
        } else {
            EvalError::WorkerUnavailable(PROCESS_EXITED.to_owned())
        }
    }

    /// Why a birth monitor's observer ended without a reason to report.
    fn closed_wait_error(&self) -> WaitError {
        if self.stopped.load(Ordering::Acquire) {
            WaitError::VmStopped
        } else {
            WaitError::ProcessClosed
        }
    }

    #[cfg(feature = "beam-core")]
    fn spawn_beam_mfa(
        &self,
        module: &str,
        function: &str,
        args: &[DetachedTerm],
    ) -> Option<RawWord> {
        match &self.backend {
            CorePoolBackend::Beam(mtx) => mtx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .map(|p| p.spawn_beam_mfa(module, function, args)),
            CorePoolBackend::Native(_) => None,
        }
    }

    #[cfg(feature = "beam-core")]
    fn take_completed_record(
        &self,
        runner_pid: RawWord,
    ) -> Option<dreamvm_core_exec::CompletedActorRecord> {
        match &self.backend {
            CorePoolBackend::Beam(mtx) => mtx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .and_then(|p| p.take_completed_record(runner_pid)),
            CorePoolBackend::Native(_) => None,
        }
    }

    pub(crate) fn register_birth_waiter(
        &self,
        obs_pid: RawWord,
        state: &Arc<BirthMonitorSharedState>,
    ) -> bool {
        let mut guard = self
            .birth_waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(waiters) = guard.as_mut() else {
            return false;
        };
        waiters.retain(|(_, w)| w.strong_count() > 0);
        waiters.push((obs_pid, Arc::downgrade(state)));
        true
    }

    pub(crate) fn register_on_stop_hook(&self, callback: impl FnOnce() + Send + 'static) {
        let immediate = {
            let mut guard = self
                .on_stop_hooks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(hooks) = guard.as_mut() {
                hooks.push(Box::new(callback));
                None
            } else {
                Some(callback)
            }
        };
        if let Some(cb) = immediate {
            cb();
        }
    }

    /// Stops the VM: with `drain`, waits until then for processes to finish, then
    /// joins every scheduler and host thread. Past the deadline it still runs the
    /// stop hooks and joins every thread home, and only leaves reentrant BIF
    /// workers behind. Without `drain` nothing is awaited but the joins. When `wait_if_in_progress` is `true`,
    /// concurrent callers await the first retirement owner and observe its
    /// terminal outcome; destructors pass `false` so a `ThreadHome` dropping a
    /// VM handle during shutdown never deadlocks with the owner joining it.
    ///
    /// A same-VM `ThreadHome` cannot join itself and must never publish
    /// `ShutdownPhase::Completed` before an independent owner joins it; when
    /// shutdown has not started yet it hands retirement off to a detached
    /// `dreamvm-self-stop` thread and returns immediately.
    pub(crate) fn shutdown(
        self: &Arc<Self>,
        drain: Option<ShutdownDeadline>,
        wait_if_in_progress: bool,
    ) -> CoreShutdownOutcome {
        self.shutdown_with_runtime(
            drain,
            wait_if_in_progress,
            #[cfg(feature = "tokio")]
            None,
        )
    }

    pub(crate) fn shutdown_with_runtime(
        self: &Arc<Self>,
        drain: Option<ShutdownDeadline>,
        wait_if_in_progress: bool,
        #[cfg(feature = "tokio")] owned_runtime: Option<tokio::runtime::Runtime>,
    ) -> CoreShutdownOutcome {
        if is_active_thread_home_of(self.vm_id) {
            return self.shutdown_from_thread_home(
                drain,
                #[cfg(feature = "tokio")]
                owned_runtime,
            );
        }
        let outcome = self.shutdown_on_owner_thread(drain, wait_if_in_progress, None);
        #[cfg(feature = "tokio")]
        if let Some(runtime) = owned_runtime {
            runtime.shutdown_background();
        }
        outcome
    }

    fn shutdown_from_thread_home(
        self: &Arc<Self>,
        drain: Option<ShutdownDeadline>,
        #[cfg(feature = "tokio")] owned_runtime: Option<tokio::runtime::Runtime>,
    ) -> CoreShutdownOutcome {
        {
            let phase = self
                .shutdown_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match *phase {
                ShutdownPhase::Completed(outcome) => {
                    #[cfg(feature = "tokio")]
                    if let Some(runtime) = owned_runtime {
                        runtime.shutdown_background();
                    }
                    return outcome;
                }
                ShutdownPhase::InProgress(_) => {
                    // An independent owner is already running shutdown and will
                    // join this ThreadHome; return without blocking on
                    // `shutdown_cvar` or publishing terminal completion.
                    #[cfg(feature = "tokio")]
                    if let Some(runtime) = owned_runtime {
                        runtime.shutdown_background();
                    }
                    return CoreShutdownOutcome::Drained;
                }
                ShutdownPhase::Running => {}
            }
        }
        let inner = Arc::clone(self);
        let (started_tx, started_rx) = std::sync::mpsc::sync_channel::<()>(1);
        #[cfg(feature = "tokio")]
        let mut owned_runtime = owned_runtime;
        #[cfg(feature = "tokio")]
        let runtime_for_helper = owned_runtime.take();
        match std::thread::Builder::new()
            .name("dreamvm-self-stop".into())
            .spawn(move || {
                let _ = inner.shutdown_on_owner_thread(drain, true, Some(started_tx));
                #[cfg(feature = "tokio")]
                if let Some(runtime) = runtime_for_helper {
                    runtime.shutdown_background();
                }
            }) {
            Ok(_detached) => {
                // Wait only until the detached owner claims `InProgress` (setting
                // `self.stopped`) or observes another owner, never for thread joins,
                // so this ThreadHome can return and be joined by the shutdown owner.
                let _ = started_rx.recv();
                CoreShutdownOutcome::Drained
            }
            Err(_) => {
                // Helper spawn failed before `InProgress` was claimed: VM admission
                // remains open (`Running`) so an external caller can still stop cleanly.
                CoreShutdownOutcome::TimedOut
            }
        }
    }

    fn shutdown_on_owner_thread(
        &self,
        drain: Option<ShutdownDeadline>,
        wait_if_in_progress: bool,
        mut on_claimed: Option<std::sync::mpsc::SyncSender<()>>,
    ) -> CoreShutdownOutcome {
        let me = std::thread::current().id();
        {
            let mut phase = self
                .shutdown_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            loop {
                match *phase {
                    ShutdownPhase::Running => {
                        *phase = ShutdownPhase::InProgress(me);
                        self.stopped.store(true, Ordering::Release);
                        break;
                    }
                    ShutdownPhase::InProgress(owner) if owner == me || !wait_if_in_progress => {
                        if let Some(tx) = on_claimed.take() {
                            let _ = tx.send(());
                        }
                        return CoreShutdownOutcome::Drained;
                    }
                    ShutdownPhase::InProgress(_) => {
                        if let Some(tx) = on_claimed.take() {
                            let _ = tx.send(());
                        }
                        phase = self
                            .shutdown_cvar
                            .wait(phase)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    ShutdownPhase::Completed(outcome) => {
                        if let Some(tx) = on_claimed.take() {
                            let _ = tx.send(());
                        }
                        return outcome;
                    }
                }
            }
        }
        if let Some(tx) = on_claimed.take() {
            let _ = tx.send(());
        }

        struct PublishShutdownGuard<'a> {
            state: &'a Mutex<ShutdownPhase>,
            cvar: &'a Condvar,
            outcome: CoreShutdownOutcome,
            published: bool,
        }
        impl Drop for PublishShutdownGuard<'_> {
            fn drop(&mut self) {
                if !self.published {
                    *self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        ShutdownPhase::Completed(self.outcome);
                    self.cvar.notify_all();
                }
            }
        }
        let mut publish = PublishShutdownGuard {
            state: &self.shutdown_state,
            cvar: &self.shutdown_cvar,
            outcome: CoreShutdownOutcome::TimedOut,
            published: false,
        };
        self.thread_home_handoffs.close_and_settle();

        let deadline = drain.unwrap_or(ShutdownDeadline::Unbounded);

        #[cfg(feature = "grains")]
        if !self.attached {
            let grain_host: Option<Arc<crate::grain_host::GrainHost>> = self
                .boot_reports
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .find_map(|entry| {
                    entry
                        .downcast_ref::<Arc<crate::grain_host::GrainHost>>()
                        .cloned()
                });
            if let Some(host) = grain_host {
                const GRAIN_HALT_TIMEOUT: Duration = Duration::from_secs(5);
                let grain_timeout = deadline.time_left().min(GRAIN_HALT_TIMEOUT);
                host.shutdown_and_release(None, drain.is_some(), grain_timeout);
            }
        }

        // A scheduler worker that panicked is reported, like a stop hook that
        // panicked, once the stop has completed.
        let mut worker_panics: Vec<Box<dyn std::any::Any + Send>> = Vec::new();
        let drained = match &self.backend {
            #[cfg(feature = "beam-core")]
            CorePoolBackend::Beam(mtx) => {
                let mut pool_opt = mtx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(ref mut pool) = pool_opt {
                    let idle = drain.is_none_or(|until| pool.wait_until_idle(until.time_left()));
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
                    let idle = drain.is_none_or(|until| pool.wait_until_idle(until.time_left()));
                    worker_panics = pool.shutdown_and_join();
                    idle
                } else {
                    true
                }
            }
        };
        let mut outcome = if drained {
            CoreShutdownOutcome::Drained
        } else {
            CoreShutdownOutcome::TimedOut
        };
        publish.outcome = outcome;

        let stop_hooks: Vec<StopHook> = self
            .on_stop_hooks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .unwrap_or_default();
        let mut hook_panics = worker_panics;
        for hook in stop_hooks {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(hook)) {
                hook_panics.push(payload);
            }
        }
        // Only a VM that installed its subsystems clears them; an attached
        // host leaves the owning runtime's subsystems in place.
        #[cfg(feature = "beam-core")]
        if let Some(ref subs) = self.subsystems {
            subs.close_all_on_vm_stop(&self.dir);
            self.dir.set_subsystems(None);
        }
        if self.external_native_hooks.get().is_some() {
            self.dir.set_subsystems(None);
        }
        #[cfg(feature = "fiber")]
        self.wake_queue.shutdown_and_join();
        self.timers.shutdown_and_join();
        // Close all registered birth receipts and wake pending `wait()` futures,
        // including on attached hosts whose owning runtime keeps its schedulers alive.
        let birth_waiters = self
            .birth_waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .unwrap_or_default();
        for (obs_pid, weak) in birth_waiters {
            if let Some(state) = weak.upgrade() {
                state.mark_closed();
                let _ = self.dir.send_signal(
                    obs_pid,
                    dreamvm_core_actor::SignalEnvelope::Message {
                        from: obs_pid,
                        payload: DetachedTerm::immediate(RawWord::atom(dreamvm_core_word::ATOM_OK)),
                    },
                );
            }
        }
        if !self.attached {
            #[cfg(feature = "beam-core")]
            if let Some(ref subs) = self.subsystems {
                let shutdown_det =
                    DetachedTerm::immediate(RawWord::atom(self.atoms.intern("shutdown")));
                for raw in self.dir.all_live_pids() {
                    use dreamvm_core_actor::CoreSubsystemHooks as _;
                    subs.on_exit_owner_resources(raw, &shutdown_det);
                }
            }
            for raw in self.dir.all_live_pids() {
                if let Some(cpid) = CorePid::from_raw(raw) {
                    let _ = self
                        .owners
                        .fire_owner_down_with_reason(cpid, Some("shutdown"));
                }
            }
        }
        self.owners.stop_vm();
        if !self.attached {
            // The schedulers may have stopped before admitting these. Dropping
            // a queued thread home tells its running thread to finish, so it
            // must come before the joins.
            self.drop_queued_spawns();
        }
        let joins: Vec<ThreadJoinEntry> = {
            let mut guard = self
                .thread_joins
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.stopped.store(true, Ordering::Release);
            core::mem::take(&mut *guard)
        };
        let all_joined = join_threads_with_deadline(joins, me, deadline);
        if !all_joined {
            outcome = CoreShutdownOutcome::TimedOut;
            publish.outcome = outcome;
        }
        if !self.attached {
            // Release all VM-side term custody (actor signal queues, timers,
            // pending spawns, persistent terms, retired literal areas, and
            // app_env) before draining finalizers and closing the resource
            // table, so a surviving `Node` handle does not keep VM-side
            // `ColdRef`s alive across `vm.stop_blocking()`.
            for raw in self.dir.all_live_pids() {
                let _ = self.dir.begin_exit(raw);
                self.dir.release_pid(raw);
            }
            let _ = self.dir.clear_bif_timers(None);
            self.drop_queued_spawns();
            #[cfg(feature = "beam-core")]
            if let Some(ref cs) = self.code_server {
                cs.persistent_terms.erase_all();
                while cs.literals.switch_area() {}
                cs.app_env.restore_boot_snapshot(Vec::new());
            }
        }
        if !self.attached {
            #[cfg(all(feature = "beam-core", feature = "grains"))]
            crate::grain_beam::unregister_beam_vm_attachment(&self.atoms);
            self.resources.fence_all_native_callables();
            let _ = dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(
                &self.resources,
            );
        }
        #[cfg(feature = "beam-core")]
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
        if !self.attached {
            let _ = self.resources.close();
        }
        // Dropping the claim restores the default action of every signal.
        self.signal_traps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        drop(
            self.os_signals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(),
        );
        // Last: everything above can run code that uses an extension.
        if !self.attached
            && let Err(payload) = catch_unwind(AssertUnwindSafe(|| self.extensions.close()))
        {
            hook_panics.push(payload);
        }
        {
            *self
                .shutdown_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                ShutdownPhase::Completed(outcome);
            self.shutdown_cvar.notify_all();
        }
        publish.published = true;
        let mut hook_panics = hook_panics.into_iter();
        let first_hook_panic = hook_panics.next();
        for extra in hook_panics {
            let _ = catch_unwind(AssertUnwindSafe(move || drop(extra)));
        }
        if let Some(payload) = first_hook_panic {
            if !std::thread::panicking() {
                resume_unwind(payload);
            } else {
                let _ = catch_unwind(AssertUnwindSafe(move || drop(payload)));
            }
        }
        outcome
    }

    /// Has the embedded `init` shut its kernel processes down, and returns
    /// whether it finished by `deadline`.
    #[cfg(feature = "beam-core")]
    pub(crate) fn shutdown_host_init(self: &Arc<Self>, deadline: ShutdownDeadline) -> bool {
        let left = deadline.time_left();
        if left.is_zero() {
            return false;
        }
        // `receive ... after` takes at most 32 bits of milliseconds.
        let budget = u32::try_from(left.as_millis()).map_or_else(
            |_| RawWord::atom(self.atoms.intern("infinity")),
            |millis| RawWord::small(i64::from(millis)),
        );
        let args = [DetachedTerm::immediate(budget)];
        let Some(pid) = self.spawn_beam_mfa("dreamvm_host_init", "shutdown", &args) else {
            return false;
        };
        let mut runner = EvalRunner {
            inner: Arc::clone(self),
            pid,
            finished: false,
        };
        loop {
            if let Some(done) = runner.take_result() {
                return done
                    .normal_return
                    .is_some_and(|reply| reply.as_atom() == Some(dreamvm_core_word::ATOM_OK));
            }
            let left = deadline.time_left();
            if left.is_zero() || self.stopped.load(Ordering::Acquire) {
                return false;
            }
            std::thread::sleep(left.min(Duration::from_micros(250)));
        }
    }

    /// `halt(Status)` for an embedded VM: stops every process at once, as OTP's
    /// halt does, and records `status` for the owner's stop result. Runs on a
    /// host thread, never a scheduler.
    #[cfg(feature = "beam-core")]
    pub(crate) fn halt(self: &Arc<Self>, status: i32) {
        let _ = self.halt_status.compare_exchange(
            i64::MIN,
            i64::from(status),
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
        let _ = self.shutdown(None, true);
    }

    /// The status `init:stop/1` or `halt/1` stopped the VM with, if it did.
    pub(crate) fn halted(&self) -> Option<i32> {
        let status = self.halt_status.load(Ordering::Acquire);
        (status != i64::MIN).then(|| i32::try_from(status).unwrap_or(i32::MAX))
    }

    /// Delivers `signal` to `pid` as `{'$dreamvm_signal', SigName}` until `pid`
    /// exits. Repeating a trap for the same process and signal changes nothing.
    pub(crate) fn trap_signal_for(
        self: &Arc<Self>,
        pid: RawWord,
        signal: dreamvm_resources::os_signal::OsSignal,
    ) -> Result<(), dreamvm_resources::os_signal::SetError> {
        let owner = self
            .os_signals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let owner = owner
            .as_ref()
            .ok_or(dreamvm_resources::os_signal::SetError::NotOwner)?;
        let mut traps = self
            .signal_traps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A native-only VM has no exit hook, so gone processes are pruned here.
        traps.retain(|(trapped, _, _)| self.dir.is_alive(*trapped));
        if traps.iter().any(|&(p, s, _)| p == pid && s == signal) {
            return Ok(());
        }
        let node = Arc::downgrade(self);
        let trap = owner.trap(signal, move |signal, _| {
            let Some(inner) = node.upgrade() else {
                return;
            };
            let mut message = RegionOwner::with_capacity(4, 0);
            if let Some(word) = message.try_alloc_tuple2(
                RawWord::atom(inner.atoms.intern(crate::fiber_types::SIGNAL_TAG)),
                RawWord::atom(inner.atoms.intern(signal.name())),
            ) {
                let payload = DetachedTerm::from_owner(&mut message, word);
                let _ = inner.send_detached(pid, payload);
            }
        })?;
        traps.push((pid, signal, trap));
        Ok(())
    }

    /// `term` as an [`OwnedTerm`] bound to this VM's tables.
    pub(crate) fn owned_term(&self, term: &DetachedTerm) -> OwnedTerm {
        detached_term_to_slab(term).map_or_else(
            |_| OwnedTerm::from_atom(Atom::known("system_limit")),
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

    #[cfg(any(test, feature = "beam-core"))]
    fn kill_raw(&self, raw_pid: RawWord) {
        let _ = self.dir.send_signal(
            raw_pid,
            dreamvm_core_actor::SignalEnvelope::Exit {
                from: RawWord::local_pid(0, 1, 0),
                reason: DetachedTerm::immediate(RawWord::atom(self.dir.atom_kill)),
                linked: false,
                direct_kill: true,
                seq_token: None,
            },
        );
    }

    #[cfg(feature = "beam-core")]
    fn discard_eval_runner(&self, runner_pid: RawWord) {
        if let CorePoolBackend::Beam(mtx) = &self.backend
            && let Some(pool) = mtx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
        {
            pool.discard_completed_record(runner_pid);
        }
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
    state: CallFutureState,
    _marker: core::marker::PhantomData<fn() -> Resp>,
}

enum CallFutureState {
    ImmediateErr(Option<CallError>),
    InFlight {
        pending: PendingRequest,
        /// A host thread's own clock; its executor polls again at the deadline.
        ///
        /// Blocking host calls use this rather than a scheduler timer: a cancelled
        /// scheduler timer still leaves its timer-wheel bucket's allocation behind,
        /// so a completed blocking call would retain memory it never needed. A
        /// Tokio timeout is no substitute, because a caller-supplied current-thread
        /// runtime handle cannot drive timers from `Handle::block_on`.
        host_deadline: Option<Instant>,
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
            CallFutureState::InFlight {
                pending,
                host_deadline,
            } => {
                if let Poll::Ready(res) = Pin::new(pending).poll(cx) {
                    this.state = CallFutureState::Done;
                    return match res {
                        Ok(det) => Poll::Ready(
                            this.ctx
                                .inner
                                .decode_detached(&det)
                                .map_err(|e| CallError::decode(this.ctx.inner.owned_term(&det), e)),
                        ),
                        Err(dreamvm_core_actor::CallWaitErr::Down(down_reason)) => {
                            Poll::Ready(Err(CallError::ServerDown(
                                this.ctx.inner.owned_term(&down_reason),
                            )))
                        }
                        Err(dreamvm_core_actor::CallWaitErr::Timeout) => {
                            Poll::Ready(Err(CallError::Timeout))
                        }
                    };
                }
                if host_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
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
/// one-shot aliases, and same-pid `.beam` `ActivationStack` calls.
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

    /// Sends a call's reply by its alias, else by an alias another node
    /// minted, else to the caller's local pid word, else by its decoded pid.
    /// A caller this VM cannot reach gets no reply.
    pub(crate) fn send_reply_raw(
        &self,
        tag_ref_id: Option<u64>,
        client_raw: RawWord,
        client_pid: &ErlPid,
        det: DetachedTerm,
    ) {
        if let Some(ref_id) = tag_ref_id
            && (ref_id & dreamvm_core_actor::ALIAS_REF_FLAG) != 0
        {
            self.handle.alias_send(ref_id, det);
        } else if tag_ref_id.is_none() && self.inner.send_external_alias_reply(self.raw_pid(), &det)
        {
            // An external `[alias | Ref]` tag wins over a local caller pid.
        } else if client_raw.as_pid().is_some() {
            self.handle
                .send(dreamvm_core_actor::SentTo::Process(client_raw), det);
        } else if let Ok(route) = self.inner.send_route(&ProcessDest::pid(client_pid.clone())) {
            let _ = self.inner.deliver(
                self.raw_pid(),
                route,
                || Ok(det),
                |to, message| {
                    self.handle.send(to, message);
                    Ok(())
                },
            );
        }
    }

    pub(crate) fn flush_turn_sends(&self, sends: &mut crate::raw_gen_server::TurnSends) {
        for (to, det) in sends.drain() {
            match to {
                dreamvm_core_actor::SentTo::Alias(alias) => self.handle.alias_send(alias, det),
                other => self.handle.send(other, det),
            }
        }
    }

    pub(crate) async fn raise_exit_detached(&self, reason: DetachedTerm) -> RawWord {
        if let Some(atom_id) = reason.as_atom()
            && atom_id == dreamvm_core_word::ATOM_NORMAL
        {
            return RawWord::atom(dreamvm_core_word::ATOM_NORMAL);
        }
        let _ = self
            .handle
            .apply_beam("__dreamvm_host", "raise_exit", vec![reason])
            .await;
        RawWord::atom(dreamvm_core_word::ATOM_NORMAL)
    }

    pub(crate) fn build_serialized_service_future_home<F, Fut>(
        inner: Arc<CoreNodeInner>,
        raw_pid: RawWord,
        dir: Arc<PidSlotDirectory>,
        origin_slot: u16,
        owner: CoreResourceOwner,
        owner_down: crate::sdk::SharedOwnerDownGuard,
        factory: F,
    ) -> Box<AsyncFutureHome>
    where
        F: FnOnce(CoreAsyncCtx) -> Fut + Send + 'static,
        Fut: Future<Output = RawWord> + Send + 'static,
    {
        let home = AsyncFutureHome::new(raw_pid, dir, move |handle| {
            let _init_acct = dreamvm_alloc::enter_origin_slot(origin_slot);
            let poll_owner = owner.clone();
            #[cfg(feature = "tokio")]
            let tokio = inner.tokio.clone();
            let ctx = CoreAsyncCtx {
                handle,
                inner,
                owner,
            };
            EnterTokio {
                #[cfg(feature = "tokio")]
                handle: tokio,
                origin_slot,
                owner: Some(poll_owner),
                future: Box::pin(async move {
                    let _keep = owner_down;
                    factory(ctx).await
                }),
            }
        });
        Box::new(home)
    }

    pub(crate) fn build_callback_future_home<F, Fut>(
        inner: Arc<CoreNodeInner>,
        raw_pid: RawWord,
        dir: Arc<PidSlotDirectory>,
        outcome_slot: Arc<Mutex<Option<dreamvm_core_actor::AsyncFunOutcome>>>,
        factory: F,
    ) -> Box<AsyncFutureHome>
    where
        F: FnOnce(CoreAsyncCtx) -> Fut + Send + 'static,
        Fut: Future<Output = dreamvm_core_actor::AsyncFunOutcome> + Send + 'static,
    {
        let origin_slot = dir
            .slot_for_pid(raw_pid)
            .map_or(0, |s| s.native_origin_slot());
        let home = AsyncFutureHome::new(raw_pid, dir, move |handle| {
            let _init_acct = dreamvm_alloc::enter_origin_slot(origin_slot);
            let cpid = CorePid::from_raw(handle.pid()).unwrap_or_else(|| CorePid::new(0, 1));
            let owner = inner.owners.owner_for(cpid);
            let poll_owner = owner.clone();
            #[cfg(feature = "tokio")]
            let tokio = inner.tokio.clone();
            let ctx = CoreAsyncCtx {
                handle,
                inner,
                owner,
            };
            EnterTokio {
                #[cfg(feature = "tokio")]
                handle: tokio,
                origin_slot,
                owner: Some(poll_owner),
                future: Box::pin(async move {
                    let res = factory(ctx).await;
                    *outcome_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(res);
                    RawWord::atom(dreamvm_core_word::ATOM_OK)
                }),
            }
        });
        Box::new(home)
    }

    /// Returns this actor's immediate `RawWord` PID.
    #[inline]
    #[must_use]
    pub fn raw_pid(&self) -> RawWord {
        self.handle.pid()
    }

    /// Returns this actor's canonical `erly_symbols::Pid`.
    #[must_use]
    pub fn pid(&self) -> ErlPid {
        self.inner.raw_to_erly_pid(self.handle.pid())
    }

    /// Borrows this actor's `CoreResourceOwner` capability.
    #[inline(always)]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        &self.owner
    }

    /// `put(Key, Value)` with the atom `key` in this process's dictionary, the
    /// one BEAM code applied on this pid reads; returns the previous value.
    pub async fn pdict_put<V, Prev>(&self, key: &str, val: &V) -> Result<Option<Prev>, CallError>
    where
        V: NifBeamEncode,
        Prev: for<'turn> NifBeamDecode<'turn>,
    {
        let value = self.inner.encode_detached(val).map_err(CallError::Encode)?;
        let key = RawWord::atom(self.inner.atoms.intern(key));
        match self.handle.pdict(key, Some(value)).await {
            Some(old) => self
                .inner
                .decode_detached(&old)
                .map(Some)
                .map_err(|e| CallError::decode(self.inner.owned_term(&old), e)),
            None => Ok(None),
        }
    }

    /// `get(Key)` for the atom `key` in this process's dictionary.
    pub async fn pdict_get<V>(&self, key: &str) -> Result<Option<V>, CoreDecodeError>
    where
        V: for<'turn> NifBeamDecode<'turn>,
    {
        // A key never interned was never put.
        let Some(atom) = lookup_atom_existing(&self.inner.atoms, key) else {
            return Ok(None);
        };
        let Some(det) = self.handle.pdict(RawWord::atom(atom), None).await else {
            return Ok(None);
        };
        self.inner.decode_detached(&det).map(Some)
    }

    /// Registers `name` for this actor in `PidSlotDirectory`.
    pub fn register(&self, name: &str) -> Result<(), CoreRegisterError> {
        if name == "undefined" {
            return Err(CoreRegisterError::InvalidName);
        }
        self.inner.register_name_for(name, self.handle.pid())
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
        target: impl Into<ProcessDest>,
        msg: &M,
    ) -> Result<(), SendError> {
        let route = self.inner.send_route(&target.into())?;
        self.inner.deliver(
            self.raw_pid(),
            route,
            || self.inner.encode_detached(msg).map_err(SendError::Encode),
            |to, payload| {
                self.handle.send(to, payload);
                Ok(())
            },
        )
    }

    /// Sends `reply` to the caller `to` came from, in order with this actor's
    /// other sends.
    pub fn reply<R: NifBeamEncode>(
        &self,
        to: &crate::fiber_types::ReplyTo,
        reply: &R,
    ) -> Result<(), SendError> {
        let mut temp = RegionOwner::with_capacity(32, 8);
        let reply = self
            .inner
            .encode_on(reply, &mut temp)
            .map_err(SendError::Encode)?;
        let message = CoreNodeInner::reply_message(&mut temp, to, reply);
        match self.inner.reply_route(to) {
            None => Ok(()),
            Some(ReplyRoute::Alias(alias)) => {
                self.handle.alias_send(alias, message);
                Ok(())
            }
            Some(ReplyRoute::ExternalAlias) => {
                self.inner
                    .send_external_alias_reply(self.raw_pid(), &message);
                Ok(())
            }
            Some(ReplyRoute::Process(route)) => self.inner.deliver(
                self.raw_pid(),
                route,
                || Ok(message),
                |to, message| {
                    self.handle.send(to, message);
                    Ok(())
                },
            ),
        }
    }

    /// Awaits the next raw `DetachedTerm` from this actor's mailbox.
    pub async fn recv_raw(&self) -> DetachedTerm {
        self.handle.recv().await
    }

    /// Awaits only OTP `{system, From, Req}` or `{'EXIT', Parent, Reason}` messages while
    /// `sys:suspend` is active, leaving all other mailbox messages untouched in FIFO order.
    pub(crate) async fn recv_sys_or_parent_exit(
        &self,
        parent: Option<RawWord>,
        atom_system: u32,
        atom_exit: u32,
    ) -> DetachedTerm {
        self.handle
            .recv_sys_or_parent_exit(parent, atom_system, atom_exit)
            .await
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
        self.inner.decode_detached(&det)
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
        self.inner
            .decode_detached(&det)
            .map_err(CoreRecvTimeoutError::Decode)
    }

    /// Awaits the next message up to `timeout` backed by `LocalTimerWheel`.
    pub async fn recv_raw_timeout(&self, timeout: Duration) -> Option<DetachedTerm> {
        let ms = duration_to_ms_ceil(timeout);
        let mut recv_fut = core::pin::pin!(self.handle.recv());
        let mut sleep_fut = core::pin::pin!(self.handle.sleep_ms(ms));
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
        target: impl Into<ProcessDest>,
        req: &Req,
        timeout: Duration,
    ) -> CoreCallFuture<'a, Resp>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let deadline = self.inner.call_deadline(timeout);
        self.start_call(&target.into(), req, deadline)
    }

    /// [`Self::call`] bounded by a host thread's `deadline` instead of a
    /// scheduler timer, for a body its host thread polls until then.
    fn call_until<'a, Req, Resp>(
        &'a self,
        target: &ProcessDest,
        req: &Req,
        deadline: Instant,
    ) -> CoreCallFuture<'a, Resp>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        self.start_call(target, req, CallDeadline::HostWatched(deadline))
    }

    fn start_call<'a, Req, Resp>(
        &'a self,
        target: &ProcessDest,
        req: &Req,
        deadline: CallDeadline,
    ) -> CoreCallFuture<'a, Resp>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let state = match self.send_call(target, req, deadline) {
            Ok(pending) => CallFutureState::InFlight {
                pending,
                host_deadline: match deadline {
                    CallDeadline::HostWatched(at) => Some(at),
                    _ => None,
                },
            },
            Err(err) => CallFutureState::ImmediateErr(Some(err)),
        };
        CoreCallFuture {
            ctx: self,
            state,
            _marker: core::marker::PhantomData,
        }
    }

    /// Resolves and encodes a call, and hands it to the scheduler unless
    /// `deadline` has passed by then.
    fn send_call<Req: NifBeamEncode>(
        &self,
        target: &ProcessDest,
        req: &Req,
        deadline: CallDeadline,
    ) -> Result<PendingRequest, CallError> {
        let check_deadline = || {
            if deadline.is_expired(Instant::now()) {
                return Err(CallError::Timeout);
            }
            Ok(())
        };
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CallError::VmStopped);
        }
        check_deadline()?;
        self.inner
            .check_dest_owner(target)
            .map_err(CallError::Destination)?;
        let target = self
            .inner
            .resolve_dest(target)
            .ok_or_else(CallError::noproc)?;
        if target == self.handle.pid() {
            return Err(CallError::CallingSelf);
        }
        let request = self.inner.encode_detached(req).map_err(CallError::Encode)?;
        check_deadline()?;
        Ok(self
            .handle
            .call_gen_server_timeout(target, request, deadline))
    }

    /// Calls `target` with an encoded request until `deadline`, when `expiry`
    /// resolves.
    async fn call_detached_until(
        &self,
        target: RawWord,
        request: DetachedTerm,
        deadline: Instant,
        expiry: impl Future<Output = ()>,
    ) -> Result<DetachedTerm, CallError> {
        if target == self.handle.pid() {
            return Err(CallError::CallingSelf);
        }
        if Instant::now() >= deadline {
            return Err(CallError::Timeout);
        }
        let deadline = CallDeadline::HostWatched(deadline);
        let mut pending = self
            .handle
            .call_gen_server_timeout(target, request, deadline);
        let mut expiry = core::pin::pin!(expiry);
        core::future::poll_fn(|cx| match Pin::new(&mut pending).poll(cx) {
            Poll::Ready(Ok(reply)) => Poll::Ready(Ok(reply)),
            Poll::Ready(Err(dreamvm_core_actor::CallWaitErr::Down(reason))) => {
                Poll::Ready(Err(CallError::ServerDown(self.inner.owned_term(&reason))))
            }
            Poll::Ready(Err(dreamvm_core_actor::CallWaitErr::Timeout)) => {
                Poll::Ready(Err(CallError::Timeout))
            }
            Poll::Pending => expiry.as_mut().poll(cx).map(|()| Err(CallError::Timeout)),
        })
        .await
    }

    /// Invokes a `.beam` `M:F(Args)` on the **exact same `Pid`** via `ParkedNativeActivation`!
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
        #[cfg(not(feature = "beam-core"))]
        if module != "__dreamvm_host" {
            let _ = (function, args);
            return Err(EvalError::Unavailable);
        }
        #[cfg(feature = "beam-core")]
        if module != "__dreamvm_host" && matches!(self.inner.backend, CorePoolBackend::Native(_)) {
            let _ = (function, args);
            return Err(EvalError::Unavailable);
        }
        let mut det_args = Vec::with_capacity(args.len());
        for a in args {
            det_args.push(self.inner.encode_detached(a).map_err(EvalError::Encode)?);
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
        #[cfg(not(feature = "beam-core"))]
        if module != "__dreamvm_host" {
            let _ = (function, args);
            return Err(EvalError::Unavailable);
        }
        #[cfg(feature = "beam-core")]
        if module != "__dreamvm_host" && matches!(self.inner.backend, CorePoolBackend::Native(_)) {
            let _ = (function, args);
            return Err(EvalError::Unavailable);
        }
        let mut det_args = Vec::with_capacity(args.len());
        for a in args {
            det_args.push(self.inner.encode_detached(a).map_err(EvalError::Encode)?);
        }
        match self
            .handle
            .apply_beam_caught(module, function, det_args)
            .await
        {
            Ok(det) => self.inner.decode_reply(&det),
            Err(caught) => Err(self.inner.raised_with_stacktrace(
                caught.class.as_atom(),
                &caught.reason,
                Some(&caught.stacktrace),
            )),
        }
    }
    /// Invokes a `.beam` `M:F(Args)` with a pre-packed [`dreamvm_nif::imports::ImportArgPack`]
    /// on the **exact same `Pid`**, catching BEAM exceptions!
    pub async fn apply_packed_caught<Resp>(
        &self,
        module: &str,
        function: &str,
        args: &dreamvm_nif::imports::ImportArgPack,
    ) -> Result<Resp, EvalError>
    where
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        #[cfg(not(feature = "beam-core"))]
        if module != "__dreamvm_host" {
            let _ = (function, args);
            return Err(EvalError::Unavailable);
        }
        #[cfg(feature = "beam-core")]
        if module != "__dreamvm_host" && matches!(self.inner.backend, CorePoolBackend::Native(_)) {
            let _ = (function, args);
            return Err(EvalError::Unavailable);
        }
        let det_args =
            import_pack_to_detached_terms(args).map_err(|err| EvalError::Encode(err.into()))?;
        match self
            .handle
            .apply_beam_caught(module, function, det_args)
            .await
        {
            Ok(det) => self.inner.decode_reply(&det),
            Err(caught) => Err(self.inner.raised_with_stacktrace(
                caught.class.as_atom(),
                &caught.reason,
                Some(&caught.stacktrace),
            )),
        }
    }

    /// Invokes `M:F(Args)` on **this exact `Pid`** using a heterogeneous
    /// [`dreamvm_nif::BeamCohortEncode`] tuple (`()`, `(a0,)`, ..., up to 16-tuples), checking
    /// `Args::ARITY == target.arity` **before** encoding a single word and encoding borrowed
    /// inputs synchronously before awaiting.
    pub fn apply_typed_caught<Resp, Args>(
        &self,
        target: impl core::borrow::Borrow<erly_symbols::Mfa>,
        cohort: Args,
    ) -> impl Future<Output = Result<Resp, EvalError>> + Send + '_
    where
        Args: dreamvm_nif::BeamCohortEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let mfa = target.borrow();
        let module = mfa.module.as_str().to_owned();
        let function = mfa.function.as_str().to_owned();
        let expected = mfa.arity;
        let prep: Result<Vec<DetachedTerm>, EvalError> = if Args::ARITY != expected as usize {
            Err(EvalError::ArityMismatch {
                module: module.clone(),
                function: function.clone(),
                expected,
                got: Args::ARITY as u32,
            })
        } else {
            #[cfg(not(feature = "beam-core"))]
            let avail = module == "__dreamvm_host";
            #[cfg(feature = "beam-core")]
            let avail = module == "__dreamvm_host"
                || !matches!(self.inner.backend, CorePoolBackend::Native(_));
            if !avail {
                Err(EvalError::Unavailable)
            } else {
                self.inner
                    .encode_cohort_detached(&cohort)
                    .map_err(EvalError::Encode)
            }
        };
        drop(cohort);
        async move {
            let det_args = prep?;
            match self
                .handle
                .apply_beam_caught(&module, &function, det_args)
                .await
            {
                Ok(det) => self.inner.decode_reply_detailed(&det),
                Err(caught) => Err(self.inner.raised_with_stacktrace(
                    caught.class.as_atom(),
                    &caught.reason,
                    Some(&caught.stacktrace),
                )),
            }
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
}

impl CoreThreadCtx<'_> {
    /// Returns this actor's immediate `RawWord` PID.
    #[inline(always)]
    #[must_use]
    pub fn raw_pid(&self) -> RawWord {
        self.raw_ctx.pid()
    }

    /// Returns this actor's canonical `erly_symbols::Pid`.
    #[must_use]
    pub fn pid(&self) -> ErlPid {
        self.inner.raw_to_erly_pid(self.raw_ctx.pid())
    }

    /// Borrows this actor's `CoreResourceOwner` capability.
    #[inline(always)]
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        &self.owner
    }

    /// `put(Key, Value)` with the atom `key` in this process's dictionary, the
    /// one BEAM code applied on this pid reads; returns the previous value.
    pub fn pdict_put<V, Prev>(&mut self, key: &str, val: &V) -> Result<Option<Prev>, CallError>
    where
        V: NifBeamEncode,
        Prev: for<'turn> NifBeamDecode<'turn>,
    {
        let _ = Atom::from_utf8(key.as_bytes()).map_err(|_| {
            CallError::Encode(dreamvm_nif::core_codec::CoreEncodeError::AtomTooLong)
        })?;
        let val_det = self.inner.encode_detached(val).map_err(CallError::Encode)?;
        let key_w = RawWord::atom(self.inner.atoms.intern(key));
        let prev_opt = self
            .raw_ctx
            .pdict(key_w, Some(val_det))
            .ok_or_else(|| self.inner.closed_call_error())?;
        match prev_opt {
            Some(old) => self
                .inner
                .decode_detached(&old)
                .map(Some)
                .map_err(|e| CallError::decode(self.inner.owned_term(&old), e)),
            None => Ok(None),
        }
    }

    /// `get(Key)` for the atom `key` in this process's dictionary.
    pub fn pdict_get<V>(&mut self, key: &str) -> Result<Option<V>, CoreDecodeError>
    where
        V: for<'turn> NifBeamDecode<'turn>,
    {
        let Some(atom_id) = lookup_atom_existing(&self.inner.atoms, key) else {
            return Ok(None);
        };
        let Some(Some(det)) = self.raw_ctx.pdict(RawWord::atom(atom_id), None) else {
            return Ok(None);
        };
        self.inner.decode_detached(&det).map(Some)
    }

    /// Registers `name` for this OS-thread actor.
    pub fn register(&self, name: &str) -> Result<(), CoreRegisterError> {
        if name == "undefined" {
            return Err(CoreRegisterError::InvalidName);
        }
        self.inner.register_name_for(name, self.raw_ctx.pid())
    }

    #[cfg(test)]
    fn retired_call_monitor_count(&self) -> usize {
        self.raw_ctx.retired_monitor_count()
    }

    /// Explicitly named blocking round-trip probe returning unread mailbox message count.
    pub fn probe(&mut self) -> usize {
        self.raw_ctx.probe_mailbox_len()
    }

    /// Sends a `BeamEncode` message to `target`.
    pub fn send<M: NifBeamEncode>(
        &mut self,
        target: impl Into<ProcessDest>,
        msg: &M,
    ) -> Result<(), SendError> {
        let route = self.inner.send_route(&target.into())?;
        let raw_ctx = &*self.raw_ctx;
        self.inner.deliver(
            raw_ctx.pid(),
            route,
            || self.inner.encode_detached(msg).map_err(SendError::Encode),
            |to, payload| {
                raw_ctx.send(to, payload);
                Ok(())
            },
        )
    }

    /// Sends `reply` to the caller `to` came from, in order with this actor's
    /// other sends.
    pub fn reply<R: NifBeamEncode>(
        &mut self,
        to: &crate::fiber_types::ReplyTo,
        reply: &R,
    ) -> Result<(), SendError> {
        let mut temp = RegionOwner::with_capacity(32, 8);
        let reply = self
            .inner
            .encode_on(reply, &mut temp)
            .map_err(SendError::Encode)?;
        let message = CoreNodeInner::reply_message(&mut temp, to, reply);
        let raw_ctx = &*self.raw_ctx;
        match self.inner.reply_route(to) {
            None => Ok(()),
            Some(ReplyRoute::Alias(alias)) => {
                raw_ctx.alias_send(alias, message);
                Ok(())
            }
            Some(ReplyRoute::ExternalAlias) => {
                self.inner
                    .send_external_alias_reply(raw_ctx.pid(), &message);
                Ok(())
            }
            Some(ReplyRoute::Process(route)) => self.inner.deliver(
                raw_ctx.pid(),
                route,
                || Ok(message),
                |to, message| {
                    raw_ctx.send(to, message);
                    Ok(())
                },
            ),
        }
    }

    /// Synchronously pops at most one ready `DetachedTerm` from `Actor::mailbox` without blocking.
    pub fn try_recv_raw(&mut self) -> Option<DetachedTerm> {
        self.raw_ctx.try_recv()
    }

    /// Blocks up to `timeout` waiting for a raw `DetachedTerm` via explicit `RecvDemand`.
    pub fn recv_raw(&mut self, timeout: Duration) -> Option<DetachedTerm> {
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
        self.inner
            .decode_detached(&det)
            .map_err(CoreRecvTimeoutError::Decode)
    }

    /// Queues a link, monitor, or exit signal in order with this actor's sends.
    pub(crate) fn effect(&self, effect: ProcessEffect) {
        self.raw_ctx.effect(effect);
    }

    pub(crate) const fn node_inner(&self) -> &Arc<CoreNodeInner> {
        &self.inner
    }

    /// Synchronous OTP `$gen_call` from this OS-thread actor via shard-owned `CallWaitEntry`,
    /// leaving unrelated mailbox messages untouched in `Actor::mailbox`.
    pub fn call<Req, Resp>(
        &mut self,
        target: impl Into<ProcessDest>,
        req: &Req,
        timeout: Duration,
    ) -> Result<Resp, CallError>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CallError::VmStopped);
        }
        let deadline = self.inner.call_deadline(timeout);
        if deadline.is_expired(Instant::now()) {
            return Err(CallError::Timeout);
        }
        let dst = target.into();
        self.inner
            .check_dest_owner(&dst)
            .map_err(CallError::Destination)?;
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return Err(CallError::noproc());
        };
        if target_raw == self.raw_ctx.pid() {
            return Err(CallError::CallingSelf);
        }
        let req_det = self.inner.encode_detached(req).map_err(CallError::Encode)?;
        if deadline.is_expired(Instant::now()) {
            return Err(CallError::Timeout);
        }
        match self.raw_ctx.call_gen_server(target_raw, req_det, deadline) {
            Some(dreamvm_core_actor::CallWaitOutcome::Reply(reply_det)) => self
                .inner
                .decode_detached(&reply_det)
                .map_err(|e| CallError::decode(self.inner.owned_term(&reply_det), e)),
            Some(dreamvm_core_actor::CallWaitOutcome::Down(reason_det)) => {
                Err(CallError::ServerDown(self.inner.owned_term(&reason_det)))
            }
            Some(dreamvm_core_actor::CallWaitOutcome::Timeout) => Err(CallError::Timeout),
            None => Err(self.inner.closed_call_error()),
        }
    }

    /// Runs `M:F(Args)` as this process, resolved as `erlang:apply/3` does,
    /// blocking this thread until it returns. An uncaught exception ends the
    /// process, as it would end an Erlang process.
    pub fn apply<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<Resp, EvalError>
    where
        A: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        self.apply_on_self(module, function, args, false)
    }

    /// [`Self::apply`], returning an uncaught exception as
    /// [`EvalError::Raised`] instead of ending the process.
    pub fn apply_caught<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<Resp, EvalError>
    where
        A: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        self.apply_on_self(module, function, args, true)
    }

    fn apply_on_self<A, Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &[A],
        catch_exceptions: bool,
    ) -> Result<Resp, EvalError>
    where
        A: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        #[cfg(not(feature = "beam-core"))]
        let available = false;
        #[cfg(feature = "beam-core")]
        let available = !matches!(self.inner.backend, CorePoolBackend::Native(_));
        if !available {
            return Err(EvalError::Unavailable);
        }
        let mut det_args = Vec::with_capacity(args.len());
        for arg in args {
            det_args.push(self.inner.encode_detached(arg).map_err(EvalError::Encode)?);
        }
        let outcome = self
            .raw_ctx
            .apply_beam(
                module.to_owned(),
                function.to_owned(),
                det_args,
                catch_exceptions,
            )
            .ok_or_else(|| self.inner.closed_eval_error())?;
        match outcome {
            Ok(det) => self.inner.decode_reply(&det),
            Err(caught) => Err(self.inner.raised_with_stacktrace(
                caught.class.as_atom(),
                &caught.reason,
                Some(&caught.stacktrace),
            )),
        }
    }

    /// Invokes a `.beam` `M:F(Args)` with a pre-packed [`dreamvm_nif::imports::ImportArgPack`]
    /// on this OS thread's **own** `Pid`, catching BEAM exceptions.
    pub fn apply_packed_caught<Resp>(
        &mut self,
        module: &str,
        function: &str,
        args: &dreamvm_nif::imports::ImportArgPack,
    ) -> Result<Resp, EvalError>
    where
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        #[cfg(not(feature = "beam-core"))]
        let available = false;
        #[cfg(feature = "beam-core")]
        let available = !matches!(self.inner.backend, CorePoolBackend::Native(_));
        if !available {
            let _ = (module, function, args);
            return Err(EvalError::Unavailable);
        }
        let det_args =
            import_pack_to_detached_terms(args).map_err(|err| EvalError::Encode(err.into()))?;
        let outcome = self
            .raw_ctx
            .apply_beam(module.to_owned(), function.to_owned(), det_args, true)
            .ok_or_else(|| self.inner.closed_eval_error())?;
        match outcome {
            Ok(det) => self.inner.decode_reply(&det),
            Err(caught) => Err(self.inner.raised_with_stacktrace(
                caught.class.as_atom(),
                &caught.reason,
                Some(&caught.stacktrace),
            )),
        }
    }

    /// Invokes `M:F(Args)` on this OS thread's **own** `Pid` using a heterogeneous
    /// [`dreamvm_nif::BeamCohortEncode`] tuple (`()`, `(a0,)`, ..., up to 16-tuples), checking
    /// `Args::ARITY == target.arity` **before** encoding a single word.
    pub fn apply_typed_caught<Resp, Args>(
        &mut self,
        target: impl core::borrow::Borrow<erly_symbols::Mfa>,
        cohort: Args,
    ) -> Result<Resp, EvalError>
    where
        Args: dreamvm_nif::BeamCohortEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let mfa = target.borrow();
        if Args::ARITY != mfa.arity as usize {
            return Err(EvalError::ArityMismatch {
                module: mfa.module.as_str().to_owned(),
                function: mfa.function.as_str().to_owned(),
                expected: mfa.arity,
                got: Args::ARITY as u32,
            });
        }
        #[cfg(not(feature = "beam-core"))]
        let available = false;
        #[cfg(feature = "beam-core")]
        let available = !matches!(self.inner.backend, CorePoolBackend::Native(_));
        if !available {
            return Err(EvalError::Unavailable);
        }
        let det_args = self
            .inner
            .encode_cohort_detached(&cohort)
            .map_err(EvalError::Encode)?;
        drop(cohort);
        let outcome = self
            .raw_ctx
            .apply_beam(
                mfa.module.as_str().to_owned(),
                mfa.function.as_str().to_owned(),
                det_args,
                true,
            )
            .ok_or_else(|| self.inner.closed_eval_error())?;
        match outcome {
            Ok(det) => self.inner.decode_reply_detailed(&det),
            Err(caught) => Err(self.inner.raised_with_stacktrace(
                caught.class.as_atom(),
                &caught.reason,
                Some(&caught.stacktrace),
            )),
        }
    }
}

/// Traps OS signals for fibers through their VM.
#[cfg(feature = "fiber")]
struct FiberSignals(Arc<CoreNodeInner>);

#[cfg(feature = "fiber")]
impl dreamvm_fiber::FiberSignalTrapper for FiberSignals {
    fn trap_signal(
        &self,
        pid: RawWord,
        signal: dreamvm_resources::os_signal::OsSignal,
    ) -> Result<(), dreamvm_resources::os_signal::SetError> {
        self.0.trap_signal_for(pid, signal)
    }
}

/// OS signals trapped by processes: each trap lives until its process exits.
pub(crate) type ProcessSignalTraps = Arc<
    Mutex<
        Vec<(
            RawWord,
            dreamvm_resources::os_signal::OsSignal,
            dreamvm_resources::os_signal::SignalTrap,
        )>,
    >,
>;

/// Sends `{notify, Signal}` to `erl_signal_server`, as OTP's
/// `signal_notify_requested` does; nothing happens when no process has that
/// name. Runs on the signal dispatcher thread and never waits.
#[cfg(feature = "beam-core")]
fn notify_erl_signal_server(
    dir: &PidSlotDirectory,
    atoms: &AtomTable,
    signal: dreamvm_resources::os_signal::OsSignal,
) {
    let Some(server) = dir.whereis_name(atoms.intern("erl_signal_server")) else {
        return;
    };
    let mut owner = RegionOwner::with_capacity(4, 0);
    let Some(message) = owner.try_alloc_tuple2(
        RawWord::atom(atoms.intern("notify")),
        RawWord::atom(atoms.intern(signal.name())),
    ) else {
        return;
    };
    let payload = DetachedTerm::from_owner(&mut owner, message);
    let _ = dir.send_signal(
        server,
        dreamvm_core_actor::SignalEnvelope::Message {
            from: RawWord::nil(),
            payload,
        },
    );
}

/// Polls `future` inside the VM's Tokio runtime when `feature = "tokio"` is active,
/// so Tokio timers, I/O, and `spawn` work in an async process body. Their wakeups
/// reschedule the actor through the waker it polls with; BEAM actors never pay for this.
struct EnterTokio<F> {
    #[cfg(feature = "tokio")]
    handle: tokio::runtime::Handle,
    origin_slot: u16,
    owner: Option<CoreResourceOwner>,
    future: Pin<Box<F>>,
}

impl<F: Future> Future for EnterTokio<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        let this = self.get_mut();
        #[cfg(feature = "tokio")]
        let _entered = this.handle.enter();
        let _acct = dreamvm_alloc::enter_origin_slot(this.origin_slot);
        match &this.owner {
            Some(owner) => {
                dreamvm_resources::core_resource::with_core_resource_owner(owner.clone(), || {
                    this.future.as_mut().poll(cx)
                })
            }
            None => this.future.as_mut().poll(cx),
        }
    }
}

const PROCESS_EXITED: &str = "the calling process has exited";

/// Has `owners` ask `dir` whether a process is alive, so a process that has
/// exited gets no new resource owner.
pub(crate) fn wire_pid_liveness(owners: &CoreResourceOwnerRegistry, dir: &Arc<PidSlotDirectory>) {
    let dir = Arc::downgrade(dir);
    owners.set_pid_liveness_hook(Some(Arc::new(move |pid| {
        dir.upgrade().is_some_and(|dir| dir.is_alive(pid))
    })));
}

fn match_down_msg(
    heap: &mut RegionOwner,
    msg_det: &DetachedTerm,
    expected_mon_ref: u64,
) -> Option<DetachedTerm> {
    let msg_w = msg_det.materialize_into(heap);
    if msg_w.tag() != TAG_TUPLE {
        return None;
    }
    let reason_w = heap
        .with_turn_read(msg_w, |read, _| {
            let s = read.space_slice(msg_w.0);
            let idx = msg_w.ptr_index();
            let hdr = s.get(idx)?.0;
            if (hdr & HDR_SUBTAG_MASK) != HDR_TUPLE
                || RawWord::header_payload(hdr) != 5
                || s.get(idx + 1)?.as_atom() != Some(ATOM_DOWN)
            {
                return None;
            }
            let ref_w = *s.get(idx + 2)?;
            if ref_w.tag() != TAG_BOXED {
                return None;
            }
            let rs = read.space_slice(ref_w.0);
            let ri = ref_w.ptr_index();
            if dreamvm_core_word::decode_vm_local_ref_id(rs.get(ri)?.0, rs.get(ri + 1)?.0)
                == Some(expected_mon_ref)
            {
                Some(*s.get(idx + 5)?)
            } else {
                None
            }
        })
        .flatten()?;
    Some(DetachedTerm::from_owner(heap, reason_w))
}

// ============================================================================
// Home 3: `CoreFiberCtx` & `CoreFiberCoroutine` (`FiberHome` + GC Roots)
// ============================================================================

pub use dreamvm_core_actor::{BoundaryOutcome as CoreBoundaryOutcome, FiberStep as CoreFiberStep};

/// Turn context lent to scheduler-pinned [`CoreFiberCoroutine`] actors.
pub struct CoreFiberCtx<'ctx, 'heap> {
    raw_ctx: &'ctx mut FiberCtx<'heap>,
    inner: &'ctx CoreNodeInner,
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

    /// Takes the next unread mailbox `RawWord` on explicit demand, if any.
    #[inline(always)]
    pub fn take_raw_message(&mut self) -> Option<RawWord> {
        self.raw_ctx.try_pop_message()
    }

    /// Takes and decodes the next unread mailbox message on explicit demand, if present.
    pub fn take_message<M>(&mut self) -> Option<Result<M, CoreDecodeError>>
    where
        M: for<'turn> NifBeamDecode<'turn>,
    {
        let raw = self.raw_ctx.try_pop_message()?;
        Some(self.inner.decode_on(self.raw_ctx.heap, raw))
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
        self.inner.encode_on(val, self.raw_ctx.heap)
    }

    /// Decodes a `BeamDecode` value from a `RawWord` on this fiber's `RegionOwner` heap.
    pub fn decode_on_heap<T>(&self, word: RawWord) -> Result<T, CoreDecodeError>
    where
        T: for<'turn> NifBeamDecode<'turn>,
    {
        self.inner.decode_on(self.raw_ctx.heap, word)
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
/// fiber across schedulers returns
/// [`MigrationError::PinnedFiberSystemLimit`](dreamvm_core_actor::MigrationError::PinnedFiberSystemLimit).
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
    inner: Arc<CoreNodeInner>,
    finished: Option<RawWord>,
}

impl<C: CoreFiberCoroutine> FiberCoroutine for CoreFiberAdapter<C> {
    fn resume(&mut self, raw_ctx: &mut FiberCtx<'_>) -> FiberStep {
        if let Some(done_val) = self.finished {
            return FiberStep::Done(done_val);
        }
        if self.cached_owner.is_none() {
            let cpid = CorePid::from_raw(raw_ctx.self_pid).unwrap_or_else(|| CorePid::new(0, 1));
            let owner = self.inner.owners.owner_for(cpid);
            let guard = OwnerDownOnDrop {
                owners: Arc::clone(&self.inner.owners),
                pid: cpid,
                _account: dreamvm_alloc::NativeAccount::none(),
            };
            self.cached_owner = Some((owner, guard));
        }
        let (owner_ref, _) = self.cached_owner.as_ref().expect("cached_owner populated");
        let mut ctx = CoreFiberCtx {
            raw_ctx,
            inner: &self.inner,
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

/// The BEAM process of an isolated evaluation. Dropped before its result is
/// taken, it is killed and the result discarded, without waiting for it to exit.
#[cfg(feature = "beam-core")]
struct EvalRunner {
    inner: Arc<CoreNodeInner>,
    pid: RawWord,
    finished: bool,
}

#[cfg(feature = "beam-core")]
impl EvalRunner {
    fn take_result(&mut self) -> Option<dreamvm_core_exec::CompletedActorRecord> {
        let done = self.inner.take_completed_record(self.pid);
        self.finished = done.is_some();
        done
    }
}

#[cfg(feature = "beam-core")]
impl Drop for EvalRunner {
    fn drop(&mut self) {
        if !self.finished {
            self.inner.kill_raw(self.pid);
            self.inner.discard_eval_runner(self.pid);
        }
    }
}

#[cfg(feature = "fiber")]
enum StackfulWaitState {
    Initial,
    Ready(FiberResume),
    WaitingRecv {
        deadline: Option<Instant>,
    },
    Sleeping,
    WaitingCallOutcome,
    WaitingApplyBeam {
        module: String,
        function: String,
        arity: u32,
        catch_exceptions: bool,
        wrapped_caught: bool,
    },
    #[cfg(feature = "beam-core")]
    WaitingEvalIsolated {
        runner: EvalRunner,
        pending_target: Option<Vec<DetachedTerm>>,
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

#[cfg(feature = "fiber")]
pub(crate) type FiberInitCallback = Box<dyn FnOnce(Result<(), ProcessExit>) + Send>;

#[cfg(feature = "fiber")]
struct StackfulFiberDriver {
    // `cached_owner` precedes `coro` so `OwnerDownOnDrop` runs BEFORE `coro` drops
    // any `CoreResource` handles held on its coroutine stack!
    cached_owner: Option<(CoreResourceOwner, OwnerDownOnDrop)>,
    coro: PinnedCoroutine,
    inner: Arc<CoreNodeInner>,
    self_pid: Option<RawWord>,
    activation_id: Option<u64>,
    on_init: Option<FiberInitCallback>,
    monitored_targets: HashMap<u64, RawWord>,
    wait_state: StackfulWaitState,
}

#[cfg(feature = "fiber")]
impl Drop for StackfulFiberDriver {
    fn drop(&mut self) {
        // The coroutine's stack unwinds after this, and its destructors may block.
        #[cfg(feature = "beam-core")]
        if matches!(
            self.wait_state,
            StackfulWaitState::WaitingEvalIsolated { .. }
        ) {
            self.wait_state = StackfulWaitState::Initial;
        }
        if let (Some(pid), Some(act_id)) = (self.self_pid, self.activation_id) {
            self.inner.wake_queue.cancel(pid, act_id);
        }
        if let Some(cb) = self.on_init.take() {
            cb(Err(ProcessExit::stop("killed")));
        }
    }
}

pub(crate) fn raw_word_to_slab_on_owner(
    owner: &mut RegionOwner,
    raw: RawWord,
) -> Result<DetachedTermSlab, SlabTransferError> {
    let (slab, _) = owner
        .with_heap_mut(|h| DetachedTermSlab::from_heap(h, raw))
        .ok_or(SlabTransferError::MalformedTerm)?;
    Ok(slab?)
}

#[cfg_attr(not(any(feature = "fiber", feature = "beam-core")), allow(dead_code))]
fn slab_to_raw_word_on_owner(
    owner: &mut RegionOwner,
    slab: &DetachedTermSlab,
) -> Result<RawWord, SlabTransferError> {
    loop {
        let mark = owner.young_mark();
        let (copied, overflow) = owner
            .with_heap_mut(|h| slab.copy_into_heap(h))
            .ok_or(SlabTransferError::MalformedTerm)?;
        let Some(overflow) = overflow else {
            return Ok(copied?);
        };
        owner.rewind_young(mark);
        owner.grow_young(overflow.words.len() + 64);
    }
}

#[cfg_attr(not(any(feature = "fiber", feature = "beam-core")), allow(dead_code))]
pub(crate) fn slab_to_detached_term(
    slab: &DetachedTermSlab,
) -> Result<DetachedTerm, SlabTransferError> {
    let mut temp = RegionOwner::with_capacity(32, 8);
    let w = slab_to_raw_word_on_owner(&mut temp, slab)?;
    Ok(DetachedTerm::from_owner(&mut temp, w))
}

pub(crate) fn detached_term_to_slab(
    det: &DetachedTerm,
) -> Result<DetachedTermSlab, SlabTransferError> {
    let mut temp = RegionOwner::with_capacity(32, 8);
    let w = det.materialize_into(&mut temp);
    raw_word_to_slab_on_owner(&mut temp, w)
}

pub(crate) fn import_pack_to_detached_terms(
    pack: &dreamvm_nif::imports::ImportArgPack,
) -> Result<Vec<DetachedTerm>, SlabTransferError> {
    if pack.is_empty() {
        return Ok(Vec::new());
    }
    if let Some(imms) = pack.inline_immediates() {
        return Ok(imms.iter().copied().map(DetachedTerm::immediate).collect());
    }
    let mut temp = RegionOwner::with_capacity(64, 16);
    let words = pack
        .materialize_onto(&mut temp)
        .ok_or(SlabTransferError::SystemLimit)?;
    Ok(words
        .into_iter()
        .map(|w| DetachedTerm::from_owner(&mut temp, w))
        .collect())
}

/// Copies a fiber's apply arguments onto its process heap, leaving the heap as
/// it was when they do not fit.
#[cfg(feature = "fiber")]
pub(crate) fn materialize_apply_args(
    heap: &mut RegionOwner,
    args: &dreamvm_nif::imports::ImportArgPack,
) -> Option<Vec<RawWord>> {
    let mark = heap.young_mark();
    let words = args.materialize_onto(heap);
    if words.is_none() {
        heap.rewind_young(mark);
    }
    words
}

/// Reads, or with `value` replaces, a process dictionary entry, returning what
/// the key held before.
#[cfg(feature = "fiber")]
pub(crate) fn exchange_pdict_slab(
    heap: &mut RegionOwner,
    atoms: &AtomTable,
    key: &DetachedTermSlab,
    value: Option<&DetachedTermSlab>,
) -> Result<Option<DetachedTermSlab>, SlabTransferError> {
    let key = slab_to_detached_term(key)?;
    let value = value.map(slab_to_detached_term).transpose()?;
    dreamvm_core_actor::exchange_pdict_entry_exact(heap, Some(atoms), &key, value.as_ref())
        .map(|prev| detached_term_to_slab(&prev))
        .transpose()
}

#[cfg(feature = "fiber")]
impl StackfulFiberDriver {
    fn resolve_fiber_dest(&self, dest: &FiberDest) -> Result<Option<RawWord>, ErlPid> {
        if let FiberDest::VmPid {
            raw_pid,
            pid,
            vm_id,
        } = dest
        {
            if *vm_id != self.inner.vm_id {
                return Err(pid.clone());
            }
            return Ok(self.inner.dir.is_alive(*raw_pid).then_some(*raw_pid));
        }
        Ok(self.inner.resolve_dest(&ProcessDest::from(dest.clone())))
    }

    /// A fiber's send: a dead pid or unregistered name is `NoProc`, a pid on
    /// another node goes through distribution, and a handle from another VM is
    /// rejected as `ForeignProcessHandle`.
    #[cfg(feature = "beam-core")]
    #[allow(clippy::too_many_arguments)]
    fn start_eval_runner(
        &mut self,
        raw_ctx: &mut FiberCtx<'_>,
        spawn_mod: &str,
        spawn_fun: &str,
        spawn_args: &[DetachedTerm],
        pending_target: Option<Vec<DetachedTerm>>,
        module: String,
        function: String,
        arity: u32,
        deadline: Instant,
    ) -> Result<FiberStep, dreamvm_fiber::FiberApplyError> {
        if Instant::now() >= deadline {
            return Err(dreamvm_fiber::FiberApplyError::Timeout);
        }
        // A BEAM pool refuses only once the VM has taken it down.
        let Some(pid) = self.inner.spawn_beam_mfa(spawn_mod, spawn_fun, spawn_args) else {
            return Err(dreamvm_fiber::FiberApplyError::VmStopped);
        };
        let runner = EvalRunner {
            inner: Arc::clone(&self.inner),
            pid,
            finished: false,
        };
        let next_poll = (Instant::now() + Duration::from_micros(250)).min(deadline);
        if self
            .inner
            .wake_queue
            .schedule(
                next_poll,
                raw_ctx.self_pid,
                raw_ctx.activation_id,
                &self.inner.dir,
            )
            .is_err()
        {
            let reason = RawWord::atom(self.inner.atoms.intern("system_limit"));
            return Ok(self.emit_raise_exit_step(raw_ctx.heap, reason));
        }
        self.wait_state = StackfulWaitState::WaitingEvalIsolated {
            runner,
            pending_target,
            module,
            function,
            arity,
            deadline,
        };
        Ok(FiberStep::WaitNative)
    }

    fn fiber_send(
        &self,
        raw_ctx: &mut FiberCtx<'_>,
        dest: FiberDest,
        encode: impl FnOnce() -> Result<DetachedTerm, SendError>,
    ) -> Result<(), FiberSendError> {
        let route = match self.inner.send_route(&ProcessDest::from(dest)) {
            Ok(SendRoute::Dropped) => return Err(FiberSendError::NoProc),
            Ok(route) => route,
            Err(SendError::Destination(NodeDestError::ForeignProcessHandle { pid })) => {
                return Err(FiberSendError::ForeignProcessHandle { pid });
            }
            Err(SendError::Destination(NodeDestError::RemotePidUnsupported { pid })) => {
                return Err(FiberSendError::RemoteUnsupported { pid });
            }
            Err(SendError::VmStopped) => return Err(FiberSendError::VmStopped),
            Err(_) => return Err(FiberSendError::NoProc),
        };
        let from = raw_ctx.self_pid;
        self.inner
            .deliver(from, route, encode, |to, payload| {
                if let Some(traced) = raw_ctx.traced_sends.as_deref_mut() {
                    traced.push((to, payload.clone()));
                }
                self.inner.send_detached(local_pid(to), payload)
            })
            .map_err(|err| match err {
                SendError::Encode(err) => FiberSendError::Encode(err),
                SendError::VmStopped => FiberSendError::VmStopped,
                _ => FiberSendError::NoProc,
            })
    }

    /// A fiber's reply: through the caller's alias, to its pid, or through
    /// distribution.
    fn fiber_reply(
        &self,
        raw_ctx: &mut FiberCtx<'_>,
        to: &dreamvm_fiber::ReplyTo,
        message: DetachedTerm,
    ) -> Result<(), FiberSendError> {
        match to.tag_ref_id {
            Some(alias) if alias & ALIAS_REF_FLAG != 0 => {
                if let Some(traced) = raw_ctx.traced_sends.as_deref_mut() {
                    traced.push((SentTo::Alias(alias), message.clone()));
                }
                let _ = self
                    .inner
                    .dir
                    .send_alias_reply(raw_ctx.self_pid, alias, message);
                Ok(())
            }
            _ => {
                let dest = if to.raw_client.as_pid().is_some() {
                    FiberDest::RawPid(to.raw_client)
                } else {
                    FiberDest::Pid(to.client_pid.clone())
                };
                self.fiber_send(raw_ctx, dest, || Ok(message))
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

    fn emit_raise_exit_step_detached(
        &mut self,
        heap: &mut RegionOwner,
        reason: DetachedTerm,
    ) -> FiberStep {
        let w = reason.materialize_into(heap);
        self.emit_raise_exit_step(heap, w)
    }

    fn finish_terminal(&mut self, heap: &mut RegionOwner, terminal: FiberTerminal) -> FiberStep {
        match terminal {
            FiberTerminal::Normal => {
                self.notify_init_ready();
                let normal = RawWord::atom(ATOM_NORMAL);
                self.wait_state = StackfulWaitState::Done(normal);
                FiberStep::Done(normal)
            }
            FiberTerminal::Stopped {
                reason,
                shutdown_detail,
            } => {
                if let Some(cb) = self.on_init.take() {
                    let pe = if let Some(detail) = shutdown_detail.as_deref() {
                        ProcessExit::shutdown_with(detail)
                    } else {
                        ProcessExit::stop(reason.clone())
                    };
                    cb(Err(pe));
                }
                let det =
                    encode_exit_reason(&self.inner.atoms, &reason, shutdown_detail.as_deref());
                self.emit_raise_exit_step_detached(heap, det)
            }
            FiberTerminal::Panicked(msg) => {
                if let Some(cb) = self.on_init.take() {
                    cb(Err(ProcessExit::stop("rust_panic")));
                }
                let tag = RawWord::atom(self.inner.atoms.intern("rust_panic"));
                let msg_bytes = msg.into_bytes();
                let from = heap.young_top;
                let (mut bin_w, overflow) = heap
                    .with_heap_mut(|h| alloc_binary_raw(h, &msg_bytes))
                    .unwrap_or((RawWord::nil(), None));
                if let Some(ov) = overflow {
                    heap.absorb_overflow(ov, from, core::slice::from_mut(&mut bin_w));
                }
                heap.reserve_young(3);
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

#[cfg(feature = "fiber")]
impl StackfulFiberDriver {
    /// `link(Pid)` from the fiber process `me`, on this VM or a remote one.
    fn fiber_link(&self, me: RawWord, target: &ErlPid) -> Result<(), ProcessEffectError> {
        let target_raw = match effect_target(&self.inner, target)? {
            EffectTarget::Local(raw) => raw,
            EffectTarget::Remote(hooks) => {
                return link_remote(&self.inner, &*hooks, me, self.traps_exits(me), target);
            }
        };
        if target_raw == me {
            return Ok(());
        }
        // A local linkee is cheap to check, so OTP raises
        // `noproc` in a caller that does not trap exits.
        if !self.inner.dir.is_alive(target_raw) && !self.traps_exits(me) {
            return Err(ProcessEffectError::NoProcess {
                pid: target.clone(),
            });
        }
        let _ = self.inner.dir.send_signal(
            me,
            dreamvm_core_actor::SignalEnvelope::Link { from: target_raw },
        );
        if !self.inner.dir.send_signal(
            target_raw,
            dreamvm_core_actor::SignalEnvelope::Link { from: me },
        ) {
            // A trapping caller gets `{'EXIT', Pid, noproc}`.
            let noproc = DetachedTerm::immediate(RawWord::atom(self.inner.dir.atom_noproc));
            let _ = self.inner.dir.send_signal(
                me,
                dreamvm_core_actor::SignalEnvelope::Exit {
                    from: target_raw,
                    reason: noproc,
                    linked: true,
                    direct_kill: false,
                    seq_token: None,
                },
            );
        }
        Ok(())
    }

    /// `unlink(Pid)` from the fiber process `me`.
    fn fiber_unlink(&self, me: RawWord, target: &ErlPid) -> Result<(), ProcessEffectError> {
        let target_raw = match effect_target(&self.inner, target)? {
            EffectTarget::Local(raw) => raw,
            EffectTarget::Remote(hooks) => {
                return unlink_remote(&self.inner, &*hooks, me, target);
            }
        };
        let _ = self.inner.dir.send_signal(
            me,
            dreamvm_core_actor::SignalEnvelope::Unlink {
                from: target_raw,
                unlink_id: 0,
            },
        );
        let _ = self.inner.dir.send_signal(
            target_raw,
            dreamvm_core_actor::SignalEnvelope::Unlink {
                from: me,
                unlink_id: 0,
            },
        );
        Ok(())
    }

    /// `monitor(process, Pid)` from the fiber process `me`. A remote monitor is
    /// recorded under `nil`, as a BEAM process records one.
    fn fiber_monitor(
        &mut self,
        raw_ctx: &mut FiberCtx<'_>,
        target: ErlPid,
    ) -> Result<dreamvm_fiber::ProcessMonitor, ProcessEffectError> {
        let me = raw_ctx.self_pid;
        let resolved = effect_target(&self.inner, &target)?;
        let mon_ref = alloc_kernel_ref_id();
        let reference = local_erl_ref(&self.inner.node_atom, self.inner.creation(), mon_ref);
        let target_raw = match resolved {
            EffectTarget::Local(raw) => raw,
            EffectTarget::Remote(hooks) => {
                monitor_remote(&self.inner, &*hooks, me, &target, mon_ref)?;
                RawWord::NIL
            }
        };
        self.monitored_targets.insert(mon_ref, target_raw);
        raw_ctx.record_monitor(mon_ref, target_raw);
        if target_raw != RawWord::NIL
            && !self.inner.dir.send_signal(
                target_raw,
                dreamvm_core_actor::SignalEnvelope::Monitor {
                    observer: me,
                    monitor_ref: mon_ref,
                    named_target_atom: 0,
                },
            )
        {
            // OTP delivers an immediate `noproc` DOWN for a gone target.
            let noproc = DetachedTerm::immediate(RawWord::atom(self.inner.dir.atom_noproc));
            let _ = self.inner.dir.send_signal(
                me,
                dreamvm_core_actor::SignalEnvelope::Down {
                    monitor_ref: mon_ref,
                    dead_pid: target_raw,
                    named_target_atom: 0,
                    reason: noproc,
                },
            );
        }
        Ok(dreamvm_fiber::ProcessMonitor::new(
            reference, target, mon_ref, target_raw,
        ))
    }

    /// `demonitor(Ref)` from the fiber process. As `erlang:demonitor/1`, a `DOWN`
    /// already in the mailbox stays and one still in flight never arrives.
    fn fiber_demonitor(
        &mut self,
        raw_ctx: &mut FiberCtx<'_>,
        monitor: &dreamvm_fiber::ProcessMonitor,
    ) {
        let me = raw_ctx.self_pid;
        let _ = raw_ctx.remove_monitor(monitor.id());
        match self.monitored_targets.remove(&monitor.id()) {
            Some(RawWord::NIL) => {
                if let Some(hooks) = self.inner.dir.subsystems() {
                    hooks.dist_demonitor_remote(me, monitor.id());
                }
            }
            Some(target_raw) => {
                raw_ctx.flush_monitor(monitor.id());
                let _ = self.inner.dir.send_signal(
                    target_raw,
                    dreamvm_core_actor::SignalEnvelope::Demonitor {
                        observer: me,
                        monitor_ref: monitor.id(),
                    },
                );
            }
            None => {}
        }
    }

    /// `exit(Pid, Reason)` from the fiber process `me`.
    fn fiber_exit(
        &self,
        me: RawWord,
        target: ErlPid,
        reason: &DetachedTermSlab,
    ) -> Result<(), ProcessEffectError> {
        let resolved = effect_target(&self.inner, &target)?;
        let reason =
            slab_to_detached_term(reason).map_err(|err| ProcessEffectError::Encode(err.into()))?;
        match resolved {
            EffectTarget::Remote(hooks) => exit_remote(&self.inner, &*hooks, me, &target, &reason),
            EffectTarget::Local(target_raw) => {
                // `exit(Pid, kill)` cannot be trapped.
                let direct_kill = reason.as_atom() == Some(self.inner.dir.atom_kill);
                let _ = self.inner.dir.send_signal(
                    target_raw,
                    dreamvm_core_actor::SignalEnvelope::Exit {
                        from: me,
                        reason,
                        linked: false,
                        direct_kill,
                        seq_token: None,
                    },
                );
                Ok(())
            }
        }
    }

    /// Whether the process at `raw` traps exits.
    fn traps_exits(&self, raw: RawWord) -> bool {
        raw.as_pid()
            .and_then(|(shard, _, slot)| self.inner.dir.shards.get(shard as usize)?.slot_arc(slot))
            .is_some_and(|slot| {
                slot.proc_flags_bits.load(Ordering::Acquire)
                    & dreamvm_core_actor::PROC_FLAG_TRAP_EXIT
                    != 0
            })
    }
}

/// Copies a message popped from a fiber's mailbox for its body.
#[cfg(feature = "fiber")]
fn fiber_message(
    heap: &mut RegionOwner,
    msg: RawWord,
) -> Result<Box<DetachedTermSlab>, dreamvm_fiber::UnreadableMessage> {
    raw_word_to_slab_on_owner(heap, msg)
        .map(Box::new)
        .map_err(|_| dreamvm_fiber::UnreadableMessage)
}

/// The exception class atom `id` names, if it names one.
#[cfg(feature = "fiber")]
fn caught_class(id: u32) -> Option<ExceptionClass> {
    match id {
        dreamvm_core_word::ATOM_ERROR => Some(ExceptionClass::Error),
        dreamvm_core_word::ATOM_EXIT => Some(ExceptionClass::Exit),
        dreamvm_core_word::ATOM_THROW => Some(ExceptionClass::Throw),
        _ => None,
    }
}

#[cfg(feature = "fiber")]
impl FiberCoroutine for StackfulFiberDriver {
    #[allow(clippy::too_many_lines)]
    fn resume(&mut self, raw_ctx: &mut FiberCtx<'_>) -> FiberStep {
        if let StackfulWaitState::Done(val) = self.wait_state {
            return FiberStep::Done(val);
        }

        if self.cached_owner.is_none() {
            self.self_pid = Some(raw_ctx.self_pid);
            self.activation_id = Some(raw_ctx.activation_id);
            let cpid = CorePid::from_raw(raw_ctx.self_pid).unwrap_or_else(|| CorePid::new(0, 1));
            let owner = self.inner.owners.owner_for(cpid);
            let beam_enabled = {
                #[cfg(feature = "beam-core")]
                {
                    matches!(self.inner.backend, CorePoolBackend::Beam(_))
                }
                #[cfg(not(feature = "beam-core"))]
                {
                    false
                }
            };
            self.coro.set_host_context(FiberHostContext {
                raw_pid: raw_ctx.self_pid,
                resource_owner: owner.clone(),
                atoms: Arc::clone(&self.inner.atoms),
                resources: Arc::clone(&self.inner.resources),
                nodes: Arc::clone(&self.inner.nodes),
                local_node: self.inner.node_atom.clone(),
                creation: Arc::clone(&self.inner.creation_cell),
                beam_enabled,
                timers: Some(
                    Arc::new(ArcHostTimerProvider(Arc::clone(&self.inner.timers)))
                        as Arc<dyn FiberTimerProvider>,
                ),
                signals: Some(Arc::new(FiberSignals(Arc::clone(&self.inner)))),
            });
            let guard = OwnerDownOnDrop {
                owners: Arc::clone(&self.inner.owners),
                pid: cpid,
                _account: dreamvm_alloc::NativeAccount::none(),
            };
            self.cached_owner = Some((owner, guard));
        }

        // Only the process's own signal handling reports these. A message that
        // merely looks like a `DOWN` leaves the monitor in place.
        for mon_ref in raw_ctx.accepted_down_refs.drain(..) {
            self.monitored_targets.remove(&mon_ref);
        }

        // Resolve the current wait state into a concrete `FiberResume` (or park again).
        let mut next_resume: FiberResume =
            match core::mem::replace(&mut self.wait_state, StackfulWaitState::Initial) {
                StackfulWaitState::Initial => FiberResume::Start,
                StackfulWaitState::Ready(res) => res,
                StackfulWaitState::PendingTrapExit { next_resume } => {
                    match raw_ctx.apply_outcome.take() {
                        Some(dreamvm_core_actor::BoundaryOutcome::Returned(_)) => next_resume,
                        Some(dreamvm_core_actor::BoundaryOutcome::Caught { reason, .. }) => {
                            return self.emit_raise_exit_step(raw_ctx.heap, reason);
                        }
                        None => {
                            let reason = RawWord::atom(self.inner.atoms.intern("badarg"));
                            return self.emit_raise_exit_step(raw_ctx.heap, reason);
                        }
                    }
                }
                StackfulWaitState::WaitingRecv { deadline } => {
                    if let Some(msg_w) = raw_ctx.try_pop_message() {
                        if deadline.is_some() {
                            self.inner
                                .wake_queue
                                .cancel(raw_ctx.self_pid, raw_ctx.activation_id);
                        }
                        FiberResume::Message(fiber_message(raw_ctx.heap, msg_w))
                    } else if let Some(dl) = deadline {
                        if Instant::now() >= dl {
                            self.inner
                                .wake_queue
                                .cancel(raw_ctx.self_pid, raw_ctx.activation_id);
                            FiberResume::TimedOut
                        } else {
                            if self
                                .inner
                                .wake_queue
                                .schedule(
                                    dl,
                                    raw_ctx.self_pid,
                                    raw_ctx.activation_id,
                                    &self.inner.dir,
                                )
                                .is_err()
                            {
                                let reason = RawWord::atom(self.inner.atoms.intern("system_limit"));
                                return self.emit_raise_exit_step(raw_ctx.heap, reason);
                            }
                            self.wait_state = StackfulWaitState::WaitingRecv { deadline };
                            return FiberStep::WaitRecv;
                        }
                    } else {
                        self.wait_state = StackfulWaitState::WaitingRecv { deadline: None };
                        return FiberStep::WaitRecv;
                    }
                }
                StackfulWaitState::Sleeping => FiberResume::Slept,
                StackfulWaitState::WaitingCallOutcome => match raw_ctx.call_outcome.take() {
                    Some(dreamvm_core_actor::CallWaitOutcome::Reply(reply_det)) => {
                        FiberResume::CallResult(
                            detached_term_to_slab(&reply_det)
                                .map(Box::new)
                                .map_err(FiberCallError::from),
                        )
                    }
                    Some(dreamvm_core_actor::CallWaitOutcome::Down(reason_det)) => {
                        FiberResume::CallResult(Err(FiberCallError::ServerDown(
                            self.inner.owned_term(&reason_det),
                        )))
                    }
                    Some(dreamvm_core_actor::CallWaitOutcome::Timeout) => {
                        FiberResume::CallResult(Err(FiberCallError::Timeout))
                    }
                    None => {
                        self.wait_state = StackfulWaitState::WaitingCallOutcome;
                        return FiberStep::WaitNative;
                    }
                },
                StackfulWaitState::WaitingApplyBeam {
                    module,
                    function,
                    arity,
                    catch_exceptions,
                    wrapped_caught,
                } => match raw_ctx.apply_outcome.take() {
                    Some(dreamvm_core_actor::BoundaryOutcome::Returned(w)) => {
                        if wrapped_caught {
                            enum WrappedOutcome {
                                Ok(RawWord),
                                UndefTarget,
                                Caught(ExceptionClass, RawWord),
                            }
                            let parsed = raw_ctx
                                .heap
                                .with_turn_read(w, |read, bw| {
                                    let tuple_arity = read.tuple_arity(bw)?;
                                    let tag = read.tuple_element_1based(bw, 1)?.as_atom()?;
                                    let tag_name = self.inner.atom_name(tag)?;
                                    match (tag_name.as_str(), tuple_arity) {
                                        ("ok", 2) => Some(WrappedOutcome::Ok(
                                            read.tuple_element_1based(bw, 2)?.raw(),
                                        )),
                                        ("undef_target", 1) => Some(WrappedOutcome::UndefTarget),
                                        ("caught", 3) => Some(WrappedOutcome::Caught(
                                            caught_class(
                                                read.tuple_element_1based(bw, 2)?.as_atom()?,
                                            )?,
                                            read.tuple_element_1based(bw, 3)?.raw(),
                                        )),
                                        _ => None,
                                    }
                                })
                                .flatten();
                            match parsed {
                                Some(WrappedOutcome::Ok(val)) => FiberResume::ApplyResult(
                                    raw_word_to_slab_on_owner(raw_ctx.heap, val)
                                        .map(Box::new)
                                        .map_err(dreamvm_fiber::FiberApplyError::from),
                                ),
                                Some(WrappedOutcome::UndefTarget) => FiberResume::ApplyResult(Err(
                                    dreamvm_fiber::FiberApplyError::Undef {
                                        module,
                                        function,
                                        arity,
                                    },
                                )),
                                Some(WrappedOutcome::Caught(class, reason)) => {
                                    let reason = DetachedTerm::from_owner(raw_ctx.heap, reason);
                                    FiberResume::ApplyResult(Err(
                                        dreamvm_fiber::FiberApplyError::Caught {
                                            class,
                                            reason: self.inner.owned_term(&reason),
                                            stacktrace: dreamvm_nif::core_codec::OwnedTerm::nil(),
                                        },
                                    ))
                                }
                                None => FiberResume::ApplyResult(Err(
                                    dreamvm_fiber::FiberApplyError::InvalidReply(
                                        "__dreamvm_host:apply_caught/3 returned an unknown shape"
                                            .to_owned(),
                                    ),
                                )),
                            }
                        } else {
                            FiberResume::ApplyResult(
                                raw_word_to_slab_on_owner(raw_ctx.heap, w)
                                    .map(Box::new)
                                    .map_err(dreamvm_fiber::FiberApplyError::from),
                            )
                        }
                    }
                    Some(dreamvm_core_actor::BoundaryOutcome::Caught {
                        class,
                        reason,
                        stacktrace,
                    }) => {
                        if catch_exceptions {
                            let cls_str = class
                                .as_atom()
                                .and_then(|id| self.inner.atom_name(id))
                                .unwrap_or_else(|| "error".to_owned());
                            let _ = (&module, &function, arity);
                            let reason = DetachedTerm::from_owner(raw_ctx.heap, reason);
                            let stacktrace = DetachedTerm::from_owner(raw_ctx.heap, stacktrace);
                            FiberResume::ApplyResult(Err(dreamvm_fiber::FiberApplyError::Caught {
                                class: ExceptionClass::from_class_str(&cls_str),
                                reason: self.inner.owned_term(&reason),
                                stacktrace: self.inner.owned_term(&stacktrace),
                            }))
                        } else {
                            return self.emit_raise_exit_step(raw_ctx.heap, reason);
                        }
                    }
                    None => {
                        FiberResume::ApplyResult(Err(dreamvm_fiber::FiberApplyError::VmStopped))
                    }
                },
                #[cfg(feature = "beam-core")]
                StackfulWaitState::WaitingEvalIsolated {
                    mut runner,
                    pending_target,
                    module,
                    function,
                    arity,
                    deadline,
                } => {
                    if let Some(done) = runner.take_result() {
                        self.inner
                            .wake_queue
                            .cancel(raw_ctx.self_pid, raw_ctx.activation_id);
                        if let Some(target_args) = pending_target {
                            let resolved = done
                                .normal_return
                                .as_ref()
                                .is_some_and(|w| w.as_atom() == Some(ATOM_TRUE));
                            if !resolved {
                                FiberResume::ApplyResult(Err(
                                    dreamvm_fiber::FiberApplyError::Undef {
                                        module,
                                        function,
                                        arity,
                                    },
                                ))
                            } else {
                                let (m, f) = (module.clone(), function.clone());
                                match self.start_eval_runner(
                                    raw_ctx,
                                    &m,
                                    &f,
                                    &target_args,
                                    None,
                                    module,
                                    function,
                                    arity,
                                    deadline,
                                ) {
                                    Ok(step) => return step,
                                    Err(err) => FiberResume::ApplyResult(Err(err)),
                                }
                            }
                        } else if let Some(ret_det) = done.normal_return {
                            FiberResume::ApplyResult(
                                detached_term_to_slab(&ret_det)
                                    .map(Box::new)
                                    .map_err(dreamvm_fiber::FiberApplyError::from),
                            )
                        } else if CoreNodeInner::is_spawn_refused_undef(&done) {
                            FiberResume::ApplyResult(Err(dreamvm_fiber::FiberApplyError::Undef {
                                module,
                                function,
                                arity,
                            }))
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
                            FiberResume::ApplyResult(Err(dreamvm_fiber::FiberApplyError::Caught {
                                class: ExceptionClass::from_class_str(&cls_str),
                                reason: self.inner.owned_term(&reason_det),
                                stacktrace: dreamvm_nif::core_codec::OwnedTerm::nil(),
                            }))
                        }
                    } else if Instant::now() >= deadline {
                        self.inner
                            .wake_queue
                            .cancel(raw_ctx.self_pid, raw_ctx.activation_id);
                        drop(runner);
                        FiberResume::ApplyResult(Err(dreamvm_fiber::FiberApplyError::Timeout))
                    } else {
                        let next_poll = (Instant::now() + Duration::from_micros(250)).min(deadline);
                        if self
                            .inner
                            .wake_queue
                            .schedule(
                                next_poll,
                                raw_ctx.self_pid,
                                raw_ctx.activation_id,
                                &self.inner.dir,
                            )
                            .is_err()
                        {
                            let reason = RawWord::atom(self.inner.atoms.intern("system_limit"));
                            return self.emit_raise_exit_step(raw_ctx.heap, reason);
                        }
                        self.wait_state = StackfulWaitState::WaitingEvalIsolated {
                            runner,
                            pending_target,
                            module,
                            function,
                            arity,
                            deadline,
                        };
                        return FiberStep::WaitNative;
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
                        let popped = raw_ctx.try_pop_message();
                        next_resume = FiberResume::MaybeMessage(
                            popped.map(|msg_w| fiber_message(raw_ctx.heap, msg_w)),
                        );
                    }
                    FiberDesire::Recv { deadline } => {
                        self.notify_init_ready();
                        if let Some(msg_w) = raw_ctx.try_pop_message() {
                            next_resume = FiberResume::Message(fiber_message(raw_ctx.heap, msg_w));
                        } else if let Some(dl) = deadline {
                            if Instant::now() >= dl {
                                next_resume = FiberResume::TimedOut;
                            } else {
                                if self
                                    .inner
                                    .wake_queue
                                    .schedule(
                                        dl,
                                        raw_ctx.self_pid,
                                        raw_ctx.activation_id,
                                        &self.inner.dir,
                                    )
                                    .is_err()
                                {
                                    let reason =
                                        RawWord::atom(self.inner.atoms.intern("system_limit"));
                                    return self.emit_raise_exit_step(raw_ctx.heap, reason);
                                }
                                self.wait_state = StackfulWaitState::WaitingRecv { deadline };
                                return FiberStep::WaitRecv;
                            }
                        } else {
                            self.wait_state = StackfulWaitState::WaitingRecv { deadline: None };
                            return FiberStep::WaitRecv;
                        }
                    }
                    FiberDesire::Sleep { delay_ms } => {
                        self.notify_init_ready();
                        self.wait_state = StackfulWaitState::Sleeping;
                        return FiberStep::WaitSleep { delay_ms };
                    }
                    FiberDesire::Send { dest, payload } => {
                        let encode = || {
                            slab_to_detached_term(&payload)
                                .map_err(|err| SendError::Encode(err.into()))
                        };
                        let res = self.fiber_send(raw_ctx, dest, encode);
                        next_resume = FiberResume::SendResult(res);
                    }
                    FiberDesire::Cast { dest, payload } => {
                        let encode = || {
                            let mut temp = RegionOwner::with_capacity(32, 8);
                            let msg_w = slab_to_raw_word_on_owner(&mut temp, &payload)
                                .map_err(|err| SendError::Encode(err.into()))?;
                            let cast_atom = self.inner.atoms.intern("$gen_cast");
                            temp.reserve_young(3);
                            let idx = temp.young_top;
                            temp.young[idx] = RawWord::tuple_header(2);
                            temp.young[idx + 1] = RawWord::atom(cast_atom);
                            temp.young[idx + 2] = msg_w;
                            temp.young_top = idx + 3;
                            let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
                            Ok(DetachedTerm::from_owner(&mut temp, tup))
                        };
                        let res = self.fiber_send(raw_ctx, dest, encode);
                        next_resume = FiberResume::SendResult(res);
                    }
                    FiberDesire::Reply { to, payload } => {
                        let mut temp = RegionOwner::with_capacity(32, 8);
                        let res = match slab_to_raw_word_on_owner(&mut temp, &payload) {
                            Err(err) => Err(FiberSendError::Encode(err.into())),
                            Ok(reply) => {
                                let message = CoreNodeInner::reply_message(&mut temp, &to, reply);
                                self.fiber_reply(raw_ctx, &to, message)
                            }
                        };
                        next_resume = FiberResume::SendResult(res);
                    }
                    FiberDesire::Call {
                        dest,
                        req,
                        deadline,
                    } => {
                        self.notify_init_ready();
                        if deadline.is_expired(Instant::now()) {
                            next_resume = FiberResume::CallResult(Err(FiberCallError::Timeout));
                            continue;
                        }
                        let target_raw = match self.resolve_fiber_dest(&dest) {
                            Ok(Some(raw)) => raw,
                            Ok(None) => {
                                next_resume =
                                    FiberResume::CallResult(Err(FiberCallError::ServerDown(
                                        OwnedTerm::from_atom(Atom::known("noproc")),
                                    )));
                                continue;
                            }
                            Err(pid) => {
                                next_resume = FiberResume::CallResult(Err(
                                    FiberCallError::ForeignProcessHandle { pid },
                                ));
                                continue;
                            }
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
                        if deadline.is_expired(Instant::now()) {
                            next_resume = FiberResume::CallResult(Err(FiberCallError::Timeout));
                            continue;
                        }
                        self.wait_state = StackfulWaitState::WaitingCallOutcome;
                        return FiberStep::StartCall {
                            target: target_raw,
                            req_payload,
                            deadline,
                        };
                    }
                    FiberDesire::PdictExact { key, value } => {
                        match exchange_pdict_slab(
                            raw_ctx.heap,
                            &self.inner.atoms,
                            &key,
                            value.as_deref(),
                        ) {
                            Ok(prev) => next_resume = FiberResume::PdictValue(prev.map(Box::new)),
                            Err(_) => {
                                let reason = RawWord::atom(self.inner.atoms.intern("system_limit"));
                                return self.emit_raise_exit_step(raw_ctx.heap, reason);
                            }
                        }
                    }
                    FiberDesire::Link { target } => {
                        next_resume =
                            FiberResume::EffectResult(self.fiber_link(raw_ctx.self_pid, &target));
                    }
                    FiberDesire::Unlink { target } => {
                        next_resume =
                            FiberResume::EffectResult(self.fiber_unlink(raw_ctx.self_pid, &target));
                    }
                    FiberDesire::Monitor { target } => {
                        next_resume = FiberResume::Monitored(self.fiber_monitor(raw_ctx, target));
                    }
                    FiberDesire::Demonitor { monitor } => {
                        self.fiber_demonitor(raw_ctx, &monitor);
                        next_resume = FiberResume::EffectResult(Ok(()));
                    }
                    FiberDesire::Exit { target, reason } => {
                        next_resume = FiberResume::EffectResult(self.fiber_exit(
                            raw_ctx.self_pid,
                            target,
                            &reason,
                        ));
                    }
                    FiberDesire::ExitSelf { reason } => {
                        let word =
                            slab_to_raw_word_on_owner(raw_ctx.heap, &reason).unwrap_or_else(|_| {
                                RawWord::atom(self.inner.atoms.intern("system_limit"))
                            });
                        return self.emit_raise_exit_step(raw_ctx.heap, word);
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
                            match self.inner.atoms.try_intern(&name) {
                                Err(full) => {
                                    Err(format!("atom table is full ({} atoms)", full.limit))
                                }
                                Ok(atom_id)
                                    if self.inner.dir.register_name(atom_id, raw_ctx.self_pid) =>
                                {
                                    Ok(())
                                }
                                Ok(_) => Err(format!("name '{name}' is already registered")),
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
                        let Some(raw_args) = materialize_apply_args(raw_ctx.heap, &args) else {
                            next_resume = FiberResume::ApplyResult(Err(
                                dreamvm_fiber::FiberApplyError::Encode(
                                    dreamvm_nif::core_codec::CoreEncodeError::SystemLimit,
                                ),
                            ));
                            continue 'step_loop;
                        };
                        #[cfg(feature = "beam-core")]
                        let wrap_caught = catch_exceptions
                            && self.inner.exported("__dreamvm_host", "apply_caught", 3);
                        #[cfg(not(feature = "beam-core"))]
                        let wrap_caught = false;
                        self.wait_state = StackfulWaitState::WaitingApplyBeam {
                            module: module.clone(),
                            function: function.clone(),
                            arity: raw_args.len() as u32,
                            catch_exceptions,
                            wrapped_caught: wrap_caught,
                        };
                        if wrap_caught {
                            let mod_w = RawWord::atom(self.inner.atoms.intern(&module));
                            let fun_w = RawWord::atom(self.inner.atoms.intern(&function));
                            let mut args_list = RawWord::nil();
                            for &arg_w in raw_args.iter().rev() {
                                raw_ctx.heap.reserve_young(2);
                                let idx = raw_ctx.heap.young_top;
                                raw_ctx.heap.young[idx] = arg_w;
                                raw_ctx.heap.young[idx + 1] = args_list;
                                raw_ctx.heap.young_top = idx + 2;
                                args_list =
                                    RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_YOUNG, idx);
                            }
                            return FiberStep::ApplyBeam {
                                mod_name: "__dreamvm_host".to_owned(),
                                fun_name: "apply_caught".to_owned(),
                                args: vec![mod_w, fun_w, args_list],
                                catch_exceptions: true,
                            };
                        }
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
                        deadline,
                    } => {
                        self.notify_init_ready();
                        #[cfg(not(feature = "beam-core"))]
                        {
                            let _ = (module, function, args, deadline);
                            next_resume = FiberResume::ApplyResult(Err(
                                dreamvm_fiber::FiberApplyError::BeamUnavailable,
                            ));
                        }
                        #[cfg(feature = "beam-core")]
                        {
                            let det_args = match import_pack_to_detached_terms(&args) {
                                Ok(args) => args,
                                Err(err) => {
                                    next_resume = FiberResume::ApplyResult(Err(
                                        dreamvm_fiber::FiberApplyError::Encode(err.into()),
                                    ));
                                    continue;
                                }
                            };
                            let arity = det_args.len() as u32;
                            if matches!(self.inner.backend, CorePoolBackend::Native(_)) {
                                next_resume = FiberResume::ApplyResult(Err(
                                    dreamvm_fiber::FiberApplyError::BeamUnavailable,
                                ));
                            } else if arity > 255
                                || self.inner.exported(&module, &function, arity as usize)
                            {
                                let (m, f) = (module.clone(), function.clone());
                                match self.start_eval_runner(
                                    raw_ctx, &m, &f, &det_args, None, module, function, arity,
                                    deadline,
                                ) {
                                    Ok(step) => return step,
                                    Err(err) => next_resume = FiberResume::ApplyResult(Err(err)),
                                }
                            } else if let Some(check_args) =
                                self.inner
                                    .ensure_exported_args(&module, &function, arity as usize)
                            {
                                match self.start_eval_runner(
                                    raw_ctx,
                                    "__dreamvm_host",
                                    "ensure_exported",
                                    &check_args,
                                    Some(det_args),
                                    module,
                                    function,
                                    arity,
                                    deadline,
                                ) {
                                    Ok(step) => return step,
                                    Err(err) => next_resume = FiberResume::ApplyResult(Err(err)),
                                }
                            } else {
                                next_resume = FiberResume::ApplyResult(Err(
                                    dreamvm_fiber::FiberApplyError::Undef {
                                        module,
                                        function,
                                        arity,
                                    },
                                ));
                            }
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
// Home 5: an external `CoreAsyncCtx` (`with_process`)
// ============================================================================

/// Polls `fut` on this host thread, parking between wakes, and once more when
/// `deadline` passes so a body bounded by the same deadline can return.
pub(crate) fn block_on_host_thread<F: Future>(fut: F, deadline: Option<Instant>) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = core::task::Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = core::pin::pin!(fut);
    loop {
        if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
            return out;
        }
        match deadline {
            Some(deadline) => {
                std::thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
            }
            None => std::thread::park(),
        }
    }
}

/// Like [`block_on_host_thread`], returning `None` and dropping `fut` promptly
/// as soon as `cancel` is set.
#[cfg(not(feature = "tokio"))]
fn block_on_host_thread_cancellable<F: Future>(
    fut: F,
    deadline: Option<Instant>,
    cancel: &AtomicBool,
) -> Option<F::Output> {
    struct Unpark(std::thread::Thread);
    impl std::task::Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = core::task::Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut fut = core::pin::pin!(fut);
    loop {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        if let Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
            return Some(out);
        }
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        match deadline {
            Some(deadline) => {
                std::thread::park_timeout(deadline.saturating_duration_since(Instant::now()));
            }
            None => std::thread::park(),
        }
    }
}

/// Why [`CoreNode::with_process`] returned no value from its body.
#[derive(Debug, thiserror::Error)]
pub enum CoreScopeError {
    /// The process could not be spawned.
    #[error(transparent)]
    Spawn(#[from] CoreSpawnError),
    /// The process terminated, for example from an exit signal, before the body returned.
    #[error("the process ended before its body returned")]
    Closed,
    /// The body panicked with this payload; the process was killed.
    #[error("the body panicked")]
    Panicked(Box<dyn std::any::Any + Send>),
}

/// Ends an external process: normally once its body returned, otherwise with
/// `exit(self(), kill)` when the body panicked or its future was dropped.
struct ExternalScopeGuard {
    handle: AsyncHandle,
    kill: RawWord,
    finished: bool,
}

impl Drop for ExternalScopeGuard {
    fn drop(&mut self) {
        if self.finished {
            self.handle.finish();
        } else if !self.handle.is_closed() {
            self.handle.effect(ProcessEffect::Exit {
                target: self.handle.pid(),
                reason: DetachedTerm::immediate(self.kill),
            });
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
type FiberFactoryFn = Box<
    dyn FnOnce(Arc<CoreNodeInner>) -> Result<Box<dyn FiberCoroutine>, CoreSpawnError>
        + Send
        + 'static,
>;

enum CoreProcessSpecKind {
    Async(AsyncFactoryFn),
    Thread {
        body: ThreadBodyFn,
        finalizer: Option<ThreadFinalizerFn>,
    },
    Fiber(FiberFactoryFn),
}

/// Unified process specification builder for `CoreNode::spawn_process`.
pub struct CoreProcessSpec {
    registered_name: Option<String>,
    initial_link: Option<RawWord>,
    initial_call: Option<(&'static str, &'static str, u8)>,
    trap_exit: bool,
    kind: CoreProcessSpecKind,
}

impl CoreProcessSpec {
    /// Overrides the `{Module, Function, Arity}` stamped onto `PidSlot::initial_call`
    /// before the spawn request is published to the scheduler inbox.
    #[must_use]
    pub(crate) fn with_initial_call(
        mut self,
        module: &'static str,
        function: &'static str,
        arity: u8,
    ) -> Self {
        self.initial_call = Some((module, function, arity));
        self
    }

    /// Builds an `AsyncFutureHome` process specification (`HomeTag::RustAsync`).
    pub fn async_fn<F, Fut>(factory: F) -> Self
    where
        F: FnOnce(CoreAsyncCtx) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self {
            registered_name: None,
            initial_link: None,
            initial_call: None,
            trap_exit: false,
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
            initial_call: None,
            trap_exit: false,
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

    /// Builds a bounded OS-thread process specification returning an arbitrary detached exit reason.
    pub(crate) fn thread_detached<F>(body: F) -> Self
    where
        F: FnOnce(&mut CoreThreadCtx<'_>) -> Result<(), DetachedTerm> + Send + 'static,
    {
        Self {
            registered_name: None,
            initial_link: None,
            initial_call: None,
            trap_exit: false,
            kind: CoreProcessSpecKind::Thread {
                body: Box::new(move |ctx| match body(ctx) {
                    Ok(()) => Ok(DetachedTerm::immediate(RawWord::atom(ATOM_OK))),
                    Err(reason) => Err(reason),
                }),
                finalizer: None,
            },
        }
    }

    /// Attaches a teardown finalizer to a `CoreProcessSpec::thread` spec.
    /// The finalizer executes synchronously before `DrainThreadIdle` releases
    /// the `ThreadTierPool` permit!
    ///
    /// Best effort: a finalizer panic is caught and discarded, and cannot
    /// alter the body result the thread publishes.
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
            initial_call: None,
            trap_exit: false,
            kind: CoreProcessSpecKind::Fiber(Box::new(move |inner| {
                Ok(Box::new(CoreFiberAdapter {
                    cached_owner: None,
                    coro,
                    inner,
                    finished: None,
                }))
            })),
        }
    }

    /// Builds a straight-line stackful `dreamvm_fiber::Fiber` specification (`ADR 0033`).
    #[cfg(feature = "fiber")]
    pub fn stackful_fiber<F>(stack_bytes: usize, body: F) -> Self
    where
        F: FnOnce(&mut dreamvm_fiber::Fiber<'_>) -> Result<(), ProcessExit> + Send + 'static,
    {
        Self::stackful_fiber_with_init(stack_bytes, None, body)
    }

    #[cfg(feature = "fiber")]
    pub(crate) fn stackful_fiber_with_init<F>(
        stack_bytes: usize,
        on_init: Option<FiberInitCallback>,
        body: F,
    ) -> Self
    where
        F: FnOnce(&mut dreamvm_fiber::Fiber<'_>) -> Result<(), ProcessExit> + Send + 'static,
    {
        Self::stackful_fiber_owned_with_init(stack_bytes, on_init, move |mut fiber| {
            body(&mut fiber)
        })
    }

    #[cfg(feature = "fiber")]
    pub(crate) fn stackful_fiber_owned_with_init<F>(
        stack_bytes: usize,
        on_init: Option<FiberInitCallback>,
        body: F,
    ) -> Self
    where
        F: FnOnce(dreamvm_fiber::Fiber<'_>) -> Result<(), ProcessExit> + Send + 'static,
    {
        Self {
            registered_name: None,
            initial_link: None,
            initial_call: None,
            trap_exit: false,
            kind: CoreProcessSpecKind::Fiber(Box::new(move |inner| {
                let coro = PinnedCoroutine::from_owned_body(
                    FiberBuild {
                        label: "fiber".to_owned(),
                        stack_bytes,
                    },
                    body,
                )
                .map_err(|err| CoreSpawnError::ThreadSpawnFailed {
                    kind: err.kind(),
                    message: format!("fiber stack allocation failed: {err}"),
                })?;
                Ok(Box::new(StackfulFiberDriver {
                    cached_owner: None,
                    coro,
                    inner,
                    self_pid: None,
                    activation_id: None,
                    on_init,
                    monitored_targets: HashMap::new(),
                    wait_state: StackfulWaitState::Initial,
                }))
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

    /// Starts the process trapping exits, before its body runs.
    #[must_use]
    pub const fn trap_exit(mut self, enabled: bool) -> Self {
        self.trap_exit = enabled;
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

/// Links a process being spawned to `parent` before it can run, as
/// `spawn_link/1` does: the parent's side now, the child's at install from
/// `PendingSpawn::initial_link`. A parent that is already gone sends the child
/// `{'EXIT', Parent, noproc}`, as `link/1` to a dead process does; returns
/// whether the link was made.
pub(crate) fn link_at_spawn(dir: &PidSlotDirectory, parent: RawWord, child: RawWord) -> bool {
    use dreamvm_core_actor::SignalEnvelope;
    if dir.send_signal(parent, SignalEnvelope::Link { from: child }) {
        return true;
    }
    let _ = dir.send_signal(
        child,
        SignalEnvelope::Exit {
            from: parent,
            reason: DetachedTerm::immediate(RawWord::atom(dir.atom_noproc)),
            linked: true,
            direct_kill: false,
            seq_token: None,
        },
    );
    false
}

impl CoreNode {
    /// Returns the underlying `PidSlotDirectory` for VM-level diagnostic tests and snapshots.
    #[doc(hidden)]
    #[must_use]
    pub fn inner_dir_for_diagnostics(&self) -> &Arc<PidSlotDirectory> {
        &self.inner.dir
    }

    /// The BEAM code server as of its latest change, or `None` before the pool starts.
    #[cfg(feature = "beam-core")]
    pub(crate) fn current_code_server(&self) -> Option<Arc<CodeServer>> {
        self.inner.current_code_server()
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn current_code_server_view(&self) -> Option<dreamvm_core_exec::CodeServerView> {
        self.inner.current_code_server_view()
    }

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
    #[cfg(feature = "beam-core")]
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
    ///
    /// Returns `None` if `name` is unregistered or currently bound to an open port
    /// rather than a process.
    #[must_use]
    pub fn whereis(&self, name: &str) -> Option<CoreProcessHandle> {
        let atom_id = lookup_atom_existing(&self.inner.atoms, name)?;
        let raw_pid = self.inner.dir.whereis_name(atom_id)?;
        raw_pid.as_pid()?;
        Some(CoreProcessHandle {
            raw_pid,
            node: self.clone(),
        })
    }

    pub(crate) fn handle_for_raw(&self, raw_pid: RawWord) -> CoreProcessHandle {
        CoreProcessHandle {
            raw_pid,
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

    /// Sends a typed `BeamEncode` message to `target`.
    pub fn send<M: NifBeamEncode>(
        &self,
        target: impl Into<ProcessDest>,
        msg: &M,
    ) -> Result<(), SendError> {
        let route = self.inner.send_route(&target.into())?;
        self.send_routed(route, msg)
    }

    /// Sends `msg` from the host along `route`.
    pub(crate) fn send_routed<M: NifBeamEncode>(
        &self,
        route: SendRoute,
        msg: &M,
    ) -> Result<(), SendError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(SendError::VmStopped);
        }
        self.inner.deliver(
            RawWord::nil(),
            route,
            || self.inner.encode_detached(msg).map_err(SendError::Encode),
            |to, payload| self.inner.send_detached(local_pid(to), payload),
        )
    }

    /// Sends an OTP `$gen_cast` (`{'$gen_cast', Msg}`) to `target`.
    pub fn cast<M: NifBeamEncode>(
        &self,
        target: impl Into<ProcessDest>,
        msg: &M,
    ) -> Result<(), SendError> {
        let route = self.inner.send_route(&target.into())?;
        self.cast_routed(route, msg)
    }

    /// Sends `{'$gen_cast', Msg}` from the host along `route`.
    pub(crate) fn cast_routed<M: NifBeamEncode>(
        &self,
        route: SendRoute,
        msg: &M,
    ) -> Result<(), SendError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(SendError::VmStopped);
        }
        let encode = || {
            let mut temp = RegionOwner::with_capacity(16, 8);
            let msg_w = self
                .inner
                .encode_on(msg, &mut temp)
                .map_err(SendError::Encode)?;
            let cast_atom = self.inner.atoms.intern("$gen_cast");
            temp.reserve_young(3);
            let idx = temp.young_top;
            temp.young[idx] = RawWord::tuple_header(2);
            temp.young[idx + 1] = RawWord::atom(cast_atom);
            temp.young[idx + 2] = msg_w;
            temp.young_top = idx + 3;
            let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
            Ok(DetachedTerm::from_owner(&mut temp, tup))
        };
        self.inner
            .deliver(RawWord::nil(), route, encode, |to, payload| {
                self.inner.send_detached(local_pid(to), payload)
            })
    }

    /// Answers a [`CoreDeferredReply`] from any off-scheduler task or thread,
    /// routing through the caller's one-shot alias when present so timed-out
    /// callers never receive stale mailbox messages.
    ///
    /// # Errors
    ///
    /// Returns `Err(Box::new((deferred, error)))` when the VM is stopped or
    /// `reply` fails `BeamEncode`, returning the unconsumed token so the caller
    /// retains custody.
    pub fn reply_deferred<R: NifBeamEncode>(
        &self,
        deferred: CoreDeferredReply,
        reply: &R,
    ) -> Result<(), Box<(CoreDeferredReply, SendError)>> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(Box::new((deferred, SendError::VmStopped)));
        }
        let mut temp = RegionOwner::with_capacity(16, 8);
        let reply_w = match self.inner.encode_on(reply, &mut temp) {
            Ok(w) => w,
            Err(err) => return Err(Box::new((deferred, SendError::Encode(err)))),
        };
        let det = deferred.from.reply_term(&mut temp, reply_w);
        match deferred.from.reply_route() {
            Some(GenReplyRoute::Alias(ref_id)) => {
                let _ = self.inner.dir.send_alias_reply(RawWord::nil(), ref_id, det);
                Ok(())
            }
            Some(GenReplyRoute::Pid(pid)) => self
                .inner
                .send_detached(pid, det)
                .map_err(|err| Box::new((deferred, err))),
            None => Ok(()),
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
                seq_token: None,
            },
        )
    }

    /// Returns the shared live slice-budget handle for this VM.
    #[inline]
    #[must_use]
    pub fn slice_budget_handle(&self) -> SliceBudgetHandle {
        self.inner.slice_budget.clone()
    }

    /// Returns the active preemption slice policy for this VM.
    #[inline]
    #[must_use]
    pub fn slice_policy(&self) -> SlicePolicy {
        self.inner.slice_budget.policy()
    }

    /// Returns the preemptive slice reduction budget, or `None` when cooperative scheduling is active.
    #[inline]
    #[must_use]
    pub fn slice_reductions(&self) -> Option<NonZeroU32> {
        match self.slice_policy() {
            SlicePolicy::Preemptive(n) => Some(n),
            SlicePolicy::Cooperative => None,
        }
    }

    /// Dynamically updates the preemptive slice reduction budget for subsequent scheduler turns.
    pub fn set_slice_reductions(&self, reds: NonZeroU32) -> Result<(), SlicePolicyError> {
        self.set_slice_policy(SlicePolicy::Preemptive(reds))
    }

    /// Dynamically updates the scheduler slice policy (`Preemptive(N)` or `Cooperative`).
    ///
    /// # Errors
    ///
    /// Returns [`SlicePolicyError::VmStopped`] after the VM stopped, and
    /// [`SlicePolicyError::AttachedHost`] on a host attached with
    /// [`CoreVm::attach`], whose schedulers another runtime owns.
    pub fn set_slice_policy(&self, policy: SlicePolicy) -> Result<(), SlicePolicyError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(SlicePolicyError::VmStopped);
        }
        if self.inner.attached {
            return Err(SlicePolicyError::AttachedHost);
        }
        self.inner.slice_budget.store_policy(policy);
        #[cfg(feature = "beam-core")]
        if let CorePoolBackend::Beam(pool) = &self.inner.backend
            && let Some(p) = pool
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
        {
            let factory = (self.inner.slice_budget.load_turn_budget()
                != self.inner.initial_beam_slice_budget)
                .then(|| {
                    crate::core_vm::make_live_interp_beam_factory(
                        self.inner.slice_budget.clone(),
                        self.inner.initial_beam_slice_budget,
                    )
                });
            p.set_custom_beam_factory(factory);
        }
        Ok(())
    }
}

struct BirthMonitorOutcomeState {
    outcome: Option<OwnedTerm>,
    closed: bool,
    next_waiter_id: u64,
    wakers: Vec<(u64, core::task::Waker)>,
}

pub(crate) struct BirthMonitorSharedState {
    state: Mutex<BirthMonitorOutcomeState>,
    cvar: std::sync::Condvar,
}

fn wake_birth_waiters(wakers: Vec<(u64, core::task::Waker)>) {
    for (_, w) in wakers {
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| w.wake()))
            && let Err(nested) = catch_unwind(AssertUnwindSafe(move || drop(payload)))
        {
            core::mem::forget(nested);
        }
    }
}

impl BirthMonitorSharedState {
    fn publish_outcome(&self, reason: OwnedTerm) {
        let wakers = {
            let mut g = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.outcome = Some(reason);
            core::mem::take(&mut g.wakers)
        };
        self.cvar.notify_all();
        wake_birth_waiters(wakers);
    }

    fn mark_closed(&self) {
        let wakers = {
            let mut g = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            g.closed = true;
            core::mem::take(&mut g.wakers)
        };
        self.cvar.notify_all();
        wake_birth_waiters(wakers);
    }
}

fn wait_birth_monitor_blocking(
    state: &BirthMonitorSharedState,
    inner: &CoreNodeInner,
    deadline: Option<Instant>,
    cancel: Option<&AtomicBool>,
) -> Result<OwnedTerm, WaitError> {
    let mut guard = state
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    loop {
        if let Some(reason) = guard.outcome.clone() {
            return Ok(reason);
        }
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            return Err(WaitError::VmStopped);
        }
        if guard.closed || inner.stopped.load(Ordering::Acquire) {
            return Err(inner.closed_wait_error());
        }
        let slice = match deadline {
            Some(dl) => {
                let now = Instant::now();
                if now >= dl {
                    return Err(WaitError::Timeout);
                }
                (dl - now).min(Duration::from_millis(25))
            }
            None => Duration::from_millis(25),
        };
        let (next_guard, _) = state
            .cvar
            .wait_timeout(guard, slice)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard = next_guard;
    }
}

pub(crate) struct BirthMonitorWatcher {
    obs_pid: RawWord,
    mon_ref: u64,
    state: Arc<BirthMonitorSharedState>,
    inner: Arc<CoreNodeInner>,
}

impl dreamvm_core_actor::BirthWatcher for BirthMonitorWatcher {
    fn cancel(self) {
        self.state.mark_closed();
        let _ = self.inner.dir.send_signal(
            self.obs_pid,
            dreamvm_core_actor::SignalEnvelope::Message {
                from: self.obs_pid,
                payload: DetachedTerm::immediate(RawWord::atom(dreamvm_core_word::ATOM_OK)),
            },
        );
    }
}

impl BirthMonitorWatcher {
    pub(crate) fn into_receipt(self, child_raw_pid: RawWord) -> CoreBirthMonitorReceipt {
        let reference = local_erl_ref(&self.inner.node_atom, self.inner.creation(), self.mon_ref);
        let child_pid = self.inner.raw_to_erly_pid(child_raw_pid);
        CoreBirthMonitorReceipt {
            child_raw_pid,
            child_pid,
            obs_pid: self.obs_pid,
            mon_ref: self.mon_ref,
            reference,
            state: self.state,
            inner: self.inner,
        }
    }
}

/// Atomic birth-monitor receipt registered in `PendingSpawn::initial_monitor`
/// **before** the spawned child's first turn can execute.
///
/// Even if the child exits on its very first microsecond turn before the spawn
/// call returns to the caller, [`Self::wait`] and [`Self::wait_blocking`] observe
/// the exact `'DOWN'` exit reason (`0` `noproc` race). Dropping this receipt
/// demonitors cleanly without sending an exit signal to the child.
pub struct CoreBirthMonitorReceipt {
    child_raw_pid: RawWord,
    child_pid: ErlPid,
    obs_pid: RawWord,
    mon_ref: u64,
    reference: erly_symbols::Ref,
    state: Arc<BirthMonitorSharedState>,
    inner: Arc<CoreNodeInner>,
}

impl std::fmt::Debug for CoreBirthMonitorReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreBirthMonitorReceipt")
            .field("pid", &self.child_pid)
            .field("monitor_ref", &self.reference)
            .finish()
    }
}

impl Drop for CoreBirthMonitorReceipt {
    fn drop(&mut self) {
        let resolved = self
            .state
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .outcome
            .is_some();
        if !resolved {
            self.state.mark_closed();
            let _ = self.inner.dir.send_signal(
                self.child_raw_pid,
                dreamvm_core_actor::SignalEnvelope::Demonitor {
                    observer: self.obs_pid,
                    monitor_ref: self.mon_ref,
                },
            );
            let _ = self.inner.dir.send_signal(
                self.obs_pid,
                dreamvm_core_actor::SignalEnvelope::Message {
                    from: self.obs_pid,
                    payload: DetachedTerm::immediate(RawWord::atom(dreamvm_core_word::ATOM_OK)),
                },
            );
        }
    }
}

impl CoreBirthMonitorReceipt {
    /// Canonical [`Pid`](erly_symbols::Pid) of the monitored child process.
    #[inline]
    #[must_use]
    pub const fn pid(&self) -> &ErlPid {
        &self.child_pid
    }

    /// Immediate `RawWord` PID of the monitored child process.
    #[inline]
    #[must_use]
    pub const fn raw_pid(&self) -> RawWord {
        self.child_raw_pid
    }

    /// Monitor [`Ref`](erly_symbols::Ref) registered at birth.
    #[inline]
    #[must_use]
    pub const fn monitor_ref(&self) -> &erly_symbols::Ref {
        &self.reference
    }

    /// Awaits the child's `'DOWN'` exit reason asynchronously without blocking OS threads.
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::VmStopped`] if the VM stops before the `'DOWN'` arrives.
    pub async fn wait(&self) -> Result<OwnedTerm, WaitError> {
        struct BirthMonitorWaitFuture<'a> {
            receipt: &'a CoreBirthMonitorReceipt,
            waiter_id: Option<u64>,
        }
        impl Drop for BirthMonitorWaitFuture<'_> {
            fn drop(&mut self) {
                if let Some(id) = self.waiter_id.take() {
                    let removed = {
                        let mut g = self
                            .receipt
                            .state
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        g.wakers
                            .iter()
                            .position(|(wid, _)| *wid == id)
                            .map(|pos| g.wakers.swap_remove(pos))
                    };
                    drop(removed);
                }
            }
        }
        impl Future for BirthMonitorWaitFuture<'_> {
            type Output = Result<OwnedTerm, WaitError>;

            fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
                let (result, dropped_waker) = {
                    let mut g = self
                        .receipt
                        .state
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(reason) = g.outcome.clone() {
                        let removed = self.waiter_id.take().and_then(|id| {
                            g.wakers
                                .iter()
                                .position(|(wid, _)| *wid == id)
                                .map(|pos| g.wakers.swap_remove(pos))
                        });
                        (Poll::Ready(Ok(reason)), removed.map(|(_, w)| w))
                    } else if g.closed || self.receipt.inner.stopped.load(Ordering::Acquire) {
                        let removed = self.waiter_id.take().and_then(|id| {
                            g.wakers
                                .iter()
                                .position(|(wid, _)| *wid == id)
                                .map(|pos| g.wakers.swap_remove(pos))
                        });
                        (
                            Poll::Ready(Err(self.receipt.inner.closed_wait_error())),
                            removed.map(|(_, w)| w),
                        )
                    } else if let Some(id) = self.waiter_id {
                        let replaced = if let Some((_, existing)) =
                            g.wakers.iter_mut().find(|(wid, _)| *wid == id)
                        {
                            if existing.will_wake(cx.waker()) {
                                None
                            } else {
                                Some(core::mem::replace(existing, cx.waker().clone()))
                            }
                        } else {
                            g.wakers.push((id, cx.waker().clone()));
                            None
                        };
                        (Poll::Pending, replaced)
                    } else {
                        let id = g.next_waiter_id;
                        g.next_waiter_id = g.next_waiter_id.wrapping_add(1);
                        self.waiter_id = Some(id);
                        g.wakers.push((id, cx.waker().clone()));
                        (Poll::Pending, None)
                    }
                };
                drop(dropped_waker);
                result
            }
        }
        BirthMonitorWaitFuture {
            receipt: self,
            waiter_id: None,
        }
        .await
    }

    /// Awaits the child's `'DOWN'` exit reason up to `timeout`.
    ///
    /// If the deadline elapses while the child is still running, returns
    /// [`WaitError::Timeout`] and leaves the monitor active (and the child running).
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::Timeout`] on deadline expiry or [`WaitError::VmStopped`] on shutdown.
    pub async fn wait_timeout(&self, timeout: Duration) -> Result<OwnedTerm, WaitError> {
        if let Some(reason) = self
            .state
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .outcome
            .clone()
        {
            return Ok(reason);
        }
        #[cfg(feature = "tokio")]
        {
            let sleep = {
                let _guard = self.inner.tokio.enter();
                tokio::time::sleep(timeout)
            };
            tokio::pin!(sleep);
            let wait = self.wait();
            tokio::pin!(wait);
            let inner_tokio = self.inner.tokio.clone();
            let outcome = std::future::poll_fn(|cx| {
                if let Poll::Ready(res) = wait.as_mut().poll(cx) {
                    return Poll::Ready(Ok(res));
                }
                let _guard = inner_tokio.enter();
                if let Poll::Ready(()) = sleep.as_mut().poll(cx) {
                    return Poll::Ready(Err(()));
                }
                Poll::Pending
            })
            .await;
            match outcome {
                Ok(res) => res,
                Err(()) => {
                    if let Some(reason) = self
                        .state
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .outcome
                        .clone()
                    {
                        Ok(reason)
                    } else {
                        Err(WaitError::Timeout)
                    }
                }
            }
        }
        #[cfg(not(feature = "tokio"))]
        {
            if timeout.is_zero() {
                let g = self
                    .state
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(reason) = g.outcome.clone() {
                    return Ok(reason);
                }
                if g.closed || self.inner.stopped.load(Ordering::Acquire) {
                    return Err(self.inner.closed_wait_error());
                }
                return Err(WaitError::Timeout);
            }
            let deadline = dreamvm_core_actor::instant_after(timeout);
            let state = Arc::clone(&self.state);
            let inner = Arc::clone(&self.inner);
            let cancel = Arc::new(AtomicBool::new(false));
            let cancel_cb = Arc::clone(&cancel);
            let state_cb = Arc::clone(&state);
            crate::oneshot::spawn_blocking_cancellable(
                move || {
                    cancel_cb.store(true, Ordering::Release);
                    let _g = state_cb
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state_cb.cvar.notify_all();
                },
                move || wait_birth_monitor_blocking(&state, &inner, Some(deadline), Some(&cancel)),
            )
            .await
            .map_err(WaitError::from_spawn_blocking)?
        }
    }

    /// Blocking twin of [`Self::wait`].
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::VmStopped`] if the VM stops before the `'DOWN'` arrives.
    pub fn wait_blocking(&self) -> Result<OwnedTerm, WaitError> {
        wait_birth_monitor_blocking(&self.state, &self.inner, None, None)
    }

    /// Blocking twin of [`Self::wait_timeout`].
    ///
    /// # Errors
    ///
    /// Returns [`WaitError::Timeout`] on deadline expiry or [`WaitError::VmStopped`] on shutdown.
    pub fn wait_timeout_blocking(&self, timeout: Duration) -> Result<OwnedTerm, WaitError> {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        wait_birth_monitor_blocking(&self.state, &self.inner, Some(deadline), None)
    }
}

struct BirthObserverCloseGuard(Arc<BirthMonitorSharedState>);
impl Drop for BirthObserverCloseGuard {
    fn drop(&mut self) {
        self.0.mark_closed();
    }
}

fn make_birth_observer_home(
    obs_pid: RawWord,
    mon_ref: u64,
    origin_slot: u16,
    account: dreamvm_alloc::NativeAccount,
    state_bg: Arc<BirthMonitorSharedState>,
    inner_bg: Arc<CoreNodeInner>,
) -> AsyncFutureHome {
    // Arm the close guard before constructing the future so dropping an
    // unpolled observer still closes the receipt and wakes pending waiters.
    let close_guard = BirthObserverCloseGuard(Arc::clone(&state_bg));
    let dir = Arc::clone(&inner_bg.dir);
    AsyncFutureHome::new(obs_pid, dir, move |handle| {
        let _init_acct = dreamvm_alloc::enter_origin_slot(origin_slot);
        let cpid = CorePid::from_raw(handle.pid()).unwrap_or_else(|| CorePid::new(0, 1));
        let drop_guard = OwnerDownOnDrop {
            owners: Arc::clone(&inner_bg.owners),
            pid: cpid,
            _account: account,
        };
        #[cfg(feature = "tokio")]
        let tokio = inner_bg.tokio.clone();
        EnterTokio {
            #[cfg(feature = "tokio")]
            handle: tokio,
            origin_slot,
            owner: None,
            future: Box::pin(async move {
                let _keep = drop_guard;
                let _close_guard = close_guard;
                let mut heap = RegionOwner::with_capacity(32, 32);
                loop {
                    let msg_det = handle.recv().await;
                    if msg_det.as_atom() == Some(dreamvm_core_word::ATOM_OK) {
                        return RawWord::atom(dreamvm_core_word::ATOM_NORMAL);
                    }
                    if let Some(reason) = match_down_msg(&mut heap, &msg_det, mon_ref) {
                        let owned = inner_bg.owned_term(&reason);
                        state_bg.publish_outcome(owned);
                        return RawWord::atom(dreamvm_core_word::ATOM_NORMAL);
                    }
                }
            }),
        }
    })
}

impl CoreNode {
    pub(crate) fn prepare_birth_monitor(
        &self,
    ) -> Result<(dreamvm_core_actor::MonitorEntry, BirthMonitorWatcher), CoreSpawnError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CoreSpawnError::VmStopped);
        }
        let dir = &self.inner.dir;
        let (obs_sched, obs_pid, obs_slot) = self
            .inner
            .reserve_pid()
            .ok_or(CoreSpawnError::ProcessLimitReached)?;
        let custody = SpawnCustody::new(PidReservationGuard::new(dir, obs_pid));
        let mon_ref = alloc_kernel_ref_id();
        let state = Arc::new(BirthMonitorSharedState {
            state: Mutex::new(BirthMonitorOutcomeState {
                outcome: None,
                closed: false,
                next_waiter_id: 0,
                wakers: Vec::new(),
            }),
            cvar: std::sync::Condvar::new(),
        });
        if !self.inner.register_birth_waiter(obs_pid, &state) {
            return Err(CoreSpawnError::VmStopped);
        }
        let state_bg = Arc::clone(&state);
        let inner_bg = Arc::clone(&self.inner);
        let cohort = self.inner.atoms.intern("birth_monitor");
        let (origin_slot, account) = self.inner.lease_native_account(obs_pid, cohort);
        if let Some(slot) = dir.slot_for_pid(obs_pid) {
            slot.set_initial_call(
                self.inner.atoms.intern("dreamvm_native"),
                self.inner.atoms.intern("birth_monitor"),
                1,
            );
        }
        let home =
            make_birth_observer_home(obs_pid, mon_ref, origin_slot, account, state_bg, inner_bg);
        let spawn = PendingSpawn {
            pid: obs_pid,
            slot_idx: obs_slot,
            target: SpawnTarget::RustFuture(Box::new(home)),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 64,
            old_cap: 64,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        };
        dir.shards[obs_sched as usize].enqueue_spawn_with_custody(spawn, custody);
        Ok((
            dreamvm_core_actor::MonitorEntry::pid(mon_ref, obs_pid),
            BirthMonitorWatcher {
                obs_pid,
                mon_ref,
                state,
                inner: Arc::clone(&self.inner),
            },
        ))
    }
}

impl CoreNode {
    /// Spawns any [`CoreProcessSpec`] (`async_fn`, `thread`, or `fiber`) on this VM.
    pub fn spawn_process(
        &self,
        spec: CoreProcessSpec,
    ) -> Result<CoreProcessHandle, CoreSpawnError> {
        self.spawn_process_with_birth_monitor(spec, None)
            .map(|(handle, _)| handle)
    }

    /// Spawns any [`CoreProcessSpec`] with an atomic [`CoreBirthMonitorReceipt`] installed
    /// before the child's first turn can execute (`0` `noproc` race on sub-microsecond exits).
    pub fn spawn_process_monitored(
        &self,
        spec: CoreProcessSpec,
    ) -> Result<(CoreProcessHandle, CoreBirthMonitorReceipt), CoreSpawnError> {
        let birth_monitor = self.prepare_birth_monitor()?;
        let (handle, watcher) = self.spawn_process_with_birth_monitor(spec, Some(birth_monitor))?;
        let watcher = watcher.expect("a committed spawn returns its birth watcher");
        let raw_pid = handle.raw_pid();
        Ok((handle, watcher.into_receipt(raw_pid)))
    }

    /// Spawns `spec`, observed from birth by `birth_monitor`. A failed or unwinding spawn
    /// cancels the watcher and joins a thread home's thread before its body has run.
    fn spawn_process_with_birth_monitor(
        &self,
        spec: CoreProcessSpec,
        birth_monitor: Option<(dreamvm_core_actor::MonitorEntry, BirthMonitorWatcher)>,
    ) -> Result<(CoreProcessHandle, Option<BirthMonitorWatcher>), CoreSpawnError> {
        let (initial_monitor, watcher) = birth_monitor.unzip();
        let dir = &self.inner.dir;
        let reserved = if self.inner.stopped.load(Ordering::Acquire) {
            Err(CoreSpawnError::VmStopped)
        } else {
            // OTP checks the process limit before any other spawn resource.
            self.inner
                .reserve_pid()
                .ok_or(CoreSpawnError::ProcessLimitReached)
        };
        let (sched_id, raw_pid, slot_idx) = match reserved {
            Ok(reserved) => reserved,
            Err(error) => {
                if let Some(watcher) = watcher {
                    dreamvm_core_actor::BirthWatcher::cancel(watcher);
                }
                return Err(error);
            }
        };
        let mut custody =
            SpawnCustody::with_birth_watcher(PidReservationGuard::new(dir, raw_pid), watcher);
        // The name exists before the body runs, as `proc_lib` registers before `init`.
        if let Some(name) = spec.registered_name {
            let registered =
                name != "undefined" && dir.register_name(self.inner.atoms.intern(&name), raw_pid);
            if !registered {
                return Err(CoreSpawnError::NameRegistrationFailed(name));
            }
        }

        let (target, young_cap, old_cap, init_mod, init_fun, init_arity) = match spec.kind {
            CoreProcessSpecKind::Async(factory) => {
                let cohort = self.inner.atoms.intern("async_task");
                let (origin_slot, account) = self.inner.lease_native_account(raw_pid, cohort);
                let inner = Arc::clone(&self.inner);
                let home = AsyncFutureHome::new(raw_pid, Arc::clone(dir), move |handle| {
                    let _init_acct = dreamvm_alloc::enter_origin_slot(origin_slot);
                    let cpid =
                        CorePid::from_raw(handle.pid()).unwrap_or_else(|| CorePid::new(0, 1));
                    let owner = inner.owners.owner_for(cpid);
                    let poll_owner = owner.clone();
                    let drop_guard = OwnerDownOnDrop {
                        owners: Arc::clone(&inner.owners),
                        pid: cpid,
                        _account: account,
                    };
                    #[cfg(feature = "tokio")]
                    let tokio = inner.tokio.clone();
                    let ctx = CoreAsyncCtx {
                        handle,
                        inner,
                        owner,
                    };
                    EnterTokio {
                        #[cfg(feature = "tokio")]
                        handle: tokio,
                        origin_slot,
                        owner: Some(poll_owner),
                        future: Box::pin(async move {
                            let _keep = drop_guard;
                            factory(ctx).await
                        }),
                    }
                });
                (
                    SpawnTarget::RustFuture(Box::new(home)),
                    256,
                    256,
                    "dreamvm_native",
                    "async_task",
                    0,
                )
            }
            CoreProcessSpecKind::Thread { body, finalizer } => {
                let cohort = self.inner.atoms.intern("thread");
                let (origin_slot, account) = self.inner.lease_native_account(raw_pid, cohort);
                let handle = self.start_thread_home(
                    &mut custody,
                    raw_pid,
                    origin_slot,
                    account,
                    body,
                    finalizer,
                )?;
                (
                    SpawnTarget::RustThread(handle),
                    128,
                    128,
                    "dreamvm_native",
                    "thread",
                    0,
                )
            }
            CoreProcessSpecKind::Fiber(coro_builder) => {
                let cohort = self.inner.atoms.intern("fiber");
                let (origin_slot, account) = self.inner.lease_native_account(raw_pid, cohort);
                let cpid = CorePid::from_raw(raw_pid).unwrap_or_else(|| CorePid::new(0, 1));
                let owner = self.inner.owners.owner_for(cpid);
                let drop_guard = OwnerDownOnDrop {
                    owners: Arc::clone(&self.inner.owners),
                    pid: cpid,
                    _account: account,
                };
                struct BoxedCoro {
                    _guard: OwnerDownOnDrop,
                    owner: CoreResourceOwner,
                    origin_slot: u16,
                    inner: Box<dyn FiberCoroutine>,
                }
                impl FiberCoroutine for BoxedCoro {
                    fn resume(&mut self, ctx: &mut FiberCtx<'_>) -> FiberStep {
                        let _acct = dreamvm_alloc::enter_origin_slot(self.origin_slot);
                        dreamvm_resources::core_resource::with_core_resource_owner(
                            self.owner.clone(),
                            || self.inner.resume(ctx),
                        )
                    }
                    fn pinned_roots_mut(&mut self) -> &mut [RawWord] {
                        self.inner.pinned_roots_mut()
                    }
                }
                let inner_coro = {
                    let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
                    dreamvm_resources::core_resource::with_core_resource_owner(
                        owner.clone(),
                        || coro_builder(Arc::clone(&self.inner)),
                    )?
                };
                let coro = BoxedCoro {
                    _guard: drop_guard,
                    owner,
                    origin_slot,
                    inner: inner_coro,
                };
                (
                    SpawnTarget::RustFiber(Box::new(coro)),
                    64,
                    128,
                    "dreamvm_fiber",
                    "boot",
                    1,
                )
            }
        };
        let (init_mod, init_fun, init_arity) = spec
            .initial_call
            .unwrap_or((init_mod, init_fun, init_arity));
        if let Some(slot) = dir.slot_for_pid(raw_pid) {
            slot.set_initial_call(
                self.inner.atoms.intern(init_mod),
                self.inner.atoms.intern(init_fun),
                init_arity,
            );
        }
        let initial_link = spec
            .initial_link
            .and_then(|parent| link_at_spawn(dir, parent, raw_pid).then_some(parent));
        let spawn = PendingSpawn {
            pid: raw_pid,
            slot_idx,
            target,
            initial_link,
            initial_remote_link: None,
            initial_monitor,
            young_cap,
            old_cap,
            mem_opts: SpawnMemOpts {
                trap_exit: spec.trap_exit,
                ..SpawnMemOpts::default()
            },
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        };
        let watcher = dir.shards[sched_id as usize].enqueue_spawn_with_custody(spawn, custody);

        let handle = CoreProcessHandle {
            raw_pid,
            node: self.clone(),
        };
        Ok((handle, watcher))
    }

    /// Admits the OS thread for thread home `pid`, which is reserved but not
    /// yet installed, and hands it to `custody`: `body` runs once the process is
    /// queued, or never. The ceiling permit is released only after the thread
    /// drains idle, so a saturated pool refuses rather than queues.
    fn start_thread_home<'a>(
        &'a self,
        custody: &mut SpawnCustody<'a, BirthMonitorWatcher>,
        pid: RawWord,
        origin_slot: u16,
        account: dreamvm_alloc::NativeAccount,
        body: ThreadBodyFn,
        finalizer: Option<ThreadFinalizerFn>,
    ) -> Result<Box<dreamvm_core_actor::ThreadHomeHandle>, CoreSpawnError> {
        let mut permit = self
            .inner
            .thread_pool
            .acquire_timeout(self.inner.thread_acquire_timeout)
            .ok_or(CoreSpawnError::ThreadPoolExhausted)?;
        // After the permit, whose wait must not hold up a stop.
        let handoff = self
            .inner
            .thread_home_handoffs
            .begin()
            .ok_or(CoreSpawnError::VmStopped)?;
        let bridge = Arc::new(ThreadBridge::new());
        let handle = Box::new(dreamvm_core_actor::ThreadHomeHandle::new(Arc::clone(
            &bridge,
        )));
        let act_id = bridge.activation_id;
        let wake_dir = Arc::clone(&self.inner.dir);
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = wake_dir.send_signal(
                pid,
                dreamvm_core_actor::SignalEnvelope::WakeActivation {
                    activation_id: act_id,
                },
            );
        });
        let inner = Arc::clone(&self.inner);
        let thread_bridge = Arc::clone(&bridge);
        let gate = dreamvm_core_actor::ThreadStartGate::new();
        let thread_gate = gate.clone();
        let join = std::thread::Builder::new()
            .name(format!("dream-thread-home-{}", pid.0))
            .spawn(move || {
                let _thread_home_guard = ActiveThreadHomeGuard::enter(inner.vm_id);
                dreamvm_alloc::use_thread_caches();
                #[cfg(feature = "tokio")]
                let _tokio = inner.tokio.enter();
                let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
                if !thread_gate.wait_to_start() {
                    return;
                }
                let mut tctx = ThreadCtx::new(pid, Arc::clone(&thread_bridge), wake);
                let cpid = CorePid::from_raw(pid).unwrap_or_else(|| CorePid::new(0, 1));
                let owner_handle = inner.owners.owner_for(cpid);
                let owner_down = OwnerDownOnDrop {
                    owners: Arc::clone(&inner.owners),
                    pid: cpid,
                    _account: account,
                };
                let mut ctx = CoreThreadCtx {
                    raw_ctx: &mut tctx,
                    inner: Arc::clone(&inner),
                    owner: owner_handle.clone(),
                };
                let ran = catch_unwind(AssertUnwindSafe(|| {
                    let _caught = CaughtDispatch::new();
                    dreamvm_resources::core_resource::with_core_resource_owner(owner_handle, || {
                        body(&mut ctx)
                    })
                }));
                drop(ctx);
                let result = ran.unwrap_or_else(|payload| {
                    Err(rust_panic_exit_reason(
                        &mut tctx.local_heap,
                        &inner.atoms,
                        &*payload,
                    ))
                });
                drop(owner_down);
                // The thread's heap goes before the permit is released.
                drop(tctx);
                if let Some(finalizer) = finalizer {
                    let _ = catch_unwind(AssertUnwindSafe(finalizer));
                }
                thread_bridge.push_from_thread(match result {
                    Ok(value) => ThreadOutboundEffect::FinishedOk(value),
                    Err(reason) => ThreadOutboundEffect::FinishedExit(reason),
                });
                thread_bridge
                    .drain_idle_completed
                    .store(true, Ordering::Release);
                permit.release_on_drain_idle();
                let _ = inner.dir.send_signal(
                    pid,
                    dreamvm_core_actor::SignalEnvelope::WakeActivation {
                        activation_id: act_id,
                    },
                );
            })
            .map_err(|err| CoreSpawnError::ThreadSpawnFailed {
                kind: err.kind(),
                message: err.to_string(),
            })?;
        custody.hold_thread(gate, join, move |join| {
            self.inner.retain_thread_home(join, handoff);
        });
        Ok(handle)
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
            .reserve_pid()
            .ok_or(CoreSpawnError::ProcessLimitReached)?;
        let pid_guard = PidReservationGuard::new(&self.inner.dir, raw_pid);
        let cohort = self.inner.atoms.intern("dreamvm_native_service");
        let (origin_slot, account) = self.inner.lease_native_account(raw_pid, cohort);
        let cpid = CorePid::from_raw(raw_pid).unwrap_or_else(|| CorePid::new(0, 1));
        // Armed before `run_init` so any pre-publication rejection, name collision,
        // or unwind retires the PID-keyed resource lease along with the PID slot.
        let owner_guard = OwnerDownOnDrop {
            owners: Arc::clone(&self.inner.owners),
            pid: cpid,
            _account: account,
        };
        let mut adapter = {
            let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
            CoreTypedServiceAdapter::new(state, Arc::clone(&self.inner))
        };
        let init_res = {
            let _acct = dreamvm_alloc::enter_origin_slot(origin_slot);
            adapter.run_init(raw_pid)
        };
        if let Err(reason) = init_res {
            return Err(CoreSpawnError::InitFailed(reason));
        }

        if let Some(reg_name) = name {
            let name_atom = self.inner.atoms.intern(reg_name);
            if !self.inner.dir.register_name(name_atom, raw_pid) {
                return Err(CoreSpawnError::NameRegistrationFailed(reg_name.to_owned()));
            }
        }

        struct GuardedSvc {
            // `_guard` MUST precede `inner` so `OwnerDownOnDrop` fires while `inner`'s
            // `CoreResource` handles are still alive!
            _guard: OwnerDownOnDrop,
            inner: Box<dyn ServiceHomeObj>,
        }
        impl ServiceHomeObj for GuardedSvc {
            fn has_pending_work(&self) -> bool {
                self.inner.has_pending_work()
            }

            fn step_pending(
                &mut self,
                self_pid: RawWord,
                heap: &mut RegionOwner,
                outbound: &mut Vec<(RawWord, DetachedTerm)>,
                alias_outbound: &mut Vec<(u64, DetachedTerm)>,
            ) -> Option<dreamvm_core_actor::ServiceTurnStep> {
                self.inner
                    .step_pending(self_pid, heap, outbound, alias_outbound)
            }

            fn accepts_message(&self, heap: &RegionOwner, msg: RawWord) -> bool {
                self.inner.accepts_message(heap, msg)
            }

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

            fn take_flushed_monitors(&mut self) -> Vec<u64> {
                self.inner.take_flushed_monitors()
            }

            fn take_send_names(&mut self) -> Vec<(usize, u32)> {
                self.inner.take_send_names()
            }

            fn trap_exit(&self) -> bool {
                self.inner.trap_exit()
            }

            fn set_sensitive_hint(&mut self, sensitive: bool) {
                self.inner.set_sensitive_hint(sensitive);
            }

            fn inspect_crash_summary(&self, sensitive: bool) -> Option<String> {
                self.inner.inspect_crash_summary(sensitive)
            }
        }

        let svc_box: Box<dyn ServiceHomeObj> = Box::new(GuardedSvc {
            inner: Box::new(adapter),
            _guard: owner_guard,
        });

        if let Some(slot) = self.inner.dir.slot_for_pid(raw_pid) {
            slot.set_initial_call(
                self.inner.atoms.intern("dreamvm_native_service"),
                self.inner.atoms.intern("init"),
                1,
            );
        }
        let spawn = dreamvm_core_actor::PendingSpawn {
            pid: raw_pid,
            slot_idx,
            target: dreamvm_core_actor::SpawnTarget::RustService(svc_box),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: dreamvm_core_actor::SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        };
        self.inner.dir.shards[sched_id as usize]
            .enqueue_spawn_with_custody(spawn, SpawnCustody::new(pid_guard));

        Ok(CoreProcessHandle {
            raw_pid,
            node: self.clone(),
        })
    }

    /// Runs `body` on the caller's executor as a real process: its context has
    /// this process's pid, mailbox, process dictionary, and resource owner,
    /// while the scheduler only runs the commands the body issues.
    ///
    /// The process exits `normal` once the body returns, and is killed when the
    /// body panics or this future is dropped first. Its resource owner goes
    /// down in every case.
    pub async fn with_process<F, R>(&self, body: F) -> Result<R, CoreScopeError>
    where
        F: AsyncFnOnce(&CoreAsyncCtx) -> R,
    {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CoreScopeError::Spawn(CoreSpawnError::VmStopped));
        }
        let dir = &self.inner.dir;
        let (sched_id, raw_pid, slot_idx) = self
            .inner
            .reserve_pid()
            .ok_or(CoreScopeError::Spawn(CoreSpawnError::ProcessLimitReached))?;
        let custody = SpawnCustody::new(PidReservationGuard::new(dir, raw_pid));
        let cohort = self.inner.atoms.intern("with_process");
        let (origin_slot, account) = self.inner.lease_native_account(raw_pid, cohort);
        let (home, handle) = AsyncFutureHome::external(raw_pid, Arc::clone(dir));
        let cpid = CorePid::from_raw(raw_pid).unwrap_or_else(|| CorePid::new(0, 1));
        let owner_handle = self.inner.owners.owner_for(cpid);
        let _owner_down = OwnerDownOnDrop {
            owners: Arc::clone(&self.inner.owners),
            pid: cpid,
            _account: account,
        };
        let mut guard = ExternalScopeGuard {
            handle: handle.clone(),
            kill: RawWord::atom(self.inner.atoms.intern("kill")),
            finished: false,
        };
        if let Some(slot) = dir.slot_for_pid(raw_pid) {
            slot.set_initial_call(
                self.inner.atoms.intern("dreamvm_native"),
                self.inner.atoms.intern("with_process"),
                0,
            );
        }
        let spawn = PendingSpawn {
            pid: raw_pid,
            slot_idx,
            target: SpawnTarget::RustFuture(Box::new(home)),
            initial_link: None,
            initial_remote_link: None,
            initial_monitor: None,
            young_cap: 256,
            old_cap: 256,
            mem_opts: SpawnMemOpts::default(),
            group_leader: None,
            dictionary: Vec::new(),
            trace: Vec::new(),
            seq_token: None,
            spawn_reply: None,
        };
        dir.shards[sched_id as usize].enqueue_spawn_with_custody(spawn, custody);
        let ctx = CoreAsyncCtx {
            handle: handle.clone(),
            inner: Arc::clone(&self.inner),
            owner: owner_handle.clone(),
        };
        let mut body = EnterTokio {
            #[cfg(feature = "tokio")]
            handle: self.inner.tokio.clone(),
            origin_slot,
            owner: Some(owner_handle),
            future: Box::pin(body(&ctx)),
        };
        let out = core::future::poll_fn(|cx| {
            // Registered before polling, so a turn that delivers to the body
            // during this poll still wakes it.
            handle.set_external_waker(cx.waker());
            if handle.is_closed() {
                return Poll::Ready(Err(CoreScopeError::Closed));
            }
            match catch_unwind(AssertUnwindSafe(|| Pin::new(&mut body).poll(cx))) {
                Ok(Poll::Ready(out)) => Poll::Ready(Ok(out)),
                Ok(Poll::Pending) => Poll::Pending,
                Err(payload) => Poll::Ready(Err(CoreScopeError::Panicked(payload))),
            }
        })
        .await;
        // The body's future drops before the guard ends the process.
        drop(body);
        guard.finished = out.is_ok();
        drop(guard);
        out
    }

    /// Synchronous host-thread OTP `$gen_call` from a process lent to this call.
    ///
    /// Host threads only: the calling thread polls the process until the reply
    /// or `timeout`, which its own clock measures.
    pub fn call_blocking<Req, Resp>(
        &self,
        target: impl Into<ProcessDest>,
        req: &Req,
        timeout: Duration,
    ) -> Result<Resp, CallError>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let deadline = dreamvm_core_actor::instant_after(timeout);
        self.call_blocking_until(&target.into(), req, deadline)
    }

    /// [`Self::call_blocking`] until a `deadline` the caller fixed when its own
    /// work began.
    pub(crate) fn call_blocking_until<Req, Resp>(
        &self,
        target: &ProcessDest,
        req: &Req,
        deadline: Instant,
    ) -> Result<Resp, CallError>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CallError::VmStopped);
        }
        if Instant::now() >= deadline {
            return Err(CallError::Timeout);
        }
        let call = self.with_process(async move |ctx| ctx.call_until(target, req, deadline).await);
        match block_on_host_thread(call, Some(deadline)) {
            Ok(result) => result,
            Err(err) => Err(self.inner.call_scope_error(err)),
        }
    }

    /// Waits for `raw_pid` to exit, until `deadline` when one is given, and
    /// returns its exit reason; `noproc` when it is already gone.
    ///
    /// Host threads only: the calling thread polls the waiting process.
    pub(crate) fn wait_raw_until(
        &self,
        raw_pid: RawWord,
        deadline: Option<Instant>,
    ) -> Result<OwnedTerm, WaitError> {
        let wait = self.with_process(async move |ctx| {
            let mon_ref = alloc_kernel_ref_id();
            ctx.effect(ProcessEffect::Monitor {
                target: raw_pid,
                monitor_ref: mon_ref,
            });
            let mut heap = RegionOwner::with_capacity(64, 64);
            loop {
                let mut recv = core::pin::pin!(ctx.recv_raw());
                let next = core::future::poll_fn(|cx| match recv.as_mut().poll(cx) {
                    Poll::Ready(msg_det) => Poll::Ready(Some(msg_det)),
                    Poll::Pending if deadline.is_some_and(|d| Instant::now() >= d) => {
                        Poll::Ready(None)
                    }
                    Poll::Pending => Poll::Pending,
                });
                let Some(msg_det) = next.await else {
                    return Err(WaitError::Timeout);
                };
                if let Some(reason) = match_down_msg(&mut heap, &msg_det, mon_ref) {
                    return Ok(ctx.inner.owned_term(&reason));
                }
            }
        });
        match block_on_host_thread(wait, deadline) {
            Ok(result) => result,
            Err(err) => Err(self.inner.wait_scope_error(err)),
        }
    }

    /// Non-generic async OTP `$gen_call` awaiting the reply through the crate's
    /// cancellable oneshot. With the `tokio` feature the worker runs on the VM's
    /// background Tokio runtime: zero `spawn_blocking`, zero blocked OS threads,
    /// and instant cancellation cleanup when the caller's future is dropped.
    /// Without `tokio`, the call runs on a short-lived `dream-blocking` OS
    /// thread that parks between polls; dropping the caller's future signals
    /// that worker to wake and exit promptly instead.
    pub(crate) async fn call_raw_async_until(
        &self,
        dst: ProcessDest,
        req_payload: DetachedTerm,
        deadline: Instant,
    ) -> Result<DetachedTerm, CallError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CallError::VmStopped);
        }
        self.inner
            .check_dest_owner(&dst)
            .map_err(CallError::Destination)?;
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return Err(CallError::noproc());
        };
        if Instant::now() >= deadline {
            return Err(CallError::Timeout);
        }
        #[cfg(feature = "tokio")]
        {
            let (mut tx, rx) = tokio::sync::oneshot::channel::<Result<DetachedTerm, CallError>>();
            let node = self.clone();
            self.inner.tokio.spawn(async move {
                let fut = node.with_process(async move |ctx| {
                    let expiry = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline));
                    ctx.call_detached_until(target_raw, req_payload, deadline, expiry)
                        .await
                });
                tokio::select! {
                    biased;
                    out = fut => {
                        let mapped = match out {
                            Ok(res) => res,
                            Err(err) => Err(node.inner.call_scope_error(err)),
                        };
                        let _ = tx.send(mapped);
                    }
                    () = tx.closed() => {}
                }
            });
            // The worker panicked, or its runtime is gone.
            rx.await.unwrap_or_else(|_| {
                Err(if self.inner.stopped.load(Ordering::Acquire) {
                    CallError::VmStopped
                } else {
                    CallError::WorkerUnavailable("the call's worker ended early".to_owned())
                })
            })
        }
        #[cfg(not(feature = "tokio"))]
        {
            let node = self.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            let worker_thread: Arc<Mutex<Option<std::thread::Thread>>> = Arc::new(Mutex::new(None));
            let cancel_cb = Arc::clone(&cancel);
            let worker_cb = Arc::clone(&worker_thread);
            crate::oneshot::spawn_blocking_cancellable(
                move || {
                    cancel_cb.store(true, Ordering::Release);
                    if let Some(t) = worker_cb
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .as_ref()
                    {
                        t.unpark();
                    }
                },
                move || {
                    *worker_thread
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some(std::thread::current());
                    if cancel.load(Ordering::Acquire) {
                        return Err(CallError::Timeout);
                    }
                    let fut = node.with_process(async move |ctx| {
                        // The worker polls again at the deadline.
                        let expiry = core::future::poll_fn(|_| {
                            if Instant::now() >= deadline {
                                Poll::Ready(())
                            } else {
                                Poll::Pending
                            }
                        });
                        ctx.call_detached_until(target_raw, req_payload, deadline, expiry)
                            .await
                    });
                    match block_on_host_thread_cancellable(fut, Some(deadline), &cancel) {
                        Some(Ok(res)) => res,
                        Some(Err(err)) => Err(node.inner.call_scope_error(err)),
                        None => Err(CallError::Timeout),
                    }
                },
            )
            .await
            .unwrap_or_else(|err| Err(CallError::from_spawn_blocking(err)))
        }
    }

    /// Evaluates a pre-packed [`dreamvm_nif::imports::ImportArgPack`] on an isolated
    /// `.beam` runner actor, until a `deadline` fixed before the arguments were packed.
    #[cfg(feature = "beam-core")]
    pub(crate) fn eval_packed_until(
        &self,
        module: &str,
        function: &str,
        args: &dreamvm_nif::imports::ImportArgPack,
        deadline: Instant,
    ) -> Result<DetachedTermSlab, EvalError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(EvalError::VmStopped);
        }
        let det_args =
            import_pack_to_detached_terms(args).map_err(|err| EvalError::Encode(err.into()))?;
        self.eval_detached_args_until(module, function, &det_args, deadline)
    }

    /// Resolves `module:function/arity` before spawning an isolated eval runner,
    /// autoloading `module` through `code:ensure_loaded/1` when needed so
    /// in-body `error:undef` (including self-deleting modules and spoofed
    /// stacktraces) is never confused with a missing target.
    #[cfg(feature = "beam-core")]
    fn ensure_eval_target_loaded(
        &self,
        module: &str,
        function: &str,
        arity: usize,
        deadline: Instant,
    ) -> Result<bool, EvalError> {
        if matches!(self.inner.backend, CorePoolBackend::Native(_)) {
            return Err(EvalError::Unavailable);
        }
        if arity > 255 || self.inner.exported(module, function, arity) {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Err(EvalError::Timeout);
        }
        let Some(check_args) = self.inner.ensure_exported_args(module, function, arity) else {
            return Ok(false);
        };
        let Some(loader_pid) =
            self.inner
                .spawn_beam_mfa("__dreamvm_host", "ensure_exported", &check_args)
        else {
            return Err(EvalError::VmStopped);
        };
        loop {
            if let Some(done) = self.inner.take_completed_record(loader_pid) {
                return Ok(done
                    .normal_return
                    .as_ref()
                    .is_some_and(|w| w.as_atom() == Some(ATOM_TRUE)));
            }
            if self.inner.stopped.load(Ordering::Acquire) {
                self.reap_killed_eval_runner(loader_pid);
                return Err(EvalError::VmStopped);
            }
            if Instant::now() >= deadline {
                let _ = self.exit_raw(loader_pid, "kill");
                self.reap_killed_eval_runner(loader_pid);
                return Err(EvalError::Timeout);
            }
            std::thread::sleep(Duration::from_micros(250));
        }
    }

    #[cfg(feature = "beam-core")]
    fn eval_detached_args_until(
        &self,
        module: &str,
        function: &str,
        det_args: &[DetachedTerm],
        deadline: Instant,
    ) -> Result<DetachedTermSlab, EvalError> {
        // Answer a stopped VM before the backend check: a stopped native VM
        // reports `VmStopped` like every other eval entry, not `Unavailable`.
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(EvalError::VmStopped);
        }
        if !self.ensure_eval_target_loaded(module, function, det_args.len(), deadline)? {
            return Err(self.inner.eval_undef(module, function, det_args.len()));
        }
        if Instant::now() >= deadline {
            return Err(EvalError::Timeout);
        }
        let Some(runner_pid) = self.inner.spawn_beam_mfa(module, function, det_args) else {
            return Err(EvalError::VmStopped);
        };

        loop {
            if let Some(done) = self.inner.take_completed_record(runner_pid) {
                if let Some(ret_det) = done.normal_return {
                    return detached_term_to_slab(&ret_det).map_err(EvalError::from);
                }
                if CoreNodeInner::is_spawn_refused_undef(&done) {
                    return Err(self.inner.eval_undef(module, function, det_args.len()));
                }
                return Err(self.inner.raise_completed(done));
            }
            if self.inner.stopped.load(Ordering::Acquire) {
                self.reap_killed_eval_runner(runner_pid);
                return Err(EvalError::VmStopped);
            }
            if Instant::now() >= deadline {
                let _ = self.exit_raw(runner_pid, "kill");
                self.reap_killed_eval_runner(runner_pid);
                return Err(EvalError::Timeout);
            }
            std::thread::sleep(Duration::from_micros(250));
        }
    }

    #[cfg(feature = "beam-core")]
    /// Waits up to 50 ms for a killed eval runner actor to stop, then discards
    /// its completion record so a late result is never published. Termination
    /// is not confirmed: the bound can elapse or the VM can stop first, and the
    /// record is discarded either way.
    fn reap_killed_eval_runner(&self, runner_pid: RawWord) {
        let reap_deadline = Instant::now() + Duration::from_millis(50);
        while self.inner.dir.is_alive(runner_pid)
            && !self.inner.stopped.load(Ordering::Acquire)
            && Instant::now() < reap_deadline
        {
            std::thread::sleep(Duration::from_micros(100));
        }
        if let CorePoolBackend::Beam(mtx) = &self.inner.backend {
            let guard = mtx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(pool) = guard.as_ref() {
                pool.discard_completed_record(runner_pid);
            }
        }
    }

    /// Evaluates pre-encoded `DetachedTermSlab` arguments on an isolated `.beam`
    /// runner actor bounded by [`crate::sdk::EntryBudget`].
    #[cfg(feature = "beam-core")]
    pub fn eval_bounded_slab_blocking(
        &self,
        module: &str,
        function: &str,
        args: &[DetachedTermSlab],
        budget: crate::sdk::EntryBudget,
    ) -> Result<DetachedTermSlab, crate::sdk::BoundedEvalError> {
        use crate::sdk::BoundedEvalError;
        const IDLE_POLL: Duration = Duration::from_millis(1);

        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(BoundedEvalError::Eval(EvalError::VmStopped));
        }
        if matches!(self.inner.backend, CorePoolBackend::Native(_)) {
            return Err(BoundedEvalError::Eval(EvalError::Unavailable));
        }
        let mut det_args = Vec::with_capacity(args.len());
        for slab in args {
            let det = slab_to_detached_term(slab).map_err(|err| EvalError::Encode(err.into()))?;
            det_args.push(det);
        }
        let dir = &self.inner.dir;
        let total_reds = || {
            dir.shards
                .iter()
                .map(|s| s.stats.reductions())
                .fold(0u64, u64::wrapping_add)
        };
        let total_turns = || {
            dir.shards
                .iter()
                .map(|s| s.stats.turns())
                .fold(0u64, u64::wrapping_add)
        };
        let has_active_work = || {
            dir.shards.iter().any(|s| {
                s.stats.active_tasks() > 0
                    || s.has_pending_dirty_signals()
                    || s.has_pending_spawns()
            })
        };

        // Charge autoload (including any `-on_load` work) and target execution
        // against the same `EntryBudget`.
        let start_reds = total_reds();
        let mut acc_actor_reds = 0u64;
        let mut idle_left = budget.max_idle;

        let mut run_under_budget =
            |runner_pid: RawWord,
             phase_start_turns: u64|
             -> Result<dreamvm_core_exec::CompletedActorRecord, BoundedEvalError> {
                let spawned_at = Instant::now();
                loop {
                    if let Some(done) = self.inner.take_completed_record(runner_pid) {
                        acc_actor_reds = acc_actor_reds.saturating_add(done.total_reds);
                        let used = total_reds().saturating_sub(start_reds).max(acc_actor_reds);
                        if used > budget.max_reductions {
                            return Err(BoundedEvalError::ReductionLimit { used });
                        }
                        return Ok(done);
                    }
                    if self.inner.stopped.load(Ordering::Acquire) {
                        self.reap_killed_eval_runner(runner_pid);
                        return Err(BoundedEvalError::Eval(EvalError::VmStopped));
                    }
                    let used = total_reds().saturating_sub(start_reds).max(acc_actor_reds);
                    if used > budget.max_reductions {
                        let _ = self.exit_raw(runner_pid, "kill");
                        self.reap_killed_eval_runner(runner_pid);
                        return Err(BoundedEvalError::ReductionLimit { used });
                    }
                    let started_running = total_turns() > phase_start_turns
                        || spawned_at.elapsed() >= Duration::from_millis(5);
                    // Idle time is measured, not predicted from the earliest timer:
                    // a message from a port, a native process or the host can end
                    // the wait before any timer does, and the scheduler counters
                    // read here can show a just-woken process as idle for a moment.
                    if started_running && !has_active_work() {
                        let step = idle_left.min(IDLE_POLL);
                        if step.is_zero() {
                            let _ = self.exit_raw(runner_pid, "kill");
                            self.reap_killed_eval_runner(runner_pid);
                            return Err(BoundedEvalError::IdleLimit);
                        }
                        let t0 = Instant::now();
                        std::thread::sleep(step);
                        idle_left = idle_left.saturating_sub(t0.elapsed());
                        continue;
                    }
                    std::thread::sleep(Duration::from_micros(250));
                }
            };

        if args.len() <= 255 && !self.inner.exported(module, function, args.len()) {
            let Some(check_args) = self
                .inner
                .ensure_exported_args(module, function, args.len())
            else {
                return Err(BoundedEvalError::Eval(self.inner.eval_undef(
                    module,
                    function,
                    args.len(),
                )));
            };
            let phase_turns = total_turns();
            let Some(loader_pid) =
                self.inner
                    .spawn_beam_mfa("__dreamvm_host", "ensure_exported", &check_args)
            else {
                return Err(BoundedEvalError::Eval(EvalError::VmStopped));
            };
            let load_done = run_under_budget(loader_pid, phase_turns)?;
            let exported = load_done
                .normal_return
                .as_ref()
                .is_some_and(|w| w.as_atom() == Some(ATOM_TRUE));
            if !exported {
                return Err(BoundedEvalError::Eval(self.inner.eval_undef(
                    module,
                    function,
                    args.len(),
                )));
            }
        }

        let target_turns = total_turns();
        let Some(runner_pid) = self.inner.spawn_beam_mfa(module, function, &det_args) else {
            return Err(BoundedEvalError::Eval(EvalError::VmStopped));
        };
        let done = run_under_budget(runner_pid, target_turns)?;
        if let Some(ret_det) = done.normal_return {
            return Ok(detached_term_to_slab(&ret_det).map_err(EvalError::from)?);
        }
        if CoreNodeInner::is_spawn_refused_undef(&done) {
            return Err(BoundedEvalError::Eval(self.inner.eval_undef(
                module,
                function,
                args.len(),
            )));
        }
        Err(BoundedEvalError::Eval(self.inner.raise_completed(done)))
    }

    /// Evaluates a loaded `.beam` `M:F(Args)` on an isolated runner actor (`feature = "beam-core"`).
    #[cfg(feature = "beam-core")]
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
        let deadline = dreamvm_core_actor::instant_after(timeout);
        let mut det_args = Vec::with_capacity(args.len());
        for a in args {
            det_args.push(self.inner.encode_detached(a).map_err(EvalError::Encode)?);
        }
        let reply = self.eval_detached_args_until(module, function, &det_args, deadline)?;
        let reply = slab_to_detached_term(&reply)?;
        self.inner.decode_reply(&reply)
    }
}

#[cfg(feature = "beam-core")]
fn install_host_code_path_hooks(cs: &mut CodeServer, code_path: &Arc<std::sync::RwLock<CodePath>>) {
    let cp_loader = Arc::clone(code_path);
    cs.set_autoloader(Arc::new(move |mod_name: &str, dyn_paths: &[String]| {
        let cp = cp_loader.read().unwrap_or_else(|e| e.into_inner());
        for dir_str in dyn_paths {
            let dir = std::path::Path::new(dir_str);
            for archive in cp.embedded_archives() {
                if let Some(bytes) = archive.read_module_bytes(dir, mod_name) {
                    let path = dir.join(format!("{mod_name}.beam"));
                    return Some((bytes, path.to_string_lossy().into_owned()));
                }
            }
            if !cp.embedded_owns(dir) {
                let candidate = dir.join(format!("{mod_name}.beam"));
                if let Ok(bytes) = std::fs::read(&candidate) {
                    return Some((bytes, candidate.to_string_lossy().into_owned()));
                }
            }
        }
        let atom = Atom::from_utf8(mod_name.as_bytes()).ok()?;
        cp.resolve_module(&atom).ok().flatten().map(|resolved| {
            (
                resolved.bytes,
                resolved.filename.to_string_lossy().into_owned(),
            )
        })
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
    online_schedulers: Option<usize>,
    dirty_cpu_schedulers: Option<usize>,
    dirty_io_schedulers: Option<usize>,
    async_threads: Option<usize>,
    port_limit: Option<usize>,
    ets_limit: Option<u32>,
    ets_quota: Option<u32>,
    max_memory: Option<u64>,
    max_threads: usize,
    thread_acquire_timeout: Duration,
    drain_timeout: Duration,
    extensions: InitialExtensions,
    env_store: EnvStore,
    process_limit: dreamvm_core_actor::ProcessLimit,
    atom_limit: dreamvm_core_word::AtomLimit,
    frozen_atoms: Option<Arc<dreamvm_core_word::FrozenAtomBase>>,
    #[cfg(feature = "tokio")]
    tokio_handle: Option<tokio::runtime::Handle>,
    os_signals: bool,
    dev_reload: bool,
    #[cfg(feature = "beam-core")]
    beam_modules: Vec<Vec<u8>>,
    #[cfg(feature = "beam-core")]
    code_path: Option<CodePath>,
    #[cfg(feature = "beam-core")]
    unicode_printable_range: bool,
    slice_policy: SlicePolicy,
}

impl Default for CoreVmConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreVmConfig {
    /// Creates a default standalone configuration (`nonode@nohost`, 2 schedulers, 16 max threads).
    ///
    /// The default [`EnvStore`] snapshots the process environment here, at
    /// config construction, not at VM start; build the VM later and the store
    /// still reflects the environment as it was when this constructor ran.
    /// Pass [`Self::with_env_store`] with a fixed store when the VM must not
    /// depend on the ambient environment at all.
    #[must_use]
    pub fn new() -> Self {
        Self {
            node_name: "nonode@nohost".to_owned(),
            // A node that is not alive has creation 0, as in OTP; EPMD
            // registration assigns the real one.
            creation: 0,
            num_schedulers: 2,
            online_schedulers: None,
            dirty_cpu_schedulers: None,
            dirty_io_schedulers: None,
            async_threads: None,
            port_limit: None,
            ets_limit: None,
            ets_quota: None,
            max_memory: None,
            max_threads: 16,
            thread_acquire_timeout: Duration::from_millis(200),
            drain_timeout: Duration::from_secs(2),
            extensions: InitialExtensions::default(),
            env_store: EnvStore::from_host(),
            process_limit: dreamvm_core_actor::ProcessLimit::DEFAULT,
            atom_limit: dreamvm_core_word::AtomLimit::DEFAULT,
            frozen_atoms: None,
            #[cfg(feature = "tokio")]
            tokio_handle: None,
            os_signals: false,
            dev_reload: false,
            #[cfg(feature = "beam-core")]
            beam_modules: Vec::new(),
            #[cfg(feature = "beam-core")]
            code_path: None,
            #[cfg(feature = "beam-core")]
            unicode_printable_range: false,
            slice_policy: SlicePolicy::default(),
        }
    }

    /// Sets the local node name (default: `"nonode@nohost"`).
    #[must_use]
    pub fn node_name(mut self, name: impl Into<String>) -> Self {
        self.node_name = name.into();
        self
    }

    /// Sets the local node creation number (default: `0`, the not-alive
    /// creation; distribution start assigns the real one).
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

    #[cfg(all(test, feature = "config"))]
    #[must_use]
    pub(crate) const fn scheduler_count(&self) -> usize {
        self.num_schedulers
    }

    /// Sets how many schedulers are online at startup; the rest stay parked
    /// until a later `erlang:system_flag(schedulers_online, N)` brings them
    /// online. Defaults to all of them. Like [`Self::schedulers`], a count
    /// outside `1..=schedulers` is clamped to that range rather than refused,
    /// where the BIF answers such a count with `badarg`.
    #[must_use]
    pub fn online_schedulers(mut self, count: usize) -> Self {
        self.online_schedulers = Some(count);
        self
    }

    /// The scheduler count online at startup: the configured one clamped to
    /// `1..=schedulers`, or `None` for all schedulers.
    fn startup_online_schedulers(&self) -> Option<usize> {
        self.online_schedulers
            .map(|count| count.clamp(1, self.num_schedulers.max(1)))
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

    /// Claims the process's OS signals for this VM (at most one VM at a time).
    #[must_use]
    pub const fn os_signals(mut self, own: bool) -> Self {
        self.os_signals = own;
        self
    }

    /// Enables interactive development hot-reload hooks on this VM (`ADR 0066`).
    #[must_use]
    pub const fn enable_dev_reload(mut self) -> Self {
        self.dev_reload = true;
        self
    }

    /// Whether interactive development hot-reload mode was requested.
    #[must_use]
    pub const fn is_dev_reload_enabled(&self) -> bool {
        self.dev_reload
    }

    /// Lends a Tokio runtime to async and thread process bodies instead of the
    /// VM creating its own.
    #[cfg(feature = "tokio")]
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

    /// Sets the dirty CPU scheduler count (`+SDcpu`, `1..=1024`).
    #[must_use]
    pub fn dirty_cpu_schedulers(mut self, count: usize) -> Self {
        self.dirty_cpu_schedulers = Some(count.clamp(1, 1024));
        self
    }

    /// Sets the dirty I/O scheduler count (`+SDio`, `1..=1024`).
    #[must_use]
    pub fn dirty_io_schedulers(mut self, count: usize) -> Self {
        self.dirty_io_schedulers = Some(count.clamp(1, 1024));
        self
    }

    /// Sets the async thread pool size (`+A`, `1..=1024`).
    #[must_use]
    pub fn async_threads(mut self, count: usize) -> Self {
        self.async_threads = Some(count.clamp(1, 1024));
        self
    }

    /// Sets the open port limit (`[limits] max_ports` / `DREAMVM_MAX_PORTS`).
    #[must_use]
    pub fn port_limit(mut self, limit: usize) -> Self {
        self.port_limit = Some(limit.clamp(1024, 1 << 27));
        self
    }

    /// Sets the ETS table limit and optional hard registry quota (`[limits] max_ets_tables` / `DREAMVM_MAX_ETS_TABLES`).
    #[must_use]
    pub fn ets_limit(mut self, limit: u32, hard_quota: bool) -> Self {
        let clamped = limit.max(1);
        self.ets_limit = Some(clamped);
        if hard_quota {
            self.ets_quota = Some(clamped);
        }
        self
    }

    /// Sets a VM-wide byte ceiling (`[limits] max_memory` / `DREAMVM_MAX_MEMORY`).
    #[must_use]
    pub const fn max_memory(mut self, bytes: u64) -> Self {
        self.max_memory = Some(bytes);
        self
    }

    /// Seeds the VM's [`AtomTable`] in `O(1)` from an immutable [`FrozenAtomBase`](dreamvm_core_word::FrozenAtomBase)
    /// (`1..=N_frozen`, assigning dynamic runtime atoms strictly at `>= N_frozen + 1`).
    #[must_use]
    pub fn with_frozen_atoms(mut self, base: Arc<dreamvm_core_word::FrozenAtomBase>) -> Self {
        self.frozen_atoms = Some(base);
        self
    }

    /// Returns the configured graceful shutdown drain timeout.
    #[must_use]
    pub const fn drain_timeout_limit(&self) -> Duration {
        self.drain_timeout
    }

    /// Starts the VM with `value` among its [`VmExtensions`], replacing an earlier one of
    /// the same type.
    #[must_use]
    pub fn with_extension<T: std::any::Any + Send + Sync>(mut self, value: Arc<T>) -> Self {
        self.extensions.insert(value);
        self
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

    /// Pre-loads a `.beam` module's raw bytes into `CodeServer` at VM boot (`feature = "beam-core"`).
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn with_beam_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.beam_modules.push(bytes.into());
        self
    }

    #[cfg(feature = "beam-core")]
    pub(crate) fn has_beam_modules(&self) -> bool {
        !self.beam_modules.is_empty()
    }

    /// Configures a [`CodePath`] for lazy `.beam` autoloading and virtual archive reads (`feature = "beam-core"`).
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn with_code_path(mut self, path: CodePath) -> Self {
        self.code_path = Some(path);
        self
    }

    /// Treats every Unicode character as printable when BEAM code formats or
    /// tests lists as strings, as `erl +pc unicode` does (`feature = "beam-core"`).
    /// The default is OTP's `latin1` range, which `io:printable_range/0`
    /// reports.
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub const fn unicode_printable_range(mut self, unicode: bool) -> Self {
        self.unicode_printable_range = unicode;
        self
    }

    /// Sets the preemptive reduction slice budget per scheduler turn (`default: 4000`).
    #[must_use]
    pub const fn slice_reductions(mut self, reds: NonZeroU32) -> Self {
        self.slice_policy = SlicePolicy::Preemptive(reds);
        self
    }

    /// Enables cooperative scheduling (`u32::MAX` turn budget without reduction preemption).
    #[must_use]
    pub const fn cooperative_scheduling(mut self) -> Self {
        self.slice_policy = SlicePolicy::Cooperative;
        self
    }

    /// Configures the scheduler preemption [`SlicePolicy`].
    #[must_use]
    pub const fn slice_policy(mut self, policy: SlicePolicy) -> Self {
        self.slice_policy = policy;
        self
    }
}

/// Fluent builder alias for [`CoreVm`] covering the common standalone settings.
///
/// The builder intentionally exposes only a subset: for the full configuration
/// surface (creation, online/dirty schedulers, process/atom/port/ETS/memory
/// limits, environment ownership, code path, signal ownership) build a
/// [`CoreVmConfig`] and start it with [`CoreVm::start`].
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

    /// Seeds the VM's [`AtomTable`] in `O(1)` from an immutable [`FrozenAtomBase`](dreamvm_core_word::FrozenAtomBase).
    #[must_use]
    pub fn with_frozen_atoms(mut self, base: Arc<dreamvm_core_word::FrozenAtomBase>) -> Self {
        self.config = self.config.with_frozen_atoms(base);
        self
    }

    /// Adds a `.beam` module byte slice to load at startup (`feature = "beam-core"`).
    #[cfg(feature = "beam-core")]
    #[must_use]
    pub fn with_beam_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.config = self.config.with_beam_bytes(bytes);
        self
    }

    /// Sets the preemptive reduction slice budget per scheduler turn (`default: 4000`).
    #[must_use]
    pub fn slice_reductions(mut self, reds: NonZeroU32) -> Self {
        self.config = self.config.slice_reductions(reds);
        self
    }

    /// Enables cooperative scheduling (`u32::MAX` turn budget without reduction preemption).
    #[must_use]
    pub fn cooperative_scheduling(mut self) -> Self {
        self.config = self.config.cooperative_scheduling();
        self
    }

    /// Configures the scheduler preemption [`SlicePolicy`].
    #[must_use]
    pub fn slice_policy(mut self, policy: SlicePolicy) -> Self {
        self.config = self.config.slice_policy(policy);
        self
    }

    /// Boots the [`CoreVm`].
    pub fn start(self) -> Result<CoreVm, CoreBootError> {
        CoreVm::start(self.config)
    }
}

#[cfg(feature = "beam-core")]
fn retain_host_beam_bifs() -> usize {
    #[allow(unused_mut)]
    let mut count = dreamvm_core_bif::persistent_term_bifs::core_bif_link_anchor()
        + dreamvm_bif_stdlib::core_bif_link_anchor()
        + crate::native_children::native_child_bif_link_anchor();
    #[cfg(feature = "logging")]
    {
        count += crate::logging::core_bif_link_anchor();
    }
    #[cfg(any(feature = "crypto", feature = "password", feature = "zstd"))]
    {
        count += dreamvm_bif_crypto::core_bif_link_anchor();
    }
    #[cfg(any(feature = "fs", feature = "net", feature = "os-mon"))]
    {
        count += dreamvm_bif_io::core_bif_link_anchor();
    }
    #[cfg(feature = "ets")]
    {
        count += dreamvm_ets::core_bif_link_anchor();
    }
    count
}

/// An atom, or a 2-tuple of atoms when the second name is present.
#[cfg(feature = "beam-core")]
type AtomOrPair<'a> = (&'a str, Option<&'a str>);

#[cfg(feature = "beam-core")]
fn seed_host_persistent_terms(cs: &CodeServer, atoms: &AtomTable) {
    let mut owner = RegionOwner::with_literals(128, 32, cs.global_literals());
    let pairs: [(AtomOrPair<'_>, AtomOrPair<'_>); 2] = [
        (("erl_prim_loader", None), ("efile", Some("undefined"))),
        (("dreamvm_user_io", Some("encoding")), ("unicode", None)),
    ];
    for (key, value) in pairs {
        let kw = seed_atom_or_pair(&mut owner, atoms, key);
        let vw = seed_atom_or_pair(&mut owner, atoms, value);
        let _ = owner.with_heap_mut(|h| cs.persistent_terms.put(h, atoms, kw, vw));
    }
}

/// One construction path for seed keys and values alike: a bare atom when no
/// second name is present, otherwise a 2-tuple collected through the owner's
/// overflow, falling back to `nil` when the tuple cannot be admitted.
#[cfg(feature = "beam-core")]
fn seed_atom_or_pair(owner: &mut RegionOwner, atoms: &AtomTable, pair: AtomOrPair<'_>) -> RawWord {
    let (name, second) = pair;
    let Some(second) = second else {
        return RawWord::atom(atoms.intern(name));
    };
    let a1 = RawWord::atom(atoms.intern(name));
    let a2 = RawWord::atom(atoms.intern(second));
    owner
        .with_heap_mut(|h| h.overflow_mut().alloc_tuple(&[a1, a2]))
        .map(|(mut tw, ov)| {
            if ov.is_some() {
                owner.collect_minor(core::slice::from_mut(&mut tw), ov.as_ref());
            }
            tw
        })
        .unwrap_or(RawWord::nil())
}

#[cfg(feature = "beam-core")]
struct TtySelectTarget {
    table_id: usize,
    dir: std::sync::Weak<PidSlotDirectory>,
    atoms: std::sync::Weak<AtomTable>,
}

#[cfg(feature = "beam-core")]
static TTY_SELECT_TARGETS: Mutex<Vec<TtySelectTarget>> = Mutex::new(Vec::new());

#[cfg(feature = "beam-core")]
fn tty_select_targets() -> std::sync::MutexGuard<'static, Vec<TtySelectTarget>> {
    TTY_SELECT_TARGETS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Sends `{select, Tty, Ref, ready_input}` to the process that armed `ready`,
/// in the VM whose resource table owns its tty.
#[cfg(feature = "beam-core")]
fn dispatch_tty_select(ready: &TtySelect) -> TtySelectDelivery {
    use dreamvm_core_bif::RegionOwnerBifExt as _;

    if ready.tty.table_dropped() {
        return TtySelectDelivery::VmOrTargetGone;
    }
    let table_id = ready.tty.table_id();
    let target = tty_select_targets()
        .iter()
        .find(|entry| entry.table_id == table_id)
        .map(|entry| (entry.dir.upgrade(), entry.atoms.upgrade()));
    let Some((Some(dir), Some(atoms))) = target else {
        return TtySelectDelivery::VmOrTargetGone;
    };
    let mut owner = RegionOwner::with_capacity(16, 0);
    let Some((tty, _)) = owner.with_bif_ctx(|ctx| {
        dreamvm_core_heap::cold_resources::alloc_cold_handle_in_heap(&mut ctx.heap, &ready.tty)
    }) else {
        return TtySelectDelivery::VmOrTargetGone;
    };
    let select_ref =
        dreamvm_core_actor::alloc_local_ref_parts_on_owner(&mut owner, ready.select_ref);
    let Some(message) = owner.try_alloc_tuple(&[
        RawWord::atom(atoms.intern("select")),
        tty,
        select_ref,
        RawWord::atom(atoms.intern("ready_input")),
    ]) else {
        return TtySelectDelivery::VmOrTargetGone;
    };
    let payload = DetachedTerm::from_owner(&mut owner, message);
    let sent = dir.send_signal(
        ready.target_pid,
        dreamvm_core_actor::SignalEnvelope::Message {
            from: RawWord::nil(),
            payload,
        },
    );
    if sent {
        TtySelectDelivery::Delivered
    } else {
        TtySelectDelivery::VmOrTargetGone
    }
}

/// The socket an `erlang:monitor(socket, Target)` names, as `{'$socket',
/// Handle}` or the bare handle, and the former as a term on `heap`.
#[cfg(feature = "net")]
fn parse_socket_monitor_target(
    target: RawWord,
    heap: &mut RegionOwner,
    atoms: &AtomTable,
) -> Option<(dreamvm_core_heap::cold_resources::ColdHandleId, RawWord)> {
    let dollar_socket = atoms.intern("$socket");
    let id = heap.with_turn_read(target, |read, _| {
        let handle = if target.tag() == TAG_TUPLE {
            let words = read.space_slice(target.0).get(target.ptr_index()..)?;
            let [header, tag, handle, ..] = words else {
                return None;
            };
            let arity = dreamvm_core_word::HeaderWord(header.0).payload();
            if arity != 2 || tag.as_atom() != Some(dollar_socket) {
                return None;
            }
            *handle
        } else {
            target
        };
        dreamvm_core_heap::cold_resources::read_cold_handle(read, read.brand(handle))
    })??;
    if target.tag() == TAG_TUPLE {
        return Some((id, target));
    }
    heap.reserve_young(3);
    let idx = heap.young_top;
    heap.young[idx] = RawWord::tuple_header(2);
    heap.young[idx + 1] = RawWord::atom(dollar_socket);
    heap.young[idx + 2] = target;
    heap.young_top = idx + 3;
    Some((id, RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)))
}

/// `erlang:monitor(socket, Target)` in a VM with `registry`.
#[cfg(feature = "net")]
pub(crate) fn attach_socket_monitor(
    registry: &dreamvm_bif_io::core_inet::CoreSocketRegistry,
    target: RawWord,
    watcher_pid: RawWord,
    mon_ref_id: u64,
    heap: &mut RegionOwner,
    atoms: &AtomTable,
) -> Result<dreamvm_core_actor::SocketMonitorAttach, u32> {
    use dreamvm_bif_io::core_inet::CoreSocketMonitor;
    use dreamvm_core_actor::SocketMonitorAttach;
    let (id, socket) =
        parse_socket_monitor_target(target, heap, atoms).ok_or(dreamvm_core_word::ATOM_BADARG)?;
    match registry.monitor_socket(id, watcher_pid, mon_ref_id) {
        CoreSocketMonitor::Attached => Ok(SocketMonitorAttach::Live {
            slot_idx: id.slot_idx,
            generation: id.generation,
        }),
        CoreSocketMonitor::Closed => Ok(SocketMonitorAttach::AlreadyClosed { socket }),
        CoreSocketMonitor::NotASocket => Err(dreamvm_core_word::ATOM_BADARG),
    }
}

/// Registers a VM with the process-wide `prim_tty` read-readiness dispatcher,
/// which routes `{select, Tty, Ref, ready_input}` to the VM whose resource
/// table (`table_id`) owns `Tty`. Every VM in the process has its own entry,
/// which lasts as long as the returned guard.
#[cfg(feature = "beam-core")]
pub(crate) fn install_tty_select_target(
    dir: &Arc<PidSlotDirectory>,
    atoms: &Arc<AtomTable>,
    table_id: usize,
) -> TtySelectTargetGuard {
    tty_select_targets().push(TtySelectTarget {
        table_id,
        dir: Arc::downgrade(dir),
        atoms: Arc::downgrade(atoms),
    });
    dreamvm_bif_stdlib::prim_tty_nif::install_select_sink(Arc::new(dispatch_tty_select));
    TtySelectTargetGuard { table_id }
}

/// A VM's entry with the `prim_tty` read-readiness dispatcher.
///
/// Its owner also holds the resource table, so `table_id` names no other
/// table while the guard lives.
#[cfg(feature = "beam-core")]
pub(crate) struct TtySelectTargetGuard {
    table_id: usize,
}

#[cfg(feature = "beam-core")]
impl TtySelectTargetGuard {
    /// Removes the entry and drops a request the VM left armed, even when
    /// standard input never becomes ready. A stopping VM calls this once its
    /// schedulers have ended, since handles can keep its subsystems longer.
    pub(crate) fn retire(&self) {
        tty_select_targets().retain(|entry| entry.table_id != self.table_id);
        dreamvm_bif_stdlib::prim_tty_nif::clear_armed_for_table(self.table_id);
    }
}

#[cfg(feature = "beam-core")]
impl Drop for TtySelectTargetGuard {
    fn drop(&mut self) {
        self.retire();
    }
}

#[cfg(feature = "beam-core")]
pub(crate) struct HostBeamSubsystems {
    /// Routes terminal readiness here. First, so it drops before `resources`.
    tty_select: TtySelectTargetGuard,
    #[cfg(feature = "ets")]
    ets_registry: Arc<dreamvm_ets::registry::CoreEtsRegistry>,
    #[cfg(feature = "fs")]
    file_registry: Arc<dreamvm_bif_io::core_file::CoreFileRegistry>,
    #[cfg(feature = "net")]
    socket_registry: Arc<dreamvm_bif_io::core_inet::CoreSocketRegistry>,
    #[cfg(feature = "ports")]
    port_host: Arc<dreamvm_bif_io::core_port_host::CorePortHost>,
    /// The process directory, which owns port names (`port_info/1,2`).
    #[cfg(feature = "ports")]
    dir: std::sync::Weak<PidSlotDirectory>,
    rustler_lease: Option<Arc<dyn CoreVmRustlerLease>>,
    _dirty_bif_guard: dreamvm_nif::typed_bif::DirtyBifWakerGuard,
    atoms: Arc<AtomTable>,
    resources: SharedColdResourceTable,
    owners: Arc<CoreResourceOwnerRegistry>,
    /// An upper layer's hooks, such as distribution, consulted after these.
    /// Installed at most once, so every process exit reads it without a lock.
    external: std::sync::OnceLock<Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>>,
    /// Settings, services, accounting, and environment this VM's code reads.
    vm_context: Arc<dreamvm_resources::vm_settings::VmContext>,
    /// Bound on each scheduler thread when this VM owns the OS signals.
    os_signal_scope: Option<dreamvm_resources::os_signal::OsSignalScope>,
    /// Optional VM-wide byte ceiling (`[limits] max_memory` / `DREAMVM_MAX_MEMORY`).
    memory_quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    /// Process signal traps, dropped as their processes exit.
    signal_traps: ProcessSignalTraps,
    /// Where `prim_tty` writes on this VM's scheduler threads: the host writer.
    tty_output: dreamvm_bif_stdlib::prim_tty_nif::TtyOutput,
    /// Retires the grain activation of a BEAM process that exits.
    #[cfg(feature = "grains")]
    grain_exits: Arc<crate::grain_beam::GrainExitWatch>,
    /// The VM's host timers, which a process's exit cancels the timers to. Set
    /// once the node exists; weak, because the timers hold the directory that
    /// holds these hooks.
    timers: std::sync::OnceLock<std::sync::Weak<HostTimerService>>,
    /// Shared same-pid reentrant `#[bif(typed)]` admission and commit authority.
    reentrant_host: Arc<crate::reentrant_bif::ReentrantBifHost>,
}

#[cfg(feature = "beam-core")]
impl CoreNodeInner {
    /// The BEAM code server as of its latest change, or `None` before the pool starts.
    pub(crate) fn current_code_server(&self) -> Option<Arc<CodeServer>> {
        if let Some(view) = self.current_code_server_view() {
            return Some(view.current());
        }
        self.code_server.clone()
    }

    /// The live published code-server view handle, or `None` when the pool is not running.
    pub(crate) fn current_code_server_view(&self) -> Option<dreamvm_core_exec::CodeServerView> {
        if let Some(view) = &self.attached_code_view {
            return Some(view.clone());
        }
        if let CorePoolBackend::Beam(pool) = &self.backend
            && let Some(p) = pool
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
        {
            return Some(p.code_server_view());
        }
        None
    }
}

/// The log backend of a VM whose BEAM subsystems this node installed.
#[cfg(all(feature = "beam-core", feature = "logging"))]
impl CoreNodeInner {
    pub(crate) fn logging_backend(&self) -> Option<Arc<crate::logging::Backend>> {
        self.subsystems
            .as_ref()?
            .vm_context
            .services()
            .logging_arc()
    }
}

#[cfg(feature = "beam-core")]
impl HostBeamSubsystems {
    fn with_ext<R>(
        &self,
        default: R,
        f: impl FnOnce(&dyn dreamvm_core_actor::CoreSubsystemHooks) -> R,
    ) -> R {
        match self.external.get() {
            Some(ext) => f(ext.as_ref()),
            None => default,
        }
    }

    fn close_all_on_vm_stop(&self, dir: &PidSlotDirectory) {
        self.tty_select.retire();
        #[cfg_attr(not(any(feature = "fs", feature = "net")), allow(unused_variables))]
        for raw in dir.all_live_pids() {
            #[cfg(feature = "fs")]
            let _ = self.file_registry.on_process_exit(raw);
            #[cfg(feature = "net")]
            let _ = self.socket_registry.on_process_exit(raw);
            #[cfg(feature = "ports")]
            let _ = self
                .port_host
                .on_linked_process_exit(raw, &DetachedTerm::immediate(RawWord::atom(ATOM_NORMAL)));
        }
        #[cfg(feature = "ets")]
        for table in self.ets_registry.tables() {
            let _ = self
                .ets_registry
                .shutdown_owner_without_heir(table.owner_pid());
        }
        #[cfg(feature = "ports")]
        for port in self.port_host.live_ports() {
            let _ = self.port_host.close_port(port, ATOM_NORMAL);
        }
        #[cfg(feature = "net")]
        let _ = self.socket_registry.cold_table().drain_finalizers();
        // Last: a port holds its host, so only this ends the inet threads.
        #[cfg(feature = "ports")]
        self.port_host.stop();
    }

    #[cfg(feature = "ports")]
    fn map_port_err(&self, err: dreamvm_bif_io::core_port_host::CorePortErr) -> u32 {
        use dreamvm_bif_io::core_port_host::CorePortErr;
        match err {
            CorePortErr::BadArg | CorePortErr::NotOwner | CorePortErr::Closed => {
                dreamvm_core_word::ATOM_BADARG
            }
            CorePortErr::NoProc => self.atoms.intern("noproc"),
            CorePortErr::BadOpt => self.atoms.intern("badopt"),
            CorePortErr::SystemLimit => self.atoms.intern("system_limit"),
            CorePortErr::Io(io_err) => self.atoms.intern(&port_io_error_name(&io_err)),
        }
    }
}

/// The `open_port/2` reason atom for a provider I/O failure: the OS error's
/// `erl_errno_id` name, `errno_<N>` for an OS error OTP has no name for, or,
/// for a failure that carries no OS error, the name of its kind (`einval` for
/// kinds without one, such as an unsupported request).
#[cfg(feature = "ports")]
fn port_io_error_name(err: &std::io::Error) -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    if let Some(code) = err.raw_os_error() {
        return dreamvm_bif_io::errno_name(code)
            .map_or_else(|| Cow::Owned(format!("errno_{code}")), Cow::Borrowed);
    }
    Cow::Borrowed(match err.kind() {
        std::io::ErrorKind::NotFound => "enoent",
        std::io::ErrorKind::PermissionDenied => "eacces",
        _ => "einval",
    })
}

/// `port_info(Port, Item)` for a port in state `info`, or `port_info(Port)`
/// without `item_atom`.
#[cfg(feature = "ports")]
#[allow(clippy::too_many_arguments)]
fn port_info_term(
    info: &dreamvm_core_actor::io_port_driver::PortInfo,
    name_label: &[u8],
    os_pid: Option<u32>,
    registered_name: Option<u32>,
    parallelism: bool,
    item_atom: Option<u32>,
    heap: &mut RegionOwner,
    atoms: &AtomTable,
) -> Result<RawWord, u32> {
    let alloc_cons_on = |h: &mut RegionOwner, head: RawWord, tail: RawWord| -> RawWord {
        h.reserve_young(2);
        let idx = h.young_top;
        h.young[idx] = head;
        h.young[idx + 1] = tail;
        h.young_top = idx + 2;
        RawWord::direct(dreamvm_core_word::TAG_CONS, SPACE_YOUNG, idx)
    };
    let charlist = |h: &mut RegionOwner, s: &[u8]| -> RawWord {
        let mut cur = RawWord::nil();
        for &b in s.iter().rev() {
            cur = alloc_cons_on(h, RawWord::small(i64::from(b)), cur);
        }
        cur
    };
    let tup2 = |h: &mut RegionOwner, k: &str, vw: RawWord| -> RawWord {
        let kw = RawWord::atom(atoms.intern(k));
        h.reserve_young(3);
        let idx = h.young_top;
        h.young[idx] = RawWord::tuple_header(2);
        h.young[idx + 1] = kw;
        h.young[idx + 2] = vw;
        h.young_top = idx + 3;
        RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx)
    };
    // A 64-bit count may need a one-limb bignum: a header and its limb.
    let counter = |h: &mut RegionOwner, k: &str, count: u64| -> RawWord {
        h.reserve_young(2);
        let (word, _) = h
            .with_heap_mut(|heap| dreamvm_core_heap::bigint::from_u64(heap, count))
            .expect("a process heap is well formed");
        tup2(h, k, word)
    };
    let build_pid_list = |h: &mut RegionOwner, pids: &[RawWord]| -> RawWord {
        let mut cur = RawWord::nil();
        for &p in pids.iter().rev() {
            cur = alloc_cons_on(h, p, cur);
        }
        cur
    };
    let build_links = |h: &mut RegionOwner| build_pid_list(h, &info.links);
    if let Some(ia) = item_atom {
        let item_str = atoms.resolve(ia).ok_or(dreamvm_core_word::ATOM_BADARG)?;
        return match item_str.as_str() {
            "name" => {
                let v = charlist(heap, name_label);
                Ok(tup2(heap, "name", v))
            }
            "id" => Ok(tup2(heap, "id", RawWord::small(info.local_id as i64))),
            "connected" => Ok(tup2(heap, "connected", info.connected_owner)),
            "links" => {
                let v = build_links(heap);
                Ok(tup2(heap, "links", v))
            }
            "registered_name" => Ok(registered_name.map_or(RawWord::nil(), |name| {
                tup2(heap, "registered_name", RawWord::atom(name))
            })),
            "input" => Ok(counter(heap, "input", info.input_bytes)),
            "output" => Ok(counter(heap, "output", info.output_bytes)),
            "queue_size" => Ok(counter(
                heap,
                "queue_size",
                info.pending_output_bytes as u64,
            )),
            "os_pid" => {
                let v = match os_pid {
                    Some(pid) => RawWord::small(i64::from(pid)),
                    None => RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED),
                };
                Ok(tup2(heap, "os_pid", v))
            }
            "memory" => Ok(tup2(heap, "memory", RawWord::small(64))),
            "monitors" => {
                let mut list = RawWord::nil();
                for &pid in info.monitors.iter().rev() {
                    let monitor = tup2(heap, "process", pid);
                    list = alloc_cons_on(heap, monitor, list);
                }
                Ok(tup2(heap, "monitors", list))
            }
            "monitored_by" => {
                let v = build_pid_list(heap, &info.monitored_by);
                Ok(tup2(heap, "monitored_by", v))
            }
            "parallelism" => Ok(tup2(
                heap,
                "parallelism",
                RawWord::atom(if parallelism {
                    dreamvm_core_word::ATOM_TRUE
                } else {
                    dreamvm_core_word::ATOM_FALSE
                }),
            )),
            "locking" => Ok(tup2(heap, "locking", RawWord::atom(ATOM_FALSE))),
            _ => Err(dreamvm_core_word::ATOM_BADARG),
        };
    }
    let n_v = charlist(heap, name_label);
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
        counter(heap, "input", info.input_bytes),
        counter(heap, "output", info.output_bytes),
        tup2(heap, "os_pid", os_v),
    ];
    let mut cur = RawWord::nil();
    for &it in items.iter().rev() {
        cur = alloc_cons_on(heap, it, cur);
    }
    if let Some(name) = registered_name {
        let item = tup2(heap, "registered_name", RawWord::atom(name));
        cur = alloc_cons_on(heap, item, cur);
    }
    Ok(cur)
}

#[cfg(feature = "beam-core")]
impl dreamvm_core_actor::CoreSubsystemHooks for HostBeamSubsystems {
    fn on_scheduler_thread_start(&self, sched_id: u16) {
        #[cfg(feature = "fs")]
        dreamvm_bif_io::core_file::set_thread_core_file_registry(Some(Arc::clone(
            &self.file_registry,
        )));
        #[cfg(feature = "net")]
        dreamvm_bif_io::core_inet::set_thread_core_socket_registry(Some(Arc::clone(
            &self.socket_registry,
        )));
        dreamvm_resources::vm_settings::install(Some(Arc::clone(&self.vm_context)));
        dreamvm_resources::os_signal::bind_thread_scope(self.os_signal_scope.clone());
        dreamvm_bif_stdlib::prim_tty_nif::bind_thread_output(Some(Arc::clone(&self.tty_output)));
        if let Some(ref quota) = self.memory_quota {
            dreamvm_core_heap::quota::install_thread_isolate_quota(Some(Arc::clone(quota)));
        }
        self.with_ext((), |ext| ext.on_scheduler_thread_start(sched_id));
    }

    fn on_scheduler_thread_stop(&self, sched_id: u16) {
        self.with_ext((), |ext| ext.on_scheduler_thread_stop(sched_id));
        if self.memory_quota.is_some() {
            dreamvm_core_heap::quota::install_thread_isolate_quota(None);
        }
        #[cfg(feature = "fs")]
        dreamvm_bif_io::core_file::set_thread_core_file_registry(None);
        #[cfg(feature = "net")]
        dreamvm_bif_io::core_inet::set_thread_core_socket_registry(None);
        dreamvm_resources::vm_settings::install(None);
        dreamvm_resources::os_signal::bind_thread_scope(None);
        dreamvm_bif_stdlib::prim_tty_nif::bind_thread_output(None);
    }

    #[cfg(feature = "ports")]
    fn on_exit_close_ports(
        &self,
        dead_pid: RawWord,
        reason: &DetachedTerm,
    ) -> Vec<dreamvm_core_actor::io_port_driver::PortNotice> {
        self.port_host.close_ports_of_exited(dead_pid, reason)
    }

    #[cfg(feature = "ports")]
    fn deliver_port_notices(&self, notices: Vec<dreamvm_core_actor::io_port_driver::PortNotice>) {
        self.port_host.deliver_port_notices(notices);
    }

    #[cfg(feature = "ets")]
    fn on_exit_release_tables(&self, dead_pid: RawWord) {
        let _ = self.ets_registry.notify_owner_exit(dead_pid);
    }

    fn on_exit_owner_resources(&self, dead_pid: RawWord, reason: &DetachedTerm) {
        if let Some(cpid) = CorePid::from_raw(dead_pid) {
            let reason_str = reason
                .as_atom()
                .and_then(|a| self.atoms.resolve(a))
                .unwrap_or_else(|| format!("{reason:?}"));
            let _ = self
                .owners
                .fire_owner_down_with_reason(cpid, Some(&reason_str));
        }
        self.with_ext((), |ext| ext.on_exit_owner_resources(dead_pid, reason));
    }

    fn drain_resource_finalizers(
        &self,
        table: &dreamvm_core_heap::cold_resources::SharedColdResourceTable,
    ) {
        // The Rustler domain drains the same table, then runs the destructor callbacks the
        // finalized holders queued.
        if let Some(lease) = &self.rustler_lease {
            lease.drain_finalizers(usize::MAX);
        }
        let _ = table.drain_finalizers();
    }

    fn on_actor_exit(
        &self,
        dead_pid: RawWord,
        reason_atom: u32,
        reason: &DetachedTerm,
        seq_token: Option<&dreamvm_core_actor::DetachedSeqTraceToken>,
    ) {
        self.signal_traps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(pid, _, _)| *pid != dead_pid);
        #[cfg(feature = "fs")]
        let _ = self.file_registry.on_process_exit(dead_pid);
        #[cfg(feature = "net")]
        let _ = self.socket_registry.on_process_exit(dead_pid);
        #[cfg(feature = "ports")]
        self.port_host.on_process_exit(dead_pid);
        if let Some(lease) = &self.rustler_lease {
            lease.on_actor_exit(dead_pid);
        }
        #[cfg(feature = "grains")]
        self.grain_exits.on_process_exit(dead_pid);
        dreamvm_nif::typed_bif::on_actor_exit_dirty_bif(self.resources.table_id(), dead_pid);
        // OTP cancels the timers to a process with the process.
        if let Some(timers) = self.timers.get().and_then(std::sync::Weak::upgrade) {
            timers.cancel_for_pid(dead_pid);
        }
        let _ =
            dreamvm_resources::core_resource::drain_shared_cold_finalizers_caught(&self.resources);
        self.with_ext((), |ext| {
            ext.on_actor_exit(dead_pid, reason_atom, reason, seq_token)
        });
    }

    #[cfg(feature = "ports")]
    fn open_port(
        &self,
        sched_home: u16,
        caller_pid: RawWord,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
        name_w: RawWord,
        opts_w: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<RawWord, u32> {
        let res = heap
            .with_turn_read(name_w, |read, _| {
                self.port_host
                    .open_port_raw(sched_home, caller_pid, read, name_w, opts_w, atoms, traces)
            })
            .ok_or(dreamvm_core_word::ATOM_BADARG)?;
        res.map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
    fn port_command(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        data: Option<&[u8]>,
        flags: u32,
        traces: &mut dyn PortTraceSink,
    ) -> Result<dreamvm_core_actor::io_port_driver::PortCmdResult, u32> {
        self.port_host
            .port_command(port, caller_pid, data, flags, traces)
            .map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
    fn port_close(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        via_msg: bool,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        let res = if via_msg {
            self.port_host
                .port_close_msg(port, caller_pid, traces)
                .map_err(|e| self.map_port_err(e))
        } else {
            self.port_host
                .port_close(port, caller_pid, traces)
                .map_err(|e| self.map_port_err(e))
        };
        if res.is_ok()
            && let Some(dir) = self.dir.upgrade()
        {
            dir.release_port_name(port);
        }
        res
    }

    #[cfg(feature = "ports")]
    fn port_exit(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        reason: &DetachedTerm,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        // The port terminates at once, so its name goes with it, and before
        // the exit and monitor signals are published (`io.c` unregisters
        // first): a `DOWN` receiver must find `whereis(Name)` empty. A refused
        // exit leaves the port open under its name.
        let dir = self.dir.upgrade();
        let name = dir.as_ref().and_then(|dir| dir.registered_name_of(port));
        if let Some(dir) = &dir {
            dir.release_port_name(port);
        }
        let res = self
            .port_host
            .exit_port(port, caller_pid, reason, traces)
            .map_err(|e| self.map_port_err(e));
        if let Some(dir) = &dir {
            if res.is_ok() {
                // Close any window where another thread re-registered the port
                // between the pre-exit release and `exit_port` marking it dead.
                dir.release_port_name(port);
            } else if let Some(name) = name {
                dir.register_name(name, port);
            }
        }
        res
    }

    #[cfg(feature = "ports")]
    fn port_connect(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        new_owner: RawWord,
        via_msg: bool,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        if via_msg {
            self.port_host
                .port_connect_msg(port, caller_pid, new_owner, traces)
                .map_err(|e| self.map_port_err(e))
        } else {
            self.port_host
                .connect_owner(port, caller_pid, new_owner, traces)
                .map_err(|e| self.map_port_err(e))
        }
    }

    #[cfg(feature = "ports")]
    fn port_control_start(
        &self,
        port: RawWord,
        caller_pid: RawWord,
        cmd: u32,
        data: &[u8],
        traces: &mut dyn PortTraceSink,
    ) -> Result<dreamvm_core_actor::io_port_driver::PortControlStart, u32> {
        self.port_host
            .port_control_start(port, caller_pid, cmd, data, traces)
            .map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
    fn port_supports_force(&self, port: RawWord) -> bool {
        self.port_host.port_supports_force(port)
    }

    #[cfg(feature = "ports")]
    fn port_call(&self, port: RawWord, cmd: u32, data: &[u8]) -> Result<Vec<u8>, u32> {
        self.port_host
            .port_call(port, cmd, data)
            .map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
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
            .unwrap_or_else(|| (b"port".to_vec(), None));
        let registered_name = self
            .dir
            .upgrade()
            .and_then(|dir| dir.registered_name_of(port));
        port_info_term(
            &info,
            &name_label,
            os_pid,
            registered_name,
            self.port_host.port_parallelism(port),
            item_atom,
            heap,
            atoms,
        )
    }

    #[cfg(feature = "ports")]
    fn live_ports(&self) -> Vec<RawWord> {
        self.port_host.live_ports()
    }

    #[cfg(feature = "ports")]
    fn port_set_data(&self, port: RawWord, data: DetachedTerm) -> Result<(), u32> {
        if self.port_host.set_port_data(port, data) {
            Ok(())
        } else {
            Err(dreamvm_core_word::ATOM_BADARG)
        }
    }

    #[cfg(feature = "ports")]
    fn port_get_data(&self, port: RawWord, heap: &mut RegionOwner) -> Result<RawWord, u32> {
        self.port_host
            .with_port_data(port, |cell| match cell {
                Some(data) => data.materialize_into(heap),
                None => RawWord::atom(dreamvm_core_word::ATOM_UNDEFINED),
            })
            .ok_or(dreamvm_core_word::ATOM_BADARG)
    }

    #[cfg(feature = "ports")]
    fn is_port_alive(&self, port: RawWord) -> bool {
        self.port_host.port_info(port).is_some()
    }

    #[cfg(feature = "ports")]
    fn port_connected_owner(&self, port: RawWord) -> Option<RawWord> {
        self.port_host.port_info(port).map(|i| i.connected_owner)
    }

    #[cfg(feature = "ports")]
    fn link_port(
        &self,
        port: RawWord,
        pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        self.port_host
            .link_port(port, pid, traces)
            .map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
    fn unlink_port(
        &self,
        port: RawWord,
        pid: RawWord,
        traces: &mut dyn PortTraceSink,
    ) -> Result<(), u32> {
        self.port_host
            .unlink_port(port, pid, traces)
            .map_err(|e| self.map_port_err(e))
    }

    #[cfg(feature = "ports")]
    fn set_port_tracing(
        &self,
        port: RawWord,
        session: Option<i64>,
        on: bool,
        mask: u32,
        tracer: RawWord,
    ) -> Option<Result<(), AlreadyTraced>> {
        self.port_host.set_tracing(port, session, on, mask, tracer)
    }

    #[cfg(feature = "ports")]
    fn port_tracing(&self, port: RawWord) -> Option<Vec<PortTracer>> {
        self.port_host.tracing(port)
    }

    #[cfg(feature = "ports")]
    fn clear_port_session_tracing(&self, session: i64) {
        self.port_host.clear_session_tracing(session);
    }

    #[cfg(feature = "ports")]
    fn monitor_port(
        &self,
        port: RawWord,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        name: u32,
    ) -> bool {
        self.port_host
            .monitor_port(port, watcher_pid, mon_ref_id, name)
    }

    #[cfg(feature = "ports")]
    fn demonitor_port(&self, port: RawWord, watcher_pid: RawWord, mon_ref_id: u64) -> bool {
        self.port_host.demonitor_port(port, watcher_pid, mon_ref_id)
    }

    #[cfg(feature = "net")]
    fn monitor_socket(
        &self,
        sock_word: RawWord,
        watcher_pid: RawWord,
        mon_ref_id: u64,
        heap: &mut RegionOwner,
        atoms: &AtomTable,
    ) -> Result<dreamvm_core_actor::SocketMonitorAttach, u32> {
        attach_socket_monitor(
            &self.socket_registry,
            sock_word,
            watcher_pid,
            mon_ref_id,
            heap,
            atoms,
        )
    }

    #[cfg(feature = "net")]
    fn demonitor_socket(&self, sock_handle: (u32, u32), mon_ref_id: u64) {
        let id = dreamvm_core_heap::cold_resources::ColdHandleId {
            kind: dreamvm_core_heap::cold_resources::ColdKind::Resource,
            slot_idx: sock_handle.0,
            generation: sock_handle.1,
        };
        let _ = self.socket_registry.demonitor_socket(id, mon_ref_id);
    }

    fn dist_delegate(&self) -> Option<&dyn dreamvm_core_actor::CoreSubsystemHooks> {
        self.external.get().map(|ext| ext.as_ref())
    }

    fn reserve_reentrant_bif(
        &self,
        caller_pid: RawWord,
        schedule: dreamvm_core_bif::ReentrantBifSchedule,
    ) -> Result<
        dreamvm_core_actor::ReentrantReservationGuard,
        dreamvm_core_actor::ReentrantBifReserveErr,
    > {
        self.reentrant_host.reserve(caller_pid, schedule)
    }

    fn commit_reentrant_bif(
        &self,
        caller_pid: RawWord,
        activation_id: u64,
        schedule: dreamvm_core_bif::ReentrantBifSchedule,
        reservation: dreamvm_core_actor::ReentrantReservationGuard,
        prepared: dreamvm_core_bif::PreparedReentrantBox,
        mfa: (u32, u32, u8),
    ) -> Result<dreamvm_core_actor::NativeEntryPayload, dreamvm_core_actor::ReentrantBifReserveErr>
    {
        self.reentrant_host.commit(
            caller_pid,
            activation_id,
            schedule,
            reservation,
            prepared,
            mfa,
        )
    }
}

/// Shared state of a BEAM VM that [`CoreVm::attach`] hosts Rust processes on.
#[cfg(feature = "beam-core")]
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
    /// Optional live view of the owning VM's [`CodeServer`] for non-blocking `code_info` and `native_info` reads.
    pub code_server_view: Option<dreamvm_core_exec::CodeServerView>,
}

/// Persistent owner of a DREAM virtual machine (`MultiSchedulerPool`
/// when `beam-core` is enabled, or pure-Rust `NativeActorPool` in `actors` mode).
pub struct CoreVm {
    node: CoreNode,
    drain_timeout: Duration,
    /// The Tokio runtime this VM created, when the host lent none.
    #[cfg(feature = "tokio")]
    tokio_runtime: Option<tokio::runtime::Runtime>,
}

/// The lent Tokio handle, or a small multi-thread runtime the VM owns, whose
/// threads drive Tokio timers and I/O for async process bodies.
#[cfg(feature = "tokio")]
fn vm_tokio(
    lent: Option<tokio::runtime::Handle>,
    worker_threads: usize,
) -> Result<(tokio::runtime::Handle, Option<tokio::runtime::Runtime>), CoreBootError> {
    if let Some(handle) = lent {
        return Ok((handle, None));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads.clamp(1, 1024))
        .thread_name("dream-tokio")
        .enable_all()
        .build()
        .map_err(CoreBootError::TokioRuntime)?;
    Ok((runtime.handle().clone(), Some(runtime)))
}

/// Constructs the [`NativeActorPool`] for `config` and applies the configured
/// process and scheduler limits, shared by both native startup routes.
/// The names of [`crate::support_modules::SUPPORT_MODULES`], in order, which a
/// failed load reports.
#[cfg(feature = "beam-core")]
const SUPPORT_MODULE_NAMES: [&str; 8] = [
    "dreamvm",
    "dreamvm_native",
    "dreamvm_debug",
    "dreamvm_sim",
    "dreamvm_grain",
    "dreamvm_host_init",
    "dreamvm_boot_driver",
    "dreamvm_user_io",
];
#[cfg(feature = "beam-core")]
const _: () = assert!(SUPPORT_MODULE_NAMES.len() == crate::support_modules::SUPPORT_MODULES.len());

fn build_native_pool(
    config: &CoreVmConfig,
    atoms: &Arc<AtomTable>,
    owners: &Arc<CoreResourceOwnerRegistry>,
    node_atom: &Atom,
) -> NativeActorPool {
    let sched_count = config.num_schedulers.max(1);
    let pool = NativeActorPool::new(
        sched_count,
        Arc::clone(atoms),
        Arc::clone(owners),
        node_atom.as_str(),
    );
    pool.dir.set_process_limit(config.process_limit);
    if let Some(online) = config.startup_online_schedulers() {
        pool.dir.set_online_schedulers(online);
    }
    if let Some(dcpu) = config.dirty_cpu_schedulers {
        let d_tot = dcpu.clamp(1, 1024);
        let d_on = d_tot.min(config.startup_online_schedulers().unwrap_or(sched_count));
        pool.dir.set_dirty_cpu_schedulers(d_tot, d_on);
    }
    if let Some(dio) = config.dirty_io_schedulers {
        pool.dir.set_dirty_io_schedulers(dio);
    }
    if let Some(async_t) = config.async_threads {
        pool.dir.set_async_threads(async_t);
    }
    if let Some(ets_lim) = config.ets_limit {
        pool.dir.set_ets_limit(ets_lim as usize);
    }
    if let Some(p_lim) = config.port_limit {
        pool.dir.set_port_limit(p_lim);
    }
    pool
}

impl CoreVm {
    /// Creates a [`CoreVmBuilder`].
    #[must_use]
    pub fn builder() -> CoreVmBuilder {
        CoreVmBuilder::new()
    }

    /// Boots a [`CoreVm`] from `config`.
    pub fn start(config: CoreVmConfig) -> Result<Self, CoreBootError> {
        let vm_quota = config
            .max_memory
            .map(dreamvm_core_heap::quota::IsolateQuotaAccount::with_max_total_bytes);
        dreamvm_core_heap::quota::with_isolate_quota(vm_quota.as_ref(), || {
            Self::start_inner(config, vm_quota.clone())
        })
    }

    fn start_inner(
        config: CoreVmConfig,
        vm_quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    ) -> Result<Self, CoreBootError> {
        let node_atom = Atom::from_utf8(config.node_name.as_bytes())
            .map_err(|_| CoreBootError::InvalidNodeName(config.node_name.clone()))?;
        let node_name_obj = NodeName::from_atom(node_atom.clone())
            .map_err(|_| CoreBootError::InvalidNodeName(config.node_name.clone()))?;

        let atoms = Arc::new(match config.frozen_atoms {
            Some(ref base) => {
                AtomTable::with_frozen_base_and_limit(Arc::clone(base), config.atom_limit)
            }
            None => AtomTable::with_limit(config.atom_limit),
        });
        #[cfg(feature = "tokio")]
        let (tokio_handle, tokio_runtime) = vm_tokio(
            config.tokio_handle.clone(),
            config.async_threads.unwrap_or(1),
        )?;
        #[allow(unused_mut)]
        let mut os_signals: Option<dreamvm_resources::os_signal::OsSignalOwner> = None;
        let signal_traps = ProcessSignalTraps::default();
        let nodes = Arc::new(NodeIdentityTable::new());
        let owners = Arc::new(CoreResourceOwnerRegistry::new());
        owners.set_node_identity(node_atom.clone(), config.creation);
        #[cfg(not(feature = "beam-core"))]
        let native_pool = build_native_pool(&config, &atoms, &owners, &node_atom);
        #[cfg(feature = "beam-core")]
        let startup_online = config.startup_online_schedulers();
        let env_store = Arc::new(config.env_store);
        let thread_pool = ThreadTierPool::new(config.max_threads);
        let creation_cell = Arc::new(AtomicU32::new(config.creation));
        let vm_id = alloc_vm_id();
        let stopped = Arc::new(AtomicBool::new(false));
        let thread_joins = Arc::new(Mutex::new(Vec::new()));
        #[cfg(feature = "fiber")]
        let wake_queue = FiberWakeQueue::new();

        #[cfg(feature = "beam-core")]
        let (dir, resources, cs_arc, cp_arc, rustler_lease, ets_guard, subsystems_opt, backend) = {
            let _ = retain_host_beam_bifs();

            // BEAM code and distribution name remote nodes through one table, so an
            // external pid that crosses between them keeps its node.
            let mut cs = CodeServer::with_node_table(Arc::clone(&nodes));
            cs.extensions.insert_initial(config.extensions);
            if config.dev_reload
                || std::env::var_os("DREAMVM_DEV").is_some_and(|v| v == "1" || v == "true")
            {
                cs.set_dev_reload_enabled(true);
            }
            atoms.attach_node_table(Arc::clone(&nodes));
            atoms.attach_fun_table(Arc::clone(&cs.fun_identities));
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
            // The `init` surrogate boots no OTP `init`, so this VM stays the code loader.
            cs.keep_autoload();
            seed_host_persistent_terms(&cs, &atoms);
            for d in initial_dirs {
                cs.add_dynamic_code_path(d, false);
            }

            let load_opts = cs.load_options();
            for (module, support_beam) in [
                ("__dreamvm_host", crate::support_modules::DREAMVM_HOST_BEAM),
                #[cfg(feature = "logging")]
                (
                    "dreamvm_log_handler",
                    crate::logging::DREAMVM_LOG_HANDLER_BEAM,
                ),
            ]
            .into_iter()
            .chain(
                SUPPORT_MODULE_NAMES
                    .into_iter()
                    .zip(crate::support_modules::SUPPORT_MODULES.iter().copied()),
            ) {
                let m = load_beam_module_with(support_beam, &atoms, load_opts)
                    .map_err(|error| CoreBootError::SupportModuleLoad { module, error })?;
                let _ = cs.register_module(m);
            }
            crate::support_modules::register_dirty_typed_park(&mut cs, &atoms)
                .map_err(CoreBootError::BeamLoad)?;
            // OTP's preloaded modules are resident before any BEAM code runs, as with
            // the emulator's `erts/preloaded/ebin`; lazy loading would park each first
            // caller on an autoload trap and reorder scheduling. Without an OTP code
            // path they still autoload.
            for &name in dreamvm_core_code::OTP_PRELOADED_MODULES {
                let mod_atom = atoms.intern(name);
                if cs.active_id_of(mod_atom).is_some() {
                    continue;
                }
                if let Some(bytes) = cs.fetch_autoload_bytes(mod_atom, name) {
                    let code_mod = load_beam_module_with(&bytes, &atoms, load_opts)
                        .map_err(CoreBootError::BeamLoad)?;
                    let _ = cs.register_module(code_mod);
                }
            }
            for beam_bytes in &config.beam_modules {
                let code_mod = load_beam_module_with(beam_bytes, &atoms, load_opts)
                    .map_err(CoreBootError::BeamLoad)?;
                let _ = cs.register_module(code_mod);
            }

            let shared_resources = Arc::new(cs.resources.clone());
            #[cfg_attr(not(any(feature = "ets", feature = "net")), allow(unused_variables))]
            let shared_lits = cs.global_literals();
            #[cfg(feature = "ets")]
            let ets_registry = Arc::new(dreamvm_ets::registry::CoreEtsRegistry::with_atoms(
                Arc::clone(&atoms),
            ));
            #[cfg(feature = "ets")]
            if let Some(ets_q) = config.ets_quota {
                ets_registry.set_max_tables(ets_q);
            }
            #[cfg(feature = "ets")]
            let ets_guard =
                dreamvm_ets::registry::bind_core_ets_registry(&cs.ets, Arc::clone(&ets_registry));
            #[cfg(not(feature = "ets"))]
            let ets_guard = ();
            let cs_arc = Arc::new(cs);
            let sched_count = config.num_schedulers.max(1);
            let pool = MultiSchedulerPool::new(
                sched_count,
                Arc::clone(&cs_arc),
                Arc::clone(&atoms),
                config.slice_policy.turn_budget_or_max(),
            );
            pool.dir
                .set_local_node_atom(atoms.intern(node_atom.as_str()));
            pool.dir.enable_real_time_clock();
            pool.dir.set_process_limit(config.process_limit);
            if let Some(online) = startup_online {
                pool.dir.set_online_schedulers(online);
            }
            if let Some(dcpu) = config.dirty_cpu_schedulers {
                let d_tot = dcpu.clamp(1, 1024);
                let d_on = d_tot.min(startup_online.unwrap_or(sched_count));
                pool.dir.set_dirty_cpu_schedulers(d_tot, d_on);
            }
            if let Some(dio) = config.dirty_io_schedulers {
                pool.dir.set_dirty_io_schedulers(dio);
            }
            if let Some(async_t) = config.async_threads {
                pool.dir.set_async_threads(async_t);
            }
            if let Some(ets_lim) = config.ets_limit {
                pool.dir.set_ets_limit(ets_lim as usize);
            }
            if let Some(p_lim) = config.port_limit {
                pool.dir.set_port_limit(p_lim);
            }
            let dir = Arc::clone(&pool.dir);
            #[cfg(feature = "grains")]
            let grain_exits = crate::grain_beam::register_beam_vm_attachment(
                &atoms,
                &dir,
                pool.code_server_view(),
                &cs_arc.nodes,
                &cs_arc.extensions,
            );

            // ETS host hooks (`give_away` / `heir` transfer messages).
            #[cfg(feature = "ets")]
            {
                /// Detaches a message a builder made in a fresh temporary owner,
                /// collecting scratch overflow first; `None` when allocation refused.
                fn detach_built_message(
                    mut owner: RegionOwner,
                    build: impl FnOnce(&mut dreamvm_core_heap::HeapMut<'_>) -> RawWord,
                ) -> Option<DetachedTerm> {
                    let (mut msg_w, ov) = owner.with_heap_mut(build)?;
                    if ov.is_some() {
                        owner.collect_minor(core::slice::from_mut(&mut msg_w), ov.as_ref());
                    }
                    Some(DetachedTerm::from_owner(&mut owner, msg_w))
                }

                let dir_alive = Arc::clone(&dir);
                let dir_transfer = Arc::clone(&dir);
                let atoms_transfer = Arc::clone(&atoms);
                let lits_transfer = shared_lits.clone();
                let dir_self = Arc::clone(&dir);
                let lits_self = shared_lits.clone();
                ets_registry.set_host_hooks(dreamvm_ets::registry::CoreEtsHostHooks {
                    is_alive: Some(Arc::new(move |pid| dir_alive.is_alive(pid))),
                    on_transfer: Some(Arc::new(move |transfer| {
                        let Some(payload) = detach_built_message(
                            RegionOwner::with_literals(256, 64, lits_transfer.clone()),
                            |heap| transfer.build_transfer_message_in_heap(heap, &atoms_transfer),
                        ) else {
                            return;
                        };
                        let _ = dir_transfer.send_signal(
                            transfer.recipient,
                            dreamvm_core_actor::SignalEnvelope::Message {
                                from: transfer.previous_owner,
                                payload,
                            },
                        );
                    })),
                    on_self_message: Some(Arc::new(move |target_pid, row| {
                        let Some(payload) = detach_built_message(
                            RegionOwner::with_literals(256, 64, lits_self.clone()),
                            |heap| row.copy_to_heap(heap, row.root),
                        ) else {
                            return;
                        };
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
            #[cfg(feature = "fs")]
            let file_registry = {
                let file_registry = Arc::new(dreamvm_bif_io::core_file::CoreFileRegistry::new());
                crate::core_vm::install_file_virtual_fs_hooks(&file_registry, &cp);
                file_registry
            };

            // The descriptors that sockets and inet ports select.
            #[cfg(feature = "net")]
            let fd_custody = Arc::<dreamvm_bif_io::net::FdCustodyTable>::default();

            // Socket notification sink.
            #[cfg(feature = "net")]
            let socket_registry = {
                let socket_registry = Arc::new(
                    dreamvm_bif_io::core_inet::CoreSocketRegistry::with_fd_custody(Arc::clone(
                        &fd_custody,
                    )),
                );
                crate::core_vm::install_socket_notification_sink(
                    &socket_registry,
                    &dir,
                    &atoms,
                    &shared_lits,
                );
                #[cfg(feature = "fs")]
                {
                    let files = Arc::clone(&file_registry);
                    socket_registry.set_sendfile_source_lookup(Some(Arc::new(move |file| {
                        files.duplicate_sendfile_source(file)
                    })));
                }
                socket_registry
            };

            // Port host. Children start from the VM's environment table.
            #[cfg(feature = "ports")]
            let port_host = {
                let port_code = pool.code_server_view();
                let max_ports = config
                    .port_limit
                    .unwrap_or_else(dreamvm_core_exec::beam_ops::default_port_limit);
                let host = dreamvm_bif_io::core_port_host::CorePortHost::with_fd_custody(
                    Arc::clone(&dir),
                    &atoms,
                    Arc::new(move || port_code.current()),
                    max_ports,
                    64 * 1024 * 1024,
                    fd_custody,
                )
                .with_environment(Arc::clone(&env_store));
                #[cfg(feature = "fs")]
                let host = {
                    let port_files = Arc::clone(&file_registry);
                    host.with_sendfile_source_lookup(Arc::new(move |file| {
                        port_files.duplicate_sendfile_source(file)
                    }))
                };
                Arc::new(host)
            };

            let dir_alive = Arc::clone(&dir);
            let dir_whereis = Arc::clone(&dir);
            let atoms_whereis = Arc::clone(&atoms);
            let dir_send = Arc::clone(&dir);
            let dir_dirty = Arc::clone(&dir);
            let (active_export, make_export_stub) =
                crate::core_vm::rustler_export_policy(pool.code_server_view(), &atoms);
            let node_str = node_atom.as_str().to_owned();
            let res_key = shared_resources.table_id();
            let lease: Option<Arc<dyn CoreVmRustlerLease>> = attach_core_rustler_vm(
                res_key,
                CoreVmRustlerCallbacks {
                    nodes: Arc::clone(&nodes),
                    atoms: Arc::clone(&atoms),
                    resources: (*shared_resources).clone(),
                    is_alive: Arc::new(move |pid| dir_alive.is_alive(pid)),
                    whereis: Arc::new(move |name| {
                        let id = lookup_atom_existing(&atoms_whereis, name)?;
                        dir_whereis.whereis_name(id)
                    }),
                    send_slab: Arc::new(move |target, slab| {
                        let Ok(det) = slab_to_detached_term(&slab) else {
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
                    active_export,
                    make_export_stub,
                    local_funs: Some(crate::core_vm::rustler_local_fun_resolver(
                        pool.code_server_view(),
                    )),
                    dirty_done: Arc::new(move |pid| {
                        dir_dirty.send_signal(pid, dreamvm_core_actor::SignalEnvelope::DirtyNifDone)
                    }),
                    local_node: Arc::new(move || node_str.clone()),
                    dev_reload_enabled: {
                        let cs_dev = Arc::clone(&cs_arc);
                        Arc::new(move || cs_dev.is_dev_reload_enabled())
                    },
                    allow_nif_upgrade_bypass: {
                        let cs_dev = Arc::clone(&cs_arc);
                        Arc::new(move || cs_dev.is_dev_reload_enabled())
                    },
                },
            )
            .map(Arc::from);
            if let Some(ref lease_arc) = lease {
                // The lease's callbacks own the code server, so the hook the code server
                // keeps holds the lease weakly; the VM owns it and drops it at stop.
                let lease_on_load = Arc::downgrade(lease_arc);
                cs_arc.set_nif_on_load(Arc::new(
                    move |module_name, caller_pid, owner, load_info_raw, predecessor_has_nif| {
                        lease_on_load.upgrade()?.on_module_load(
                            module_name,
                            caller_pid,
                            owner,
                            load_info_raw,
                            predecessor_has_nif,
                        )
                    },
                ));
            }

            // A handled OS signal becomes `{notify, Signal}` for erl_signal_server.
            if config.os_signals {
                let dir_weak = Arc::downgrade(&dir);
                let atoms_signal = Arc::clone(&atoms);
                os_signals = Some(
                    dreamvm_resources::os_signal::claim(move |signal| {
                        if let Some(dir) = dir_weak.upgrade() {
                            notify_erl_signal_server(&dir, &atoms_signal, signal);
                        }
                    })
                    .map_err(CoreBootError::OsSignals)?,
                );
            }
            let vm_context = dreamvm_resources::vm_settings::VmContext::with_owners(
                Arc::clone(&env_store),
                Arc::clone(&owners),
            );
            #[cfg(feature = "logging")]
            crate::logging::backend::install_vm_backend(&vm_context);
            if config.unicode_printable_range {
                vm_context
                    .settings()
                    .set_printable_range(dreamvm_resources::vm_settings::PrintableRange::Unicode);
            }
            let dir_typed_dirty = Arc::clone(&dir);
            let dirty_bif_guard = dreamvm_nif::typed_bif::register_dirty_bif_waker(
                res_key,
                Arc::clone(&atoms),
                Arc::clone(&shared_resources),
                Arc::new(move |pid| {
                    dir_typed_dirty
                        .send_signal(pid, dreamvm_core_actor::SignalEnvelope::DirtyNifDone)
                }),
                Arc::clone(&dir.native_jobs_running),
            );
            let subsystems = Arc::new(HostBeamSubsystems {
                tty_select: install_tty_select_target(&dir, &atoms, res_key),
                #[cfg(feature = "ets")]
                ets_registry,
                #[cfg(feature = "fs")]
                file_registry,
                #[cfg(feature = "net")]
                socket_registry,
                #[cfg(feature = "ports")]
                port_host,
                #[cfg(feature = "ports")]
                dir: Arc::downgrade(&dir),
                rustler_lease: lease.clone(),
                _dirty_bif_guard: dirty_bif_guard,
                atoms: Arc::clone(&atoms),
                resources: (*shared_resources).clone(),
                owners: Arc::clone(&owners),
                external: std::sync::OnceLock::new(),
                vm_context,
                os_signal_scope: os_signals
                    .as_ref()
                    .map(dreamvm_resources::os_signal::OsSignalOwner::scope),
                memory_quota: vm_quota.clone(),
                signal_traps: Arc::clone(&signal_traps),
                tty_output: {
                    let cs = Arc::clone(&cs_arc);
                    Arc::new(move |is_stderr, bytes: &[u8]| cs.write_host_output(is_stderr, bytes))
                },
                #[cfg(feature = "grains")]
                grain_exits,
                timers: std::sync::OnceLock::new(),
                reentrant_host: crate::reentrant_bif::ReentrantBifHost::new(
                    Arc::clone(&dir),
                    Arc::clone(&atoms),
                    Arc::clone(&shared_resources),
                    Arc::clone(&nodes),
                    pool.code_server_view(),
                    Arc::clone(&owners),
                    Arc::clone(&thread_pool),
                    Arc::clone(&thread_joins),
                    Arc::clone(&stopped),
                    vm_quota.clone(),
                    true,
                    Some((node_atom.clone(), Arc::clone(&creation_cell))),
                    Some(vm_id),
                    #[cfg(feature = "tokio")]
                    Some(tokio_handle.clone()),
                ),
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

        #[cfg(not(feature = "beam-core"))]
        let (dir, resources, backend) = {
            let resources = Arc::new(SharedColdResourceTable::new());
            let pool = native_pool;
            // A Rust-only VM has no erl_signal_server; it claims for Rust traps.
            if config.os_signals {
                os_signals = Some(
                    dreamvm_resources::os_signal::claim(|_| {})
                        .map_err(CoreBootError::OsSignals)?,
                );
            }
            let dir = Arc::clone(&pool.dir);
            (
                dir,
                resources,
                CorePoolBackend::Native(Mutex::new(Some(pool))),
            )
        };

        #[cfg(all(feature = "beam-core", not(feature = "ets")))]
        let _ = ets_guard;

        let initial_atom_bytes = if let Some(ref q) = vm_quota {
            let proc_table = dir.process_table_bytes().0;
            let atom_alloc = atoms.memory().allocated;
            q.record_cat_alloc(
                dreamvm_core_heap::quota::QuotaCategory::Processes,
                proc_table,
            );
            q.record_cat_alloc(dreamvm_core_heap::quota::QuotaCategory::Atom, atom_alloc);
            atom_alloc
        } else {
            0
        };

        let timers = HostTimerService::new(
            vm_id,
            Arc::clone(&atoms),
            Arc::clone(&dir),
            node_atom.clone(),
            Arc::clone(&creation_cell),
        );
        #[cfg(feature = "beam-core")]
        if let Some(subsystems) = &subsystems_opt {
            let _ = subsystems.timers.set(Arc::downgrade(&timers));
        }
        wire_pid_liveness(&owners, &dir);
        #[cfg(feature = "beam-core")]
        let extensions = cs_arc
            .as_ref()
            .map(|cs| Arc::clone(&cs.extensions))
            .unwrap_or_default();
        #[cfg(not(feature = "beam-core"))]
        let extensions = {
            let extensions = Arc::new(VmExtensions::new());
            extensions.insert_initial(config.extensions);
            extensions
        };
        let inner = Arc::new(CoreNodeInner {
            vm_id,
            node_atom,
            node_name_obj,
            creation_cell,
            atoms,
            nodes,
            dir,
            resources,
            owners,
            extensions,
            env_store,
            thread_pool,
            thread_acquire_timeout: config.thread_acquire_timeout,
            stopped,
            #[cfg(feature = "fiber")]
            wake_queue,
            timers,
            halt_status: std::sync::atomic::AtomicI64::new(i64::MIN),
            #[cfg(feature = "tokio")]
            tokio: tokio_handle.clone(),
            os_signals: Mutex::new(os_signals),
            signal_traps,
            #[cfg(feature = "beam-core")]
            attached_code_view: None,
            #[cfg(feature = "beam-core")]
            code_server: cs_arc,
            #[cfg(feature = "beam-core")]
            code_path: cp_arc,
            #[cfg(feature = "beam-core")]
            rustler_lease: Mutex::new(rustler_lease),
            #[cfg(all(feature = "beam-core", feature = "ets"))]
            _ets_guard: ets_guard,
            #[cfg(feature = "beam-core")]
            subsystems: subsystems_opt,
            attached: false,
            external_native_hooks: std::sync::OnceLock::new(),
            boot_reports: Mutex::new(Vec::new()),
            on_stop_hooks: Mutex::new(Some(Vec::new())),
            birth_waiters: Mutex::new(Some(Vec::new())),
            shutdown_state: Mutex::new(ShutdownPhase::Running),
            shutdown_cvar: Condvar::new(),
            backend,
            slice_budget: SliceBudgetHandle::new(config.slice_policy),
            initial_beam_slice_budget: config.slice_policy.turn_budget_or_max(),
            thread_joins,
            thread_home_handoffs: ThreadHomeHandoffs::default(),
            cohort_accounts: Mutex::new(HashMap::new()),
            memory_quota: vm_quota,
            charged_atom_bytes: core::sync::atomic::AtomicUsize::new(initial_atom_bytes),
        });
        Self::finish_boot(
            inner,
            config.drain_timeout,
            #[cfg(feature = "tokio")]
            tokio_runtime,
        )
    }

    /// Wraps a started node as its VM, or refuses one already over `max_memory`.
    fn finish_boot(
        inner: Arc<CoreNodeInner>,
        drain_timeout: Duration,
        #[cfg(feature = "tokio")] tokio_runtime: Option<tokio::runtime::Runtime>,
    ) -> Result<Self, CoreBootError> {
        #[cfg(feature = "beam-core")]
        if let Some(ref sub) = inner.subsystems {
            let weak_inner = Arc::downgrade(&inner);
            sub.vm_context.set_halt_callback(Arc::new(move |status| {
                if let Some(inner) = weak_inner.upgrade() {
                    inner.halt(status);
                }
            }));
        }
        let vm = Self {
            node: CoreNode { inner },
            drain_timeout,
            #[cfg(feature = "tokio")]
            tokio_runtime,
        };
        // The directory and the subsystems hold each other until a stop, so a
        // refused VM is dropped as a whole VM, which stops it.
        vm.node.inner.check_memory_limit()?;
        Ok(vm)
    }

    /// Boots a pure-Rust [`NativeActorPool`]-backed [`CoreVm`] (usable even when
    /// `feature = "beam-core"` is unified across a workspace).
    pub fn start_native(config: CoreVmConfig) -> Result<Self, CoreBootError> {
        let vm_quota = config
            .max_memory
            .map(dreamvm_core_heap::quota::IsolateQuotaAccount::with_max_total_bytes);
        dreamvm_core_heap::quota::with_isolate_quota(vm_quota.as_ref(), || {
            Self::start_native_inner(config, vm_quota.clone())
        })
    }

    fn start_native_inner(
        config: CoreVmConfig,
        vm_quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>>,
    ) -> Result<Self, CoreBootError> {
        let node_atom = Atom::from_utf8(config.node_name.as_bytes())
            .map_err(|_| CoreBootError::InvalidNodeName(config.node_name.clone()))?;
        let node_name_obj = NodeName::from_atom(node_atom.clone())
            .map_err(|_| CoreBootError::InvalidNodeName(config.node_name.clone()))?;

        let atoms = Arc::new(match config.frozen_atoms {
            Some(ref base) => {
                AtomTable::with_frozen_base_and_limit(Arc::clone(base), config.atom_limit)
            }
            None => AtomTable::with_limit(config.atom_limit),
        });
        #[cfg(feature = "tokio")]
        let (tokio_handle, tokio_runtime) = vm_tokio(
            config.tokio_handle.clone(),
            config.async_threads.unwrap_or(1),
        )?;
        let signal_traps = ProcessSignalTraps::default();
        // A native-only VM has no erl_signal_server; it claims for Rust traps.
        let os_signals = if config.os_signals {
            Some(dreamvm_resources::os_signal::claim(|_| {}).map_err(CoreBootError::OsSignals)?)
        } else {
            None
        };
        let nodes = Arc::new(NodeIdentityTable::new());
        let resources = Arc::new(SharedColdResourceTable::new());
        let owners = Arc::new(CoreResourceOwnerRegistry::new());
        owners.set_node_identity(node_atom.clone(), config.creation);
        let pool = build_native_pool(&config, &atoms, &owners, &node_atom);
        wire_pid_liveness(&owners, &pool.dir);
        let env_store = Arc::new(config.env_store);
        let thread_pool = ThreadTierPool::new(config.max_threads);
        #[cfg(feature = "fiber")]
        let wake_queue = FiberWakeQueue::new();
        let dir = Arc::clone(&pool.dir);
        let initial_atom_bytes = if let Some(ref q) = vm_quota {
            let proc_table = dir.process_table_bytes().0;
            let atom_alloc = atoms.memory().allocated;
            q.record_cat_alloc(
                dreamvm_core_heap::quota::QuotaCategory::Processes,
                proc_table,
            );
            q.record_cat_alloc(dreamvm_core_heap::quota::QuotaCategory::Atom, atom_alloc);
            atom_alloc
        } else {
            0
        };
        let creation_cell = Arc::new(AtomicU32::new(config.creation));
        let vm_id = alloc_vm_id();
        let timers = HostTimerService::new(
            vm_id,
            Arc::clone(&atoms),
            Arc::clone(&dir),
            node_atom.clone(),
            Arc::clone(&creation_cell),
        );
        let extensions = Arc::new(VmExtensions::new());
        extensions.insert_initial(config.extensions);
        let inner = Arc::new(CoreNodeInner {
            vm_id,
            node_atom,
            node_name_obj,
            creation_cell,
            atoms,
            nodes,
            dir,
            resources,
            owners,
            extensions,
            env_store,
            thread_pool,
            thread_acquire_timeout: config.thread_acquire_timeout,
            stopped: Arc::new(AtomicBool::new(false)),
            #[cfg(feature = "fiber")]
            wake_queue,
            timers,
            halt_status: std::sync::atomic::AtomicI64::new(i64::MIN),
            #[cfg(feature = "tokio")]
            tokio: tokio_handle.clone(),
            os_signals: Mutex::new(os_signals),
            signal_traps,
            #[cfg(feature = "beam-core")]
            attached_code_view: None,
            #[cfg(feature = "beam-core")]
            code_server: None,
            #[cfg(feature = "beam-core")]
            code_path: None,
            #[cfg(feature = "beam-core")]
            rustler_lease: Mutex::new(None),
            #[cfg(all(feature = "beam-core", feature = "ets"))]
            _ets_guard: None,
            #[cfg(feature = "beam-core")]
            subsystems: None,
            attached: false,
            external_native_hooks: std::sync::OnceLock::new(),
            boot_reports: Mutex::new(Vec::new()),
            on_stop_hooks: Mutex::new(Some(Vec::new())),
            birth_waiters: Mutex::new(Some(Vec::new())),
            shutdown_state: Mutex::new(ShutdownPhase::Running),
            shutdown_cvar: Condvar::new(),
            backend: CorePoolBackend::Native(Mutex::new(Some(pool))),
            slice_budget: SliceBudgetHandle::new(config.slice_policy),
            initial_beam_slice_budget: config.slice_policy.turn_budget_or_max(),
            thread_joins: Arc::new(Mutex::new(Vec::new())),
            thread_home_handoffs: ThreadHomeHandoffs::default(),
            cohort_accounts: Mutex::new(HashMap::new()),
            memory_quota: vm_quota,
            charged_atom_bytes: core::sync::atomic::AtomicUsize::new(initial_atom_bytes),
        });
        Self::finish_boot(
            inner,
            config.drain_timeout,
            #[cfg(feature = "tokio")]
            tokio_runtime,
        )
    }

    /// Hosts Rust processes on a BEAM VM whose schedulers another runtime owns.
    ///
    /// The returned [`CoreVm`] shares `vm`'s process directory, atoms, node
    /// table, and resources, so its Rust processes are ordinary peers of that
    /// VM's BEAM processes. Stopping it stops only its own timers, thread homes,
    /// and resource owners; the owning runtime keeps its schedulers and BEAM
    /// subsystems.
    #[cfg(feature = "beam-core")]
    pub fn attach(vm: AttachedVm) -> Result<Self, CoreBootError> {
        let config = CoreVmConfig::new();
        let vm_quota: Option<Arc<dreamvm_core_heap::quota::IsolateQuotaAccount>> = None;
        let initial_atom_bytes = 0usize;
        #[cfg(feature = "tokio")]
        let (tokio_handle, tokio_runtime) = vm_tokio(None, 1)?;
        let os_signals = None;
        let signal_traps = ProcessSignalTraps::default();
        let node_atom = Atom::from_utf8(vm.node_name.as_bytes())
            .map_err(|_| CoreBootError::InvalidNodeName(vm.node_name.clone()))?;
        let node_name_obj = NodeName::from_atom(node_atom.clone())
            .map_err(|_| CoreBootError::InvalidNodeName(vm.node_name.clone()))?;
        let creation_cell = Arc::new(AtomicU32::new(vm.creation));
        let vm_id = alloc_vm_id();
        let timers = HostTimerService::new(
            vm_id,
            Arc::clone(&vm.atoms),
            Arc::clone(&vm.dir),
            node_atom.clone(),
            Arc::clone(&creation_cell),
        );
        let owners = Arc::new(CoreResourceOwnerRegistry::new());
        owners.set_node_identity(node_atom.clone(), vm.creation);
        wire_pid_liveness(&owners, &vm.dir);
        let extensions = vm
            .code_server_view
            .as_ref()
            .map(|view| Arc::clone(&view.current().extensions))
            .unwrap_or_default();
        let inner = Arc::new(CoreNodeInner {
            vm_id,
            node_atom,
            node_name_obj,
            creation_cell,
            atoms: vm.atoms,
            nodes: vm.nodes,
            dir: vm.dir,
            resources: Arc::new(vm.resources),
            owners,
            extensions,
            env_store: Arc::new(config.env_store),
            thread_pool: ThreadTierPool::new(config.max_threads),
            thread_acquire_timeout: config.thread_acquire_timeout,
            stopped: Arc::new(AtomicBool::new(false)),
            #[cfg(feature = "fiber")]
            wake_queue: FiberWakeQueue::new(),
            timers,
            halt_status: std::sync::atomic::AtomicI64::new(i64::MIN),
            #[cfg(feature = "tokio")]
            tokio: tokio_handle.clone(),
            os_signals: Mutex::new(os_signals),
            signal_traps,
            attached_code_view: vm.code_server_view,
            code_server: None,
            code_path: None,
            rustler_lease: Mutex::new(None),
            #[cfg(feature = "ets")]
            _ets_guard: None,
            subsystems: None,
            attached: true,
            external_native_hooks: std::sync::OnceLock::new(),
            boot_reports: Mutex::new(Vec::new()),
            on_stop_hooks: Mutex::new(Some(Vec::new())),
            birth_waiters: Mutex::new(Some(Vec::new())),
            shutdown_state: Mutex::new(ShutdownPhase::Running),
            shutdown_cvar: Condvar::new(),
            backend: CorePoolBackend::Beam(Mutex::new(None)),
            slice_budget: SliceBudgetHandle::new(config.slice_policy),
            initial_beam_slice_budget: config.slice_policy.turn_budget_or_max(),
            thread_joins: Arc::new(Mutex::new(Vec::new())),
            thread_home_handoffs: ThreadHomeHandoffs::default(),
            cohort_accounts: Mutex::new(HashMap::new()),
            memory_quota: vm_quota,
            charged_atom_bytes: core::sync::atomic::AtomicUsize::new(initial_atom_bytes),
        });
        Self::finish_boot(
            inner,
            config.drain_timeout,
            #[cfg(feature = "tokio")]
            tokio_runtime,
        )
    }

    /// Borrows the cloneable [`CoreNode`] handle for this VM.
    #[inline(always)]
    #[must_use]
    pub const fn node(&self) -> &CoreNode {
        &self.node
    }

    /// Returns the shared live slice-budget handle for this VM.
    #[inline]
    #[must_use]
    pub fn slice_budget_handle(&self) -> SliceBudgetHandle {
        self.node.slice_budget_handle()
    }

    /// Returns the active preemption slice policy for this VM.
    #[inline]
    #[must_use]
    pub fn slice_policy(&self) -> SlicePolicy {
        self.node.slice_policy()
    }

    /// Returns the preemptive slice reduction budget, or `None` when cooperative scheduling is active.
    #[inline]
    #[must_use]
    pub fn slice_reductions(&self) -> Option<NonZeroU32> {
        self.node.slice_reductions()
    }

    /// Dynamically updates the preemptive slice reduction budget for subsequent scheduler turns.
    pub fn set_slice_reductions(&self, reds: NonZeroU32) -> Result<(), SlicePolicyError> {
        self.node.set_slice_reductions(reds)
    }

    /// Dynamically updates the scheduler slice policy (`Preemptive(N)` or `Cooperative`).
    pub fn set_slice_policy(&self, policy: SlicePolicy) -> Result<(), SlicePolicyError> {
        self.node.set_slice_policy(policy)
    }

    /// The process directory this VM's schedulers and Rust homes share.
    #[must_use]
    pub fn dir(&self) -> &Arc<PidSlotDirectory> {
        &self.node.inner.dir
    }

    /// The VM's atom table.
    #[must_use]
    pub fn atoms(&self) -> &Arc<AtomTable> {
        &self.node.inner.atoms
    }

    /// The VM's table of remote node identities.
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
    pub fn adopt_creation(&self, creation: u32) {
        let inner = &self.node.inner;
        inner.creation_cell.store(creation, Ordering::Release);
        inner.owners.set_creation(creation);
        #[cfg(feature = "beam-core")]
        if let Some(cs) = inner
            .code_server
            .clone()
            .or_else(|| inner.attached_code_view.as_ref().map(|view| view.current()))
        {
            cs.set_local_vm_identity(dreamvm_core_heap::etf_wire::VmIdentity::new(
                &inner.atoms,
                inner.node_atom.as_str(),
                creation,
            ));
        }
    }

    /// The pieces a distribution layer attaches to this VM with, or `None` for
    /// a VM attached to another runtime's schedulers.
    #[cfg(feature = "tokio")]
    #[must_use]
    pub fn distribution_parts(&self) -> Option<crate::distribution::DistributionParts> {
        let inner = &self.node.inner;
        match &inner.backend {
            #[cfg(feature = "beam-core")]
            CorePoolBackend::Beam(pool) => {
                let code = pool
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()?
                    .code_server_view();
                Some(crate::distribution::DistributionParts {
                    dir: Arc::clone(&inner.dir),
                    atoms: Arc::clone(&inner.atoms),
                    nodes: Arc::clone(&inner.nodes),
                    identity: crate::distribution::VmIdentityCell::new(
                        Arc::clone(&inner.dir),
                        Arc::clone(&inner.nodes),
                        code.clone(),
                        Arc::clone(&inner.creation_cell),
                        Arc::clone(&inner.owners),
                    ),
                    local_fun_resolver: crate::distribution::local_fun_resolver(code.clone()),
                    literal_resolver: crate::distribution::literal_resolver(code.clone()),
                    export_stub_maker: crate::distribution::export_stub_maker(
                        code.clone(),
                        Arc::clone(&inner.atoms),
                    ),
                    system_logger: crate::distribution::system_logger(
                        code,
                        Arc::clone(&inner.dir),
                        &inner.atoms,
                    ),
                    tokio: inner.tokio.clone(),
                })
            }
            CorePoolBackend::Native(pool) => {
                if pool
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_none()
                {
                    return None;
                }
                let initial = dreamvm_core_heap::etf_wire::VmIdentity::new(
                    &inner.atoms,
                    inner.node_atom.as_str(),
                    inner.creation(),
                );
                Some(crate::distribution::DistributionParts {
                    dir: Arc::clone(&inner.dir),
                    atoms: Arc::clone(&inner.atoms),
                    nodes: Arc::clone(&inner.nodes),
                    identity: crate::distribution::VmIdentityCell::new_native(
                        Arc::clone(&inner.dir),
                        Arc::clone(&inner.nodes),
                        initial,
                        Arc::clone(&inner.creation_cell),
                        Arc::clone(&inner.owners),
                    ),
                    local_fun_resolver: crate::distribution::native_local_fun_resolver(),
                    literal_resolver: crate::distribution::native_literal_resolver(),
                    export_stub_maker: crate::distribution::native_export_stub_maker(),
                    system_logger: crate::distribution::native_system_logger(
                        Arc::clone(&inner.dir),
                        &inner.atoms,
                    ),
                    tokio: inner.tokio.clone(),
                })
            }
        }
    }

    /// Installs an upper layer's subsystem hooks, such as a distribution
    /// node's remote send, link, and monitor routing, for the rest of this
    /// VM's life.
    ///
    /// They run after the VM's own ETS, file, socket, and port hooks, and
    /// answer every distribution call.
    ///
    /// # Errors
    ///
    /// Returns `hooks` unchanged when hooks are already installed, or when
    /// this VM is attached to another runtime's schedulers and has no hooks of
    /// its own.
    pub fn install_external_subsystem_hooks(
        &self,
        hooks: Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>,
    ) -> Result<(), Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>> {
        let inner = &self.node.inner;
        match &inner.backend {
            #[cfg(feature = "beam-core")]
            CorePoolBackend::Beam(_) => {
                let Some(subsystems) = &inner.subsystems else {
                    return Err(hooks);
                };
                subsystems.external.set(hooks)?;
                inner.dir.bump_subsystems_epoch();
                Ok(())
            }
            CorePoolBackend::Native(_) => {
                inner
                    .external_native_hooks
                    .set(())
                    .map_err(|()| Arc::clone(&hooks))?;
                inner.dir.set_subsystems(Some(hooks));
                Ok(())
            }
        }
    }

    /// Records a typed boot report from an attached upper-layer subsystem (such
    /// as the EPMD address and ownership of a named distribution node).
    ///
    /// Only `Copy` reports are accepted: [`Self::boot_report`] returns owned
    /// copies out of the shared store, so a recorded non-`Copy` value would be
    /// unreachable.
    pub fn record_boot_report<T: std::any::Any + Copy + Send + Sync>(&self, report: T) {
        self.node
            .inner
            .boot_reports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Box::new(report));
    }

    /// Returns the first recorded `Copy` boot report of type `T`, if any.
    #[must_use]
    pub fn boot_report<T: std::any::Any + Copy>(&self) -> Option<T> {
        self.node
            .inner
            .boot_reports
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find_map(|entry| entry.downcast_ref::<T>().copied())
    }

    /// Registers a teardown hook executed once when this VM stops or drops.
    ///
    /// If the VM has already drained its stop hooks, `callback` runs immediately
    /// on the caller's thread so no registered teardown callback is silently dropped.
    pub fn on_vm_stop(&self, callback: impl FnOnce() + Send + 'static) {
        self.node.inner.register_on_stop_hook(callback);
    }

    /// Performs a bounded graceful drain and joins all scheduler and `ThreadHome` threads.
    ///
    /// # Panics
    ///
    /// Once the stop has completed, resumes the first panic raised by a stop
    /// hook or a scheduler thread, after every thread has been joined.
    pub fn stop(self) -> CoreShutdownOutcome {
        let deadline = ShutdownDeadline::from_timeout(Some(self.drain_timeout));
        self.stop_until(deadline)
    }

    /// [`Self::stop`] within what is left of a stop that already began.
    pub(crate) fn stop_until(mut self, deadline: ShutdownDeadline) -> CoreShutdownOutcome {
        self.shutdown_inner(Some(deadline), true)
    }

    /// Verifies every link-time `#[beam_module]` import declaration against this VM's
    /// `CodeServer` and linked BIF table.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_nif::BeamExportVerificationError`] if any declared import is missing
    /// or has a mismatched arity.
    pub fn verify_beam_module_exports(
        &self,
    ) -> Result<(), dreamvm_nif::BeamExportVerificationError> {
        self.node
            .inner
            .verify_imports(dreamvm_nif::registered_beam_module_imports())
    }

    /// Verifies an explicit slice/iterator of [`dreamvm_nif::BeamModuleImportDeclaration`]s.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_nif::BeamExportVerificationError`] on missing or mismatched exports.
    pub fn verify_beam_module_exports_for<'a>(
        &self,
        declarations: impl IntoIterator<Item = &'a dreamvm_nif::BeamModuleImportDeclaration>,
    ) -> Result<(), dreamvm_nif::BeamExportVerificationError> {
        self.node.inner.verify_imports(declarations)
    }

    /// Boots a [`CoreVm`] from `config`, runs `body(node)` asynchronously, and guarantees
    /// bounded graceful [`Self::stop`] on both `Ok` and early `?` `Err` returns. The
    /// body's result is returned with the stop's: a failed shutdown task is a
    /// [`CoreShutdownError`], not [`CoreShutdownOutcome::TimedOut`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreBootError`] if booting the VM fails.
    pub async fn run<F, R>(
        config: CoreVmConfig,
        body: F,
    ) -> Result<(R, Result<CoreShutdownOutcome, CoreShutdownError>), CoreBootError>
    where
        F: AsyncFnOnce(CoreNode) -> R,
    {
        let vm = crate::oneshot::spawn_blocking_async(move || Self::start(config))
            .await
            .map_err(|_| {
                CoreBootError::TokioRuntime(std::io::Error::other("startup task failed"))
            })??;
        let node = vm.node().clone();
        let out = body(node).await;
        let shutdown = crate::oneshot::spawn_blocking_async(move || vm.stop())
            .await
            .map_err(|source| CoreShutdownError {
                reason: source.to_string(),
            });
        Ok((out, shutdown))
    }

    /// Blocking twin of [`Self::run`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreBootError`] if booting the VM fails.
    pub fn run_blocking<F, R>(
        config: CoreVmConfig,
        body: F,
    ) -> Result<(R, CoreShutdownOutcome), CoreBootError>
    where
        F: FnOnce(CoreNode) -> R,
    {
        let vm = crate::blocking::run(|| Self::start(config))?;
        let node = vm.node().clone();
        let out = body(node);
        let shutdown = crate::blocking::run(|| vm.stop());
        Ok((out, shutdown))
    }

    fn shutdown_inner(
        &mut self,
        drain: Option<ShutdownDeadline>,
        wait_if_in_progress: bool,
    ) -> CoreShutdownOutcome {
        #[cfg(feature = "grains")]
        if !self.node.inner.stopped.load(Ordering::Acquire) {
            crate::grain_host::GrainHost::shutdown_grains_if_present(
                &self.node,
                drain.is_some(),
                drain.map_or(self.drain_timeout, ShutdownDeadline::time_left),
            );
        }
        self.node.inner.shutdown_with_runtime(
            drain,
            wait_if_in_progress,
            #[cfg(feature = "tokio")]
            self.tokio_runtime.take(),
        )
    }
}

impl Drop for CoreVm {
    fn drop(&mut self) {
        let _ = self.shutdown_inner(None, false);
        #[cfg(feature = "tokio")]
        // A runtime cannot be dropped inside another runtime's context.
        if let Some(runtime) = self.tokio_runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Deterministic single-seed `SimCluster` wrapper for repeatable polyglot
/// Rust + `.beam` tests (`feature = "beam-core"`).
#[cfg(feature = "beam-core")]
pub struct CoreSimVm {
    /// Underlying deterministic `SimCluster`.
    pub cluster: SimCluster,
}

/// Why [`CoreSimVm::load_beam_bytes`] rejected a `.beam` module.
#[cfg(feature = "beam-core")]
#[derive(Debug, thiserror::Error)]
pub enum SimBeamLoadError {
    /// Bytecode container or chunk validation failed.
    #[error("{0:?}")]
    Beam(dreamvm_core_code::beam_loader::BeamLoadError),
    /// Code registration or `-on_load` execution failed.
    #[error("{0:?}")]
    OnLoad(dreamvm_core_exec::cluster::CodeOnLoadFailure),
}

#[cfg(feature = "beam-core")]
impl CoreSimVm {
    /// Creates a deterministic `CoreSimVm` with `num_schedulers` shards and `seed`.
    ///
    /// Sets the local VM identity to `nonode@nohost` with creation `1` so that
    /// PIDs, ports, and references carry correct provenance through the codec.
    #[must_use]
    pub fn new(num_schedulers: usize, seed: u64) -> Self {
        let cluster = SimCluster::new(num_schedulers.max(1), seed);
        let vm_id =
            dreamvm_core_heap::etf_wire::VmIdentity::new(&cluster.atoms, "nonode@nohost", 1);
        cluster.code_server.set_local_vm_identity(vm_id);
        Self { cluster }
    }

    /// Parses and loads `.beam` bytes (including `-on_load` hooks) into `SimCluster`.
    pub fn load_beam_bytes(&mut self, bytes: &[u8]) -> Result<Arc<CodeModule>, SimBeamLoadError> {
        let code_mod =
            load_beam_module(bytes, &self.cluster.atoms).map_err(SimBeamLoadError::Beam)?;
        self.cluster
            .load_beam_module(code_mod, 4_000, 10_000)
            .map_err(SimBeamLoadError::OnLoad)
    }

    /// Runs deterministic cluster turns until quiescent or `max_turns` is reached.
    pub fn run_until_quiescent(&mut self, max_turns: usize) -> usize {
        self.cluster
            .run_until_quiescent(DEFAULT_SLICE_REDUCTIONS, max_turns)
    }
}

#[cfg(all(test, feature = "beam-core", feature = "fiber"))]
mod tty_tests {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    use crate::{ProcessSpec, Vm, VmConfig};

    /// Each scheduler thread carries a `prim_tty` output binding whose writes
    /// route to the VM's host writer, as the CLI's VM does, so tty output
    /// reaches the embedding application rather than the process's stdout.
    #[test]
    fn scheduler_threads_bind_tty_output_to_the_host_writer() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
        let node = vm.node();
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        node.core()
            .inner
            .code_server
            .as_ref()
            .expect("BEAM VM")
            .set_host_writer(Arc::new(move |_is_stderr, bytes: &[u8]| {
                sink.lock().expect("capture").extend_from_slice(bytes);
                Ok(())
            }));
        let (tx, rx) = mpsc::channel();
        // A fiber runs on its scheduler thread, where the binding lives.
        node.spawn_process_blocking(ProcessSpec::fiber(move |_fiber| {
            let bound = dreamvm_bif_stdlib::prim_tty_nif::bind_thread_output(None);
            if let Some(output) = &bound {
                output(false, b"through the host").expect("host writer accepts output");
            }
            let _ = tx.send(bound.is_some());
            dreamvm_bif_stdlib::prim_tty_nif::bind_thread_output(bound);
            Ok(())
        }))
        .expect("fiber starts");
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
        assert_eq!(&*captured.lock().expect("capture"), b"through the host");
    }
}

#[cfg(all(test, feature = "beam-core"))]
mod stopped_eval_tests {
    use std::time::Duration;

    use crate::sdk::EvalError;
    use crate::{ShutdownOutcome, Vm, VmConfig};
    use dreamvm_nif::core_codec::OwnedTerm;

    /// A stopped VM answers the typed eval with `VmStopped` even when its
    /// backend is native, like every other eval entry.
    #[test]
    fn a_stopped_native_vm_answers_typed_eval_with_vm_stopped() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("native VM boots");
        let node = vm.node().clone();
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
        let result = node.core().eval_beam_blocking::<OwnedTerm, OwnedTerm>(
            "erlang",
            "node",
            &[],
            Duration::from_secs(1),
        );
        assert!(
            matches!(result, Err(EvalError::VmStopped)),
            "a stopped VM must answer VmStopped, got {result:?}"
        );
    }
}

#[cfg(all(test, feature = "beam-core"))]
mod undef_tests {
    use std::time::Duration;

    use crate::{EvalError, Vm, VmConfig};
    use dreamvm_nif::core_codec::OwnedTerm;
    use dreamvm_test_support::fixtures::fixture_bytes;

    #[test]
    fn undef_suggests_only_loaded_elixir_module() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
        let node = vm.node();
        let bytes = fixture_bytes("Elixir.PortedNif.Native");
        let eval = || {
            node.eval_blocking::<_, OwnedTerm>(
                "PortedNif.Native",
                "load",
                (),
                Duration::from_secs(1),
            )
        };
        assert!(matches!(eval(), Err(EvalError::Undef { hint: None, .. })));
        node.load_beam_bytes_blocking(bytes)
            .expect("load Elixir fixture");
        assert!(matches!(
            eval(),
            Err(EvalError::Undef { hint: Some(hint), .. })
                if hint == "did you mean 'Elixir.PortedNif.Native'?"
        ));
    }

    #[test]
    fn undef_lists_exported_arities() {
        let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
        let node = vm.node();
        node.load_beam_bytes_blocking(fixture_bytes("arith"))
            .expect("load arith");
        let result: Result<OwnedTerm, _> =
            node.eval_blocking("arith", "add", (), Duration::from_secs(1));
        assert!(matches!(
            result,
            Err(EvalError::Undef { hint: Some(hint), .. }) if hint == "available arities: 2"
        ));
    }
}

#[cfg(test)]
mod custody_unit_tests {
    use super::*;

    /// A graceful stop's deadline `timeout` from now.
    fn drain_within(timeout: Duration) -> Option<ShutdownDeadline> {
        Some(ShutdownDeadline::from_timeout(Some(timeout)))
    }
    use crate::core_host::gen_server::{
        CoreCallReply, CoreCastAction, CoreServiceCtx, CoreServiceInitCtx,
    };
    use dreamvm_core_actor::GenCallFrom;
    use dreamvm_nif::core_codec::encode_to_detached_slab;

    #[test]
    fn slab_transfer_failures_are_never_reported_as_a_stopped_vm() {
        let mut owner = RegionOwner::with_capacity(16, 16);
        let dangling = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, 9);
        let malformed = raw_word_to_slab_on_owner(&mut owner, dangling)
            .map(drop)
            .unwrap_err();
        assert_eq!(malformed, SlabTransferError::MalformedTerm);
        assert!(matches!(
            EvalError::from(malformed),
            EvalError::InvalidReply(_)
        ));
        assert!(matches!(
            dreamvm_nif::imports::ImportError::from(malformed),
            dreamvm_nif::imports::ImportError::InvalidReply
        ));
        let limit = SlabTransferError::from(
            dreamvm_core_bif::nif_rustler_bridge::NifError::RaiseAtom("system_limit"),
        );
        assert!(matches!(
            EvalError::from(limit),
            EvalError::Encode(dreamvm_nif::core_codec::CoreEncodeError::SystemLimit)
        ));
    }

    #[test]
    fn host_timer_read_and_cancel_require_canonical_ref_equality() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let local_node = Atom::known("nonode@nohost");
        let creation = Arc::new(AtomicU32::new(7));
        let svc = HostTimerService::new(
            1,
            Arc::clone(&atoms),
            Arc::clone(&dir),
            local_node.clone(),
            Arc::clone(&creation),
        );
        let slab = encode_to_detached_slab(&1_u64, Arc::clone(&atoms), None).unwrap();
        let tref = svc
            .arm_for_host(
                FiberDest::Named("nobody".to_owned()),
                Duration::from_secs(30),
                slab,
                false,
            )
            .expect("arm timer");

        let ids = tref.ids();
        let wrong_creation =
            ErlRef::new(local_node.clone(), 99, &[ids[0], ids[1], ids[2]]).unwrap();
        let wrong_high_word = ErlRef::new(local_node.clone(), 7, &[ids[0], ids[1], 1]).unwrap();
        let equal_short = ErlRef::new(local_node.clone(), 7, &[ids[0], ids[1]]).unwrap();
        let equal_padded = ErlRef::new(local_node, 7, &[ids[0], ids[1], ids[2], 0]).unwrap();

        assert_eq!(svc.read_timer(&wrong_creation).unwrap(), None);
        assert_eq!(svc.read_timer(&wrong_high_word).unwrap(), None);
        assert_eq!(svc.cancel_timer(&wrong_creation).unwrap(), None);
        assert_eq!(svc.cancel_timer(&wrong_high_word).unwrap(), None);
        // Equivalent zero-padded encoding still matches canonically.
        assert!(svc.read_timer(&equal_short).unwrap().is_some());
        assert_eq!(equal_padded, tref, "trailing zeros keep a reference equal");
        assert!(svc.cancel_timer(&equal_padded).unwrap().is_some());
        assert_eq!(svc.read_timer(&tref).unwrap(), None);
        svc.shutdown_and_join();
    }

    #[test]
    fn host_timer_service_compacts_cancelled_deadlines_and_stays_closed_after_shutdown() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let local_node = Atom::known("nonode@nohost");
        let creation = Arc::new(AtomicU32::new(0));
        let svc = HostTimerService::new(
            1,
            Arc::clone(&atoms),
            Arc::clone(&dir),
            local_node,
            Arc::clone(&creation),
        );
        for _ in 0..200 {
            let slab = encode_to_detached_slab(&1_u64, Arc::clone(&atoms), None).unwrap();
            let tref = svc
                .arm_for_host(
                    FiberDest::Named("nobody".to_owned()),
                    Duration::from_secs(600),
                    slab,
                    false,
                )
                .unwrap();
            assert!(svc.cancel_timer(&tref).unwrap().is_some());
        }
        {
            let g = svc.state.lock().unwrap();
            assert!(g.active.is_empty());
            assert!(
                g.deadlines.len() <= 64,
                "cancelled deadline heap must stay bounded, got {}",
                g.deadlines.len()
            );
        }
        svc.shutdown_and_join();
        let late_slab = encode_to_detached_slab(&1_u64, Arc::clone(&atoms), None).unwrap();
        assert!(matches!(
            svc.arm_for_host(
                FiberDest::Named("nobody".to_owned()),
                Duration::from_secs(10),
                late_slab,
                false,
            ),
            Err(HostTimerError::Stopped)
        ));
        assert!(svc.state.lock().unwrap().worker.is_none());
    }

    /// A native process that waits for messages until it is killed.
    fn spawn_idle_process(vm: &CoreVm) -> RawWord {
        vm.node()
            .spawn_process(CoreProcessSpec::async_fn(|ctx| async move {
                loop {
                    let _ = ctx.recv_raw().await;
                }
            }))
            .unwrap()
            .raw_pid()
    }

    /// Kills `pid` and waits until the directory no longer has it alive.
    fn kill_and_await_exit(inner: &CoreNodeInner, pid: RawWord) {
        inner.kill_raw(pid);
        let give_up = Instant::now() + Duration::from_secs(5);
        while inner.dir.is_alive(pid) {
            assert!(Instant::now() < give_up, "the process did not exit");
            std::thread::yield_now();
        }
    }

    fn arm_host_timer(inner: &CoreNodeInner, dest: FiberDest) {
        let slab = encode_to_detached_slab(&1_u64, Arc::clone(&inner.atoms), None).unwrap();
        inner
            .timers
            .arm_for_host(dest, Duration::from_secs(600), slab, false)
            .unwrap();
    }

    /// A native-only VM has no exit hook, so a timer to a process that exited
    /// is dropped, with its payload, once the armed timers double rather than
    /// held until its delay runs out.
    #[test]
    fn host_timer_service_releases_timers_of_exited_destinations() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = Arc::clone(&vm.node().inner);
        let victim = spawn_idle_process(&vm);
        for _ in 0..TIMER_SWEEP_FLOOR {
            arm_host_timer(&inner, FiberDest::RawPid(victim));
        }
        assert_eq!(
            inner.timers.state.lock().unwrap().active.len(),
            TIMER_SWEEP_FLOOR
        );
        kill_and_await_exit(&inner, victim);
        arm_host_timer(&inner, FiberDest::Named("nobody".to_owned()));
        {
            let g = inner.timers.state.lock().unwrap();
            assert_eq!(
                g.active.len(),
                1,
                "timers to the exited process are released; the named one is kept"
            );
            assert!(g.deadlines.len() <= 1 + 64);
        }
        let _ = vm.stop();
    }

    /// A timer armed to a process that has already exited is not retained, so
    /// a quiet VM does not hold its payload until the delay runs out; the
    /// reference is still returned, as `erlang:send_after/3` does.
    #[test]
    fn arming_a_timer_to_an_exited_process_retains_nothing() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = Arc::clone(&vm.node().inner);
        let victim = spawn_idle_process(&vm);
        kill_and_await_exit(&inner, victim);

        arm_host_timer(&inner, FiberDest::RawPid(victim));

        let g = inner.timers.state.lock().unwrap();
        assert!(g.active.is_empty(), "the dead pid's timer is not retained");
        assert!(g.deadlines.is_empty());
        assert!(
            g.worker.is_none(),
            "nothing was armed that needs the worker"
        );
        drop(g);
        let _ = vm.stop();
    }

    /// A process's exit cancels the timers addressed to it, with their
    /// payloads, however far off they would fire; a name's timer stays.
    #[cfg(feature = "beam-core")]
    #[test]
    fn a_process_exit_cancels_the_timers_addressed_to_it() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = Arc::clone(&vm.node().inner);
        let exiting = spawn_idle_process(&vm);
        let other = spawn_idle_process(&vm);
        arm_host_timer(&inner, FiberDest::RawPid(exiting));
        arm_host_timer(&inner, FiberDest::RawPid(exiting));
        arm_host_timer(&inner, FiberDest::RawPid(other));
        arm_host_timer(&inner, FiberDest::Named("nobody".to_owned()));
        assert_eq!(inner.timers.state.lock().unwrap().active.len(), 4);
        inner.timers.cancel_for_pid(exiting);
        {
            let g = inner.timers.state.lock().unwrap();
            assert_eq!(g.active.len(), 2, "only the exiting process's timers go");
            assert!(g.deadlines.len() <= 2 + 64);
        }
        let _ = vm.stop();
    }

    /// A failed support-module load names the module it was loading.
    #[cfg(feature = "beam-core")]
    #[test]
    fn support_module_names_match_their_beams() {
        let atoms = AtomTable::with_bootstrap();
        for (name, bytes) in SUPPORT_MODULE_NAMES
            .into_iter()
            .zip(crate::support_modules::SUPPORT_MODULES.iter().copied())
        {
            let module = load_beam_module(bytes, &atoms).expect("a support module loads");
            assert_eq!(module.name_atom, atoms.intern(name), "{name}");
        }
    }

    /// The exit hook reaches the timers: a BEAM VM releases the timers to a
    /// killed process at once, not when their delay runs out.
    #[cfg(feature = "beam-core")]
    #[test]
    fn a_killed_process_releases_its_timers_through_the_exit_hook() {
        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = Arc::clone(&vm.node().inner);
        let victim = vm
            .node()
            .spawn_process(CoreProcessSpec::async_fn(|ctx| async move {
                loop {
                    let _ = ctx.recv_raw().await;
                }
            }))
            .unwrap();
        let slab = encode_to_detached_slab(&1_u64, Arc::clone(&inner.atoms), None).unwrap();
        inner
            .timers
            .arm_for_host(
                FiberDest::RawPid(victim.raw_pid()),
                Duration::from_secs(600),
                slab,
                false,
            )
            .unwrap();
        assert_eq!(inner.timers.state.lock().unwrap().active.len(), 1);
        inner.kill_raw(victim.raw_pid());
        let give_up = Instant::now() + Duration::from_secs(5);
        while !inner.timers.state.lock().unwrap().active.is_empty() {
            assert!(Instant::now() < give_up, "the exit left the timer armed");
            std::thread::yield_now();
        }
        let _ = vm.stop();
    }

    /// A cohort whose lease failed once is not unattributed for the VM's life.
    #[test]
    fn unattributed_cohort_account_is_leased_again() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = &vm.node().inner;
        let (_, pid, _) = inner.dir.try_reserve_pid_round_robin().unwrap();
        let cohort = inner.atoms.intern("cohort_refresh_probe");
        inner
            .cohort_accounts
            .lock()
            .unwrap()
            .insert(cohort, Arc::new(dreamvm_alloc::NativeAccount::none()));
        let slot_id = inner.publish_cohort_account(pid, cohort);
        assert_ne!(slot_id, 0, "a free origin slot replaces the empty entry");
        assert_eq!(inner.publish_cohort_account(pid, cohort), slot_id);
        let _ = vm.stop();
    }

    /// The startup count is clamped to the schedulers, as `schedulers` is to one.
    #[test]
    fn startup_online_schedulers_stay_within_the_schedulers() {
        let config = CoreVmConfig::new().schedulers(2);
        assert_eq!(config.startup_online_schedulers(), None);
        let config = config.online_schedulers(100);
        assert_eq!(config.startup_online_schedulers(), Some(2));
        let config = config.online_schedulers(0);
        assert_eq!(config.startup_online_schedulers(), Some(1));
        let vm =
            CoreVm::start_native(CoreVmConfig::new().schedulers(2).online_schedulers(100)).unwrap();
        assert_eq!(vm.node().inner.dir.online_schedulers(), 2);
        let _ = vm.stop();
    }

    #[cfg(all(feature = "ports", unix))]
    #[test]
    fn port_open_errors_keep_the_os_error_name() {
        use std::io::{Error, ErrorKind};
        let name = |err: Error| port_io_error_name(&err).into_owned();
        // POSIX errno numbers: ENOENT, EEXIST, EMFILE.
        assert_eq!(name(Error::from_raw_os_error(2)), "enoent");
        assert_eq!(name(Error::from_raw_os_error(17)), "eexist");
        assert_eq!(name(Error::from_raw_os_error(24)), "emfile");
        assert_eq!(name(Error::from_raw_os_error(100_000)), "errno_100000");
        assert_eq!(name(Error::from(ErrorKind::NotFound)), "enoent");
        assert_eq!(name(Error::from(ErrorKind::PermissionDenied)), "eacces");
        assert_eq!(name(Error::from(ErrorKind::Unsupported)), "einval");
    }

    /// Adopting a creation updates the code server of a VM another runtime owns.
    #[cfg(feature = "beam-core")]
    #[test]
    fn attached_adopt_creation_updates_the_attached_code_view() {
        let owner = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let owner_inner = &owner.node().inner;
        let CorePoolBackend::Beam(pool) = &owner_inner.backend else {
            panic!("a BEAM VM");
        };
        let view = pool
            .lock()
            .unwrap()
            .as_ref()
            .expect("running pool")
            .code_server_view();
        let attached = CoreVm::attach(AttachedVm {
            node_name: owner_inner.node_atom.as_str().to_owned(),
            creation: owner_inner.creation(),
            dir: Arc::clone(&owner_inner.dir),
            atoms: Arc::clone(&owner_inner.atoms),
            nodes: Arc::clone(&owner_inner.nodes),
            resources: (*owner_inner.resources).clone(),
            code_server_view: Some(view.clone()),
        })
        .unwrap();
        attached.adopt_creation(0x0abc_def1);
        assert_eq!(view.current().local_vm_identity().creation, 0x0abc_def1);
        let _ = attached.stop();
        let _ = owner.stop();
    }

    #[test]
    fn host_timer_service_preserves_worker_spawn_io_error() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let svc = HostTimerService::new(
            1,
            Arc::clone(&atoms),
            Arc::clone(&dir),
            Atom::known("nonode@nohost"),
            Arc::new(AtomicU32::new(0)),
        );
        let slab = encode_to_detached_slab(&1_u64, Arc::clone(&atoms), None).unwrap();
        let err = svc
            .arm_for_host_with_spawner(
                FiberDest::Named("nobody".to_owned()),
                Duration::from_secs(10),
                slab,
                false,
                |_entry| {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "EAGAIN",
                    ))
                },
            )
            .expect_err("live worker spawn refusal must not be collapsed to Stopped");
        assert!(
            matches!(err, HostTimerError::WorkerSpawn(ref io) if io.kind() == std::io::ErrorKind::WouldBlock),
            "expected HostTimerError::WorkerSpawn(WouldBlock), got {err:?}"
        );
        assert!(svc.state.lock().unwrap().worker.is_none());
        assert!(svc.state.lock().unwrap().active.is_empty());
        svc.shutdown_and_join();
    }

    #[cfg(feature = "fiber")]
    #[test]
    fn fiber_wake_queue_deduplicates_deadline_and_stays_closed_after_shutdown() {
        let atoms = Arc::new(AtomTable::with_bootstrap());
        let dir = PidSlotDirectory::new(
            1,
            atoms.intern("kill"),
            atoms.intern("killed"),
            atoms.intern("noproc"),
        );
        let q = FiberWakeQueue::new();
        let pid = RawWord::local_pid(0, 7, 1);
        let dl = Instant::now() + Duration::from_secs(60);
        for _ in 0..10 {
            q.schedule(dl, pid, 1, &dir).unwrap();
        }
        {
            let g = q.state.lock().unwrap();
            assert_eq!(g.active.len(), 1);
            assert_eq!(g.deadlines.len(), 1);
        }
        q.cancel(pid, 1);
        assert!(q.state.lock().unwrap().active.is_empty());
        q.shutdown_and_join();
        let err = q
            .schedule(dl, pid, 1, &dir)
            .expect_err("stopped wake queue must refuse new deadlines");
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
        assert!(q.state.lock().unwrap().worker.is_none());
    }

    #[test]
    fn foreign_process_handle_as_core_dest_is_rejected_by_other_vm() {
        let vm_a = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let vm_b = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let handle_a = vm_a
            .node()
            .spawn_process(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();
        let _handle_b = vm_b
            .node()
            .spawn_process(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();

        let send_err = vm_b.node().send(&handle_a, &42_i64).unwrap_err();
        assert!(
            matches!(
                send_err,
                SendError::Destination(NodeDestError::ForeignProcessHandle { .. })
            ),
            "expected ForeignProcessHandle on send, got {send_err:?}"
        );
        let call_err = vm_b
            .node()
            .call_blocking::<i64, i64>(&handle_a, &42_i64, Duration::from_millis(200))
            .unwrap_err();
        assert!(
            matches!(
                call_err,
                CallError::Destination(NodeDestError::ForeignProcessHandle { .. })
            ),
            "expected ForeignProcessHandle on call, got {call_err:?}"
        );
        let _ = vm_a.stop();
        let _ = vm_b.stop();
    }

    #[test]
    fn decode_reply_detailed_invokes_custom_decoder_once() {
        use std::sync::atomic::AtomicUsize;

        static CALLS: AtomicUsize = AtomicUsize::new(0);
        CALLS.store(0, Ordering::SeqCst);

        struct FailOnceThenOk;
        impl<'a> NifBeamDecode<'a> for FailOnceThenOk {
            fn decode_beam<'turn>(
                _dec: &dreamvm_nif::core_codec::TurnDecoder<'a, 'turn>,
                _word: dreamvm_core_word::BrandWord<'turn>,
            ) -> Result<Self, CoreDecodeError> {
                if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
                    Err(CoreDecodeError::WrongType {
                        expected: "first_attempt",
                        actual: "integer",
                    })
                } else {
                    Ok(Self)
                }
            }
        }

        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let det = vm.node().inner.encode_detached(&42_i64).unwrap();
        let err = vm
            .node()
            .inner
            .decode_reply_detailed::<FailOnceThenOk>(&det)
            .err()
            .expect("first decode error must not be retried");
        assert!(matches!(err, EvalError::ResultDecode(_)), "{err:?}");
        assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        let _ = vm.stop();
    }

    #[cfg(feature = "tokio")]
    #[test]
    fn adopting_an_identity_records_it_in_the_native_vm_node_table() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let parts = vm.distribution_parts().expect("a native VM can distribute");
        parts
            .identity
            .adopt(dreamvm_core_heap::etf_wire::VmIdentity::new(
                &parts.atoms,
                "renamed@host",
                7,
            ));
        assert_eq!(parts.nodes.local(), Some(("renamed@host".to_owned(), 7)));
        assert_eq!(parts.identity.current().node_name, "renamed@host");
        let _ = vm.stop();
    }

    #[test]
    fn shutdown_completes_retirement_after_hook_panic_and_runs_late_hooks() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let second_hook_ran = Arc::new(AtomicBool::new(false));
        let late_hook_ran = Arc::new(AtomicBool::new(false));
        let second_clone = Arc::clone(&second_hook_ran);
        vm.on_vm_stop(|| panic!("boom from stop hook"));
        vm.on_vm_stop(move || {
            second_clone.store(true, Ordering::SeqCst);
        });

        let inner = Arc::clone(&vm.node().inner);
        let panicked = catch_unwind(AssertUnwindSafe(|| {
            inner.shutdown(drain_within(Duration::from_secs(1)), true)
        }));
        assert!(panicked.is_err(), "hook panic should propagate to caller");
        assert!(
            second_hook_ran.load(Ordering::SeqCst),
            "subsequent stop hook must still run after earlier hook panics"
        );
        assert!(
            inner.timers.state.lock().unwrap().stopped,
            "host timers must still shut down after hook panic"
        );
        assert_eq!(
            inner.shutdown(drain_within(Duration::from_secs(1)), true),
            CoreShutdownOutcome::Drained
        );
        let late_clone = Arc::clone(&late_hook_ran);
        vm.on_vm_stop(move || {
            late_clone.store(true, Ordering::SeqCst);
        });
        assert!(
            late_hook_ran.load(Ordering::SeqCst),
            "late on_vm_stop registration must execute immediately after drain"
        );
    }

    /// Kills the process [`CoreNode::with_process`] lends to `blocked`, once it
    /// is running, and returns what `blocked` then reports.
    fn with_lent_process_killed<T: Send>(node: &CoreNode, blocked: impl FnOnce() -> T + Send) -> T {
        let before = node.inner.dir.all_live_pids();
        std::thread::scope(|scope| {
            let caller = scope.spawn(blocked);
            let give_up = Instant::now() + Duration::from_secs(5);
            let lent = loop {
                let live = node.inner.dir.all_live_pids();
                if let Some(pid) = live.into_iter().find(|pid| !before.contains(pid)) {
                    break pid;
                }
                assert!(Instant::now() < give_up, "no process was lent");
                std::thread::yield_now();
            };
            node.inner.kill_raw(lent);
            caller.join().unwrap()
        })
    }

    #[test]
    fn losing_only_the_lent_process_is_not_a_stopped_vm() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = &vm.node().clone();
        let silent = node
            .spawn_process(CoreProcessSpec::async_fn(|ctx| async move {
                loop {
                    let _ = ctx.recv_raw().await;
                }
            }))
            .unwrap();
        let pid = silent.raw_pid();
        let timeout = Duration::from_secs(30);

        let called = with_lent_process_killed(node, || {
            node.call_blocking::<_, i64>(ProcessDest::raw_pid(pid), &1_i64, timeout)
        });
        assert!(
            matches!(called, Err(CallError::WorkerUnavailable(_))),
            "{called:?}"
        );
        let called = with_lent_process_killed(node, || {
            let request = DetachedTerm::immediate(RawWord::small(1));
            let deadline = dreamvm_core_actor::instant_after(timeout);
            block_on_host_thread(
                node.call_raw_async_until(ProcessDest::raw_pid(pid), request, deadline),
                Some(deadline),
            )
            .map(drop)
        });
        assert!(
            matches!(called, Err(CallError::WorkerUnavailable(_))),
            "{called:?}"
        );
        let waited = with_lent_process_killed(node, || node.wait_raw_until(pid, None));
        assert!(
            matches!(waited, Err(WaitError::ProcessClosed)),
            "{waited:?}"
        );
        let refused = CoreScopeError::Spawn(CoreSpawnError::ProcessLimitReached);
        assert!(matches!(
            node.inner.wait_scope_error(refused),
            WaitError::WorkerLimit(_)
        ));

        node.inner.kill_raw(pid);
        let _ = vm.stop();
        assert!(matches!(
            node.inner.wait_scope_error(CoreScopeError::Closed),
            WaitError::VmStopped
        ));
        assert!(matches!(
            node.inner.call_scope_error(CoreScopeError::Closed),
            CallError::VmStopped
        ));
    }

    #[test]
    fn a_killed_thread_process_does_not_report_a_stopped_vm() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node();
        let (asked_tx, asked_rx) = std::sync::mpsc::channel();
        let silent = node
            .spawn_process(CoreProcessSpec::async_fn(move |ctx| async move {
                loop {
                    let _ = ctx.recv_raw().await;
                    let _ = asked_tx.send(());
                }
            }))
            .unwrap();
        let server = silent.raw_pid();
        let (tx, rx) = std::sync::mpsc::channel();
        let caller = node
            .spawn_process(CoreProcessSpec::thread(move |ctx| {
                let timeout = Duration::from_secs(30);
                let called = ctx.call::<_, i64>(ProcessDest::raw_pid(server), &1_i64, timeout);
                let _ = tx.send(called);
                Ok(())
            }))
            .unwrap();
        asked_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        node.inner.kill_raw(caller.raw_pid());
        let called = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matches!(called, Err(CallError::WorkerUnavailable(_))),
            "{called:?}"
        );
        node.inner.kill_raw(server);
        let _ = vm.stop();
    }

    /// An OS-thread callback can outlive its killed process; registering a
    /// name then reports the exit, not a name conflict.
    #[test]
    fn a_killed_thread_process_registering_a_name_reports_its_exit() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let (tx, rx) = std::sync::mpsc::channel();
        let caller = node
            .spawn_process(CoreProcessSpec::thread(move |ctx| {
                let _ = go_rx.recv();
                let _ = tx.send((ctx.register("late_name"), ctx.register("undefined")));
                Ok(())
            }))
            .unwrap();
        let pid = caller.raw_pid();
        node.inner.kill_raw(pid);
        let give_up = Instant::now() + Duration::from_secs(5);
        while node.inner.dir.is_alive(pid) {
            assert!(Instant::now() < give_up, "the kill never took effect");
            std::thread::yield_now();
        }
        go_tx.send(()).unwrap();
        let (registered, reserved) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(registered, Err(CoreRegisterError::ProcessExited));
        assert_eq!(reserved, Err(CoreRegisterError::InvalidName));
        assert!(node.whereis("late_name").is_none());
        let _ = vm.stop();
    }

    #[test]
    fn an_exited_process_gets_no_new_resource_owner() {
        fn check(node: &CoreNode) {
            let owns = |pid: RawWord| {
                let owner = node.inner.owners.owner_for(CorePid::from_raw(pid).unwrap());
                dreamvm_resources::core_resource::CoreResource::new_owned(Owned, &owner).map(drop)
            };
            let (_, reserved, _) = node.inner.reserve_pid().unwrap();
            assert!(owns(reserved).is_ok(), "a reserved pid is already alive");
            // Released without an exit sweep, so only the process table knows.
            node.inner.dir.release_pid(reserved);
            assert!(matches!(
                owns(reserved),
                Err(dreamvm_resources::core_resource::ResourceOwnerError::OwnerExited)
            ));
        }
        struct Owned;
        impl dreamvm_resources::NifResource for Owned {
            const RESOURCE_NAME: &'static str = "liveness_owned";
            const LAYOUT_HASH: u64 = 1;
            fn live_count() -> &'static std::sync::atomic::AtomicUsize {
                static LIVE: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                &LIVE
            }
            fn leaked_destructors() -> &'static std::sync::atomic::AtomicUsize {
                static LEAKED: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                &LEAKED
            }
        }
        impl dreamvm_resources::core_resource::CoreOnOwnerDown for Owned {
            fn on_owner_down(&self, _: ErlPid) {}
        }

        let native = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        check(native.node());
        let _ = native.stop();
        let full = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        check(full.node());
        let _ = full.stop();
    }

    #[cfg(feature = "ports")]
    #[test]
    fn port_info_counters_are_exact_past_the_small_integers() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = Arc::clone(&vm.node().inner);
        let atoms = &inner.atoms;
        let owner = RawWord::local_pid(0, 1, 0);
        for count in [0, (1 << 60) - 1, 1 << 60, u64::MAX] {
            let info = dreamvm_core_actor::io_port_driver::PortInfo {
                port: RawWord::nil(),
                sched_home: 0,
                generation: 1,
                local_id: 3,
                connected_owner: owner,
                links: vec![owner],
                monitored_by: Vec::new(),
                monitors: Vec::new(),
                input_bytes: count,
                output_bytes: count,
                input_msgs: 0,
                output_msgs: 0,
                pending_output_bytes: count as usize,
                high_watermark: 0,
                low_watermark: 0,
                busy: false,
                active_mode: dreamvm_core_actor::io_port_driver::ActiveMode::Passive,
                busy_waiter_count: 0,
            };
            // Too small for any of the terms, so each one has to grow it.
            let mut heap = RegionOwner::with_capacity(1, 0);
            for item in ["input", "output", "queue_size"] {
                let item_atom = Some(atoms.intern(item));
                let term =
                    port_info_term(&info, b"p", None, None, false, item_atom, &mut heap, atoms);
                let pair: (Atom, u64) = inner.decode_on(&heap, term.unwrap()).unwrap();
                assert_eq!(pair, (Atom::known(item), count));
            }
            let term = port_info_term(&info, b"p", None, None, false, None, &mut heap, atoms);
            let all: Vec<(Atom, OwnedTerm)> = inner.decode_on(&heap, term.unwrap()).unwrap();
            for item in ["input", "output"] {
                let found = all.iter().find(|(key, _)| key.as_str() == item);
                assert_eq!(found.unwrap().1.decode::<u64>().unwrap(), count);
            }
        }
        let _ = vm.stop();
    }

    #[test]
    fn shutdown_deadline_saturates_a_finite_timeout_and_keeps_max_unbounded() {
        for unbounded in [None, Some(Duration::MAX)] {
            let deadline = ShutdownDeadline::from_timeout(unbounded);
            assert!(matches!(deadline, ShutdownDeadline::Unbounded));
            assert_eq!(deadline.time_left(), Duration::MAX);
        }
        let huge = Duration::MAX - Duration::from_secs(1);
        let deadline = ShutdownDeadline::from_timeout(Some(huge));
        assert!(deadline.remaining().expect("finite") > Duration::from_secs(86_400));
        let expired = ShutdownDeadline::from_timeout(Some(Duration::ZERO));
        assert_eq!(expired.remaining(), Some(Duration::ZERO));
    }

    /// Past the deadline a stop gives up on draining, not on its hooks or on a
    /// thread home that only a hook can release.
    #[cfg(feature = "beam-core")]
    #[test]
    fn thread_home_unblocks_via_on_stop_hook_after_drain_timeout_and_joins() {
        let vm = CoreVm::start(
            CoreVmConfig::new()
                .schedulers(1)
                .drain_timeout(Duration::from_millis(40)),
        )
        .unwrap();
        // A BEAM process that traps exits and waits in `receive` for good.
        let inner = &vm.node().inner;
        let no_arguments = [const { DetachedTerm::immediate(RawWord::nil()) }; 2];
        inner
            .spawn_beam_mfa("dreamvm_host_init", "start", &no_arguments)
            .unwrap();
        let init = inner.atoms.intern("init");
        let give_up = Instant::now() + Duration::from_secs(5);
        while inner.dir.whereis_name(init).is_none() {
            assert!(Instant::now() < give_up, "the BEAM process starts");
            std::thread::sleep(Duration::from_millis(1));
        }
        let held_by_thread = Arc::new(());
        let held = Arc::clone(&held_by_thread);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (gate_tx, gate_rx) = std::sync::mpsc::channel::<()>();
        vm.node()
            .spawn_process(CoreProcessSpec::thread(move |_ctx| {
                let _held = held;
                let _ = started_tx.send(());
                let _ = gate_rx.recv();
                // Long enough that a detached thread would still hold `_held`.
                std::thread::sleep(Duration::from_millis(50));
                Ok(())
            }))
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let hook_ran = Arc::new(AtomicBool::new(false));
        let ran = Arc::clone(&hook_ran);
        vm.on_vm_stop(move || {
            ran.store(true, Ordering::Release);
            let _ = gate_tx.send(());
        });

        assert_eq!(vm.stop(), CoreShutdownOutcome::TimedOut);
        assert!(hook_ran.load(Ordering::Acquire));
        assert_eq!(Arc::strong_count(&held_by_thread), 1);
    }

    #[test]
    fn secondary_shutdown_observes_first_owner_timed_out_outcome() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let blocker_started = Arc::new((Mutex::new(false), Condvar::new()));
        let release_blocker = Arc::new((Mutex::new(false), Condvar::new()));
        let bs = Arc::clone(&blocker_started);
        let rb = Arc::clone(&release_blocker);
        let _blocker = vm
            .node()
            .spawn_process(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();
        vm.on_vm_stop(move || {
            {
                let (m, cv) = &*bs;
                *m.lock().unwrap() = true;
                cv.notify_all();
            }
            let (m, cv) = &*rb;
            let mut g = m.lock().unwrap();
            while !*g {
                g = cv.wait(g).unwrap();
            }
        });

        let inner1 = Arc::clone(&vm.node().inner);
        let inner2 = Arc::clone(&vm.node().inner);
        let t1 = std::thread::spawn(move || {
            inner1.shutdown(drain_within(Duration::from_millis(20)), true)
        });
        {
            let (m, cv) = &*blocker_started;
            let mut g = m.lock().unwrap();
            while !*g {
                g = cv.wait(g).unwrap();
            }
        }
        let t2 =
            std::thread::spawn(move || inner2.shutdown(drain_within(Duration::from_secs(1)), true));
        std::thread::sleep(Duration::from_millis(25));
        assert!(
            !t2.is_finished(),
            "secondary shutdown must wait for the first retirement owner to finish"
        );
        {
            let (m, cv) = &*release_blocker;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
        let o1 = t1.join().unwrap();
        let o2 = t2.join().unwrap();
        assert_eq!(o1, CoreShutdownOutcome::TimedOut);
        assert_eq!(o2, CoreShutdownOutcome::TimedOut);
    }

    #[test]
    fn thread_home_dropping_core_vm_during_shutdown_does_not_deadlock() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let vm_clone_for_thread = CoreVm {
            node: vm.node().clone(),
            drain_timeout: vm.drain_timeout,
            #[cfg(feature = "tokio")]
            tokio_runtime: None,
        };
        let (in_shutdown_tx, in_shutdown_rx) = std::sync::mpsc::channel();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();

        vm.on_vm_stop(move || {
            let _ = in_shutdown_tx.send(());
        });

        let _thread_actor = vm
            .node()
            .spawn_process(CoreProcessSpec::thread(move |_ctx| {
                let _ = started_tx.send(());
                let _ = in_shutdown_rx.recv_timeout(Duration::from_secs(5));
                drop(vm_clone_for_thread);
                let _ = dropped_tx.send(());
                Ok(())
            }))
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let stop_thread = std::thread::spawn(move || {
            let outcome = vm.stop();
            let _ = done_tx.send(outcome);
        });
        dropped_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("ThreadHome drop of CoreVm must not deadlock during shutdown");
        let _outcome = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("vm.stop() must finish joining ThreadHome");
        stop_thread.join().unwrap();
    }

    #[test]
    fn secondary_stop_hook_panicking_drop_payload_runs_after_retirement() {
        struct PanickingDropPayload {
            timers: Arc<HostTimerService>,
            thread_exited: Arc<AtomicBool>,
            observed_retired: Arc<AtomicBool>,
        }
        impl Drop for PanickingDropPayload {
            fn drop(&mut self) {
                let timers_stopped = self.timers.state.lock().unwrap().stopped;
                let thread_done = self.thread_exited.load(Ordering::Acquire);
                self.observed_retired
                    .store(timers_stopped && thread_done, Ordering::Release);
                panic!("secondary payload drop panic");
            }
        }

        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let thread_exited = Arc::new(AtomicBool::new(false));
        let observed_retired = Arc::new(AtomicBool::new(false));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let te = Arc::clone(&thread_exited);
        let _th = vm
            .node()
            .spawn_process(CoreProcessSpec::thread(move |_ctx| {
                let _ = started_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
                te.store(true, Ordering::Release);
                Ok(())
            }))
            .unwrap();
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let timers = Arc::clone(&vm.node().inner.timers);
        let obs = Arc::clone(&observed_retired);
        let te2 = Arc::clone(&thread_exited);
        vm.on_vm_stop(|| panic!("first stop hook panic"));
        vm.on_vm_stop(move || {
            let _ = release_tx.send(());
            std::panic::panic_any(PanickingDropPayload {
                timers,
                thread_exited: te2,
                observed_retired: obs,
            });
        });

        let inner = Arc::clone(&vm.node().inner);
        let err = catch_unwind(AssertUnwindSafe(|| {
            inner.shutdown(drain_within(Duration::from_secs(1)), true)
        }))
        .expect_err("first stop hook panic should propagate");
        assert_eq!(
            err.downcast_ref::<&str>().copied(),
            Some("first stop hook panic")
        );
        assert!(
            observed_retired.load(Ordering::Acquire),
            "secondary hook panic payload must drop only after timers and ThreadHomes retire"
        );
    }

    #[test]
    fn thread_call_flushes_private_down_after_server_replies_and_exits() {
        struct ReplyAndStopSvc;
        impl CoreTypedService for ReplyAndStopSvc {
            type CallReq = i64;
            type CallReply = i64;
            type CastMsg = i64;

            fn handle_call(
                &mut self,
                _from: GenCallFrom,
                req: i64,
                _ctx: &mut CoreServiceCtx<'_>,
            ) -> CoreCallReply<i64> {
                CoreCallReply::Stop {
                    reason: "normal".to_owned(),
                    reply: Some(req + 1),
                }
            }
        }

        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(2)).unwrap();
        let node = vm.node().clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let node_for_thread = node.clone();

        let caller = node
            .spawn_process(CoreProcessSpec::thread(move |ctx| {
                let mut results = Vec::new();
                for round in 0..8_i64 {
                    let svc = node_for_thread
                        .spawn_service(ReplyAndStopSvc, None)
                        .expect("spawn reply-and-stop service");
                    let reply: i64 = ctx
                        .call(&svc, &round, Duration::from_secs(2))
                        .expect("call succeeds before server exits");
                    assert_eq!(reply, round + 1);
                    // Wait briefly so any racing private DOWN reaches the thread bridge
                    // before the next receive, then confirm only the real user message arrives.
                    std::thread::sleep(Duration::from_millis(5));
                    let _ = ready_tx.send(round);
                    let next: i64 = ctx
                        .recv(Duration::from_secs(2))
                        .expect("private call DOWN must not leak into subsequent recv");
                    results.push(next);
                }
                let _ = done_tx.send(results);
                Ok(())
            }))
            .unwrap();

        for round in 0..8_i64 {
            let r = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(r, round);
            node.send(&caller, &(100 + round)).unwrap();
        }
        let received = done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(received, (100..108).collect::<Vec<_>>());
        let _ = vm.stop();
    }

    #[test]
    fn thread_call_retires_monitors_and_skips_monitor_on_encode_error() {
        struct FailEncode;
        impl NifBeamEncode for FailEncode {
            fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
                &self,
                _sink: &mut S,
            ) -> Result<RawWord, CoreEncodeError> {
                Err(CoreEncodeError::SystemLimit)
            }
        }

        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(2)).unwrap();
        let target = vm
            .node()
            .spawn_process(CoreProcessSpec::async_fn(|ctx| async move {
                // First call gets replied; second call times out (no reply).
                let first = ctx.recv_raw().await;
                let mut heap = RegionOwner::with_capacity(32, 8);
                let msg_w = first.materialize_into(&mut heap);
                let reply_parts = heap.with_turn_read(msg_w, |read, bw| {
                    let from_bw = read.tuple_element_1based(bw, 2)?;
                    let client_bw = read.tuple_element_1based(from_bw, 1)?;
                    let tag_bw = read.tuple_element_1based(from_bw, 2)?;
                    Some((client_bw.raw(), tag_bw.raw()))
                });
                if let Some(Some((client_w, tag_w))) = reply_parts {
                    heap.reserve_young(3);
                    let idx = heap.young_top;
                    heap.young[idx] = RawWord::tuple_header(2);
                    heap.young[idx + 1] = tag_w;
                    heap.young[idx + 2] = RawWord::small(99);
                    heap.young_top = idx + 3;
                    let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
                    let det = DetachedTerm::from_owner(&mut heap, tup);
                    ctx.handle.send(SentTo::Process(client_w), det);
                }
                let _second = ctx.recv_raw().await;
                let _hold = ctx.recv_raw().await;
            }))
            .unwrap();
        let target_pid = target.raw_pid();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let (post_tx, post_rx) = std::sync::mpsc::channel();
        let caller = vm
            .node()
            .spawn_process(CoreProcessSpec::thread(move |ctx| {
                let enc_err =
                    ctx.call::<FailEncode, i64>(target_pid, &FailEncode, Duration::from_secs(1));
                assert!(matches!(enc_err, Err(CallError::Encode(_))));
                let ok_reply = ctx
                    .call::<i64, i64>(target_pid, &1_i64, Duration::from_secs(2))
                    .expect("first call succeeds");
                assert_eq!(ok_reply, 99);
                let to_err = ctx.call::<i64, i64>(target_pid, &2_i64, Duration::from_millis(40));
                assert!(matches!(to_err, Err(CallError::Timeout)));
                let _ = done_tx.send(());
                // After target exits, any leaked monitor would deliver a {'DOWN',...}
                // message ahead of the integer sentinel.
                let sentinel = ctx.recv::<i64>(Duration::from_secs(5));
                let _ = post_tx.send(sentinel);
                Ok(())
            }))
            .unwrap();
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // Give the scheduler a moment to deliver the Demonitor signals.
        std::thread::sleep(Duration::from_millis(50));
        // Kill target, wait briefly for any leaked DOWN to arrive, then send sentinel.
        let _ = target.exit("kill");
        std::thread::sleep(Duration::from_millis(50));
        vm.node().send(&caller, &12_345_i64).unwrap();
        let got = post_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            got,
            Ok(12_345),
            "leaked monitor delivered a spurious DOWN ahead of sentinel: {got:?}"
        );
        let _ = vm.stop();
    }

    #[cfg(feature = "fiber")]
    #[test]
    fn fiber_panic_terminal_absorbs_binary_overflow_storage() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let coro = PinnedCoroutine::from_body(
            FiberBuild {
                label: "overflow-panic".to_owned(),
                stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
            },
            |_fiber| Ok(()),
        )
        .unwrap();
        let mut driver = StackfulFiberDriver {
            cached_owner: None,
            coro,
            inner: Arc::clone(&vm.node().inner),
            self_pid: None,
            activation_id: None,
            on_init: None,
            monitored_targets: HashMap::new(),
            wait_state: StackfulWaitState::Initial,
        };
        // A 2-word young heap forces a 48-byte inline binary to spill into OverflowScratch.
        let mut tiny_heap = RegionOwner::with_capacity(2, 0);
        let msg = "P".repeat(48);
        let step = driver.finish_terminal(&mut tiny_heap, FiberTerminal::Panicked(msg.clone()));
        let reason_w = match step {
            FiberStep::ApplyBeam { args, .. } => args[0],
            _ => panic!("expected ApplyBeam raise_exit"),
        };
        let (tag, payload) = vm
            .node()
            .inner
            .decode_on::<(Atom, String)>(&tiny_heap, reason_w)
            .expect("binary overflow must be absorbed into heap before building exit tuple");
        assert_eq!(tag, Atom::known("rust_panic"));
        assert_eq!(payload, msg);
        let _ = vm.stop();
    }

    #[cfg(feature = "fiber")]
    #[test]
    fn fiber_trap_exit_propagates_caught_apply_failure_instead_of_acking() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let acked = Arc::new(AtomicBool::new(false));
        let acked_body = Arc::clone(&acked);
        let coro = PinnedCoroutine::from_body(
            FiberBuild {
                label: "trap-exit-err".to_owned(),
                stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
            },
            move |fiber| {
                fiber.trap_exit(true);
                acked_body.store(true, Ordering::Release);
                Ok(())
            },
        )
        .unwrap();
        let mut driver = StackfulFiberDriver {
            cached_owner: None,
            coro,
            inner: Arc::clone(&vm.node().inner),
            self_pid: None,
            activation_id: None,
            on_init: None,
            monitored_targets: HashMap::new(),
            wait_state: StackfulWaitState::Initial,
        };
        let mut heap = RegionOwner::with_capacity(32, 8);
        let mut cold = None;
        let mut mailbox = dreamvm_core_actor::MailboxQueue::new();
        let mut msg_head = 0;
        let mut save_cursor = 0;
        let mut popped_traces = Vec::new();
        let mut outbound = Vec::new();
        let mut fctx = FiberCtx {
            self_pid: RawWord::local_pid(0, 1, 0),
            activation_id: 1,
            heap: &mut heap,
            cold: &mut cold,
            mailbox: &mut mailbox,
            msg_head: &mut msg_head,
            save_cursor: &mut save_cursor,
            popped_traces: &mut popped_traces,
            apply_outcome: None,
            call_outcome: None,
            accepted_down_refs: Vec::new(),
            outbound: &mut outbound,
            traced_sends: None,
        };
        let park_step = driver.resume(&mut fctx);
        assert!(
            matches!(
                park_step,
                FiberStep::ApplyBeam {
                    ref mod_name,
                    ref fun_name,
                    catch_exceptions: true,
                    ..
                } if mod_name == "__dreamvm_host" && fun_name == "set_trap_exit"
            ),
            "first step must start the coroutine and park on set_trap_exit"
        );
        fctx.apply_outcome = Some(dreamvm_core_actor::BoundaryOutcome::Caught {
            class: RawWord::atom(dreamvm_core_word::ATOM_ERROR),
            reason: RawWord::atom(dreamvm_core_word::ATOM_UNDEF),
            stacktrace: RawWord::nil(),
        });
        let step = driver.resume(&mut fctx);
        assert!(
            matches!(
                step,
                FiberStep::ApplyBeam {
                    ref mod_name,
                    ref fun_name,
                    catch_exceptions: false,
                    ..
                } if mod_name == "__dreamvm_host" && fun_name == "raise_exit"
            ),
            "caught trap_exit apply failure must raise_exit instead of acking"
        );
        assert!(
            !acked.load(Ordering::Acquire),
            "fiber body must not observe trap_exit ack after a caught apply failure"
        );
        let _ = vm.stop();
    }

    #[cfg(feature = "fiber")]
    #[test]
    fn only_an_accepted_down_retires_a_fiber_monitor() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = &vm.node().inner;
        let (_, target, _) = inner.reserve_pid().unwrap();
        let target_pid = inner.raw_to_erly_pid(target);
        let coro = PinnedCoroutine::from_body(
            FiberBuild {
                label: "monitors".to_owned(),
                stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
            },
            move |fiber| {
                let _first = fiber.monitor(&target_pid).expect("first monitor");
                let second = fiber.monitor(&target_pid).expect("second monitor");
                let _ = fiber.recv::<OwnedTerm>();
                let _ = fiber.recv::<OwnedTerm>();
                fiber.demonitor(&second).expect("demonitor");
                let _ = fiber.recv::<OwnedTerm>();
                Ok(())
            },
        )
        .unwrap();
        let mut driver = StackfulFiberDriver {
            cached_owner: None,
            coro,
            inner: Arc::clone(inner),
            self_pid: None,
            activation_id: None,
            on_init: None,
            monitored_targets: HashMap::new(),
            wait_state: StackfulWaitState::Initial,
        };
        let mut heap = RegionOwner::with_capacity(32, 8);
        let mut fctx = FiberCtx {
            self_pid: RawWord::local_pid(0, 1, 0),
            activation_id: 4,
            heap: &mut heap,
            cold: &mut None,
            mailbox: &mut dreamvm_core_actor::MailboxQueue::new(),
            msg_head: &mut 0,
            save_cursor: &mut 0,
            popped_traces: &mut Vec::new(),
            apply_outcome: None,
            call_outcome: None,
            accepted_down_refs: Vec::new(),
            outbound: &mut Vec::new(),
            traced_sends: None,
        };
        let held = |fctx: &FiberCtx<'_>| {
            let cold = fctx.cold.as_ref().unwrap();
            let monitors: Vec<u64> = cold
                .outbound_monitors
                .iter()
                .map(|m| m.monitor_ref)
                .collect();
            let owners: Vec<(u64, u64)> = cold.fiber_monitor_owners.to_vec();
            (monitors, owners)
        };

        assert!(matches!(driver.resume(&mut fctx), FiberStep::WaitRecv));
        let (recorded, owners) = held(&fctx);
        let [first, second] = recorded[..] else {
            panic!("two monitors are recorded: {recorded:?}");
        };
        assert_eq!(owners, [(first, 4), (second, 4)]);

        // Anyone can send a message shaped like the first monitor's `DOWN`.
        let mon_ref = alloc_local_ref_on_owner(fctx.heap, first);
        let idx = fctx.heap.alloc_young(6);
        fctx.heap.young[idx..idx + 6].copy_from_slice(&[
            RawWord::tuple_header(5),
            RawWord::atom(ATOM_DOWN),
            mon_ref,
            RawWord::atom(inner.atoms.intern("process")),
            target,
            RawWord::atom(ATOM_NORMAL),
        ]);
        let spoofed = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
        fctx.mailbox.push_back(spoofed);
        assert!(matches!(driver.resume(&mut fctx), FiberStep::WaitRecv));
        assert_eq!(driver.monitored_targets.len(), 2);

        fctx.accepted_down_refs.push(first);
        fctx.mailbox.push_back(RawWord::small(1));
        assert!(matches!(driver.resume(&mut fctx), FiberStep::WaitRecv));
        assert!(
            driver.monitored_targets.is_empty(),
            "one down, one demonitored"
        );
        assert_eq!(held(&fctx), (vec![first], vec![(first, 4)]));
        drop(driver);
        inner.dir.release_pid(target);
        let _ = vm.stop();
    }

    /// Registers an `init` that answers nothing, so `dreamvm_host_init:shutdown/1`
    /// is a BEAM function that never returns.
    #[cfg(feature = "beam-core")]
    fn spawn_silent_init(node: &CoreNode) -> RawWord {
        let mut spec = CoreProcessSpec::async_fn(|ctx| async move {
            loop {
                let _ = ctx.recv_raw().await;
            }
        });
        spec.registered_name = Some("init".to_owned());
        node.spawn_process(spec).unwrap().raw_pid()
    }

    #[cfg(all(feature = "fiber", feature = "beam-core"))]
    #[test]
    fn dropping_a_fiber_kills_its_evaluation_before_its_stack_unwinds() {
        /// On the fiber's stack: reports whether the evaluation ends while
        /// this destructor holds the unwind up.
        struct EvaluationEnds {
            inner: Arc<CoreNodeInner>,
            runner: Arc<Mutex<Option<RawWord>>>,
            ended: std::sync::mpsc::Sender<bool>,
        }
        impl Drop for EvaluationEnds {
            fn drop(&mut self) {
                let runner = self.runner.lock().unwrap().expect("the evaluation started");
                let give_up = Instant::now() + Duration::from_secs(5);
                while self.inner.dir.is_alive(runner) && Instant::now() < give_up {
                    std::thread::sleep(Duration::from_millis(1));
                }
                let _ = self.ended.send(!self.inner.dir.is_alive(runner));
            }
        }

        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node();
        let init = spawn_silent_init(node);
        let runner = Arc::new(Mutex::new(None));
        let (ended, ended_rx) = std::sync::mpsc::channel();
        let probe = EvaluationEnds {
            inner: Arc::clone(&node.inner),
            runner: Arc::clone(&runner),
            ended,
        };
        let build = FiberBuild {
            label: "eval".to_owned(),
            stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
        };
        let coro = PinnedCoroutine::from_body(build, move |fiber| {
            let _probe = probe;
            let infinity = [Atom::known("infinity")];
            let _ = fiber.eval::<_, OwnedTerm>(
                "dreamvm_host_init",
                "shutdown",
                &infinity,
                Duration::MAX,
            );
            Ok(())
        })
        .unwrap();
        let mut driver = StackfulFiberDriver {
            cached_owner: None,
            coro,
            inner: Arc::clone(&node.inner),
            self_pid: None,
            activation_id: None,
            on_init: None,
            monitored_targets: HashMap::new(),
            wait_state: StackfulWaitState::Initial,
        };
        let mut heap = RegionOwner::with_capacity(64, 8);
        let mut fctx = FiberCtx {
            self_pid: RawWord::local_pid(0, 1, 0),
            activation_id: 1,
            heap: &mut heap,
            cold: &mut None,
            mailbox: &mut dreamvm_core_actor::MailboxQueue::new(),
            msg_head: &mut 0,
            save_cursor: &mut 0,
            popped_traces: &mut Vec::new(),
            apply_outcome: None,
            call_outcome: None,
            accepted_down_refs: Vec::new(),
            outbound: &mut Vec::new(),
            traced_sends: None,
        };
        // The first runner may only load the module.
        let give_up = Instant::now() + Duration::from_secs(5);
        let evaluation = loop {
            assert!(matches!(driver.resume(&mut fctx), FiberStep::WaitNative));
            if let StackfulWaitState::WaitingEvalIsolated {
                runner,
                pending_target: None,
                ..
            } = &driver.wait_state
            {
                break runner.pid;
            }
            assert!(Instant::now() < give_up, "the module did not load");
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(node.inner.dir.is_alive(evaluation));
        *runner.lock().unwrap() = Some(evaluation);

        drop(driver);
        assert_eq!(ended_rx.try_recv(), Ok(true));
        node.inner.kill_raw(init);
        assert_eq!(vm.stop(), CoreShutdownOutcome::Drained);
    }

    /// A scheduler that cannot run the evaluation cannot exit it either, and
    /// the stop must not wait for that past its deadline.
    #[cfg(feature = "beam-core")]
    #[test]
    fn host_init_shutdown_ends_at_the_stop_deadline() {
        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node();
        let init = spawn_silent_init(node);
        let release = block_scheduler(node);
        let budget = Duration::from_millis(10);
        // An extra wait for the runner would make every attempt this late.
        let on_time = (0..10).any(|_| {
            let started = Instant::now();
            let deadline = ShutdownDeadline::from_timeout(Some(budget));
            assert!(!node.inner.shutdown_host_init(deadline));
            started.elapsed() < budget + Duration::from_millis(45)
        });
        drop(release);
        assert!(on_time);
        node.inner.kill_raw(init);
        assert_eq!(vm.stop(), CoreShutdownOutcome::Drained);
    }

    /// Occupies the only scheduler until the returned sender is dropped.
    fn block_scheduler(node: &CoreNode) -> std::sync::mpsc::Sender<()> {
        let (release, released) = std::sync::mpsc::channel::<()>();
        let (blocked_tx, blocked_rx) = std::sync::mpsc::channel();
        node.spawn_process(CoreProcessSpec::async_fn(move |_ctx| async move {
            let _ = blocked_tx.send(());
            let _ = released.recv();
        }))
        .unwrap();
        blocked_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        release
    }

    /// The scheduler reaches the call only after its deadline, and before the
    /// host thread polls again and notices.
    #[test]
    fn a_host_call_that_expires_in_the_scheduler_queue_is_never_sent() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node();
        let (got_tx, got_rx) = std::sync::mpsc::channel();
        let server = node
            .spawn_process(CoreProcessSpec::async_fn(move |ctx| async move {
                loop {
                    let got = ctx.recv_raw().await;
                    let _ = got_tx.send(ctx.inner.decode_detached::<i64>(&got).ok());
                }
            }))
            .unwrap()
            .raw_pid();
        for encoded in [false, true] {
            let release = block_scheduler(node);
            let called = node.with_process(async |ctx| {
                let deadline = Instant::now() + Duration::from_millis(200);
                let dest = ProcessDest::raw_pid(server);
                let mut call: Pin<Box<dyn Future<Output = Result<(), CallError>> + '_>> = if encoded
                {
                    let request = DetachedTerm::immediate(RawWord::small(1));
                    let call =
                        ctx.call_detached_until(server, request, deadline, core::future::pending());
                    Box::pin(async move { call.await.map(drop) })
                } else {
                    let call = ctx.call_until::<_, i64>(&dest, &1_i64, deadline);
                    Box::pin(async move { call.await.map(drop) })
                };
                core::future::poll_fn(|cx| {
                    assert!(call.as_mut().poll(cx).is_pending(), "queued in time");
                    Poll::Ready(())
                })
                .await;
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                // Queued behind the call, so it arrives after any `$gen_call`.
                ctx.handle.send(
                    SentTo::Process(server),
                    DetachedTerm::immediate(RawWord::small(2)),
                );
                drop(release);
                let first = got_rx.recv_timeout(Duration::from_secs(5));
                assert_eq!(first, Ok(Some(2)), "only the later message was sent");
                call.await
            });
            let called = block_on_host_thread(called, None);
            assert!(matches!(called, Ok(Err(CallError::Timeout))));
        }
        node.inner.kill_raw(server);
        assert_eq!(vm.stop(), CoreShutdownOutcome::Drained);
    }

    /// Holds a spawn where its thread already runs but its join handle is not
    /// retained yet, and stops the VM meanwhile.
    #[test]
    fn a_stop_waits_for_a_thread_home_still_handing_over_its_join() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node().clone();
        let (hook_tx, hook_rx) = std::sync::mpsc::channel();
        vm.on_vm_stop(move || {
            let _ = hook_tx.send(());
        });
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let finished = Arc::new(AtomicBool::new(false));
        let body_finished = Arc::clone(&finished);

        let joins = node.inner.thread_joins.lock().unwrap();
        let spawner = std::thread::spawn({
            let node = node.clone();
            move || {
                node.spawn_process(CoreProcessSpec::thread(move |_ctx| {
                    let _ = started_tx.send(());
                    let _ = released.recv();
                    std::thread::sleep(Duration::from_millis(50));
                    body_finished.store(true, Ordering::Release);
                    Ok(())
                }))
                .map(drop)
            }
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let stop = std::thread::spawn(move || {
            let _ = vm.stop();
            finished.load(Ordering::Acquire)
        });
        let give_up = Instant::now() + Duration::from_secs(5);
        while !node.inner.thread_home_handoffs.state.lock().unwrap().closed {
            assert!(Instant::now() < give_up, "the stop began");
            std::thread::yield_now();
        }
        assert!(
            hook_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "the stop went on without the thread's join handle"
        );
        let refused = node.start_thread_home(
            &mut SpawnCustody::with_birth_watcher(
                PidReservationGuard::new(
                    &node.inner.dir,
                    node.inner.dir.try_reserve_pid_round_robin().unwrap().1,
                ),
                None,
            ),
            RawWord::nil(),
            0,
            dreamvm_alloc::NativeAccount::none(),
            Box::new(|_| panic!("a refused thread home never runs")),
            None,
        );
        assert!(matches!(refused, Err(CoreSpawnError::VmStopped)));

        drop(joins);
        assert!(spawner.join().unwrap().is_ok());
        drop(release);
        assert!(stop.join().unwrap(), "the stop joined the thread");
    }

    /// A message that is not a valid term cannot be copied out of any mailbox.
    /// Every receive says so, and the messages after it still arrive.
    #[cfg(feature = "fiber")]
    #[test]
    fn an_unreadable_message_is_reported_alike_in_every_home() {
        use crate::{Delivery, ProcessSpec, Vm, VmConfig};

        const TIMEOUT: Duration = Duration::from_secs(5);
        const PAUSE: Duration = Duration::from_millis(1);
        let vm = Vm::start_blocking(VmConfig::new().native_only()).unwrap();
        let node = vm.node();
        // What each home got from `recv`, `recv_timeout`, `try_recv` and `recv`.
        type Got = [Option<Delivery<OwnedTerm>>; 4];
        let (async_tx, rx) = std::sync::mpsc::channel::<(&str, Got)>();
        let (thread_tx, fiber_tx) = (async_tx.clone(), async_tx.clone());
        let processes = [
            node.spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                let first = ctx.recv().await;
                let second = ctx.recv_timeout(TIMEOUT).await.ok();
                let third = loop {
                    match ctx.try_recv() {
                        Ok(got) => break Some(got),
                        Err(_) => ctx.sleep(PAUSE).await,
                    }
                };
                let last = ctx.recv().await;
                let _ = async_tx.send(("async", [first, second, third, last]));
                Ok(())
            })),
            node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                let first = ctx.recv();
                let second = ctx.recv_timeout(TIMEOUT).ok();
                let third = loop {
                    match ctx.try_recv() {
                        Ok(got) => break Some(got),
                        Err(_) => std::thread::sleep(PAUSE),
                    }
                };
                let last = ctx.recv();
                let _ = thread_tx.send(("thread", [first, second, third, last]));
                Ok(())
            })),
            node.spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                let first = Some(fiber.recv());
                let second = fiber.recv_timeout(TIMEOUT).ok();
                let third = loop {
                    match fiber.try_recv() {
                        Some(got) => break Some(got),
                        None => fiber.sleep(PAUSE),
                    }
                };
                let last = Some(fiber.recv());
                let _ = fiber_tx.send(("fiber", [first, second, third, last]));
                Ok(())
            })),
        ]
        .map(Result::unwrap);
        // A heap object's header is no term of its own.
        let no_term = RawWord::tuple_header(0);
        for process in &processes {
            for word in [no_term, no_term, no_term, RawWord::small(7)] {
                let message = DetachedTerm::immediate(word);
                let pid = process.raw_pid();
                node.core().inner.send_detached(pid, message).unwrap();
            }
        }
        for _ in &processes {
            let (home, [first, second, third, last]) = rx.recv_timeout(TIMEOUT).unwrap();
            for got in [first, second, third] {
                assert!(matches!(got, Some(Delivery::Unreadable)), "{home}: {got:?}");
            }
            assert!(
                matches!(&last, Some(Delivery::Info(term)) if term.decode::<i64>() == Ok(7)),
                "{home}: {last:?}"
            );
        }
        let _ = vm.stop_blocking();
    }

    #[cfg(all(feature = "fiber", feature = "beam-core"))]
    #[test]
    fn a_caught_reply_must_name_an_exception_class() {
        use dreamvm_fiber::FiberApplyError;

        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = &vm.node().inner;
        let apply_caught_reply = |class: RawWord| {
            let (tx, rx) = std::sync::mpsc::channel();
            let coro = PinnedCoroutine::from_body(
                FiberBuild {
                    label: "caught-class".to_owned(),
                    stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
                },
                move |fiber| {
                    let _ = tx.send(fiber.apply_caught::<i64, OwnedTerm>("lists", "nope", &[]));
                    Ok(())
                },
            )
            .unwrap();
            let mut driver = StackfulFiberDriver {
                cached_owner: None,
                coro,
                inner: Arc::clone(inner),
                self_pid: None,
                activation_id: None,
                on_init: None,
                monitored_targets: HashMap::new(),
                wait_state: StackfulWaitState::Initial,
            };
            let mut heap = RegionOwner::with_capacity(64, 8);
            let mut fctx = FiberCtx {
                self_pid: RawWord::local_pid(0, 1, 0),
                activation_id: 1,
                heap: &mut heap,
                cold: &mut None,
                mailbox: &mut dreamvm_core_actor::MailboxQueue::new(),
                msg_head: &mut 0,
                save_cursor: &mut 0,
                popped_traces: &mut Vec::new(),
                apply_outcome: None,
                call_outcome: None,
                accepted_down_refs: Vec::new(),
                outbound: &mut Vec::new(),
                traced_sends: None,
            };
            let step = driver.resume(&mut fctx);
            assert!(
                matches!(step, FiberStep::ApplyBeam { ref fun_name, .. } if fun_name == "apply_caught")
            );
            fctx.heap.reserve_young(4);
            let idx = fctx.heap.alloc_young(4);
            fctx.heap.young[idx] = RawWord::tuple_header(3);
            fctx.heap.young[idx + 1] = RawWord::atom(inner.atoms.intern("caught"));
            fctx.heap.young[idx + 2] = class;
            fctx.heap.young[idx + 3] = RawWord::small(7);
            let reply = RawWord::direct(dreamvm_core_word::TAG_TUPLE, SPACE_YOUNG, idx);
            fctx.apply_outcome = Some(dreamvm_core_actor::BoundaryOutcome::Returned(reply));
            let _ = driver.resume(&mut fctx);
            rx.try_recv().expect("the fiber observed the reply")
        };

        for class in [
            ExceptionClass::Error,
            ExceptionClass::Exit,
            ExceptionClass::Throw,
        ] {
            let word = RawWord::atom(inner.atoms.intern(class.as_str()));
            assert!(matches!(
                apply_caught_reply(word),
                Err(FiberApplyError::Caught { class: got, .. }) if got == class
            ));
        }
        for malformed in [
            RawWord::atom(inner.atoms.intern("warning")),
            RawWord::small(1),
        ] {
            let got = apply_caught_reply(malformed);
            assert!(
                matches!(got, Err(FiberApplyError::InvalidReply(_))),
                "{got:?}"
            );
        }
        let _ = vm.stop();
    }

    #[test]
    fn an_unwound_spawn_never_runs_its_thread_body() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node();
        let (_, pid, _) = node.inner.dir.try_reserve_pid_round_robin().unwrap();
        let (_, watcher) = node.prepare_birth_monitor().unwrap();
        let birth = Arc::clone(&watcher.state);
        let ran = Arc::new(AtomicBool::new(false));
        let (body_ran, finalizer_ran) = (Arc::clone(&ran), Arc::clone(&ran));

        let unwound = catch_unwind(AssertUnwindSafe(|| {
            let mut custody = SpawnCustody::with_birth_watcher(
                PidReservationGuard::new(&node.inner.dir, pid),
                Some(watcher),
            );
            let _home = node
                .start_thread_home(
                    &mut custody,
                    pid,
                    0,
                    dreamvm_alloc::NativeAccount::none(),
                    Box::new(move |_| {
                        body_ran.store(true, Ordering::Release);
                        Ok(DetachedTerm::immediate(RawWord::nil()))
                    }),
                    Some(Box::new(move || {
                        finalizer_ran.store(true, Ordering::Release);
                    })),
                )
                .unwrap();
            // An ungated body would run within this.
            std::thread::sleep(Duration::from_millis(50));
            panic!("unwound before the child was queued");
        }));

        assert!(unwound.is_err());
        assert!(!ran.load(Ordering::Acquire));
        assert_eq!(Arc::strong_count(&ran), 1, "the thread was joined");
        assert_eq!(node.inner.thread_pool.active_permits(), 0);
        assert!(node.inner.thread_joins.lock().unwrap().is_empty());
        assert!(birth.state.lock().unwrap().closed);
        assert!(!node.inner.dir.is_alive(pid));
        let _ = vm.stop();
    }

    #[test]
    fn a_monitored_spawn_that_unwinds_retires_its_observer_and_name() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node();
        let live = || node.inner.dir.live_actors.load(Ordering::Acquire);
        let before = live();
        let spec = CoreProcessSpec {
            registered_name: Some("unwound_child".to_owned()),
            initial_link: None,
            initial_call: None,
            trap_exit: false,
            kind: CoreProcessSpecKind::Fiber(Box::new(|_| panic!("builder unwound"))),
        };
        assert!(catch_unwind(AssertUnwindSafe(|| node.spawn_process_monitored(spec))).is_err());

        assert!(node.whereis("unwound_child").is_none());
        let give_up = Instant::now() + Duration::from_secs(5);
        while live() != before && Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(live(), before, "the child pid and its observer are gone");
        let _ = vm.stop();
    }

    #[test]
    fn whereis_ignores_registered_port_word() {
        struct OpenPortHook(RawWord);
        impl dreamvm_core_actor::CoreSubsystemHooks for OpenPortHook {
            fn is_port_alive(&self, port: RawWord) -> bool {
                port == self.0
            }
        }

        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let name_atom = vm.node().intern_atom("registered_port_probe");
        let port_word = RawWord::port(42, 0);
        vm.node()
            .inner
            .dir
            .set_subsystems(Some(Arc::new(OpenPortHook(port_word))));
        assert!(vm.node().inner.dir.register_name(name_atom, port_word));
        assert_eq!(vm.node().inner.dir.whereis_name(name_atom), Some(port_word));
        assert!(
            vm.node().whereis("registered_port_probe").is_none(),
            "whereis must not wrap a registered port word as a CoreProcessHandle"
        );
        let _ = vm.stop();
    }

    #[test]
    fn finished_thread_home_join_handles_are_reaped_before_shutdown() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        for _ in 0..24 {
            let (tx, rx) = std::sync::mpsc::channel();
            let _h = vm
                .node()
                .spawn_process(CoreProcessSpec::thread(move |_ctx| {
                    let _ = tx.send(());
                    Ok(())
                }))
                .unwrap();
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            // Let the worker thread finish exiting so is_finished() becomes true.
            std::thread::sleep(Duration::from_millis(2));
        }
        let held = vm.node().inner.thread_joins.lock().unwrap().len();
        assert!(
            held <= 6,
            "finished thread join handles must be reaped during VM lifetime, held {held}"
        );
        let _ = vm.stop();
    }

    #[test]
    fn wait_error_distinguishes_worker_spawn_and_panic_from_vm_stopped() {
        let spawn_err =
            WaitError::from_spawn_blocking(crate::oneshot::SpawnBlockingError::SpawnFailed(
                std::io::Error::new(std::io::ErrorKind::WouldBlock, "EAGAIN"),
            ));
        assert!(matches!(
            spawn_err,
            WaitError::WorkerSpawn(ref e) if e.kind() == std::io::ErrorKind::WouldBlock
        ));
        let panic_err =
            WaitError::from_spawn_blocking(crate::oneshot::SpawnBlockingError::Panicked);
        assert!(matches!(panic_err, WaitError::WorkerPanicked));
    }

    #[cfg(not(feature = "tokio"))]
    #[test]
    fn non_tokio_abandoned_birth_wait_and_async_call_release_state_promptly() {
        /// A waker with its own `Arc`, so the test can count who still holds it.
        struct CountedWake(AtomicBool);
        impl std::task::Wake for CountedWake {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Release);
            }
        }
        let mut cx = Context::from_waker(core::task::Waker::noop());

        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node().clone();
        let (child, receipt) = node
            .spawn_process_monitored(CoreProcessSpec::async_fn(|ctx| async move {
                loop {
                    let _ = ctx.recv_raw().await;
                }
            }))
            .unwrap();

        // Wait for observer and child to settle before snapshotting Arc count.
        std::thread::sleep(Duration::from_millis(20));
        let baseline = Arc::strong_count(&node.inner);

        // 1. Poll and abandon non-Tokio wait() — spawns zero OS thread, retains zero Arcs,
        // and unregisters distinct cancelled wakers on future drop.
        let mut distinct_wakers = Vec::new();
        for _ in 0..8 {
            let wake_handle = Arc::new(CountedWake(AtomicBool::new(false)));
            let distinct_waker = core::task::Waker::from(Arc::clone(&wake_handle));
            let mut distinct_cx = Context::from_waker(&distinct_waker);
            {
                let mut fut = Box::pin(receipt.wait());
                assert!(fut.as_mut().poll(&mut distinct_cx).is_pending());
            }
            drop(distinct_waker);
            distinct_wakers.push(wake_handle);
        }
        assert!(
            receipt.state.state.lock().unwrap().wakers.is_empty(),
            "cancelled wait() futures must unregister their wakers on drop"
        );
        for wake_handle in &distinct_wakers {
            assert_eq!(
                Arc::strong_count(wake_handle),
                1,
                "cancelled wait() waker Arc must not be retained by live receipt"
            );
        }
        assert_eq!(Arc::strong_count(&node.inner), baseline);

        // 2. Poll and abandon non-Tokio wait_timeout(60s) — worker wakes and releases Arc promptly.
        {
            let mut fut = Box::pin(receipt.wait_timeout(Duration::from_secs(60)));
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&node.inner) > baseline && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            Arc::strong_count(&node.inner),
            baseline,
            "abandoned non-Tokio wait_timeout worker must release VM Arc promptly"
        );

        // 3. Poll and abandon non-Tokio call_raw_async_until(60s) — worker drops scoped call promptly.
        let req = node.inner.encode_detached(&1_i64).unwrap();
        {
            let mut fut = Box::pin(node.call_raw_async_until(
                ProcessDest::raw_pid(child.raw_pid()),
                req,
                Instant::now() + Duration::from_secs(60),
            ));
            assert!(fut.as_mut().poll(&mut cx).is_pending());
            std::thread::sleep(Duration::from_millis(20));
        }
        let call_deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&node.inner) > baseline && Instant::now() < call_deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            Arc::strong_count(&node.inner),
            baseline,
            "abandoned non-Tokio async call worker must release VM Arc promptly"
        );

        drop(receipt);
        let _ = child.exit("kill");
        let _ = vm.stop();
    }

    #[test]
    fn birth_monitor_unpolled_observer_drop_closes_and_wakes_waiters() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = Arc::clone(&vm.node().inner);
        let state = Arc::new(BirthMonitorSharedState {
            state: Mutex::new(BirthMonitorOutcomeState {
                outcome: None,
                closed: false,
                next_waiter_id: 0,
                wakers: Vec::new(),
            }),
            cvar: std::sync::Condvar::new(),
        });
        let obs_pid = RawWord::local_pid(0, 999, 0);
        let mon_ref = alloc_kernel_ref_id();
        let observer = make_birth_observer_home(
            obs_pid,
            mon_ref,
            0,
            dreamvm_alloc::NativeAccount::none(),
            Arc::clone(&state),
            Arc::clone(&inner),
        );

        let woke = {
            use std::sync::atomic::AtomicUsize;
            struct CountWake(AtomicUsize);
            impl std::task::Wake for CountWake {
                fn wake(self: Arc<Self>) {
                    self.0.fetch_add(1, Ordering::SeqCst);
                }
            }
            let counter = Arc::new(CountWake(AtomicUsize::new(0)));
            let waker = core::task::Waker::from(Arc::clone(&counter));
            state.state.lock().unwrap().wakers.push((0, waker));
            counter
        };

        let waiter_state = Arc::clone(&state);
        let waiter_inner = Arc::clone(&inner);
        let waiter = std::thread::spawn(move || {
            wait_birth_monitor_blocking(
                &waiter_state,
                &waiter_inner,
                Some(Instant::now() + Duration::from_secs(5)),
                None,
            )
        });

        // Drop the observer without ever polling it.
        drop(observer);

        assert!(
            state.state.lock().unwrap().closed,
            "dropping an unpolled birth observer must mark the receipt closed"
        );
        assert!(
            woke.0.load(Ordering::SeqCst) >= 1,
            "dropping an unpolled birth observer must wake registered async waiters"
        );
        let wait_res = waiter.join().unwrap();
        assert!(
            matches!(wait_res, Err(WaitError::ProcessClosed)),
            "only the observer is gone, not the VM: {wait_res:?}"
        );
        let _ = vm.stop();
    }

    #[test]
    fn encode_nif_on_owner_rolls_back_heap_accounting_on_error() {
        struct RollbackProbeRes;
        impl dreamvm_resources::NifResource for RollbackProbeRes {
            const RESOURCE_NAME: &'static str = "custody_rollback_probe_res";
            fn live_count() -> &'static std::sync::atomic::AtomicUsize {
                static COUNT: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                &COUNT
            }
        }

        struct FailAfterAlloc(Vec<u8>, dreamvm_nif::Resource<RollbackProbeRes>);
        impl NifBeamEncode for FailAfterAlloc {
            fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
                &self,
                sink: &mut S,
            ) -> Result<RawWord, CoreEncodeError> {
                let _ = self.0.as_slice().encode_beam(sink)?;
                let _ = self.1.encode_beam(sink)?;
                Err(CoreEncodeError::SystemLimit)
            }
        }

        let atoms = AtomTable::with_bootstrap();
        let resources = SharedColdResourceTable::new();
        let mut owner = RegionOwner::with_capacity(64, 8);
        owner.bin_vheap_limit = 16;
        let before_top = owner.young_top;
        let before_vheap = owner.bin_vheap_young;
        let before_gc = owner.needs_gc;
        let before_bins = owner.offheap_bin_count();
        let before_cold = owner.cold.len();
        let res = encode_nif_on_owner(
            &FailAfterAlloc(vec![7u8; 256], dreamvm_nif::Resource::new(RollbackProbeRes)),
            &mut owner,
            &atoms,
            Some(&resources),
            None,
        );
        assert!(matches!(res, Err(CoreEncodeError::SystemLimit)));
        assert_eq!(owner.young_top, before_top);
        assert_eq!(owner.bin_vheap_young, before_vheap);
        assert_eq!(owner.needs_gc, before_gc);
        assert_eq!(
            owner.offheap_bin_count(),
            before_bins,
            "failed encode must roll back off-heap refc binary slots"
        );
        assert_eq!(
            owner.cold.len(),
            before_cold,
            "failed encode must roll back cold resource custody entries"
        );
    }

    #[test]
    fn spawn_service_rolls_back_pid_and_resource_lease_on_init_error_and_unwind() {
        struct InitOutcomeSvc {
            should_panic: bool,
            captured: Arc<Mutex<Option<CoreResourceOwner>>>,
        }
        impl CoreTypedService for InitOutcomeSvc {
            type CallReq = i64;
            type CallReply = i64;
            type CastMsg = i64;

            fn init(&mut self, ctx: &mut CoreServiceInitCtx<'_>) -> Result<(), String> {
                *self.captured.lock().unwrap() = Some(ctx.resource_owner().clone());
                if self.should_panic {
                    panic!("service init unwind");
                }
                Err("bad_init".to_owned())
            }

            fn handle_call(
                &mut self,
                _from: GenCallFrom,
                req: i64,
                _ctx: &mut CoreServiceCtx<'_>,
            ) -> CoreCallReply<i64> {
                CoreCallReply::Reply(req)
            }
        }

        struct DummyOwned;
        impl dreamvm_resources::NifResource for DummyOwned {
            const RESOURCE_NAME: &'static str = "custody_dummy_owned";
            fn live_count() -> &'static std::sync::atomic::AtomicUsize {
                static COUNT: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                &COUNT
            }
        }
        impl dreamvm_resources::core_resource::CoreOnOwnerDown for DummyOwned {
            fn on_owner_down(&self, _owner: ErlPid) {}
        }

        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let before_count = vm.node().inner.dir.process_count();

        let cap_err = Arc::new(Mutex::new(None));
        let err = vm
            .node()
            .spawn_service(
                InitOutcomeSvc {
                    should_panic: false,
                    captured: Arc::clone(&cap_err),
                },
                None,
            )
            .unwrap_err();
        assert!(matches!(err, CoreSpawnError::InitFailed(ref s) if s == "bad_init"));
        assert!(
            dreamvm_resources::core_resource::CoreResource::new_owned(
                DummyOwned,
                cap_err.lock().unwrap().as_ref().unwrap(),
            )
            .is_err(),
            "resource lease must be retired when service init returns Err"
        );
        assert_eq!(vm.node().inner.dir.process_count(), before_count);

        let cap_panic = Arc::new(Mutex::new(None));
        let panicked = catch_unwind(AssertUnwindSafe(|| {
            let _ = vm.node().spawn_service(
                InitOutcomeSvc {
                    should_panic: true,
                    captured: Arc::clone(&cap_panic),
                },
                None,
            );
        }));
        assert!(panicked.is_err());
        assert!(
            dreamvm_resources::core_resource::CoreResource::new_owned(
                DummyOwned,
                cap_panic.lock().unwrap().as_ref().unwrap(),
            )
            .is_err(),
            "resource lease must be retired when service init unwinds"
        );
        assert_eq!(
            vm.node().inner.dir.process_count(),
            before_count,
            "PID reservation must be released when service init unwinds"
        );
        let _ = vm.stop();
    }

    #[test]
    fn core_typed_service_reply_encode_error_deferred_retry_and_info_vm_context() {
        struct ConditionalReply(Option<i64>);
        impl NifBeamEncode for ConditionalReply {
            fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
                &self,
                sink: &mut S,
            ) -> Result<RawWord, CoreEncodeError> {
                match self.0 {
                    Some(v) => v.encode_beam(sink),
                    None => Err(CoreEncodeError::SystemLimit),
                }
            }
        }

        struct CustodySvc {
            info_tx: std::sync::mpsc::Sender<OwnedTerm>,
            defer_tx: std::sync::mpsc::Sender<CoreDeferredReply>,
        }
        impl CoreTypedService for CustodySvc {
            type CallReq = i64;
            type CallReply = ConditionalReply;
            type CastMsg = i64;

            fn handle_call(
                &mut self,
                from: GenCallFrom,
                req: i64,
                ctx: &mut CoreServiceCtx<'_>,
            ) -> CoreCallReply<ConditionalReply> {
                match req {
                    1 => CoreCallReply::Reply(ConditionalReply(None)),
                    2 => CoreCallReply::Stop {
                        reason: "normal".to_owned(),
                        reply: Some(ConditionalReply(None)),
                    },
                    3 => {
                        let tok = ctx.defer(from);
                        let (tok, err) = *ctx
                            .reply_deferred(tok, &ConditionalReply(None))
                            .expect_err("encode failure must return unconsumed deferred token");
                        assert!(matches!(err, CoreEncodeError::SystemLimit));
                        ctx.reply_deferred(tok, &ConditionalReply(Some(333)))
                            .expect("retry with valid reply succeeds");
                        CoreCallReply::Defer
                    }
                    _ => {
                        let _ = self.defer_tx.send(ctx.defer(from));
                        CoreCallReply::Defer
                    }
                }
            }

            fn handle_info(
                &mut self,
                msg: RawWord,
                ctx: &mut CoreServiceCtx<'_>,
            ) -> CoreCastAction {
                if let Ok(owned) = ctx.decode_info::<OwnedTerm>(msg) {
                    let _ = self.info_tx.send(owned);
                }
                CoreCastAction::Continue
            }
        }

        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(2)).unwrap();
        let node = vm.node().clone();

        // 1. Reply encode error in CoreCallReply::Reply exits service with {reply_encode_error, _}.
        let (itx, _irx) = std::sync::mpsc::channel();
        let (dtx, _drx) = std::sync::mpsc::channel();
        let svc1 = node
            .spawn_service(
                CustodySvc {
                    info_tx: itx,
                    defer_tx: dtx,
                },
                None,
            )
            .unwrap();
        let err1 = node
            .call_blocking::<i64, i64>(&svc1, &1, Duration::from_secs(2))
            .unwrap_err();
        match err1 {
            CallError::ServerDown(reason) => {
                let (tag, _msg) = reason.decode::<(Atom, String)>().unwrap();
                assert_eq!(tag, Atom::known("reply_encode_error"));
            }
            other => panic!("expected ServerDown(reply_encode_error), got {other:?}"),
        }

        // 2. Reply encode error in CoreCallReply::Stop with reply exits {reply_encode_error, _}.
        let (itx, _irx) = std::sync::mpsc::channel();
        let (dtx, _drx) = std::sync::mpsc::channel();
        let svc2 = node
            .spawn_service(
                CustodySvc {
                    info_tx: itx,
                    defer_tx: dtx,
                },
                None,
            )
            .unwrap();
        let err2 = node
            .call_blocking::<i64, i64>(&svc2, &2, Duration::from_secs(2))
            .unwrap_err();
        match err2 {
            CallError::ServerDown(reason) => {
                let (tag, _msg) = reason.decode::<(Atom, String)>().unwrap();
                assert_eq!(tag, Atom::known("reply_encode_error"));
            }
            other => panic!("expected ServerDown(reply_encode_error), got {other:?}"),
        }

        // 3. In-turn deferred reply retry + off-scheduler deferred reply retry + decode_info VM context.
        let (itx, irx) = std::sync::mpsc::channel();
        let (dtx, drx) = std::sync::mpsc::channel();
        let svc3 = node
            .spawn_service(
                CustodySvc {
                    info_tx: itx,
                    defer_tx: dtx,
                },
                None,
            )
            .unwrap();
        assert_eq!(
            node.call_blocking::<i64, i64>(&svc3, &3, Duration::from_secs(2))
                .unwrap(),
            333
        );
        let svc3_clone = svc3.clone();
        let node_clone = node.clone();
        let call_thread = std::thread::spawn(move || {
            node_clone.call_blocking::<i64, i64>(&svc3_clone, &4, Duration::from_secs(2))
        });
        let tok = drx.recv_timeout(Duration::from_secs(2)).unwrap();
        let (tok, err) = *node
            .reply_deferred(tok, &ConditionalReply(None))
            .expect_err("off-scheduler encode failure returns unconsumed token");
        assert!(matches!(
            err,
            SendError::Encode(CoreEncodeError::SystemLimit)
        ));
        node.reply_deferred(tok, &444_i64)
            .expect("off-scheduler retry succeeds");
        assert_eq!(call_thread.join().unwrap().unwrap(), 444);

        struct InfoProbeRes(u64);
        impl dreamvm_resources::NifResource for InfoProbeRes {
            const RESOURCE_NAME: &'static str = "svc_info_resource_custody_check";
            fn live_count() -> &'static std::sync::atomic::AtomicUsize {
                static COUNT: std::sync::atomic::AtomicUsize =
                    std::sync::atomic::AtomicUsize::new(0);
                &COUNT
            }
        }

        let probe_res = dreamvm_nif::Resource::new(InfoProbeRes(90210));
        node.send(&svc3, &probe_res).unwrap();
        let retained = irx.recv_timeout(Duration::from_secs(2)).unwrap();
        let decoded = retained
            .decode::<dreamvm_nif::Resource<InfoProbeRes>>()
            .expect("decode_info must preserve the VM SharedColdResourceTable");
        assert_eq!(decoded.with_value(|v| v.0).unwrap(), 90210);
        let _ = vm.stop();
    }

    #[cfg(feature = "beam-core")]
    #[test]
    fn attached_host_stop_wakes_active_birth_monitor_wait() {
        use std::sync::atomic::AtomicUsize;

        struct CountWake(AtomicUsize);
        impl std::task::Wake for CountWake {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let owner = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let owner_inner = &owner.node().inner;
        let attached = CoreVm::attach(AttachedVm {
            node_name: owner_inner.node_atom.as_str().to_owned(),
            creation: owner_inner.creation(),
            dir: Arc::clone(&owner_inner.dir),
            atoms: Arc::clone(&owner_inner.atoms),
            nodes: Arc::clone(&owner_inner.nodes),
            resources: (*owner_inner.resources).clone(),
            code_server_view: None,
        })
        .unwrap();

        let (child, receipt) = attached
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();

        let wakes = Arc::new(CountWake(AtomicUsize::new(0)));
        let waker = core::task::Waker::from(Arc::clone(&wakes));
        let mut cx = Context::from_waker(&waker);
        {
            #[cfg(feature = "tokio")]
            let _tokio_guard = attached.node().inner.tokio.enter();
            let mut fut = core::pin::pin!(receipt.wait());
            assert!(
                fut.as_mut().poll(&mut cx).is_pending(),
                "birth wait must park while child and attached host are live"
            );

            let _ = attached.stop();

            assert!(
                wakes.0.load(Ordering::SeqCst) >= 1,
                "stopping an attached host must actively wake pending birth wait() futures"
            );
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(Err(WaitError::VmStopped)) => {}
                other => {
                    panic!("expected Ready(Err(VmStopped)) after attached stop, got {other:?}")
                }
            }
        }
        drop(receipt);

        // The attached host shares its owner's tables, so stopping it leaves them open:
        // a retirement still waits for the owner's schedulers instead of running here.
        let finalized_on = Arc::new(Mutex::new(None));
        let record = Arc::clone(&finalized_on);
        let cold = owner_inner
            .resources
            .alloc_resource_with_dtor((), move |_| {
                *record.lock().unwrap() = Some(std::thread::current().id());
            });
        drop(cold);
        assert_ne!(
            *finalized_on.lock().unwrap(),
            Some(std::thread::current().id()),
            "an attached host's stop must not close its owner's resource table"
        );
        #[cfg(feature = "grains")]
        assert!(
            crate::grain_beam::lookup_beam_vm_attachment(&owner_inner.atoms).is_some(),
            "an attached host's stop must keep its owner's grain attachment"
        );
        let _ = owner.node().exit_raw(child.raw_pid(), "kill");
        let _ = owner.stop();
    }

    /// An attached host cannot change the slice policy of the VM whose
    /// schedulers another runtime owns.
    #[cfg(feature = "beam-core")]
    #[test]
    fn an_attached_host_refuses_a_slice_policy_change() {
        let owner = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let owner_inner = &owner.node().inner;
        let attached = CoreVm::attach(AttachedVm {
            node_name: owner_inner.node_atom.as_str().to_owned(),
            creation: owner_inner.creation(),
            dir: Arc::clone(&owner_inner.dir),
            atoms: Arc::clone(&owner_inner.atoms),
            nodes: Arc::clone(&owner_inner.nodes),
            resources: (*owner_inner.resources).clone(),
            code_server_view: None,
        })
        .unwrap();
        assert_eq!(
            attached.node().set_slice_policy(SlicePolicy::Cooperative),
            Err(SlicePolicyError::AttachedHost)
        );
        assert_eq!(
            owner.node().set_slice_policy(SlicePolicy::Cooperative),
            Ok(())
        );
        let _ = attached.stop();
        let _ = owner.stop();
    }

    /// A node name that is not `name@host` fails startup instead of being
    /// replaced by `nonode@nohost`.
    #[test]
    fn startup_rejects_an_invalid_node_name() {
        assert!(matches!(
            CoreVm::start(CoreVmConfig::new().node_name("not_a_node_name")),
            Err(CoreBootError::InvalidNodeName(name)) if name == "not_a_node_name"
        ));
    }

    /// Stopping an attached host leaves the owning VM's native callables
    /// open; the owning VM closes them when it stops.
    #[cfg(feature = "beam-core")]
    #[test]
    fn attached_host_stop_leaves_the_owner_callables_open() {
        use dreamvm_core_heap::cold_resources::{NativeCallableObj, NativeCallableResult};

        #[derive(Default)]
        struct Probe(std::sync::atomic::AtomicBool);
        impl NativeCallableObj for Probe {
            fn arity(&self) -> u8 {
                0
            }
            fn uniq(&self) -> u128 {
                0
            }
            fn creator_pid(&self) -> RawWord {
                RawWord::nil()
            }
            fn close(&self) {
                self.0.store(true, Ordering::SeqCst);
            }
            fn is_closed(&self) -> bool {
                self.0.load(Ordering::SeqCst)
            }
            fn invoke(
                &self,
                _caller_pid: RawWord,
                _args: &[RawWord],
                _heap: &mut RegionOwner,
                _atoms: &AtomTable,
                _resources: &SharedColdResourceTable,
            ) -> NativeCallableResult {
                NativeCallableResult::Closed
            }
        }

        let owner = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let owner_inner = &owner.node().inner;
        let probe = Arc::new(Probe::default());
        let _handle = owner_inner
            .resources
            .alloc_native_callable(Arc::clone(&probe) as Arc<dyn NativeCallableObj>);
        let attached = CoreVm::attach(AttachedVm {
            node_name: owner_inner.node_atom.as_str().to_owned(),
            creation: owner_inner.creation(),
            dir: Arc::clone(&owner_inner.dir),
            atoms: Arc::clone(&owner_inner.atoms),
            nodes: Arc::clone(&owner_inner.nodes),
            resources: (*owner_inner.resources).clone(),
            code_server_view: None,
        })
        .unwrap();

        let _ = attached.stop();
        assert!(!probe.is_closed(), "the owning VM's callable stays open");
        let _ = owner.stop();
        assert!(probe.is_closed(), "the owning VM closes its callables");
    }

    #[test]
    fn birth_wait_drops_removed_and_replaced_wakers_outside_mutex() {
        use std::sync::atomic::AtomicUsize;

        struct ReentrantDropWake {
            state: Arc<BirthMonitorSharedState>,
            dropped_unlocked: Arc<AtomicUsize>,
            wakes: AtomicUsize,
        }
        impl std::task::Wake for ReentrantDropWake {
            fn wake(self: Arc<Self>) {
                self.wakes.fetch_add(1, Ordering::Relaxed);
            }
        }
        impl Drop for ReentrantDropWake {
            fn drop(&mut self) {
                assert!(
                    self.state.state.try_lock().is_ok(),
                    "birth monitor receipt mutex must not be held when dropping a removed/replaced Waker"
                );
                self.dropped_unlocked.fetch_add(1, Ordering::SeqCst);
            }
        }

        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let (child, receipt) = vm
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();

        let dropped_unlocked = Arc::new(AtomicUsize::new(0));
        let w1 = core::task::Waker::from(Arc::new(ReentrantDropWake {
            state: Arc::clone(&receipt.state),
            dropped_unlocked: Arc::clone(&dropped_unlocked),
            wakes: AtomicUsize::new(0),
        }));
        let w2 = core::task::Waker::from(Arc::new(ReentrantDropWake {
            state: Arc::clone(&receipt.state),
            dropped_unlocked: Arc::clone(&dropped_unlocked),
            wakes: AtomicUsize::new(0),
        }));

        {
            let mut fut = core::pin::pin!(receipt.wait());
            let mut cx1 = Context::from_waker(&w1);
            assert!(fut.as_mut().poll(&mut cx1).is_pending());
            drop(w1);
            // Replacing w1 with w2 must drop w1 outside the receipt mutex.
            let mut cx2 = Context::from_waker(&w2);
            assert!(fut.as_mut().poll(&mut cx2).is_pending());
            drop(w2);
            assert_eq!(
                dropped_unlocked.load(Ordering::SeqCst),
                1,
                "replaced waker must be dropped after releasing the receipt mutex"
            );
            // Dropping the pending future must drop w2 outside the receipt mutex.
        }
        assert_eq!(
            dropped_unlocked.load(Ordering::SeqCst),
            2,
            "removed waker on future cancellation must drop after releasing the receipt mutex"
        );
        let _ = child.exit("kill");
        let _ = vm.stop();
    }

    #[cfg(feature = "fiber")]
    #[test]
    fn two_vm_fiber_rejects_foreign_process_handle_across_verbs() {
        use crate::{ProcessSpec, Vm, VmConfig};
        use std::sync::mpsc;

        let vm_a = Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).unwrap();
        let vm_b = Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).unwrap();

        let handle_a = vm_a
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(|mut ctx| async move {
                let _ = ctx.recv::<i64>().await;
                Ok(())
            }))
            .unwrap();

        let (b_msg_tx, b_msg_rx) = mpsc::channel();
        let _handle_b = vm_b
            .node()
            .spawn_process_blocking(ProcessSpec::async_task(move |mut ctx| async move {
                if let Ok(msg) = ctx.recv_timeout::<i64>(Duration::from_millis(150)).await {
                    let _ = b_msg_tx.send(format!("{msg:?}"));
                }
                Ok(())
            }))
            .unwrap();

        let foreign = handle_a.clone();
        let (tx, rx) = mpsc::channel();
        vm_b.node()
            .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
                let send_err = fiber.send(&foreign, 1_i64);
                let cast_err = fiber.cast(&foreign, 2_i64);
                let call_err =
                    fiber.call_raw::<i64, i64>(&foreign, 3_i64, Duration::from_millis(200));
                let timer_err = fiber.send_after(&foreign, 4_i64, Duration::from_millis(10));
                let _ = tx.send((send_err, cast_err, call_err, timer_err));
                Ok(())
            }))
            .unwrap();

        let (send_err, cast_err, call_err, timer_err) =
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(
            matches!(send_err, Err(FiberSendError::ForeignProcessHandle { .. })),
            "fiber.send with foreign ProcessHandle must reject: {send_err:?}"
        );
        assert!(
            matches!(cast_err, Err(FiberSendError::ForeignProcessHandle { .. })),
            "fiber.cast with foreign ProcessHandle must reject: {cast_err:?}"
        );
        assert!(
            matches!(call_err, Err(FiberCallError::ForeignProcessHandle { .. })),
            "fiber.call with foreign ProcessHandle must reject: {call_err:?}"
        );
        assert!(
            matches!(
                timer_err,
                Err(ProcessEffectError::ForeignProcessHandle { .. })
            ),
            "fiber.send_after with foreign ProcessHandle must reject: {timer_err:?}"
        );
        assert!(
            b_msg_rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "colliding local actor in vm_b must not receive any message from foreign handle"
        );
        let _ = vm_a.stop_blocking();
        let _ = vm_b.stop_blocking();
    }

    #[test]
    fn thread_home_zero_timeout_and_exact_retired_monitor_filtering() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let inner = Arc::clone(&vm.node().inner);
        let pid = RawWord::local_pid(0, 50, 0);
        let bridge = Arc::new(ThreadBridge::new());
        let mut tctx = ThreadCtx::new(pid, Arc::clone(&bridge), Arc::new(|| {}));
        let owner = inner.owners.owner_for(CorePid::new(0, 50));
        let mut ctx = CoreThreadCtx {
            raw_ctx: &mut tctx,
            inner: Arc::clone(&inner),
            owner,
        };

        let make_down = |mon_ref: u64| -> DetachedTerm {
            let mut heap = RegionOwner::with_capacity(32, 8);
            let ref_w = alloc_local_ref_on_owner(&mut heap, mon_ref);
            let proc_atom = RawWord::atom(inner.atoms.intern("process"));
            let noproc = RawWord::atom(inner.dir.atom_noproc);
            heap.reserve_young(6);
            let idx = heap.young_top;
            heap.young[idx] = RawWord::tuple_header(5);
            heap.young[idx + 1] = RawWord::atom(ATOM_DOWN);
            heap.young[idx + 2] = ref_w;
            heap.young[idx + 3] = proc_atom;
            heap.young[idx + 4] = RawWord::local_pid(0, 99, 0);
            heap.young[idx + 5] = noproc;
            heap.young_top = idx + 6;
            DetachedTerm::from_owner(&mut heap, RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx))
        };

        // 1. Insert 300 retired private monitors (> 256): oldest entry must never be evicted.
        let first_mon = alloc_kernel_ref_id();
        bridge.retire_monitor(first_mon);
        for _ in 0..300 {
            bridge.retire_monitor(alloc_kernel_ref_id());
        }
        let user_msg = inner.encode_detached(&42_i64).unwrap();
        // Pushing the retired DOWN after retirement drops it immediately at the bridge.
        bridge.push_to_thread(make_down(first_mon));
        bridge.push_to_thread(user_msg);
        assert_eq!(
            bridge.retired_monitor_count(),
            300,
            "bridge must drop retired DOWN and remove its record immediately"
        );

        // 2. Also verify a DOWN pushed *before* retirement is skipped on zero-timeout receive.
        let pre_mon = alloc_kernel_ref_id();
        bridge.push_to_thread(make_down(pre_mon));
        bridge.push_to_thread(inner.encode_detached(&77_i64).unwrap());
        bridge.retire_monitor(pre_mon);
        assert_eq!(ctx.recv::<i64>(Duration::ZERO).unwrap(), 42);
        let got = ctx.recv::<i64>(Duration::ZERO);
        assert_eq!(
            got.unwrap(),
            77,
            "recv(Duration::ZERO) must return ready mail behind a retired private DOWN"
        );
        assert_eq!(
            bridge.retired_monitor_count(),
            300,
            "retired monitor entry must be removed once its single DOWN is flushed"
        );
        let _ = vm.stop();
    }

    #[test]
    fn thread_home_512_zero_timeout_calls_reclaim_retired_monitors_without_recv() {
        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node().clone();
        let target = node
            .spawn_process(CoreProcessSpec::async_fn(|ctx| async move {
                loop {
                    let _ = ctx.recv_raw().await;
                }
            }))
            .unwrap();
        let target_raw = target.raw_pid();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let _caller = node
            .spawn_process(CoreProcessSpec::thread(move |ctx| {
                for _ in 0..512 {
                    let res = ctx.call::<i64, i64>(
                        ProcessDest::raw_pid(target_raw),
                        &1_i64,
                        Duration::ZERO,
                    );
                    assert!(matches!(res, Err(CallError::Timeout)), "{res:?}");
                }
                let deadline = Instant::now() + Duration::from_secs(2);
                while ctx.retired_call_monitor_count() > 0 && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let _ = done_tx.send(ctx.retired_call_monitor_count());
                Ok(())
            }))
            .unwrap();
        let retained = done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            retained, 0,
            "512 zero-timeout calls on a quiet ThreadHome must reclaim all retired monitor IDs without caller recv"
        );
        let _ = target.exit("kill");
        let _ = vm.stop();
    }

    #[cfg(feature = "beam-core")]
    #[test]
    fn beam_thread_home_512_zero_timeout_calls_reclaim_retired_monitors_without_recv() {
        let vm = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node().clone();
        let target = node
            .spawn_process(CoreProcessSpec::async_fn(|ctx| async move {
                loop {
                    let _ = ctx.recv_raw().await;
                }
            }))
            .unwrap();
        let target_raw = target.raw_pid();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let _caller = node
            .spawn_process(CoreProcessSpec::thread(move |ctx| {
                for _ in 0..512 {
                    let res = ctx.call::<i64, i64>(
                        ProcessDest::raw_pid(target_raw),
                        &1_i64,
                        Duration::ZERO,
                    );
                    assert!(matches!(res, Err(CallError::Timeout)), "{res:?}");
                }
                let deadline = Instant::now() + Duration::from_secs(2);
                while ctx.retired_call_monitor_count() > 0 && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(2));
                }
                let _ = done_tx.send(ctx.retired_call_monitor_count());
                Ok(())
            }))
            .unwrap();
        let retained = done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            retained, 0,
            "512 zero-timeout calls on a BEAM ThreadHome must reclaim all retired monitor IDs without caller recv"
        );
        let _ = target.exit("kill");
        let _ = vm.stop();
    }

    #[cfg(feature = "beam-core")]
    #[test]
    fn thread_home_same_pid_apply_does_not_observe_retired_private_down() {
        use crate::{Vm, VmConfig};

        let vm = Vm::start_blocking(VmConfig::new().schedulers(1)).unwrap();
        let node = vm.node();
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
        let src_dir = tempfile::tempdir().expect("tempdir");
        let erl_path = src_dir.path().join("thread_apply_mail_probe.erl");
        std::fs::write(
            &erl_path,
            "-module(thread_apply_mail_probe).\n\
             -export([take_msg/0, reply_and_exit/0]).\n\
             reply_and_exit() ->\n\
                 receive\n\
                     {'$gen_call', {From, Tag}, _} ->\n\
                         From ! {Tag, 100},\n\
                         ok\n\
                 end.\n\
             take_msg() ->\n\
                 receive\n\
                     Msg -> {got, Msg}\n\
                 after 60 ->\n\
                     empty\n\
                 end.\n",
        )
        .unwrap();
        let erlc = otp.executable("erlc").expect("erlc");
        let status = std::process::Command::new(erlc)
            .arg("-o")
            .arg(src_dir.path())
            .arg(&erl_path)
            .stdin(std::process::Stdio::null())
            .status()
            .expect("run erlc");
        assert!(status.success());
        let beam = std::fs::read(src_dir.path().join("thread_apply_mail_probe.beam")).unwrap();
        node.load_beam_bytes_blocking(&beam).unwrap();

        // Spawn a BEAM target on the single scheduler so it sends the reply and
        // exits in the same turn, deterministically enqueueing the private DOWN
        // behind the reply before the caller can run `apply_caught`.
        let target_raw = node
            .core()
            .inner
            .spawn_beam_mfa("thread_apply_mail_probe", "reply_and_exit", &[])
            .expect("spawn target BEAM process");
        let (tx, rx) = std::sync::mpsc::channel();
        let _caller = node
            .core()
            .spawn_process(CoreProcessSpec::thread(move |ctx| {
                let reply: i64 = ctx
                    .call(
                        ProcessDest::raw_pid(target_raw),
                        &1_i64,
                        Duration::from_secs(2),
                    )
                    .expect("call succeeds");
                assert_eq!(reply, 100);
                // Immediately run same-PID BEAM apply that reads the process mailbox.
                let seen: OwnedTerm = ctx
                    .apply_caught("thread_apply_mail_probe", "take_msg", &[] as &[i64])
                    .expect("apply_caught runs");
                let _ = tx.send(seen);
                Ok(())
            }))
            .unwrap();
        let seen = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            seen.as_atom(),
            Some(Atom::known("empty")),
            "same-PID apply must not observe a retired private call DOWN, got {seen:?}"
        );
        let _ = vm.stop_blocking();
    }

    #[test]
    fn service_receive_timeout_stops_abnormally_when_timer_arming_fails() {
        use crate::raw_gen_server::{
            self, Action, Call, CallReply, EtfTerm, GenServer as RawGenServer,
        };
        use crate::{
            FiberSendError, NoMessage, ProcessEffectError, ServiceContext, ServiceSpec,
            TypedAction, TypedGenServer, Vm, VmConfig,
        };

        struct TimedTypedSvc(Arc<AtomicBool>);
        impl TypedGenServer for TimedTypedSvc {
            type Calls = NoMessage;
            type Cast = i64;
            type Info = NoMessage;
            fn handle_cast(
                &mut self,
                _cast: i64,
                _ctx: &mut ServiceContext<'_>,
            ) -> TypedAction<Self> {
                TypedAction::Timeout {
                    after: Duration::from_secs(60),
                }
            }
            fn handle_timeout(&mut self, _ctx: &mut ServiceContext<'_>) -> TypedAction<Self> {
                self.0.store(true, Ordering::Release);
                TypedAction::Continue
            }
        }

        static RAW_TIMEOUT_FIRED: AtomicBool = AtomicBool::new(false);
        struct TimedRawSvc;
        impl RawGenServer for TimedRawSvc {
            type State = ();
            fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
                Ok(())
            }
            fn handle_call(
                state: Self::State,
                _call: Call,
                _ctx: &mut raw_gen_server::Context<'_>,
            ) -> CallReply<Self::State> {
                CallReply::NoReply { state }
            }
            fn handle_cast(
                state: Self::State,
                _message: EtfTerm,
                _ctx: &mut raw_gen_server::Context<'_>,
            ) -> Action<Self::State> {
                Action::ContinueTimeout {
                    state,
                    after_ms: 60_000,
                }
            }
            fn handle_info(
                state: Self::State,
                message: EtfTerm,
                _ctx: &mut raw_gen_server::Context<'_>,
            ) -> Action<Self::State> {
                if message == EtfTerm::Atom(Atom::known("timeout")) {
                    RAW_TIMEOUT_FIRED.store(true, Ordering::Release);
                }
                Action::Continue { state }
            }
        }

        RAW_TIMEOUT_FIRED.store(false, Ordering::Release);
        let vm = Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).unwrap();
        let node = vm.node();
        let typed_timeout_fired = Arc::new(AtomicBool::new(false));
        let typed_flag = Arc::clone(&typed_timeout_fired);
        let (typed_svc, typed_birth) = node
            .spawn_service_monitored_blocking(ServiceSpec::typed(move || {
                TimedTypedSvc(Arc::clone(&typed_flag))
            }))
            .unwrap();
        let (raw_svc, raw_birth) = node
            .spawn_service_monitored_blocking(ServiceSpec::gen_server::<TimedRawSvc>(
                EtfTerm::Atom(Atom::known("ok")),
            ))
            .unwrap();

        // Simulate timer scheduling failure on a live VM (worker unavailable).
        node.core().inner.timers.state.lock().unwrap().stopped = true;

        node.cast_blocking(&typed_svc, 1_i64).unwrap();
        node.cast_blocking(&raw_svc, 1_i64).unwrap();

        let typed_reason = typed_birth
            .wait_timeout_blocking(Duration::from_secs(2))
            .expect("TypedGenServer must terminate abnormally on timer arming failure");
        let (typed_tag, typed_msg): (Atom, String) = typed_reason
            .decode()
            .expect("TypedGenServer exit reason is {timer_worker_spawn, Msg}");
        assert_eq!(typed_tag.as_str(), "timer_worker_spawn");
        assert!(!typed_msg.is_empty());
        assert!(
            !typed_timeout_fired.load(Ordering::Acquire),
            "TypedGenServer must not fabricate a premature Timeout"
        );

        let raw_reason = raw_birth
            .wait_timeout_blocking(Duration::from_secs(2))
            .expect("RawGenServer must terminate abnormally on timer arming failure");
        let (raw_tag, raw_msg): (Atom, String) = raw_reason
            .decode()
            .expect("RawGenServer exit reason is {timer_worker_spawn, Msg}");
        assert_eq!(raw_tag.as_str(), "timer_worker_spawn");
        assert!(!raw_msg.is_empty());
        assert!(
            !RAW_TIMEOUT_FIRED.load(Ordering::Acquire),
            "RawGenServer must not fabricate a premature timeout info"
        );

        let timer_err = ProcessEffectError::TimerWorkerSpawn("EAGAIN".to_owned());
        assert!(matches!(timer_err, ProcessEffectError::TimerWorkerSpawn(_)));
        let fiber_err = FiberSendError::TimerWorkerSpawn("EAGAIN".to_owned());
        assert!(matches!(fiber_err, FiberSendError::TimerWorkerSpawn(_)));
        let _ = vm.stop_blocking();
    }

    #[test]
    fn core_node_send_rejects_foreign_fiber_dest_vm_pid() {
        use crate::{ProcessSpec, Vm, VmConfig};

        let vm1 = Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).unwrap();
        let vm2 = Vm::start_blocking(VmConfig::new().native_only().schedulers(1)).unwrap();

        let (got_tx, got_rx) = std::sync::mpsc::channel();
        let foreign_handle = vm1
            .node()
            .spawn_process_blocking(ProcessSpec::thread(|mut ctx| {
                let _ = ctx.recv_timeout::<i64>(Duration::from_secs(2));
                Ok(())
            }))
            .unwrap();
        let local_handle = vm2
            .node()
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                if let Ok(msg) = ctx.recv_timeout::<i64>(Duration::from_millis(120)) {
                    let _ = got_tx.send(msg);
                }
                Ok(())
            }))
            .unwrap();
        assert_eq!(
            foreign_handle.core.raw_pid(),
            local_handle.core.raw_pid(),
            "test requires colliding raw PIDs across the two VMs"
        );

        let foreign_dest = FiberDest::from(&foreign_handle);
        let send_err = vm2.node().core().send(foreign_dest, &99_i64);
        assert!(
            matches!(
                send_err,
                Err(SendError::Destination(
                    NodeDestError::ForeignProcessHandle { .. }
                ))
            ),
            "CoreNode::send must reject FiberDest::VmPid from another VM, got {send_err:?}"
        );
        assert!(
            got_rx.recv_timeout(Duration::from_millis(200)).is_err(),
            "colliding local process in VM 2 must not receive mail sent to VM 1's handle"
        );

        let _ = vm1.stop_blocking();
        let _ = vm2.stop_blocking();
    }

    #[test]
    fn birth_waiter_panicking_waker_and_drop_payload_contained_on_all_profiles() {
        use std::sync::mpsc;
        use std::task::{Wake, Waker};

        struct PanicWaker;
        impl Wake for PanicWaker {
            fn wake(self: Arc<Self>) {
                panic!("caller waker exploded");
            }
        }

        struct PanicPayloadOnDrop;
        impl Drop for PanicPayloadOnDrop {
            fn drop(&mut self) {
                panic!("panic payload destructor exploded");
            }
        }

        struct DoublePanicWaker;
        impl Wake for DoublePanicWaker {
            fn wake(self: Arc<Self>) {
                std::panic::panic_any(PanicPayloadOnDrop);
            }
        }

        struct ChannelWaker(Mutex<Option<mpsc::Sender<()>>>);
        impl Wake for ChannelWaker {
            fn wake(self: Arc<Self>) {
                if let Some(tx) = self.0.lock().unwrap().take() {
                    let _ = tx.send(());
                }
            }
        }

        let vm = CoreVm::start_native(CoreVmConfig::new().schedulers(1)).unwrap();
        let node = vm.node();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let (_child, receipt) = node
            .spawn_process_monitored(CoreProcessSpec::thread(move |_ctx| {
                let _ = done_rx.recv_timeout(Duration::from_secs(2));
                Ok(())
            }))
            .unwrap();

        let (wake_tx, wake_rx) = mpsc::channel();
        let panic_waker = Waker::from(Arc::new(PanicWaker));
        let double_panic_waker = Waker::from(Arc::new(DoublePanicWaker));
        let good_waker = Waker::from(Arc::new(ChannelWaker(Mutex::new(Some(wake_tx)))));
        let mut fut1 = core::pin::pin!(receipt.wait());
        let mut fut2 = core::pin::pin!(receipt.wait());
        let mut fut3 = core::pin::pin!(receipt.wait());
        assert!(
            fut1.as_mut()
                .poll(&mut Context::from_waker(&panic_waker))
                .is_pending()
        );
        assert!(
            fut2.as_mut()
                .poll(&mut Context::from_waker(&double_panic_waker))
                .is_pending()
        );
        assert!(
            fut3.as_mut()
                .poll(&mut Context::from_waker(&good_waker))
                .is_pending()
        );
        let _ = done_tx.send(());
        assert!(
            receipt
                .wait_timeout_blocking(Duration::from_secs(2))
                .is_ok()
        );
        assert!(
            wake_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "later waiter must still wake on publish_outcome after panicking and double-panicking wakers"
        );

        // Also verify `mark_closed` containment when the VM stops with pending waiters.
        let (_child2, receipt2) = node
            .spawn_process_monitored(CoreProcessSpec::thread(|ctx| {
                let _ = ctx.recv::<i64>(Duration::from_secs(5));
                Ok(())
            }))
            .unwrap();
        let (close_tx, close_rx) = mpsc::channel();
        let panic_waker2 = Waker::from(Arc::new(PanicWaker));
        let double_panic_waker2 = Waker::from(Arc::new(DoublePanicWaker));
        let good_waker2 = Waker::from(Arc::new(ChannelWaker(Mutex::new(Some(close_tx)))));
        let mut close_fut1 = core::pin::pin!(receipt2.wait());
        let mut close_fut2 = core::pin::pin!(receipt2.wait());
        let mut close_fut3 = core::pin::pin!(receipt2.wait());
        assert!(
            close_fut1
                .as_mut()
                .poll(&mut Context::from_waker(&panic_waker2))
                .is_pending()
        );
        assert!(
            close_fut2
                .as_mut()
                .poll(&mut Context::from_waker(&double_panic_waker2))
                .is_pending()
        );
        assert!(
            close_fut3
                .as_mut()
                .poll(&mut Context::from_waker(&good_waker2))
                .is_pending()
        );
        let _ = vm.stop();
        assert!(
            close_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "later waiter must still wake on mark_closed after panicking and double-panicking wakers"
        );
    }

    #[cfg(feature = "beam-core")]
    #[test]
    fn attached_host_stop_contains_panicking_waker_and_wakes_later_receipts() {
        use std::sync::atomic::AtomicUsize;
        use std::task::{Wake, Waker};

        struct PanicPayloadOnDrop;
        impl Drop for PanicPayloadOnDrop {
            fn drop(&mut self) {
                panic!("attached stop drop exploded");
            }
        }

        struct DoublePanicWaker;
        impl Wake for DoublePanicWaker {
            fn wake(self: Arc<Self>) {
                std::panic::panic_any(PanicPayloadOnDrop);
            }
        }

        struct CountWake(AtomicUsize);
        impl Wake for CountWake {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let owner = CoreVm::start(CoreVmConfig::new().schedulers(1)).unwrap();
        let owner_inner = &owner.node().inner;
        let attached = CoreVm::attach(AttachedVm {
            node_name: owner_inner.node_atom.as_str().to_owned(),
            creation: owner_inner.creation(),
            dir: Arc::clone(&owner_inner.dir),
            atoms: Arc::clone(&owner_inner.atoms),
            nodes: Arc::clone(&owner_inner.nodes),
            resources: (*owner_inner.resources).clone(),
            code_server_view: None,
        })
        .unwrap();

        let (child1, receipt1) = attached
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();
        let (child2, receipt2) = attached
            .node()
            .spawn_process_monitored(CoreProcessSpec::async_fn(|ctx| async move {
                let _ = ctx.recv_raw().await;
            }))
            .unwrap();

        let bad_waker = Waker::from(Arc::new(DoublePanicWaker));
        let good_wakes = Arc::new(CountWake(AtomicUsize::new(0)));
        let good_waker = Waker::from(Arc::clone(&good_wakes));
        {
            let mut fut1 = core::pin::pin!(receipt1.wait());
            let mut fut2 = core::pin::pin!(receipt2.wait());
            assert!(
                fut1.as_mut()
                    .poll(&mut Context::from_waker(&bad_waker))
                    .is_pending()
            );
            assert!(
                fut2.as_mut()
                    .poll(&mut Context::from_waker(&good_waker))
                    .is_pending()
            );

            let stopped = catch_unwind(AssertUnwindSafe(|| attached.stop()));
            assert!(
                stopped.is_ok(),
                "attached host stop must contain panicking birth waiter wakers"
            );
            assert!(
                good_wakes.0.load(Ordering::SeqCst) >= 1,
                "later birth receipt must still wake after an earlier receipt's waker panics"
            );
        }
        drop(receipt1);
        drop(receipt2);
        let _ = owner.node().exit_raw(child1.raw_pid(), "kill");
        let _ = owner.node().exit_raw(child2.raw_pid(), "kill");
        let _ = owner.stop();
    }

    #[cfg(feature = "beam-core")]
    #[test]
    fn thread_home_stop_blocking_does_not_deadlock() {
        use crate::{ProcessSpec, ShutdownOutcome, Vm, VmConfig};

        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");

        // 1. ThreadHome calls `vm.stop_blocking()` concurrently while `init:stop`
        //    already owns shutdown AND an external caller awaits `shutdown(None, true)`:
        //    the ThreadHome returns non-blockingly while the external caller only
        //    observes completion *after* the ThreadHome has fully exited.
        let vm = Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib")))
            .expect("VM boots");
        let node = vm.node().clone();
        let inner_ext = Arc::clone(&node.core().inner);
        let hook_entered = Arc::new(AtomicBool::new(false));
        let hook_entered_cb = Arc::clone(&hook_entered);
        node.core().inner.register_on_stop_hook(move || {
            hook_entered_cb.store(true, Ordering::Release);
            std::thread::sleep(Duration::from_millis(80));
        });
        let thread_exited = Arc::new(AtomicBool::new(false));
        let thread_exited_worker = Arc::clone(&thread_exited);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let vm_slot = Arc::new(Mutex::new(Some(vm)));
        let vm_for_thread = Arc::clone(&vm_slot);
        let entered_for_thread = Arc::clone(&hook_entered);
        node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !entered_for_thread.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            let owned_vm = vm_for_thread.lock().unwrap().take().expect("vm handle");
            let outcome = owned_vm.stop_blocking();
            let _ = done_tx.send(outcome);
            // Keep executing after returning from self-stop; external waiters
            // must not observe terminal completion until this thread exits.
            std::thread::sleep(Duration::from_millis(80));
            thread_exited_worker.store(true, Ordering::Release);
            Ok(())
        }))
        .expect("spawn thread home");

        let _reply: Result<Atom, _> = node.eval_blocking(
            "init",
            "stop",
            &[OwnedTerm::from_i64(5)],
            Duration::from_secs(5),
        );
        let ext_thread_exited = Arc::clone(&thread_exited);
        let ext_waiter = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !hook_entered.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(2));
            }
            let _ = inner_ext.shutdown(None, true);
            (
                inner_ext.halted(),
                ext_thread_exited.load(Ordering::Acquire),
            )
        });
        let outcome = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("ThreadHome calling vm.stop_blocking() during init:stop must not deadlock");
        assert_eq!(outcome, ShutdownOutcome::Halted { status: 5 });
        let (ext_halted, observed_exited) = ext_waiter.join().unwrap();
        assert_eq!(ext_halted, Some(5));
        assert!(
            observed_exited,
            "external stop waiter must only observe Halted after ThreadHome has fully exited"
        );

        // 2. ThreadHome calls `vm.stop_blocking()` while `ShutdownPhase::Running`:
        //    it must hand off retirement to an independent owner thread so external
        //    waiters only observe completion after the ThreadHome and its finalizer exit.
        let vm2 = Vm::start_blocking(VmConfig::new().native_only().schedulers(1))
            .expect("native VM boots");
        let node2 = vm2.node().clone();
        let inner2_ext = Arc::clone(&node2.core().inner);
        let worker2_done = Arc::new(AtomicBool::new(false));
        let worker2_done_cb = Arc::clone(&worker2_done);
        let (done2_tx, done2_rx) = std::sync::mpsc::channel();
        let vm2_slot = Arc::new(Mutex::new(Some(vm2)));
        let vm2_for_thread = Arc::clone(&vm2_slot);
        node2
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                let owned_vm = vm2_for_thread.lock().unwrap().take().expect("vm2 handle");
                let outcome = owned_vm.stop_blocking();
                let _ = done2_tx.send(outcome);
                std::thread::sleep(Duration::from_millis(80));
                worker2_done_cb.store(true, Ordering::Release);
                Ok(())
            }))
            .expect("spawn self-stopping thread home");
        let outcome2 = done2_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("ThreadHome winning shutdown must not deadlock joining itself");
        assert!(matches!(
            outcome2,
            ShutdownOutcome::Drained | ShutdownOutcome::TimedOut
        ));
        let _ = inner2_ext.shutdown(drain_within(Duration::from_secs(2)), true);
        assert!(
            worker2_done.load(Ordering::Acquire),
            "external shutdown waiter must observe completion only after self-stopping ThreadHome exits"
        );
    }

    #[cfg(feature = "beam-core")]
    #[test]
    fn stop_blocking_waits_for_slow_stop_hook_after_init_stop() {
        use crate::{ShutdownOutcome, Vm, VmConfig};

        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
        let vm = Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib")))
            .expect("VM boots");
        let hook_started = Arc::new(AtomicBool::new(false));
        let hook_finished = Arc::new(AtomicBool::new(false));
        let started_cb = Arc::clone(&hook_started);
        let finished_cb = Arc::clone(&hook_finished);
        vm.node().core().inner.register_on_stop_hook(move || {
            started_cb.store(true, Ordering::Release);
            std::thread::sleep(Duration::from_millis(120));
            finished_cb.store(true, Ordering::Release);
        });

        let _reply: Result<Atom, _> = vm.node().eval_blocking(
            "init",
            "stop",
            &[OwnedTerm::from_i64(7)],
            Duration::from_secs(10),
        );

        let deadline = Instant::now() + Duration::from_secs(10);
        while !hook_started.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "init:stop must invoke on_vm_stop"
            );
            std::thread::sleep(Duration::from_millis(2));
        }

        let outcome = vm.stop_blocking();
        assert_eq!(outcome, ShutdownOutcome::Halted { status: 7 });
        assert!(
            hook_finished.load(Ordering::Acquire),
            "explicit Vm::stop_blocking() must wait until halt's stop hooks finish"
        );
    }

    #[cfg(feature = "beam-core")]
    #[test]
    fn tty_select_sink_routes_to_owning_vm_after_sibling_vm_starts_and_stops() {
        use crate::{Delivery, ProcessSpec, Vm, VmConfig};

        type SelectMsg = (Atom, OwnedTerm, OwnedTerm, Atom);

        let vm_a = Vm::start_blocking(VmConfig::new().schedulers(1)).expect("VM A boots");
        let (a_tx, a_rx) = std::sync::mpsc::channel::<SelectMsg>();
        let proc_a = vm_a
            .node()
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                while let Some(Delivery::Info(msg)) = ctx.recv::<SelectMsg>() {
                    let _ = a_tx.send(msg);
                }
                Ok(())
            }))
            .expect("receiver A spawns");

        let (tty_a, _custody_a) =
            vm_a.node()
                .core()
                .inner
                .resources
                .alloc_resource_arc_sized(Arc::new(1_u32), None, 0);

        // Start a second VM B; this must NOT clobber VM A's tty select routing.
        let vm_b = Vm::start_blocking(VmConfig::new().schedulers(1)).expect("VM B boots");
        let (b_tx, b_rx) = std::sync::mpsc::channel::<SelectMsg>();
        let proc_b = vm_b
            .node()
            .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                while let Some(Delivery::Info(msg)) = ctx.recv::<SelectMsg>() {
                    let _ = b_tx.send(msg);
                }
                Ok(())
            }))
            .expect("receiver B spawns");

        let (tty_b, _custody_b) =
            vm_b.node()
                .core()
                .inner
                .resources
                .alloc_resource_arc_sized(Arc::new(2_u32), None, 0);

        // While both VMs are live, VM A's TtySelect routes exclusively to VM A.
        let sent = dispatch_tty_select(&TtySelect {
            target_pid: proc_a.raw_pid(),
            tty: tty_a.clone(),
            select_ref: (0, 101),
        });
        assert_eq!(sent, TtySelectDelivery::Delivered);
        let (tag1, _tty1, _ref1, event1) = a_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("VM A receives first ready_input while VM B is live");
        assert_eq!(tag1, Atom::known("select"));
        assert_eq!(event1, Atom::known("ready_input"));
        assert!(
            b_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "VM B must not receive VM A's tty readiness message"
        );

        // Stop and drop VM B completely (including handles holding its node);
        // VM A must STILL receive its notifications.
        let proc_b_raw = proc_b.raw_pid();
        drop(proc_b);
        let _ = vm_b.stop_blocking();

        let sent = dispatch_tty_select(&TtySelect {
            target_pid: proc_a.raw_pid(),
            tty: tty_a,
            select_ref: (0, 102),
        });
        assert_eq!(sent, TtySelectDelivery::Delivered);
        let (tag2, _tty2, _ref2, event2) = a_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("VM A still receives ready_input after VM B stopped and dropped");
        assert_eq!(tag2, Atom::known("select"));
        assert_eq!(event2, Atom::known("ready_input"));

        // Late notification for dropped VM B is discarded rather than misrouted to VM A.
        let sent = dispatch_tty_select(&TtySelect {
            target_pid: proc_b_raw,
            tty: tty_b,
            select_ref: (0, 103),
        });
        assert_eq!(sent, TtySelectDelivery::VmOrTargetGone);
        assert!(
            a_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "dropped VM B's late tty readiness must not misroute to VM A"
        );

        // A live VM whose process is gone has no one to deliver to.
        let (tty_a, _custody_a) =
            vm_a.node()
                .core()
                .inner
                .resources
                .alloc_resource_arc_sized(Arc::new(3_u32), None, 0);
        let sent = dispatch_tty_select(&TtySelect {
            target_pid: RawWord::pid(u32::MAX >> 8, 0),
            tty: tty_a,
            select_ref: (0, 104),
        });
        assert_eq!(sent, TtySelectDelivery::VmOrTargetGone);

        let _ = vm_a.stop_blocking();
    }

    #[cfg(feature = "beam-core")]
    #[test]
    fn a_vm_refused_at_boot_leaves_no_tty_select_target() {
        const NODE: &str = "refused_tty_boot@nohost";
        // Other tests' VMs register too, so only this test's node name counts.
        let registered = || {
            tty_select_targets().iter().any(|entry| {
                entry
                    .atoms
                    .upgrade()
                    .is_some_and(|atoms| lookup_atom_existing(&atoms, NODE).is_some())
            })
        };
        let config = || CoreVmConfig::new().node_name(NODE).schedulers(1);

        let vm = CoreVm::start(config()).expect("VM boots");
        assert!(registered(), "a booted VM registers under its node name");
        drop(vm);
        assert!(!registered());

        let refused = CoreVm::start(config().max_memory(1)).map(drop);
        assert!(
            matches!(refused, Err(CoreBootError::MemoryLimitExceeded { .. })),
            "{refused:?}"
        );
        assert!(!registered(), "the refused VM took its registration back");
    }

    /// Runs `prim_tty:tty_select/2` as a process of the VM that owns `resources`.
    #[cfg(feature = "beam-core")]
    fn arm_tty_select(atoms: &AtomTable, resources: &SharedColdResourceTable) {
        use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistry};
        use dreamvm_core_bif::{BifVal, RegionOwnerBifExt as _};

        let nif = |name, arity| {
            CoreBifRegistry::resolve_nif_stub_by_names("prim_tty", name, arity)
                .expect("a linked prim_tty NIF")
        };
        let (create, select) = (nif("tty_create", 1), nif("tty_select", 2));
        let ets = dreamvm_core_heap::ets::EtsRegistry::new();
        let mut owner = RegionOwner::with_capacity(256, 0);
        let select_ref = alloc_local_ref_on_owner(&mut owner, alloc_kernel_ref_id());
        owner
            .with_bif_ctx(|ctx| {
                let mut env = CoreBifEnv::with_defaults(ctx, RawWord::pid(1, 0), atoms, &ets);
                env.resources = resources;
                let stdout = BifVal::from_raw_unchecked_call(RawWord::atom(atoms.intern("stdout")));
                let created = CoreBifRegistry::call(create, &mut env, &[stdout]).into_result();
                let created = created.expect("tty_create/1").raw();
                let tty = env.tuple_elements(created).expect("{ok, Tty}")[1];
                let args = [tty, select_ref].map(BifVal::from_raw_unchecked_call);
                let armed = CoreBifRegistry::call(select, &mut env, &args).into_result();
                assert_eq!(armed.expect("tty_select/2").raw(), RawWord::atom(ATOM_OK));
            })
            .expect("the NIFs run");
    }

    /// The child's standard input stays open and silent, so only the VM's end
    /// can drop what it left armed.
    #[cfg(feature = "beam-core")]
    #[test]
    fn a_stopped_vm_drops_its_armed_tty_select_while_stdin_is_silent() {
        use crate::core_vm::VmIsolate;
        use crate::{Vm, VmConfig};
        use dreamvm_bif_stdlib::prim_tty_nif::clear_armed_for_table;

        const CHILD: &str = "DREAMVM_TEST_SILENT_STDIN";
        if std::env::var_os(CHILD).is_none() {
            let mut child =
                std::process::Command::new(std::env::current_exe().expect("test binary"));
            let name = std::thread::current().name().expect("test name").to_owned();
            child
                .args(["--exact", &name, "--nocapture"])
                .env(CHILD, "1");
            let run = dreamvm_test_toolchain::spawn_bounded_with_input(&mut child, b"")
                .wait(Duration::from_secs(20));
            assert!(
                run.code() == 0 && run.stdout.contains("1 passed"),
                "{}",
                run.combined()
            );
            return;
        }

        let vm = Vm::start_blocking(VmConfig::new().schedulers(1)).expect("VM boots");
        let inner = Arc::clone(&vm.node().core().inner);
        let arm_vm = || arm_tty_select(&inner.atoms, &inner.resources);
        let vm_table = inner.resources.table_id();

        // Each isolate drops its own request, and leaves the other VM's alone.
        for stop in [true, false] {
            let isolate = VmIsolate::new();
            let code = isolate.code_server();
            let isolate_table = code.resources.table_id();
            arm_tty_select(isolate.atoms(), &code.resources);
            assert!(clear_armed_for_table(isolate_table), "the isolate armed");
            arm_tty_select(isolate.atoms(), &code.resources);
            if stop {
                let _ = isolate.stop();
            } else {
                drop(isolate);
            }
            assert!(!clear_armed_for_table(isolate_table));

            let sibling = VmIsolate::new();
            arm_vm();
            let _ = sibling.stop();
            assert!(clear_armed_for_table(vm_table), "the VM's request survived");
        }

        // `inner` outlives the stop, as a process handle would.
        arm_vm();
        let _ = vm.stop_blocking();
        assert!(!clear_armed_for_table(vm_table));
    }
}

/// Ports and sockets of a whole VM, in both hosts. Every probe answers `ok` or
/// crashes with what it saw.
#[cfg(all(
    test,
    target_os = "linux",
    feature = "beam-std",
    feature = "net",
    feature = "ports"
))]
mod port_and_socket_tests {
    use std::io::Read as _;
    use std::time::Duration;

    use dreamvm_nif::core_codec::OwnedTerm;
    use dreamvm_test_toolchain::{OtpInstallation, OtpOraclePool};

    use crate::core_vm::{ExecOutcome, VmIsolate, VmIsolateConfig};
    use crate::{Vm, VmConfig};

    const PROBE_ERL: &str = r#"
-module(port_socket_probe).
-export([netns_open/1, port_monitors/1, socket_monitors/1, takeover/1, backlog/1,
         ended_port_names/0]).

%% Registers a port and ends it, in each way there is. A `DOWN` after an exit
%% signal finds the name already gone.
ended_port_names() ->
    Exit = fun(Reason) ->
        fun(P) ->
            {registered_name, Name} = erlang:port_info(P, registered_name),
            Mon = monitor(port, Name),
            true = exit(P, Reason),
            receive {'DOWN', Mon, port, {Name, _}, _} -> undefined = whereis(Name) end
        end
    end,
    Ends = [{exited_port, Exit(kill)}, {shut_down_port, Exit(shutdown)},
            {closed_port, fun port_close/1},
            {told_to_close_port,
             fun(P) -> P ! {self(), close}, receive {P, closed} -> ok end end}],
    process_flag(trap_exit, true),
    [begin
         P = open_port({spawn, "cat"}, []),
         true = register(Name, P),
         End(P)
     end || {Name, End} <- Ends],
    ok.

%% INET_REQ_OPEN, for a port command.
open_op() -> 16#03f1a301.

%% Traces and profiles one port_control/3 that waits for the FIFO Path.
netns_open(Path) ->
    Ms = [erlang, erts_internal],
    [ok = netns_open(Path, M) || M <- Ms],
    [ok = trace_order(M) || M <- Ms, _ <- lists:seq(1, 20)],
    given_up(Path, Ms).

%% A worker that answers at once does not overtake the trace of the request,
%% though the caller's turn still has much to report to the tracer before it.
trace_order(M) ->
    Open = open_op(),
    S = open_port({spawn_driver, "tcp_inet"}, [binary]),
    ok = prim_inet:setopts(S, [{netns, <<"/nonexistent/ns">>}]),
    Ns = lists:seq(1, 300),
    Other = spawn(fun() -> receive stop -> ok end end),
    {Child, Mon} = spawn_monitor(fun() ->
        receive go -> ok end,
        [Other ! N || N <- Ns],
        M:port_control(S, Open, <<1, 1, 0>>)
    end),
    1 = erlang:trace(S, true, [send, 'receive']),
    1 = erlang:trace(Child, true, [send]),
    Child ! go,
    receive {'DOWN', Mon, process, Child, normal} -> ok end,
    Expected = [{trace, Child, send, N, Other} || N <- Ns] ++
        [{trace, S, 'receive', {Child, {control, {Open, <<1, 1, 0>>}}}},
         {trace, S, send, {S, {control, <<0, "enoent">>}}, Child}],
    [receive T when element(1, T) =:= trace -> E = T after 5000 -> exit(no_trace) end
     || E <- Expected],
    Other ! stop,
    1 = erlang:trace(S, false, [all]),
    true = port_close(S),
    [] = traces(0),
    ok.

netns_open(Path, M) ->
    Self = self(),
    Open = open_op(),
    S = open_port({spawn_driver, "tcp_inet"}, [binary]),
    ok = prim_inet:setopts(S, [{netns, Path}]),
    {Child, Mon} = spawn_monitor(fun() ->
        receive go -> ok end,
        process_flag(save_calls, 100),
        Reply = M:port_control(S, Open, <<1, 1, 0>>),
        {last_calls, Calls} = process_info(self(), last_calls),
        [_] = [C || {_, port_control, 3} = C <- Calls],
        receive early -> ok after 0 -> exit(no_message) end,
        exit({reply, Reply})
    end),
    1 = erlang:trace(S, true, [send, 'receive']),
    1 = erlang:trace_pattern({erts_internal, port_control, 3}, true, []),
    1 = erlang:trace(Child, true, [call]),
    Profiler = spawn(fun() -> profile(S, []) end),
    erlang:system_profile(Profiler, [runnable_ports]),
    Child ! go,
    await_waiting(Child, 2000),
    %% An ordinary message does not end the wait.
    Child ! early,
    timer:sleep(20),
    {status, waiting} = process_info(Child, status),
    %% The port reports its reply also when the caller does not run.
    true = erlang:suspend_process(Child),
    release(Path),
    Sent = receive {trace, S, send, _, _} = T -> T after 5000 -> exit(no_trace) end,
    Sent = {trace, S, send, {S, {control, <<0, "einval">>}}, Child},
    true = erlang:resume_process(Child),
    Reply = receive {'DOWN', Mon, process, Child, {reply, R}} -> R end,
    %% A FIFO is no network namespace.
    [0 | "einval"] = Reply,
    erlang:system_profile(undefined, []),
    Profiler ! {events, Self},
    receive {profile, Events} -> [active, inactive] = Events end,
    Call = {trace, Child, call, {M, port_control, [S, Open, <<1, 1, 0>>]}},
    Traced = [Call || M =:= erts_internal] ++
        [{trace, S, 'receive', {Child, {control, {Open, <<1, 1, 0>>}}}}],
    Traced = traces(),
    1 = erlang:trace_pattern({erts_internal, port_control, 3}, false, []),
    %% Tracing and profiling that end during the call report nothing after it,
    %% not even to a profiler that registers again.
    Late = spawn(fun() -> profile(S, []) end),
    erlang:system_profile(Late, [runnable_ports]),
    {Quiet, QMon} = spawn_monitor(fun() -> M:port_control(S, Open, <<1, 1, 0>>) end),
    await_waiting(Quiet, 2000),
    1 = erlang:trace(S, false, [all]),
    erlang:system_profile(undefined, []),
    erlang:system_profile(Late, [runnable_ports]),
    release(Path),
    receive {'DOWN', QMon, process, Quiet, normal} -> ok end,
    erlang:system_profile(undefined, []),
    Late ! {events, Self},
    receive {profile, LateEvents} -> [] = LateEvents end,
    [{trace, S, 'receive', {Quiet, {control, _}}}] = traces(),
    true = port_close(S),
    ok.

%% A kill ends the wait, and closing the port fails it.
given_up(Path, Ms) ->
    Open = open_op(),
    Start = fun(M) ->
        S = open_port({spawn_driver, "tcp_inet"}, [binary]),
        ok = prim_inet:setopts(S, [{netns, Path}]),
        {Pid, Mon} = spawn_monitor(fun() ->
            exit(try M:port_control(S, Open, <<1, 1, 0>>) catch error:E -> E end)
        end),
        await_waiting(Pid, 2000),
        {S, Pid, Mon}
    end,
    [begin
        {S, Pid, Mon} = Start(M),
        exit(Pid, kill),
        receive {'DOWN', Mon, process, Pid, killed} -> ok end,
        true = port_close(S)
     end || M <- Ms],
    [begin
        {S, Pid, Mon} = Start(M),
        true = port_close(S),
        receive {'DOWN', Mon, process, Pid, badarg} -> ok end
     end || M <- Ms],
    %% With a writer, nothing waits to open the FIFO, now or later.
    {ok, _} = file:open(Path, [read, write, raw]),
    ok.

%% Lets the one request that waits to open the FIFO go on.
release(Path) ->
    {ok, W} = file:open(Path, [write, raw]),
    file:close(W).

await_waiting(Pid, N) when N > 0 ->
    case process_info(Pid, [status, message_queue_len]) of
        [{status, waiting}, {message_queue_len, 0}] -> ok;
        _ -> timer:sleep(1), await_waiting(Pid, N - 1)
    end.

profile(S, Seen) ->
    receive
        {profile, S, State, 0, _} -> profile(S, [State | Seen]);
        {profile, _, _, _, _} -> profile(S, Seen);
        {events, To} -> To ! {profile, lists:reverse(Seen)}
    end.

traces() -> traces(50).

traces(Wait) ->
    receive
        T when element(1, T) =:= trace -> [T | traces(Wait)]
    after Wait -> []
    end.

port_monitors(_) ->
    {ok, L} = prim_inet:open(tcp, inet, stream),
    {ok, _} = prim_inet:bind(L, {127, 0, 0, 1}, 0),
    ok = prim_inet:listen(L, 5),
    {monitors, []} = erlang:port_info(L, monitors),
    Self = self(),
    P = spawn(fun() ->
        {ok, _} = prim_inet:async_accept(L, -1),
        {ok, _} = prim_inet:async_accept(L, -1),
        Self ! accepting,
        receive stop -> ok end
    end),
    receive accepting -> ok end,
    {monitors, [{process, P}, {process, P}]} = erlang:port_info(L, monitors),
    false = lists:keymember(monitors, 1, erlang:port_info(L)),
    Mon = monitor(process, P),
    P ! stop,
    receive {'DOWN', Mon, process, P, normal} -> ok end,
    no_monitors(L, 1000),
    true = port_close(L),
    ok.

no_monitors(L, N) when N > 0 ->
    case erlang:port_info(L, monitors) of
        {monitors, []} -> ok;
        _ -> timer:sleep(1), no_monitors(L, N - 1)
    end.

socket_monitors(_) ->
    {ok, S} = socket:open(inet, dgram, udp, #{use_registry => false}),
    Live = erlang:monitor(socket, S),
    %% No process lists its socket monitors, to itself or to others.
    Self = self(),
    {monitors, []} = process_info(Self, monitors),
    {Asker, Asked} = spawn_monitor(fun() -> exit(process_info(Self, monitors)) end),
    receive {'DOWN', Asked, process, Asker, Listed} ->
        {monitors, [{process, Asker}]} = Listed
    end,
    Tagged = erlang:monitor(socket, S, [{tag, {my, tag}}]),
    Dropped = erlang:monitor(socket, S),
    true = erlang:demonitor(Dropped, [flush, info]),
    Flushed = erlang:monitor(socket, S),
    ok = socket:close(S),
    receive {'DOWN', Live, socket, S, _} -> ok end,
    receive {{my, tag}, Tagged, socket, S, _} -> ok end,
    %% Delivered, so `flush' removes the message and `info' says so.
    false = erlang:demonitor(Flushed, [flush, info]),
    false = erlang:demonitor(Live, [info]),
    empty(),
    %% A closed socket answers in the call, ahead of ordinary messages.
    self() ! ordinary,
    Closed = erlang:monitor(socket, S, [{tag, closed}, priority]),
    receive First -> {closed, Closed, socket, S, noproc} = First end,
    receive ordinary -> ok end,
    false = erlang:demonitor(Closed, [flush, info]),
    {'$socket', Handle} = S,
    Bare = erlang:monitor(socket, Handle),
    receive {'DOWN', Bare, socket, S, noproc} -> ok end,
    Gone = erlang:monitor(socket, S),
    false = erlang:demonitor(Gone, [flush, info]),
    empty(),
    [badarg = try erlang:monitor(socket, X) catch error:E -> E end
     || X <- [{socket, Handle}, {'$socket', atomics:new(1, [])}]],
    %% A socket that is collected closes.
    {Last, Unread} = unreachable(),
    true = erlang:garbage_collect(),
    Collected = receive {'DOWN', Last, socket, {'$socket', _} = C, closed} -> C
    after 5000 -> exit(no_down)
    end,
    false = erlang:demonitor(Unread, [flush, info]),
    %% The message names a closed socket.
    Again = erlang:monitor(socket, Collected),
    receive {'DOWN', Again, socket, Collected, noproc} -> ok
    after 5000 -> exit(no_second_down)
    end,
    {error, closed} = socket:sockname(Collected),
    empty(),
    ok.

unreachable() ->
    {ok, S} = socket:open(inet, dgram, udp, #{use_registry => false}),
    {erlang:monitor(socket, S), erlang:monitor(socket, S)}.

empty() -> receive M -> exit({unexpected, M}) after 50 -> ok end.

%% A socket and an inet port select one descriptor: the latest of them gets it.
takeover(_) ->
    Loopback = #{family => inet, addr => {127, 0, 0, 1}, port => 0},
    {ok, S} = socket:open(inet, dgram, udp, #{use_registry => false}),
    ok = socket:bind(S, Loopback),
    {ok, To} = socket:sockname(S),
    {ok, Fd} = socket:getopt(S, {otp, fd}),
    {ok, C} = socket:open(inet, dgram, udp, #{use_registry => false}),
    {select, _} = socket:recvfrom(S, 0, nowait),
    {ok, P} = prim_inet:fdopen(udp, inet, dgram, Fd),
    ok = prim_inet:setopts(P, [{active, true}, {mode, binary}]),
    ok = socket:sendto(C, <<"port">>, To),
    receive
        First -> {udp, P, {127, 0, 0, 1}, _, <<"port">>} = First
    after 5000 -> exit(no_datagram)
    end,
    empty(),
    {select, {select_info, _, Ref}} = socket:recvfrom(S, 0, nowait),
    ok = socket:sendto(C, <<"socket">>, To),
    receive
        Second -> {'$socket', S, select, Ref} = Second
    after 5000 -> exit(no_select)
    end,
    {ok, {_, <<"socket">>}} = socket:recvfrom(S, 0, nowait),
    empty(),
    true = port_close(P),
    [ok = socket:close(X) || X <- [C, S]],
    ok.

%% Leaves 16 MiB queued to a peer that does not read, in a port that closes
%% with this process.
backlog(PortBin) ->
    {ok, S} = prim_inet:open(tcp, inet, stream),
    ok = prim_inet:setopts(S, [{high_watermark, 64 bsl 20}, {active, false}]),
    ok = prim_inet:connect(S, {127, 0, 0, 1}, binary_to_integer(PortBin)),
    ok = prim_inet:send(S, binary:copy(<<0>>, 16 bsl 20)),
    ok.
"#;

    fn probe() -> Vec<u8> {
        OtpOraclePool::global()
            .expect("pinned OTP toolchain")
            .compile_erl(PROBE_ERL, Duration::from_secs(15))
            .expect("the probe compiles")
            .bytes
    }

    /// Runs `function(arg)` in a [`Vm`] and a [`VmIsolate`], and calls
    /// `stopped` after each has stopped.
    fn in_both_hosts(function: &str, mut arg: impl FnMut() -> String, mut stopped: impl FnMut()) {
        let otp = OtpInstallation::discover().expect("pinned OTP");
        let vm = Vm::start_blocking(
            VmConfig::new()
                .library_dir(otp.root().join("lib"))
                .schedulers(1)
                .start_application("kernel"),
        )
        .expect("VM boots kernel");
        vm.node()
            .load_beam_bytes_blocking(&probe())
            .expect("probe loads");
        let answer: erly_symbols::Atom = vm
            .node()
            .eval_blocking(
                "port_socket_probe",
                function,
                &[OwnedTerm::encode(&arg()).expect("argument")],
                Duration::from_secs(30),
            )
            .unwrap_or_else(|e| panic!("{function} in a Vm: {e:?}"));
        assert_eq!(answer.as_str(), "ok");
        let _ = vm.stop_blocking();
        stopped();

        let mut vm = VmIsolate::with_config(VmIsolateConfig {
            schedulers: 1,
            ..VmIsolateConfig::default()
        });
        vm.configure_code_path(dreamvm_core_code::CodePath::from_dirs(
            otp.ebin_dirs().expect("OTP ebin dirs"),
        ));
        vm.enable_real_time_clock();
        vm.ensure_kernel_io().expect("kernel I/O starts");
        vm.load_bytes(&probe(), "port_socket_probe.beam")
            .expect("probe loads");
        let arg = erly_etf::Term::Binary(arg().into_bytes());
        let answer = vm.run_scheduled_etf("port_socket_probe", function, &[arg]);
        let ok = erly_etf::Term::Atom(erly_symbols::Atom::known("ok"));
        assert!(
            matches!(&answer, Ok(ExecOutcome::Value(value)) if *value == ok),
            "{function} in a VmIsolate: {answer:?}"
        );
        let _ = vm.stop();
        stopped();
    }

    #[test]
    fn a_netns_port_control_parks_its_caller_and_runs_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let fifo = dir.path().join("ns");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        assert!(made.expect("mkfifo").success());
        let path = fifo.to_str().expect("a UTF-8 path");
        in_both_hosts("netns_open", || path.to_owned(), || {});
    }

    /// A name left behind is hidden from `whereis/1` but still in the directory.
    #[test]
    fn an_ended_port_releases_its_registered_name() {
        let otp = OtpInstallation::discover().expect("pinned OTP");
        let vm = Vm::start_blocking(
            VmConfig::new()
                .library_dir(otp.root().join("lib"))
                .schedulers(1)
                .start_application("kernel"),
        )
        .expect("VM boots kernel");
        let node = vm.node();
        node.load_beam_bytes_blocking(&probe())
            .expect("probe loads");
        let timeout = Duration::from_secs(30);
        let none: [OwnedTerm; 0] = [];
        let answer: erly_symbols::Atom = node
            .eval_blocking("port_socket_probe", "ended_port_names", &none, timeout)
            .expect("the probe runs");
        assert_eq!(answer.as_str(), "ok");
        let inner = &node.core().inner;
        let left: Vec<_> = inner
            .dir
            .export_registered_names()
            .into_iter()
            .filter(|(_, named)| named.as_port().is_some())
            .filter_map(|(name, _)| inner.atom_name(name))
            .filter(|name| name.ends_with("_port"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        let _ = vm.stop_blocking();
    }

    #[test]
    fn port_info_lists_the_processes_a_port_monitors() {
        in_both_hosts("port_monitors", String::new, || {});
    }

    #[test]
    fn socket_monitors_fire_once_and_respect_demonitor() {
        in_both_hosts("socket_monitors", String::new, || {});
    }

    #[test]
    fn a_socket_and_an_inet_port_take_one_descriptor_from_each_other() {
        in_both_hosts("takeover", String::new, || {});
    }

    #[test]
    fn stopping_a_vm_ends_a_port_that_still_flushes() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
        let port = listener.local_addr().expect("address").port();
        in_both_hosts(
            "backlog",
            || port.to_string(),
            || {
                let (mut peer, _) = listener.accept().expect("accept");
                let timeout = Some(Duration::from_secs(20));
                peer.set_read_timeout(timeout).expect("read timeout");
                let mut got = Vec::new();
                match peer.read_to_end(&mut got) {
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                    Err(e) => panic!("the port outlived its VM: {e}"),
                }
                assert!(got.len() < 16 << 20, "the port flushed all its output");
            },
        );
    }
}
