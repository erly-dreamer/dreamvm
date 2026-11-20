//! ETF-level `raw::GenServer` and `raw::Hibernate` callbacks over `ServiceHomeObj`.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_core_actor::{
    ALIAS_REF_FLAG, BoundaryOutcome, DetachedTerm, ServiceHomeObj, ServiceTurnStep,
    alloc_kernel_ref_id, alloc_local_ref_on_owner,
};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_heap::etf_wire::{
    EtfDecodeOpts, EtfEncodeOpts, VmIdentity, decode_etf_v131_to_heap, encode_etf_v131,
};
use dreamvm_core_heap::region::{RegionOwner, ensure_proc_vec_space};
use dreamvm_core_word::{
    ATOM_NORMAL, HDR_LOCAL_REF, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, SPACE_YOUNG, TAG_BOXED,
    TAG_TUPLE, erly_bridge::erly_pid_to_local_raw_word,
};
use dreamvm_nif::ExceptionClass;
use dreamvm_nif::imports::{
    BeamImportRegistration, ImportArgumentEncoder, ImportError, ImportReply,
    PrepareProcessImportHost, ProcessImport, encode_arg_with_vm_tables,
};
use dreamvm_resources::core_resource::{CorePid, CoreResourceOwner};
pub use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Pid as ErlPid, Ref as ErlRef};

use crate::sdk::{HibernateAfter, Node};

/// Timeout directive returned by raw `GenServer` callbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timeout {
    /// Wait indefinitely for the next mailbox message.
    Infinity,
    /// Deliver a `timeout` info message after `Duration` of inactivity.
    After(Duration),
}

/// System message variants inspected by raw `GenServer` callbacks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SystemMessage {
    /// `:sys.get_state`
    GetState,
    /// `:sys.get_status`
    GetStatus,
    /// `:sys.suspend`
    Suspend,
    /// `:sys.resume`
    Resume,
}

/// Reply returned to an OTP `:sys` system message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SysReply {
    /// Reply `:ok`.
    Ok,
    /// Reply an explicit ETF term.
    Term(EtfTerm),
}

/// Term conversion failure at the ETF `raw` service boundary.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("ETF conversion error: {0}")]
pub struct TermConversionError(pub String);

/// Failure replying through a consumed [`ReplyTo`] handle.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReplyError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Target caller process is no longer alive.
    #[error("caller process is gone")]
    NoProcess,
    /// Reply ETF term could not be encoded onto the VM heap.
    #[error("{0}")]
    Conversion(#[from] TermConversionError),
}

/// Failure performing a process effect from a raw callback [`Context`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EffectError {
    /// Target VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// Target process is not alive or belongs to an unsupported remote node.
    #[error("target process is unavailable")]
    NoProcess,
}

/// Consuming caller reply capability inside [`Call`].
pub struct ReplyTo {
    pub(crate) client_raw: RawWord,
    pub(crate) client_pid: ErlPid,
    pub(crate) tag_ref_id: Option<u64>,
    pub(crate) raw_tag_etf: EtfTerm,
    pub(crate) node: Node,
}

impl std::fmt::Debug for ReplyTo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplyTo")
            .field("client_pid", &self.client_pid)
            .finish_non_exhaustive()
    }
}

impl ReplyTo {
    /// Send `reply` directly to the waiting `$gen_call` caller.
    ///
    /// # Errors
    ///
    /// Returns [`ReplyError`] if the VM stopped or encoding fails.
    pub fn reply(self, reply: EtfTerm) -> Result<(), ReplyError> {
        let inner = &self.node.core.inner;
        if inner.stopped.load(std::sync::atomic::Ordering::Acquire) {
            return Err(ReplyError::VmStopped);
        }
        let mut temp = RegionOwner::with_capacity(64, 16);
        let reply_w = etf_to_raw_word(&mut temp, &inner.atoms, &inner.node_atom, inner.creation, &reply)
            .map_err(ReplyError::Conversion)?;
        let tag_w = if let Some(ref_id) = self.tag_ref_id {
            alloc_local_ref_on_owner(&mut temp, ref_id)
        } else {
            etf_to_raw_word(
                &mut temp,
                &inner.atoms,
                &inner.node_atom,
                inner.creation,
                &self.raw_tag_etf,
            )
            .map_err(ReplyError::Conversion)?
        };
        ensure_proc_vec_space(&mut temp.young, temp.young_top, 3);
        let idx = temp.young_top;
        temp.young[idx] = RawWord::tuple_header(2);
        temp.young[idx + 1] = tag_w;
        temp.young[idx + 2] = reply_w;
        temp.young_top = idx + 3;
        let tup = RawWord::direct(TAG_TUPLE, SPACE_YOUNG, idx);
        let det = DetachedTerm::from_owner(&mut temp, tup);
        if let Some(ref_id) = self.tag_ref_id
            && (ref_id & ALIAS_REF_FLAG) != 0
        {
            let _ = inner.dir.send_alias_reply(RawWord::nil(), ref_id, det);
            Ok(())
        } else {
            let target = if self.client_raw.as_pid().is_some() {
                Some(self.client_raw)
            } else {
                erly_pid_to_local_raw_word(
                    &self.client_pid,
                    inner.node_atom.as_str(),
                    inner.creation,
                )
            };
            let Some(t) = target else {
                return Err(ReplyError::NoProcess);
            };
            self.node
                .core
                .send_raw_detached(t, det)
                .map_err(|_| ReplyError::NoProcess)
        }
    }
}

