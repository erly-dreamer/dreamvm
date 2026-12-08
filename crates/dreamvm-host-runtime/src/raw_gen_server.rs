#![forbid(unsafe_code)]

//! ETF-level OTP `gen_server` callbacks for Rust services (`ServiceSpec::gen_server`).
//!
//! A raw service sees every request, cast, and info message as an
//! [`EtfTerm`] and answers with the OTP `gen_server` return shapes: replies,
//! receive timeouts, `{continue, Term}`, hibernation, and stops with any reason
//! term. The callback, timeout, continue, and system-message vocabulary is
//! [`dreamvm_core_actor::genserver`]'s; this module drives it over a DREAM process home.
//!
//! The driver follows `gen_server.erl`:
//!
//! - `init/1` runs before `ServiceSpec::gen_server` returns, after the name is
//!   registered; `init_continue` runs before the first mailbox message.
//! - A receive timeout delivers `timeout` to `handle_info` unless another
//!   message arrives first; a system message restarts the same timeout.
//! - `sys:suspend/1` defers ordinary messages until `sys:resume/1`, then
//!   handles them in arrival order. `sys:get_status/1` answers with the
//!   `{status, Pid, {module, gen_server}, Items}` shape; the Rust state has no
//!   term form, so the status omits OTP's `{"State", State}` data item unless
//!   [`GenServer::handle_sys`] answers. `sys:terminate/2` runs `terminate` and
//!   exits with its reason. Other ignored system requests receive no reply.
//! - With [`GenServer::trap_exit`], `{'EXIT', Parent, Reason}` from the
//!   starting process runs `terminate` and exits with `Reason`.
//! - A panicking callback exits the process with `{rust_panic, Message}`.

use std::collections::HashMap;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::fiber_types::FiberDest;
pub use dreamvm_core_actor::genserver::{SysReply, SystemMessage, Timeout};
use dreamvm_core_actor::{
    ALIAS_REF_FLAG, BoundaryOutcome, DetachedTerm, SentTo, ServiceHomeObj, ServiceTurnStep,
    alloc_kernel_ref_id,
};
use dreamvm_core_bif::nif_rustler_bridge::DetachedTermSlab;
use dreamvm_core_heap::region::RegionOwner;
use dreamvm_core_word::{
    ATOM_NORMAL, HDR_SUBTAG_MASK, HDR_TUPLE, RawWord, TAG_BOXED, TAG_TUPLE,
    erly_bridge::erly_pid_to_local_raw_word,
};
use dreamvm_nif::imports::{
    BeamModuleImportDeclaration, ImportArgBuilder, ImportArgPack, ImportArgumentEncoder,
    ImportError, ImportReply, PrepareProcessImportHost, ProcessImport, encode_arg_with_vm_tables,
};
use dreamvm_nif::{BeamException, ExceptionClass};
use dreamvm_resources::core_resource::CoreResourceOwner;
pub use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Pid, Ref};

use crate::core_host::homes::CoreNodeInner;
use crate::core_host::{ProcessDest, ProcessDestRepr, SendRoute};
use crate::errors::SendError;
use crate::sdk::{HibernateAfter, Node, ServiceSeat, SharedOwnerDownGuard, panic_message};

// ============================================================================
// Errors
// ============================================================================

/// A term crossed the ETF callback boundary in a shape the other side cannot hold.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("term conversion failed: {0}")]
pub struct TermConversionError(String);

/// Failure performing a process effect from a [`Context`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EffectError {
    /// The VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// The destination is neither a local pid nor a registered name.
    #[error("invalid destination {0:?}")]
    InvalidDestination(EtfTerm),
    /// The destination is a process on another node.
    #[error("remote destinations require distribution")]
    RemoteUnsupported,
    /// No process is registered under the destination name, which OTP raises
    /// as `badarg` for `Name ! Message`.
    #[error("no process is registered as {0}")]
    NotRegistered(Atom),
    /// The timer reference was not created by this VM.
    #[error("timer {0:?} does not belong to this VM")]
    ForeignTimer(Ref),
    /// The message could not be placed on a process heap.
    #[error(transparent)]
    TermConversion(#[from] TermConversionError),
    /// The host could not start the timer worker thread.
    #[error("timer worker thread failed to start: {0}")]
    TimerWorkerSpawn(String),
}

/// Failure replying through a consumed [`ReplyTo`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReplyError {
    /// The VM has stopped.
    #[error("VM is stopped")]
    VmStopped,
    /// The reply could not be placed on a process heap.
    #[error(transparent)]
    TermConversion(#[from] TermConversionError),
}

// ============================================================================
// Calls and replies
// ============================================================================

/// The capability to answer one `gen_server:call`, kept with its exact tag.
pub struct ReplyTo {
    client: RawWord,
    client_pid: Pid,
    alias: Option<u64>,
    tag: DetachedTerm,
    node: Node,
}

impl std::fmt::Debug for ReplyTo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplyTo")
            .field("client_pid", &self.client_pid)
            .finish_non_exhaustive()
    }
}

impl ReplyTo {
    /// The calling process.
    #[must_use]
    pub const fn client_pid(&self) -> &Pid {
        &self.client_pid
    }

    /// Sends `{Tag, value}` to the caller, through its reply alias when it has one.
    ///
    /// A caller that already gave up is not an error.
    ///
    /// # Errors
    ///
    /// Returns [`ReplyError`] if the VM stopped or `value` cannot be built.
    pub fn reply(self, value: EtfTerm) -> Result<(), ReplyError> {
        let message = self.message(&value)?;
        let inner = &self.node.core.inner;
        match self.alias {
            Some(alias) if alias & ALIAS_REF_FLAG != 0 => {
                let _ = inner.dir.send_alias_reply(RawWord::nil(), alias, message);
            }
            _ => self.deliver_to_pid(RawWord::nil(), message),
        }
        Ok(())
    }

    /// Replies as `from`'s own send during its turn: a local caller's reply
    /// joins `sent`, and one on another node goes through distribution.
    pub(crate) fn reply_in_turn(
        self,
        from: RawWord,
        value: &EtfTerm,
        sent: &mut TurnSends,
    ) -> Result<(), ReplyError> {
        let message = self.message(value)?;
        match self.alias {
            Some(alias) if alias & ALIAS_REF_FLAG != 0 => sent.push(SentTo::Alias(alias), message),
            _ if self.client.as_pid().is_some() => sent.push(SentTo::Process(self.client), message),
            _ => self.deliver_to_pid(from, message),
        }
        Ok(())
    }

    /// Replies `{Tag, value}` directly from a pre-rendered [`DetachedTerm`] without
    /// transcoding through [`EtfTerm`].
    pub(crate) fn reply_detached_in_turn(
        self,
        from: RawWord,
        value: DetachedTerm,
        sent: &mut TurnSends,
    ) -> Result<(), ReplyError> {
        let inner = &self.node.core.inner;
        if inner.stopped.load(std::sync::atomic::Ordering::Acquire) {
            return Err(ReplyError::VmStopped);
        }
        let mut temp = RegionOwner::with_capacity(32, 8);
        let reply = value.materialize_into(&mut temp);
        let tag = self.tag.materialize_into(&mut temp);
        let wrapped = alloc_tuple(&mut temp, &[tag, reply]);
        let message = DetachedTerm::from_owner(&mut temp, wrapped);
        match self.alias {
            Some(alias) if alias & ALIAS_REF_FLAG != 0 => sent.push(SentTo::Alias(alias), message),
            _ if self.client.as_pid().is_some() => sent.push(SentTo::Process(self.client), message),
            _ => self.deliver_to_pid(from, message),
        }
        Ok(())
    }

    /// `{Tag, value}`, with the caller's exact tag.
    fn message(&self, value: &EtfTerm) -> Result<DetachedTerm, ReplyError> {
        let inner = &self.node.core.inner;
        if inner.stopped.load(std::sync::atomic::Ordering::Acquire) {
            return Err(ReplyError::VmStopped);
        }
        let mut temp = RegionOwner::with_capacity(64, 16);
        let reply = term_into_heap(&mut temp, inner, value)?;
        let tag = self.tag.materialize_into(&mut temp);
        let message = alloc_tuple(&mut temp, &[tag, reply]);
        Ok(DetachedTerm::from_owner(&mut temp, message))
    }

    /// Sends `message` to the caller's pid. A caller on another node gets the
    /// reply through distribution; like `gen:reply/2` to a gone caller, an
    /// unreachable one drops it.
    fn deliver_to_pid(&self, from: RawWord, message: DetachedTerm) {
        let inner = &self.node.core.inner;
        let route = if self.client.as_pid().is_some() {
            Ok(SendRoute::Local(SentTo::Process(self.client)))
        } else {
            inner.send_route(&ProcessDest::pid(self.client_pid.clone()))
        };
        if let Ok(route) = route {
            let _ = inner.deliver(
                from,
                route,
                || Ok(message),
                |to, message| inner.send_detached(crate::core_host::homes::local_pid(to), message),
            );
        }
    }
}

/// The messages a service sends during its turn, handed to the scheduler as
/// the process's own sends when the step returns.
#[derive(Default)]
pub(crate) struct TurnSends {
    queued: Vec<(SentTo, DetachedTerm)>,
    /// Sends of the last flush to a registered name, by index in its
    /// `outbound`, with the name.
    names: Vec<(usize, u32)>,
}

impl TurnSends {
    pub(crate) fn push(&mut self, to: SentTo, message: DetachedTerm) {
        self.queued.push((to, message));
    }

    /// Moves the queued messages into the step's send queues.
    pub(crate) fn flush(
        &mut self,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) {
        for (to, message) in self.queued.drain(..) {
            match to {
                SentTo::Process(pid) => outbound.push((pid, message)),
                SentTo::Name { name, pid } => {
                    self.names.push((outbound.len(), name));
                    outbound.push((pid, message));
                }
                SentTo::Alias(alias) => alias_outbound.push((alias, message)),
            }
        }
    }

    /// The registered-name sends of the flushes since the last call.
    pub(crate) fn take_names(&mut self) -> Vec<(usize, u32)> {
        core::mem::take(&mut self.names)
    }

    /// Drains queued `(SentTo, DetachedTerm)` entries preserving destination kind.
    pub(crate) fn drain(&mut self) -> std::vec::Drain<'_, (SentTo, DetachedTerm)> {
        self.queued.drain(..)
    }
}

/// One `gen_server:call` request with its reply capability.
#[derive(Debug)]
pub struct Call {
    /// The request term.
    pub request: EtfTerm,
    /// The caller's reply capability.
    pub from: ReplyTo,
}

impl Call {
    /// `{reply, Reply, State}`.
    pub fn reply<S>(self, reply: EtfTerm, state: S) -> CallReply<S> {
        CallReply::Reply {
            from: self.from,
            reply,
            state,
        }
    }

    /// `{reply, Reply, State, Timeout}` with a receive timeout of `after_ms`.
    pub fn reply_timeout<S>(self, reply: EtfTerm, state: S, after_ms: u64) -> CallReply<S> {
        CallReply::ReplyTimeout {
            from: self.from,
            reply,
            state,
            after_ms,
        }
    }

    /// `{reply, Reply, State, hibernate}`.
    pub fn reply_hibernate<S>(self, reply: EtfTerm, state: S) -> CallReply<S> {
        CallReply::ReplyHibernate {
            from: self.from,
            reply,
            state,
        }
    }

