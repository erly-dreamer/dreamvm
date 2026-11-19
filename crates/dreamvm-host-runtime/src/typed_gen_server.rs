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
//! Typed mismatches go to channel-specific foreign callbacks. After an
//! envelope selects a callback channel, payload projection or storage refusals
//! go to its typed decode-rejection callback, whose default stops with
//! `system_limit` or `badarg`. Before a callback channel is selected, storage
//! refusal stops with `system_limit`, and failure to publish a magic-reference
//! recovery edge stops with `badarg`. Unknown calls stop with
//! `{bad_call, Request}`, and unknown casts and info messages are dropped.
//! Override the relevant callback when an open protocol is intentional.

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;

use dreamvm_messaging::Dest;
use dreamvm_messaging::{IntoDest, ProcessEffectError, ProcessMonitor, ReplyTo, Request};
use dreamvm_nif::{ConvError, Decode, Encode, OwnedDecodeRejection, OwnedTerm};

use dreamvm_nif::{OwnedDecodeCapacityRequest, OwnedDecodeProgress, OwnedDecodeSession};
#[cfg(test)]
use dreamvm_node_substrate::HostOpSender;
use dreamvm_node_substrate::{DreamSubstrateTx, HostMonitorTarget, HostOp, SubstrateError};

use dreamvm_node_substrate::{SelectedHostSendSource, SelectedNativeExitSource, SendDest};
use dreamvm_process::PidGenerator;
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef};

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

use crate::hibernate::Hibernate;

/// Exclusive process context borrowed by an asynchronous service factory.
///
/// Initialization uses the service's reserved pid and resident mailbox. Returning
/// the service state completes initialization; there is no separate ready call.
/// The factory's borrow ends before state is installed, so state cannot retain
/// this execution context. All effect methods refuse a closed process.
///
/// Applying BEAM code follows the same code-loading and cancellation contracts
/// as [`crate::AsyncCtx`]'s `apply` method. Dropping an active apply, including on an init
/// timeout, cancels the original process. Receiving uses its ordinary mailbox.
pub struct ServiceInitContext {
    router: TypedReplyRouter,
    mailbox: Arc<crate::process_tier::NativeMailbox>,
}

impl std::fmt::Debug for ServiceInitContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceInitContext")
            .field("self_pid", &self.router.pid())
            .finish_non_exhaustive()
    }
}

impl ServiceInitContext {
    fn new(router: TypedReplyRouter, mailbox: Arc<crate::process_tier::NativeMailbox>) -> Self {
        Self { router, mailbox }
    }

    /// This initializing service's BEAM pid.
    pub fn self_pid(&self) -> &DreamPid {
        self.router.pid()
    }

    /// Borrow this service's revocable resource ownership capability.
    ///
    /// Resources created with `Resource::new_owned(value, ctx.resource_owner())`
    /// receive owner-down notification when this original process exits,
    /// including initialization failure, cancellation and supervisor restart.
    pub fn resource_owner(&self) -> &dreamvm_resources::ResourceOwner {
        self.router.resource_owner()
    }

    /// Queue a typed message to this service's ordinary mailbox.
    ///
    /// # Errors
    ///
    /// Returns `ProcessGone` after process closure or `VmStopped` if the VM
    /// cannot accept the ordered send.
    pub fn send_self(
        &mut self,
        message: impl Encode + Send + 'static,
    ) -> Result<(), ProcessEffectError> {
        self.mailbox.ensure_live()?;
        self.router
            .host_op_tx
            .send_selected_host_source(
                self.router.pid().clone(),
                SendDest::LocalPid(self.router.pid().clone()),
                SelectedHostSendSource::from_typed(message),
            )
            .map_err(|source| {
                crate::process_tier::retire_native_home_value(source);
                ProcessEffectError::VmStopped
            })
    }

    /// Await the next ordinary mailbox message, or `None` after closure.
    ///
    /// Dropping before owner commit leaves mail unread; after commit it discards
    /// that delivery. This does not publish initialization readiness. A typed
    /// projection or storage refusal is returned as
    /// `Delivery::DecodeRejected` with the complete message and codec cause.
    pub async fn recv<T: Decode>(&mut self) -> Option<dreamvm_messaging::Delivery<T>> {
        let source = self
            .mailbox
            .receive(&self.router.host_op_tx, None, false)
            .await
            .ok()?;
        Some(crate::process_tier::decode_service_init_delivery(
            source,
            self.router.host_op_tx.reply_scope(),
        ))
    }

    /// Call a BEAM function under this service's pid.
    ///
    /// Arguments and the result are owned DREAM terms. Initial targets use
    /// ordinary loading and error-handler rules; embedded runtimes admit code
    /// explicitly. Uncaught exceptions exit the original process. A runtime
    /// without BEAM execution returns `Unavailable`.
    ///
    /// # Errors
    ///
    /// Returns `Unavailable` for unavailable execution, `Arguments` for an
    /// invalid argument source, `Resources` for bounded admission refusal, or
    /// `Closed` after process closure. Caught calls may return `Exception`.
    pub async fn apply(
        &mut self,
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
    ) -> dreamvm_messaging::ProcessApplyResult {
        self.mailbox
            .apply(
                &self.router.host_op_tx,
                self.router.pid(),
                dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
                dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
                false,
            )
            .await
    }

    /// Call a function while retaining ordinary BEAM exceptions as values.
    ///
    /// # Errors
    ///
    /// Returns `Unavailable` for unavailable execution, `Arguments` for an
    /// invalid argument source, `Resources` for bounded admission refusal, or
    /// `Closed` after process closure. Caught calls may return `Exception`.
    pub async fn apply_caught(
        &mut self,
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
    ) -> dreamvm_messaging::ProcessApplyResult {
        self.mailbox
            .apply(
                &self.router.host_op_tx,
                self.router.pid(),
                dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
                dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
                true,
            )
            .await
    }

    /// Apply an owned local or external fun under this service's pid.
    ///
    /// Initial BEAM targets follow ordinary code-loading rules; embedded runtimes
    /// admit code explicitly. Builtin funs need no OTP wrapper module. Invalid
    /// fun or arity exceptions retain the runtime bridge frame;
    /// accepted tail calls discard it. Typed admission errors have no BEAM
    /// stack. Uncaught exceptions exit the original process.
    ///
    /// # Errors
    ///
    /// Returns `Unavailable` for unavailable execution, `Arguments` for an
    /// invalid argument source, `Resources` for bounded admission refusal, or
    /// `Closed` after process closure. Caught calls may return `Exception`.
    pub async fn apply_fun(
        &mut self,
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
    ) -> dreamvm_messaging::ProcessApplyResult {
        self.mailbox
            .apply(
                &self.router.host_op_tx,
                self.router.pid(),
                dreamvm_messaging::ProcessApplyTarget::Fun(fun),
                dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
                false,
            )
            .await
    }