/// Decoded `$gen_call` envelope delivered to [`GenServer::handle_call`].
#[derive(Debug)]
pub struct Call {
    /// Decoded request term.
    pub request: EtfTerm,
    /// Caller reply handle.
    pub from: ReplyTo,
}

impl Call {
    /// Reply `reply` synchronously and continue with `state`.
    #[must_use]
    pub fn reply<S>(self, reply: EtfTerm, state: S) -> CallReply<S> {
        CallReply::Reply {
            from: self.from,
            reply,
            state,
            timeout: Timeout::Infinity,
        }
    }

    /// Reply `reply` synchronously and stop with `reason`.
    #[must_use]
    pub fn stop_with_reply<S>(self, reason: EtfTerm, reply: EtfTerm, state: S) -> CallReply<S> {
        CallReply::StopWithReply {
            from: self.from,
            reason,
            reply,
            state,
        }
    }
}

/// Prepared same-PID `.beam` import continuation for [`CallReply::import`].
pub struct CallApply<S> {
    pub(crate) state: S,
    pub(crate) registration: &'static BeamImportRegistration,
    pub(crate) args: Vec<DetachedTermSlab>,
    pub(crate) resume:
        Box<dyn FnOnce(S, Result<ImportReply, ImportError>, &mut Context<'_>) -> CallReply<S> + Send>,
}

/// Prepared same-PID `.beam` import continuation for [`Action::import`].
pub struct ActionApply<S> {
    pub(crate) state: S,
    pub(crate) registration: &'static BeamImportRegistration,
    pub(crate) args: Vec<DetachedTermSlab>,
    pub(crate) resume:
        Box<dyn FnOnce(S, Result<ImportReply, ImportError>, &mut Context<'_>) -> Action<S> + Send>,
}

/// Return action from [`GenServer::handle_call`].
pub enum CallReply<S> {
    /// Send `reply` to `from` and keep running with `state`.
    Reply {
        /// Caller handle.
        from: ReplyTo,
        /// Reply term.
        reply: EtfTerm,
        /// Updated state.
        state: S,
        /// Optional inactivity timeout.
        timeout: Timeout,
    },
    /// Defer replying and keep running with `state`.
    NoReply {
        /// Updated state.
        state: S,
        /// Optional inactivity timeout.
        timeout: Timeout,
    },
    /// Send `reply` to `from` and stop with `reason`.
    StopWithReply {
        /// Caller handle.
        from: ReplyTo,
        /// Stop reason term.
        reason: EtfTerm,
        /// Reply term.
        reply: EtfTerm,
        /// Final state passed to `terminate`.
        state: S,
    },
    /// Stop without replying.
    Stop {
        /// Stop reason term.
        reason: EtfTerm,
        /// Final state passed to `terminate`.
        state: S,
    },
    /// Execute a prepared same-PID `.beam` import and resume in `CallApply`.
    Import(CallApply<S>),
}

impl<S: Send + 'static> CallReply<S> {
    /// Suspend on a prepared same-PID [`ProcessImport<T>`] and resume with `f` when it completes.
    pub fn import<T, F>(state: S, import: ProcessImport<T>, f: F) -> Self
    where
        T: Send + 'static,
        F: FnOnce(S, Result<T, ImportError>, &mut Context<'_>) -> Self + Send + 'static,
    {
        let (registration, args, decode_fn) = import.into_parts();
        Self::Import(CallApply {
            state,
            registration,
            args,
            resume: Box::new(move |st, raw_res, ctx| {
                let typed_res = raw_res.and_then(decode_fn);
                f(st, typed_res, ctx)
            }),
        })
    }
}

/// Return action from [`GenServer::handle_cast`] and [`GenServer::handle_info`].
pub enum Action<S> {
    /// Keep running with `state`.
    Continue {
        /// Updated state.
        state: S,
    },
    /// Keep running with `state` and arm an inactivity `timeout`.
    ContinueTimeout {
        /// Updated state.
        state: S,
        /// Inactivity timeout.
        timeout: Duration,
    },
    /// Stop with `reason`.
    Stop {
        /// Stop reason term.
        reason: EtfTerm,
        /// Final state passed to `terminate`.
        state: S,
    },
    /// Execute a prepared same-PID `.beam` import and resume in `ActionApply`.
    Import(ActionApply<S>),
}

impl<S: Send + 'static> Action<S> {
    /// Suspend on a prepared same-PID [`ProcessImport<T>`] and resume with `f` when it completes.
    pub fn import<T, F>(state: S, import: ProcessImport<T>, f: F) -> Self
    where
        T: Send + 'static,
        F: FnOnce(S, Result<T, ImportError>, &mut Context<'_>) -> Self + Send + 'static,
    {
        let (registration, args, decode_fn) = import.into_parts();
        Self::Import(ActionApply {
            state,
            registration,
            args,
            resume: Box::new(move |st, raw_res, ctx| {
                let typed_res = raw_res.and_then(decode_fn);
                f(st, typed_res, ctx)
            }),
        })
    }
}

/// Execution context passed to [`GenServer`] callbacks.
pub struct Context<'a> {
    pub(crate) self_pid: ErlPid,
    pub(crate) raw_pid: RawWord,
    pub(crate) owner: &'a CoreResourceOwner,
    pub(crate) node: &'a Node,
    pub(crate) monitors: &'a mut HashMap<u64, RawWord>,
}

impl Context<'_> {
    /// Canonical `ErlPid` of this service.
    #[must_use]
    pub fn self_pid(&self) -> ErlPid {
        self.self_pid.clone()
    }