    /// `{stop, Reason, Reply, State}`: `terminate` runs before the reply is sent.
    pub fn stop<S>(self, reply: EtfTerm, reason: EtfTerm, state: S) -> CallReply<S> {
        CallReply::StopWithReply {
            from: self.from,
            reply,
            reason,
            state,
        }
    }

    /// Splits the call into its request and reply capability, for a later
    /// [`ReplyTo::reply`] after `{noreply, State}`.
    #[must_use]
    pub fn into_parts(self) -> (EtfTerm, ReplyTo) {
        (self.request, self.from)
    }
}

/// A suspended same-pid `.beam` call made from a callback.
pub struct Apply<S, R> {
    state: S,
    registration: &'static BeamModuleImportDeclaration,
    arguments: ImportArgPack,
    resume: ImportResume<S, R>,
}

type ImportResume<S, R> =
    Box<dyn FnOnce(S, Result<ImportReply, ImportError>, &mut Context<'_>) -> R + Send>;

/// [`GenServer::handle_call`] result.
///
/// A reply the VM cannot build, such as a map with a repeated key, stops the
/// server with `system_limit` instead of leaving the caller waiting, as an
/// exit reason that cannot be built does.
pub enum CallReply<S> {
    /// `{reply, Reply, State}`.
    Reply {
        /// Caller to answer.
        from: ReplyTo,
        /// Reply term.
        reply: EtfTerm,
        /// Next state.
        state: S,
    },
    /// `{reply, Reply, State, Timeout}`.
    ReplyTimeout {
        /// Caller to answer.
        from: ReplyTo,
        /// Reply term.
        reply: EtfTerm,
        /// Next state.
        state: S,
        /// Receive timeout in milliseconds.
        after_ms: u64,
    },
    /// `{reply, Reply, State, hibernate}`.
    ReplyHibernate {
        /// Caller to answer.
        from: ReplyTo,
        /// Reply term.
        reply: EtfTerm,
        /// Next state.
        state: S,
    },
    /// `{noreply, State}`; reply later through [`Call::into_parts`].
    NoReply {
        /// Next state.
        state: S,
    },
    /// `{noreply, State, Timeout}`.
    NoReplyTimeout {
        /// Next state.
        state: S,
        /// Receive timeout in milliseconds.
        after_ms: u64,
    },
    /// `{stop, Reason, Reply, State}`.
    StopWithReply {
        /// Caller to answer after `terminate`.
        from: ReplyTo,
        /// Reply term.
        reply: EtfTerm,
        /// Exit reason.
        reason: EtfTerm,
        /// Final state for `terminate`.
        state: S,
    },
    /// `{stop, Reason, State}` without a reply.
    Stop {
        /// Exit reason.
        reason: EtfTerm,
        /// Final state for `terminate`.
        state: S,
    },
    /// Call `.beam` code in this process and continue in the resume callback.
    Import(Apply<S, CallReply<S>>),
}

impl<S: Send + 'static> CallReply<S> {
    /// Runs `import` in this process, then continues with `resume`.
    pub fn import<T, E, F>(state: S, import: ProcessImport<T, E>, resume: F) -> Self
    where
        T: 'static,
        E: 'static,
        F: FnOnce(S, Result<T, ImportError<E>>, &mut Context<'_>) -> Self + Send + 'static,
    {
        let (registration, arguments, decode) = import.into_parts();
        Self::Import(Apply {
            state,
            registration,
            arguments,
            resume: Box::new(move |state, reply, ctx| {
                resume(
                    state,
                    reply.map_err(ImportError::into_domain).and_then(decode),
                    ctx,
                )
            }),
        })
    }
}

/// [`GenServer::handle_cast`], [`GenServer::handle_info`], and
/// [`GenServer::handle_continue`] result.
pub enum Action<S> {
    /// `{noreply, State}`.
    Continue {
        /// Next state.
        state: S,
    },
    /// `{noreply, State, Timeout}`.
    ContinueTimeout {
        /// Next state.
        state: S,
        /// Receive timeout in milliseconds.
        after_ms: u64,
    },
    /// `{noreply, State, hibernate}`.
    Hibernate {
        /// Next state.
        state: S,
    },
    /// `{noreply, State, {continue, Continue}}`.
    ///
    /// [`GenServer::handle_continue`] runs before the next message, in a
    /// scheduler step of its own, as does each further continuation, so a
    /// server that keeps continuing still shares its scheduler.
    ContinueWith {
        /// Next state.
        state: S,
        /// Term passed to `handle_continue` before the next message.
        continue_term: EtfTerm,
    },
    /// `{stop, Reason, State}`.
    Stop {
        /// Exit reason.
        reason: EtfTerm,
        /// Final state for `terminate`.
        state: S,
    },
    /// Call `.beam` code in this process and continue in the resume callback.
    Import(Apply<S, Action<S>>),
}

impl<S: Send + 'static> Action<S> {
    /// Runs `import` in this process, then continues with `resume`.
    pub fn import<T, E, F>(state: S, import: ProcessImport<T, E>, resume: F) -> Self
    where
        T: 'static,
        E: 'static,
        F: FnOnce(S, Result<T, ImportError<E>>, &mut Context<'_>) -> Self + Send + 'static,
    {
        let (registration, arguments, decode) = import.into_parts();
        Self::Import(Apply {
            state,
            registration,
            arguments,
            resume: Box::new(move |state, reply, ctx| {
                resume(
                    state,
                    reply.map_err(ImportError::into_domain).and_then(decode),
                    ctx,
                )
            }),
        })
    }
}

// ============================================================================
// Callback context
// ============================================================================

/// Process capabilities available to a raw callback.
pub struct Context<'a> {
    raw_pid: RawWord,
    owner: &'a CoreResourceOwner,
    node: &'a Node,
    monitors: &'a mut HashMap<u64, (Ref, RawWord)>,
    sent: &'a mut TurnSends,
    flushed_monitors: &'a mut Vec<u64>,
}

impl Context<'_> {
    /// This service's pid.
    #[must_use]
    pub fn pid(&self) -> Pid {
        self.node.core.inner.raw_to_erly_pid(self.raw_pid)
    }

    /// The resource owner bound to this process.
    #[must_use]
    pub const fn resource_owner(&self) -> &CoreResourceOwner {
        self.owner
    }

    /// The node this service runs on.
    #[must_use]
    pub const fn node(&self) -> &Node {
        self.node
    }

    fn inner(&self) -> Result<Arc<CoreNodeInner>, EffectError> {
        let inner = &self.node.core.inner;
        if inner.stopped.load(std::sync::atomic::Ordering::Acquire) {
            Err(EffectError::VmStopped)
        } else {
            Ok(Arc::clone(inner))
        }
    }

    fn destination(&self, destination: &EtfTerm) -> Result<ProcessDest, EffectError> {
        match destination {
            EtfTerm::Atom(name) => Ok(ProcessDest::named(name.as_str().to_owned())),
            EtfTerm::Pid(pid) => Ok(ProcessDest::pid(pid.clone())),
            other => Err(EffectError::InvalidDestination(other.clone())),
        }
    }

    /// `erlang:send(Destination, Message)` to a local pid or registered name.
    ///
    /// Like OTP, a message to a dead pid is dropped, an unregistered name is an
    /// error (`badarg` in OTP), and a pid on another node is reached through
    /// distribution.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError::NotRegistered`] for a name nothing is registered
    /// under, and [`EffectError`] for an invalid or unbuildable send, or a pid
    /// on another node when this VM has no distribution.
    pub fn send(&mut self, destination: &EtfTerm, message: &EtfTerm) -> Result<(), EffectError> {
        let dest = self.destination(destination)?;
        let inner = self.inner()?;
        let route = match inner.send_route(&dest) {
            Ok(route) => route,
            Err(SendError::NotRegistered { name }) => return Err(EffectError::NotRegistered(name)),
            Err(SendError::Destination(_) | SendError::ForeignReplyHandle) => {
                return Err(EffectError::RemoteUnsupported);
            }
            Err(SendError::VmStopped) => return Err(EffectError::VmStopped),
            // Raw destinations are pids and plain names: no `global`/`via` lookup runs
            // and nothing is encoded while routing.
            Err(SendError::Encode(_) | SendError::Resolve(_)) => {
                return Err(EffectError::InvalidDestination(destination.clone()));
            }
        };
        // Routing comes first, as in OTP: an unregistered name is `badarg` and a dead
        // pid drops the message whatever the message holds. Only a send that has
        // somewhere to go builds its payload.
        let mut unbuildable = None;
        let _ = inner.deliver(
            self.raw_pid,
            route,
            || {
                term_to_detached(&inner, message).map_err(|err| {
                    unbuildable = Some(err);
                    SendError::VmStopped
                })
            },
            |to, payload| {
                self.sent.push(to, payload);
                Ok(())
            },
        );
        unbuildable.map_or(Ok(()), |err| Err(err.into()))
    }

    /// Sends `message` to this service; it arrives after the current callback.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError`] if the VM stopped or `message` cannot be built.
    pub fn send_self(&mut self, message: &EtfTerm) -> Result<(), EffectError> {
        let inner = self.inner()?;
        let payload = term_to_detached(&inner, message)?;
        self.sent.push(SentTo::Process(self.raw_pid), payload);
        Ok(())
    }

    fn arm(
        &mut self,
        destination: &EtfTerm,
        message: &EtfTerm,
        after_ms: u64,
        wrap_timeout_tuple: bool,
    ) -> Result<Ref, EffectError> {
        let inner = self.inner()?;
        // A timer, like `erlang:send_after/3`, reaches only a local process.
        let dest = match self.destination(destination)?.0 {
            ProcessDestRepr::Named(name) => FiberDest::Named(name),
            ProcessDestRepr::Pid(pid) if pid.node() == &inner.node_atom => FiberDest::Pid(pid),
            ProcessDestRepr::Pid(_) => return Err(EffectError::RemoteUnsupported),
            ProcessDestRepr::Handle(handle) => {
                if !Arc::ptr_eq(&handle.node.inner, &inner) {
                    return Err(EffectError::RemoteUnsupported);
                }
                FiberDest::RawPid(handle.raw_pid())
            }
            ProcessDestRepr::VmPid {
                vm_id,
                raw_pid,
                pid,
            } => {
                if vm_id != inner.vm_id {
                    return Err(EffectError::RemoteUnsupported);
                }
                FiberDest::VmPid {
                    raw_pid,
                    pid,
                    vm_id,
                }
            }
            ProcessDestRepr::RawPid(raw) => FiberDest::RawPid(raw),
        };
        let payload = term_to_slab(&inner, message)?;
        inner
            .timers
            .arm_for_host(
                dest,
                Duration::from_millis(after_ms),
                payload,
                wrap_timeout_tuple,
            )
            .map_err(|err| match err {
                crate::core_host::homes::HostTimerError::Stopped => EffectError::VmStopped,
                crate::core_host::homes::HostTimerError::ForeignHandle(_) => {
                    EffectError::RemoteUnsupported
                }
                crate::core_host::homes::HostTimerError::WorkerSpawn(io) => {
                    EffectError::TimerWorkerSpawn(io.to_string())
                }
            })
    }

    /// `erlang:send_after(Time, Destination, Message)`.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError`] for a remote, invalid, or unbuildable send.
    pub fn send_after(
        &mut self,
        destination: &EtfTerm,
        message: &EtfTerm,
        after_ms: u64,
    ) -> Result<Ref, EffectError> {
        self.arm(destination, message, after_ms, false)
    }

    /// `erlang:start_timer(Time, Destination, Message)`: delivers
    /// `{timeout, TimerRef, Message}`.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError`] for a remote, invalid, or unbuildable send.
    pub fn start_timer(
        &mut self,
        destination: &EtfTerm,
        message: &EtfTerm,
        after_ms: u64,
    ) -> Result<Ref, EffectError> {
        self.arm(destination, message, after_ms, true)
    }

    /// `erlang:cancel_timer(TimerRef)`: the time that was left, or `None`
    /// when the timer already fired or was cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError::ForeignTimer`] for a timer from another VM.
    pub fn cancel_timer(&mut self, timer: &Ref) -> Result<Option<Duration>, EffectError> {
        let inner = self.inner()?;
        if timer.node() != &inner.node_atom {
            return Err(EffectError::ForeignTimer(timer.clone()));
        }
        inner
            .timers
            .cancel_timer(timer)
            .map_err(|_| EffectError::VmStopped)
    }

    /// `erlang:monitor(process, Target)` for a local pid.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError`] if the VM stopped or `target` is remote.
    ///
    /// # Panics
    ///
    /// Never in practice: a three-word local reference is always valid.
    pub fn monitor(&mut self, target: &Pid) -> Result<Ref, EffectError> {
        let inner = self.inner()?;
        let Some(target_raw) =
            erly_pid_to_local_raw_word(target, inner.node_atom.as_str(), inner.creation())
        else {
            return Err(EffectError::RemoteUnsupported);
        };
        let monitor_ref = alloc_kernel_ref_id();
        let erly_ref =
            crate::core_host::homes::local_erl_ref(&inner.node_atom, inner.creation(), monitor_ref);
        self.monitors
            .insert(monitor_ref, (erly_ref.clone(), target_raw));
        if !inner.dir.send_signal(
            target_raw,
            dreamvm_core_actor::SignalEnvelope::Monitor {
                observer: self.raw_pid,
                monitor_ref,
                named_target_atom: 0,
            },
        ) {
            // OTP delivers an immediate `noproc` DOWN for a dead target.
            let _ = inner.dir.send_signal(
                self.raw_pid,
                dreamvm_core_actor::SignalEnvelope::Down {
                    monitor_ref,
                    dead_pid: target_raw,
                    named_target_atom: 0,
                    reason: DetachedTerm::immediate(RawWord::atom(inner.dir.atom_noproc)),
                },
            );
        }
        Ok(erly_ref)
    }

    /// `erlang:demonitor(MonitorRef)`.
    ///
    /// `monitor` names a monitor when it equals the reference [`Self::monitor`]
    /// returned, as `=:=` compares references: the same node, creation, and
    /// numbers, where trailing zero numbers do not count.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError::VmStopped`] if the VM stopped.
    pub fn demonitor(&mut self, monitor: &Ref) -> Result<(), EffectError> {
        let inner = self.inner()?;
        let monitor_ref = crate::core_host::homes::local_erl_ref_id(monitor).unwrap_or(0);
        // Only the exact reference `monitor` returned names the monitor.
        if self
            .monitors
            .get(&monitor_ref)
            .is_some_and(|(minted, _)| minted == monitor)
            && let Some((_, target)) = self.monitors.remove(&monitor_ref)
        {
            // A `DOWN` still in flight never arrives, as in OTP.
            self.flushed_monitors.push(monitor_ref);
            let _ = inner.dir.send_signal(
                target,
                dreamvm_core_actor::SignalEnvelope::Demonitor {
                    observer: self.raw_pid,
                    monitor_ref,
                },
            );
        }
        Ok(())
    }
}

