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

#[cfg(test)]
use dreamvm_atom_table::AtomTable;
#[cfg(test)]
use dreamvm_node_substrate::HostOpSender;
use dreamvm_node_substrate::{HostMonitorTarget, HostOp, SendDest, SubstrateError};

use dreamvm_node_substrate::{SelectedHostSendSource, SelectedNativeTimerDestination};
use dreamvm_process::PidGenerator;
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef, next_ref_counter, ref_counter_words};

use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Pid, Pid as ErlPid};
use tokio::runtime::Handle;

use crate::RuntimeHostEffects;

pub use erly_genserver_core::{SysReply, SystemMessage, Timeout};

#[derive(Clone, Copy)]
enum CallbackPurpose {
    Live,
    Terminal,
}

/// VM effects available while a raw service callback is running.
///
/// The context belongs to one callback invocation. It cannot be cloned, sent
/// to another thread, or retained in service state. Each successful method
/// queues an effect on the service's ordered VM lane and returns immediately.
/// The scheduler applies queued effects asynchronously and may do so before
/// the callback returns; effects queued through this context retain their
/// enqueue order.
///
/// During `terminate`, sends and timer cancellations remain available while
/// the VM retains this service for its termination callback. They precede
/// completion of that callback on the same ordered lane.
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
    mailbox: Option<Arc<crate::process_tier::NativeMailbox>>,
    service_pid: &'a DreamPid,
    purpose: CallbackPurpose,
    #[cfg(feature = "beam")]
    runtime: &'a RawServiceRuntime,
    _callback_scope: PhantomData<Rc<()>>,
}

impl std::fmt::Debug for Context<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Context")
            .field("self_pid", self.service_pid)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "beam")]
fn publish_monitor_worker_message(
    effects: &dreamvm_node_substrate::ResidentHostEffects,
    message: &EtfTerm,
) {
    use dreamvm_etf::SelectedEtfTermBuildRecipeFailure as Failure;
    use dreamvm_node_substrate::SelectedNativeExitSource;
    let source = match SelectedHostSendSource::from_etf(message, effects.identity_domain()) {
        Ok(source) => source,
        Err(error) => {
            let reason = match error {
                Failure::Allocation | Failure::Capacity => SelectedNativeExitSource::system_limit(),
                Failure::Identity(_) | Failure::LocalIdentity(_) => {
                    SelectedNativeExitSource::from_typed(erly_symbols::Atom::known("badarg"))
                }
            };
            if let Err(source) = effects.send_selected_native_exit_source(reason) {
                crate::retire_selected_native_exit_source(source);
            }
            return;
        }
    };
    if let Err(source) =
        effects.send_selected_host_source(SendDest::LocalPid(effects.pid().clone()), source)
    {
        crate::retire_selected_host_send_source(source);
    }
}

#[cfg(feature = "beam")]
fn publish_monitor_worker_reply(
    effects: &dreamvm_node_substrate::ResidentHostEffects,
    reply_to: ReplyTo,
    reply: EtfTerm,
) {
    match reply_to.reply(reply) {
        Ok(()) | Err(ReplyError::VmStopped) => {}
        Err(ReplyError::TermConversion(_)) => {
            // This private consumer publishes disk metric DTOs only.
            if let Err(source) = effects.send_selected_native_exit_source(
                dreamvm_node_substrate::SelectedNativeExitSource::system_limit(),
            ) {
                crate::retire_selected_native_exit_source(source);
            }
        }
    }
}

impl<'a> Context<'a> {
    pub(crate) fn new(router: &'a ReplyRouter) -> Self {
        Self {
            host_op_tx: &router.host_op_tx,
            mailbox: router.native_mailbox.clone(),
            purpose: CallbackPurpose::Live,
            service_pid: router
                .service_pid
                .as_ref()
                .expect("raw callback context is bound before callbacks run"),
            #[cfg(feature = "beam")]
            runtime: &router.runtime,
            _callback_scope: PhantomData,
        }
    }

    // Select the existing callback lane. The scheduler still proves the exact
    // retained terminal generation; an unfenced callback gains no permission.
    pub(crate) fn new_terminal(router: &'a ReplyRouter) -> Self {
        let mut context = Self::new(router);
        context.purpose = CallbackPurpose::Terminal;
        context
    }

