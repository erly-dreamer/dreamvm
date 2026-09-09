//! Typed callbacks for Rust services that behave like ordinary BEAM gen_servers.
//!
//! [`TypedGenServer`] owns its state and receives decoded calls, casts, and info
//! messages through `&mut self`. The same [`Request`] type can be used by the
//! service, a Rust [`Node::call`](crate::Node::call), and an Elixir
//! `GenServer.call/3`. The callback body does not need to unpack raw ETF terms.
//!
//! [`Node::spawn_typed_gen_server`](crate::Node::spawn_typed_gen_server) shares
//! the raw [`GenServer`] host's lifecycle machinery while keeping messages as
//! DREAM terms through typed decode, callback dispatch, and reply encoding.
//! Registration, links, monitors, timeouts, supervision, and the ordinary
//! gen_server wire format therefore behave the same on both paths. Authors who
//! need direct ETF access implement [`GenServer`] and use
//! [`ServiceSpec::gen_server`](crate::ServiceSpec::gen_server).
//!
//! Messages outside the declared protocol go to channel-specific foreign
//! callbacks. The safe defaults stop on an unknown call with
//! `{bad_call, Request}`, and drop unknown casts and info messages. Override a
//! callback when an open protocol is intentional.

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_etf::{dream_to_etf, dream_to_etf_for_format};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_messaging::Dest;
use dreamvm_messaging::{IntoDest, ProcessEffectError, ProcessMonitor, ReplyTo, Request};
use dreamvm_nif::{ConvError, Decode, Encode, OwnedTerm};
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
use dreamvm_nif::{ConvErrorKind, encode_to_term};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_nif::{Inspect, TermRef, encode_owned_to_term};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_nif::{OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession};
#[cfg(test)]
use dreamvm_node_substrate::HostOpSender;
use dreamvm_node_substrate::{DreamSubstrateTx, HostMonitorTarget, HostOp, SubstrateError};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::{SelectedHostSendSource, SelectedNativeExitSource, SendDest};
use dreamvm_process::PidGenerator;
use dreamvm_term::{OffHeapTerm, Pid as DreamPid, Ref as DreamRef, Term as DreamTerm};
use erly_etf::Term as EtfTerm;
use erly_genserver_core::{CallReply, GenServer, GenServerError, SysReply, SystemMessage};
use erly_symbols::Atom;
#[cfg(test)]
use erly_symbols::{Pid as ErlPid, Ref as ErlRef};
use tokio::runtime::Handle;

use dreamvm_sched::{ChildAdmission, ChildSeat, ResidentRuntimeReceiver, Scheduler};

use crate::HibernateAfter;
use crate::RuntimeHostEffects;
use crate::gen_server_host::{
    ContinueControl, HostedDriver, HostedHibernateDriver, ReceiveTimeout, ReceiveTimeoutArm, Served,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::gen_server_host::{begin_hosted_exit_term, complete_hosted_exit_term};
use crate::hibernate::Hibernate;

// The cast / info reply enums are shared verbatim with the raw home -- a cast or
// info callback answers no caller, so there is no reply term to type and nothing
// the codec would add. Re-exported so a `TypedGenServer` author names them
// without a direct `erly-genserver-core` dependency.
pub use erly_genserver_core::{CastReply, InfoReply};

/// VM effects available while a typed service callback is running.
///
/// The context is borrowed for one callback. It cannot be cloned, sent to
/// another thread, or retained in service state. Successful methods enqueue
/// work on the service's ordered VM lane and return immediately. The scheduler
/// may apply queued work before the callback returns, while effects queued
/// through this context retain their enqueue order. Callback code never waits
/// for scheduler acknowledgement.
///
/// ```compile_fail
/// use dreamvm_host_runtime::ServiceContext;
/// fn require_send<T: Send>() {}
/// require_send::<ServiceContext<'static>>();
/// ```
///
/// ```compile_fail
/// use dreamvm_host_runtime::ServiceContext;
/// fn require_sync<T: Sync>() {}
/// require_sync::<ServiceContext<'static>>();
/// ```
///
/// ```compile_fail
/// use dreamvm_host_runtime::ServiceContext;
/// fn require_clone<T: Clone>() {}
/// require_clone::<ServiceContext<'static>>();
/// ```
pub struct ServiceContext<'a> {
    host_op_tx: &'a RuntimeHostEffects,
    service_pid: &'a dreamvm_term::Pid,
    _callback_scope: PhantomData<Rc<()>>,
}

impl std::fmt::Debug for ServiceContext<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceContext")
            .field("self_pid", self.service_pid)
            .finish_non_exhaustive()
    }
}

impl<'a> ServiceContext<'a> {
    fn new(router: &'a TypedReplyRouter) -> Self {
        Self {
            host_op_tx: &router.host_op_tx,
            service_pid: router
                .service_pid
                .as_ref()
                .expect("typed callback context is bound before callbacks run"),
            _callback_scope: PhantomData,
        }
    }

    /// This service's BEAM pid.
    pub fn self_pid(&self) -> &dreamvm_term::Pid {
        self.service_pid
    }