    /// Apply an owned fun while retaining ordinary BEAM exceptions as values.
    ///
    /// # Errors
    ///
    /// Returns `Unavailable` for unavailable execution, `Arguments` for an
    /// invalid argument source, `Resources` for bounded admission refusal, or
    /// `Closed` after process closure. Caught calls may return `Exception`.
    pub async fn apply_fun_caught(
        &mut self,
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
    ) -> dreamvm_messaging::ProcessApplyResult {
        self.mailbox
            .apply(
                &self.router.host_op_tx,
                self.router.pid(),
                dreamvm_messaging::ProcessApplyTarget::Fun(fun),
                dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
                true,
            )
            .await
    }
    /// Send a typed request under this initializer's reserved pid.
    ///
    /// The request uses the ordinary OTP `'$gen_call'` envelope. Global and
    /// `via` names resolve under the initializing pid before the request
    /// deadline begins. Pid and registered-name requests also work without
    /// BEAM execution. Returning state remains the initialization
    /// acknowledgement. Dropping an admitted request cancels its reply wait;
    /// the service becomes ready only after request cleanup retires.
    ///
    /// Destination and request may borrow non-Send local state. Both encode
    /// synchronously before this method returns its Send future.
    ///
    /// # Errors
    ///
    /// Returns [`dreamvm_messaging::ProcessCallError`] with the exact server
    /// exit reason, timeout, resolver error, or source-preserving reply decode
    /// failure. Non-pid registry results retain their exact returned term.
    pub fn call<'ctx, R, D>(
        &'ctx mut self,
        destination: D,
        request: R,
        timeout: impl Into<dreamvm_messaging::Timeout>,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<R::Reply, dreamvm_messaging::ProcessCallError>>
                + Send
                + 'ctx,
        >,
    >
    where
        R: Request,
        D: IntoDest,
        R::Reply: 'ctx,
    {
        let timeout = timeout.into();
        let pending = crate::process_tier::prepare_native_process_request(
            Some(Arc::clone(&self.mailbox)),
            &self.router.host_op_tx,
            self.router.pid(),
            destination,
            request,
        );
        Box::pin(async move {
            let pending = pending?;
            self.mailbox
                .ensure_live()
                .map_err(|_| dreamvm_messaging::ProcessCallError::Closed)?;
            let reply = pending.await_reply(timeout).await?;
            crate::node::decode_native_process_request_reply(reply)
        })
    }
}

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
    mailbox: Option<Arc<crate::process_tier::NativeMailbox>>,
    resource_owner: &'a dreamvm_resources::ResourceOwner,
    service_pid: &'a dreamvm_term::Pid,
    terminal_effects: Option<&'a dreamvm_node_substrate::ResidentHostEffects>,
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
            mailbox: router.native_mailbox.clone(),
            resource_owner: router.resource_owner(),
            terminal_effects: None,
            service_pid: router
                .service_pid
                .as_ref()
                .expect("typed callback context is bound before callbacks run"),
            _callback_scope: PhantomData,
        }
    }

    fn terminal(router: &'a TypedReplyRouter) -> Self {
        let mut context = Self::new(router);
        context.terminal_effects = router.terminal_effects.as_ref();
        context
    }

    /// This service's BEAM pid.
    pub fn self_pid(&self) -> &dreamvm_term::Pid {
        self.service_pid
    }

    /// Borrow this service's revocable resource ownership capability.
    ///
    /// Resources created with `Resource::new_owned(value, ctx.resource_owner())`
    /// receive owner-down notification when this original process exits,
    /// including cancellation and supervisor restart.
    pub fn resource_owner(&self) -> &dreamvm_resources::ResourceOwner {
        self.resource_owner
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
        let result = match self.terminal_effects {
            Some(effects) => effects.send_hosted_callback_source(destination, source),
            None => self.host_op_tx.send_selected_host_source(
                self.service_pid.clone(),
                destination,
                source,
            ),
        };
        result.map_err(|source| {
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

    /// Queue a one-shot timer that delivers a timeout tuple.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] for a remote
    /// destination, [`ProcessEffectError::UnroutableDestination`] for an alias,
    /// global name, or via destination, and [`ProcessEffectError::VmStopped`]
    /// when the timer effect lane is closed.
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

    /// Queue a one-shot timer that delivers the message unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] for a remote
    /// destination, [`ProcessEffectError::UnroutableDestination`] for an alias,
    /// global name, or via destination, and [`ProcessEffectError::VmStopped`]
    /// when the timer effect lane is closed.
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
        if let Some(effects) = self.terminal_effects {
            return effects
                .cancel_hosted_callback_timer(timer.clone())
                .map_err(|_| ProcessEffectError::VmStopped);
        }

        self.host_op_tx
            .send_selected_native_timer_access(self.service_pid.clone(), timer.clone(), true, None)
            .map_err(|_| ProcessEffectError::VmStopped)?;
        Ok(())
    }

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
pub enum TypedCallReply<R, S> {
    /// Suspend this callback while BEAM runs as the service, then resume the
    /// same state. Construct with [`Self::apply`] or [`Self::apply_caught`].
    /// Other service callbacks wait; this differs from [`Self::defer`].
    Apply(TypedCallApply<R, S>),
    /// Suspend this callback while a typed same-pid request completes.
    #[doc(hidden)]
    Request(TypedCallRequest<R, S>),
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
    #[doc(hidden)]
    DefaultBadCall {
        /// Exact unmatched request owner.
        request: OwnedTerm,
    },
}

/// Owned inputs and a one-shot state continuation for a suspended typed call.
///
/// Construct this action through [`TypedCallReply::apply`],
/// [`TypedCallReply::apply_caught`], or their owned-fun forms. The continuation
/// receives a fresh borrowed context after BEAM returns to the original home.
pub struct TypedCallApply<R, S> {
    target: dreamvm_messaging::ProcessApplyTarget,
    arguments: dreamvm_node_substrate::ProcessApplyArguments,
    caught: bool,
    resume: Box<TypedCallContinuation<R, S>>,
}

/// Prepared same-pid request retained by one serialized typed callback.
#[doc(hidden)]
pub struct TypedCallRequest<R, S> {
    pending: Result<
        crate::process_tier::PreparedNativeProcessRequest,
        dreamvm_messaging::ProcessCallError,
    >,
    timeout: dreamvm_messaging::Timeout,
    resume: Box<TypedCallRequestContinuation<R, S>>,
}

type TypedCallRequestContinuation<R, S> = dyn FnOnce(
        &mut S,
        Result<OwnedTerm, dreamvm_messaging::ProcessCallError>,
        &mut ServiceContext<'_>,
    ) -> TypedCallReply<R, S>
    + Send;

type TypedCallContinuation<R, S> = dyn FnOnce(
        &mut S,
        dreamvm_messaging::ProcessApplyResult,
        &mut ServiceContext<'_>,
    ) -> TypedCallReply<R, S>
    + Send;

impl<R: 'static, S: 'static> TypedCallReply<R, S> {
    /// Run a prepared generated import under this service's original process.
    ///
    /// Prepare with the generated `function_prepare(context, arguments)` during
    /// the callback. Inputs retire before this action retains the owned recipe.
    /// Other callbacks wait until its one-shot continuation returns. The action
    /// preserves the original state and reply capability. Process termination
    /// suppresses the continuation and releases its retained captures.
    pub fn import<T: dreamvm_nif::Decode + 'static>(
        call: dreamvm_nif::imports::ProcessImport<T>,
        resume: impl FnOnce(
            &mut S,
            Result<T, dreamvm_nif::ImportError>,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        let (registration, arguments) = call.into_parts();
        Self::apply_arguments(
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
    /// callback with the reply or the exact request error.
    ///
    /// The request uses the ordinary OTP `'$gen_call'` envelope and one
    /// cancellable monitor-alias transaction. Global and `via` names resolve
    /// under this pid before the timeout begins. Other callbacks wait until
    /// this one-shot continuation returns its next action. Dropping the
    /// service retires the wait through the original process owner.
    pub fn call<Q, D>(
        context: &mut ServiceContext<'_>,
        destination: D,
        request: Q,
        timeout: impl Into<dreamvm_messaging::Timeout>,
        resume: impl FnOnce(
            &mut S,
            Result<Q::Reply, dreamvm_messaging::ProcessCallError>,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self
    where
        Q: Request,
        D: IntoDest,
    {
        let pending = crate::process_tier::prepare_native_process_request(
            context.mailbox.clone(),
            context.host_op_tx,
            context.service_pid,
            destination,
            request,
        );
        Self::Request(TypedCallRequest {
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

    /// Call an exported BEAM function as this service, then resume its
    /// state with the independently owned result or an admission error.
    ///
    /// BEAM shares this service's pid, mailbox and dictionary. No second
    /// callback runs until the continuation returns its next action. An
    /// uncaught exception terminates the service without resuming this call;
    /// use [`Self::apply_caught`] to inspect a BEAM exception and continue.
    /// Initial targets use ordinary loading and error-handler rules; embedded
    /// runtimes admit code explicitly. Without the `beam` feature, the
    /// continuation receives `Unavailable`.
    pub fn apply(
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
            arguments,
            false,
            resume,
        )
    }

    /// Call a BEAM function and resume even when it raises, retaining
    /// the exact exception class, reason and stacktrace in the result.
    pub fn apply_caught(
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
            arguments,
            true,
            resume,
        )
    }

    /// Call an owned local or external fun as this service and resume its
    /// state. Initial BEAM targets follow ordinary loading and error-handler
    /// rules; embedded runtimes admit code explicitly. Builtin funs need no loaded
    /// OTP wrapper. Exceptions terminate the service.
    pub fn apply_fun(
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            dreamvm_messaging::ProcessApplyTarget::Fun(fun),
            arguments,
            false,
            resume,
        )
    }

    /// Call an owned BEAM fun and resume with its result or exact caught
    /// exception. Invalid fun and arity errors include the runtime's real
    /// `dreamvm_native_apply:apply/2` entry frame; accepted tails discard it.
    pub fn apply_fun_caught(
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            dreamvm_messaging::ProcessApplyTarget::Fun(fun),
            arguments,
            true,
            resume,
        )
    }

    fn apply_target(
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: Vec<OwnedTerm>,
        caught: bool,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_arguments(
            target,
            dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
            caught,
            resume,
        )
    }

    fn apply_arguments(
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::Apply(TypedCallApply {
            target,
            arguments,
            caught,
            resume: Box::new(resume),
        })
    }
}

/// A type-erased future used by a deferred typed gen_server reply.
///
/// Service code normally creates this through [`TypedCallReply::defer`],
/// [`TypedCallReply::defer_timeout`], or
/// [`TypedCallReply::defer_hibernate`].
pub struct TypedDeferredReply<R> {
    future: Pin<Box<dyn Future<Output = R> + Send + 'static>>,
}

impl<R, S> TypedCallReply<R, S> {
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

    /// Reply and stop with an exact selected reason owner.
    pub fn stop(reply: R, reason: OwnedTerm) -> Self {
        Self::Stop { reply, reason }
    }

    /// Stop without replying, retaining the exact selected reason owner.
    pub fn stop_no_reply(reason: OwnedTerm) -> Self {
        Self::StopNoReply { reason }
    }
}

/// What a typed cast, info message, or foreign term does after the callback
/// has updated the service.
pub enum TypedAction<S> {
    /// Suspend this callback for same-pid BEAM work, then resume its state.
    /// Construct with [`Self::apply`] or its caught and owned-fun forms.
    Apply(TypedActionApply<S>),
    /// Suspend this callback while a typed same-pid request completes.
    #[doc(hidden)]
    Request(TypedActionRequest<S>),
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

impl<S> TypedAction<S> {
    /// Stop the selected service with an exact canonical reason owner.
    pub fn stop(reason: OwnedTerm) -> Self {
        Self::Stop { reason }
    }
}

pub(crate) fn open_envelope_decode_rejection_exit_atom(
    rejection: &OwnedDecodeRejection,
) -> Option<&'static str> {
    match rejection {
        OwnedDecodeRejection::Storage | OwnedDecodeRejection::MagicReference => {
            Some(decode_rejection_exit_atom(rejection))
        }
        _ => None,
    }
}

fn decode_rejection_exit_atom(rejection: &OwnedDecodeRejection) -> &'static str {
    if matches!(rejection, OwnedDecodeRejection::Storage) {
        "system_limit"
    } else {
        "badarg"
    }
}

fn decode_rejection_exit_reason(rejection: &OwnedDecodeRejection) -> OwnedTerm {
    OwnedTerm::portable_atom(Atom::known(decode_rejection_exit_atom(rejection)))
}

/// Owned BEAM inputs and one-shot state continuation for a typed callback.
///
/// Construct through [`TypedAction::apply`], [`TypedAction::apply_caught`],
/// or their owned-fun forms. The continuation receives a fresh callback context
/// only after BEAM returns to the original service home.
pub struct TypedActionApply<S> {
    target: dreamvm_messaging::ProcessApplyTarget,
    arguments: dreamvm_node_substrate::ProcessApplyArguments,
    caught: bool,
    resume: Box<TypedActionContinuation<S>>,
}

/// Prepared same-pid request retained by one serialized typed callback.
/// Construct through [`TypedAction::call`].
#[doc(hidden)]
pub struct TypedActionRequest<S> {
    pending: Result<
        crate::process_tier::PreparedNativeProcessRequest,
        dreamvm_messaging::ProcessCallError,
    >,
    timeout: dreamvm_messaging::Timeout,
    resume: Box<TypedActionRequestContinuation<S>>,
}

type TypedActionRequestContinuation<S> = dyn FnOnce(
        &mut S,
        Result<OwnedTerm, dreamvm_messaging::ProcessCallError>,
        &mut ServiceContext<'_>,
    ) -> TypedAction<S>
    + Send;

type TypedActionContinuation<S> = dyn FnOnce(&mut S, dreamvm_messaging::ProcessApplyResult, &mut ServiceContext<'_>) -> TypedAction<S>
    + Send;

impl<S: 'static> TypedAction<S> {
    /// Run a prepared generated import under this service's original process.
    ///
    /// Prepare with the generated `function_prepare(context, arguments)` during
    /// the callback. Inputs retire before this action retains the owned recipe.
    /// Other callbacks wait until its one-shot continuation returns. The action
    /// preserves the original state and reply capability. Process termination
    /// suppresses the continuation and releases its retained captures.
    pub fn import<T: dreamvm_nif::Decode + 'static>(
        call: dreamvm_nif::imports::ProcessImport<T>,
        resume: impl FnOnce(
            &mut S,
            Result<T, dreamvm_nif::ImportError>,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        let (registration, arguments) = call.into_parts();
        Self::apply_arguments(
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

    /// Call a typed service request while preserving this service's state.
    ///
    /// The monitored request uses this service's pid and mailbox. Global and
    /// `via` destinations resolve under this pid before the timeout begins.
    /// Other callbacks wait until this one-shot continuation returns the next
    /// action. Timeout or request cancellation leaves accepted target work
    /// running. Direct local destinations work without BEAM execution.
    pub fn call<Q, D>(
        context: &mut ServiceContext<'_>,
        destination: D,
        request: Q,
        timeout: impl Into<dreamvm_messaging::Timeout>,
        resume: impl FnOnce(
            &mut S,
            Result<Q::Reply, dreamvm_messaging::ProcessCallError>,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self
    where
        Q: Request,
        D: IntoDest,
    {
        let pending = crate::process_tier::prepare_native_process_request(
            context.mailbox.clone(),
            context.host_op_tx,
            context.service_pid,
            destination,
            request,
        );
        Self::Request(TypedActionRequest {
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

    /// Call an exported BEAM function as this service, then resume its
    /// state with the independently owned result or an admission error.
    ///
    /// BEAM shares this service's pid, mailbox and dictionary. No second
    /// callback runs until the continuation returns its next action. An
    /// uncaught exception terminates the service without resuming this callback;
    /// use [`Self::apply_caught`] to inspect a BEAM exception and continue.
    /// Initial targets use ordinary loading and error-handler rules; embedded
    /// runtimes admit code explicitly. Without the `beam` feature, the
    /// continuation receives `Unavailable`.
    pub fn apply(
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
            arguments,
            false,
            resume,
        )
    }

    /// Call a BEAM function and resume even when it raises, retaining
    /// the exact exception class, reason and stacktrace in the result.
    pub fn apply_caught(
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            dreamvm_messaging::ProcessApplyTarget::Mfa { module, function },
            arguments,
            true,
            resume,
        )
    }

    /// Call an owned local or external fun as this service and resume its
    /// state. Initial BEAM targets follow ordinary loading and error-handler
    /// rules; embedded runtimes admit code explicitly. Builtin funs need no loaded
    /// OTP wrapper. Exceptions terminate the service.
    pub fn apply_fun(
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            dreamvm_messaging::ProcessApplyTarget::Fun(fun),
            arguments,
            false,
            resume,
        )
    }

    /// Call an owned BEAM fun and resume with its result or exact caught
    /// exception. Invalid fun and arity errors include the runtime's real
    /// `dreamvm_native_apply:apply/2` entry frame; accepted tails discard it.
    pub fn apply_fun_caught(
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_target(
            dreamvm_messaging::ProcessApplyTarget::Fun(fun),
            arguments,
            true,
            resume,
        )
    }

    fn apply_target(
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: Vec<OwnedTerm>,
        caught: bool,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::apply_arguments(
            target,
            dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
            caught,
            resume,
        )
    }

    fn apply_arguments(
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
        resume: impl FnOnce(
            &mut S,
            dreamvm_messaging::ProcessApplyResult,
            &mut ServiceContext<'_>,
        ) -> Self
        + Send
        + 'static,
    ) -> Self {
        Self::Apply(TypedActionApply {
            target,
            arguments,
            caught,
            resume: Box::new(resume),
        })
    }
}

#[derive(Clone)]
struct TypedReplyRouter {
    runtime: Handle,
    host_op_tx: RuntimeHostEffects,
    pid_gen: Arc<PidGenerator>,
    service_pid: Option<dreamvm_term::Pid>,
    resource_owner: Option<dreamvm_resources::ResourceOwner>,
    native_mailbox: Option<Arc<crate::process_tier::NativeMailbox>>,
    terminal_effects: Option<dreamvm_node_substrate::ResidentHostEffects>,
    /// Kept by the service state and its short-lived reply contexts. Deferred
    /// tasks hold only receivers, so dropping the service closes the channel
    /// and cancels every outstanding reply future even on a borrowed runtime.
    lifetime: tokio::sync::watch::Sender<()>,
}

impl TypedReplyRouter {
    fn native_home_is_closed(&self) -> bool {
        self.native_mailbox
            .as_ref()
            .is_some_and(|mailbox| mailbox.ensure_live().is_err())
    }

    fn resource_owner(&self) -> &dreamvm_resources::ResourceOwner {
        self.resource_owner
            .as_ref()
            .expect("admitted service retains its resource owner")
    }

    fn pid(&self) -> &DreamPid {
        self.service_pid
            .as_ref()
            .expect("typed router is bound before use")
    }

    fn from_scheduler(sched: &Scheduler, runtime: &Handle) -> Self {
        let (lifetime, _receiver) = tokio::sync::watch::channel(());
        Self {
            runtime: runtime.clone(),
            host_op_tx: RuntimeHostEffects::trusted(sched.host_op_sender()),
            pid_gen: sched.arc_pid_gen(),
            service_pid: None,
            resource_owner: None,
            native_mailbox: None,
            terminal_effects: None,
            lifetime,
        }
    }

    fn from_resident_runtime(resident: &dreamvm_sched::ResidentRuntime, runtime: &Handle) -> Self {
        let (lifetime, _receiver) = tokio::sync::watch::channel(());
        Self {
            runtime: runtime.clone(),
            host_op_tx: RuntimeHostEffects::resident(resident.resident_effects()),
            pid_gen: resident.pid_generator(),
            service_pid: Some(resident.resident_effects().pid().clone()),
            resource_owner: Some(
                resident
                    .take_resource_owner()
                    .expect("accepted service owns its original resource capability"),
            ),
            native_mailbox: None,
            terminal_effects: None,
            lifetime,
        }
    }

    fn sink(&self, reply_to: ReplyTo) -> TypedReplySink {
        TypedReplySink {
            host_op_tx: self.host_op_tx.clone(),
            pid_gen: Arc::clone(&self.pid_gen),
            service_pid: self
                .service_pid
                .clone()
                .expect("typed reply router is bound before callbacks run"),
            reply_to,
        }
    }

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
    service_pid: dreamvm_term::Pid,
    reply_to: ReplyTo,
}

impl TypedReplySink {
    fn reply<R: Encode + Send + 'static>(self, reply: R) {
        let mut tx = self
            .host_op_tx
            .into_substrate(self.pid_gen, self.service_pid);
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
    fn defer<R: Encode + Send + 'static>(self, reply: TypedDeferredReply<R>) {
        self.router.spawn(self.reply_to, reply);
    }
}

/// A protocol with no valid messages.
///
/// Use this as [`TypedGenServer::Cast`] or [`TypedGenServer::Info`] when a
/// service does not support that channel. Every term is a typed mismatch and
/// is passed to the matching channel-specific foreign callback.
#[derive(Debug)]
pub enum NoMessage {}

impl Decode for NoMessage {
    type State = ();

    fn begin_decode() -> Self::State {}

    fn resume_decode(
        _state: &mut Self::State,
        _cursor: &mut dreamvm_nif::DecodeCursor,
        _work_budget: usize,
    ) -> dreamvm_nif::DecodeProgress<Self> {
        dreamvm_nif::DecodeProgress::Failed {
            error: ConvError::wrong_type("no message", "term"),
            work_charged: 0,
        }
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
pub trait HandleCall<R: Request>: Sized {
    /// Handle `request` and choose the reply action.
    fn handle_call(
        &mut self,
        request: R,
        context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<R::Reply, Self>;
}

/// Opaque request continuation carried by `TypedCallDispatch`.
#[doc(hidden)]
pub struct SelectedTypedRequest<S> {
    state: S,
    pending: Result<
        crate::process_tier::PreparedNativeProcessRequest,
        dreamvm_messaging::ProcessCallError,
    >,
    timeout: dreamvm_messaging::Timeout,
    resume: Box<SelectedTypedRequestContinuation<S>>,
}

type SelectedTypedRequestContinuation<S> = dyn FnOnce(S, Result<OwnedTerm, dreamvm_messaging::ProcessCallError>) -> TypedCallDispatch<S>
    + Send;

#[doc(hidden)]
#[allow(missing_docs)]
// Decode refusal carries the withdrawn request and its exact reply authority
// inline. Boxing would add an allocation failure after mailbox withdrawal.
#[allow(clippy::large_enum_variant)]
pub enum TypedCallDispatch<S> {
    Continue {
        state: S,

        reply: Option<SelectedTypedReply>,
        timeout: Option<Duration>,
        hibernate: bool,
    },
    Stop {
        state: S,
        reason: OwnedTerm,

        reply: Option<SelectedTypedReply>,
    },

    Apply {
        state: S,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
        resume: Box<dyn FnOnce(S, dreamvm_messaging::ProcessApplyResult) -> Self + Send>,
    },

    Request(SelectedTypedRequest<S>),

    Unmatched {
        state: S,
        reply: TypedReplyContext,
        request: OwnedTerm,
    },

    DecodeRejected {
        state: S,
        reply: TypedReplyContext,
        request: OwnedTerm,
        rejection: OwnedDecodeRejection,
    },

    DefaultBadCall {
        state: S,
        request: OwnedTerm,
    },
}

/// Opaque deferred reply carried by typed call-set dispatch.
#[doc(hidden)]
pub struct SelectedTypedReply {
    publish: Box<dyn FnOnce(&mut DreamSubstrateTx) + Send + 'static>,
}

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
    /// Decode and dispatch one selected owned call without exposing a raw
    /// execution term to the host task.
    fn dispatch_owned(
        state: S,
        request: OwnedTerm,
        reply: TypedReplyContext,
    ) -> TypedCallDispatch<S>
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
    fn dispatch_owned(
        mut state: S,
        request: OwnedTerm,
        reply_context: TypedReplyContext,
    ) -> TypedCallDispatch<S>
    where
        S: Send + 'static,
    {
        let (source, request) = match decode_selected_owned::<R>(request) {
            Ok(decoded) => decoded,
            Err((request, OwnedDecodeRejection::Typed(_))) => {
                return TypedCallDispatch::Unmatched {
                    state,
                    reply: reply_context,
                    request,
                };
            }
            Err((request, rejection)) => {
                return TypedCallDispatch::DecodeRejected {
                    state,
                    reply: reply_context,
                    request,
                    rejection,
                };
            }
        };
        let callback_reply = {
            let mut context = ServiceContext::new(&reply_context.router);
            <S as HandleCall<R>>::handle_call(&mut state, request, &mut context)
        };
        drop(source);
        dispatch_call_reply(callback_reply, state, reply_context)
    }
}

impl<S, Head, Tail> CallSet<S> for CallCons<Head, Tail>
where
    Head: Request + Decode + Send + 'static,
    Head::Reply: Send + 'static,
    S: HandleCall<Head>,
    Tail: CallSet<S>,
{
    fn dispatch_owned(
        mut state: S,
        request: OwnedTerm,
        reply_context: TypedReplyContext,
    ) -> TypedCallDispatch<S>
    where
        S: Send + 'static,
    {
        let (source, request) = match decode_selected_owned::<Head>(request) {
            Ok(decoded) => decoded,
            Err((request, OwnedDecodeRejection::Typed(_))) => {
                return Tail::dispatch_owned(state, request, reply_context);
            }
            Err((request, rejection)) => {
                return TypedCallDispatch::DecodeRejected {
                    state,
                    reply: reply_context,
                    request,
                    rejection,
                };
            }
        };
        let callback_reply = {
            let mut context = ServiceContext::new(&reply_context.router);
            <S as HandleCall<Head>>::handle_call(&mut state, request, &mut context)
        };
        drop(source);
        dispatch_call_reply(callback_reply, state, reply_context)
    }
}

impl<S> CallSet<S> for NoMessage {
    fn dispatch_owned(
        state: S,
        request: OwnedTerm,
        reply: TypedReplyContext,
    ) -> TypedCallDispatch<S>
    where
        S: Send + 'static,
    {
        TypedCallDispatch::Unmatched {
            state,
            reply,
            request,
        }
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
    fn started(&mut self, _context: &mut ServiceContext<'_>) -> TypedAction<Self> {
        TypedAction::Continue
    }

    /// Handle a decoded cast (fire-and-forget).
    ///
    /// The default drops the cast. Call-only services can pair it with
    /// [`NoMessage`] so this method is never reached.
    fn handle_cast(
        &mut self,
        _msg: Self::Cast,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        TypedAction::Continue
    }

    /// Handle a decoded info message.
    ///
    /// The default drops the message. Call-only services can pair it with
    /// [`NoMessage`] so this method is never reached.
    fn handle_info(
        &mut self,
        _msg: Self::Info,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        TypedAction::Continue
    }

    /// Handle a selected call whose request did not match the declared call
    /// set while retaining the exact canonical request owner. The default
    /// installs `{bad_call, Request}` before invoking `terminate`; a bounded
    /// construction failure instead attempts a `system_limit` terminal and
    /// does not invoke `terminate` without the exact reason.
    fn handle_foreign_call(
        &mut self,
        request: OwnedTerm,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<OwnedTerm, Self> {
        TypedCallReply::DefaultBadCall { request }
    }

    /// Handle one selected cast payload that did not match the declared type.
    fn handle_foreign_cast(
        &mut self,
        _message: OwnedTerm,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        TypedAction::Continue
    }

    /// Handle one selected info message that did not match the declared type.
    fn handle_foreign_info(
        &mut self,
        _message: OwnedTerm,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        TypedAction::Continue
    }

    /// Handle a selected call whose typed decoder could not project the
    /// request. A typed mismatch instead follows `handle_foreign_call` or
    /// tries the next `calls![...]` alternative.
    ///
    /// The callback owns the exact request and codec cause. Its return value
    /// uses the normal call reply capability, so it can reply, continue, or
    /// stop. By default the service stops with `system_limit` for storage
    /// refusal and `badarg` for other codec refusals.
    fn handle_call_decode_rejected(
        &mut self,
        request: OwnedTerm,
        rejection: OwnedDecodeRejection,
        _context: &mut ServiceContext<'_>,
    ) -> TypedCallReply<OwnedTerm, Self> {
        let reason = decode_rejection_exit_reason(&rejection);
        drop(request);
        TypedCallReply::StopNoReply { reason }
    }

    /// Handle a selected cast whose typed decoder could not project the
    /// message. A typed mismatch instead follows `handle_foreign_cast`.
    ///
    /// The callback owns the exact message and codec cause. By default the
    /// service stops with `system_limit` for storage refusal and `badarg` for
    /// other codec refusals.
    fn handle_cast_decode_rejected(
        &mut self,
        message: OwnedTerm,
        rejection: OwnedDecodeRejection,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        let reason = decode_rejection_exit_reason(&rejection);
        drop(message);
        TypedAction::Stop { reason }
    }

    /// Handle a selected info message whose typed decoder could not project
    /// it. A typed mismatch instead follows `handle_foreign_info`.
    ///
    /// The callback owns the exact message and codec cause. By default the
    /// service stops with `system_limit` for storage refusal and `badarg` for
    /// other codec refusals.
    fn handle_info_decode_rejected(
        &mut self,
        message: OwnedTerm,
        rejection: OwnedDecodeRejection,
        _context: &mut ServiceContext<'_>,
    ) -> TypedAction<Self> {
        let reason = decode_rejection_exit_reason(&rejection);
        drop(message);
        TypedAction::Stop { reason }
    }

    /// Return an owned selected state value for `sys:get_state`.
    /// Used by both `sys:get_state` and the native `sys:get_status` report.
    /// A missing representation is reported as `$opaque`.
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

    fn handle_cast(
        _state: Self::State,
        _msg: EtfTerm,
    ) -> erly_genserver_core::CastReply<Self::State> {
        unreachable!("typed casts are dispatched by the direct DREAM-term driver")
    }

    fn handle_info(
        _state: Self::State,
        _msg: EtfTerm,
    ) -> erly_genserver_core::InfoReply<Self::State> {
        unreachable!("typed info is dispatched by the direct DREAM-term driver")
    }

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

    fn bind_resource_owner(state: &mut Self::State, owner: dreamvm_resources::ResourceOwner) {
        debug_assert!(state.reply_router.resource_owner.is_none());
        state.reply_router.resource_owner = Some(owner);
    }

    fn bind_mailbox(state: &mut Self::State, mailbox: Arc<crate::process_tier::NativeMailbox>) {
        state.reply_router.native_mailbox = Some(mailbox);
    }

    fn bind_pid(state: &mut Self::State, pid: &DreamPid) {
        state.reply_router.terminal_effects = state
            .reply_router
            .host_op_tx
            .capture_hosted_callback_effects(pid.clone());
        state.reply_router.service_pid = Some(pid.clone());
    }

    async fn started(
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
        apply_action(tx, timer, pid, reply_router, service, action).await
    }

    async fn run_continue(
        _tx: &mut DreamSubstrateTx,
        _timer: &mut ReceiveTimeout,
        _pid: &DreamPid,
        state: Self::State,
        _cont: EtfTerm,
    ) -> ContinueControl<Self::State> {
        ContinueControl::Continue(state)
    }

    async fn serve_one_owned(
        tx: &mut DreamSubstrateTx,
        timer: &mut ReceiveTimeout,
        pid: &DreamPid,
        _atom_table: &AtomTable,
        state: Self::State,
        suspended: &mut bool,
        delivery: dreamvm_messaging::OpenGenServerDelivery,
    ) -> Served<Self::State> {
        serve_typed_owned::<T>(tx, timer, pid, state, suspended, delivery).await
    }

    async fn stop_continue(
        _tx: &mut DreamSubstrateTx,
        _pid: &DreamPid,
        _reason: EtfTerm,
        _state: Self::State,
    ) {
        unreachable!("typed services do not expose init continue callbacks")
    }

    fn terminate_from_vm_exit(
        _tx: &mut DreamSubstrateTx,
        _pid: &DreamPid,
        reason: OwnedTerm,
        state: Self::State,
    ) {
        let mut context = ServiceContext::terminal(&state.reply_router);
        state.service.terminate(reason, &mut context);
    }

    fn shutdown(_tx: &mut DreamSubstrateTx, _pid: &DreamPid, state: Self::State) {
        let mut context = ServiceContext::new(&state.reply_router);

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

pub(crate) fn seat_typed_gen_server_with_async_init<T, F>(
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
    F: for<'ctx> FnOnce(&'ctx mut ServiceInitContext) -> Pin<Box<dyn Future<Output = Result<T, crate::gen_server_host::HostedOwnedInitReason>> + Send + 'ctx>> + Send + 'static,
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
        move |resident, mailbox| {
            let reply_router = TypedReplyRouter::from_resident_runtime(resident, &init_runtime);
            let mut context = ServiceInitContext::new(reply_router, mailbox);
            async move {
                init(&mut context).await.map(|service| TypedState {
                    service,
                    reply_router: context.router,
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

pub(crate) fn seat_hibernating_typed_gen_server_with_async_init<T, F>(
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
    F: for<'ctx> FnOnce(&'ctx mut ServiceInitContext) -> Pin<Box<dyn Future<Output = Result<T, crate::gen_server_host::HostedOwnedInitReason>> + Send + 'ctx>> + Send + 'static,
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
        move |resident, mailbox| {
            let reply_router = TypedReplyRouter::from_resident_runtime(resident, &init_runtime);
            let mut context = ServiceInitContext::new(reply_router, mailbox);
            async move {
                init(&mut context).await.map(|service| TypedState {
                    service,
                    reply_router: context.router,
                })
            }
        },
    )
}

// A callback may select an original terminal while preparing its result.
// Keep its state for that terminal hook, but publish none of its new effects.
fn retire_call_reply<R, S>(reply: TypedCallReply<R, S>) {
    use crate::process_tier::{retire_native_home_value as retire, retire_process_apply_arguments};
    match reply {
        TypedCallReply::Apply(apply) => {
            retire(apply.target);
            retire_process_apply_arguments(apply.arguments);
            retire(apply.resume);
        }
        TypedCallReply::Request(request) => {
            retire(request.pending);
            retire(request.resume);
        }
        TypedCallReply::Reply(reply)
        | TypedCallReply::ReplyHibernate(reply)
        | TypedCallReply::ReplyTimeout { reply, .. } => retire(reply),
        TypedCallReply::Defer(reply)
        | TypedCallReply::DeferHibernate(reply)
        | TypedCallReply::DeferTimeout { reply, .. } => retire(reply),
        TypedCallReply::Stop { reply, reason } => {
            retire(reply);
            retire(reason);
        }
        TypedCallReply::StopNoReply { reason } => retire(reason),
        TypedCallReply::DefaultBadCall { request } => retire(request),
    }
}

fn retire_call_dispatch<S>(dispatch: TypedCallDispatch<S>) -> S {
    use crate::process_tier::{retire_native_home_value as retire, retire_process_apply_arguments};
    match dispatch {
        TypedCallDispatch::Continue { state, reply, .. } => {
            retire(reply);
            state
        }
        TypedCallDispatch::Stop {
            state,
            reason,
            reply,
        } => {
            retire(reason);
            retire(reply);
            state
        }
        TypedCallDispatch::Apply {
            state,
            target,
            arguments,
            resume,
            ..
        } => {
            retire(target);
            retire_process_apply_arguments(arguments);
            retire(resume);
            state
        }
        TypedCallDispatch::Request(SelectedTypedRequest {
            state,
            pending,
            resume,
            ..
        }) => {
            retire(pending);
            retire(resume);
            state
        }
        TypedCallDispatch::Unmatched {
            state,
            reply,
            request,
        } => {
            retire(reply);
            retire(request);
            state
        }
        TypedCallDispatch::DecodeRejected {
            state,
            reply,
            request,
            rejection: _,
        } => {
            retire(reply);
            retire(request);
            state
        }
        TypedCallDispatch::DefaultBadCall { state, request } => {
            retire(request);
            state
        }
    }
}

fn retire_action<S>(action: TypedAction<S>) {
    use crate::process_tier::{retire_native_home_value as retire, retire_process_apply_arguments};
    match action {
        TypedAction::Apply(apply) => {
            retire(apply.target);
            retire_process_apply_arguments(apply.arguments);
            retire(apply.resume);
        }
        TypedAction::Request(request) => {
            retire(request.pending);
            retire(request.resume);
        }
        TypedAction::Stop { reason } => retire(reason),
        TypedAction::Continue | TypedAction::ContinueTimeout { .. } | TypedAction::Hibernate => {}
    }
}

// Erase the reply type while retaining original state and reply authority.
fn dispatch_call_reply<R: Encode + Send + 'static, S: Send + 'static>(
    reply: TypedCallReply<R, S>,
    state: S,
    reply_context: TypedReplyContext,
) -> TypedCallDispatch<S> {
    if reply_context.router.native_home_is_closed() {
        retire_call_reply(reply);
        crate::process_tier::retire_native_home_value(reply_context);
        return TypedCallDispatch::Continue {
            state,
            reply: None,
            timeout: None,
            hibernate: false,
        };
    }
    match reply {
        TypedCallReply::Apply(apply) => TypedCallDispatch::Apply {
            state,
            target: apply.target,
            arguments: apply.arguments,
            caught: apply.caught,
            resume: Box::new(move |mut state, result| {
                let next = {
                    let mut context = ServiceContext::new(&reply_context.router);
                    (apply.resume)(&mut state, result, &mut context)
                };
                dispatch_call_reply(next, state, reply_context)
            }),
        },
        TypedCallReply::Request(request) => TypedCallDispatch::Request(SelectedTypedRequest {
            state,
            pending: request.pending,
            timeout: request.timeout,
            resume: Box::new(move |mut state, result| {
                let next = {
                    let mut context = ServiceContext::new(&reply_context.router);
                    (request.resume)(&mut state, result, &mut context)
                };
                dispatch_call_reply(next, state, reply_context)
            }),
        }),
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

pub(crate) fn decode_selected_owned<T: Decode>(
    source: OwnedTerm,
) -> Result<(OwnedTerm, T), (OwnedTerm, OwnedDecodeRejection)> {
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
                    Err(failure) => {
                        return Err((failure.session.into_source(), OwnedDecodeRejection::Storage));
                    }
                };
            }
            OwnedDecodeProgress::NeedCapacity {
                session: pending, ..
            } => {
                return Err((pending.into_source(), OwnedDecodeRejection::Storage));
            }
            OwnedDecodeProgress::Ready { source, value, .. } => return Ok((source, value)),
            OwnedDecodeProgress::Failed {
                source, rejection, ..
            } => return Err((source, rejection)),
        }
    }
}

fn decode_rejected_call<S: TypedGenServer>(
    mut service: S,
    request: OwnedTerm,
    rejection: OwnedDecodeRejection,
    reply: TypedReplyContext,
) -> TypedCallDispatch<S> {
    let fallback_reason = decode_rejection_exit_reason(&rejection);
    let action = {
        let mut context = ServiceContext::new(&reply.router);
        service.handle_call_decode_rejected(request, rejection, &mut context)
    };
    let action = match action {
        TypedCallReply::DefaultBadCall { request } => {
            crate::process_tier::retire_native_home_value(request);
            TypedCallReply::StopNoReply {
                reason: fallback_reason,
            }
        }
        action => action,
    };
    dispatch_call_reply(action, service, reply)
}

pub(crate) fn selected_tuple_field(
    source: OwnedTerm,
    field: usize,
) -> Result<OwnedTerm, OwnedTerm> {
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

async fn serve_typed_owned<T: TypedGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    state: TypedState<T>,
    suspended: &mut bool,
    delivery: dreamvm_messaging::OpenGenServerDelivery,
) -> Served<TypedState<T>> {
    use dreamvm_messaging::OpenGenServerDelivery;

    let TypedState {
        mut service,
        reply_router,
    } = state;
    match delivery {
        OpenGenServerDelivery::DecodeRejected { source, rejection } => {
            crate::process_tier::retire_native_home_value(source);
            let Some(reason) = open_envelope_decode_rejection_exit_atom(&rejection) else {
                crate::process_tier::retire_native_home_value(rejection);
                panic!("open typed gen-server decoder rejected its envelope invariant")
            };
            apply_action(
                tx,
                timer,
                pid,
                reply_router,
                service,
                TypedAction::Stop {
                    reason: OwnedTerm::portable_atom(Atom::known(reason)),
                },
            )
            .await
        }
        OpenGenServerDelivery::Call { msg, from } => {
            let dispatch = T::Calls::dispatch_owned(
                service,
                msg,
                TypedReplyContext {
                    router: reply_router.clone(),
                    reply_to: from,
                },
            );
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
                TypedCallDispatch::DecodeRejected {
                    state: rejected,
                    reply,
                    request,
                    rejection,
                } => decode_rejected_call(rejected, request, rejection, reply),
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
                Err((message, OwnedDecodeRejection::Typed(_))) => {
                    let mut context = ServiceContext::new(&reply_router);
                    service.handle_foreign_cast(message, &mut context)
                }
                Err((message, rejection)) => {
                    let mut context = ServiceContext::new(&reply_router);
                    service.handle_cast_decode_rejected(message, rejection, &mut context)
                }
            };
            apply_action(tx, timer, pid, reply_router, service, action).await
        }
        OpenGenServerDelivery::Info(message) => {
            let action = match decode_selected_owned::<T::Info>(message) {
                Ok((source, message)) => {
                    let mut context = ServiceContext::new(&reply_router);
                    let action = service.handle_info(message, &mut context);
                    drop(source);
                    action
                }
                Err((message, OwnedDecodeRejection::Typed(_))) => {
                    let mut context = ServiceContext::new(&reply_router);
                    service.handle_foreign_info(message, &mut context)
                }
                Err((message, rejection)) => {
                    let mut context = ServiceContext::new(&reply_router);
                    service.handle_info_decode_rejected(message, rejection, &mut context)
                }
            };
            apply_action(tx, timer, pid, reply_router, service, action).await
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
                Ok(message @ (SystemMessage::Suspend | SystemMessage::Resume)) => {
                    *suspended = matches!(message, SystemMessage::Suspend);
                    let _ = tx.reply_term(from, Atom::known("ok"));
                    drop(request);
                    Served::Continue(TypedState {
                        service,
                        reply_router,
                    })
                }
                Ok(SystemMessage::GetStatus) => {
                    let rendered = service
                        .inspect_state()
                        .unwrap_or_else(|| OwnedTerm::portable_atom(Atom::known("$opaque")));
                    drop(request);
                    let Some(mailbox) = reply_router.native_mailbox.as_ref() else {
                        return Served::SubstrateClosed(TypedState {
                            service,
                            reply_router,
                        });
                    };
                    let replied = crate::gen_server_host::reply_system_status(
                        tx,
                        pid,
                        from,
                        mailbox,
                        &reply_router.host_op_tx,
                        *suspended,
                        rendered,
                    )
                    .await;
                    let state = TypedState {
                        service,
                        reply_router,
                    };
                    if replied {
                        Served::Continue(state)
                    } else {
                        Served::SubstrateClosed(state)
                    }
                }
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
                    let _ = tx.reply_term(from, Atom::known("ok"));
                    let reason = selected_tuple_field(request, 1).unwrap_or_else(|source| source);
                    apply_action(
                        tx,
                        timer,
                        pid,
                        reply_router,
                        service,
                        TypedAction::Stop { reason },
                    )
                    .await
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

async fn apply_call_dispatch<T: TypedGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    reply_router: TypedReplyRouter,
    dispatch: TypedCallDispatch<T>,
) -> Served<TypedState<T>> {
    let mut dispatch = dispatch;
    loop {
        if reply_router.native_home_is_closed() {
            return Served::Continue(TypedState {
                service: retire_call_dispatch(dispatch),
                reply_router,
            });
        }
        if let TypedCallDispatch::Apply {
            state,
            target,
            arguments,
            caught,
            resume,
        } = dispatch
        {
            let result = reply_router
                .native_mailbox
                .as_ref()
                .expect("service driver binds its resident endpoint before callbacks")
                .apply(&reply_router.host_op_tx, pid, target, arguments, caught)
                .await;
            if matches!(result, Err(dreamvm_messaging::ProcessApplyError::Closed))
                || reply_router
                    .native_mailbox
                    .as_ref()
                    .unwrap()
                    .ensure_live()
                    .is_err()
            {
                crate::process_tier::retire_native_home_value(result);
                crate::process_tier::retire_native_home_value(resume);
                return Served::Continue(TypedState {
                    service: state,
                    reply_router,
                });
            }
            dispatch = resume(state, result);
            continue;
        }
        if let TypedCallDispatch::Request(SelectedTypedRequest {
            state,
            pending,
            timeout,
            resume,
        }) = dispatch
        {
            let result = match pending {
                Ok(pending) => pending.await_reply(timeout).await,
                Err(error) => Err(error),
            };
            if matches!(result, Err(dreamvm_messaging::ProcessCallError::Closed))
                || reply_router
                    .native_mailbox
                    .as_ref()
                    .unwrap()
                    .ensure_live()
                    .is_err()
            {
                crate::process_tier::retire_native_home_value(result);
                crate::process_tier::retire_native_home_value(resume);
                return Served::Continue(TypedState {
                    service: state,
                    reply_router,
                });
            }
            dispatch = resume(state, result);
            continue;
        }
        return match dispatch {
            TypedCallDispatch::Apply { .. } => {
                unreachable!("apply action is settled before reply disposition")
            }
            TypedCallDispatch::Request(_) => {
                unreachable!("request action is settled before reply disposition")
            }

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
                // The reply precedes source admission on this same ordered lane.
                // Closing the resident first would reject its ordinary reply.
                if let Some(reply) = reply {
                    reply.publish(tx);
                }
                let _ = tx
                    .prepare_hosted_exit_owned(pid.to_erly(), reason.clone())
                    .await;
                let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut context = ServiceContext::terminal(&reply_router);
                    state.terminate(reason, &mut context)
                }));
                if let Err(payload) = termination {
                    std::panic::resume_unwind(payload);
                }
                Served::Stopped
            }
            TypedCallDispatch::Unmatched { .. } => {
                unreachable!("typed call fallback is resolved before applying its action")
            }
            TypedCallDispatch::DecodeRejected {
                state,
                reply,
                request,
                rejection,
            } => {
                crate::process_tier::retire_native_home_value(request);
                crate::process_tier::retire_native_home_value(reply);
                let reason = decode_rejection_exit_reason(&rejection);
                let _ = tx
                    .prepare_hosted_exit_owned(pid.to_erly(), reason.clone())
                    .await;
                let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut context = ServiceContext::terminal(&reply_router);
                    state.terminate(reason, &mut context)
                }));
                if let Err(payload) = termination {
                    std::panic::resume_unwind(payload);
                }
                Served::Stopped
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
        };
    }
}

async fn apply_action<T: TypedGenServer>(
    tx: &mut DreamSubstrateTx,
    timer: &mut ReceiveTimeout,
    pid: &DreamPid,
    reply_router: TypedReplyRouter,
    service: T,
    action: TypedAction<T>,
) -> Served<TypedState<T>> {
    let mut service = service;
    let mut action = action;
    loop {
        if reply_router.native_home_is_closed() {
            retire_action(action);
            return Served::Continue(TypedState {
                service,
                reply_router,
            });
        }
        match action {
            TypedAction::Apply(apply) => {
                let result = reply_router
                    .native_mailbox
                    .as_ref()
                    .expect("service driver binds its resident endpoint before callbacks")
                    .apply(
                        &reply_router.host_op_tx,
                        pid,
                        apply.target,
                        apply.arguments,
                        apply.caught,
                    )
                    .await;
                if matches!(result, Err(dreamvm_messaging::ProcessApplyError::Closed))
                    || reply_router
                        .native_mailbox
                        .as_ref()
                        .unwrap()
                        .ensure_live()
                        .is_err()
                {
                    crate::process_tier::retire_native_home_value(result);
                    crate::process_tier::retire_native_home_value(apply.resume);
                    return Served::Continue(TypedState {
                        service,
                        reply_router,
                    });
                }
                let mut context = ServiceContext::new(&reply_router);
                action = (apply.resume)(&mut service, result, &mut context);
            }
            TypedAction::Request(request) => {
                let result = match request.pending {
                    Ok(pending) => pending.await_reply(request.timeout).await,
                    Err(error) => Err(error),
                };
                if matches!(result, Err(dreamvm_messaging::ProcessCallError::Closed))
                    || reply_router
                        .native_mailbox
                        .as_ref()
                        .unwrap()
                        .ensure_live()
                        .is_err()
                {
                    crate::process_tier::retire_native_home_value(result);
                    crate::process_tier::retire_native_home_value(request.resume);
                    return Served::Continue(TypedState {
                        service,
                        reply_router,
                    });
                }
                let mut context = ServiceContext::new(&reply_router);
                action = (request.resume)(&mut service, result, &mut context);
            }
            _ => break,
        }
    }
    match action {
        TypedAction::Apply(_) | TypedAction::Request(_) => {
            unreachable!("suspended actions settle before their final disposition")
        }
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
            let _ = tx
                .prepare_hosted_exit_owned(pid.to_erly(), reason.clone())
                .await;
            let termination = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut context = ServiceContext::terminal(&reply_router);
                service.terminate(reason, &mut context)
            }));
            if let Err(payload) = termination {
                std::panic::resume_unwind(payload);
            }
            Served::Stopped
        }
    }
}

impl dreamvm_nif::imports::PrepareProcessImportHost for ServiceInitContext {
    fn prepare_process_import<A: dreamvm_nif::imports::ProcessImportArguments>(
        &mut self,
        registration: &dreamvm_nif::imports::BeamImportRegistration,
        arguments: A,
    ) -> Result<dreamvm_nif::EncodeRecipeTransfer, dreamvm_nif::ImportError> {
        crate::process_tier::prepare_original_process_arguments(
            &self.router.host_op_tx,
            Some(&self.mailbox),
            self.router.pid(),
            arguments,
        )
        .map_err(|failure| crate::process_tier::process_import_failure(failure, registration))
    }
}

impl dreamvm_nif::imports::AsyncProcessImportHost for ServiceInitContext {
    async fn invoke_process_import(
        &mut self,
        registration: &'static dreamvm_nif::imports::BeamImportRegistration,
        arguments: dreamvm_nif::EncodeRecipeTransfer,
    ) -> Result<OwnedTerm, dreamvm_nif::ImportError> {
        self.mailbox
            .apply(
                &self.router.host_op_tx,
                self.router.pid(),
                crate::process_tier::process_import_target(registration),
                crate::process_tier::process_import_arguments(registration, arguments),
                true,
            )
            .await
            .map_err(|failure| crate::process_tier::process_import_failure(failure, registration))
    }
}

impl dreamvm_nif::imports::PrepareProcessImportHost for ServiceContext<'_> {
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
mod selected_decode_tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    struct NonSendScratchDecoded(u8);

    impl Decode for NonSendScratchDecoded {
        type State = Rc<Cell<u8>>;

        fn begin_decode() -> Self::State {
            Rc::new(Cell::new(0))
        }

        fn resume_decode(
            state: &mut Self::State,
            _cursor: &mut dreamvm_nif::DecodeCursor,
            work_budget: usize,
        ) -> dreamvm_nif::DecodeProgress<Self> {
            assert!(work_budget > 0, "the host always supplies positive work");
            match state.get() {
                0 => {
                    state.set(1);
                    dreamvm_nif::DecodeProgress::Pending { work_charged: 1 }
                }
                1 => {
                    state.set(2);
                    dreamvm_nif::DecodeProgress::Pending { work_charged: 1 }
                }
                _ => dreamvm_nif::DecodeProgress::Ready {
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
            Err((source, OwnedDecodeRejection::Typed(_))) => source,
            Err((_source, rejection)) => {
                panic!("NoMessage should fail as a typed mismatch: {rejection:?}")
            }
        };

        assert_eq!(
            source.as_portable_atom().map(Atom::as_str),
            Some("foreign_message")
        );
    }

    #[test]
    fn decode_rejection_default_uses_bounded_process_reasons() {
        assert_eq!(
            decode_rejection_exit_reason(&OwnedDecodeRejection::Storage)
                .as_portable_atom()
                .map(Atom::as_str),
            Some("system_limit")
        );
        assert_eq!(
            decode_rejection_exit_reason(&OwnedDecodeRejection::Projection)
                .as_portable_atom()
                .map(Atom::as_str),
            Some("badarg")
        );
    }

    #[test]
    fn open_envelope_policy_returns_only_bounded_exit_atoms() {
        // Both raw and typed service drivers use this shared owner policy.
        assert_eq!(
            open_envelope_decode_rejection_exit_atom(&OwnedDecodeRejection::Storage),
            Some("system_limit")
        );
        assert_eq!(
            open_envelope_decode_rejection_exit_atom(&OwnedDecodeRejection::MagicReference),
            Some("badarg")
        );
        assert_eq!(
            open_envelope_decode_rejection_exit_atom(&OwnedDecodeRejection::Projection),
            None,
            "other causes remain invariant failures in both service drivers"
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

    struct TestOwner {
        _table: dreamvm_process::ProcessTable,
        _registry: Arc<dreamvm_resources::ResourceOwnerRegistry>,
    }

    fn router_on(node: &str) -> (TypedReplyRouter, mpsc::Receiver<HostOp>, TestOwner) {
        let (tx, rx) = mpsc::channel();
        let (lifetime, _lifetime_rx) = tokio::sync::watch::channel(());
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
        let table = dreamvm_process::ProcessTable::new_in_domain(
            Arc::new(AtomTable::default()),
            identity_domain.clone(),
        );
        let directory = table.pid_directory_handle();
        let (pid, _generation) = directory
            .publish_observation_fixture()
            .expect("publish typed callback test process");
        let registry = Arc::new(dreamvm_resources::ResourceOwnerRegistry::new(
            identity_domain.clone(),
        ));
        let resource_owner = registry
            .capture_live_process(pid.clone())
            .expect("published callback test process is live");
        let host_op_tx =
            HostOpSender::without_wake_in_domain(tx, identity_domain).with_pid_directory(directory);
        (
            TypedReplyRouter {
                runtime: Handle::current(),
                host_op_tx: RuntimeHostEffects::trusted(host_op_tx),
                terminal_effects: None,
                pid_gen: Arc::new(PidGenerator::new()),
                service_pid: Some(pid),
                resource_owner: Some(resource_owner),
                native_mailbox: None,
                lifetime,
            },
            rx,
            TestOwner {
                _table: table,
                _registry: registry,
            },
        )
    }

    #[tokio::test(flavor = "current_thread")]
    async fn monitor_and_demonitor_queue_without_acknowledgement() {
        let (router, rx, _owner) = router_on("typed-monitor@host");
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
        let (router, rx, _owner) = router_on("nonode@nohost");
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
        let (router, rx, _owner) = router_on("nonode@nohost");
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