    #[cfg(feature = "beam")]
    pub(crate) fn os_monitor_state(&self) -> &dreamvm_resources::os_monitor::OsMonitorState {
        &self.runtime.os_monitor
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
        use dreamvm_resources::native_trap::BlockingSubmitError;
        let runtime = self
            .runtime
            .handle
            .as_ref()
            .ok_or(BlockingSubmitError::Closed)?;
        let mut lifetime = self
            .runtime
            .cancellation
            .clone()
            .ok_or(BlockingSubmitError::Closed)?;
        if *lifetime.borrow() {
            return Err(BlockingSubmitError::Closed);
        }
        let cancel = dreamvm_resources::cancel::CancelToken::new();
        let _allocation_scope = self
            .runtime
            .accounting
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        let task = dreamvm_resources::native_trap::submit_blocking_with(
            Some(Arc::clone(&self.runtime.blocking_pool)),
            cancel.clone(),
            op,
        )?;
        let exit_route = self
            .host_op_tx
            .auxiliary_exit_route(self.service_pid)
            .with_accounting(self.runtime.accounting.clone());
        crate::supervise::spawn_supervised(runtime, service, Some(exit_route), async move {
            let _cancel_on_drop = dreamvm_resources::cancel::CancelOnDrop::new(cancel);
            if *lifetime.borrow() {
                return;
            }
            tokio::select! {
                biased;
                _ = lifetime.changed() => {}
                result = task => {
                    if !*lifetime.borrow() && lifetime.has_changed().is_ok() {
                        complete(result);
                    }
                },
            }
        });
        Ok(())
    }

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
        let effects = self
            .host_op_tx
            .capture_hosted_callback_effects(self.service_pid.clone())
            .ok_or(dreamvm_resources::native_trap::BlockingSubmitError::Closed)?;
        let lifetime = self
            .runtime
            .cancellation
            .clone()
            .ok_or(dreamvm_resources::native_trap::BlockingSubmitError::Closed)?;
        self.spawn_blocking_owned(service, op, move |result| {
            let message = build(result);
            if !*lifetime.borrow() && lifetime.has_changed().is_ok() {
                publish_monitor_worker_message(&effects, &message);
            }
        })
    }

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
        // Admission failure still consumes the original reply capability once.
        let fallback_to = reply_to;
        let runtime = self.runtime.handle.as_ref();
        let lifetime = self.runtime.cancellation.clone();
        let (Some(runtime), Some(mut lifetime)) = (runtime, lifetime) else {
            return Err(dreamvm_resources::native_trap::BlockingSubmitError::Closed);
        };
        if *lifetime.borrow() {
            return Err(dreamvm_resources::native_trap::BlockingSubmitError::Closed);
        }
        let Some(effects) = self
            .host_op_tx
            .capture_hosted_callback_effects(self.service_pid.clone())
        else {
            return Err(dreamvm_resources::native_trap::BlockingSubmitError::Closed);
        };
        let cancel = dreamvm_resources::cancel::CancelToken::new();
        let task = match dreamvm_resources::native_trap::submit_blocking_with(
            Some(Arc::clone(&self.runtime.blocking_pool)),
            cancel.clone(),
            op,
        ) {
            Ok(task) => task,
            Err(error) => {
                let reply = build(None);
                if !*lifetime.borrow() && lifetime.has_changed().is_ok() {
                    publish_monitor_worker_reply(&effects, fallback_to, reply);
                }
                return Err(error);
            }
        };
        let exit_route = self.host_op_tx.auxiliary_exit_route(self.service_pid);
        crate::supervise::spawn_supervised(runtime, service, Some(exit_route), async move {
            let _cancel_on_drop = dreamvm_resources::cancel::CancelOnDrop::new(cancel);
            tokio::select! {
                biased;
                _ = lifetime.changed() => {}
                result = task => {
                    let reply = build(result);
                    if !*lifetime.borrow() && lifetime.has_changed().is_ok() {
                        publish_monitor_worker_reply(&effects, fallback_to, reply);
                    }
                }
            }
        });
        Ok(())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn request_largest_process_memory(
        &mut self,
        tag: EtfTerm,
    ) -> Result<(), EffectError> {
        let Some(query) = self.runtime.query.clone() else {
            return Err(EffectError::VmStopped);
        };
        let Some(runtime) = self.runtime.handle.as_ref() else {
            return Err(EffectError::VmStopped);
        };
        let Some(mut lifetime) = self.runtime.cancellation.clone() else {
            return Err(EffectError::VmStopped);
        };
        if *lifetime.borrow() {
            return Err(EffectError::VmStopped);
        }
        let effects = self
            .host_op_tx
            .capture_hosted_callback_effects(self.service_pid.clone())
            .ok_or(EffectError::VmStopped)?;
        let pid = self.service_pid.clone();
        let exit_route = crate::supervise::HostExitRoute::auxiliary(effects.clone())
            .with_accounting(self.runtime.accounting.clone());
        crate::supervise::spawn_supervised(
            runtime,
            "memsup largest process",
            Some(exit_route),
            async move {
                let result = tokio::select! {
                    biased;
                    _ = lifetime.changed() => return,
                    result = query.largest_process_memory() => result,
                };
                if *lifetime.borrow() || lifetime.has_changed().is_err() {
                    return;
                }
                let worst = match result {
                    Ok(Some((worst_pid, bytes))) => {
                        let value = if let Ok(bytes) = i32::try_from(bytes) {
                            EtfTerm::Integer(bytes)
                        } else {
                            let encoded = (bytes as u64).to_le_bytes();
                            let used = encoded
                                .iter()
                                .rposition(|byte| *byte != 0)
                                .map_or(0, |i| i + 1);
                            EtfTerm::BigInt(erly_etf::BigInt {
                                sign: erly_etf::Sign::Positive,
                                digits: encoded[..used].to_vec(),
                            })
                        };
                        EtfTerm::Tuple(vec![EtfTerm::Pid(worst_pid.to_erly()), value])
                    }
                    Ok(None) => {
                        EtfTerm::Tuple(vec![EtfTerm::Pid(pid.to_erly()), EtfTerm::Integer(0)])
                    }
                    Err(_) => EtfTerm::Tuple(vec![
                        EtfTerm::Atom(erly_symbols::Atom::known("error")),
                        EtfTerm::Atom(erly_symbols::Atom::known("scheduler_stopped")),
                    ]),
                };
                let message = EtfTerm::Tuple(vec![tag, worst]);
                if !*lifetime.borrow() && lifetime.has_changed().is_ok() {
                    publish_monitor_worker_message(&effects, &message);
                }
            },
        );
        Ok(())
    }

    /// This service's BEAM pid.
    pub fn self_pid(&self) -> Pid {
        self.service_pid.to_erly()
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
        let dest = send_destination(&destination, self.host_op_tx)
            .ok_or_else(|| EffectError::InvalidDestination(destination))?;

        self.queue_selected_send(dest, &message)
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
        self.queue_selected_send(SendDest::LocalPid(self.service_pid.clone()), &message)
    }

    fn queue_selected_send(&self, dest: SendDest, message: &EtfTerm) -> Result<(), EffectError> {
        let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
            message,
            self.host_op_tx.identity_domain(),
        )
        .map_err(|error| EffectError::TermConversion(error.into()))?;
        let result = match self.purpose {
            CallbackPurpose::Live => {
                self.host_op_tx
                    .send_selected_host_source(self.service_pid.clone(), dest, source)
            }
            CallbackPurpose::Terminal => match self
                .host_op_tx
                .capture_hosted_callback_effects(self.service_pid.clone())
            {
                Some(effects) => effects.send_hosted_callback_source(dest, source),
                None => Err(source),
            },
        };
        result.map_err(|source| {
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

        match self.purpose {
            CallbackPurpose::Live => self.host_op_tx.send_selected_native_timer_access(
                self.service_pid.clone(),
                timer.clone(),
                true,
                None,
            ),
            CallbackPurpose::Terminal => self
                .host_op_tx
                .capture_hosted_callback_effects(self.service_pid.clone())
                .ok_or(dreamvm_node_substrate::HostOpSendError)
                .and_then(|effects| effects.cancel_hosted_callback_timer(timer.clone())),
        }
        .map_err(|_| EffectError::VmStopped)?;
        Ok(())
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

    fn arm_timer(
        &mut self,
        destination: EtfTerm,
        after_ms: u64,
        message: EtfTerm,
        wrapped: bool,
    ) -> Result<DreamRef, EffectError> {
        let destination = timer_destination(&destination, self.host_op_tx.identity_domain())
            .ok_or_else(|| EffectError::InvalidTimerDestination(destination))?;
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

fn send_destination(destination: &EtfTerm, host_op_tx: &RuntimeHostEffects) -> Option<SendDest> {
    match destination {
        EtfTerm::Pid(pid) => {
            let identity_domain = host_op_tx.identity_domain();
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
            let node = erly_symbols::NodeName::from_atom(node.clone()).ok()?;
            if node == host_op_tx.live_node() {
                Some(SendDest::LocalName(name.clone()))
            } else {
                Some(SendDest::RemoteName {
                    node,
                    name: name.clone(),
                })
            }
        }
        _ => None,
    }
}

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
    pub fn reply(self, value: EtfTerm) -> Result<(), ReplyError> {
        let mut tx = self
            .host_op_tx
            .into_substrate(self.pid_gen, self.service_pid);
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

    Selected(dreamvm_etf::SelectedEtfTermBuildRecipeFailure),

    Substrate(String),
}

impl std::fmt::Display for TermConversionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            TermConversionErrorKind::Etf(error) => error.fmt(f),

            TermConversionErrorKind::Selected(error) => error.fmt(f),

            TermConversionErrorKind::Substrate(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for TermConversionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match &self.0 {
            TermConversionErrorKind::Etf(error) => Some(error),

            TermConversionErrorKind::Selected(error) => Some(error),

            TermConversionErrorKind::Substrate(_) => None,
        }
    }
}

impl From<dreamvm_etf::EtfError> for TermConversionError {
    fn from(error: dreamvm_etf::EtfError) -> Self {
        Self(TermConversionErrorKind::Etf(error))
    }
}

impl From<dreamvm_etf::SelectedEtfTermBuildRecipeFailure> for TermConversionError {
    fn from(error: dreamvm_etf::SelectedEtfTermBuildRecipeFailure) -> Self {
        Self(TermConversionErrorKind::Selected(error))
    }
}

/// The result of handling a raw call.
pub enum CallReply<S> {
    /// Suspend this call while BEAM runs as the service, then resume the
    /// original state and reply capability. Other callbacks wait.
    Apply(CallApply<S>),
    /// Suspend this call while a typed same-pid request completes.
    #[doc(hidden)]
    Request(CallRequest<S>),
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

/// Owned inputs and state for a suspended raw service call.
///
/// Construct this through [`CallReply::apply`], [`CallReply::apply_caught`],
/// or their owned-fun forms. Capture the original [`Call`] in the continuation
/// to reply exactly once after BEAM returns.
pub struct CallApply<S> {
    pub(crate) state: S,
    pub(crate) target: dreamvm_messaging::ProcessApplyTarget,
    pub(crate) arguments: dreamvm_node_substrate::ProcessApplyArguments,
    pub(crate) caught: bool,
    pub(crate) resume: Box<RawCallContinuation<S>>,
}

/// Prepared same-pid request retained by one serialized raw callback.
#[doc(hidden)]
pub struct CallRequest<S> {
    pub(crate) state: S,
    pub(crate) pending: Result<
        crate::process_tier::PreparedNativeProcessRequest,
        dreamvm_messaging::ProcessCallError,
    >,
    pub(crate) timeout: dreamvm_messaging::Timeout,
    pub(crate) resume: Box<RawCallRequestContinuation<S>>,
}

type RawCallRequestContinuation<S> = dyn FnOnce(
        S,
        Result<dreamvm_nif::OwnedTerm, dreamvm_messaging::ProcessCallError>,
        &mut Context<'_>,
    ) -> CallReply<S>
    + Send;

type RawCallContinuation<S> =
    dyn FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> CallReply<S> + Send;

/// The next action of a raw cast, info or continue callback.
///
/// State remains owned by this service. BEAM suspension serializes callbacks;
/// a continue instruction runs before the next mailbox message.
pub enum Action<S> {
    /// Keep serving messages with this state.
    Continue {
        /// State for the next callback.
        state: S,
    },
    /// Continue serving and arm the receive timeout.
    ContinueTimeout {
        /// State for the next callback.
        state: S,
        /// Timeout in milliseconds.
        after_ms: u64,
    },
    /// Hibernate until the next message.
    Hibernate {
        /// State retained across hibernation.
        state: S,
    },
    /// Run another continue callback before receiving mail.
    ContinueWith {
        /// State for the continue callback.
        state: S,
        /// Owned continue instruction.
        cont: EtfTerm,
    },
    /// Stop and pass the state and reason to termination.
    Stop {
        /// Exact process exit reason.
        reason: EtfTerm,
        /// State passed to termination.
        state: S,
    },
    /// Suspend for same-pid BEAM work, then resume the original state.
    /// Construct through [`Self::apply`] or its caught and owned-fun forms.
    Apply(ActionApply<S>),
    /// Suspend while a typed same-pid request completes.
    #[doc(hidden)]
    Request(ActionRequest<S>),
}

/// Owned state, inputs and one-shot continuation of a raw callback.
///
/// Construct through [`Action::apply`] or its caught and owned-fun forms.
/// The continuation borrows a fresh context after the original home returns.
pub struct ActionApply<S> {
    pub(crate) state: S,
    pub(crate) target: dreamvm_messaging::ProcessApplyTarget,
    pub(crate) arguments: dreamvm_node_substrate::ProcessApplyArguments,
    pub(crate) caught: bool,
    pub(crate) resume: Box<RawActionContinuation<S>>,
}

/// Prepared same-pid request retained by one serialized raw callback.
#[doc(hidden)]
pub struct ActionRequest<S> {
    pub(crate) state: S,
    pub(crate) pending: Result<
        crate::process_tier::PreparedNativeProcessRequest,
        dreamvm_messaging::ProcessCallError,
    >,
    pub(crate) timeout: dreamvm_messaging::Timeout,
    pub(crate) resume: Box<RawActionRequestContinuation<S>>,
}

type RawActionRequestContinuation<S> = dyn FnOnce(
        S,
        Result<dreamvm_nif::OwnedTerm, dreamvm_messaging::ProcessCallError>,
        &mut Context<'_>,
    ) -> Action<S>
    + Send;

type RawActionContinuation<S> =
    dyn FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Action<S> + Send;

impl<S> Action<S> {
    pub(crate) fn retire_unpublished(self) -> S {
        use crate::process_tier::{
            retire_native_home_value as retire, retire_process_apply_arguments,
        };
        match self {
            Self::Continue { state }
            | Self::ContinueTimeout { state, .. }
            | Self::Hibernate { state } => state,
            Self::ContinueWith { state, cont } => {
                retire(cont);
                state
            }
            Self::Stop { state, reason } => {
                retire(reason);
                state
            }
            Self::Apply(apply) => {
                retire(apply.target);
                retire_process_apply_arguments(apply.arguments);
                retire(apply.resume);
                apply.state
            }
            Self::Request(request) => {
                retire(request.pending);
                retire(request.resume);
                request.state
            }
        }
    }
}

impl<S> CallReply<S> {
    pub(crate) fn retire_unpublished(self) -> S {
        use crate::process_tier::{
            retire_native_home_value as retire, retire_process_apply_arguments,
        };
        match self {
            Self::Reply(reply) | Self::ReplyHibernate(reply) => {
                retire(reply.reply_to);
                retire(reply.reply_term);
                reply.state
            }
            Self::ReplyTimeout(reply) => {
                retire(reply.reply_to);
                retire(reply.reply_term);
                reply.state
            }
            Self::Stop(reply) => {
                retire(reply.reply_to);
                retire(reply.reply_term);
                retire(reply.reason);
                reply.state
            }
            Self::StopNoReply { state, reason } => {
                retire(reason);
                state
            }
            Self::Defer { state }
            | Self::DeferTimeout { state, .. }
            | Self::DeferHibernate { state } => state,
            Self::Apply(apply) => {
                retire(apply.target);
                retire_process_apply_arguments(apply.arguments);
                retire(apply.resume);
                apply.state
            }
            Self::Request(request) => {
                retire(request.pending);
                retire(request.resume);
                request.state
            }
        }
    }
}

impl<S: 'static> Action<S> {
    /// Run a prepared generated import under this service's original process.
    ///
    /// Prepare with the generated `function_prepare(context, arguments)` during
    /// the callback. Inputs retire before this action retains the owned recipe.
    /// Other callbacks wait until its one-shot continuation returns. The action
    /// preserves the original state and reply capability. Process termination
    /// suppresses the continuation and releases its retained captures.
    pub fn import<T: dreamvm_nif::Decode + 'static>(
        state: S,
        call: dreamvm_nif::imports::ProcessImport<T>,
        resume: impl FnOnce(S, Result<T, dreamvm_nif::ImportError>, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        let (registration, arguments) = call.into_parts();
        Self::apply_arguments(
            state,
            crate::process_tier::process_import_target(registration),
            crate::process_tier::process_import_arguments(registration, arguments),
            true,
            move |state, result, context| {
                resume(
                    state,
                    result
                        .map_err(|failure| {
                            crate::process_tier::process_import_failure(failure, registration)
                        })
                        .and_then(dreamvm_nif::imports::decode_process_import),
                    context,
                )
            },
        )
    }

    /// Send a typed request from this service process and resume its serialized
    /// callback with the reply or exact request error.
    ///
    /// The request uses an ordinary OTP `'$gen_call'` envelope and one
    /// cancellable monitor-alias transaction. Global and `via` names resolve
    /// under this pid before the timeout begins. Other callbacks wait until
    /// this one-shot continuation returns its next action. Dropping the
    /// service retires the wait through the original process owner.
    pub fn call<Q, D>(
        state: S,
        context: &mut Context<'_>,
        destination: D,
        request: Q,
        timeout: impl Into<dreamvm_messaging::Timeout>,
        resume: impl FnOnce(
            S,
            Result<Q::Reply, dreamvm_messaging::ProcessCallError>,
            &mut Context<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self
    where
        Q: dreamvm_messaging::Request,
        D: dreamvm_messaging::IntoDest,
    {
        let pending = crate::process_tier::prepare_native_process_request(
            if matches!(context.purpose, CallbackPurpose::Live) {
                context.mailbox.clone()
            } else {
                None
            },
            context.host_op_tx,
            context.service_pid,
            destination,
            request,
        );
        Self::Request(ActionRequest {
            state,
            pending,
            timeout: timeout.into(),
            resume: Box::new(move |state, result, context| {
                resume(
                    state,
                    result.and_then(crate::node::decode_native_process_request_reply::<Q::Reply>),
                    context,
                )
            }),
        })
    }

    /// Call an exported BEAM function as this service, then resume with
    /// the original state and an independently owned result or admission error.
    ///
    /// The continuation owns the state until it returns its next action.
    /// No other service callback runs while BEAM is active. An uncaught
    /// exception terminates the service without invoking this continuation.
    /// Initial targets use ordinary loading and error-handler rules; embedded
    /// runtimes admit code explicitly. Without `beam`, the continuation
    /// receives `Unavailable`.
    pub fn apply(
        state: S,
        module: Atom,
        function: Atom,
        arguments: Vec<dreamvm_nif::OwnedTerm>,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            state,
            dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
            arguments,
            false,
            resume,
        )
    }

    /// Call a BEAM function and resume with exact caught exceptions
    /// as well as normal results, preserving the original call capability.
    pub fn apply_caught(
        state: S,
        module: Atom,
        function: Atom,
        arguments: Vec<dreamvm_nif::OwnedTerm>,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            state,
            dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
            arguments,
            true,
            resume,
        )
    }

    /// Call an owned local or external fun as this service. The initial BEAM
    /// target follows ordinary loading rules; embedded runtimes admit code
    /// explicitly. Builtin funs need no loaded OTP wrapper. An
    /// uncaught exception terminates the service without invoking `resume`.
    pub fn apply_fun(
        state: S,
        fun: dreamvm_nif::OwnedTerm,
        arguments: Vec<dreamvm_nif::OwnedTerm>,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            state,
            dreamvm_messaging::ProcessApplyTarget::Fun(fun),
            arguments,
            false,
            resume,
        )
    }

    /// Call an owned BEAM fun and resume with normal results or exact caught
    /// exceptions. Invalid fun and arity errors include the runtime's real
    /// `dreamvm_native_apply:apply/2` entry frame; accepted tails discard it.
    pub fn apply_fun_caught(
        state: S,
        fun: dreamvm_nif::OwnedTerm,
        arguments: Vec<dreamvm_nif::OwnedTerm>,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            state,
            dreamvm_messaging::ProcessApplyTarget::Fun(fun),
            arguments,
            true,
            resume,
        )
    }

    fn apply_target(
        state: S,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: Vec<dreamvm_nif::OwnedTerm>,
        caught: bool,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_arguments(
            state,
            target,
            dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
            caught,
            resume,
        )
    }

    fn apply_arguments(
        state: S,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::Apply(ActionApply {
            state,
            target,
            arguments,
            caught,
            resume: Box::new(resume),
        })
    }
}

