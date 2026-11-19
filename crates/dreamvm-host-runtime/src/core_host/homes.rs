//! Unified Next-Gen VM (`CoreVm` / `CoreVmBuilder` / `CoreNode`) and all 5
//! same-PID polyglot Rust process homes (`CoreAsyncCtx`, `CoreThreadCtx`,
//! `CoreFiberCtx`, `CoreTypedService`, and `CoreNode::with_process`).

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dreamvm_core_actor::{
    ALIAS_REF_FLAG, AsyncHandle, DetachedTerm, FiberCoroutine, FiberCtx, FiberStep, MigrationError,
    PendingRequest, PidSlotDirectory, ScopedProcessCtx, ServiceHomeObj, ThreadCtx, ThreadTierPool,
    alloc_kernel_ref_id, alloc_local_ref_on_owner,
};
#[cfg(feature = "beam")]
use dreamvm_core_code::{
    CodeModule, CodeServer,
    beam_loader::{BeamLoadError, load_beam_module},
};
#[cfg(feature = "beam")]
use dreamvm_core_exec::cluster::{MultiSchedulerPool, SimCluster};
use dreamvm_core_heap::cold_resources::SharedColdResourceTable;
use dreamvm_core_heap::region::{RegionOwner, ensure_proc_vec_space};
use dreamvm_core_word::erly_bridge::{
    erly_pid_to_local_raw_word, local_raw_word_to_erly_pid, resolve_erly_atom,
};
use dreamvm_core_word::{
    ATOM_DOWN, ATOM_OK, AtomTable, HDR_LOCAL_REF, HDR_SUBTAG_MASK, HDR_TUPLE, NodeIdentityTable,
    RawWord, SPACE_YOUNG, TAG_BOXED, TAG_TUPLE,
};
use dreamvm_nif::core_codec::{
    BeamDecode as NifBeamDecode, BeamEncode as NifBeamEncode, CoreDecodeError, CoreEncodeError,
};
use dreamvm_resources::core_resource::{CorePid, CoreResourceOwner, CoreResourceOwnerRegistry};
use erly_symbols::{Atom, NodeName, Pid as ErlPid};

use crate::core_host::gen_server::{
    CoreDeferredReply, CoreTypedService, CoreTypedServiceAdapter, decode_nif_on_owner,
    encode_nif_on_owner,
};
use crate::core_host::native_pool::NativeActorPool;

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
}

/// Errors produced by [`CoreNode::send`] and home `send` operations.
#[derive(Clone, PartialEq, Eq, Debug, thiserror::Error)]
pub enum CoreSendError {
    /// Target VM has already stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Target registered name or PID is not alive on this node.
    #[error("destination process is not alive (noproc)")]
    NoProc,
    /// Value failed `BeamEncode`.
    #[error("encode error: {0}")]
    Encode(CoreEncodeError),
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

/// Errors produced by typed `$gen_call` invocations across `CoreNode` and process homes.
#[derive(Clone, Debug, thiserror::Error)]
pub enum CoreCallError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Actor attempted to `$gen_call` its own `Pid` (`calling_self`).
    #[error("process attempted to gen_call itself (calling_self)")]
    CallingSelf,
    /// Target process was not alive or registered name did not resolve (`noproc`).
    #[error("no such live target process (noproc)")]
    NoProc,
    /// Target process exited before replying (`{'DOWN', Ref, process, Pid, Reason}`).
    #[error("target process exited with reason: {reason_atom:?}")]
    TargetDown {
        /// Optional atom name if the exit reason was an atom.
        reason_atom: Option<String>,
        /// Raw detached exit reason term.
        reason: DetachedTerm,
    },
    /// Call deadline expired; reply alias & monitor were retired cleanly.
    #[error("call timed out")]
    Timeout,
    /// Request failed `BeamEncode`.
    #[error("request encode error: {0}")]
    Encode(CoreEncodeError),
    /// Reply failed `BeamDecode`.
    #[error("reply decode error: {0}")]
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
    /// `CoreTypedService::init` returned `Err(reason)`.
    #[error("service initialization failed: {0}")]
    InitFailed(String),
}

