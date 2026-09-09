//! Raw ETF callbacks for Rust services hosted by DREAM.
//!
//! This is the escape hatch below [`TypedGenServer`](crate::TypedGenServer).
//! Calls carry an owned reply capability, so a service can answer immediately
//! or move the capability to another task without knowing how OTP encoded the
//! caller's reply tag.
//!
//! Timeout actions use integer milliseconds, matching OTP's raw callback
//! contract and the erly action types re-exported here. The typed service API
//! uses Rust [`std::time::Duration`] values instead.

use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
#[cfg(test)]
use dreamvm_node_substrate::HostOpSender;
use dreamvm_node_substrate::{HostMonitorTarget, HostOp, SendDest, SubstrateError};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::{SelectedHostSendSource, SelectedNativeTimerDestination};
use dreamvm_process::PidGenerator;
use dreamvm_term::{
    OffHeapTerm, Pid as DreamPid, Ref as DreamRef, Term as DreamTerm, next_ref_counter,
    ref_counter_words,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Pid, Pid as ErlPid};
use tokio::runtime::Handle;

use crate::RuntimeHostEffects;

pub use erly_genserver_core::{
    CastReply, ContinueReply, InfoReply, SysReply, SystemMessage, Timeout,
};

/// VM effects available while a raw service callback is running.
///
/// The context belongs to one callback invocation. It cannot be cloned, sent
/// to another thread, or retained in service state. Each successful method
/// queues an effect on the service's ordered VM lane and returns immediately.
/// The scheduler applies queued effects asynchronously and may do so before
/// the callback returns; effects queued through this context retain their
/// enqueue order.
///
/// Destinations use ordinary ETF process addresses: a pid, a registered-name
/// atom, or `{Name, Node}`. Timers are local to the service's VM and therefore
/// accept only a local pid or registered name.
///
/// The compiler prevents moving a callback context into detached work:
///
/// ```compile_fail
/// use dreamvm_host_runtime::raw_gen_server::Context;
/// fn require_send<T: Send>() {}
/// require_send::<Context<'static>>();
/// ```
///
/// Nor can shared references cross thread boundaries:
///
/// ```compile_fail
/// use dreamvm_host_runtime::raw_gen_server::Context;
/// fn require_sync<T: Sync>() {}
/// require_sync::<Context<'static>>();
/// ```
///
/// It is deliberately non-cloneable as well:
///
/// ```compile_fail
/// use dreamvm_host_runtime::raw_gen_server::Context;
/// fn require_clone<T: Clone>() {}
/// require_clone::<Context<'static>>();
/// ```
pub struct Context<'a> {
    host_op_tx: &'a RuntimeHostEffects,
    atom_table: &'a Arc<AtomTable>,
    service_pid: &'a DreamPid,
    #[cfg(feature = "beam")]
    runtime: &'a Handle,
    #[cfg(feature = "beam")]
    blocking_pool: &'a Arc<dreamvm_resources::blocking_pool::BlockingPoolAccounting>,
    #[cfg(feature = "beam")]
    lifetime: &'a tokio::sync::watch::Sender<()>,
    #[cfg(feature = "beam")]
    os_monitor: &'a dreamvm_resources::os_monitor::OsMonitorState,
    _callback_scope: PhantomData<Rc<()>>,
}

impl std::fmt::Debug for Context<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("self_pid", self.service_pid)
            .finish_non_exhaustive()
    }
}

impl<'a> Context<'a> {
    pub(crate) fn new(router: &'a ReplyRouter) -> Self {
        Self {
            host_op_tx: &router.host_op_tx,
            atom_table: &router.atom_table,
            service_pid: router
                .service_pid
                .as_ref()
                .expect("raw callback context is bound before callbacks run"),
            #[cfg(feature = "beam")]
            runtime: &router.runtime,
            #[cfg(feature = "beam")]
            blocking_pool: &router.blocking_pool,
            #[cfg(feature = "beam")]
            lifetime: &router.lifetime,
            #[cfg(feature = "beam")]
            os_monitor: &router.os_monitor,
            _callback_scope: PhantomData,
        }
    }