impl ImportArgumentEncoder for Context<'_> {
    fn begin_import_args(&self, arity: usize) -> Result<ImportArgBuilder<'_>, ImportError> {
        let n = &self.node.core.inner;
        Ok(ImportArgBuilder::new(
            arity,
            &n.atoms,
            Some(&n.resources),
            Some(&n.nodes),
            &n.node_atom,
            n.creation(),
        )
        .with_vm_id(Some(n.vm_id)))
    }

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
            n.creation(),
        )
    }
}

/// A BEAM import needs the BEAM engine; a Rust-only VM refuses it before any
/// call is prepared.
impl PrepareProcessImportHost for Context<'_> {
    #[cfg(feature = "beam-core")]
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        if self.node.core.current_code_server().is_some() {
            Ok(())
        } else {
            Err(ImportError::Unavailable)
        }
    }

    #[cfg(not(feature = "beam-core"))]
    fn check_process_import_available(&self) -> Result<(), ImportError> {
        Err(ImportError::Unavailable)
    }
}

// ============================================================================
// Callbacks
// ============================================================================

/// An OTP `gen_server` whose callbacks exchange [`EtfTerm`]s.
pub trait GenServer: Send + 'static {
    /// State owned by one service process.
    type State: Send + 'static;

    /// `init/1`: the initial state, or the startup failure reason.
    ///
    /// # Errors
    ///
    /// `Err(reason)` aborts startup; the spawn returns
    /// `SpawnError::InitFailed` with `reason`.
    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm>;

    /// The receive timeout `init/1` returns (`{ok, State, Timeout}`).
    fn init_timeout(_state: &Self::State) -> Timeout {
        Timeout::Infinity
    }

    /// The continue term `init/1` returns (`{ok, State, {continue, Continue}}`).
    fn init_continue(_state: &Self::State) -> Option<EtfTerm> {
        None
    }

    /// `handle_continue/2`. The default stops with `{bad_continue, Continue}`.
    fn handle_continue(
        state: Self::State,
        continue_term: EtfTerm,
        _context: &mut Context<'_>,
    ) -> Action<Self::State> {
        Action::Stop {
            reason: EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("bad_continue")),
                continue_term,
            ]),
            state,
        }
    }

    /// `handle_call/3`.
    fn handle_call(
        state: Self::State,
        call: Call,
        context: &mut Context<'_>,
    ) -> CallReply<Self::State>;

    /// `handle_cast/2`, with the `$gen_cast` envelope removed.
    fn handle_cast(
        state: Self::State,
        message: EtfTerm,
        context: &mut Context<'_>,
    ) -> Action<Self::State>;

    /// `handle_info/2`, including `timeout` after a receive timeout.
    fn handle_info(
        state: Self::State,
        message: EtfTerm,
        context: &mut Context<'_>,
    ) -> Action<Self::State>;

    /// Answers a `sys` request. Returning `Ignore` keeps the driver's default
    /// for suspend, resume, status, and terminate; other requests get no reply.
    fn handle_sys(
        state: Self::State,
        _message: &SystemMessage,
        _context: &mut Context<'_>,
    ) -> SysReply<Self::State> {
        SysReply::Ignore { state }
    }

    /// Whether linked exits arrive as `{'EXIT', From, Reason}` messages.
    fn trap_exit() -> bool {
        false
    }

    /// `terminate/2`, run before an orderly stop.
    fn terminate(_reason: &EtfTerm, _state: Self::State, _context: &mut Context<'_>) {}
}

/// A raw service whose working state can be compacted while it waits.
pub trait Hibernate: GenServer {
    /// The cheaper state kept while the service sleeps.
    type Dormant: Send + 'static;

    /// Replaces the working state with its dormant form.
    fn hibernate(state: Self::State) -> Self::Dormant;

    /// Rebuilds the working state before the next message.
    ///
    /// # Errors
    ///
    /// `Err(reason)` exits the service with `reason`.
    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm>;
}

/// Hibernation support selected at construction.
pub(crate) trait HibernationMode<S>: Send + 'static {
    type Dormant: Send + 'static;
    const ENABLED: bool;
    fn hibernate(state: S) -> Self::Dormant;
    fn resume(dormant: Self::Dormant) -> Result<S, EtfTerm>;
}

/// A raw service without [`Hibernate`]: hibernate actions keep the state.
pub(crate) struct NoHibernation;

impl<S: Send + 'static> HibernationMode<S> for NoHibernation {
    type Dormant = S;
    const ENABLED: bool = false;
    fn hibernate(state: S) -> S {
        state
    }
    fn resume(dormant: S) -> Result<S, EtfTerm> {
        Ok(dormant)
    }
}

pub(crate) struct WithHibernation<G>(PhantomData<G>);

impl<G: Hibernate> HibernationMode<G::State> for WithHibernation<G> {
    type Dormant = G::Dormant;
    const ENABLED: bool = true;
    fn hibernate(state: G::State) -> G::Dormant {
        G::hibernate(state)
    }
    fn resume(dormant: G::Dormant) -> Result<G::State, EtfTerm> {
        G::resume(dormant)
    }
}

// ============================================================================
// Driver
// ============================================================================

/// Payload of the idle-hibernation check timer.
const HIBERNATE_TICK: &str = "$dreamvm_gen_hibernate";
/// Payload of the receive-timeout timer.
const TIMEOUT_TICK: &str = "$dreamvm_gen_timeout";

enum Slot<S, D> {
    Active(S),
    Dormant(D),
    Gone,
}

enum PendingApply<S> {
    Call(
        ImportResume<S, CallReply<S>>,
        &'static BeamModuleImportDeclaration,
    ),
    Action(
        ImportResume<S, Action<S>>,
        &'static BeamModuleImportDeclaration,
    ),
}

/// A fired timer of this server's own.
enum Tick {
    Hibernate,
    Timeout,
    /// The tick of a timer cancelled after it fired.
    Stale,
}

enum Message {
    Call(Call),
    Cast(EtfTerm),
    System(ReplyTo, EtfTerm),
    Exit { from: Pid, reason: EtfTerm },
    Info(EtfTerm),
}

pub(crate) struct RawGenServerHome<G: GenServer, H: HibernationMode<G::State>> {
    owner: CoreResourceOwner,
    _owner_down: SharedOwnerDownGuard,
    slot: Slot<G::State, H::Dormant>,
    raw_pid: RawWord,
    node: Node,
    parent: RawWord,
    hibernate_after: HibernateAfter,
    last_activity: Instant,
    /// Active monitors by kernel reference id: the reference `monitor`
    /// returned and the monitored process.
    monitors: HashMap<u64, (Ref, RawWord)>,
    /// Monitors removed while active since the scheduler last took them.
    flushed_monitors: Vec<u64>,
    pending_apply: Option<PendingApply<G::State>>,
    /// Arguments of the apply the last step requested.
    apply_arguments: ImportArgPack,
    /// A continuation to run before the next message, one per step.
    pending_continue: Option<EtfTerm>,
    /// The receive timeout to re-arm after a system message.
    timeout_ms: Option<u64>,
    /// The armed receive timeout. Its tick arrives as `{timeout, Ref, Tick}` with this
    /// timer's own reference, so only a tick of the armed timer is a timeout; it is
    /// cancelled when the timeout is superseded or cleared.
    timeout_timer: Option<Ref>,
    /// The armed idle-hibernation check, identified like `timeout_timer`, cancelled on
    /// drop or when dormant so idle checks never pile up.
    hibernate_timer: Option<Ref>,
    /// Timers cancelled after they fired, whose tick is still on its way to the
    /// mailbox. The tick is dropped on arrival rather than handed to `handle_info`.
    stale_ticks: Vec<Ref>,
    suspended: bool,
    /// What [`GenServer::trap_exit`] answered once at start.
    trap_exit: bool,
    /// Replies this step sent, which the scheduler delivers as this process's sends.
    sent: TurnSends,
    _marker: PhantomData<G>,
}