/// Errors produced by same-PID `.beam` `apply` / `apply_caught` calls.
#[derive(Clone, Debug, thiserror::Error)]
pub enum CoreApplyError {
    /// Current runtime was built without the `beam` feature (`native-processes` only).
    #[error("BEAM engine is unavailable in native-processes mode")]
    BeamUnavailable,
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Applied `.beam` function raised a BEAM exception (`error` / `exit` / `throw`).
    #[error("caught BEAM exception ({class}:{reason_atom:?})")]
    Caught {
        /// Exception class (`"error"`, `"exit"`, or `"throw"`).
        class: String,
        /// Optional atom name when the exception reason is an atom.
        reason_atom: Option<String>,
        /// Detached exception reason term.
        reason: DetachedTerm,
    },
    /// Argument encoding failed.
    #[error("argument encode error: {0}")]
    Encode(CoreEncodeError),
    /// Return value decoding failed.
    #[error("return decode error: {0}")]
    Decode(CoreDecodeError),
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

impl From<Atom> for CoreDest {
    fn from(a: Atom) -> Self {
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
    pub fn send<M: NifBeamEncode>(&self, msg: &M) -> Result<(), CoreSendError> {
        self.node.send(self.raw_pid, msg)
    }

    /// Sends an OTP `$gen_cast` (`{'$gen_cast', Msg}`) to this process.
    pub fn cast<M: NifBeamEncode>(&self, msg: &M) -> Result<(), CoreSendError> {
        self.node.cast(self.raw_pid, msg)
    }

    /// Performs a synchronous host-thread OTP `$gen_call` against this process.
    pub fn call_blocking<Req, Resp>(
        &self,
        req: &Req,
        timeout: Duration,
    ) -> Result<Resp, CoreCallError>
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

enum CorePoolBackend {
    #[cfg(feature = "beam")]
    Beam(Mutex<Option<MultiSchedulerPool>>),
    Native(Mutex<Option<NativeActorPool>>),
}

pub(crate) struct CoreNodeInner {
    pub(crate) node_atom: Atom,
    pub(crate) node_name_obj: NodeName,
    pub(crate) creation: u32,
    pub(crate) atoms: Arc<AtomTable>,
    pub(crate) nodes: Arc<NodeIdentityTable>,
    pub(crate) dir: Arc<PidSlotDirectory>,
    pub(crate) resources: Arc<SharedColdResourceTable>,
    pub(crate) owners: Arc<CoreResourceOwnerRegistry>,
    pub(crate) thread_pool: Arc<ThreadTierPool>,
    pub(crate) thread_acquire_timeout: Duration,
    pub(crate) stopped: AtomicBool,
    backend: CorePoolBackend,
    thread_joins: Mutex<Vec<JoinHandle<()>>>,
}

impl CoreNodeInner {
    fn resolve_dest(&self, dest: &CoreDest) -> Option<RawWord> {
        match dest {
            CoreDest::RawPid(raw) => self.dir.is_alive(*raw).then_some(*raw),
            CoreDest::Pid(epid) => {
                let raw = erly_pid_to_local_raw_word(epid, self.node_atom.as_str(), self.creation)?;
                self.dir.is_alive(raw).then_some(raw)
            }
            CoreDest::Named(name) => {
                let atom_id = lookup_atom_existing(&self.atoms, name)?;
                self.dir.whereis_name(atom_id)
            }
        }
    }

    pub(crate) fn raw_to_erly_pid(&self, raw: RawWord) -> ErlPid {
        local_raw_word_to_erly_pid(raw, &self.node_atom, self.creation)
            .unwrap_or_else(|_| ErlPid::new(self.node_atom.clone(), 0, 0, self.creation))
    }

    fn atom_name(&self, atom_id: u32) -> Option<String> {
        resolve_erly_atom(&self.atoms, RawWord::atom(atom_id))
            .ok()
            .map(|a| a.as_str().to_owned())
    }

    fn send_detached(&self, target: RawWord, payload: DetachedTerm) -> Result<(), CoreSendError> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(CoreSendError::VmStopped);
        }
        let ok = self.dir.send_signal(
            target,
            dreamvm_core_actor::SignalEnvelope::Message {
                from: RawWord::nil(),
                payload,
            },
        );
        if ok {
            Ok(())
        } else {
            Err(CoreSendError::NoProc)
        }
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
    ImmediateErr(Option<CoreCallError>),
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
    type Output = Result<Resp, CoreCallError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        match &mut this.state {
            CallFutureState::ImmediateErr(err) => {
                let out = err.take().unwrap_or(CoreCallError::NoProc);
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
                            .map_err(CoreCallError::Decode),
                        ),
                        Err(down_reason) => {
                            let reason_atom = down_reason
                                .as_atom()
                                .and_then(|id| this.ctx.inner.atom_name(id));
                            if reason_atom.as_deref() == Some("noproc") {
                                Poll::Ready(Err(CoreCallError::NoProc))
                            } else {
                                Poll::Ready(Err(CoreCallError::TargetDown {
                                    reason_atom,
                                    reason: down_reason,
                                }))
                            }
                        }
                    };
                }
                if sleep_fut.as_mut().poll(cx).is_ready() {
                    // Dropping `InFlight` drops `PendingRequest`, queueing `RetiredRequest`!
                    this.state = CallFutureState::Done;
                    return Poll::Ready(Err(CoreCallError::Timeout));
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
    ) -> Result<(), CoreSendError> {
        let dst = target.into();
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return Err(CoreSendError::NoProc);
        };
        let payload = encode_to_detached(msg, &self.inner.atoms, Some(&self.inner.resources))
            .map_err(CoreSendError::Encode)?;
        self.handle.send(target_raw, payload);
        Ok(())
    }