    /// This service's BEAM pid.
    pub fn self_pid(&self) -> Pid {
        self.service_pid.to_erly()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn os_monitor_state(&self) -> &dreamvm_resources::os_monitor::OsMonitorState {
        self.os_monitor
    }

    #[cfg(feature = "beam")]
    fn spawn_blocking_owned<T, OP, C>(
        &self,
        service: &'static str,
        op: OP,
        complete: C,
    ) -> Result<(), dreamvm_resources::native_trap::BlockingSubmitError>
    where
        T: Send + 'static,
        OP: FnOnce(dreamvm_resources::cancel::CancelToken) -> T + Send + 'static,
        C: FnOnce(Option<T>) + Send + 'static,
    {
        let cancel = dreamvm_resources::cancel::CancelToken::new();
        let task = dreamvm_resources::native_trap::submit_blocking_with(
            Some(Arc::clone(self.blocking_pool)),
            cancel.clone(),
            op,
        )?;
        let mut lifetime = self.lifetime.subscribe();
        let exit_route = self.host_op_tx.auxiliary_exit_route(self.service_pid);
        crate::supervise::spawn_supervised(self.runtime, service, Some(exit_route), async move {
            let _cancel_on_drop = dreamvm_resources::cancel::CancelOnDrop::new(cancel);
            tokio::select! {
                biased;
                _ = lifetime.changed() => {}
                result = task => complete(result),
            }
        });
        Ok(())
    }

    /// Run bounded blocking work and return its plain-data result as a message
    /// to this service. Dropping the service cancels unfinished work.
    #[cfg(feature = "beam")]
    pub(crate) fn spawn_blocking_message<T, OP, B>(
        &self,
        service: &'static str,
        op: OP,
        build: B,
    ) -> Result<(), dreamvm_resources::native_trap::BlockingSubmitError>
    where
        T: Send + 'static,
        OP: FnOnce(dreamvm_resources::cancel::CancelToken) -> T + Send + 'static,
        B: FnOnce(Option<T>) -> EtfTerm + Send + 'static,
    {
        let host_op_tx = self.host_op_tx.clone();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let atom_table = Arc::clone(self.atom_table);
        let service_pid = self.service_pid.clone();
        self.spawn_blocking_owned(service, op, move |result| {
            let message = build(result);
            #[cfg(feature = "term-heap-kernel-migration")]
            if let Ok(source) = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
                &message,
                host_op_tx.identity_domain(),
            ) {
                let _ = host_op_tx.send_selected_host_source(
                    service_pid.clone(),
                    SendDest::LocalPid(service_pid),
                    source,
                );
            }
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let message = dreamvm_etf::etf_to_dream_in_domain(
                    &message,
                    &atom_table,
                    host_op_tx.identity_domain(),
                    None,
                )
                .expect("internal blocking completion is ETF-compatible");
                let _ = host_op_tx.send(HostOp::Send {
                    from: service_pid.clone(),
                    dest: SendDest::LocalPid(service_pid),
                    msg: OffHeapTerm::detach(&message),
                });
            }
        })
    }

    /// Run bounded blocking work and answer an already validated raw call.
    /// Dropping the service cancels unfinished work.
    #[cfg(feature = "beam")]
    pub(crate) fn spawn_blocking_reply<T, OP, B>(
        &self,
        service: &'static str,
        reply_to: ReplyTo,
        op: OP,
        build: B,
    ) -> Result<(), dreamvm_resources::native_trap::BlockingSubmitError>
    where
        T: Send + 'static,
        OP: FnOnce(dreamvm_resources::cancel::CancelToken) -> T + Send + 'static,
        B: FnOnce(Option<T>) -> EtfTerm + Send + 'static,
    {
        let cancel = dreamvm_resources::cancel::CancelToken::new();
        let task = match dreamvm_resources::native_trap::submit_blocking_with(
            Some(Arc::clone(self.blocking_pool)),
            cancel.clone(),
            op,
        ) {
            Ok(task) => task,
            Err(error) => {
                let _ = reply_to.reply(build(None));
                return Err(error);
            }
        };
        let mut lifetime = self.lifetime.subscribe();
        let exit_route = self.host_op_tx.auxiliary_exit_route(self.service_pid);
        crate::supervise::spawn_supervised(self.runtime, service, Some(exit_route), async move {
            let _cancel_on_drop = dreamvm_resources::cancel::CancelOnDrop::new(cancel);
            tokio::select! {
                biased;
                _ = lifetime.changed() => {}
                result = task => {
                    let _ = reply_to.reply(build(result));
                }
            }
        });
        Ok(())
    }

    /// Queue an ETF message to a pid or registered name.
    ///
    /// The send has ordinary BEAM `!` semantics: a dead pid silently drops the
    /// message. A successful return means the VM accepted the effect, not that
    /// the recipient consumed it.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError::InvalidDestination`] for a value that is not a
    /// pid, atom, or `{Name, Node}` pair, [`EffectError::TermConversion`] when
    /// the message cannot be represented by DREAM, or
    /// [`EffectError::VmStopped`] after the VM closes its effect lane.
    pub fn send(&mut self, destination: EtfTerm, message: EtfTerm) -> Result<(), EffectError> {
        let dest = send_destination(
            &destination,
            self.host_op_tx.identity_domain(),
            &self.host_op_tx.live_node(),
        )
        .ok_or_else(|| EffectError::InvalidDestination(destination.clone()))?;
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            return self.queue_selected_send(dest, &message);
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let message = dreamvm_etf::etf_to_dream_in_domain(
                &message,
                self.atom_table,
                self.host_op_tx.identity_domain(),
                None,
            )
            .map_err(|error| EffectError::TermConversion(error.into()))?;
            self.queue(HostOp::Send {
                from: self.service_pid.clone(),
                dest,
                msg: OffHeapTerm::detach(&message),
            })
        }
    }

    /// Queue an ETF message back to this service.
    ///
    /// This is shorthand for [`send`](Self::send) with [`self_pid`](Self::self_pid).
    ///
    /// # Errors
    ///
    /// Returns [`EffectError::TermConversion`] when `message` cannot be
    /// represented by DREAM, or [`EffectError::VmStopped`] after the VM
    /// closes its effect lane.
    pub fn send_self(&mut self, message: EtfTerm) -> Result<(), EffectError> {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            return self
                .queue_selected_send(SendDest::LocalPid(self.service_pid.clone()), &message);
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let message = dreamvm_etf::etf_to_dream_in_domain(
                &message,
                self.atom_table,
                self.host_op_tx.identity_domain(),
                None,
            )
            .map_err(|error| EffectError::TermConversion(error.into()))?;
            self.queue(HostOp::Send {
                from: self.service_pid.clone(),
                dest: SendDest::LocalPid(self.service_pid.clone()),
                msg: OffHeapTerm::detach(&message),
            })
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn queue_selected_send(&self, dest: SendDest, message: &EtfTerm) -> Result<(), EffectError> {
        let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
            message,
            self.host_op_tx.identity_domain(),
        )
        .map_err(|error| EffectError::TermConversion(error.into()))?;
        self.host_op_tx
            .send_selected_host_source(self.service_pid.clone(), dest, source)
            .map_err(|source| {
                drop(source);
                EffectError::VmStopped
            })
    }

    /// Queue a one-shot timer that sends `{timeout, Ref, Message}`.
    ///
    /// `after_ms` uses the same millisecond clock as OTP's raw timer APIs. The
    /// returned reference is valid as soon as the arm is queued. Calling
    /// [`cancel_timer`](Self::cancel_timer) later in the same callback orders
    /// the cancellation after the arm.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError::InvalidTimerDestination`] when `destination` is
    /// not a local pid or registered-name atom, [`EffectError::TermConversion`]
    /// when `message` cannot be represented by DREAM, or
    /// [`EffectError::VmStopped`] after the VM closes its effect lane.
    pub fn start_timer(
        &mut self,
        destination: EtfTerm,
        after_ms: u64,
        message: EtfTerm,
    ) -> Result<DreamRef, EffectError> {
        self.arm_timer(destination, after_ms, message, true)
    }

    /// Queue a one-shot timer that sends the bare ETF message.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError::InvalidTimerDestination`] when `destination` is
    /// not a local pid or registered-name atom, [`EffectError::TermConversion`]
    /// when `message` cannot be represented by DREAM, or
    /// [`EffectError::VmStopped`] after the VM closes its effect lane.
    pub fn send_after(
        &mut self,
        destination: EtfTerm,
        after_ms: u64,
        message: EtfTerm,
    ) -> Result<DreamRef, EffectError> {
        self.arm_timer(destination, after_ms, message, false)
    }

    /// Queue cancellation of a timer created by this VM.
    ///
    /// Cancellation is idempotent and enqueue-only. It does not wait for the
    /// scheduler to report whether the timer was still active.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError::ForeignTimer`] when the handle belongs to a
    /// different VM, or [`EffectError::VmStopped`] when the VM has stopped.
    pub fn cancel_timer(&mut self, timer: &DreamRef) -> Result<(), EffectError> {
        if timer
            .local_parts(self.host_op_tx.identity_domain())
            .is_none()
        {
            return Err(EffectError::ForeignTimer(timer.clone()));
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.queue(HostOp::CancelNativeTimer {
            ref_: timer.clone(),
            ack: None,
        })?;
        #[cfg(feature = "term-heap-kernel-migration")]
        self.host_op_tx
            .send_selected_native_timer_access(self.service_pid.clone(), timer.clone(), true, None)
            .map_err(|_| EffectError::VmStopped)?;
        Ok(())
    }

    /// Queue a node-wide scan for the live process using the most memory.
    ///
    /// The result arrives in this service's mailbox as `{Tag, {Pid, Bytes}}`.
    /// If the VM's process snapshot is empty, the second element is
    /// `undefined`. The scan never blocks the callback waiting for scheduler
    /// owners. This narrow effect is private to DREAM's monitoring service.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub(crate) fn request_largest_process_memory(
        &mut self,
        tag: EtfTerm,
    ) -> Result<(), EffectError> {
        let tag = dreamvm_etf::etf_to_dream_in_domain(
            &tag,
            self.atom_table,
            self.host_op_tx.identity_domain(),
            None,
        )
        .map_err(|error| EffectError::TermConversion(error.into()))?;
        self.queue(HostOp::LargestProcessMemory {
            requester: self.service_pid.clone(),
            tag: OffHeapTerm::detach(&tag),
        })
    }

    /// Monitor a process and return the reference carried by its later `DOWN`.
    ///
    /// The reference is valid once the effect is queued. A missing target is
    /// reported asynchronously by an ordinary five-element `DOWN` tuple with
    /// reason `noproc`; a disconnected remote node uses `noconnection`.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError::RemoteUnsupported`] when an unnamed VM has no
    /// distribution carrier, or [`EffectError::VmStopped`] when the VM closes
    /// its effect lane.
    ///
    /// # Panics
    ///
    /// Panics if minting the monitor reference fails. The words passed to
    /// `mint_ref` come from `ref_counter_words(next_ref_counter())`, which
    /// always produces a shape the identity domain accepts (the low word
    /// fits in 18 bits, the high word clears the marker bits the domain
    /// checks), so this only fires if the identity domain has already shut
    /// down when the reference is minted.
    pub fn monitor(&mut self, target: Pid) -> Result<DreamRef, EffectError> {
        let target = self
            .host_op_tx
            .identity_domain()
            .classify_pid(target, None)
            .map_err(|_| EffectError::RemoteUnsupported)?;
        if !crate::gen_server_host::callback_can_route_pid(
            self.host_op_tx,
            self.service_pid,
            &target,
        ) {
            return Err(EffectError::RemoteUnsupported);
        }
        let reference = self
            .host_op_tx
            .identity_domain()
            .mint_ref(ref_counter_words(next_ref_counter()))
            .expect("fresh callback monitor ref uses valid words");
        self.queue(HostOp::Monitor {
            from: self.service_pid.clone(),
            target: HostMonitorTarget::Pid(target),
            ref_: reference.clone(),
            deferred: false,
            ack: None,
        })?;
        Ok(reference)
    }

    /// Stop a monitor owned by this service.
    ///
    /// This is an idempotent, enqueue-only command. It does not report whether
    /// the monitor was active and does not flush a `DOWN` tuple already in the
    /// mailbox. Ownership is decided by this service's monitor set; a
    /// reference created by another process or VM is not present there and is
    /// therefore a no-op.
    ///
    /// # Errors
    ///
    /// Returns [`EffectError::VmStopped`] after the VM closes its effect
    /// lane.
    pub fn demonitor(&mut self, monitor: &DreamRef) -> Result<(), EffectError> {
        self.queue(HostOp::Demonitor {
            from: self.service_pid.clone(),
            ref_: monitor.clone(),
            ack: None,
        })
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn arm_timer(
        &mut self,
        destination: EtfTerm,
        after_ms: u64,
        message: EtfTerm,
        wrapped: bool,
    ) -> Result<DreamRef, EffectError> {
        let dest = timer_destination(&destination, self.host_op_tx.identity_domain())
            .ok_or_else(|| EffectError::InvalidTimerDestination(destination.clone()))?;
        let message = dreamvm_etf::etf_to_dream_in_domain(
            &message,
            self.atom_table,
            self.host_op_tx.identity_domain(),
            None,
        )
        .map_err(|error| EffectError::TermConversion(error.into()))?;
        let reference = self
            .host_op_tx
            .identity_domain()
            .mint_ref(ref_counter_words(next_ref_counter()))
            .expect("fresh callback timer ref uses valid words");
        self.queue(HostOp::ArmNativeTimer {
            ref_: reference.clone(),
            dest: OffHeapTerm::detach(&dest),
            after_ms,
            msg: OffHeapTerm::detach(&message),
            wrapped,
            deferred: false,
            ack: None,
        })?;
        Ok(reference)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn arm_timer(
        &mut self,
        destination: EtfTerm,
        after_ms: u64,
        message: EtfTerm,
        wrapped: bool,
    ) -> Result<DreamRef, EffectError> {
        let destination = timer_destination(&destination, self.host_op_tx.identity_domain())
            .ok_or_else(|| EffectError::InvalidTimerDestination(destination.clone()))?;
        let source = SelectedHostSendSource::from_etf(&message, self.host_op_tx.identity_domain())
            .map_err(|error| EffectError::TermConversion(error.into()))?;
        let reference = self
            .host_op_tx
            .identity_domain()
            .mint_ref(ref_counter_words(next_ref_counter()))
            .expect("fresh callback timer ref uses valid words");
        self.host_op_tx
            .send_selected_native_timer_source(
                self.service_pid.clone(),
                reference.clone(),
                destination,
                after_ms,
                source,
                wrapped,
                false,
                None,
            )
            .map_err(|source| {
                crate::retire_selected_host_send_source(source);
                EffectError::VmStopped
            })?;
        Ok(reference)
    }

    fn queue(&self, operation: HostOp) -> Result<(), EffectError> {
        self.host_op_tx
            .send(operation)
            .map_err(|_| EffectError::VmStopped)
    }
}

/// Why a raw callback effect could not be queued.
#[derive(Debug, thiserror::Error)]
pub enum EffectError {
    /// The ETF message could not be represented by DREAM.
    #[error("message term could not be converted for this VM: {0}")]
    TermConversion(#[source] TermConversionError),
    /// A send destination was not a pid, atom, or `{Name, Node}` pair.
    #[error("invalid process destination: {0:?}")]
    InvalidDestination(EtfTerm),
    /// A timer destination was not a local pid or registered-name atom.
    #[error("timer destination must be a local pid or registered name: {0:?}")]
    InvalidTimerDestination(EtfTerm),
    /// A timer handle belongs to a different VM identity domain.
    #[error("timer handle belongs to a different VM: {0:?}")]
    ForeignTimer(DreamRef),
    /// This VM has no distribution carrier for the remote monitor.
    #[error("this VM cannot monitor a remote process")]
    RemoteUnsupported,
    /// The VM has stopped accepting service effects.
    #[error("VM stopped before the effect could be queued")]
    VmStopped,
}

fn send_destination(
    destination: &EtfTerm,
    identity_domain: &dreamvm_term::VmIdentityDomain,
    local_node: &erly_symbols::NodeName,
) -> Option<SendDest> {
    match destination {
        EtfTerm::Pid(pid) => {
            let pid = identity_domain.classify_pid(pid.clone(), None).ok()?;
            if pid.local_parts(identity_domain).is_some() {
                Some(SendDest::LocalPid(pid))
            } else {
                Some(SendDest::RemotePid(pid))
            }
        }
        EtfTerm::Atom(name) => Some(SendDest::LocalName(name.clone())),
        EtfTerm::Tuple(elements) if elements.len() == 2 => {
            let (EtfTerm::Atom(name), EtfTerm::Atom(node)) = (&elements[0], &elements[1]) else {
                return None;
            };
            let node = erly_symbols::NodeName::parse(node.as_str()).ok()?;
            if &node == local_node {
                Some(SendDest::LocalName(name.clone()))
            } else {
                Some(SendDest::RemoteName {
                    node: node.clone(),
                    name: name.clone(),
                })
            }
        }
        _ => None,
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn timer_destination(
    destination: &EtfTerm,
    identity_domain: &dreamvm_term::VmIdentityDomain,
) -> Option<DreamTerm> {
    match destination {
        EtfTerm::Pid(pid) => {
            let pid = identity_domain.classify_pid(pid.clone(), None).ok()?;
            pid.local_parts(identity_domain)
                .is_some()
                .then(|| DreamTerm::pid(pid))
        }
        EtfTerm::Atom(name) => Some(DreamTerm::atom(name.clone())),
        _ => None,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn timer_destination(
    destination: &EtfTerm,
    identity_domain: &dreamvm_term::VmIdentityDomain,
) -> Option<SelectedNativeTimerDestination> {
    match destination {
        EtfTerm::Pid(pid) => identity_domain
            .classify_pid(pid.clone(), None)
            .ok()
            .filter(|pid| pid.local_parts(identity_domain).is_some())
            .map(SelectedNativeTimerDestination::Pid),
        EtfTerm::Atom(name) => Some(SelectedNativeTimerDestination::Name(name.clone())),
        _ => None,
    }
}

/// One raw `gen_server:call` request.
///
/// `reply_to` is consumed when it is used. Move it to a worker to reply later,
/// or return an immediate [`CallReply`] and let DREAM use the same capability
/// on the service's behalf.
pub struct Call {
    /// The process that made the call.
    pub caller: Pid,
    /// The request term after the `$gen_call` envelope has been removed.
    pub request: EtfTerm,
    /// A VM-bound capability for replying to this call.
    pub reply_to: ReplyTo,
}

impl Call {
    /// Reply immediately and continue with `state`.
    pub fn reply<S>(self, reply_term: EtfTerm, state: S) -> CallReply<S> {
        CallReply::Reply(ImmediateReply {
            reply_to: self.reply_to,
            reply_term,
            state,
        })
    }

    /// Reply with the request term itself, without cloning it.
    pub fn echo<S>(self, state: S) -> CallReply<S> {
        let Self {
            request, reply_to, ..
        } = self;
        CallReply::Reply(ImmediateReply {
            reply_to,
            reply_term: request,
            state,
        })
    }

    /// Reply immediately, continue, and arm a receive timeout.
    pub fn reply_timeout<S>(self, reply_term: EtfTerm, state: S, after_ms: u64) -> CallReply<S> {
        CallReply::ReplyTimeout(ImmediateReplyTimeout {
            reply_to: self.reply_to,
            reply_term,
            state,
            after_ms,
        })
    }

    /// Reply immediately, then hibernate while waiting for another message.
    pub fn reply_hibernate<S>(self, reply_term: EtfTerm, state: S) -> CallReply<S> {
        CallReply::ReplyHibernate(ImmediateReply {
            reply_to: self.reply_to,
            reply_term,
            state,
        })
    }

    /// Stop the service with `reason` and reply to the caller.
    ///
    /// As in OTP, DREAM calls [`GenServer::terminate`] before queuing the
    /// reply. The reply is still attempted if `terminate` panics, then the
    /// panic becomes the service's exit reason.
    pub fn stop<S>(self, reply_term: EtfTerm, reason: EtfTerm, state: S) -> CallReply<S> {
        CallReply::Stop(StopWithReply {
            reply_to: self.reply_to,
            reply_term,
            reason,
            state,
        })
    }

    /// Split the call when a deferred worker needs its individual parts.
    pub fn into_parts(self) -> (Pid, EtfTerm, ReplyTo) {
        (self.caller, self.request, self.reply_to)
    }
}

impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Call")
            .field("caller", &self.caller)
            .field("request", &self.request)
            .field("reply_to", &self.reply_to)
            .finish()
    }
}

/// A one-use capability for answering a raw call from any thread.
///
/// The capability remembers the complete OTP reply tag, including the nested
/// tag used by `gen_server:multi_call/4`. A successful call queues the reply;
/// it does not guarantee that a still-live caller consumed it. Replies to dead
/// callers and expired aliases remain best-effort, as they are on OTP.
pub struct ReplyTo {
    host_op_tx: RuntimeHostEffects,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    service_pid: DreamPid,
    inner: dreamvm_messaging::ReplyTo,
}

impl std::fmt::Debug for ReplyTo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReplyTo")
            .field("service_pid", &self.service_pid)
            .finish_non_exhaustive()
    }
}

impl ReplyTo {
    /// Queue a reply through the VM that created this capability.
    ///
    /// This method is synchronous and nonblocking.
    ///
    /// # Errors
    ///
    /// Returns [`ReplyError::TermConversion`] when `value` cannot be
    /// represented by DREAM, or [`ReplyError::VmStopped`] if the VM no
    /// longer accepts process effects.
    ///
    /// # Panics
    ///
    /// Panics if the substrate's `reply_term` operation rejects the reply for
    /// a reason other than a closed VM channel. Every `ReplyTo` this crate
    /// hands out targets a pid or an alias with no reply scope, which is the
    /// shape `reply_term` accepts once the value itself converts; this path
    /// exists to surface a contract violation rather than to model an
    /// expected failure.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn reply(self, value: EtfTerm) -> Result<(), ReplyError> {
        let value = dreamvm_etf::etf_to_dream_in_domain(
            &value,
            &self.atom_table,
            self.host_op_tx.identity_domain(),
            None,
        )
        .map_err(|error| ReplyError::TermConversion(error.into()))?;
        let mut tx =
            self.host_op_tx
                .into_substrate(self.pid_gen, self.atom_table, self.service_pid);
        match tx.reply_term(self.inner, value) {
            Ok(()) => Ok(()),
            Err(SubstrateError::ChannelClosed) => Err(ReplyError::VmStopped),
            Err(error) => panic!("valid raw reply capability was rejected: {error}"),
        }
    }

    /// Queue a reply through the VM that created this capability.
    ///
    /// This method is synchronous and nonblocking. The selected runtime keeps
    /// the complete reply tag and ETF value as a semantic source until the
    /// destination scheduler constructs the reply tuple.
    ///
    /// # Errors
    ///
    /// Returns [`ReplyError::TermConversion`] when `value` cannot be admitted
    /// by the selected semantic encoder, or [`ReplyError::VmStopped`] if the VM
    /// no longer accepts process effects.
    ///
    /// # Panics
    ///
    /// Panics if the substrate rejects the reply for an invariant failure
    /// other than term conversion or a closed VM channel. Every `ReplyTo` this
    /// crate hands out is unscoped and targets a pid or alias.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn reply(self, value: EtfTerm) -> Result<(), ReplyError> {
        let mut tx =
            self.host_op_tx
                .into_substrate(self.pid_gen, self.atom_table, self.service_pid);
        match tx.reply_etf(self.inner, value) {
            Ok(()) => Ok(()),
            Err(SubstrateError::ChannelClosed) => Err(ReplyError::VmStopped),
            Err(SubstrateError::TermConversion(error)) => Err(ReplyError::TermConversion(
                TermConversionError(TermConversionErrorKind::Substrate(error)),
            )),
            Err(error) => panic!("valid raw reply capability was rejected: {error}"),
        }
    }

    pub(crate) fn new(router: &ReplyRouter, inner: dreamvm_messaging::ReplyTo) -> Self {
        Self {
            host_op_tx: router.host_op_tx.clone(),
            pid_gen: Arc::clone(&router.pid_gen),
            atom_table: Arc::clone(&router.atom_table),
            service_pid: router
                .service_pid
                .clone()
                .expect("raw reply router is bound before the drive loop starts"),
            inner,
        }
    }

    pub(crate) fn into_inner(self) -> dreamvm_messaging::ReplyTo {
        self.inner
    }
}