impl<G: GenServer, H: HibernationMode<G::State>> RawGenServerHome<G, H> {
    /// Runs `G::init` for `seat` and builds its home; `parent` is the linked starter.
    pub(crate) fn start(
        node: &Node,
        seat: ServiceSeat,
        args: EtfTerm,
        hibernate_after: HibernateAfter,
        parent: Option<RawWord>,
    ) -> Result<Self, crate::sdk::SpawnError> {
        let init_owner = seat.owner.clone();
        let (state, init_timeout, pending_continue) =
            dreamvm_resources::core_resource::with_core_resource_owner(init_owner, || {
                let state = G::init(args).map_err(|reason| crate::sdk::SpawnError::InitFailed {
                    reason: owned_term(&node.core.inner, &reason),
                })?;
                let init_timeout = G::init_timeout(&state);
                let pending_continue = G::init_continue(&state);
                Ok((state, init_timeout, pending_continue))
            })?;
        let mut home = Self {
            owner: seat.owner,
            _owner_down: seat.owner_down,
            slot: Slot::Active(state),
            raw_pid: seat.raw_pid,
            node: node.clone(),
            parent: parent.unwrap_or(seat.raw_pid),
            hibernate_after,
            last_activity: Instant::now(),
            monitors: HashMap::new(),
            flushed_monitors: Vec::new(),
            pending_apply: None,
            apply_arguments: ImportArgPack::empty(),
            pending_continue,
            timeout_ms: None,
            timeout_timer: None,
            hibernate_timer: None,
            stale_ticks: Vec::new(),
            suspended: false,
            trap_exit: G::trap_exit(),
            sent: TurnSends::default(),
            _marker: PhantomData,
        };
        if home.pending_continue.is_none()
            && let Timeout::After { after_ms } = init_timeout
            && let Err(msg) = home.arm_timeout(after_ms)
        {
            let reason = Self::timer_worker_spawn_reason(&msg);
            return Err(crate::sdk::SpawnError::InitFailed {
                reason: owned_term(&node.core.inner, &reason),
            });
        }
        home.arm_hibernate_check();
        Ok(home)
    }

    fn inner(&self) -> &CoreNodeInner {
        &self.node.core.inner
    }

    fn timer_worker_spawn_reason(msg: &str) -> EtfTerm {
        EtfTerm::Tuple(vec![
            EtfTerm::Atom(Atom::known("timer_worker_spawn")),
            EtfTerm::Binary(msg.as_bytes().to_vec()),
        ])
    }

    fn arm_timeout(&mut self, after_ms: u64) -> Result<(), String> {
        self.cancel_timeout();
        self.timeout_ms = Some(after_ms);
        self.timeout_timer = self.arm_tick(TIMEOUT_TICK, Duration::from_millis(after_ms))?;
        Ok(())
    }

    /// Arms a timer that delivers `{timeout, TimerRef, Tick}` to this process, or
    /// nothing once the VM has stopped.
    fn arm_tick(&self, tick: &str, after: Duration) -> Result<Option<Ref>, String> {
        let inner = &self.node.core.inner;
        let payload = term_to_slab(inner, &EtfTerm::Atom(Atom::known(tick)))
            .map_err(|err| err.to_string())?;
        match inner
            .timers
            .arm_for_host(FiberDest::RawPid(self.raw_pid), after, payload, true)
        {
            Ok(timer) => Ok(Some(timer)),
            Err(crate::core_host::homes::HostTimerError::Stopped)
                if inner.stopped.load(std::sync::atomic::Ordering::Acquire) =>
            {
                Ok(None)
            }
            Err(err) => Err(err.to_string()),
        }
    }

    /// Cancels one of this server's timers. A timer that already fired has put its tick
    /// in flight, which the mailbox must drop when it arrives.
    fn cancel_tick(&mut self, timer: Ref) {
        if let Ok(None) = self.node.core.inner.timers.cancel_timer(&timer) {
            self.stale_ticks.push(timer);
        }
    }

    fn cancel_timeout(&mut self) {
        self.timeout_ms = None;
        if let Some(timer) = self.timeout_timer.take() {
            self.cancel_tick(timer);
        }
    }

    fn cancel_hibernate_timer(&mut self) {
        if let Some(timer) = self.hibernate_timer.take() {
            self.cancel_tick(timer);
        }
    }

    fn arm_hibernate_check(&mut self) {
        if !H::ENABLED || !matches!(self.slot, Slot::Active(_)) || self.hibernate_timer.is_some() {
            return;
        }
        if let HibernateAfter::After(idle) = self.hibernate_after {
            let remaining = idle.saturating_sub(self.last_activity.elapsed());
            if let Ok(timer) = self.arm_tick(HIBERNATE_TICK, remaining) {
                self.hibernate_timer = timer;
            }
        }
    }

    fn take_state(&mut self) -> Result<G::State, EtfTerm> {
        match std::mem::replace(&mut self.slot, Slot::Gone) {
            Slot::Active(state) => Ok(state),
            Slot::Dormant(dormant) => H::resume(dormant),
            Slot::Gone => Err(EtfTerm::Atom(Atom::known("normal"))),
        }
    }

    fn hibernate(&mut self, state: G::State) {
        self.slot = if H::ENABLED {
            self.cancel_hibernate_timer();
            Slot::Dormant(H::hibernate(state))
        } else {
            Slot::Active(state)
        };
    }