    /// Queue a typed message to a pid or registered name.
    ///
    /// A successful return means the VM accepted the effect, not that the
    /// recipient consumed it. Sending to a dead pid therefore succeeds, as it
    /// does for BEAM's `!` operator.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::UnroutableDestination`] for `global` or
    /// `via` destinations and [`ProcessEffectError::VmStopped`] after the VM
    /// closes its effect lane.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send(
        &mut self,
        destination: impl IntoDest,
        message: impl Encode,
    ) -> Result<(), ProcessEffectError> {
        crate::process_tier::send_from_process_home(
            self.service_pid,
            self.host_op_tx,
            destination,
            message,
        )
    }

    /// Queue an owned typed message without constructing a resident term
    /// off-slot.
    ///
    /// A successful return means the selected scheduler accepted one semantic
    /// source at its FIFO cutoff. Encoding and publication happen later under
    /// the service's resident authority. A later fatal failure exits the
    /// service; it cannot retroactively fail this enqueue-only call.
    ///
    /// Borrowed payloads, `Rc` values, and encoders tied to thread-local state
    /// cannot cross this boundary.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::UnroutableDestination`] for `global` or
    /// `via` destinations and [`ProcessEffectError::VmStopped`] when the
    /// scheduler cannot accept the source.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send(
        &mut self,
        destination: impl IntoDest,
        message: impl Encode + Send + 'static,
    ) -> Result<(), ProcessEffectError> {
        let destination = match destination.into_dest() {
            Dest::Pid(pid) if pid.local_parts(self.host_op_tx.identity_domain()).is_some() => {
                SendDest::LocalPid(pid)
            }
            Dest::Pid(pid) => SendDest::RemotePid(pid),
            Dest::Alias(alias_ref)
                if alias_ref
                    .local_parts(self.host_op_tx.identity_domain())
                    .is_some() =>
            {
                SendDest::LocalAliasRef { alias_ref }
            }
            Dest::Alias(alias_ref) => SendDest::AliasRef { alias_ref },
            Dest::Name(name) => SendDest::LocalName(name),
            Dest::NameOnNode(name, node) if node == self.host_op_tx.live_node() => {
                SendDest::LocalName(name)
            }
            Dest::NameOnNode(name, node) => SendDest::RemoteName { node, name },
            Dest::Global(_) | Dest::Via(..) => {
                return Err(ProcessEffectError::UnroutableDestination);
            }
        };
        let source = SelectedHostSendSource::from_typed(message);
        self.host_op_tx
            .send_selected_host_source(self.service_pid.clone(), destination, source)
            .map_err(|source| {
                drop(source);
                ProcessEffectError::VmStopped
            })
    }

    /// Queue a typed message back to this service.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] after the VM closes its
    /// effect lane. The destination is always this service's own pid, so
    /// [`ProcessEffectError::UnroutableDestination`] (the `global`/`via`
    /// case [`send`](Self::send) can hit) cannot occur here.
    pub fn send_self(
        &mut self,
        message: impl Encode + Send + 'static,
    ) -> Result<(), ProcessEffectError> {
        self.send(self.service_pid, message)
    }

    /// Monitor a process and return the handle carried by its later `DOWN`.
    ///
    /// Monitoring is asynchronous, as it is on the BEAM: the returned handle
    /// is valid once the effect is queued, and a missing process is reported
    /// through an ordinary `DOWN` message with reason `noproc`. A disconnected
    /// remote node reports `noconnection` through the same path.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] when an unnamed VM
    /// has no distribution carrier, or [`ProcessEffectError::VmStopped`] when
    /// the VM closes its effect lane.
    pub fn monitor(
        &mut self,
        target: dreamvm_term::Pid,
    ) -> Result<ProcessMonitor, ProcessEffectError> {
        if !crate::gen_server_host::callback_can_route_pid(
            self.host_op_tx,
            self.service_pid,
            &target,
        ) {
            return Err(ProcessEffectError::RemoteUnsupported);
        }
        let reference = crate::process_tier::fresh_process_ref(self.host_op_tx.identity_domain());
        self.host_op_tx
            .send(HostOp::Monitor {
                from: self.service_pid.clone(),
                target: HostMonitorTarget::Pid(target),
                ref_: reference.clone(),
                deferred: false,
                ack: None,
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        Ok(ProcessMonitor::new(reference))
    }

    /// Stop a monitor owned by this service.
    ///
    /// This is the enqueue-only `demonitor/1` shape: it is idempotent, does
    /// not report whether the monitor was active, and does not flush a `DOWN`
    /// message already in the mailbox. Ownership is decided by this service's
    /// monitor set; a handle created by another process or VM is not present
    /// there and is therefore a no-op.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] after the VM closes its
    /// effect lane.
    pub fn demonitor(&mut self, monitor: &ProcessMonitor) -> Result<(), ProcessEffectError> {
        self.host_op_tx
            .send(HostOp::Demonitor {
                from: self.service_pid.clone(),
                ref_: monitor.reference().clone(),
                ack: None,
            })
            .map_err(|_| ProcessEffectError::VmStopped)
    }

    /// Queue a one-shot timer that sends `{timeout, Ref, Message}`.
    ///
    /// The scheduler uses millisecond precision. A nonzero fractional
    /// millisecond rounds up, so the timer cannot fire earlier than requested.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] when `destination`
    /// resolves to a pid or registered name on another node,
    /// [`ProcessEffectError::UnroutableDestination`] for a `global` or `via`
    /// destination, or [`ProcessEffectError::VmStopped`] after the VM closes
    /// its effect lane.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn start_timer(
        &mut self,
        destination: impl IntoDest,
        delay: Duration,
        message: impl Encode,
    ) -> Result<DreamRef, ProcessEffectError> {
        self.arm_timer(destination, delay, message, true)
    }

    /// Queue a selected one-shot timer from a scheduler-prepared source.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn start_timer<T>(
        &mut self,
        destination: impl IntoDest,
        delay: Duration,
        message: T,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.arm_timer(destination, delay, message, true)
    }

    /// Queue a one-shot timer that sends the bare typed message.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] when `destination`
    /// resolves to a pid or registered name on another node,
    /// [`ProcessEffectError::UnroutableDestination`] for a `global` or `via`
    /// destination, or [`ProcessEffectError::VmStopped`] after the VM closes
    /// its effect lane.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send_after(
        &mut self,
        destination: impl IntoDest,
        delay: Duration,
        message: impl Encode,
    ) -> Result<DreamRef, ProcessEffectError> {
        self.arm_timer(destination, delay, message, false)
    }

    /// Queue a selected one-shot timer which delivers the bare message.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_after<T>(
        &mut self,
        destination: impl IntoDest,
        delay: Duration,
        message: T,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.arm_timer(destination, delay, message, false)
    }

    /// Queue cancellation of a timer.
    ///
    /// Cancellation is idempotent and enqueue-only. It does not wait for the
    /// scheduler to report whether the timer remained active.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] after the VM closes its
    /// effect lane.
    pub fn cancel_timer(&mut self, timer: &DreamRef) -> Result<(), ProcessEffectError> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.host_op_tx
            .send(HostOp::CancelNativeTimer {
                ref_: timer.clone(),
                ack: None,
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        #[cfg(feature = "term-heap-kernel-migration")]
        self.host_op_tx
            .send_selected_native_timer_access(self.service_pid.clone(), timer.clone(), true, None)
            .map_err(|_| ProcessEffectError::VmStopped)?;
        Ok(())
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn arm_timer(
        &mut self,
        destination: impl IntoDest,
        delay: Duration,
        message: impl Encode,
        wrapped: bool,
    ) -> Result<DreamRef, ProcessEffectError> {
        let destination = crate::process_tier::timer_dest_to_term(
            self.host_op_tx.identity_domain(),
            &self.host_op_tx.live_node(),
            destination,
        )?;
        let reference = crate::process_tier::fresh_process_ref(self.host_op_tx.identity_domain());
        self.host_op_tx
            .send(HostOp::ArmNativeTimer {
                ref_: reference.clone(),
                dest: OffHeapTerm::detach(&destination),
                after_ms: crate::process_tier::duration_to_relative_ms(delay),
                msg: OffHeapTerm::detach(&encode_owned_to_term(message)),
                wrapped,
                deferred: false,
                ack: None,
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        Ok(reference)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn arm_timer<T>(
        &mut self,
        destination: impl IntoDest,
        delay: Duration,
        message: T,
        wrapped: bool,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        let destination = crate::process_tier::timer_dest_to_selected(
            self.host_op_tx.identity_domain(),
            &self.host_op_tx.live_node(),
            destination,
        )?;
        let reference = crate::process_tier::fresh_process_ref(self.host_op_tx.identity_domain());
        let source = SelectedHostSendSource::from_typed(message);
        self.host_op_tx
            .send_selected_native_timer_source(
                self.service_pid.clone(),
                reference.clone(),
                destination,
                crate::process_tier::duration_to_relative_ms(delay),
                source,
                wrapped,
                false,
                None,
            )
            .map_err(|source| {
                crate::retire_selected_host_send_source(source);
                ProcessEffectError::VmStopped
            })?;
        Ok(reference)
    }
}

/// The result of handling a typed call.
///
/// The layer encodes `R` directly into a DREAM term on the way out. Stop
/// reasons remain open terms through [`OwnedTerm`]: they flow to
/// [`TypedGenServer::terminate`] and linked peers without an ETF round trip.
///
pub enum TypedCallReply<R> {
    /// Reply now and continue serving messages.
    Reply(R),
    /// Reply now, continue, and arm a receive-timeout (OTP
    /// `{reply, R, S, Timeout}`).
    ReplyTimeout {
        /// The typed reply, encoded back through the envelope.
        reply: R,
        /// How long to wait before the receive-timeout fires.
        after: Duration,
    },
    /// Reply now, then hibernate until the next message arrives (OTP
    /// `{reply, R, S, hibernate}`).
    ///
    /// Use [`ServiceSpec::hibernating_typed`](crate::ServiceSpec::hibernating_typed)
    /// or [`ServiceStart::hibernating_typed`](crate::ServiceStart::hibernating_typed)
    /// with a [`TypedHibernate`] service to compact Rust state. An ordinary
    /// typed start retains the state and simply returns to its blocking wait.
    ReplyHibernate(R),
    /// Continue serving messages and reply with the future's value when it is
    /// ready (OTP `{noreply, State}` followed by `gen_server:reply/2`).
    ///
    /// Construct this action with [`TypedCallReply::defer`]. The future runs on
    /// the VM's Tokio runtime independently of the service's callback loop but
    /// remains owned by the service. A panic exits the service with
    /// `{rust_panic, Message}`; stopping the service cancels unfinished reply
    /// futures. A late reply after the caller's timeout is dropped through the
    /// original call alias, as it is for an ordinary BEAM gen_server.
    Defer(TypedDeferredReply<R>),
    /// Defer the reply and arm a receive timeout for the service.
    ///
    /// Construct this action with [`TypedCallReply::defer_timeout`].
    DeferTimeout {
        /// The future whose value will be sent to the caller.
        reply: TypedDeferredReply<R>,
        /// How long to wait before `timeout` is delivered to `handle_info` if
        /// no other message arrives first.
        after: Duration,
    },
    /// Defer the reply, then hibernate while waiting for the next message.
    ///
    /// Construct this action with [`TypedCallReply::defer_hibernate`].
    DeferHibernate(TypedDeferredReply<R>),
    /// Stop with a reply (OTP `{stop, Reason, R, S}`).
    ///
    /// DREAM runs [`TypedGenServer::terminate`] first, matching OTP, and still
    /// sends the reply if that callback panics. The panic then follows the
    /// ordinary process-containment path.
    Stop {
        /// The typed reply, encoded back through the envelope.
        reply: R,
        /// The exit reason, delivered to [`TypedGenServer::terminate`].
        reason: OwnedTerm,
    },
    /// Stop without replying (OTP `{stop, Reason, S}` from `handle_call`). A
    /// monitored caller observes the process exit as `ServerDown(Reason)`.
    StopNoReply {
        /// The exit reason, delivered to [`TypedGenServer::terminate`].
        reason: OwnedTerm,
    },
    /// Selected default policy for an unmatched call. The scheduler builds
    /// `{bad_call, Request}` under the resident's exact root inventory before
    /// the termination callback and owner-exit transaction proceed. If that
    /// exact reason cannot be built or admitted, the runtime attempts to
    /// submit a `system_limit` terminal and skips the callback because its
    /// reason was never made available.
    #[cfg(feature = "term-heap-kernel-migration")]
    #[doc(hidden)]
    DefaultBadCall {
        /// Exact unmatched request owner.
        request: OwnedTerm,
    },
}

/// A type-erased future used by a deferred typed gen_server reply.
///
/// Service code normally creates this through [`TypedCallReply::defer`],
/// [`TypedCallReply::defer_timeout`], or
/// [`TypedCallReply::defer_hibernate`].
pub struct TypedDeferredReply<R> {
    future: Pin<Box<dyn Future<Output = R> + Send + 'static>>,
}

impl<R> TypedCallReply<R> {
    /// Continue serving messages and reply with `future`'s value when ready.
    ///
    /// The future is spawned after the callback returns and remains part of the
    /// service's failure boundary. A panic exits the service with
    /// `{rust_panic, Message}`, allowing monitored callers and supervisors to
    /// react promptly. Stopping the service or VM cancels unfinished deferred
    /// futures. Encode expected failures in the request's reply type instead of
    /// panicking.
    pub fn defer(future: impl Future<Output = R> + Send + 'static) -> Self {
        Self::Defer(TypedDeferredReply {
            future: Box::pin(future),
        })
    }

    /// Defer the reply and arm a receive timeout for the service.
    pub fn defer_timeout(
        future: impl Future<Output = R> + Send + 'static,
        after: Duration,
    ) -> Self {
        Self::DeferTimeout {
            reply: TypedDeferredReply {
                future: Box::pin(future),
            },
            after,
        }
    }

    /// Defer the reply, then hibernate while waiting for the next message.
    pub fn defer_hibernate(future: impl Future<Output = R> + Send + 'static) -> Self {
        Self::DeferHibernate(TypedDeferredReply {
            future: Box::pin(future),
        })
    }

    /// Reply and stop with an encoded reason.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn stop(reply: R, reason: impl Encode) -> Self {
        Self::Stop {
            reply,
            reason: OwnedTerm::encode_owned(reason),
        }
    }

    /// Reply and stop with an exact selected reason owner.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn stop(reply: R, reason: OwnedTerm) -> Self {
        Self::Stop { reply, reason }
    }

    /// Stop without replying, using an encoded reason.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn stop_no_reply(reason: impl Encode) -> Self {
        Self::StopNoReply {
            reason: OwnedTerm::encode_owned(reason),
        }
    }

    /// Stop without replying, retaining the exact selected reason owner.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn stop_no_reply(reason: OwnedTerm) -> Self {
        Self::StopNoReply { reason }
    }
}

/// What a typed cast, info message, or foreign term does after the callback
/// has updated the service.
pub enum TypedAction {
    /// Keep serving messages.
    Continue,
    /// Keep serving messages and arm a receive timeout.
    ContinueTimeout {
        /// How long to wait before `timeout` is delivered to `handle_info`.
        after: Duration,
    },
    /// Hibernate until the next message arrives.
    ///
    /// State compaction requires a [`TypedHibernate`] service started through
    /// the hibernating typed spawn path.
    Hibernate,
    /// Stop the service; `reason` is passed to [`TypedGenServer::terminate`].
    Stop {
        /// The exit reason.
        reason: OwnedTerm,
    },
}