    /// Awaits the next raw `DetachedTerm` from this actor's mailbox.
    pub async fn recv_raw(&self) -> DetachedTerm {
        self.handle.recv().await
    }

    /// Awaits and decodes the next message from this actor's mailbox.
    pub async fn recv<M>(&self) -> Result<M, CoreDecodeError>
    where
        M: for<'turn> NifBeamDecode<'turn>,
    {
        let det = self.handle.recv().await;
        decode_from_detached(&det, &self.inner.atoms, Some(&self.inner.resources))
    }

    /// Awaits the next message up to `timeout` backed by `LocalTimerWheel`.
    pub async fn recv_timeout<M>(&self, timeout: Duration) -> Result<M, CoreRecvTimeoutError>
    where
        M: for<'turn> NifBeamDecode<'turn>,
    {
        let ms = duration_to_ms_ceil(timeout);
        let mut recv_fut = Box::pin(self.handle.recv());
        let mut sleep_fut = Box::pin(self.handle.sleep_ms(ms));
        let det_opt = core::future::poll_fn(|cx| {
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
        .await;
        let Some(det) = det_opt else {
            return Err(CoreRecvTimeoutError::Timeout);
        };
        decode_from_detached(&det, &self.inner.atoms, Some(&self.inner.resources))
            .map_err(CoreRecvTimeoutError::Decode)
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
                state: CallFutureState::ImmediateErr(Some(CoreCallError::VmStopped)),
                _marker: core::marker::PhantomData,
            };
        }
        let dst = target.into();
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return CoreCallFuture {
                ctx: self,
                state: CallFutureState::ImmediateErr(Some(CoreCallError::NoProc)),
                _marker: core::marker::PhantomData,
            };
        };
        if target_raw == self.handle.self_pid() {
            return CoreCallFuture {
                ctx: self,
                state: CallFutureState::ImmediateErr(Some(CoreCallError::CallingSelf)),
                _marker: core::marker::PhantomData,
            };
        }
        let req_payload =
            match encode_to_detached(req, &self.inner.atoms, Some(&self.inner.resources)) {
                Ok(p) => p,
                Err(e) => {
                    return CoreCallFuture {
                        ctx: self,
                        state: CallFutureState::ImmediateErr(Some(CoreCallError::Encode(e))),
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
    ) -> Result<Resp, CoreApplyError>
    where
        A: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        #[cfg(not(feature = "beam"))]
        {
            let _ = (module, function, args);
            Err(CoreApplyError::BeamUnavailable)
        }
        #[cfg(feature = "beam")]
        {
            let mut det_args = Vec::with_capacity(args.len());
            for a in args {
                det_args.push(
                    encode_to_detached(a, &self.inner.atoms, Some(&self.inner.resources))
                        .map_err(CoreApplyError::Encode)?,
                );
            }
            let det = self.handle.apply_beam(module, function, det_args).await;
            decode_from_detached(&det, &self.inner.atoms, Some(&self.inner.resources))
                .map_err(CoreApplyError::Decode)
        }
    }

    /// Invokes a `.beam` `M:F(Args)` on the **exact same `Pid`**, catching BEAM exceptions!
    pub async fn apply_caught<A, Resp>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
    ) -> Result<Resp, CoreApplyError>
    where
        A: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        #[cfg(not(feature = "beam"))]
        {
            let _ = (module, function, args);
            Err(CoreApplyError::BeamUnavailable)
        }
        #[cfg(feature = "beam")]
        {
            let mut det_args = Vec::with_capacity(args.len());
            for a in args {
                det_args.push(
                    encode_to_detached(a, &self.inner.atoms, Some(&self.inner.resources))
                        .map_err(CoreApplyError::Encode)?,
                );
            }
            match self
                .handle
                .apply_beam_caught(module, function, det_args)
                .await
            {
                Ok(det) => {
                    decode_from_detached(&det, &self.inner.atoms, Some(&self.inner.resources))
                        .map_err(CoreApplyError::Decode)
                }
                Err((class_w, reason_det)) => {
                    let class = class_w
                        .as_atom()
                        .and_then(|id| self.inner.atom_name(id))
                        .unwrap_or_else(|| "error".to_owned());
                    let reason_atom = reason_det.as_atom().and_then(|id| self.inner.atom_name(id));
                    Err(CoreApplyError::Caught {
                        class,
                        reason_atom,
                        reason: reason_det,
                    })
                }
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
    ) -> Result<(), CoreSendError> {
        let dst = target.into();
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return Err(CoreSendError::NoProc);
        };
        let root = encode_nif_on_owner(
            msg,
            &mut self.raw_ctx.local_heap,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(CoreSendError::Encode)?;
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

    /// Establishes a bidirectional link with `target`.
    pub fn link(&self, target: RawWord) {
        self.raw_ctx.link(target);
    }

    /// Establishes a unidirectional process monitor on `target`.
    pub fn monitor(&self, target: RawWord) -> u64 {
        self.raw_ctx.monitor(target)
    }

    /// Synchronous OTP `$gen_call` from this OS-thread actor, preserving any
    /// unrelated messages that arrive while waiting.
    pub fn call<Req, Resp>(
        &mut self,
        target: impl Into<CoreDest>,
        req: &Req,
        timeout: Duration,
    ) -> Result<Resp, CoreCallError>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let dst = target.into();
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return Err(CoreCallError::NoProc);
        };
        if target_raw == self.raw_ctx.self_pid() {
            return Err(CoreCallError::CallingSelf);
        }
        let mon_ref = self.raw_ctx.monitor(target_raw);
        let tag_ref_id = alloc_kernel_ref_id();
        let req_w = encode_nif_on_owner(
            req,
            &mut self.raw_ctx.local_heap,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(CoreCallError::Encode)?;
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
                return Err(CoreCallError::Timeout);
            }
            let Some(msg_det) = self.raw_ctx.recv_timeout(rem) else {
                return Err(CoreCallError::Timeout);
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
                    .map_err(CoreCallError::Decode);
                }
                Some(SyncCallMatch::Down(reason_det)) => {
                    let reason_atom = reason_det.as_atom().and_then(|id| self.inner.atom_name(id));
                    if reason_atom.as_deref() == Some("noproc") {
                        return Err(CoreCallError::NoProc);
                    }
                    return Err(CoreCallError::TargetDown {
                        reason_atom,
                        reason: reason_det,
                    });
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
    ) -> Result<Resp, CoreApplyError>
    where
        A: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        #[cfg(not(feature = "beam"))]
        {
            let _ = (module, function, args, timeout);
            Err(CoreApplyError::BeamUnavailable)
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
    pub fn pdict_put<V, Prev>(&mut self, key: &str, val: &V) -> Result<Option<Prev>, CoreCallError>
    where
        V: NifBeamEncode,
        Prev: for<'turn> NifBeamDecode<'turn>,
    {
        let det = encode_to_detached(val, &self.inner.atoms, Some(&self.inner.resources))
            .map_err(CoreCallError::Encode)?;
        let prev = self.pdict.insert(key.to_owned(), det);
        match prev {
            Some(old) => decode_from_detached(&old, &self.inner.atoms, Some(&self.inner.resources))
                .map(Some)
                .map_err(CoreCallError::Decode),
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
    ) -> Result<(), CoreSendError> {
        let dst = target.into();
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return Err(CoreSendError::NoProc);
        };
        let w = encode_nif_on_owner(
            msg,
            &mut self.raw_ctx.heap,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(CoreSendError::Encode)?;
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

    /// Establishes a link with `target`.
    pub fn link(&self, target: RawWord) {
        self.raw_ctx.link(target);
    }

    /// Establishes a monitor on `target`.
    pub fn monitor(&self, target: RawWord) -> u64 {
        self.raw_ctx.monitor(target)
    }

    /// Synchronous OTP `$gen_call` using this borrowed process's real `Pid` & mailbox!
    pub fn call<Req, Resp>(
        &mut self,
        target: impl Into<CoreDest>,
        req: &Req,
        timeout: Duration,
    ) -> Result<Resp, CoreCallError>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let dst = target.into();
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return Err(CoreCallError::NoProc);
        };
        if target_raw == self.raw_ctx.self_pid() {
            return Err(CoreCallError::CallingSelf);
        }
        let mon_ref = self.raw_ctx.monitor(target_raw);
        let tag_ref_id = alloc_kernel_ref_id();
        let req_w = encode_nif_on_owner(
            req,
            &mut self.raw_ctx.heap,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(CoreCallError::Encode)?;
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
                return Err(CoreCallError::Timeout);
            }
            let Some(msg_det) = self.raw_ctx.recv_timeout(rem) else {
                return Err(CoreCallError::Timeout);
            };
            match match_sync_call_msg(&mut self.raw_ctx.heap, &msg_det, tag_ref_id, mon_ref) {
                Some(SyncCallMatch::Reply(reply_det)) => {
                    return decode_from_detached(
                        &reply_det,
                        &self.inner.atoms,
                        Some(&self.inner.resources),
                    )
                    .map_err(CoreCallError::Decode);
                }
                Some(SyncCallMatch::Down(reason_det)) => {
                    let reason_atom = reason_det.as_atom().and_then(|id| self.inner.atom_name(id));
                    if reason_atom.as_deref() == Some("noproc") {
                        return Err(CoreCallError::NoProc);
                    }
                    return Err(CoreCallError::TargetDown {
                        reason_atom,
                        reason: reason_det,
                    });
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
            .field("creation", &self.inner.creation)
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
    ) -> Result<(), CoreSendError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CoreSendError::VmStopped);
        }
        let dst = target.into();
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return Err(CoreSendError::NoProc);
        };
        let payload = encode_to_detached(msg, &self.inner.atoms, Some(&self.inner.resources))
            .map_err(CoreSendError::Encode)?;
        self.inner.send_detached(target_raw, payload)
    }