    /// Process-bound `CoreResourceOwner` capability.
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        self.owner
    }

    /// Cloneable [`Node`] handle.
    #[must_use]
    pub const fn node(&self) -> &Node {
        self.node
    }

    /// Monitor a local process, returning the canonical [`ErlRef`] delivered in `DOWN` tuples.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError`] if the VM stopped or `target` belongs to a foreign node.
    pub fn monitor(&mut self, target: ErlPid) -> Result<ErlRef, EffectError> {
        let n = &self.node.core.inner;
        if n.stopped.load(std::sync::atomic::Ordering::Acquire) {
            return Err(EffectError::VmStopped);
        }
        let Some(target_raw) =
            erly_pid_to_local_raw_word(&target, n.node_atom.as_str(), n.creation)
        else {
            return Err(EffectError::NoProcess);
        };
        let mon_ref = alloc_kernel_ref_id();
        let low = mon_ref as u32;
        let mid = (mon_ref >> 32) as u32;
        let erly_ref =
            ErlRef::new(n.node_atom.clone(), n.creation, &[low, mid, 0]).expect("3-word ErlRef");
        self.monitors.insert(mon_ref, target_raw);
        if !n.dir.send_signal(
            target_raw,
            dreamvm_core_actor::SignalEnvelope::Monitor {
                observer: self.raw_pid,
                monitor_ref: mon_ref,
                named_target_atom: 0,
            },
        ) {
            let noproc = DetachedTerm::immediate(RawWord::atom(n.dir.atom_noproc));
            let _ = n.dir.send_signal(
                self.raw_pid,
                dreamvm_core_actor::SignalEnvelope::Down {
                    monitor_ref: mon_ref,
                    dead_pid: target_raw,
                    named_target_atom: 0,
                    reason: noproc,
                },
            );
        }
        Ok(erly_ref)
    }

    /// Demonitor a previously created monitor reference.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError::VmStopped`] if the VM has stopped.
    pub fn demonitor(&mut self, monitor: &ErlRef) -> Result<(), EffectError> {
        let n = &self.node.core.inner;
        if n.stopped.load(std::sync::atomic::Ordering::Acquire) {
            return Err(EffectError::VmStopped);
        }
        let ids = monitor.ids();
        let low = u64::from(ids.first().copied().unwrap_or(0));
        let mid = u64::from(ids.get(1).copied().unwrap_or(0));
        let mon_ref = low | (mid << 32);
        if let Some(target_raw) = self.monitors.remove(&mon_ref) {
            let _ = n.dir.send_signal(
                target_raw,
                dreamvm_core_actor::SignalEnvelope::Demonitor {
                    observer: self.raw_pid,
                    monitor_ref: mon_ref,
                },
            );
        }
        Ok(())
    }
}