/// Why a raw reply could not be queued.
#[derive(Debug, thiserror::Error)]
pub enum ReplyError {
    /// The ETF reply could not be converted into a term owned by this VM.
    #[error("reply term could not be converted for this VM: {0}")]
    TermConversion(#[source] TermConversionError),
    /// The VM has stopped accepting process effects.
    #[error("VM stopped before the reply could be queued")]
    VmStopped,
}

/// An ETF value could not be admitted by the VM that owns the reply.
#[derive(Debug)]
pub struct TermConversionError(TermConversionErrorKind);

#[derive(Debug)]
enum TermConversionErrorKind {
    Etf(dreamvm_etf::EtfError),
    #[cfg(feature = "term-heap-kernel-migration")]
    Selected(dreamvm_etf::SelectedEtfTermBuildRecipeFailure),
    #[cfg(feature = "term-heap-kernel-migration")]
    Substrate(String),
}

impl std::fmt::Display for TermConversionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            TermConversionErrorKind::Etf(error) => error.fmt(f),
            #[cfg(feature = "term-heap-kernel-migration")]
            TermConversionErrorKind::Selected(error) => error.fmt(f),
            #[cfg(feature = "term-heap-kernel-migration")]
            TermConversionErrorKind::Substrate(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for TermConversionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.0 {
            TermConversionErrorKind::Etf(error) => Some(error),
            #[cfg(feature = "term-heap-kernel-migration")]
            TermConversionErrorKind::Selected(error) => Some(error),
            #[cfg(feature = "term-heap-kernel-migration")]
            TermConversionErrorKind::Substrate(_) => None,
        }
    }
}