impl<S: 'static> CallReply<S> {
    /// Run a prepared generated import under this service's original process.
    ///
    /// Prepare with the generated `function_prepare(context, arguments)` during
    /// the callback. Inputs retire before this action retains the owned recipe.
    /// Other callbacks wait until its one-shot continuation returns. The action
    /// preserves the original state and reply capability. Process termination
    /// suppresses the continuation and releases its retained captures.
    pub fn import<T: dreamvm_nif::Decode + 'static>(
        state: S,
        call: dreamvm_nif::imports::ProcessImport<T>,
        resume: impl FnOnce(S, Result<T, dreamvm_nif::ImportError>, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        let (registration, arguments) = call.into_parts();
        Self::apply_arguments(
            state,
            crate::process_tier::process_import_target(registration),
            crate::process_tier::process_import_arguments(registration, arguments),
            true,
            move |state, result, context| {
                resume(
                    state,
                    result
                        .map_err(|failure| {
                            crate::process_tier::process_import_failure(failure, registration)
                        })
                        .and_then(dreamvm_nif::imports::decode_process_import),
                    context,
                )
            },
        )
    }

    /// Call a typed service request under this service's original pid.
    ///
    /// The request uses the resident monitor-alias protocol. Global and `via`
    /// destinations resolve under this pid before the timeout begins. The
    /// continuation owns state until the reply or exact `ProcessCallError` is
    /// available; no other callback runs in the meantime. Timeout or request
    /// cancellation leaves accepted target work running. Direct local
    /// destinations work without BEAM execution.
    pub fn call<Q, D>(
        state: S,
        context: &mut Context<'_>,
        destination: D,
        request: Q,
        timeout: impl Into<dreamvm_messaging::Timeout>,
        resume: impl FnOnce(
            S,
            Result<Q::Reply, dreamvm_messaging::ProcessCallError>,
            &mut Context<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self
    where
        Q: dreamvm_messaging::Request,
        D: dreamvm_messaging::IntoDest,
    {
        let pending = crate::process_tier::prepare_native_process_request(
            context.mailbox.clone(),
            context.host_op_tx,
            context.service_pid,
            destination,
            request,
        );
        Self::Request(CallRequest {
            state,
            pending,
            timeout: timeout.into(),
            resume: Box::new(move |state, result, context| {
                resume(
                    state,
                    result.and_then(crate::node::decode_native_process_request_reply::<Q::Reply>),
                    context,
                )
            }),
        })
    }

    /// Call an exported BEAM function as this service, then resume with
    /// the original state and an independently owned result or admission error.
    ///
    /// Capture the original [`Call`] or [`ReplyTo`] in `resume` to answer it.
    /// No other service callback runs while BEAM is active. An uncaught
    /// exception terminates the service without invoking this continuation.
    /// Initial targets use ordinary loading and error-handler rules; embedded
    /// runtimes admit code explicitly. Without `beam`, the continuation
    /// receives `Unavailable`.
    pub fn apply(
        state: S,
        module: Atom,
        function: Atom,
        arguments: Vec<dreamvm_nif::OwnedTerm>,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            state,
            dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
            arguments,
            false,
            resume,
        )
    }

    /// Call a BEAM function and resume with exact caught exceptions
    /// as well as normal results, preserving the original call capability.
    pub fn apply_caught(
        state: S,
        module: Atom,
        function: Atom,
        arguments: Vec<dreamvm_nif::OwnedTerm>,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            state,
            dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
            arguments,
            true,
            resume,
        )
    }

    /// Call an owned local or external fun as this service. The initial BEAM
    /// target follows ordinary loading rules; embedded runtimes admit code
    /// explicitly. Builtin funs need no loaded OTP wrapper. An
    /// uncaught exception terminates the service without invoking `resume`.
    pub fn apply_fun(
        state: S,
        fun: dreamvm_nif::OwnedTerm,
        arguments: Vec<dreamvm_nif::OwnedTerm>,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            state,
            dreamvm_messaging::ProcessApplyTarget::Fun(fun),
            arguments,
            false,
            resume,
        )
    }

    /// Call an owned BEAM fun and resume with normal results or exact caught
    /// exceptions. Invalid fun and arity errors include the runtime's real
    /// `dreamvm_native_apply:apply/2` entry frame; accepted tails discard it.
    pub fn apply_fun_caught(
        state: S,
        fun: dreamvm_nif::OwnedTerm,
        arguments: Vec<dreamvm_nif::OwnedTerm>,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            state,
            dreamvm_messaging::ProcessApplyTarget::Fun(fun),
            arguments,
            true,
            resume,
        )
    }

    fn apply_target(
        state: S,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: Vec<dreamvm_nif::OwnedTerm>,
        caught: bool,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_arguments(
            state,
            target,
            dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
            caught,
            resume,
        )
    }

    fn apply_arguments(
        state: S,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
        resume: impl FnOnce(S, dreamvm_messaging::ProcessApplyResult, &mut Context<'_>) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::Apply(CallApply {
            state,
            target,
            arguments,
            caught,
            resume: Box::new(resume),
        })
    }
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
    ) -> Action<Self::State> {
        Action::Stop {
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
    ///
    /// A cast holding a native resource has no [`EtfTerm`] form; it is
    /// dropped and never reaches this callback.
    fn handle_cast(
        state: Self::State,
        msg: EtfTerm,
        context: &mut Context<'_>,
    ) -> Action<Self::State>;

    /// Handle any other mailbox message.
    ///
    /// A message holding a native resource has no [`EtfTerm`] form; it is
    /// dropped and never reaches this callback.
    fn handle_info(
        state: Self::State,
        msg: EtfTerm,
        context: &mut Context<'_>,
    ) -> Action<Self::State>;

    /// Handle an OTP `sys` request under the serialized service owner.
    ///
    /// Explicit replies and the returned state are preserved. An ignored
    /// suspend, resume or status request uses the driver's standard response.
    /// Suspend and resume always change the driver's receive mode, including
    /// when this hook returns its own reply. This hook remains available while
    /// suspended; ordinary call, cast, info and continue callbacks do not run.
    /// Other ignored system requests receive no reply.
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
#[cfg(feature = "beam")]
struct RawServiceRuntime {
    accounting: Option<dreamvm_alloc::AccountingContext>,
    handle: Option<Handle>,
    query: Option<dreamvm_node_substrate::QueryHandle>,
    blocking_pool: Arc<dreamvm_resources::blocking_pool::BlockingPoolAccounting>,
    os_monitor: Arc<dreamvm_resources::os_monitor::OsMonitorState>,
    cancellation: Option<tokio::sync::watch::Receiver<bool>>,
}

#[derive(Clone)]
pub(crate) struct ReplyRouter {
    host_op_tx: RuntimeHostEffects,
    pid_gen: Arc<PidGenerator>,
    service_pid: Option<DreamPid>,
    native_mailbox: Option<Arc<crate::process_tier::NativeMailbox>>,
    #[cfg(feature = "beam")]
    runtime: RawServiceRuntime,
}

impl ReplyRouter {
    pub(crate) fn from_scheduler(sched: &dreamvm_sched::Scheduler, runtime: &Handle) -> Self {
        let _ = runtime;
        Self {
            host_op_tx: RuntimeHostEffects::trusted(sched.host_op_sender()),
            pid_gen: sched.arc_pid_gen(),
            service_pid: None,
            native_mailbox: None,
            #[cfg(feature = "beam")]
            runtime: RawServiceRuntime {
                accounting: Some(
                    sched
                        .vm_registries()
                        .memory_accounting
                        .context(dreamvm_alloc::AllocationCategory::Other),
                ),
                handle: Some(runtime.clone()),
                query: Some(dreamvm_node_substrate::QueryHandle::new(
                    sched.substrate_query_sender(),
                )),
                blocking_pool: Arc::clone(&sched.vm_registries().blocking_pool),
                os_monitor: Arc::clone(&sched.vm_registries().os_monitor),
                cancellation: None,
            },
        }
    }

    pub(crate) fn from_resident_runtime(
        resident: &dreamvm_sched::ResidentRuntime,
        runtime: &Handle,
    ) -> Self {
        let _ = runtime;
        Self {
            host_op_tx: RuntimeHostEffects::resident(resident.resident_effects()),
            pid_gen: resident.pid_generator(),
            service_pid: None,
            native_mailbox: None,
            #[cfg(feature = "beam")]
            runtime: RawServiceRuntime {
                accounting: resident.allocation_context(),
                handle: Some(runtime.clone()),
                query: Some(resident.query_handle()),
                blocking_pool: resident.blocking_pool_accounting(),
                os_monitor: resident.os_monitor_state(),
                cancellation: None,
            },
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn bind_cancellation(&mut self, cancellation: tokio::sync::watch::Receiver<bool>) {
        self.runtime.cancellation = Some(cancellation);
    }

    pub(crate) fn bind_mailbox(&mut self, mailbox: Arc<crate::process_tier::NativeMailbox>) {
        self.native_mailbox = Some(mailbox);
    }

    pub(crate) fn native_mailbox(&self) -> Option<&Arc<crate::process_tier::NativeMailbox>> {
        self.native_mailbox.as_ref()
    }

    pub(crate) fn effects(&self) -> &RuntimeHostEffects {
        &self.host_op_tx
    }

    pub(crate) fn native_home_is_live(&self) -> bool {
        self.native_mailbox
            .as_ref()
            .expect("service driver binds its resident endpoint before callbacks")
            .ensure_live()
            .is_ok()
    }

    pub(crate) async fn apply(
        &self,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> dreamvm_messaging::ProcessApplyResult {
        self.native_mailbox
            .as_ref()
            .expect("service driver binds its resident endpoint before callbacks")
            .apply(
                &self.host_op_tx,
                self.service_pid
                    .as_ref()
                    .expect("service pid is bound before callbacks"),
                target,
                arguments,
                caught,
            )
            .await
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

impl dreamvm_nif::imports::PrepareProcessImportHost for Context<'_> {
    fn prepare_process_import<A: dreamvm_nif::imports::ProcessImportArguments>(
        &mut self,
        registration: &dreamvm_nif::imports::BeamImportRegistration,
        arguments: A,
    ) -> Result<dreamvm_nif::EncodeRecipeTransfer, dreamvm_nif::ImportError> {
        crate::process_tier::prepare_original_process_arguments(
            self.host_op_tx,
            self.mailbox.as_deref(),
            self.service_pid,
            arguments,
        )
        .map_err(|failure| crate::process_tier::process_import_failure(failure, registration))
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

    fn router_in_domain(
        identity_domain: dreamvm_term::VmIdentityDomain,
    ) -> (
        ReplyRouter,
        mpsc::Receiver<HostOp>,
        dreamvm_process::ProcessTable,
    ) {
        let (tx, rx) = mpsc::channel();
        let table = dreamvm_process::ProcessTable::new_in_domain(
            Arc::new(AtomTable::new(1_024)),
            identity_domain.clone(),
        );
        let directory = table.pid_directory_handle();
        let (service_pid, _) = directory
            .publish_observation_fixture()
            .expect("publish callback test subject");
        let mut router = ReplyRouter {
            host_op_tx: RuntimeHostEffects::trusted(
                HostOpSender::without_wake_in_domain(tx, identity_domain)
                    .with_pid_directory(directory),
            ),
            pid_gen: Arc::new(PidGenerator::new()),
            service_pid: None,
            native_mailbox: None,
            #[cfg(feature = "beam")]
            runtime: RawServiceRuntime {
                accounting: None,
                handle: None,
                query: None,
                blocking_pool: Arc::default(),
                os_monitor: Arc::default(),
                cancellation: None,
            },
        };
        router.bind_pid(&service_pid.to_erly());
        (router, rx, table)
    }

    fn router_on(
        node: &str,
    ) -> (
        ReplyRouter,
        mpsc::Receiver<HostOp>,
        dreamvm_process::ProcessTable,
    ) {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let live_node = erly_symbols::NodeName::parse(node).expect("valid node name");
        let incarnation = identity_domain
            .begin_distribution_incarnation()
            .expect("begin callback test incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::select(live_node, 0);
        identity_domain
            .activate_distribution(&incarnation, &mut reservation)
            .expect("activate callback test identity");
        drop(incarnation);
        router_in_domain(identity_domain)
    }

    fn take_send_destination(rx: &mpsc::Receiver<HostOp>) -> SendDest {
        match rx.recv().expect("queued send") {
            HostOp::Resident { op, .. } => match *op {
                dreamvm_node_substrate::ResidentHostOp::SendSource { dest, .. } => dest,
                other => panic!("expected selected send operation, got {other:?}"),
            },
            other => panic!("expected selected send operation, got {other:?}"),
        }
    }

    // Keep distributed test nodes distinct: the nested-payload regression
    // deliberately classifies the next creation as external, which must be
    // allowed to win over a concurrent pending reservation for that pair.
    #[test]
    fn effects_queue_in_callback_order() {
        let (router, rx, _table) = router_on("raw-effects@host");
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

        assert!(matches!(
            rx.recv().expect("send"),
            HostOp::Resident { op, .. }
                if matches!(*op, dreamvm_node_substrate::ResidentHostOp::SendSource { .. })
        ));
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
            HostOp::Resident { op, .. }
                if matches!(
                    *op,
                    dreamvm_node_substrate::ResidentHostOp::ArmNativeTimerSource {
                        ref ref_,
                        wrapped: false,
                        deferred: false,
                        ack: None,
                        ..
                    } if *ref_ == timer
                )
        ));
        assert!(matches!(
            rx.recv().expect("cancel"),
            HostOp::Resident { op, .. }
                if matches!(
                    *op,
                    dreamvm_node_substrate::ResidentHostOp::CancelNativeTimer {
                        ref ref_,
                        ack: None,
                    } if *ref_ == timer
                )
        ));
    }

    #[test]
    fn send_classifies_against_each_published_node_identity() {
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let original_node = identity_domain.wire_identity().node().clone();
        let (router, rx, _table) = router_in_domain(identity_domain.clone());
        let mut context = Context::new(&router);
        let name = atom("scoped_send_target");
        let message = EtfTerm::Nil;

        let local_pid = local_pid(&router, 17);
        context
            .send(EtfTerm::Pid(local_pid), message.clone())
            .expect("local pid destination queues");
        assert!(matches!(take_send_destination(&rx), SendDest::LocalPid(_)));

        context
            .send(EtfTerm::Atom(name.clone()), message.clone())
            .expect("registered-name destination queues");
        assert_eq!(
            take_send_destination(&rx),
            SendDest::LocalName(name.clone())
        );

        let tuple_destination = |node: &erly_symbols::NodeName| {
            EtfTerm::Tuple(vec![
                EtfTerm::Atom(name.clone()),
                EtfTerm::Atom(node.as_atom().clone()),
            ])
        };
        context
            .send(tuple_destination(&original_node), message.clone())
            .expect("the initial local-node tuple queues");
        assert_eq!(
            take_send_destination(&rx),
            SendDest::LocalName(name.clone())
        );

        let incarnation = identity_domain
            .begin_distribution_incarnation()
            .expect("reserve the allowed first distribution activation");
        let next_node = erly_symbols::NodeName::parse("raw-send-next@host")
            .expect("valid replacement identity");
        let mut reservation = dreamvm_term::NodeIdentityReservation::select(next_node.clone(), 0);
        identity_domain
            .activate_distribution(&incarnation, &mut reservation)
            .expect("publish the new live identity");

        context
            .send(tuple_destination(&next_node), message.clone())
            .expect("the newly published local-node tuple queues");
        assert_eq!(
            take_send_destination(&rx),
            SendDest::LocalName(name.clone())
        );

        context
            .send(tuple_destination(&original_node), message)
            .expect("the previous node is now a remote destination");
        assert_eq!(
            take_send_destination(&rx),
            SendDest::RemoteName {
                node: original_node,
                name: name.clone(),
            }
        );

        let invalid = EtfTerm::Binary(b"not a destination".to_vec());
        assert!(matches!(
            context.send(invalid.clone(), EtfTerm::Nil),
            Err(EffectError::InvalidDestination(value)) if value == invalid
        ));
        assert!(rx.try_recv().is_err(), "invalid destinations queue no send");
    }

    #[test]
    fn invalid_values_and_closed_vm_return_typed_errors_without_queueing() {
        let (router, rx, _table) = router_on("raw-invalid@host");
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
        let (router, rx, _table) = router_on("nonode@nohost");
        let mut context = Context::new(&router);

        assert!(matches!(
            context.monitor(Pid::new(atom("peer@host"), 1, 0, 0)),
            Err(EffectError::RemoteUnsupported)
        ));
        assert!(rx.try_recv().is_err(), "rejected monitor must not queue");
    }

    #[test]
    fn demonitor_queues_a_foreign_ref_for_idempotent_local_cleanup() {
        let (router, rx, _table) = router_on("nonode@nohost");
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