    /// Runs `f` with a callback context, turning a panic into `{rust_panic, Message}`.
    fn callback<R>(&mut self, f: impl FnOnce(&mut Context<'_>) -> R) -> Result<R, ServiceTurnStep> {
        let mut ctx = Context {
            raw_pid: self.raw_pid,
            owner: &self.owner,
            node: &self.node,
            monitors: &mut self.monitors,
            sent: &mut self.sent,
            flushed_monitors: &mut self.flushed_monitors,
        };
        catch_unwind(AssertUnwindSafe(|| f(&mut ctx))).map_err(|incident| {
            let reason = EtfTerm::Tuple(vec![
                EtfTerm::Atom(Atom::known("rust_panic")),
                EtfTerm::Binary(panic_message(incident).into_bytes()),
            ]);
            self.exit_step(&reason)
        })
    }

    fn exit_step(&self, reason: &EtfTerm) -> ServiceTurnStep {
        if matches!(reason, EtfTerm::Atom(a) if a.as_str() == "normal") {
            return ServiceTurnStep::stop_atom(ATOM_NORMAL);
        }
        match term_to_detached(self.inner(), reason) {
            Ok(reason) => ServiceTurnStep::Stop { reason },
            Err(_) => ServiceTurnStep::stop_atom(self.inner().atoms.intern("system_limit")),
        }
    }

    /// `gen_server:reply/2` from this service's turn.
    fn reply(&mut self, from: ReplyTo, value: &EtfTerm) {
        let _ = from.reply_in_turn(self.raw_pid, value, &mut self.sent);
    }

    /// Sends a callback's reply and keeps `state`, or stops the server with
    /// `system_limit` when the reply is not a term this VM can build, as
    /// [`Self::exit_step`] does for such an exit reason.
    fn reply_then(
        &mut self,
        from: ReplyTo,
        value: &EtfTerm,
        state: G::State,
    ) -> Result<G::State, ServiceTurnStep> {
        match from.reply_in_turn(self.raw_pid, value, &mut self.sent) {
            Err(ReplyError::TermConversion(_)) => {
                let reason = EtfTerm::Atom(Atom::known("system_limit"));
                Err(self.stop(&reason, state))
            }
            Ok(()) | Err(ReplyError::VmStopped) => Ok(state),
        }
    }

    fn stop(&mut self, reason: &EtfTerm, state: G::State) -> ServiceTurnStep {
        match self.callback(|ctx| G::terminate(reason, state, ctx)) {
            Ok(()) => self.exit_step(reason),
            Err(panicked) => panicked,
        }
    }

    fn after_callback(&mut self, state: G::State, after_ms: Option<u64>) -> ServiceTurnStep {
        self.last_activity = Instant::now();
        match after_ms {
            Some(after_ms) => {
                if let Err(msg) = self.arm_timeout(after_ms) {
                    let reason = Self::timer_worker_spawn_reason(&msg);
                    return self.stop(&reason, state);
                }
            }
            None => self.cancel_timeout(),
        }
        self.slot = Slot::Active(state);
        self.arm_hibernate_check();
        ServiceTurnStep::YieldMore
    }

    fn apply_call_reply(&mut self, reply: CallReply<G::State>) -> ServiceTurnStep {
        match reply {
            CallReply::Reply { from, reply, state } => match self.reply_then(from, &reply, state) {
                Ok(state) => self.after_callback(state, None),
                Err(stopped) => stopped,
            },
            CallReply::ReplyTimeout {
                from,
                reply,
                state,
                after_ms,
            } => match self.reply_then(from, &reply, state) {
                Ok(state) => self.after_callback(state, Some(after_ms)),
                Err(stopped) => stopped,
            },
            CallReply::ReplyHibernate { from, reply, state } => {
                match self.reply_then(from, &reply, state) {
                    Ok(state) => {
                        self.cancel_timeout();
                        self.hibernate(state);
                        ServiceTurnStep::YieldMore
                    }
                    Err(stopped) => stopped,
                }
            }
            CallReply::NoReply { state } => self.after_callback(state, None),
            CallReply::NoReplyTimeout { state, after_ms } => {
                self.after_callback(state, Some(after_ms))
            }
            CallReply::StopWithReply {
                from,
                reply,
                reason,
                state,
            } => {
                // OTP's `try terminate(...) after reply(...)` ordering: terminate
                // runs once; a terminate panic stays the exit reason, and a reply
                // the VM cannot build otherwise makes it `system_limit`.
                let terminated = self.callback(|ctx| G::terminate(&reason, state, ctx));
                let replied = from.reply_in_turn(self.raw_pid, &reply, &mut self.sent);
                match (terminated, replied) {
                    (Err(panicked), _) => panicked,
                    (Ok(()), Err(ReplyError::TermConversion(_))) => {
                        self.exit_step(&EtfTerm::Atom(Atom::known("system_limit")))
                    }
                    (Ok(()), _) => self.exit_step(&reason),
                }
            }
            CallReply::Stop { reason, state } => self.stop(&reason, state),
            CallReply::Import(apply) => {
                let Apply {
                    state,
                    registration,
                    arguments,
                    resume,
                } = apply;
                self.slot = Slot::Active(state);
                self.pending_apply = Some(PendingApply::Call(resume, registration));
                self.apply_arguments = arguments;
                apply_step(registration)
            }
        }
    }

    fn apply_action(&mut self, action: Action<G::State>) -> ServiceTurnStep {
        match action {
            Action::Continue { state } => self.after_callback(state, None),
            Action::ContinueTimeout { state, after_ms } => {
                self.after_callback(state, Some(after_ms))
            }
            Action::Hibernate { state } => {
                self.cancel_timeout();
                self.hibernate(state);
                ServiceTurnStep::YieldMore
            }
            // The continuation runs before the next message, in a step of its own.
            Action::ContinueWith {
                state,
                continue_term,
            } => {
                self.last_activity = Instant::now();
                self.slot = Slot::Active(state);
                self.pending_continue = Some(continue_term);
                ServiceTurnStep::YieldMore
            }
            Action::Stop { reason, state } => self.stop(&reason, state),
            Action::Import(apply) => {
                let Apply {
                    state,
                    registration,
                    arguments,
                    resume,
                } = apply;
                self.slot = Slot::Active(state);
                self.pending_apply = Some(PendingApply::Action(resume, registration));
                self.apply_arguments = arguments;
                apply_step(registration)
            }
        }
    }

    fn dispatch(&mut self, message: Message) -> ServiceTurnStep {
        let state = match self.take_state() {
            Ok(state) => state,
            Err(reason) => return self.exit_step(&reason),
        };
        match message {
            Message::Call(call) => match self.callback(|ctx| G::handle_call(state, call, ctx)) {
                Ok(reply) => self.apply_call_reply(reply),
                Err(panicked) => panicked,
            },
            Message::Cast(cast) => match self.callback(|ctx| G::handle_cast(state, cast, ctx)) {
                Ok(action) => self.apply_action(action),
                Err(panicked) => panicked,
            },
            Message::Exit { from, reason } if self.is_parent(&from) => self.stop(&reason, state),
            Message::Exit { from, reason } => {
                let info = EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("EXIT")),
                    EtfTerm::Pid(from),
                    reason,
                ]);
                match self.callback(|ctx| G::handle_info(state, info, ctx)) {
                    Ok(action) => self.apply_action(action),
                    Err(panicked) => panicked,
                }
            }
            Message::Info(info) => match self.callback(|ctx| G::handle_info(state, info, ctx)) {
                Ok(action) => self.apply_action(action),
                Err(panicked) => panicked,
            },
            Message::System(from, request) => self.system(state, from, request),
        }
    }

    fn is_parent(&self, pid: &Pid) -> bool {
        erly_pid_to_local_raw_word(
            pid,
            self.inner().node_atom.as_str(),
            self.inner().creation(),
        ) == Some(self.parent)
            && self.parent != self.raw_pid
    }

    /// `sys:handle_system_msg/6` for a gen_server: the callback first, then the defaults.
    fn system(&mut self, state: G::State, from: ReplyTo, request: EtfTerm) -> ServiceTurnStep {
        let message = dreamvm_core_actor::substrate::classify_system_message(request.clone());
        let reply = match self.callback(|ctx| G::handle_sys(state, &message, ctx)) {
            Ok(reply) => reply,
            Err(panicked) => return panicked,
        };
        let (state, answered) = match reply {
            SysReply::Reply { reply_term, state } => {
                self.reply(from, &reply_term);
                (state, None)
            }
            SysReply::Ignore { state } => (state, Some(from)),
        };
        let atom = |name: &str| EtfTerm::Atom(Atom::known(name));
        match message {
            SystemMessage::Suspend => {
                self.suspended = true;
                if let Some(from) = answered {
                    self.reply(from, &atom("ok"));
                }
            }
            SystemMessage::Resume => {
                self.suspended = false;
                if let Some(from) = answered {
                    self.reply(from, &atom("ok"));
                }
            }
            SystemMessage::GetStatus => {
                if let Some(from) = answered {
                    let status = self.status();
                    self.reply(from, &status);
                }
            }
            SystemMessage::GetState => {
                if let Some(from) = answered {
                    self.reply(
                        from,
                        &EtfTerm::Tuple(vec![atom("ok"), atom("opaque_rust_state")]),
                    );
                }
            }
            SystemMessage::ReplaceState(_) => {
                if let Some(from) = answered {
                    self.reply(
                        from,
                        &EtfTerm::Tuple(vec![
                            atom("error"),
                            EtfTerm::Tuple(vec![
                                atom("callback_failed"),
                                EtfTerm::Tuple(vec![
                                    atom("gen_server"),
                                    atom("system_replace_state"),
                                ]),
                                EtfTerm::Tuple(vec![atom("error"), atom("notsup")]),
                            ]),
                        ]),
                    );
                }
            }
            SystemMessage::ChangeCode { .. } if self.suspended => {
                if let Some(from) = answered {
                    self.reply(from, &atom("ok"));
                }
            }
            SystemMessage::Debug(_) => {
                if let Some(from) = answered {
                    self.reply(from, &atom("unknown_debug"));
                }
            }
            // `sys.erl` answers `ok` before `system_terminate`, whoever gives the answer.
            SystemMessage::Terminate { reason } => {
                if let Some(from) = answered {
                    self.reply(from, &atom("ok"));
                }
                return self.stop(&reason, state);
            }
            _ => {
                if let Some(from) = answered {
                    self.reply(
                        from,
                        &EtfTerm::Tuple(vec![
                            atom("error"),
                            EtfTerm::Tuple(vec![atom("unknown_system_msg"), request]),
                        ]),
                    );
                }
            }
        }
        // `system_continue` re-enters the loop with the same timeout only when running.
        if !self.suspended
            && let Some(after_ms) = self.timeout_ms
            && let Err(msg) = self.arm_timeout(after_ms)
        {
            let reason = Self::timer_worker_spawn_reason(&msg);
            return self.stop(&reason, state);
        }
        self.slot = Slot::Active(state);
        self.arm_hibernate_check();
        ServiceTurnStep::YieldMore
    }

    /// The `sys:get_status/1` answer (`sys.erl` `do_get_status`, gen_server `format_status/2`).
    fn status(&self) -> EtfTerm {
        let inner = self.inner();
        let atom = |name: &str| EtfTerm::Atom(Atom::known(name));
        let sys_state = atom(if self.suspended {
            "suspended"
        } else {
            "running"
        });
        let parent = EtfTerm::Pid(inner.raw_to_erly_pid(self.parent));
        let name = inner
            .dir
            .registered_name_of(self.raw_pid)
            .and_then(|id| inner.atoms.resolve(id))
            .unwrap_or_else(|| inner.raw_to_erly_pid(self.raw_pid).to_string());
        let header = charlist(&format!("Status for generic server {name}"));
        let data = EtfTerm::List {
            elements: vec![
                EtfTerm::Tuple(vec![charlist("Status"), sys_state.clone()]),
                EtfTerm::Tuple(vec![charlist("Parent"), parent.clone()]),
                EtfTerm::Tuple(vec![charlist("Logged events"), EtfTerm::Nil]),
            ],
            tail: Box::new(EtfTerm::Nil),
        };
        let misc = EtfTerm::List {
            elements: vec![
                EtfTerm::Tuple(vec![atom("header"), header]),
                EtfTerm::Tuple(vec![atom("data"), data]),
            ],
            tail: Box::new(EtfTerm::Nil),
        };
        EtfTerm::Tuple(vec![
            atom("status"),
            EtfTerm::Pid(inner.raw_to_erly_pid(self.raw_pid)),
            EtfTerm::Tuple(vec![atom("module"), atom("gen_server")]),
            EtfTerm::List {
                elements: vec![EtfTerm::Nil, sys_state, parent, EtfTerm::Nil, misc],
                tail: Box::new(EtfTerm::Nil),
            },
        ])
    }

    /// Which of this server's own timers `term` is the tick of, consuming that timer.
    /// Anything else, including a lookalike from another process, is an ordinary
    /// message.
    fn internal_tick(&mut self, term: &EtfTerm) -> Option<Tick> {
        let EtfTerm::Tuple(elems) = term else {
            return None;
        };
        let [
            EtfTerm::Atom(tag),
            EtfTerm::Reference(timer),
            EtfTerm::Atom(tick),
        ] = elems.as_slice()
        else {
            return None;
        };
        if tag.as_str() != "timeout" {
            return None;
        }
        if let Some(at) = self.stale_ticks.iter().position(|stale| stale == timer) {
            self.stale_ticks.swap_remove(at);
            return Some(Tick::Stale);
        }
        match tick.as_str() {
            TIMEOUT_TICK
                if self.timeout_timer.as_ref() == Some(timer)
                    && matches!(self.node.core.inner.timers.read_timer(timer), Ok(None)) =>
            {
                self.timeout_timer = None;
                Some(Tick::Timeout)
            }
            HIBERNATE_TICK
                if self.hibernate_timer.as_ref() == Some(timer)
                    && matches!(self.node.core.inner.timers.read_timer(timer), Ok(None)) =>
            {
                self.hibernate_timer = None;
                Some(Tick::Hibernate)
            }
            _ => None,
        }
    }

    /// Classifies one mailbox message; `None` for an internal tick to drop.
    fn classify(&mut self, heap: &mut RegionOwner, msg: RawWord, gen_call: u32) -> Option<Message> {
        let inner = Arc::clone(&self.node.core.inner);
        let term = term_from_heap(heap, &inner, msg).ok()?;
        if let Some(tick) = self.internal_tick(&term) {
            match tick {
                Tick::Hibernate => {
                    if self.last_activity.elapsed()
                        >= match self.hibernate_after {
                            HibernateAfter::After(idle) => idle,
                            HibernateAfter::Never => Duration::MAX,
                        }
                    {
                        // Only working state hibernates; a dormant slot stays as it is.
                        match std::mem::replace(&mut self.slot, Slot::Gone) {
                            Slot::Active(state) => self.hibernate(state),
                            other => self.slot = other,
                        }
                    } else {
                        self.arm_hibernate_check();
                    }
                }
                Tick::Timeout if !self.suspended => {
                    self.cancel_timeout();
                    return Some(Message::Info(EtfTerm::Atom(Atom::known("timeout"))));
                }
                Tick::Timeout | Tick::Stale => {}
            }
            return None;
        }
        let system = inner.atoms.intern("system");
        if let Some((tag_atom, from, request)) = call_parts(heap, &inner, msg, gen_call, system) {
            let request = term_from_heap(heap, &inner, request).ok()?;
            let from = from.into_reply_to(heap, &self.node);
            return Some(if tag_atom == system {
                Message::System(from, request)
            } else {
                Message::Call(Call { request, from })
            });
        }
        if let EtfTerm::Tuple(elems) = &term {
            match elems.as_slice() {
                [EtfTerm::Atom(tag), cast] if tag.as_str() == "$gen_cast" => {
                    return Some(Message::Cast(cast.clone()));
                }
                [EtfTerm::Atom(tag), EtfTerm::Pid(from), reason]
                    if self.trap_exit && tag.as_str() == "EXIT" =>
                {
                    return Some(Message::Exit {
                        from: from.clone(),
                        reason: reason.clone(),
                    });
                }
                // A delivered `DOWN` ends its monitor.
                [EtfTerm::Atom(tag), EtfTerm::Reference(mref), _, _, _]
                    if tag.as_str() == "DOWN" =>
                {
                    if let Some(id) = crate::core_host::homes::local_erl_ref_id(mref)
                        && self
                            .monitors
                            .get(&id)
                            .is_some_and(|(minted, _)| minted == mref)
                    {
                        self.monitors.remove(&id);
                    }
                }
                _ => {}
            }
        }
        Some(Message::Info(term))
    }

    /// Runs the pending continuation, if any: one `handle_continue` per step.
    fn run_pending_continue(&mut self) -> Option<ServiceTurnStep> {
        let continue_term = self.pending_continue.take()?;
        let state = match self.take_state() {
            Ok(state) => state,
            Err(reason) => return Some(self.exit_step(&reason)),
        };
        Some(
            match self.callback(|ctx| G::handle_continue(state, continue_term, ctx)) {
                Ok(next) => self.apply_action(next),
                Err(panicked) => panicked,
            },
        )
    }

    /// Places a requested apply's arguments on the process heap.
    fn finish_step(
        &mut self,
        heap: &mut RegionOwner,
        mut step: ServiceTurnStep,
    ) -> ServiceTurnStep {
        while let ServiceTurnStep::ApplyBeam {
            mod_name,
            fun_name,
            catch_exceptions,
            ..
        } = step
        {
            let pack = std::mem::take(&mut self.apply_arguments);
            let Err(error) = pack.check_vm(self.inner().vm_id) else {
                let Some(args) = pack.materialize_onto(heap) else {
                    return ServiceTurnStep::stop_atom(self.inner().atoms.intern("system_limit"));
                };
                return ServiceTurnStep::ApplyBeam {
                    mod_name,
                    fun_name,
                    args,
                    catch_exceptions,
                };
            };
            let pending = self
                .pending_apply
                .take()
                .expect("an apply step has a continuation");
            let state = match self.take_state() {
                Ok(state) => state,
                Err(reason) => return self.exit_step(&reason),
            };
            step = self.resume_import(pending, state, Err(error));
        }
        step
    }

    fn resume_import(
        &mut self,
        pending: PendingApply<G::State>,
        state: G::State,
        reply: Result<ImportReply, ImportError>,
    ) -> ServiceTurnStep {
        match pending {
            PendingApply::Call(resume, _) => match self.callback(|ctx| resume(state, reply, ctx)) {
                Ok(next) => self.apply_call_reply(next),
                Err(panicked) => panicked,
            },
            PendingApply::Action(resume, _) => match self.callback(|ctx| resume(state, reply, ctx))
            {
                Ok(next) => self.apply_action(next),
                Err(panicked) => panicked,
            },
        }
    }

    fn handle(&mut self, heap: &mut RegionOwner, msg: RawWord, gen_call: u32) -> ServiceTurnStep {
        let Some(message) = self.classify(heap, msg, gen_call) else {
            return ServiceTurnStep::YieldMore;
        };
        // A suspended server still takes system messages and its parent's
        // `EXIT` (`sys.erl` `suspend_loop/6`); other messages stay in `Actor::mailbox`
        // via `accepts_message`.
        let parent_exit = matches!(&message, Message::Exit { from, .. } if self.is_parent(from));
        if self.suspended && !matches!(message, Message::System(..)) && !parent_exit {
            return ServiceTurnStep::YieldMore;
        }
        if !matches!(message, Message::System(..)) {
            self.cancel_timeout();
        }
        self.dispatch(message)
    }
}