impl From<dreamvm_etf::EtfError> for TermConversionError {
    fn from(error: dreamvm_etf::EtfError) -> Self {
        Self(TermConversionErrorKind::Etf(error))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl From<dreamvm_etf::SelectedEtfTermBuildRecipeFailure> for TermConversionError {
    fn from(error: dreamvm_etf::SelectedEtfTermBuildRecipeFailure) -> Self {
        Self(TermConversionErrorKind::Selected(error))
    }
}

/// The result of handling a raw call.
pub enum CallReply<S> {
    /// Reply immediately and continue with `state`.
    Reply(ImmediateReply<S>),
    /// Reply immediately, continue, and arm a receive timeout.
    ReplyTimeout(ImmediateReplyTimeout<S>),
    /// Reply immediately, then hibernate while waiting for another message.
    ReplyHibernate(ImmediateReply<S>),
    /// Continue without an immediate reply. The callback must retain or move
    /// the call's [`ReplyTo`] capability if it intends to answer later.
    Defer {
        /// State used for the next callback.
        state: S,
    },
    /// Defer the reply and arm a receive timeout.
    DeferTimeout {
        /// State used for the next callback.
        state: S,
        /// Milliseconds until the timeout message arrives.
        after_ms: u64,
    },
    /// Defer the reply, then hibernate.
    DeferHibernate {
        /// State retained across hibernation.
        state: S,
    },
    /// Stop after running `terminate` and queuing the promised reply.
    Stop(StopWithReply<S>),
    /// Stop without replying.
    StopNoReply {
        /// Process exit reason.
        reason: EtfTerm,
        /// Final state passed to [`GenServer::terminate`].
        state: S,
    },
}

/// Internal payload for an immediate reply action.
#[doc(hidden)]
pub struct ImmediateReply<S> {
    pub(crate) reply_to: ReplyTo,
    pub(crate) reply_term: EtfTerm,
    pub(crate) state: S,
}

/// Internal payload for an immediate reply-and-timeout action.
#[doc(hidden)]
pub struct ImmediateReplyTimeout<S> {
    pub(crate) reply_to: ReplyTo,
    pub(crate) reply_term: EtfTerm,
    pub(crate) state: S,
    pub(crate) after_ms: u64,
}

/// Internal payload for a stop-with-reply action.
#[doc(hidden)]
pub struct StopWithReply<S> {
    pub(crate) reply_to: ReplyTo,
    pub(crate) reply_term: EtfTerm,
    pub(crate) reason: EtfTerm,
    pub(crate) state: S,
}

/// ETF-level callbacks for an OTP-compatible Rust service.
pub trait GenServer: Send + 'static {
    /// State owned by one service process.
    type State: Send + 'static;

    /// Build the initial state or return the process exit reason.
    ///
    /// # Errors
    ///
    /// Return `Err(reason)` to abort startup with `reason` as the process
    /// exit term, mirroring OTP's `Module:init/1` returning `{stop, Reason}`
    /// or `{error, Reason}` (`gen_server.erl` `-callback init/1`).
    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm>;

    /// The receive timeout to arm after initialization.
    fn init_timeout(_state: &Self::State) -> Timeout {
        Timeout::Infinity
    }

    /// An optional continue instruction to run before the first message.
    fn init_continue(_state: &Self::State) -> Option<EtfTerm> {
        None
    }

    /// Handle a continue instruction.
    fn handle_continue(
        state: Self::State,
        msg: EtfTerm,
        _context: &mut Context<'_>,
    ) -> ContinueReply<Self::State> {
        ContinueReply::Stop {
            reason: EtfTerm::Tuple(vec![
                EtfTerm::Atom(erly_symbols::Atom::known("bad_continue")),
                msg,
            ]),
            state,
        }
    }

    /// Handle a raw call.
    fn handle_call(
        state: Self::State,
        call: Call,
        context: &mut Context<'_>,
    ) -> CallReply<Self::State>;

    /// Handle a cast after DREAM removes its `$gen_cast` envelope.
    fn handle_cast(
        state: Self::State,
        msg: EtfTerm,
        context: &mut Context<'_>,
    ) -> CastReply<Self::State>;

    /// Handle any other mailbox message.
    fn handle_info(
        state: Self::State,
        msg: EtfTerm,
        context: &mut Context<'_>,
    ) -> InfoReply<Self::State>;

    /// Handle an OTP `sys` request. The default ignores it.
    fn handle_sys(
        state: Self::State,
        _message: SystemMessage,
        _context: &mut Context<'_>,
    ) -> SysReply<Self::State> {
        SysReply::Ignore { state }
    }

    /// Whether linked exits should arrive through `handle_info`.
    fn trap_exit() -> bool {
        false
    }

    /// Run just before the service stops.
    ///
    /// Effects queued through `context` are applied before links and monitors
    /// observe the process exit. This makes cleanup notifications and timer
    /// cancellation part of the service's orderly termination boundary.
    fn terminate(_reason: EtfTerm, _state: Self::State, _context: &mut Context<'_>) {}
}

/// A raw service whose working state can be compacted while it is idle.
pub trait Hibernate: GenServer {
    /// The cheaper state retained while the service sleeps.
    type Dormant: Send + 'static;

    /// Replace the working state with its dormant form.
    fn hibernate(state: Self::State) -> Self::Dormant;

    /// Rebuild the working state, or return the service exit reason.
    ///
    /// # Errors
    ///
    /// Return `Err(reason)` to fail resumption; the service exits with
    /// `reason` instead of returning to its blocking wait.
    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm>;
}

#[derive(Clone)]
pub(crate) struct ReplyRouter {
    host_op_tx: RuntimeHostEffects,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    #[cfg(feature = "beam")]
    runtime: Handle,
    #[cfg(feature = "beam")]
    blocking_pool: Arc<dreamvm_resources::blocking_pool::BlockingPoolAccounting>,
    #[cfg(feature = "beam")]
    lifetime: tokio::sync::watch::Sender<()>,
    #[cfg(feature = "beam")]
    os_monitor: Arc<dreamvm_resources::os_monitor::OsMonitorState>,
    service_pid: Option<DreamPid>,
}

impl ReplyRouter {
    pub(crate) fn from_scheduler(sched: &dreamvm_sched::Scheduler, runtime: &Handle) -> Self {
        #[cfg(not(feature = "beam"))]
        let _ = runtime;
        #[cfg(feature = "beam")]
        let (lifetime, _receiver) = tokio::sync::watch::channel(());
        Self {
            host_op_tx: RuntimeHostEffects::trusted(sched.host_op_sender()),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            #[cfg(feature = "beam")]
            runtime: runtime.clone(),
            #[cfg(feature = "beam")]
            blocking_pool: Arc::clone(&sched.vm_registries().blocking_pool),
            #[cfg(feature = "beam")]
            lifetime,
            #[cfg(feature = "beam")]
            os_monitor: Arc::clone(&sched.vm_registries().os_monitor),
            service_pid: None,
        }
    }

    pub(crate) fn from_resident_runtime(
        resident: &dreamvm_sched::ResidentRuntime,
        runtime: &Handle,
    ) -> Self {
        #[cfg(not(feature = "beam"))]
        let _ = runtime;
        #[cfg(feature = "beam")]
        let (lifetime, _receiver) = tokio::sync::watch::channel(());
        Self {
            host_op_tx: RuntimeHostEffects::resident(resident.resident_effects()),
            pid_gen: resident.pid_generator(),
            atom_table: resident.atom_table(),
            #[cfg(feature = "beam")]
            runtime: runtime.clone(),
            #[cfg(feature = "beam")]
            blocking_pool: resident.blocking_pool_accounting(),
            #[cfg(feature = "beam")]
            lifetime,
            #[cfg(feature = "beam")]
            os_monitor: resident.os_monitor_state(),
            service_pid: None,
        }
    }

    pub(crate) fn bind_pid(&mut self, pid: &ErlPid) {
        self.service_pid = Some(
            self.host_op_tx
                .identity_domain()
                .classify_pid(pid.clone(), None)
                .expect("raw callback pid belongs to its VM identity"),
        );
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;
    use erly_symbols::Atom;
    use std::sync::mpsc;

    fn atom(name: &str) -> Atom {
        Atom::from_utf8(name.as_bytes()).expect("valid atom")
    }

    fn local_pid(router: &ReplyRouter, id: u32) -> Pid {
        router
            .host_op_tx
            .identity_domain()
            .mint_pid(id, 0)
            .expect("valid local callback test pid")
            .to_erly()
    }

    fn router_on(node: &str) -> (ReplyRouter, mpsc::Receiver<HostOp>) {
        #[cfg(feature = "beam")]
        static RUNTIME: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
        #[cfg(feature = "beam")]
        let runtime = RUNTIME
            .get_or_init(|| tokio::runtime::Runtime::new().expect("raw context test runtime"));
        let (tx, rx) = mpsc::channel();
        let live_node = erly_symbols::NodeName::parse(node).expect("valid node name");
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let incarnation = identity_domain
            .begin_distribution_incarnation()
            .expect("begin callback test incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::select(live_node, 0);
        identity_domain
            .activate_distribution(&incarnation, &mut reservation)
            .expect("activate callback test identity");
        drop(incarnation);
        let mut router = ReplyRouter {
            host_op_tx: RuntimeHostEffects::trusted(HostOpSender::without_wake_in_domain(
                tx,
                identity_domain,
            )),
            pid_gen: Arc::new(PidGenerator::new()),
            atom_table: Arc::new(AtomTable::new(1_024)),
            #[cfg(feature = "beam")]
            runtime: runtime.handle().clone(),
            #[cfg(feature = "beam")]
            blocking_pool: Arc::new(
                dreamvm_resources::blocking_pool::BlockingPoolAccounting::default(),
            ),
            #[cfg(feature = "beam")]
            lifetime: tokio::sync::watch::channel(()).0,
            #[cfg(feature = "beam")]
            os_monitor: Arc::new(dreamvm_resources::os_monitor::OsMonitorState::default()),
            service_pid: None,
        };
        let service_pid = local_pid(&router, 7);
        router.bind_pid(&service_pid);
        (router, rx)
    }

    #[cfg(feature = "beam")]
    #[test]
    fn raw_blocking_work_is_cancelled_with_its_service_router() {
        let runtime = tokio::runtime::Runtime::new().expect("raw context test runtime");
        let mut scheduler = dreamvm_sched::Scheduler::new(
            dreamvm_atom_table::AtomTable::default(),
            dreamvm_bif_erlang::BifTable::new(),
        );
        let service_pid = scheduler.test_admit_resident(dreamvm_process::SpawnOpts::default());
        let mut router = ReplyRouter::from_scheduler(&scheduler, runtime.handle());
        router.bind_pid(&service_pid.to_erly());
        let (started_tx, started_rx) = mpsc::channel();
        let (cancelled_tx, cancelled_rx) = mpsc::channel();
        {
            let context = Context::new(&router);
            context
                .spawn_blocking_message(
                    "raw context cancellation test",
                    move |cancel| {
                        started_tx.send(()).expect("announce worker start");
                        while !cancel.is_cancelled() {
                            std::thread::yield_now();
                        }
                        cancelled_tx.send(()).expect("announce cancellation");
                    },
                    |_| EtfTerm::Atom(atom("finished")),
                )
                .expect("blocking work is admitted");

            started_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("worker starts");
        }
        drop(router);
        cancelled_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("service teardown cancels its worker");
        scheduler.terminate_process(&service_pid, dreamvm_process::ExitReason::Normal);
    }

    // Keep distributed test nodes distinct: the nested-payload regression
    // deliberately classifies the next creation as external, which must be
    // allowed to win over a concurrent pending reservation for that pair.
    #[test]
    fn effects_queue_in_callback_order() {
        let (router, rx) = router_on("raw-effects@host");
        let mut context = Context::new(&router);
        let destination = EtfTerm::Pid(context.self_pid().clone());

        context
            .send_self(EtfTerm::Atom(atom("first")))
            .expect("send queues");
        let monitor = context
            .monitor(local_pid(&router, 9))
            .expect("monitor queues");
        context.demonitor(&monitor).expect("demonitor queues");
        let timer = context
            .send_after(destination, 5, EtfTerm::Atom(atom("second")))
            .expect("timer queues");
        context.cancel_timer(&timer).expect("cancel queues");

        assert!(matches!(rx.recv().expect("send"), HostOp::Send { .. }));
        assert!(matches!(
            rx.recv().expect("monitor"),
            HostOp::Monitor {
                ref_,
                deferred: false,
                ack: None,
                ..
            } if ref_ == monitor
        ));
        assert!(matches!(
            rx.recv().expect("demonitor"),
            HostOp::Demonitor { ref_, ack: None, .. } if ref_ == monitor
        ));
        assert!(matches!(
            rx.recv().expect("arm"),
            HostOp::ArmNativeTimer {
                ref_,
                wrapped: false,
                deferred: false,
                ack: None,
                ..
            } if ref_ == timer
        ));
        assert!(matches!(
            rx.recv().expect("cancel"),
            HostOp::CancelNativeTimer { ref_, ack: None } if ref_ == timer
        ));
    }

    #[test]
    fn callback_etf_payloads_recover_nested_exact_current_identity() {
        let (router, rx) = router_on("raw-payloads@host");
        let domain = router.host_op_tx.identity_domain().clone();
        let mut context = Context::new(&router);
        let exact = local_pid(&router, 41);
        let wire = domain.wire_identity();
        let stale = Pid::new(wire.atom().clone(), 42, 0, wire.creation().wrapping_add(1));
        let message = EtfTerm::Tuple(vec![EtfTerm::Pid(exact), EtfTerm::Pid(stale)]);

        context
            .send_self(message.clone())
            .expect("self send queues");
        let destination = EtfTerm::Pid(context.self_pid());
        context
            .send_after(destination, 5, message)
            .expect("timer queues");

        for operation in [rx.recv().expect("send"), rx.recv().expect("timer")] {
            let payload = match operation {
                HostOp::Send { msg, .. } => msg,
                HostOp::ArmNativeTimer { msg, .. } => msg,
                other => panic!("expected a payload-bearing callback effect, got {other:?}"),
            };
            let dreamvm_term::ReprView::Tuple(elements) = payload.as_term().view() else {
                panic!("expected tuple payload");
            };
            let dreamvm_term::ReprView::Pid(exact) = elements[0].view() else {
                panic!("expected exact pid");
            };
            let dreamvm_term::ReprView::Pid(stale) = elements[1].view() else {
                panic!("expected stale pid");
            };
            assert!(
                exact.local_parts(&domain).is_some(),
                "exact-current nested payload identity must recover local provenance"
            );
            assert!(
                !stale.is_internal(),
                "stale same-name nested payload identity must remain external"
            );
        }
    }

    #[test]
    fn invalid_values_and_closed_vm_return_typed_errors_without_queueing() {
        let (router, rx) = router_on("raw-invalid@host");
        let mut context = Context::new(&router);
        let invalid = EtfTerm::Binary(b"not a destination".to_vec());

        assert!(matches!(
            context.send(invalid.clone(), EtfTerm::Nil),
            Err(EffectError::InvalidDestination(value)) if value == invalid
        ));
        assert!(matches!(
            context.start_timer(
                EtfTerm::Pid(Pid::new(atom("other@host"), 1, 0, 0)),
                1,
                EtfTerm::Nil,
            ),
            Err(EffectError::InvalidTimerDestination(_))
        ));
        assert!(rx.try_recv().is_err(), "rejected effects must not queue");

        let wire = router.host_op_tx.identity_domain().wire_identity();
        let out_of_range_local_pid = Pid::new(wire.atom().clone(), 1 << 28, 0, wire.creation());
        assert!(matches!(
            context.send_self(EtfTerm::Pid(out_of_range_local_pid)),
            Err(EffectError::TermConversion(_))
        ));
        assert!(
            rx.try_recv().is_err(),
            "identity classification failure must not queue a partial effect"
        );

        drop(rx);
        assert!(matches!(
            context.send_self(EtfTerm::Nil),
            Err(EffectError::VmStopped)
        ));
    }

    #[test]
    fn unnamed_vm_rejects_remote_monitor_without_queueing() {
        let (router, rx) = router_on("nonode@nohost");
        let mut context = Context::new(&router);

        assert!(matches!(
            context.monitor(Pid::new(atom("peer@host"), 1, 0, 0)),
            Err(EffectError::RemoteUnsupported)
        ));
        assert!(rx.try_recv().is_err(), "rejected monitor must not queue");
    }

    #[test]
    fn demonitor_queues_a_foreign_ref_for_idempotent_local_cleanup() {
        let (router, rx) = router_on("nonode@nohost");
        let mut context = Context::new(&router);
        let foreign = DreamRef::external(
            erly_symbols::Ref::new(atom("other@host"), 0, &[1, 0, 0]).expect("valid foreign ref"),
        );

        context.demonitor(&foreign).expect("demonitor queues");
        assert!(matches!(
            rx.recv().expect("demonitor"),
            HostOp::Demonitor { ref_, ack: None, .. } if ref_ == foreign
        ));
    }
}