impl ImportArgumentEncoder for Context<'_> {
    fn encode_import_arg<T: dreamvm_nif::core_codec::BeamEncode>(
        &self,
        value: &T,
    ) -> Result<DetachedTermSlab, ImportError> {
        let n = &self.node.core.inner;
        encode_arg_with_vm_tables(
            value,
            Arc::clone(&n.atoms),
            Some(Arc::clone(&n.resources)),
            Some(&n.nodes),
            &n.node_atom,
            n.creation,
        )
    }
}

impl PrepareProcessImportHost for Context<'_> {
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        #[cfg(feature = "beam")]
        {
            if self.node.core.inner.code_server.is_some() {
                return Ok(());
            }
        }
        Err(ImportError::Unavailable)
    }
}

/// ETF-level OTP `gen_server` trait (`ServiceSpec::gen_server`).
pub trait GenServer: Send + Sync + 'static {
    /// Owned server state.
    type State: Send + 'static;

    /// Initialize state from `args`.
    ///
    /// # Errors
    ///
    /// Returning `Err(reason)` aborts service startup with `reason`.
    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm>;

    /// Handle a synchronous `$gen_call`.
    fn handle_call(state: Self::State, call: Call, context: &mut Context<'_>) -> CallReply<Self::State>;

    /// Handle an asynchronous `$gen_cast`.
    fn handle_cast(
        state: Self::State,
        message: EtfTerm,
        context: &mut Context<'_>,
    ) -> Action<Self::State>;

    /// Handle a plain mailbox message.
    fn handle_info(
        state: Self::State,
        message: EtfTerm,
        context: &mut Context<'_>,
    ) -> Action<Self::State>;

    /// Optional teardown callback invoked when stopping cleanly.
    fn terminate(_reason: EtfTerm, _state: Self::State) {}
}

/// Idle state compaction hook for [`crate::ServiceSpec::hibernating_gen_server`].
pub trait Hibernate: GenServer {
    /// Compacted dormant state representation.
    type Dormant: Send + 'static;

    /// Compact active `state` when entering hibernation.
    fn hibernate(state: Self::State) -> Self::Dormant;

    /// Restore active `Self::State` before dispatching the next message.
    ///
    /// # Errors
    ///
    /// Returning `Err(reason)` stops the service with `reason`.
    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm>;
}

pub(crate) trait RawHibernateOps<S>: Send + 'static {
    type Dormant: Send + 'static;
    fn can_hibernate() -> bool;
    fn hibernate(state: S) -> Self::Dormant;
    fn resume(dormant: Self::Dormant) -> Result<S, EtfTerm>;
}

pub(crate) struct NoRawHibernate;
impl<S: Send + 'static> RawHibernateOps<S> for NoRawHibernate {
    type Dormant = ();
    fn can_hibernate() -> bool {
        false
    }
    fn hibernate(_state: S) -> Self::Dormant {}
    fn resume((): Self::Dormant) -> Result<S, EtfTerm> {
        unreachable!("NoRawHibernate never hibernates")
    }
}

pub(crate) struct WithRawHibernate<G>(PhantomData<G>);
impl<G: Hibernate> RawHibernateOps<G::State> for WithRawHibernate<G> {
    type Dormant = G::Dormant;
    fn can_hibernate() -> bool {
        true
    }
    fn hibernate(state: G::State) -> Self::Dormant {
        G::hibernate(state)
    }
    fn resume(dormant: Self::Dormant) -> Result<G::State, EtfTerm> {
        G::resume(dormant)
    }
}

enum RawStateSlot<S, D> {
    Active(S),
    Dormant(D),
    Empty,
}