impl TypedAction {
    /// Stop the service with an encoded reason.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn stop(reason: impl Encode) -> Self {
        Self::Stop {
            reason: OwnedTerm::encode_owned(reason),
        }
    }

    /// Stop the selected service with an exact canonical reason owner.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn stop(reason: OwnedTerm) -> Self {
        Self::Stop { reason }
    }
}

#[derive(Clone)]
struct TypedReplyRouter {
    runtime: Handle,
    host_op_tx: RuntimeHostEffects,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    service_pid: Option<dreamvm_term::Pid>,
    /// Kept by the service state and its short-lived reply contexts. Deferred
    /// tasks hold only receivers, so dropping the service closes the channel
    /// and cancels every outstanding reply future even on a borrowed runtime.
    lifetime: tokio::sync::watch::Sender<()>,
}

impl TypedReplyRouter {
    fn from_scheduler(sched: &Scheduler, runtime: &Handle) -> Self {
        let (lifetime, _receiver) = tokio::sync::watch::channel(());
        Self {
            runtime: runtime.clone(),
            host_op_tx: RuntimeHostEffects::trusted(sched.host_op_sender()),
            pid_gen: sched.arc_pid_gen(),
            atom_table: sched.arc_atom_table(),
            service_pid: None,
            lifetime,
        }
    }

    fn from_resident_runtime(resident: &dreamvm_sched::ResidentRuntime, runtime: &Handle) -> Self {
        let (lifetime, _receiver) = tokio::sync::watch::channel(());
        Self {
            runtime: runtime.clone(),
            host_op_tx: RuntimeHostEffects::resident(resident.resident_effects()),
            pid_gen: resident.pid_generator(),
            atom_table: resident.atom_table(),
            service_pid: None,
            lifetime,
        }
    }

    fn sink(&self, reply_to: ReplyTo) -> TypedReplySink {
        TypedReplySink {
            host_op_tx: self.host_op_tx.clone(),
            pid_gen: Arc::clone(&self.pid_gen),
            atom_table: Arc::clone(&self.atom_table),
            service_pid: self
                .service_pid
                .clone()
                .expect("typed reply router is bound before callbacks run"),
            reply_to,
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn spawn<R: Encode + 'static>(&self, reply_to: ReplyTo, reply: TypedDeferredReply<R>) {
        let sink = self.sink(reply_to);
        let exit_route = sink.host_op_tx.auxiliary_exit_route(&sink.service_pid);
        let mut lifetime = self.lifetime.subscribe();
        crate::supervise::spawn_supervised(
            &self.runtime,
            "typed deferred reply",
            Some(exit_route),
            async move {
                tokio::select! {
                    // Once the service is gone, its pending replies are no
                    // longer useful. Prefer cancellation if shutdown races a
                    // ready or panicking future.
                    biased;
                    _ = lifetime.changed() => {}
                    value = reply.future => sink.reply(encode_owned_to_term(value)),
                }
            },
        );
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn spawn<R: Encode + Send + 'static>(&self, reply_to: ReplyTo, reply: TypedDeferredReply<R>) {
        let sink = self.sink(reply_to);
        let exit_route = sink.host_op_tx.auxiliary_exit_route(&sink.service_pid);
        let mut lifetime = self.lifetime.subscribe();
        crate::supervise::spawn_supervised(
            &self.runtime,
            "typed deferred reply",
            Some(exit_route),
            async move {
                tokio::select! {
                    biased;
                    _ = lifetime.changed() => {}
                    value = reply.future => sink.reply(value),
                }
            },
        );
    }
}

struct TypedReplySink {
    host_op_tx: RuntimeHostEffects,
    pid_gen: Arc<PidGenerator>,
    atom_table: Arc<AtomTable>,
    service_pid: dreamvm_term::Pid,
    reply_to: ReplyTo,
}

impl TypedReplySink {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn reply(self, reply: DreamTerm) {
        let mut tx =
            self.host_op_tx
                .into_substrate(self.pid_gen, self.atom_table, self.service_pid);
        let _ = tx.reply_term(self.reply_to, reply);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn reply<R: Encode + Send + 'static>(self, reply: R) {
        let mut tx =
            self.host_op_tx
                .into_substrate(self.pid_gen, self.atom_table, self.service_pid);
        let _ = tx.reply_term(self.reply_to, reply);
    }
}

/// Runtime reply routing supplied to [`CallSet`] implementations.
///
/// This type is public only because [`calls!`] builds call sets across crate
/// boundaries. Service authors do not construct or use it.
#[doc(hidden)]
pub struct TypedReplyContext {
    router: TypedReplyRouter,
    reply_to: ReplyTo,
}

impl TypedReplyContext {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn defer<R: Encode + 'static>(self, reply: TypedDeferredReply<R>) {
        self.router.spawn(self.reply_to, reply);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn defer<R: Encode + Send + 'static>(self, reply: TypedDeferredReply<R>) {
        self.router.spawn(self.reply_to, reply);
    }
}

/// A protocol with no valid messages.
///
/// Use this as [`TypedGenServer::Cast`] or [`TypedGenServer::Info`] when a
/// service does not support that channel. Every term fails to decode and is
/// passed to the matching channel-specific foreign callback.
#[derive(Debug)]
pub enum NoMessage {}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Decode for NoMessage {
    fn decode(term: TermRef<'_>) -> Result<Self, ConvError> {
        Err(ConvError::wrong_type("no message", term))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Decode for NoMessage {
    type State = core::convert::Infallible;

    fn begin_decode(
        document: &dreamvm_nif::SelectedTermDocument,
        node: dreamvm_nif::SelectedNodeId,
    ) -> Result<Self::State, ConvError> {
        Err(ConvError::wrong_type(
            "no message",
            document.kind_name(node),
        ))
    }

    fn resume_decode(
        state: &mut Self::State,
        _document: &dreamvm_nif::SelectedTermDocument,
        _work_budget: usize,
    ) -> dreamvm_nif::SelectedDecodeProgress<Self> {
        match *state {}
    }
}

/// Handles one synchronous request type for a typed service.
///
/// Implement this trait once for each request listed in
/// [`TypedGenServer::Calls`]. Keeping handlers separate preserves the
/// request-to-reply relationship expressed by [`Request::Reply`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not handle `{R}`",
    label = "missing request handler",
    note = "implement `HandleCall<{R}>` or remove `{R}` from the service's `calls![...]` list"
)]
pub trait HandleCall<R: Request> {
    /// Handle `request` and choose the reply action.
    fn handle_call(
        &mut self,
        request: R,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<R::Reply>;
}

#[doc(hidden)]
#[allow(missing_docs)]
pub enum TypedCallDispatch<S> {
    Continue {
        state: S,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        reply: Option<(TypedReplyContext, DreamTerm)>,
        #[cfg(feature = "term-heap-kernel-migration")]
        reply: Option<SelectedTypedReply>,
        timeout: Option<Duration>,
        hibernate: bool,
    },
    Stop {
        state: S,
        reason: OwnedTerm,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        reply: Option<(TypedReplyContext, DreamTerm)>,
        #[cfg(feature = "term-heap-kernel-migration")]
        reply: Option<SelectedTypedReply>,
    },
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Unmatched { state: S, reply: TypedReplyContext },
    #[cfg(feature = "term-heap-kernel-migration")]
    Unmatched {
        state: S,
        reply: TypedReplyContext,
        request: OwnedTerm,
    },
    #[cfg(feature = "term-heap-kernel-migration")]
    DefaultBadCall { state: S, request: OwnedTerm },
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedTypedReply {
    publish: Box<dyn FnOnce(&mut DreamSubstrateTx) + Send + 'static>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedTypedReply {
    fn new<R: Encode + Send + 'static>(context: TypedReplyContext, reply: R) -> Self {
        Self {
            publish: Box::new(move |tx| {
                let _ = tx.reply_term(context.reply_to, reply);
            }),
        }
    }