/// A server that ends releases the host timers of its receive timeout and idle hibernation.
impl<G: GenServer, H: HibernationMode<G::State>> Drop for RawGenServerHome<G, H> {
    fn drop(&mut self) {
        if let Some(timer) = self.timeout_timer.take() {
            let _ = self.node.core.inner.timers.cancel_timer(&timer);
        }
        self.cancel_hibernate_timer();
    }
}

impl<G: GenServer, H: HibernationMode<G::State>> ServiceHomeObj for RawGenServerHome<G, H> {
    fn has_pending_work(&self) -> bool {
        self.pending_continue.is_some()
    }

    fn step_pending(
        &mut self,
        _self_pid: RawWord,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> Option<ServiceTurnStep> {
        self.pending_continue.as_ref()?;
        let owner = self.owner.clone();
        Some(dreamvm_resources::core_resource::with_core_resource_owner(
            owner,
            || {
                let step = self
                    .run_pending_continue()
                    .expect("a continuation is pending");
                let step = self.finish_step(heap, step);
                self.sent.flush(outbound, alias_outbound);
                step
            },
        ))
    }

    fn accepts_message(&self, heap: &RegionOwner, msg: RawWord) -> bool {
        if !self.suspended {
            return true;
        }
        let inner = &self.node.core.inner;
        let system = inner.atoms.intern("system");
        let exit = inner.atoms.intern("EXIT");
        let parent = (self.trap_exit && self.parent != self.raw_pid).then_some(self.parent);
        dreamvm_core_actor::is_sys_or_parent_exit_word(heap, msg, parent, system, exit)
    }

    fn take_flushed_monitors(&mut self) -> Vec<u64> {
        core::mem::take(&mut self.flushed_monitors)
    }

    fn take_send_names(&mut self) -> Vec<(usize, u32)> {
        self.sent.take_names()
    }

    fn step_message(
        &mut self,
        _self_pid: RawWord,
        msg: RawWord,
        atom_gen_call: u32,
        _atom_gen_cast: u32,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep {
        let owner = self.owner.clone();
        dreamvm_resources::core_resource::with_core_resource_owner(owner, || {
            let step = self.handle(heap, msg, atom_gen_call);
            let step = self.finish_step(heap, step);
            self.sent.flush(outbound, alias_outbound);
            step
        })
    }

    fn resume_after_apply(
        &mut self,
        _self_pid: RawWord,
        outcome: BoundaryOutcome,
        heap: &mut RegionOwner,
        outbound: &mut Vec<(RawWord, DetachedTerm)>,
        alias_outbound: &mut Vec<(u64, DetachedTerm)>,
    ) -> ServiceTurnStep {
        let owner = self.owner.clone();
        dreamvm_resources::core_resource::with_core_resource_owner(owner, || {
            let Some(pending) = self.pending_apply.take() else {
                return ServiceTurnStep::YieldMore;
            };
            let state = match self.take_state() {
                Ok(state) => state,
                Err(reason) => return self.exit_step(&reason),
            };
            let inner = Arc::clone(&self.node.core.inner);
            let registration = match &pending {
                PendingApply::Call(_, registration) | PendingApply::Action(_, registration) => {
                    *registration
                }
            };
            let reply = import_reply(heap, &inner, registration, outcome);
            let step = self.resume_import(pending, state, reply);
            let step = self.finish_step(heap, step);
            self.sent.flush(outbound, alias_outbound);
            step
        })
    }

    fn trap_exit(&self) -> bool {
        self.trap_exit
    }
}

/// An apply request; [`RawGenServerHome::finish_step`] places its arguments
/// on the process heap.
fn apply_step(registration: &'static BeamModuleImportDeclaration) -> ServiceTurnStep {
    ServiceTurnStep::ApplyBeam {
        mod_name: registration.module.to_owned(),
        fun_name: registration.function.to_owned(),
        args: Vec::new(),
        catch_exceptions: true,
    }
}

/// Whether `registration`'s target resolves to loaded code or a BIF of the VM.
/// An export stub, such as one a loaded module's own call creates, does not.
fn import_target_callable(
    inner: &CoreNodeInner,
    registration: &BeamModuleImportDeclaration,
) -> bool {
    let (Some(module), Some(function), Ok(arity)) = (
        inner.atoms.lookup(registration.module),
        inner.atoms.lookup(registration.function),
        u8::try_from(registration.arity),
    ) else {
        return false;
    };
    #[cfg(feature = "beam-core")]
    let exported = inner
        .current_code_server()
        .is_some_and(|cs| cs.resolve_export(module, function, arity).is_some());
    #[cfg(not(feature = "beam-core"))]
    let exported = false;
    exported
        || dreamvm_core_bif::registry::CoreBifRegistry::resolve_atoms(
            &inner.atoms,
            module,
            function,
            arity,
        )
        .is_some()
}

pub(crate) fn import_reply(
    heap: &mut RegionOwner,
    inner: &CoreNodeInner,
    registration: &'static BeamModuleImportDeclaration,
    outcome: BoundaryOutcome,
) -> Result<ImportReply, ImportError> {
    match outcome {
        BoundaryOutcome::Returned(word) => {
            let slab = heap
                .with_heap_mut(|h| DetachedTermSlab::from_heap(h, word).ok())
                .and_then(|(slab, _)| slab)
                .ok_or(ImportError::VmStopped)?;
            Ok(ImportReply {
                slab,
                atoms: Arc::clone(&inner.atoms),
                resources: Some(Arc::clone(&inner.resources)),
                nodes: Some(Arc::clone(&inner.nodes)),
                local_node: inner.node_atom.clone(),
                creation: inner.creation(),
            })
        }
        BoundaryOutcome::Caught { class, reason, .. } => {
            let class = class
                .as_atom()
                .and_then(|id| inner.atoms.resolve(id))
                .unwrap_or_else(|| "error".to_owned());
            let reason_atom = reason.as_atom().and_then(|id| inner.atoms.resolve(id));
            // Only a target that is not callable is this import's `undef`; one
            // raised after entering the target is that call's exception.
            if class == "error"
                && reason_atom.as_deref() == Some("undef")
                && !import_target_callable(inner, registration)
            {
                Err(ImportError::Undef {
                    module: registration.module.to_owned(),
                    function: registration.function.to_owned(),
                    arity: registration.arity,
                })
            } else {
                let det = DetachedTerm::from_owner(heap, reason);
                Err(ImportError::Raised(BeamException::new(
                    ExceptionClass::from_class_str(&class),
                    inner.owned_term(&det),
                )))
            }
        }
    }
}

// ============================================================================
// Message shapes
// ============================================================================

/// `{Tag, From, Request}` with `Tag` `'$gen_call'` or `system` and `From = {Pid, ReplyTag}`.
/// Its words point into the message, so it lives only for the turn; the
/// [`ReplyTo`] it becomes keeps nothing from the message heap.
struct CallFrom {
    client: RawWord,
    alias: Option<u64>,
    tag: RawWord,
}

impl CallFrom {
    fn into_reply_to(self, heap: &mut RegionOwner, node: &Node) -> ReplyTo {
        let inner = &node.core.inner;
        let client_pid = if self.client.as_pid().is_some() {
            inner.raw_to_erly_pid(self.client)
        } else {
            match term_from_heap(heap, inner, self.client) {
                Ok(EtfTerm::Pid(ref pid)) => pid.clone(),
                _ => Pid::new(inner.node_atom.clone(), 0, 0, inner.creation()),
            }
        };
        ReplyTo {
            // A caller on another node has a boxed pid that does not outlive
            // the turn; its reply goes by `client_pid`.
            client: if self.client.as_pid().is_some() {
                self.client
            } else {
                RawWord::nil()
            },
            client_pid,
            alias: self.alias,
            tag: DetachedTerm::from_owner(heap, self.tag),
            node: node.clone(),
        }
    }
}

/// `{system, From, Request}` from `sys`: the reply handle and the request.
/// Typed services answer `sys` through this and raw's reply path.
pub(crate) fn system_request(
    heap: &mut RegionOwner,
    node: &Node,
    msg: RawWord,
) -> Option<(ReplyTo, EtfTerm)> {
    let inner = &node.core.inner;
    let system = inner.atoms.intern("system");
    let (_, from, request) = call_parts(heap, inner, msg, system, system)?;
    let request = term_from_heap(heap, inner, request).ok()?;
    Some((from.into_reply_to(heap, node), request))
}

fn call_parts(
    heap: &RegionOwner,
    inner: &CoreNodeInner,
    msg: RawWord,
    gen_call: u32,
    system: u32,
) -> Option<(u32, CallFrom, RawWord)> {
    if msg.tag() != TAG_TUPLE {
        return None;
    }
    let alias = inner.atoms.intern("alias");
    heap.with_turn_read(msg, |read, bw| {
        let words = read.space_slice(msg.0);
        let idx = msg.ptr_index();
        let header = words.get(idx)?.0;
        if (header & HDR_SUBTAG_MASK) != HDR_TUPLE || RawWord::header_payload(header) != 3 {
            return None;
        }
        let tag_atom = words.get(idx + 1)?.as_atom()?;
        if tag_atom != gen_call && tag_atom != system {
            return None;
        }
        let from = read.tuple_element_1based(bw, 2)?;
        let client = read.tuple_element_1based(from, 1)?;
        let tag = read.tuple_element_1based(from, 2)?;
        let request = read.tuple_element_1based(bw, 3)?;
        Some((
            tag_atom,
            CallFrom {
                client: client.raw(),
                alias: reply_alias(read, tag, alias),
                tag: tag.raw(),
            },
            request.raw(),
        ))
    })
    .flatten()
}

/// The reference id of a bare `Mref` tag or an `[alias | Mref]` tag.
fn reply_alias<'turn>(
    read: &dreamvm_core_heap::TurnRead<'_, 'turn>,
    tag: dreamvm_core_word::BrandWord<'turn>,
    alias_atom: u32,
) -> Option<u64> {
    let local_ref = |word: dreamvm_core_word::BrandWord<'turn>| {
        let raw = word.raw();
        if raw.tag() != TAG_BOXED {
            return None;
        }
        let words = read.space_slice(raw.0);
        let idx = raw.ptr_index();
        dreamvm_core_word::decode_vm_local_ref_id(words.get(idx)?.0, words.get(idx + 1)?.0)
    };
    if let Some(id) = local_ref(tag) {
        return Some(id);
    }
    let (head, tail) = read.as_cons(tag)?;
    if head.as_atom() != Some(alias_atom) {
        return None;
    }
    let candidate = read.as_cons(tail).map_or(tail, |(head, _)| head);
    local_ref(candidate)
}