enum PendingRawImport<S> {
    Call {
        state: S,
        registration: &'static BeamImportRegistration,
        resume: Box<
            dyn FnOnce(S, Result<ImportReply, ImportError>, &mut Context<'_>) -> CallReply<S> + Send,
        >,
    },
    Action {
        state: S,
        registration: &'static BeamImportRegistration,
        resume: Box<
            dyn FnOnce(S, Result<ImportReply, ImportError>, &mut Context<'_>) -> Action<S> + Send,
        >,
    },
}

pub(crate) const HIBERNATE_TICK_ATOM: &str = "$dreamvm_hibernate_check";

pub(crate) struct RawGenServerHome<G: GenServer, H: RawHibernateOps<G::State>> {
    pub(crate) owner: CoreResourceOwner,
    pub(crate) _owner_down: super::sdk::SharedOwnerDownGuard,
    slot: RawStateSlot<G::State, H::Dormant>,
    pub(crate) self_pid: ErlPid,
    pub(crate) raw_pid: RawWord,
    pub(crate) node: Node,
    pub(crate) hibernate_policy: HibernateAfter,
    last_activity: Instant,
    monitors: HashMap<u64, RawWord>,
    pending_import: Option<PendingRawImport<G::State>>,
    _marker: PhantomData<(G, H)>,
}

impl<G: GenServer, H: RawHibernateOps<G::State>> RawGenServerHome<G, H> {
    pub(crate) fn new(
        owner: CoreResourceOwner,
        owner_down: super::sdk::SharedOwnerDownGuard,
        initial: G::State,
        self_pid: ErlPid,
        raw_pid: RawWord,
        node: Node,
        hibernate_policy: HibernateAfter,
    ) -> Self {
        let home = Self {
            owner,
            _owner_down: owner_down,
            slot: RawStateSlot::Active(initial),
            self_pid,
            raw_pid,
            node,
            hibernate_policy,
            last_activity: Instant::now(),
            monitors: HashMap::new(),
            pending_import: None,
            _marker: PhantomData,
        };
        home.schedule_hibernate_tick();
        home
    }

    fn schedule_hibernate_tick(&self) {
        if H::can_hibernate()
            && let HibernateAfter::After(dur) = self.hibernate_policy
        {
            let n = &self.node.core.inner;
            if let Ok(slab) = dreamvm_nif::core_codec::encode_to_detached_slab(
                &Atom::from_utf8(HIBERNATE_TICK_ATOM.as_bytes()).expect("valid atom"),
                Arc::clone(&n.atoms),
                None,
            ) {
                let _ = n.timers.arm_for_host(
                    dreamvm_fiber::FiberDest::RawPid(self.raw_pid),
                    dur,
                    slab,
                    false,
                );
            }
        }
    }

    fn take_active_state(&mut self) -> Result<Option<G::State>, EtfTerm> {
        match core::mem::replace(&mut self.slot, RawStateSlot::Empty) {
            RawStateSlot::Active(s) => Ok(Some(s)),
            RawStateSlot::Dormant(d) => H::resume(d).map(Some),
            RawStateSlot::Empty => Ok(None),
        }
    }

    fn apply_call_reply(
        &mut self,
        reply: CallReply<G::State>,
        heap: &mut RegionOwner,
    ) -> ServiceTurnStep {
        match reply {
            CallReply::Reply {
                from,
                reply,
                state,
                ..
            } => {
                let _ = from.reply(reply);
                self.slot = RawStateSlot::Active(state);
                self.last_activity = Instant::now();
                self.schedule_hibernate_tick();
                ServiceTurnStep::YieldMore
            }
            CallReply::NoReply { state, .. } => {
                self.slot = RawStateSlot::Active(state);
                self.last_activity = Instant::now();
                self.schedule_hibernate_tick();
                ServiceTurnStep::YieldMore
            }
            CallReply::StopWithReply {
                from,
                reason,
                reply,
                state,
            } => {
                let _ = from.reply(reply);
                let _ = catch_unwind(AssertUnwindSafe(|| G::terminate(reason.clone(), state)));
                ServiceTurnStep::Stop {
                    reason_atom: etf_reason_atom(&self.node.core.inner.atoms, &reason),
                }
            }
            CallReply::Stop { reason, state } => {
                let _ = catch_unwind(AssertUnwindSafe(|| G::terminate(reason.clone(), state)));
                ServiceTurnStep::Stop {
                    reason_atom: etf_reason_atom(&self.node.core.inner.atoms, &reason),
                }
            }
            CallReply::Import(imp) => {
                let mut raw_args = Vec::with_capacity(imp.args.len());
                for slab in &imp.args {
                    if let Some(w) = super::sdk::copy_slab_onto_owner(heap, slab) {
                        raw_args.push(w);
                    }
                }
                let mod_name = imp.registration.module.to_owned();
                let fun_name = imp.registration.function.to_owned();
                self.pending_import = Some(PendingRawImport::Call {
                    state: imp.state,
                    registration: imp.registration,
                    resume: imp.resume,
                });
                ServiceTurnStep::ApplyBeam {
                    mod_name,
                    fun_name,
                    args: raw_args,
                    catch_exceptions: true,
                }
            }
        }
    }

    fn apply_action(&mut self, act: Action<G::State>, heap: &mut RegionOwner) -> ServiceTurnStep {
        match act {
            Action::Continue { state } | Action::ContinueTimeout { state, .. } => {
                self.slot = RawStateSlot::Active(state);
                self.last_activity = Instant::now();
                self.schedule_hibernate_tick();
                ServiceTurnStep::YieldMore
            }
            Action::Stop { reason, state } => {
                let _ = catch_unwind(AssertUnwindSafe(|| G::terminate(reason.clone(), state)));
                ServiceTurnStep::Stop {
                    reason_atom: etf_reason_atom(&self.node.core.inner.atoms, &reason),
                }
            }
            Action::Import(imp) => {
                let mut raw_args = Vec::with_capacity(imp.args.len());
                for slab in &imp.args {
                    if let Some(w) = super::sdk::copy_slab_onto_owner(heap, slab) {
                        raw_args.push(w);
                    }
                }
                let mod_name = imp.registration.module.to_owned();
                let fun_name = imp.registration.function.to_owned();
                self.pending_import = Some(PendingRawImport::Action {
                    state: imp.state,
                    registration: imp.registration,
                    resume: imp.resume,
                });
                ServiceTurnStep::ApplyBeam {
                    mod_name,
                    fun_name,
                    args: raw_args,
                    catch_exceptions: true,
                }
            }
        }
    }
}

impl<G: GenServer, H: RawHibernateOps<G::State>> ServiceHomeObj for RawGenServerHome<G, H> {
    fn step_message(
        &mut self,
        self_pid: RawWord,
        msg: RawWord,
        atom_gen_call: u32,
        atom_gen_cast: u32,
        heap: &mut RegionOwner,
        _outbound: &mut Vec<(RawWord, DetachedTerm)>,
        _alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep {
        let n = &self.node.core.inner;
        if let Some(atom_id) = msg.as_atom()
            && n.atoms.resolve(atom_id).as_deref() == Some(HIBERNATE_TICK_ATOM)
        {
            if H::can_hibernate()
                && let HibernateAfter::After(dur) = self.hibernate_policy
            {
                if self.last_activity.elapsed() >= dur {
                    if let RawStateSlot::Active(st) =
                        core::mem::replace(&mut self.slot, RawStateSlot::Empty)
                    {
                        self.slot = RawStateSlot::Dormant(H::hibernate(st));
                    }
                } else {
                    self.schedule_hibernate_tick();
                }
            }
            return ServiceTurnStep::YieldMore;
        }

        let state = match self.take_active_state() {
            Ok(Some(s)) => s,
            Ok(None) => {
                return ServiceTurnStep::Stop {
                    reason_atom: ATOM_NORMAL,
                };
            }
            Err(reason) => {
                return ServiceTurnStep::Stop {
                    reason_atom: etf_reason_atom(&n.atoms, &reason),
                };
            }
        };

        let atom_alias = n.atoms.with_read_slice(|s| {
            s.iter()
                .enumerate()
                .skip(1)
                .find_map(|(i, v)| (v == "alias").then_some(i as u32))
        });

        // Inspect `$gen_call` / `$gen_cast` / plain info!
        let mut raw_call_parts: Option<(RawWord, Option<u64>, RawWord, RawWord)> = None;
        let mut raw_cast_w: Option<RawWord> = None;
        if msg.tag() == TAG_TUPLE {
            let _ = heap.with_turn_read(msg, |read, bw| {
                let s = read.space_slice(msg.0);
                let idx = msg.ptr_index();
                if let Some(hdr) = s.get(idx).map(|w| w.0)
                    && (hdr & HDR_SUBTAG_MASK) == HDR_TUPLE
                {
                    let arity = RawWord::header_payload(hdr);
                    let first_atom = s.get(idx + 1).and_then(|w| w.as_atom());
                    if arity == 3
                        && first_atom == Some(atom_gen_call)
                        && let Some(from_bw) = read.tuple_element_1based(bw, 2)
                        && let Some(client_bw) = read.tuple_element_1based(from_bw, 1)
                        && let Some(tag_bw) = read.tuple_element_1based(from_bw, 2)
                        && let Some(req_bw) = read.tuple_element_1based(bw, 3)
                    {
                        let tag_ref_id = extract_ref_or_alias_raw(read, tag_bw, atom_alias);
                        raw_call_parts =
                            Some((client_bw.raw(), tag_ref_id, tag_bw.raw(), req_bw.raw()));
                    } else if arity == 2
                        && first_atom == Some(atom_gen_cast)
                        && let Some(c_bw) = read.tuple_element_1based(bw, 2)
                    {
                        raw_cast_w = Some(c_bw.raw());
                    }
                }
            });
        }

        if let Some((client_raw, tag_ref_id, tag_w, req_w)) = raw_call_parts {
            let req_etf = raw_word_to_etf(heap, &n.atoms, &n.nodes, &n.node_atom, n.creation, req_w)
                .unwrap_or(EtfTerm::Nil);
            let tag_etf = raw_word_to_etf(heap, &n.atoms, &n.nodes, &n.node_atom, n.creation, tag_w)
                .unwrap_or(EtfTerm::Nil);
            let client_pid = if client_raw.as_pid().is_some() {
                n.raw_to_erly_pid(client_raw)
            } else {
                match raw_word_to_etf(heap, &n.atoms, &n.nodes, &n.node_atom, n.creation, client_raw)
                {
                    Ok(EtfTerm::Pid(p)) => p,
                    _ => ErlPid::new(n.node_atom.clone(), 0, 0, n.creation),
                }
            };
            let call = Call {
                request: req_etf,
                from: ReplyTo {
                    client_raw,
                    client_pid,
                    tag_ref_id,
                    raw_tag_etf: tag_etf,
                    node: self.node.clone(),
                },
            };
            let mut ctx = Context {
                self_pid: self.self_pid.clone(),
                raw_pid: self_pid,
                owner: &self.owner,
                node: &self.node,
                monitors: &mut self.monitors,
            };
            let rep = G::handle_call(state, call, &mut ctx);
            return self.apply_call_reply(rep, heap);
        }

        if let Some(cw) = raw_cast_w {
            let cast_etf = raw_word_to_etf(heap, &n.atoms, &n.nodes, &n.node_atom, n.creation, cw)
                .unwrap_or(EtfTerm::Nil);
            let mut ctx = Context {
                self_pid: self.self_pid.clone(),
                raw_pid: self_pid,
                owner: &self.owner,
                node: &self.node,
                monitors: &mut self.monitors,
            };
            let act = G::handle_cast(state, cast_etf, &mut ctx);
            return self.apply_action(act, heap);
        }

        let info_etf = raw_word_to_etf(heap, &n.atoms, &n.nodes, &n.node_atom, n.creation, msg)
            .unwrap_or(EtfTerm::Nil);
        let mut ctx = Context {
            self_pid: self.self_pid.clone(),
            raw_pid: self_pid,
            owner: &self.owner,
            node: &self.node,
            monitors: &mut self.monitors,
        };
        let act = G::handle_info(state, info_etf, &mut ctx);
        self.apply_action(act, heap)
    }

    fn resume_after_apply(
        &mut self,
        self_pid: RawWord,
        outcome: BoundaryOutcome,
        heap: &mut RegionOwner,
        _outbound: &mut Vec<(RawWord, DetachedTerm)>,
        _alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> Option<(String, String, Vec<RawWord>, bool)> {
        let pending = self.pending_import.take()?;
        let n = &self.node.core.inner;
        let make_res = |reg: &'static BeamImportRegistration| -> Result<ImportReply, ImportError> {
            match outcome {
                BoundaryOutcome::Returned(w) => {
                    let slab = heap
                        .with_heap_mut(|h| DetachedTermSlab::from_heap(h, w).ok())
                        .and_then(|(opt, _)| opt)
                        .ok_or(ImportError::VmStopped)?;
                    Ok(ImportReply {
                        slab,
                        atoms: Arc::clone(&n.atoms),
                        resources: Some(Arc::clone(&n.resources)),
                        nodes: Some(Arc::clone(&n.nodes)),
                        local_node: n.node_atom.clone(),
                        creation: n.creation,
                    })
                }
                BoundaryOutcome::Caught { class, reason } => {
                    let cls_str = class
                        .as_atom()
                        .and_then(|id| n.atoms.resolve(id))
                        .unwrap_or_else(|| "error".to_owned());
                    let reason_atom = reason.as_atom().and_then(|id| n.atoms.resolve(id));
                    if cls_str == "error" && reason_atom.as_deref() == Some("undef") {
                        Err(ImportError::Undef {
                            module: reg.module.to_owned(),
                            function: reg.function.to_owned(),
                            arity: reg.arity,
                        })
                    } else {
                        Err(ImportError::Raised(dreamvm_nif::BeamException {
                            class: ExceptionClass::from_class_str(&cls_str),
                            reason: reason_atom.clone().unwrap_or_else(|| "exception".to_owned()),
                            reason_atom,
                        }))
                    }
                }
            }
        };

        let step = match pending {
            PendingRawImport::Call {
                state,
                registration,
                resume,
            } => {
                let res = make_res(registration);
                let mut ctx = Context {
                    self_pid: self.self_pid.clone(),
                    raw_pid: self_pid,
                    owner: &self.owner,
                    node: &self.node,
                    monitors: &mut self.monitors,
                };
                let rep = resume(state, res, &mut ctx);
                self.apply_call_reply(rep, heap)
            }
            PendingRawImport::Action {
                state,
                registration,
                resume,
            } => {
                let res = make_res(registration);
                let mut ctx = Context {
                    self_pid: self.self_pid.clone(),
                    raw_pid: self_pid,
                    owner: &self.owner,
                    node: &self.node,
                    monitors: &mut self.monitors,
                };
                let act = resume(state, res, &mut ctx);
                self.apply_action(act, heap)
            }
        };

        if let ServiceTurnStep::ApplyBeam {
            mod_name,
            fun_name,
            args,
            catch_exceptions,
        } = step
        {
            Some((mod_name, fun_name, args, catch_exceptions))
        } else {
            None
        }
    }
}

fn etf_reason_atom(atoms: &dreamvm_core_word::AtomTable, reason: &EtfTerm) -> u32 {
    match reason {
        EtfTerm::Atom(a) if a.as_str() == "normal" => ATOM_NORMAL,
        EtfTerm::Atom(a) => atoms.intern(a.as_str()),
        _ => atoms.intern("shutdown"),
    }
}

pub(crate) fn raw_word_to_etf(
    owner: &RegionOwner,
    atoms: &dreamvm_core_word::AtomTable,
    nodes: &dreamvm_core_word::NodeIdentityTable,
    local_node: &Atom,
    creation: u32,
    word: RawWord,
) -> Result<EtfTerm, TermConversionError> {
    let vm_id = VmIdentity {
        local_node_name: local_node.as_str().to_owned(),
        local_creation: creation,
    };
    let opts = EtfEncodeOpts::default();
    let bytes = owner
        .with_turn_read(word, |read, bw| {
            encode_etf_v131(read, bw, atoms, Some(nodes), &vm_id, &opts)
        })
        .ok_or_else(|| TermConversionError("failed to enter TurnRead".to_owned()))?
        .map_err(|e| TermConversionError(format!("{e:?}")))?;
    erly_etf::decode_term(&bytes).map_err(|e| TermConversionError(e.to_string()))
}

pub(crate) fn etf_to_raw_word(
    owner: &mut RegionOwner,
    atoms: &dreamvm_core_word::AtomTable,
    local_node: &Atom,
    creation: u32,
    term: &EtfTerm,
) -> Result<RawWord, TermConversionError> {
    let bytes = erly_etf::encode_term(term).map_err(|e| TermConversionError(e.to_string()))?;
    let vm_id = VmIdentity {
        local_node_name: local_node.as_str().to_owned(),
        local_creation: creation,
    };
    let opts = EtfDecodeOpts::default();
    loop {
        let saved_top = owner.young_top;
        let saved_vheap = owner.bin_vheap_young;
        let saved_gc = owner.needs_gc;
        let mut dec_err = None;
        let out = owner.with_heap_mut(|h| match decode_etf_v131_to_heap(&bytes, h, atoms, None, &vm_id, &opts) {
            Ok(w) => w,
            Err(e) => {
                dec_err = Some(e);
                RawWord::nil()
            }
        });
        if let Some(e) = dec_err {
            return Err(TermConversionError(format!("{e:?}")));
        }
        let Some((w, ov)) = out else {
            return Err(TermConversionError("heap unavailable".to_owned()));
        };
        if let Some(scratch) = ov {
            owner.young_top = saved_top;
            owner.bin_vheap_young = saved_vheap;
            owner.needs_gc = saved_gc;
            let needed = owner
                .young
                .len()
                .saturating_sub(saved_top)
                .saturating_add(scratch.words.len())
                .saturating_add(64);
            ensure_proc_vec_space(&mut owner.young, saved_top, needed);
        } else {
            return Ok(w);
        }
    }
}

fn extract_ref_or_alias_raw<'turn>(
    read: &dreamvm_core_heap::TurnRead<'_, 'turn>,
    bw: dreamvm_core_word::BrandWord<'turn>,
    alias_atom: Option<u32>,
) -> Option<u64> {
    let raw = bw.raw();
    if raw.tag() == TAG_BOXED {
        let rs = read.space_slice(raw.0);
        let ri = raw.ptr_index();
        if rs
            .get(ri)
            .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_LOCAL_REF)
        {
            return rs.get(ri + 1).map(|w| w.0);
        }
    } else if raw.tag() == dreamvm_core_word::TAG_CONS
        && let Some(a_atom) = alias_atom
        && let Some((head, tail)) = read.as_cons(bw)
        && head.as_atom() == Some(a_atom)
    {
        let candidate = if tail.raw().tag() == dreamvm_core_word::TAG_CONS {
            read.as_cons(tail).map(|(h2, _)| h2).unwrap_or(tail)
        } else {
            tail
        };
        if candidate.raw().tag() == TAG_BOXED {
            let rs = read.space_slice(candidate.raw().0);
            let ri = candidate.raw().ptr_index();
            if rs
                .get(ri)
                .is_some_and(|h| (h.0 & HDR_SUBTAG_MASK) == HDR_LOCAL_REF)
            {
                return rs.get(ri + 1).map(|w| w.0);
            }
        }
    }
    None
}