    fn publish(self, tx: &mut DreamSubstrateTx) {
        (self.publish)(tx);
    }
}

/// Dispatches a decoded call set for a typed service.
///
/// This is public only so [`calls!`] can build call sets across crate
/// boundaries. Service authors normally name it only through
/// [`TypedGenServer::Calls`].
#[doc(hidden)]
pub trait CallSet<S> {
    /// Dispatch a matched request, or retain the untouched service and reply
    /// context in [`TypedCallDispatch::Unmatched`].
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn dispatch(
        state: S,
        term: TermRef<'_>,
        reply: TypedReplyContext,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallDispatch<S>;

    /// Decode and dispatch one selected owned call without exposing a raw
    /// execution term to the host task.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn dispatch_owned(
        state: S,
        request: OwnedTerm,
        reply: TypedReplyContext,
    ) -> Pin<Box<dyn Future<Output = TypedCallDispatch<S>> + Send + 'static>>
    where
        S: Send + 'static;
}

/// One request followed by the remaining request set.
#[doc(hidden)]
#[allow(dead_code)] // Type-level list node; it is named but never constructed.
pub struct CallCons<Head, Tail>(PhantomData<(Head, Tail)>);

impl<S, R> CallSet<S> for R
where
    R: Request + Decode + Send + 'static,
    R::Reply: Send + 'static,
    S: HandleCall<R>,
{
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn dispatch(
        mut state: S,
        term: TermRef<'_>,
        reply_context: TypedReplyContext,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallDispatch<S> {
        let request = match R::decode(term) {
            Ok(request) => request,
            Err(_) => {
                return TypedCallDispatch::Unmatched {
                    state,
                    reply: reply_context,
                };
            }
        };
        let reply = <S as HandleCall<R>>::handle_call(&mut state, request, context);
        dispatch_call_reply(reply, state, reply_context)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn dispatch_owned(
        mut state: S,
        request: OwnedTerm,
        reply_context: TypedReplyContext,
    ) -> Pin<Box<dyn Future<Output = TypedCallDispatch<S>> + Send + 'static>>
    where
        S: Send + 'static,
    {
        Box::pin(async move {
            let (source, request) = match decode_selected_owned::<R>(request) {
                Ok(decoded) => decoded,
                Err(request) => {
                    return TypedCallDispatch::Unmatched {
                        state,
                        reply: reply_context,
                        request,
                    };
                }
            };
            let callback_reply = {
                let mut context = ServiceContext::new(&reply_context.router);
                <S as HandleCall<R>>::handle_call(&mut state, request, &mut context)
            };
            drop(source);
            dispatch_call_reply(callback_reply, state, reply_context)
        })
    }
}

impl<S, Head, Tail> CallSet<S> for CallCons<Head, Tail>
where
    Head: Request + Decode + Send + 'static,
    Head::Reply: Send + 'static,
    S: HandleCall<Head>,
    Tail: CallSet<S>,
{
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn dispatch(
        mut state: S,
        term: TermRef<'_>,
        reply_context: TypedReplyContext,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallDispatch<S> {
        match Head::decode(term) {
            Ok(request) => {
                let reply = <S as HandleCall<Head>>::handle_call(&mut state, request, context);
                dispatch_call_reply(reply, state, reply_context)
            }
            Err(_) => Tail::dispatch(state, term, reply_context, context),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn dispatch_owned(
        mut state: S,
        request: OwnedTerm,
        reply_context: TypedReplyContext,
    ) -> Pin<Box<dyn Future<Output = TypedCallDispatch<S>> + Send + 'static>>
    where
        S: Send + 'static,
    {
        Box::pin(async move {
            let (source, request) = match decode_selected_owned::<Head>(request) {
                Ok(decoded) => decoded,
                Err(request) => {
                    return Tail::dispatch_owned(state, request, reply_context).await;
                }
            };
            let callback_reply = {
                let mut context = ServiceContext::new(&reply_context.router);
                <S as HandleCall<Head>>::handle_call(&mut state, request, &mut context)
            };
            drop(source);
            dispatch_call_reply(callback_reply, state, reply_context)
        })
    }
}

impl<S> CallSet<S> for NoMessage {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn dispatch(
        state: S,
        _term: TermRef<'_>,
        reply: TypedReplyContext,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallDispatch<S> {
        TypedCallDispatch::Unmatched { state, reply }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn dispatch_owned(
        state: S,
        request: OwnedTerm,
        reply: TypedReplyContext,
    ) -> Pin<Box<dyn Future<Output = TypedCallDispatch<S>> + Send + 'static>>
    where
        S: Send + 'static,
    {
        Box::pin(async move {
            TypedCallDispatch::Unmatched {
                state,
                reply,
                request,
            }
        })
    }
}

/// Build the request set handled by a [`TypedGenServer`].
///
/// This expands to a *type*, so it belongs in type position — almost always the
/// associated type on the trait implementation:
///
/// ```ignore
/// type Calls = calls![Increment, Get];
/// ```
///
/// It builds nothing at runtime and cannot be used as an expression. An empty
/// `calls![]` means the service answers no calls, and is the same as writing
/// [`NoMessage`].
///
/// Requests are tried in declaration order. Prefer wire shapes that cannot
/// decode as one another, just as with an untagged enum.
#[macro_export]
macro_rules! calls {
    () => {
        $crate::NoMessage
    };
    ($only:ty $(,)?) => {
        $only
    };
    ($head:ty, $($tail:ty),+ $(,)?) => {
        $crate::CallCons<$head, $crate::calls![$($tail),+]>
    };
}

/// A Rust service with the lifecycle and wire protocol of a BEAM gen_server.
///
/// The service value owns its state. Callbacks mutate it through `&mut self`,
/// while [`TypedCallReply`] and [`TypedAction`] describe only what should happen
/// next. Implement the trait and call [`spawn_typed_gen_server`] to register the
/// service under a real pid.
pub trait TypedGenServer: Send + Sized + 'static {
    /// The request types this service answers.
    ///
    /// Use a single request type directly or `calls![A, B]` for several.
    /// Implement [`HandleCall<R>`] for every listed request.
    type Calls: CallSet<Self>;

    /// The typed cast protocol (decoded from the `$gen_cast` payload).
    type Cast: Decode + Send + 'static;

    /// The typed info protocol (decoded from a plain inbound message).
    type Info: Decode + Send + 'static;

    /// Run once after the service pid is live and before its first message.
    ///
    /// Use this callback to arm an initial timer or announce the service to
    /// another process. Construction remains state-only, so a service cannot
    /// retain scheduler ownership while it is being built.
    fn started(&mut self, _context: &mut ServiceContext<'_>) -> TypedAction {
        TypedAction::Continue
    }

    /// Handle a decoded cast (fire-and-forget).
    ///
    /// The default drops the cast. Call-only services can pair it with
    /// [`NoMessage`] so this method is never reached.
    fn handle_cast(&mut self, _msg: Self::Cast, _context: &mut ServiceContext<'_>) -> TypedAction {
        TypedAction::Continue
    }

    /// Handle a decoded info message.
    ///
    /// The default drops the message. Call-only services can pair it with
    /// [`NoMessage`] so this method is never reached.
    fn handle_info(&mut self, _msg: Self::Info, _context: &mut ServiceContext<'_>) -> TypedAction {
        TypedAction::Continue
    }

    /// Handle a call whose request did not decode as [`Self::Calls`].
    ///
    /// Returning a reply uses the original call capability, including nested
    /// `gen_server:multi_call` alias tags. The default stops with the exact
    /// owned reason `{bad_call, Request}`, so a monitored caller receives a
    /// prompt DOWN instead of waiting for an unexplained timeout.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_foreign_call(
        &mut self,
        request: TermRef<'_>,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<OwnedTerm> {
        let reason = DreamTerm::tuple2(
            DreamTerm::atom(Atom::known("bad_call")),
            request.raw().clone(),
        );
        TypedCallReply::StopNoReply {
            reason: OwnedTerm::from_raw(&reason),
        }
    }

    /// Handle a selected call whose request did not match the declared call
    /// set while retaining the exact canonical request owner. The default
    /// installs `{bad_call, Request}` before invoking `terminate`; a bounded
    /// construction failure instead attempts a `system_limit` terminal and
    /// does not invoke `terminate` without the exact reason.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn handle_foreign_call(
        &mut self,
        request: OwnedTerm,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<OwnedTerm> {
        TypedCallReply::DefaultBadCall { request }
    }

    /// Handle a `$gen_cast` payload that did not decode as [`Self::Cast`].
    ///
    /// The default drops the cast and keeps serving messages.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_foreign_cast(
        &mut self,
        _message: TermRef<'_>,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction {
        TypedAction::Continue
    }

    /// Handle one selected cast payload that did not match the declared type.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn handle_foreign_cast(
        &mut self,
        _message: OwnedTerm,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction {
        TypedAction::Continue
    }

    /// Handle an info message that did not decode as [`Self::Info`].
    ///
    /// The default drops the message and keeps serving messages.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_foreign_info(
        &mut self,
        _message: TermRef<'_>,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction {
        TypedAction::Continue
    }

    /// Handle one selected info message that did not match the declared type.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn handle_foreign_info(
        &mut self,
        _message: OwnedTerm,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction {
        TypedAction::Continue
    }

    /// Return the state value to render for `sys:get_state` and diagnostics.
    ///
    /// The default is opaque. A service whose state derives [`Inspect`] opts in
    /// without naming DREAM's internal term type:
    ///
    /// ```ignore
    /// fn inspect_state(&self) -> Option<&dyn Inspect> { Some(&self.state) }
    /// ```
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn inspect_state(&self) -> Option<&dyn Inspect> {
        None
    }

    /// Return an owned selected state value for `sys:get_state`.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn inspect_state(&self) -> Option<OwnedTerm> {
        None
    }

    /// Whether the service turns linked exits into messages.
    ///
    /// The default is `false`, matching an ordinary OTP `gen_server`. Override
    /// this only when [`handle_info`](Self::handle_info) or
    /// [`handle_foreign_info`](Self::handle_foreign_info) needs to handle
    /// `{'EXIT', ...}` messages explicitly.
    fn trap_exit() -> bool {
        false
    }

    /// Called when the service is stopping. `reason` is an open exit term.
    ///
    /// Effects queued through `context` are applied before links and monitors
    /// observe the process exit.
    fn terminate(self, _reason: OwnedTerm, _context: &mut ServiceContext<'_>) {}
}

/// State compaction for a typed service that can hibernate.
///
/// Implement this trait and start the service with
/// [`ServiceSpec::hibernating_typed`](crate::ServiceSpec::hibernating_typed)
/// when [`TypedCallReply::ReplyHibernate`] or [`TypedAction::Hibernate`] should
/// release reconstructible Rust state. The callback-requested action and the
/// idle [`HibernateAfter`] policy use the same dormant representation.
pub trait TypedHibernate: TypedGenServer {
    /// The compact state retained while the service sleeps.
    type Dormant: Send + 'static;

    /// Replace the working service with its dormant representation.
    fn hibernate(self) -> Self::Dormant;

    /// Rebuild the service before dispatching the message that woke it.
    ///
    /// # Errors
    ///
    /// Return `Err(reason)` to fail resumption; the service exits with
    /// `reason` instead of dispatching the message that woke it.
    fn resume(dormant: Self::Dormant) -> Result<Self, OwnedTerm>;
}

pub(crate) struct TypedState<T> {
    service: T,
    reply_router: TypedReplyRouter,
}

pub(crate) struct TypedDormant<T: TypedHibernate> {
    service: T::Dormant,
    reply_router: TypedReplyRouter,
}

/// Supplies raw-host boot metadata and the cold system-message callback path
/// for a [`TypedGenServer`]. Ordinary calls, casts, and info stay as DREAM terms.
///
/// This type is normally used through [`spawn_typed_gen_server`].
pub(crate) struct TypedAdapter<T>(PhantomData<T>);

impl<T: TypedGenServer> GenServer for TypedAdapter<T> {
    type State = TypedState<T>;

    fn init(_args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Err(EtfTerm::Atom(Atom::known(
            "typed_service_requires_constructor",
        )))
    }

    fn trap_exit() -> bool {
        T::trap_exit()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn terminate(reason: EtfTerm, state: Self::State) {
        let reason = dreamvm_etf::etf_to_dream_unindexed(&reason)
            .map(|term| OwnedTerm::from_raw(&term))
            .unwrap_or_else(|_| OwnedTerm::encode_owned(Atom::known("shutdown")));
        let mut context = ServiceContext::new(&state.reply_router);
        state.service.terminate(reason, &mut context);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn terminate(reason: EtfTerm, state: Self::State) {
        drop((reason, state));
        unreachable!("selected typed termination uses the owned HostedDriver terminal")
    }

    fn handle_call(
        _state: Self::State,
        _envelope: erly_node_substrate::GenCallEnvelope,
    ) -> CallReply<Self::State> {
        unreachable!("typed calls are dispatched by the direct DREAM-term driver")
    }

    fn handle_cast(_state: Self::State, _msg: EtfTerm) -> CastReply<Self::State> {
        unreachable!("typed casts are dispatched by the direct DREAM-term driver")
    }

    fn handle_info(_state: Self::State, _msg: EtfTerm) -> InfoReply<Self::State> {
        unreachable!("typed info is dispatched by the direct DREAM-term driver")
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_sys(state: Self::State, message: SystemMessage) -> SysReply<Self::State> {
        match message {
            // Render on the drive task, where the service state lives.
            SystemMessage::GetState => {
                let rendered = state
                    .service
                    .inspect_state()
                    .map(Inspect::inspect)
                    .unwrap_or_else(|| DreamTerm::atom(Atom::known("$opaque")));
                let ok_tuple = DreamTerm::tuple(vec![DreamTerm::atom(Atom::known("ok")), rendered]);
                let reply_term =
                    dream_to_etf(&ok_tuple).unwrap_or_else(|_| dream_to_etf_for_format(&ok_tuple));
                SysReply::Reply { reply_term, state }
            }
            // Unsupported sys commands retain the raw host's ignore behavior.
            _ => SysReply::Ignore { state },
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn handle_sys(state: Self::State, message: SystemMessage) -> SysReply<Self::State> {
        drop((state, message));
        unreachable!("selected typed system messages use the owned HostedDriver classifier")
    }
}

impl<T: TypedHibernate> Hibernate for TypedAdapter<T> {
    type Dormant = TypedDormant<T>;

    fn hibernate(state: Self::State) -> Self::Dormant {
        TypedDormant {
            service: T::hibernate(state.service),
            reply_router: state.reply_router,
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm> {
        T::resume(dormant.service)
            .map(|service| TypedState {
                service,
                reply_router: dormant.reply_router,
            })
            .map_err(|reason| {
                dream_to_etf(reason.borrow().raw())
                    .unwrap_or_else(|_| dream_to_etf_for_format(reason.borrow().raw()))
            })
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn resume(dormant: Self::Dormant) -> Result<Self::State, EtfTerm> {
        T::resume(dormant.service)
            .map(|service| TypedState {
                service,
                reply_router: dormant.reply_router,
            })
            .map_err(|reason| {
                dreamvm_etf::owned_to_etf(reason)
                    .unwrap_or_else(|_| EtfTerm::Atom(Atom::known("shutdown")))
            })
    }
}

struct TypedDriver<T>(PhantomData<T>);

impl<T: TypedGenServer> HostedDriver for TypedDriver<T> {
    type State = TypedState<T>;

    fn bind_pid(state: &mut Self::State, pid: &DreamPid) {
        state.reply_router.service_pid = Some(pid.clone());
    }

    fn started(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        state: Self::State,
    ) -> Served<Self::State> {
        let TypedState {
            mut service,
            reply_router,
        } = state;
        let action = {
            let mut context = ServiceContext::new(&reply_router);
            service.started(&mut context)
        };
        apply_action(tx, timer, pid, reply_router, service, action)
    }

    fn run_continue(
        _tx: &mut DreamSubstrateTx,
        _timer: &mut ReceiveTimeout,
        _pid: &DreamPid,
        state: Self::State,
        _cont: EtfTerm,
    ) -> ContinueControl<Self::State> {
        ContinueControl::Continue(state)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn serve_one(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        atom_table: &AtomTable,
        state: Self::State,
        term: DreamTerm,
    ) -> Served<Self::State> {
        if crate::gen_server_host::is_system_message(&term, atom_table) {
            return crate::gen_server_host::serve_one_raw::<TypedAdapter<T>>(
                tx, timer, pid, atom_table, state, term,
            );
        }
        serve_typed::<T>(tx, timer, pid, state, term)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn serve_one_owned(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        _atom_table: &AtomTable,
        state: Self::State,
        delivery: dreamvm_messaging::OpenGenServerDelivery,
    ) -> impl Future<Output = Served<Self::State>> + Send {
        async move { serve_typed_owned::<T>(tx, timer, pid, state, delivery).await }
    }

    fn stop_continue(
        _tx: &mut DreamSubstrateTx,
        _pid: &DreamPid,
        _reason: EtfTerm,
        _state: Self::State,
    ) {
        unreachable!("typed services do not expose init continue callbacks")
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn terminate_from_vm_exit(
        _tx: &mut DreamSubstrateTx,
        _pid: &DreamPid,
        _atom_table: &AtomTable,
        reason: DreamTerm,
        state: Self::State,
    ) {
        let mut context = ServiceContext::new(&state.reply_router);
        state
            .service
            .terminate(OwnedTerm::from_raw(&reason), &mut context);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn terminate_from_vm_exit(
        _tx: &mut DreamSubstrateTx,
        _pid: &DreamPid,
        reason: OwnedTerm,
        state: Self::State,
    ) {
        let mut context = ServiceContext::new(&state.reply_router);
        state.service.terminate(reason, &mut context);
    }

    fn shutdown(_tx: &mut DreamSubstrateTx, _pid: &DreamPid, state: Self::State) {
        let mut context = ServiceContext::new(&state.reply_router);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let reason = OwnedTerm::encode_owned(Atom::known("shutdown"));
        #[cfg(feature = "term-heap-kernel-migration")]
        let reason = OwnedTerm::portable_atom(Atom::known("shutdown"));
        state.service.terminate(reason, &mut context);
    }
}

impl<T: TypedHibernate> HostedHibernateDriver for TypedDriver<T> {
    type Dormant = TypedDormant<T>;

    fn hibernate(state: Self::State) -> Self::Dormant {
        TypedDormant {
            service: T::hibernate(state.service),
            reply_router: state.reply_router,
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resume(dormant: Self::Dormant) -> Result<Self::State, DreamTerm> {
        T::resume(dormant.service)
            .map(|service| TypedState {
                service,
                reply_router: dormant.reply_router,
            })
            .map_err(OwnedTerm::into_raw)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn resume(
        dormant: Self::Dormant,
    ) -> Result<Self::State, crate::gen_server_host::SelectedHostedExitReason> {
        T::resume(dormant.service)
            .map(|service| TypedState {
                service,
                reply_router: dormant.reply_router,
            })
            .map_err(crate::gen_server_host::SelectedHostedExitReason::Owned)
    }
}

/// Scheduler-level assembly seam for a registered typed Rust gen_server.
///
/// Application code uses [`ServiceSpec::typed`](crate::ServiceSpec::typed) or
/// [`ServiceStart::typed`](crate::ServiceStart::typed).
#[doc(hidden)]
pub fn spawn_typed_gen_server<T: TypedGenServer>(
    sched: &mut Scheduler,
    name: Atom,
    service: T,
    runtime: &Handle,
) -> Result<DreamPid, GenServerError<SubstrateError>> {
    let state = TypedState {
        service,
        reply_router: TypedReplyRouter::from_scheduler(sched, runtime),
    };
    crate::gen_server_host::spawn_gen_server_with_state_driver::<TypedAdapter<T>, TypedDriver<T>>(
        sched,
        Some(name),
        state,
        runtime,
    )
}

pub(crate) fn seat_typed_gen_server_with_init<T, F>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    registration: Option<Atom>,
    runtime: &Handle,
    init: F,
) -> Result<
    (ChildSeat, crate::gen_supervisor_host::StartedChild),
    crate::gen_server_host::ChildGenServerBootError<
        <crate::gen_server_host::HostedOwnedInitReason as crate::gen_server_host::InitFailureReason>::ChildBootReason,
    >,
>
where
    T: TypedGenServer,
    F: FnOnce() -> Result<T, crate::gen_server_host::HostedOwnedInitReason> + Send + 'static,
{
    let init_runtime = runtime.clone();
    crate::gen_server_host::seat_gen_server_with_init_reason_driver::<
        TypedAdapter<T>,
        TypedDriver<T>,
        _,
        crate::gen_server_host::HostedOwnedInitReason,
    >(
        admission,
        runtime_receiver,
        registration,
        runtime,
        move |resident| {
            let reply_router = TypedReplyRouter::from_resident_runtime(resident, &init_runtime);
            init().map(|service| TypedState {
                service,
                reply_router,
            })
        },
    )
}

pub(crate) fn seat_typed_gen_server_with_async_init<T, F, Fut>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    registration: Option<Atom>,
    runtime: &Handle,
    init_timeout: Option<Duration>,
    init: F,
) -> Result<
    (ChildSeat, crate::gen_supervisor_host::StartedChild),
    crate::gen_server_host::ChildGenServerBootError<
        <crate::gen_server_host::HostedOwnedInitReason as crate::gen_server_host::InitFailureReason>::ChildBootReason,
    >,
>
where
    T: TypedGenServer,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, crate::gen_server_host::HostedOwnedInitReason>> + Send + 'static,
{
    let init_runtime = runtime.clone();
    crate::gen_server_host::seat_gen_server_with_async_owned_init_driver::<
        TypedAdapter<T>,
        TypedDriver<T>,
        _,
        _,
    >(
        admission,
        runtime_receiver,
        registration,
        runtime,
        init_timeout,
        move |resident| {
            let reply_router = TypedReplyRouter::from_resident_runtime(resident, &init_runtime);
            async move {
                init().await.map(|service| TypedState {
                    service,
                    reply_router,
                })
            }
        },
    )
}

pub(crate) fn seat_hibernating_typed_gen_server_with_init<T, F>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    registration: Option<Atom>,
    runtime: &Handle,
    hibernate_after: HibernateAfter,
    init: F,
) -> Result<
    (ChildSeat, crate::gen_supervisor_host::StartedChild),
    crate::gen_server_host::ChildGenServerBootError<
        <crate::gen_server_host::HostedOwnedInitReason as crate::gen_server_host::InitFailureReason>::ChildBootReason,
    >,
>
where
    T: TypedHibernate,
    F: FnOnce() -> Result<T, crate::gen_server_host::HostedOwnedInitReason> + Send + 'static,
{
    let init_runtime = runtime.clone();
    crate::gen_server_host::seat_hibernating_gen_server_with_init_reason_driver::<
        TypedAdapter<T>,
        TypedDriver<T>,
        _,
        crate::gen_server_host::HostedOwnedInitReason,
    >(
        admission,
        runtime_receiver,
        registration,
        runtime,
        hibernate_after,
        move |resident| {
            let reply_router = TypedReplyRouter::from_resident_runtime(resident, &init_runtime);
            init().map(|service| TypedState {
                service,
                reply_router,
            })
        },
    )
}

pub(crate) fn seat_hibernating_typed_gen_server_with_async_init<T, F, Fut>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    registration: Option<Atom>,
    runtime: &Handle,
    hibernate_after: HibernateAfter,
    init_timeout: Option<Duration>,
    init: F,
) -> Result<
    (ChildSeat, crate::gen_supervisor_host::StartedChild),
    crate::gen_server_host::ChildGenServerBootError<
        <crate::gen_server_host::HostedOwnedInitReason as crate::gen_server_host::InitFailureReason>::ChildBootReason,
    >,
>
where
    T: TypedHibernate,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, crate::gen_server_host::HostedOwnedInitReason>> + Send + 'static,
{
    let init_runtime = runtime.clone();
    crate::gen_server_host::seat_hibernating_gen_server_with_async_owned_init_driver::<
        TypedAdapter<T>,
        TypedDriver<T>,
        _,
        _,
    >(
        admission,
        runtime_receiver,
        registration,
        runtime,
        hibernate_after,
        init_timeout,
        move |resident| {
            let reply_router = TypedReplyRouter::from_resident_runtime(resident, &init_runtime);
            async move {
                init().await.map(|service| TypedState {
                    service,
                    reply_router,
                })
            }
        },
    )
}

/// Spawn a typed service from BEAM init arguments.
///
/// This is the implementation seam used by
/// [`register_native_typed_gen_server!`](crate::register_native_typed_gen_server).
/// Rust callers should construct `T` normally and use
/// [`spawn_typed_gen_server`] instead.
#[doc(hidden)]
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
pub fn spawn_registered_typed_gen_server<T, I, E, F>(
    sched: &mut Scheduler,
    name: Atom,
    init_args: OffHeapTerm,
    runtime: &Handle,
    constructor: F,
) -> Result<DreamPid, crate::native_spawn_host::NativeChildStartError>
where
    T: TypedGenServer,
    I: Decode,
    E: Encode,
    F: FnOnce(I) -> Result<T, E>,
{
    let reply_router = TypedReplyRouter::from_scheduler(sched, runtime);
    crate::gen_server_host::spawn_gen_server_with_owned_init_driver::<
        TypedAdapter<T>,
        TypedDriver<T>,
        _,
    >(sched, Some(name), runtime, || {
        let init_args = OwnedTerm::from_off_heap(init_args);
        let decoded = init_args.decode::<I>().map_err(typed_init_decode_reason)?;
        constructor(decoded)
            .map_err(|reason| OwnedTerm::encode_owned(reason).into_off_heap())
            .map(|service| TypedState {
                service,
                reply_router,
            })
    })
    .map_err(crate::native_spawn_host::NativeChildStartError::new)
}

#[doc(hidden)]
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
pub fn seat_registered_typed_gen_server<T, I, E, F>(
    admission: &mut ChildAdmission<'_>,
    runtime_receiver: ResidentRuntimeReceiver,
    name: Atom,
    init_args: OffHeapTerm,
    runtime: &Handle,
    constructor: F,
) -> Result<
    crate::native_spawn_host::NativeChildStart,
    crate::native_spawn_host::NativeChildStartError,
>
where
    T: TypedGenServer,
    I: Decode,
    E: Encode,
    F: FnOnce(I) -> Result<T, E> + Send + 'static,
{
    let init_runtime = runtime.clone();
    let (seat, started) = crate::gen_server_host::seat_gen_server_with_init_reason_driver::<
        TypedAdapter<T>,
        TypedDriver<T>,
        _,
        OffHeapTerm,
    >(
        admission,
        runtime_receiver,
        Some(name),
        runtime,
        move |resident| {
            let reply_router = TypedReplyRouter::from_resident_runtime(resident, &init_runtime);
            let init_args = OwnedTerm::from_off_heap(init_args);
            let decoded = init_args.decode::<I>().map_err(typed_init_decode_reason)?;
            constructor(decoded)
                .map_err(|reason| OwnedTerm::encode_owned(reason).into_off_heap())
                .map(|service| TypedState {
                    service,
                    reply_router,
                })
        },
    )
    .map_err(|error| match error {
        crate::gen_server_host::ChildGenServerBootError::Init(reason) => {
            crate::native_spawn_host::NativeChildStartError::new(reason)
        }
        crate::gen_server_host::ChildGenServerBootError::Admission(source) => {
            crate::native_spawn_host::NativeChildStartError::from_admission(source)
        }
    })?;
    Ok(match started.into_process_initialization() {
        Some((init_ack, _timeout)) => {
            crate::native_spawn_host::NativeChildStart::pending(seat, init_ack)
        }
        None => crate::native_spawn_host::NativeChildStart::ready(seat),
    })
}

/// Convert a codec error into the stable reason returned by
/// `dreamvm:spawn_native/2,3` when typed initialization cannot decode its
/// argument.
///
/// Shape: `{native_init_decode_error, Path, Detail}`. `Path` is `undefined` or
/// a UTF-8 binary. `Detail` is a tagged tuple whose remaining fields are
/// binaries or integers, so callers can match the category without parsing
/// display text.
#[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
fn typed_init_decode_reason(error: ConvError) -> OffHeapTerm {
    let path = error.path().map_or_else(
        || DreamTerm::atom(Atom::known("undefined")),
        |path| DreamTerm::binary(path.as_bytes().to_vec()),
    );
    let binary = |value: &str| DreamTerm::binary(value.as_bytes().to_vec());
    let detail = match error.kind() {
        ConvErrorKind::WrongType { expected, got } => DreamTerm::tuple(vec![
            DreamTerm::atom(Atom::known("wrong_type")),
            binary(expected),
            binary(got),
        ]),
        ConvErrorKind::IntRange { target } => DreamTerm::tuple2(
            DreamTerm::atom(Atom::known("integer_out_of_range")),
            binary(target),
        ),
        ConvErrorKind::Utf8 { valid_up_to } => DreamTerm::tuple2(
            DreamTerm::atom(Atom::known("invalid_utf8")),
            encode_to_term(valid_up_to),
        ),
        ConvErrorKind::MissingKey { key } => {
            DreamTerm::tuple2(DreamTerm::atom(Atom::known("missing_key")), binary(key))
        }
        ConvErrorKind::UnknownVariant { expected, got } => {
            let expected = expected.iter().rev().fold(DreamTerm::nil(), |tail, value| {
                DreamTerm::cons(binary(value), tail)
            });
            DreamTerm::tuple(vec![
                DreamTerm::atom(Atom::known("unknown_variant")),
                expected,
                binary(got),
            ])
        }
        ConvErrorKind::NonAtomKey { got } => {
            DreamTerm::tuple2(DreamTerm::atom(Atom::known("non_atom_key")), binary(got))
        }
        ConvErrorKind::ImproperList { got_tail } => DreamTerm::tuple2(
            DreamTerm::atom(Atom::known("improper_list")),
            binary(got_tail),
        ),
    };
    OffHeapTerm::detach(&DreamTerm::tuple(vec![
        DreamTerm::atom(Atom::known("native_init_decode_error")),
        path,
        detail,
    ]))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn dispatch_call_reply<R: Encode + 'static, S>(
    reply: TypedCallReply<R>,
    state: S,
    reply_context: TypedReplyContext,
) -> TypedCallDispatch<S> {
    match reply {
        TypedCallReply::Reply(reply) => TypedCallDispatch::Continue {
            state,
            reply: Some((reply_context, encode_owned_to_term(reply))),
            timeout: None,
            hibernate: false,
        },
        TypedCallReply::ReplyTimeout { reply, after } => TypedCallDispatch::Continue {
            state,
            reply: Some((reply_context, encode_owned_to_term(reply))),
            timeout: Some(after),
            hibernate: false,
        },
        TypedCallReply::ReplyHibernate(reply) => TypedCallDispatch::Continue {
            state,
            reply: Some((reply_context, encode_owned_to_term(reply))),
            timeout: None,
            hibernate: true,
        },
        TypedCallReply::Defer(reply) => {
            reply_context.defer(reply);
            TypedCallDispatch::Continue {
                state,
                reply: None,
                timeout: None,
                hibernate: false,
            }
        }
        TypedCallReply::DeferTimeout { reply, after } => {
            reply_context.defer(reply);
            TypedCallDispatch::Continue {
                state,
                reply: None,
                timeout: Some(after),
                hibernate: false,
            }
        }
        TypedCallReply::DeferHibernate(reply) => {
            reply_context.defer(reply);
            TypedCallDispatch::Continue {
                state,
                reply: None,
                timeout: None,
                hibernate: true,
            }
        }
        TypedCallReply::Stop { reply, reason } => TypedCallDispatch::Stop {
            state,
            reason,
            reply: Some((reply_context, encode_owned_to_term(reply))),
        },
        TypedCallReply::StopNoReply { reason } => TypedCallDispatch::Stop {
            state,
            reason,
            reply: None,
        },
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn dispatch_call_reply<R: Encode + Send + 'static, S>(
    reply: TypedCallReply<R>,
    state: S,
    reply_context: TypedReplyContext,
) -> TypedCallDispatch<S> {
    match reply {
        TypedCallReply::Reply(reply) => TypedCallDispatch::Continue {
            state,
            reply: Some(SelectedTypedReply::new(reply_context, reply)),
            timeout: None,
            hibernate: false,
        },
        TypedCallReply::ReplyTimeout { reply, after } => TypedCallDispatch::Continue {
            state,
            reply: Some(SelectedTypedReply::new(reply_context, reply)),
            timeout: Some(after),
            hibernate: false,
        },
        TypedCallReply::ReplyHibernate(reply) => TypedCallDispatch::Continue {
            state,
            reply: Some(SelectedTypedReply::new(reply_context, reply)),
            timeout: None,
            hibernate: true,
        },
        TypedCallReply::Defer(reply) => {
            reply_context.defer(reply);
            TypedCallDispatch::Continue {
                state,
                reply: None,
                timeout: None,
                hibernate: false,
            }
        }
        TypedCallReply::DeferTimeout { reply, after } => {
            reply_context.defer(reply);
            TypedCallDispatch::Continue {
                state,
                reply: None,
                timeout: Some(after),
                hibernate: false,
            }
        }
        TypedCallReply::DeferHibernate(reply) => {
            reply_context.defer(reply);
            TypedCallDispatch::Continue {
                state,
                reply: None,
                timeout: None,
                hibernate: true,
            }
        }
        TypedCallReply::Stop { reply, reason } => TypedCallDispatch::Stop {
            state,
            reason,
            reply: Some(SelectedTypedReply::new(reply_context, reply)),
        },
        TypedCallReply::StopNoReply { reason } => TypedCallDispatch::Stop {
            state,
            reason,
            reply: None,
        },
        TypedCallReply::DefaultBadCall { request } => {
            drop(reply_context);
            TypedCallDispatch::DefaultBadCall { state, request }
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
enum TypedInbound {
    Call {
        request: DreamTerm,
        reply_to: ReplyTo,
    },
    Cast(DreamTerm),
    Info(DreamTerm),
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn classify_typed(term: DreamTerm) -> TypedInbound {
    let dreamvm_term::ReprView::Tuple(elements) = term.view() else {
        return TypedInbound::Info(term);
    };
    match (
        elements.len(),
        elements
            .first()
            .and_then(DreamTerm::as_atom)
            .map(|atom| atom.atom().as_str()),
    ) {
        (3, Some("$gen_call")) => dreamvm_messaging::runtime::reply_to_from_wire(&elements[1])
            .map_or_else(
                || TypedInbound::Info(term.clone()),
                |reply_to| TypedInbound::Call {
                    request: elements[2].clone(),
                    reply_to,
                },
            ),
        (2, Some("$gen_cast")) => TypedInbound::Cast(elements[1].clone()),
        _ => TypedInbound::Info(term),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn serve_typed<T: TypedGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    state: TypedState<T>,
    term: DreamTerm,
) -> Served<TypedState<T>> {
    let TypedState {
        mut service,
        reply_router,
    } = state;
    match classify_typed(term) {
        TypedInbound::Call { request, reply_to } => {
            let context = TypedReplyContext {
                router: reply_router.clone(),
                reply_to,
            };
            let dispatch = {
                let mut callback_context = ServiceContext::new(&reply_router);
                match T::Calls::dispatch(
                    service,
                    TermRef::new(&request),
                    context,
                    &mut callback_context,
                ) {
                    TypedCallDispatch::Unmatched {
                        state: mut foreign,
                        reply: context,
                    } => {
                        let reply = foreign
                            .handle_foreign_call(TermRef::new(&request), &mut callback_context);
                        dispatch_call_reply(reply, foreign, context)
                    }
                    dispatch => dispatch,
                }
            };
            apply_call_dispatch(tx, timer, pid, reply_router, dispatch)
        }
        TypedInbound::Cast(message) => {
            let action = {
                let mut callback_context = ServiceContext::new(&reply_router);
                match T::Cast::decode(TermRef::new(&message)) {
                    Ok(message) => service.handle_cast(message, &mut callback_context),
                    Err(_) => {
                        service.handle_foreign_cast(TermRef::new(&message), &mut callback_context)
                    }
                }
            };
            apply_action(tx, timer, pid, reply_router, service, action)
        }
        TypedInbound::Info(message) => {
            let action = {
                let mut callback_context = ServiceContext::new(&reply_router);
                match T::Info::decode(TermRef::new(&message)) {
                    Ok(message) => service.handle_info(message, &mut callback_context),
                    Err(_) => {
                        service.handle_foreign_info(TermRef::new(&message), &mut callback_context)
                    }
                }
            };
            apply_action(tx, timer, pid, reply_router, service, action)
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn decode_selected_owned<T: Decode>(source: OwnedTerm) -> Result<(OwnedTerm, T), OwnedTerm> {
    let mut session = OwnedDecodeSession::<T>::new(source);
    loop {
        match session.resume(64) {
            OwnedDecodeProgress::Pending {
                session: pending, ..
            } => {
                session = pending;
            }
            OwnedDecodeProgress::NeedCapacity {
                session: pending,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                session = match pending.reserve_cursor_capacity(required) {
                    Ok(session) => session,
                    Err(failure) => return Err(failure.session.into_source()),
                };
            }
            OwnedDecodeProgress::NeedCapacity {
                session: pending, ..
            } => {
                session = pending;
                std::thread::yield_now();
            }
            OwnedDecodeProgress::Ready { source, value, .. } => return Ok((source, value)),
            OwnedDecodeProgress::Failed { source, .. } => return Err(source),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_tuple_field(source: OwnedTerm, field: usize) -> Result<OwnedTerm, OwnedTerm> {
    let path = match dreamvm_term::OwnedTermRolePath::root().tuple_field(field) {
        Ok(path) => path,
        Err(_) => return Err(source),
    };
    match source.select_same_backing_roles(vec![path].into_boxed_slice()) {
        Ok(selection) => Ok(selection
            .into_roles()
            .into_iter()
            .next()
            .expect("one selected tuple field yields one canonical owner")),
        Err(failure) => Err(failure.source),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
async fn serve_typed_owned<T: TypedGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    state: TypedState<T>,
    delivery: dreamvm_messaging::OpenGenServerDelivery,
) -> Served<TypedState<T>> {
    use dreamvm_messaging::OpenGenServerDelivery;

    let TypedState {
        mut service,
        reply_router,
    } = state;
    match delivery {
        OpenGenServerDelivery::Call { msg, from } => {
            let dispatch = T::Calls::dispatch_owned(
                service,
                msg,
                TypedReplyContext {
                    router: reply_router.clone(),
                    reply_to: from,
                },
            )
            .await;
            let dispatch = match dispatch {
                TypedCallDispatch::Unmatched {
                    state: mut foreign,
                    reply,
                    request,
                } => {
                    let callback_reply = {
                        let mut context = ServiceContext::new(&reply_router);
                        foreign.handle_foreign_call(request, &mut context)
                    };
                    dispatch_call_reply(callback_reply, foreign, reply)
                }
                dispatch => dispatch,
            };
            apply_call_dispatch(tx, timer, pid, reply_router, dispatch).await
        }
        OpenGenServerDelivery::Cast(message) => {
            let action = match decode_selected_owned::<T::Cast>(message) {
                Ok((source, message)) => {
                    let mut context = ServiceContext::new(&reply_router);
                    let action = service.handle_cast(message, &mut context);
                    drop(source);
                    action
                }
                Err(message) => {
                    let mut context = ServiceContext::new(&reply_router);
                    service.handle_foreign_cast(message, &mut context)
                }
            };
            apply_action(tx, timer, pid, reply_router, service, action)
        }
        OpenGenServerDelivery::Info(message) => {
            let action = match decode_selected_owned::<T::Info>(message) {
                Ok((source, message)) => {
                    let mut context = ServiceContext::new(&reply_router);
                    let action = service.handle_info(message, &mut context);
                    drop(source);
                    action
                }
                Err(message) => {
                    let mut context = ServiceContext::new(&reply_router);
                    service.handle_foreign_info(message, &mut context)
                }
            };
            apply_action(tx, timer, pid, reply_router, service, action)
        }
        OpenGenServerDelivery::System {
            request,
            from,
            source,
        } => {
            let request_shape = dreamvm_etf::owned_to_etf(request.clone())
                .map(erly_node_substrate::classify_system_message);
            drop(source);
            match request_shape {
                Ok(SystemMessage::GetState) => {
                    let rendered = service
                        .inspect_state()
                        .unwrap_or_else(|| OwnedTerm::portable_atom(Atom::known("$opaque")));
                    let _ = tx.reply_term(from, (Atom::known("ok"), rendered));
                    drop(request);
                    Served::Continue(TypedState {
                        service,
                        reply_router,
                    })
                }
                Ok(SystemMessage::Terminate { .. }) => {
                    drop(from);
                    let reason = selected_tuple_field(request, 1).unwrap_or_else(|source| source);
                    apply_action(
                        tx,
                        timer,
                        pid,
                        reply_router,
                        service,
                        TypedAction::Stop { reason },
                    )
                }
                _ => {
                    drop((request, from));
                    Served::Continue(TypedState {
                        service,
                        reply_router,
                    })
                }
            }
        }
        OpenGenServerDelivery::Timeout { message, .. } => {
            drop(message);
            unreachable!("receive-timeout arbitration resolves timeout deliveries")
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_call_dispatch<T: TypedGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    reply_router: TypedReplyRouter,
    dispatch: TypedCallDispatch<T>,
) -> Served<TypedState<T>> {
    match dispatch {
        TypedCallDispatch::Continue {
            state,
            reply,
            timeout,
            hibernate,
        } => {
            if let Some((context, reply)) = reply {
                let _ = tx.reply_term(context.reply_to, reply);
            }
            if let Some(after) = timeout
                && timer.arm(tx, pid, after) == ReceiveTimeoutArm::SubstrateClosed
            {
                return Served::SubstrateClosed(TypedState {
                    service: state,
                    reply_router,
                });
            }
            let state = TypedState {
                service: state,
                reply_router,
            };
            if hibernate {
                Served::Hibernate(state)
            } else {
                Served::Continue(state)
            }
        }
        TypedCallDispatch::Stop {
            state,
            reason,
            reply,
        } => {
            let exit_reason = reason.clone().into_raw();
            let fenced = begin_hosted_exit_term(tx, pid, exit_reason.clone());
            // OTP gen_server.erl runs terminate first and sends the reply in an
            // `after` clause. Preserve that guarantee without swallowing a Rust
            // panic: the outer process boundary still owns panic containment
            // and the resulting exit reason.
            let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut context = ServiceContext::new(&reply_router);
                state.terminate(reason, &mut context)
            }));
            if let Some((context, reply)) = reply {
                let _ = tx.reply_term(context.reply_to, reply);
            }
            if let Err(payload) = termination {
                std::panic::resume_unwind(payload);
            }
            if fenced {
                complete_hosted_exit_term(tx, pid, exit_reason);
            }
            Served::Stopped
        }
        TypedCallDispatch::Unmatched { .. } => {
            unreachable!("typed call fallback is resolved before applying its action")
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
async fn apply_call_dispatch<T: TypedGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    reply_router: TypedReplyRouter,
    dispatch: TypedCallDispatch<T>,
) -> Served<TypedState<T>> {
    match dispatch {
        TypedCallDispatch::Continue {
            state,
            reply,
            timeout,
            hibernate,
        } => {
            if let Some(reply) = reply {
                reply.publish(tx);
            }
            if let Some(after) = timeout
                && timer.arm(tx, pid, after) == ReceiveTimeoutArm::SubstrateClosed
            {
                return Served::SubstrateClosed(TypedState {
                    service: state,
                    reply_router,
                });
            }
            let state = TypedState {
                service: state,
                reply_router,
            };
            if hibernate {
                Served::Hibernate(state)
            } else {
                Served::Continue(state)
            }
        }
        TypedCallDispatch::Stop {
            state,
            reason,
            reply,
        } => {
            let fenced = tx
                .begin_hosted_exit_owned(pid.to_erly(), reason.clone())
                .is_ok();
            let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut context = ServiceContext::new(&reply_router);
                state.terminate(reason, &mut context)
            }));
            if let Some(reply) = reply {
                reply.publish(tx);
            }
            if fenced {
                let _ = tx.complete_hosted_exit_owned(pid.to_erly());
            }
            if let Err(payload) = termination {
                std::panic::resume_unwind(payload);
            }
            Served::Stopped
        }
        TypedCallDispatch::Unmatched { .. } => {
            unreachable!("typed call fallback is resolved before applying its action")
        }
        TypedCallDispatch::DefaultBadCall { state, request } => {
            let mut ready = match tx
                .begin_hosted_exit_typed(pid.to_erly(), (Atom::known("bad_call"), request))
                .await
            {
                Ok(ready) => ready,
                Err(_) => {
                    let source = SelectedNativeExitSource::system_limit();
                    if let Err(source) = reply_router
                        .host_op_tx
                        .send_selected_native_exit_source(pid.clone(), source)
                    {
                        crate::retire_selected_native_exit_source(source);
                    }
                    drop(state);
                    return Served::Stopped;
                }
            };
            let reason = ready.take_reason();
            let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut context = ServiceContext::new(&reply_router);
                state.terminate(reason, &mut context)
            }));
            let _ = ready.complete();
            if let Err(payload) = termination {
                std::panic::resume_unwind(payload);
            }
            Served::Stopped
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn apply_action<T: TypedGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    reply_router: TypedReplyRouter,
    service: T,
    action: TypedAction,
) -> Served<TypedState<T>> {
    match action {
        TypedAction::Continue => Served::Continue(TypedState {
            service,
            reply_router,
        }),
        TypedAction::ContinueTimeout { after } => {
            let state = TypedState {
                service,
                reply_router,
            };
            match timer.arm(tx, pid, after) {
                ReceiveTimeoutArm::Armed => Served::Continue(state),
                ReceiveTimeoutArm::SubstrateClosed => Served::SubstrateClosed(state),
            }
        }
        TypedAction::Hibernate => Served::Hibernate(TypedState {
            service,
            reply_router,
        }),
        TypedAction::Stop { reason } => {
            let exit_reason = reason.clone().into_raw();
            let fenced = begin_hosted_exit_term(tx, pid, exit_reason.clone());
            let mut context = ServiceContext::new(&reply_router);
            service.terminate(reason, &mut context);
            if fenced {
                complete_hosted_exit_term(tx, pid, exit_reason);
            }
            Served::Stopped
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn apply_action<T: TypedGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    reply_router: TypedReplyRouter,
    service: T,
    action: TypedAction,
) -> Served<TypedState<T>> {
    match action {
        TypedAction::Continue => Served::Continue(TypedState {
            service,
            reply_router,
        }),
        TypedAction::ContinueTimeout { after } => {
            let state = TypedState {
                service,
                reply_router,
            };
            match timer.arm(tx, pid, after) {
                ReceiveTimeoutArm::Armed => Served::Continue(state),
                ReceiveTimeoutArm::SubstrateClosed => Served::SubstrateClosed(state),
            }
        }
        TypedAction::Hibernate => Served::Hibernate(TypedState {
            service,
            reply_router,
        }),
        TypedAction::Stop { reason } => {
            let fenced = tx
                .begin_hosted_exit_owned(pid.to_erly(), reason.clone())
                .is_ok();
            let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut context = ServiceContext::new(&reply_router);
                service.terminate(reason, &mut context)
            }));
            if fenced {
                let _ = tx.complete_hosted_exit_owned(pid.to_erly());
            }
            if let Err(payload) = termination {
                std::panic::resume_unwind(payload);
            }
            Served::Stopped
        }
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_decode_tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    struct NonSendScratchDecoded(u8);

    impl Decode for NonSendScratchDecoded {
        type State = Rc<Cell<u8>>;

        fn begin_decode(
            _document: &dreamvm_nif::SelectedTermDocument,
            _node: dreamvm_nif::SelectedNodeId,
        ) -> Result<Self::State, ConvError> {
            Ok(Rc::new(Cell::new(0)))
        }

        fn resume_decode(
            state: &mut Self::State,
            _document: &dreamvm_nif::SelectedTermDocument,
            work_budget: usize,
        ) -> dreamvm_nif::SelectedDecodeProgress<Self> {
            assert!(work_budget > 0, "the host always supplies positive work");
            match state.get() {
                0 => {
                    state.set(1);
                    dreamvm_nif::SelectedDecodeProgress::Pending { work_charged: 1 }
                }
                1 => {
                    state.set(2);
                    dreamvm_nif::SelectedDecodeProgress::NeedCapacity {
                        work_charged: 1,
                        additional: 1,
                    }
                }
                _ => dreamvm_nif::SelectedDecodeProgress::Ready {
                    value: Self(state.get()),
                    work_charged: 1,
                },
            }
        }
    }

    #[test]
    fn selected_decode_completes_non_send_scratch_in_multiple_slices() {
        let source = OwnedTerm::portable_atom(Atom::known("typed_decode_source"));
        let (source, decoded) = decode_selected_owned::<NonSendScratchDecoded>(source)
            .expect("selected host decode completes");

        assert_eq!(decoded, NonSendScratchDecoded(2));
        assert_eq!(
            source.as_portable_atom().map(Atom::as_str),
            Some("typed_decode_source")
        );
    }

    #[test]
    fn selected_no_message_rejects_and_returns_the_exact_source() {
        let source = OwnedTerm::portable_atom(Atom::known("foreign_message"));
        let source = match decode_selected_owned::<NoMessage>(source) {
            Ok((_source, value)) => match value {},
            Err(source) => source,
        };

        assert_eq!(
            source.as_portable_atom().map(Atom::as_str),
            Some("foreign_message")
        );
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;
    use std::sync::mpsc;

    fn atom(name: &str) -> Atom {
        Atom::from_utf8(name.as_bytes()).expect("valid atom")
    }

    fn router_on(node: &str) -> (TypedReplyRouter, mpsc::Receiver<HostOp>) {
        let (tx, rx) = mpsc::channel();
        let (lifetime, _lifetime_rx) = tokio::sync::watch::channel(());
        let pid = ErlPid::new(atom(node), 7, 0, 0);
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let incarnation = identity_domain
            .begin_distribution_incarnation()
            .expect("begin typed callback test incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::select(
            erly_symbols::NodeName::parse(node).expect("valid node name"),
            0,
        );
        identity_domain
            .activate_distribution(&incarnation, &mut reservation)
            .expect("activate typed callback test identity");
        drop(incarnation);
        let host_op_tx = HostOpSender::without_wake_in_domain(tx, identity_domain);
        let pid = host_op_tx
            .identity_domain()
            .classify_pid(pid, None)
            .expect("callback pid belongs to its host-op domain");
        (
            TypedReplyRouter {
                runtime: Handle::current(),
                host_op_tx: RuntimeHostEffects::trusted(host_op_tx),
                pid_gen: Arc::new(PidGenerator::new()),
                atom_table: Arc::new(AtomTable::new(1_024)),
                service_pid: Some(pid),
                lifetime,
            },
            rx,
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn monitor_and_demonitor_queue_without_acknowledgement() {
        let (router, rx) = router_on("typed-monitor@host");
        let mut context = ServiceContext::new(&router);
        let target = router
            .host_op_tx
            .identity_domain()
            .mint_pid(9, 0)
            .expect("valid local target");
        let monitor = context.monitor(target).expect("monitor queues");
        context.demonitor(&monitor).expect("demonitor queues");

        assert!(matches!(
            rx.recv().expect("monitor"),
            HostOp::Monitor {
                ref_,
                deferred: false,
                ack: None,
                ..
            } if &ref_ == monitor.reference()
        ));
        assert!(matches!(
            rx.recv().expect("demonitor"),
            HostOp::Demonitor { ref_, ack: None, .. } if &ref_ == monitor.reference()
        ));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unnamed_vm_rejects_remote_monitor_without_queueing() {
        let (router, rx) = router_on("nonode@nohost");
        let mut context = ServiceContext::new(&router);

        assert_eq!(
            context.monitor(dreamvm_term::Pid::external(ErlPid::new(
                atom("peer@host"),
                1,
                0,
                0,
            ))),
            Err(ProcessEffectError::RemoteUnsupported)
        );
        assert!(rx.try_recv().is_err(), "rejected monitor must not queue");
    }

    #[tokio::test]
    async fn demonitor_queues_a_foreign_handle_for_idempotent_local_cleanup() {
        let (router, rx) = router_on("nonode@nohost");
        let mut context = ServiceContext::new(&router);
        let foreign = ProcessMonitor::new(DreamRef::external(
            ErlRef::new(atom("other@host"), 0, &[1, 0, 0]).expect("valid foreign ref"),
        ));

        context.demonitor(&foreign).expect("demonitor queues");
        assert!(matches!(
            rx.recv().expect("demonitor"),
            HostOp::Demonitor { ref_, ack: None, .. } if &ref_ == foreign.reference()
        ));
    }
}