// ============================================================================
// Term conversion (Zero-Wire Direct Heap Codec)
// ============================================================================

pub(crate) fn term_from_heap(
    heap: &RegionOwner,
    inner: &CoreNodeInner,
    word: RawWord,
) -> Result<EtfTerm, TermConversionError> {
    inner
        .decode_on(heap, word)
        .map_err(|e| TermConversionError(e.to_string()))
}

pub(crate) fn term_into_heap(
    heap: &mut RegionOwner,
    inner: &CoreNodeInner,
    term: &EtfTerm,
) -> Result<RawWord, TermConversionError> {
    inner
        .encode_on(term, heap)
        .map_err(|e| TermConversionError(e.to_string()))
}

fn term_to_detached(
    inner: &CoreNodeInner,
    term: &EtfTerm,
) -> Result<DetachedTerm, TermConversionError> {
    let mut temp = RegionOwner::with_capacity(64, 16);
    let word = term_into_heap(&mut temp, inner, term)?;
    Ok(DetachedTerm::from_owner(&mut temp, word))
}

pub(crate) fn term_to_slab(
    inner: &CoreNodeInner,
    term: &EtfTerm,
) -> Result<DetachedTermSlab, TermConversionError> {
    let mut temp = RegionOwner::with_capacity(64, 16);
    let word = term_into_heap(&mut temp, inner, term)?;
    temp.with_heap_mut(|h| DetachedTermSlab::from_heap(h, word).ok())
        .and_then(|(slab, _)| slab)
        .ok_or_else(|| TermConversionError("term does not detach".to_owned()))
}

/// `term` as an [`OwnedTerm`](dreamvm_nif::core_codec::OwnedTerm) bound to this VM; a term
/// that cannot be built becomes `badarg`.
pub(crate) fn owned_term(
    inner: &CoreNodeInner,
    term: &EtfTerm,
) -> dreamvm_nif::core_codec::OwnedTerm {
    use dreamvm_nif::core_codec::OwnedTerm;
    term_to_slab(inner, term).map_or_else(
        |_| OwnedTerm::from_atom(Atom::known("badarg")),
        |slab| {
            OwnedTerm::from_vm_slab(
                slab,
                Arc::clone(&inner.atoms),
                Some(Arc::clone(&inner.resources)),
                Some(Arc::clone(&inner.nodes)),
                inner.node_atom.clone(),
                inner.creation(),
            )
        },
    )
}

fn alloc_tuple(heap: &mut RegionOwner, elems: &[RawWord]) -> RawWord {
    heap.reserve_young(elems.len() + 1);
    let idx = heap.young_top;
    heap.young[idx] = RawWord::tuple_header(elems.len());
    heap.young[idx + 1..idx + 1 + elems.len()].copy_from_slice(elems);
    heap.young_top = idx + 1 + elems.len();
    RawWord::direct(TAG_TUPLE, dreamvm_core_word::SPACE_YOUNG, idx)
}

fn charlist(text: &str) -> EtfTerm {
    EtfTerm::List {
        elements: text
            .chars()
            .map(|c| integer_term(u64::from(u32::from(c))))
            .collect(),
        tail: Box::new(EtfTerm::Nil),
    }
}

fn integer_term(value: u64) -> EtfTerm {
    match u8::try_from(value) {
        Ok(small) => EtfTerm::SmallInteger(small),
        Err(_) => match i32::try_from(value) {
            Ok(int) => EtfTerm::Integer(int),
            Err(_) => {
                let bytes = value.to_le_bytes();
                let used = bytes.iter().rposition(|&b| b != 0).map_or(1, |i| i + 1);
                EtfTerm::BigInt(erly_etf::BigInt {
                    sign: erly_etf::Sign::Positive,
                    digits: bytes[..used].to_vec(),
                })
            }
        },
    }
}

#[cfg(test)]
mod timeout_timer_tests {
    use std::time::Duration;

    use super::*;
    use crate::sdk::{ServiceSpec, Vm, VmConfig};

    /// `arm` replies and arms a long receive timeout; anything else replies.
    struct Arming;

    impl GenServer for Arming {
        type State = ();

        fn init(_args: EtfTerm) -> Result<(), EtfTerm> {
            Ok(())
        }

        fn handle_call(state: (), call: Call, _context: &mut Context<'_>) -> CallReply<()> {
            let reply = EtfTerm::Atom(Atom::known("ok"));
            match &call.request {
                EtfTerm::Atom(a) if a.as_str() == "arm" => call.reply_timeout(reply, state, 60_000),
                // A map with a repeated key is not a term the VM can build.
                EtfTerm::Atom(a) if a.as_str() == "unbuildable" => call.reply(unbuildable(), state),
                _ => call.reply(reply, state),
            }
        }

        fn handle_cast(state: (), _message: EtfTerm, _context: &mut Context<'_>) -> Action<()> {
            Action::Continue { state }
        }

        fn handle_info(state: (), _message: EtfTerm, _context: &mut Context<'_>) -> Action<()> {
            Action::Continue { state }
        }
    }

    /// A map with a repeated key, which the VM cannot build.
    fn unbuildable() -> EtfTerm {
        let key = EtfTerm::Atom(Atom::known("k"));
        EtfTerm::Map(vec![(key.clone(), EtfTerm::Nil), (key, EtfTerm::Nil)])
    }

    /// How many times [`StopsUnbuildable`]'s `terminate` ran. Only one test
    /// starts that server, so the count is its own even when tests share a
    /// process.
    static STOP_TERMINATES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    /// Answers every call by stopping with a reply the VM cannot build.
    struct StopsUnbuildable;

    impl GenServer for StopsUnbuildable {
        type State = ();

        fn init(_args: EtfTerm) -> Result<(), EtfTerm> {
            Ok(())
        }

        fn handle_call(state: (), call: Call, _context: &mut Context<'_>) -> CallReply<()> {
            call.stop(unbuildable(), EtfTerm::Atom(Atom::known("normal")), state)
        }

        fn handle_cast(state: (), _message: EtfTerm, _context: &mut Context<'_>) -> Action<()> {
            Action::Continue { state }
        }

        fn handle_info(state: (), _message: EtfTerm, _context: &mut Context<'_>) -> Action<()> {
            Action::Continue { state }
        }

        fn terminate(_reason: &EtfTerm, _state: (), _context: &mut Context<'_>) {
            STOP_TERMINATES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// A request that is just an atom.
    struct Ask(&'static str);

    impl dreamvm_nif::core_codec::BeamEncode for Ask {
        fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
            &self,
            sink: &mut S,
        ) -> Result<RawWord, dreamvm_nif::core_codec::CoreEncodeError> {
            Atom::known(self.0).encode_beam(sink)
        }
    }

    impl dreamvm_nif::Request for Ask {
        type Reply = Atom;
    }

    /// A message that clears the receive timeout also cancels its host timer.
    #[test]
    fn a_cleared_receive_timeout_releases_its_timer() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let service = vm
            .node()
            .spawn_service_blocking(ServiceSpec::gen_server::<Arming>(EtfTerm::Nil))
            .expect("raw service starts");
        let timers = &vm.node().core.inner.timers;
        let ask = |what| {
            service
                .call_blocking(Ask(what), Duration::from_secs(5))
                .expect("call")
        };
        ask("arm");
        assert_eq!(timers.armed_count(), 1, "the receive timeout is armed");
        ask("arm");
        assert_eq!(timers.armed_count(), 1, "re-arming replaces the timer");
        ask("plain");
        assert_eq!(timers.armed_count(), 0, "a cleared timeout keeps no timer");
        let _ = vm.stop_blocking();
    }

    /// A stop whose reply the VM cannot build runs `terminate` once and
    /// exits with `system_limit`.
    #[test]
    fn an_unbuildable_stop_reply_terminates_once_with_system_limit() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let service = vm
            .node()
            .spawn_service_blocking(ServiceSpec::gen_server::<StopsUnbuildable>(EtfTerm::Nil))
            .expect("raw service starts");
        let answer = service.call_blocking(Ask("stop"), Duration::from_secs(5));
        assert!(
            matches!(&answer, Err(crate::sdk::CallError::ServerDown(reason))
                if reason.as_atom() == Some(Atom::known("system_limit"))),
            "{answer:?}"
        );
        assert_eq!(STOP_TERMINATES.load(std::sync::atomic::Ordering::SeqCst), 1);
        let _ = vm.stop_blocking();
    }