    /// Sends an OTP `$gen_cast` (`{'$gen_cast', Msg}`) to `target`.
    pub fn cast<M: NifBeamEncode>(
        &self,
        target: impl Into<CoreDest>,
        msg: &M,
    ) -> Result<(), CoreSendError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CoreSendError::VmStopped);
        }
        let dst = target.into();
        let Some(target_raw) = self.inner.resolve_dest(&dst) else {
            return Err(CoreSendError::NoProc);
        };
        let mut temp = RegionOwner::with_capacity(16, 8);
        let msg_w = encode_nif_on_owner(
            msg,
            &mut temp,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(CoreSendError::Encode)?;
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
    ) -> Result<(), CoreSendError> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CoreSendError::VmStopped);
        }
        let mut temp = RegionOwner::with_capacity(16, 8);
        let reply_w = encode_nif_on_owner(
            reply,
            &mut temp,
            &self.inner.atoms,
            Some(&self.inner.resources),
        )
        .map_err(CoreSendError::Encode)?;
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
        let atom_id = self.inner.atoms.intern(reason_atom);
        let reason = DetachedTerm::immediate(RawWord::atom(atom_id));
        let direct_kill = atom_id == self.inner.dir.atom_kill;
        self.inner.dir.send_signal(
            raw_pid,
            dreamvm_core_actor::SignalEnvelope::Exit {
                from: RawWord::nil(),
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

        let raw_pid = match spec.kind {
            CoreProcessSpecKind::Async(factory) => {
                let inner_c = Arc::clone(&self.inner);
                match &self.inner.backend {
                    #[cfg(feature = "beam")]
                    CorePoolBackend::Beam(mtx) => {
                        let guard = mtx
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(pool) = guard.as_ref() else {
                            return Err(CoreSpawnError::VmStopped);
                        };
                        pool.spawn_async_future(move |handle| {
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
                            async move {
                                let _keep = drop_guard;
                                factory(ctx).await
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
                        pool.spawn_async_future(move |handle| {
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
                            async move {
                                let _keep = drop_guard;
                                factory(ctx).await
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
                        let spawned =
                            pool.spawn_thread(&self.inner.thread_pool, timeout, move |tctx| {
                                let cpid = CorePid::from_raw(tctx.self_pid())
                                    .unwrap_or_else(|| CorePid::new(0, 1));
                                let owner = inner_c.owners.owner_for(cpid);
                                let _drop_guard = OwnerDownOnDrop {
                                    owners: Arc::clone(&inner_c.owners),
                                    pid: cpid,
                                };
                                let panic_atom = inner_c.atoms.intern("rust_panic");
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
                            });
                        let Some((pid, join, _)) = spawned else {
                            return Err(CoreSpawnError::ThreadPoolExhausted);
                        };
                        self.inner
                            .thread_joins
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(join);
                        pid
                    }
                    CorePoolBackend::Native(mtx) => {
                        let guard = mtx
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(pool) = guard.as_ref() else {
                            return Err(CoreSpawnError::VmStopped);
                        };
                        let spawned = pool.spawn_thread(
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
                        let Some((pid, join, _)) = spawned else {
                            return Err(CoreSpawnError::ThreadPoolExhausted);
                        };
                        self.inner
                            .thread_joins
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(join);
                        pid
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
                        pool.spawn_fiber(BoxedCoro(coro))
                    }
                    CorePoolBackend::Native(mtx) => {
                        let guard = mtx
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(pool) = guard.as_ref() else {
                            return Err(CoreSpawnError::VmStopped);
                        };
                        pool.spawn_fiber(BoxedCoro(coro))
                    }
                }
            }
        };

        if let Some(name) = spec.registered_name {
            let name_atom = self.inner.atoms.intern(&name);
            if !self.inner.dir.register_name(name_atom, raw_pid) {
                let _ = self.exit_raw(raw_pid, "kill");
                return Err(CoreSpawnError::NameRegistrationFailed(name));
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

        let (sched_id, raw_pid, slot_idx) = self.inner.dir.reserve_pid_round_robin();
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
            ) -> Option<(String, String, Vec<RawWord>, bool)> {
                self.inner
                    .resume_after_apply(self_pid, outcome, heap, outbound, alias_outbound)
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
                let (sched_id, pid, slot_idx) = pool.dir.reserve_pid_round_robin();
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
                let (sched_id, pid, slot_idx) = pool.dir.reserve_pid_round_robin();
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
    ) -> Result<Resp, CoreCallError>
    where
        Req: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        let dst = target.into();
        self.with_process(|ctx| ctx.call(dst, req, timeout))
            .map_err(|_| CoreCallError::VmStopped)?
    }

    /// Evaluates a loaded `.beam` `M:F(Args)` on an isolated runner actor (`feature = "beam"`).
    #[cfg(feature = "beam")]
    pub fn eval_beam_blocking<A, Resp>(
        &self,
        module: &str,
        function: &str,
        args: &[A],
        timeout: Duration,
    ) -> Result<Resp, CoreApplyError>
    where
        A: NifBeamEncode,
        Resp: for<'turn> NifBeamDecode<'turn>,
    {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(CoreApplyError::VmStopped);
        }
        let mut det_args = Vec::with_capacity(args.len());
        for a in args {
            det_args.push(
                encode_to_detached(a, &self.inner.atoms, Some(&self.inner.resources))
                    .map_err(CoreApplyError::Encode)?,
            );
        }
        let runner_pid = match &self.inner.backend {
            CorePoolBackend::Beam(mtx) => {
                let guard = mtx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(pool) = guard.as_ref() else {
                    return Err(CoreApplyError::VmStopped);
                };
                pool.spawn_beam_mfa(module, function, &det_args)
            }
            CorePoolBackend::Native(_) => return Err(CoreApplyError::BeamUnavailable),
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
                    return decode_from_detached(
                        &ret_det,
                        &self.inner.atoms,
                        Some(&self.inner.resources),
                    )
                    .map_err(CoreApplyError::Decode);
                }
                let reason_det = done
                    .uncaught_exception
                    .map(|(_, det)| det)
                    .unwrap_or(done.exit_reason);
                let reason_atom = reason_det.as_atom().and_then(|id| self.inner.atom_name(id));
                return Err(CoreApplyError::Caught {
                    class: "error".to_owned(),
                    reason_atom,
                    reason: reason_det,
                });
            }
            if Instant::now() >= deadline {
                let _ = self.exit_raw(runner_pid, "kill");
                return Err(CoreApplyError::Caught {
                    class: "exit".to_owned(),
                    reason_atom: Some("timeout".to_owned()),
                    reason: DetachedTerm::immediate(RawWord::atom(
                        self.inner.atoms.intern("timeout"),
                    )),
                });
            }
            std::thread::sleep(Duration::from_micros(250));
        }
    }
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
    #[cfg(feature = "beam")]
    beam_modules: Vec<Vec<u8>>,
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
            #[cfg(feature = "beam")]
            beam_modules: Vec::new(),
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

    /// Pre-loads a `.beam` module's raw bytes into `CodeServer` at VM boot (`feature = "beam"`).
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn with_beam_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.beam_modules.push(bytes.into());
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

/// Persistent owner of a Next-Gen DREAM virtual machine (`MultiSchedulerPool`
/// when `beam` is enabled, or pure-Rust `NativeActorPool` in `native-processes` mode).
pub struct CoreVm {
    node: CoreNode,
    drain_timeout: Duration,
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

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        let resources = Arc::new(SharedColdResourceTable::new());
        let owners = Arc::new(CoreResourceOwnerRegistry::new());
        let thread_pool = ThreadTierPool::new(config.max_threads);

        #[cfg(feature = "beam")]
        let (dir, backend) = {
            let mut cs = CodeServer::new();
            for beam_bytes in &config.beam_modules {
                let code_mod =
                    load_beam_module(beam_bytes, &atoms).map_err(CoreBootError::BeamLoad)?;
                let _ = cs.register_module(code_mod);
            }
            let pool = MultiSchedulerPool::new(
                config.num_schedulers,
                Arc::new(cs),
                Arc::clone(&atoms),
                config.reduction_budget,
            );
            pool.dir
                .set_local_node_atom(atoms.intern(node_atom.as_str()));
            let dir = Arc::clone(&pool.dir);
            (dir, CorePoolBackend::Beam(Mutex::new(Some(pool))))
        };

        #[cfg(not(feature = "beam"))]
        let (dir, backend) = {
            let _ = config.reduction_budget;
            let pool = NativeActorPool::new(
                config.num_schedulers,
                Arc::clone(&atoms),
                Arc::clone(&owners),
                node_atom.as_str(),
            );
            let dir = Arc::clone(&pool.dir);
            (dir, CorePoolBackend::Native(Mutex::new(Some(pool))))
        };

        let inner = Arc::new(CoreNodeInner {
            node_atom,
            node_name_obj,
            creation: config.creation,
            atoms,
            nodes,
            dir,
            resources,
            owners,
            thread_pool,
            thread_acquire_timeout: config.thread_acquire_timeout,
            stopped: AtomicBool::new(false),
            backend,
            thread_joins: Mutex::new(Vec::new()),
        });

        Ok(Self {
            node: CoreNode { inner },
            drain_timeout: config.drain_timeout,
        })
    }

    /// Boots a pure-Rust [`NativeActorPool`]-backed [`CoreVm`] (usable even when
    /// `feature = "beam"` is unified across a workspace).
    pub fn start_native(config: CoreVmConfig) -> Result<Self, CoreBootError> {
        let node_atom = Atom::from_utf8(config.node_name.as_bytes())
            .map_err(|_| CoreBootError::InvalidNodeName(config.node_name.clone()))?;
        let node_name_obj = NodeName::from_atom(node_atom.clone())
            .unwrap_or_else(|_| NodeName::from_atom(Atom::known("nonode@nohost")).expect("valid"));

        let atoms = Arc::new(AtomTable::with_bootstrap());
        let nodes = Arc::new(NodeIdentityTable::new());
        let resources = Arc::new(SharedColdResourceTable::new());
        let owners = Arc::new(CoreResourceOwnerRegistry::new());
        let thread_pool = ThreadTierPool::new(config.max_threads);
        let pool = NativeActorPool::new(
            config.num_schedulers,
            Arc::clone(&atoms),
            Arc::clone(&owners),
            node_atom.as_str(),
        );
        let dir = Arc::clone(&pool.dir);
        let inner = Arc::new(CoreNodeInner {
            node_atom,
            node_name_obj,
            creation: config.creation,
            atoms,
            nodes,
            dir,
            resources,
            owners,
            thread_pool,
            thread_acquire_timeout: config.thread_acquire_timeout,
            stopped: AtomicBool::new(false),
            backend: CorePoolBackend::Native(Mutex::new(Some(pool))),
            thread_joins: Mutex::new(Vec::new()),
        });
        Ok(Self {
            node: CoreNode { inner },
            drain_timeout: config.drain_timeout,
        })
    }

    /// Borrows the cloneable [`CoreNode`] handle for this VM.
    #[inline(always)]
    #[must_use]
    pub const fn node(&self) -> &CoreNode {
        &self.node
    }

    /// Performs a bounded graceful drain and joins all scheduler and `ThreadHome` threads.
    pub fn stop(mut self) -> CoreShutdownOutcome {
        self.shutdown_inner(true)
    }

    fn shutdown_inner(&mut self, wait_idle: bool) -> CoreShutdownOutcome {
        if self.node.inner.stopped.swap(true, Ordering::AcqRel) {
            return CoreShutdownOutcome::Drained;
        }
        let drained = match &self.node.inner.backend {
            #[cfg(feature = "beam")]
            CorePoolBackend::Beam(mtx) => {
                let mut pool_opt = mtx
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(ref mut pool) = pool_opt {
                    let idle = if wait_idle {
                        pool.wait_until_idle(self.drain_timeout)
                    } else {
                        false
                    };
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
                    let idle = if wait_idle {
                        pool.wait_until_idle(self.drain_timeout)
                    } else {
                        false
                    };
                    pool.shutdown_and_join();
                    idle
                } else {
                    true
                }
            }
        };
        self.node.inner.owners.stop_vm();
        let joins: Vec<JoinHandle<()>> = core::mem::take(
            &mut *self
                .node
                .inner
                .thread_joins
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for j in joins {
            let _ = j.join();
        }
        let _ = self.node.inner.resources.drain_finalizers();
        if drained {
            CoreShutdownOutcome::Drained
        } else {
            CoreShutdownOutcome::TimedOut
        }
    }
}

impl Drop for CoreVm {
    fn drop(&mut self) {
        let _ = self.shutdown_inner(false);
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