    /// A server that ends with a receive timeout armed releases its timer.
    #[test]
    fn a_stopped_raw_server_releases_its_receive_timer() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let service = vm
            .node()
            .spawn_service_blocking(ServiceSpec::gen_server::<Arming>(EtfTerm::Nil))
            .expect("raw service starts");
        let timers = &vm.node().core.inner.timers;
        let _ = service
            .call_blocking(Ask("arm"), Duration::from_secs(5))
            .expect("call");
        assert_eq!(timers.armed_count(), 1);
        assert!(service.exit("kill"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while timers.armed_count() != 0 {
            assert!(Instant::now() < deadline, "the timer is released");
            std::thread::sleep(Duration::from_millis(1));
        }
        let _ = vm.stop_blocking();
    }

    /// The victim `DownWatcher` monitors and then kills.
    static DOWN_VICTIM: std::sync::OnceLock<crate::sdk::ProcessHandle> = std::sync::OnceLock::new();
    /// One more than how many monitors `DownWatcher` still held at its `DOWN`.
    static MONITORS_AT_DOWN: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    /// On `go`, monitors and kills the victim; records its monitors at `DOWN`.
    struct DownWatcher;

    impl GenServer for DownWatcher {
        type State = ();

        fn init(_args: EtfTerm) -> Result<(), EtfTerm> {
            Ok(())
        }

        fn handle_call(state: (), call: Call, context: &mut Context<'_>) -> CallReply<()> {
            let victim = DOWN_VICTIM.get().expect("victim set");
            context.monitor(&victim.pid()).expect("monitor");
            assert!(victim.exit("kill"), "the victim is alive");
            call.reply(EtfTerm::Atom(Atom::known("ok")), state)
        }

        fn handle_cast(state: (), _message: EtfTerm, _context: &mut Context<'_>) -> Action<()> {
            Action::Continue { state }
        }

        fn handle_info(state: (), message: EtfTerm, context: &mut Context<'_>) -> Action<()> {
            if matches!(&message, EtfTerm::Tuple(elems)
                if matches!(elems.first(), Some(EtfTerm::Atom(a)) if a.as_str() == "DOWN"))
            {
                MONITORS_AT_DOWN.store(
                    context.monitors.len() + 1,
                    std::sync::atomic::Ordering::SeqCst,
                );
            }
            Action::Continue { state }
        }
    }

    /// A delivered `DOWN` ends its monitor: the server no longer holds it.
    #[test]
    fn a_delivered_down_ends_its_monitor() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let victim = vm
            .node()
            .spawn_process_blocking(crate::sdk::ProcessSpec::thread(|mut ctx| {
                ctx.ready();
                let _ = ctx.recv::<dreamvm_nif::core_codec::OwnedTerm>();
                Ok(())
            }))
            .expect("victim starts");
        assert!(DOWN_VICTIM.set(victim).is_ok(), "one victim");
        let service = vm
            .node()
            .spawn_service_blocking(ServiceSpec::gen_server::<DownWatcher>(EtfTerm::Nil))
            .expect("raw service starts");
        let _ = service
            .call_blocking(Ask("go"), Duration::from_secs(5))
            .expect("go");
        let deadline = Instant::now() + Duration::from_secs(5);
        while MONITORS_AT_DOWN.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the DOWN arrives");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            MONITORS_AT_DOWN.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "no monitor is held once its DOWN is delivered"
        );
        let _ = vm.stop_blocking();
    }

    /// Records what reaches `handle_info`, and answers `take` with that record.
    struct Recorder;

    impl GenServer for Recorder {
        type State = Vec<&'static str>;

        fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
            Ok(Vec::new())
        }

        fn handle_call(
            state: Self::State,
            call: Call,
            context: &mut Context<'_>,
        ) -> CallReply<Self::State> {
            let ok = EtfTerm::Atom(Atom::known("ok"));
            let atom = |name: &str| EtfTerm::Atom(Atom::known(name));
            match &call.request {
                EtfTerm::Atom(a) if a.as_str() == "arm" => call.reply_timeout(ok, state, 60_000),
                EtfTerm::Atom(a) if a.as_str() == "arm_short" => call.reply_timeout(ok, state, 30),
                EtfTerm::Atom(a) if a.as_str() == "nap" => call.reply_hibernate(ok, state),
                EtfTerm::Atom(a) if a.as_str() == "forge" => {
                    // Everything another process could send that looks like a tick.
                    let me = EtfTerm::Pid(context.pid());
                    context
                        .start_timer(&me, &atom(TIMEOUT_TICK), 0)
                        .expect("timer");
                    context
                        .start_timer(&me, &atom(HIBERNATE_TICK), 0)
                        .expect("timer");
                    context.send_self(&atom(HIBERNATE_TICK)).expect("send");
                    context
                        .send_self(&EtfTerm::Tuple(vec![atom(TIMEOUT_TICK), EtfTerm::Nil]))
                        .expect("send");
                    call.reply(ok, state)
                }
                EtfTerm::Atom(a) if a.as_str() == "take" => {
                    let mut seen = state.clone();
                    seen.sort_unstable();
                    let seen = Atom::from_utf8(seen.join(",").as_bytes()).expect("atom");
                    call.reply(EtfTerm::Atom(seen), state)
                }
                _ => call.reply(ok, state),
            }
        }

        fn handle_cast(
            state: Self::State,
            _message: EtfTerm,
            _context: &mut Context<'_>,
        ) -> Action<Self::State> {
            Action::Continue { state }
        }

        fn handle_info(
            mut state: Self::State,
            message: EtfTerm,
            _context: &mut Context<'_>,
        ) -> Action<Self::State> {
            state.push(match &message {
                EtfTerm::Atom(a) if a.as_str() == "timeout" => "timeout",
                EtfTerm::Atom(a) if a.as_str() == HIBERNATE_TICK => "bare_hibernate",
                EtfTerm::Tuple(elems) if elems.len() == 2 => "pair_timeout",
                EtfTerm::Tuple(elems)
                    if matches!(elems.last(), Some(EtfTerm::Atom(a)) if a.as_str() == TIMEOUT_TICK) =>
                {
                    "timer_timeout"
                }
                EtfTerm::Tuple(_) => "timer_hibernate",
                _ => "other",
            });
            Action::Continue { state }
        }
    }

    impl Hibernate for Recorder {
        type Dormant = Vec<&'static str>;

        fn hibernate(state: Self::State) -> Self::Dormant {
            state
        }

        fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm> {
            Ok(dormant)
        }
    }

    /// Starts a [`Recorder`] that would hibernate after an hour idle.
    fn start_recorder(vm: &Vm) -> crate::sdk::ProcessHandle {
        vm.node()
            .spawn_service_blocking(
                ServiceSpec::gen_server_builder::<Recorder>(EtfTerm::Nil)
                    .hibernate(HibernateAfter::After(Duration::from_secs(3600)))
                    .build(),
            )
            .expect("raw service starts")
    }

    /// Calls `service` with `what` until its answer satisfies `done`.
    fn ask_until(
        service: &crate::sdk::ProcessHandle,
        what: &'static str,
        done: impl Fn(&str) -> bool,
    ) -> String {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let answer = service
                .call_blocking(Ask(what), Duration::from_secs(5))
                .expect("call");
            if done(answer.as_str()) {
                return answer.as_str().to_owned();
            }
            assert!(Instant::now() < deadline, "no expected answer: {answer:?}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Another process cannot drive the timer controls: a message shaped like a
    /// tick is an ordinary message, and no timer is armed or lost by it.
    #[test]
    fn a_message_shaped_like_a_timer_tick_is_an_ordinary_message() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let service = start_recorder(&vm);
        let timers = &vm.node().core.inner.timers;
        assert_eq!(timers.armed_count(), 1, "the hibernation check is armed");
        let _ = ask_until(&service, "forge", |_| true);
        let seen = ask_until(&service, "take", |seen| seen.split(',').count() == 4);
        assert_eq!(
            seen,
            "bare_hibernate,pair_timeout,timer_hibernate,timer_timeout"
        );
        assert_eq!(
            timers.armed_count(),
            1,
            "the lookalikes neither armed nor released a timer"
        );
        let _ = vm.stop_blocking();
    }

    /// The receive timeout reaches `handle_info` once, for the armed timer.
    #[test]
    fn an_armed_receive_timeout_fires_once() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let service = start_recorder(&vm);
        let timers = &vm.node().core.inner.timers;
        let _ = ask_until(&service, "arm_short", |_| true);
        // Any message would clear the timeout, so wait on the timer alone.
        let deadline = Instant::now() + Duration::from_secs(5);
        while timers.armed_count() != 1 {
            assert!(Instant::now() < deadline, "the timeout fires");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(ask_until(&service, "take", |_| true), "timeout");
        let _ = vm.stop_blocking();
    }

    /// Hibernating cancels the idle check, and waking re-arms exactly one.
    #[test]
    fn hibernating_cancels_the_idle_check_and_waking_arms_one() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let service = start_recorder(&vm);
        let timers = &vm.node().core.inner.timers;
        let _ = ask_until(&service, "nap", |_| true);
        assert_eq!(timers.armed_count(), 0, "a dormant server arms no check");
        let _ = ask_until(&service, "plain", |_| true);
        assert_eq!(timers.armed_count(), 1, "waking arms one check");
        let _ = vm.stop_blocking();
    }

    /// A reply the VM cannot build stops the server with `system_limit`
    /// instead of leaving its caller without an answer.
    #[test]
    fn an_unbuildable_reply_stops_the_server_with_system_limit() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let service = vm
            .node()
            .spawn_service_blocking(ServiceSpec::gen_server::<Arming>(EtfTerm::Nil))
            .expect("raw service starts");
        let answer = service.call_blocking(Ask("unbuildable"), Duration::from_secs(5));
        assert!(
            matches!(&answer, Err(crate::sdk::CallError::ServerDown(reason))
                if reason.as_atom() == Some(Atom::known("system_limit"))),
            "{answer:?}"
        );
        let _ = vm.stop_blocking();
    }
}

#[cfg(test)]
mod send_tests {
    use std::time::Duration;

    use super::*;
    use crate::sdk::{ServiceSpec, Vm, VmConfig};

    /// Answers each call with how `Context::send` to the named destination went.
    struct Sender;

    impl GenServer for Sender {
        type State = ();

        fn init(_args: EtfTerm) -> Result<(), EtfTerm> {
            Ok(())
        }

        fn handle_call(state: (), call: Call, context: &mut Context<'_>) -> CallReply<()> {
            let destination = match &call.request {
                EtfTerm::Atom(a) if a.as_str() == "to_unregistered_name" => {
                    EtfTerm::Atom(Atom::known("nobody_is_registered_as_this"))
                }
                _ => EtfTerm::Pid(context.pid()),
            };
            let outcome = match context.send(&destination, &EtfTerm::Nil) {
                Ok(()) => "ok",
                Err(EffectError::NotRegistered(_)) => "not_registered",
                Err(_) => "other_error",
            };
            call.reply(EtfTerm::Atom(Atom::known(outcome)), state)
        }

        fn handle_cast(state: (), _message: EtfTerm, _context: &mut Context<'_>) -> Action<()> {
            Action::Continue { state }
        }

        fn handle_info(state: (), _message: EtfTerm, _context: &mut Context<'_>) -> Action<()> {
            Action::Continue { state }
        }
    }

    struct Ask(&'static str);

    impl dreamvm_nif::core_codec::BeamEncode for Ask {
        fn encode_beam<S: dreamvm_nif::core_codec::TermSink>(
            &self,
            sink: &mut S,
        ) -> Result<RawWord, dreamvm_nif::core_codec::CoreEncodeError> {
            Atom::known(self.0).encode_beam(sink)
        }
    }

    impl dreamvm_nif::Request for Ask {
        type Reply = Atom;
    }

    /// OTP raises `badarg` for `Name ! Message` when nothing is registered as
    /// `Name`; only a send to a dead pid drops the message silently.
    #[test]
    fn a_send_to_an_unregistered_name_is_an_error_not_a_silent_drop() {
        let vm = Vm::start_blocking(VmConfig::new().native_only()).expect("VM boots");
        let service = vm
            .node()
            .spawn_service_blocking(ServiceSpec::gen_server::<Sender>(EtfTerm::Nil))
            .expect("raw service starts");
        let ask = |what| {
            service
                .call_blocking(Ask(what), Duration::from_secs(5))
                .expect("call")
        };
        assert_eq!(ask("to_unregistered_name").as_str(), "not_registered");
        assert_eq!(ask("to_own_pid").as_str(), "ok");
    }
}
