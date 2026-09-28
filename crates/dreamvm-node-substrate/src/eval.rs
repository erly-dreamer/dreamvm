//! Off-VM eval, calls, and sends.
//!
//! [`EvalHandle`] lets a Tokio task or OS thread interact with BEAM processes
//! without borrowing the scheduler. Eval runs `M:F(Args)` on a fresh,
//! BEAM-visible process. Eval and direct `gen_call` replies use a local channel
//! alias, giving both operations the same timeout and late-reply behavior.
//!
//! Each request deposits its [`CompletionSender`] in [`EvalPending`] before
//! queueing the corresponding [`HostOp`]. The alias identifies both the reply
//! sender and cancellation request. Local calls bind that alias to the resolved
//! server before request delivery, so reply and server exit race through one
//! terminal route. Normal eval returns and raises have different tagged
//! outcomes, so returning an `{'EXIT', Reason}` tuple is not confused with
//! raising.
//!
//! Requests enter through a bounded channel. Async methods wait for capacity;
//! `try_*` methods return [`EvalDispatchError::Full`]. Cancellation uses the
//! trusted host-effect lane instead, allowing a drop guard to clean up without
//! waiting for bounded capacity. Every enqueue notifies the scheduler so a
//! parked VM observes the request promptly.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_messaging::ReplyScope;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_nif::SelectedEncodeSource;
use dreamvm_process::CompletionSender;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::TermTransferError;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{OffHeapTerm, Term as DreamTerm, transfer_off_heap_term_to_vm};
use dreamvm_term::{
    Pid, Ref, VmIdentityDomain, VmIdentityError, next_ref_counter, ref_counter_words,
};
use erly_symbols::{Atom, NodeName};

#[cfg(not(feature = "term-heap-kernel-migration"))]
type BoundedHostOpSender = tokio::sync::mpsc::Sender<HostOp>;
#[cfg(feature = "term-heap-kernel-migration")]
type BoundedHostOpSender = crate::SelectedBoundedHostOpSender;

#[cfg(not(feature = "term-heap-kernel-migration"))]
type BoundedHostOpPermit<'sender> = tokio::sync::mpsc::Permit<'sender, HostOp>;
#[cfg(feature = "term-heap-kernel-migration")]
type BoundedHostOpPermit<'sender> = crate::host_op::SelectedBoundedHostOpPermit<'sender>;

#[cfg(not(feature = "term-heap-kernel-migration"))]
type BoundedHostOpTryError = tokio::sync::mpsc::error::TrySendError<HostOp>;
#[cfg(feature = "term-heap-kernel-migration")]
type BoundedHostOpTryError = crate::SelectedBoundedHostOpTryError;

#[cfg(not(feature = "term-heap-kernel-migration"))]
type TrustedHostOpSender = std::sync::mpsc::Sender<HostOp>;
#[cfg(feature = "term-heap-kernel-migration")]
type TrustedHostOpSender = crate::HostOpSender;

#[cfg(feature = "term-heap-kernel-migration")]
use crate::SelectedHostSendSource;
use crate::{HostOp, OffVmCallSource, SendDest};

/// The shared `alias -> reply-sender` handoff registry backing
/// [`HostOp::Eval`].
///
/// The [`EvalHandle`] inserts a [`CompletionSender`] here before pushing the op;
/// the scheduler drain pops it back out (a boxed `FnOnce` sender cannot ride the
/// `Clone + Eq` [`HostOp`] wire, so the caller-minted alias ref is the
/// indirection) and registers it as a channel alias in the process table.
/// Shared `Arc` so the handle (any tokio thread / OS thread) and the scheduler
/// thread both reach it. Empty for every scheduler with no eval consumer.
pub type EvalPending = Arc<Mutex<HashMap<Ref, CompletionSender>>>;

/// Exact argument source carried by one off-VM eval request.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub type EvalArgs = Vec<OffHeapTerm>;

/// Send-safe typed argument sources carried by one selected off-VM eval.
#[cfg(feature = "term-heap-kernel-migration")]
pub type EvalArgs = Vec<SelectedEncodeSource>;

/// The live, VM-local node name observed by off-VM handles.
///
/// Embedded runtimes construct their host handles before an optional
/// distribution service assigns the VM's final name. Clones of this value let
/// those already-constructed handles observe that assignment without changing
/// the process table's internal pid identity.
#[doc(hidden)]
#[derive(Clone)]
pub struct LiveNodeIdentity(VmIdentityDomain);

impl LiveNodeIdentity {
    /// Observe an existing VM identity through the live-node vocabulary.
    #[doc(hidden)]
    #[must_use]
    pub fn from_domain(domain: VmIdentityDomain) -> Self {
        Self(domain)
    }

    /// Whether two live-node views belong to the same VM.
    #[doc(hidden)]
    #[must_use]
    pub fn same_vm(&self, other: &Self) -> bool {
        self.0.same_vm(&other.0)
    }

    /// Return the VM's current public node name.
    #[must_use]
    pub fn name(&self) -> NodeName {
        self.0.wire_identity().node().clone()
    }

    /// Borrow the canonical VM identity behind this live-node view.
    #[doc(hidden)]
    #[must_use]
    pub fn domain(&self) -> &VmIdentityDomain {
        &self.0
    }
}

/// Why an eval could not be dispatched onto the scheduler's ingress lane.
#[derive(Debug)]
pub enum EvalDispatchError {
    /// The scheduler's external-ingress channel is closed (the VM is gone).
    SchedulerGone,
    /// A non-blocking `try_*` operation found the bounded ingress lane full.
    /// Async operations wait for capacity instead of returning this.
    Full,
    /// A term carried an identity that cannot enter this VM.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    Transfer(TermTransferError),
}

impl std::fmt::Display for EvalDispatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SchedulerGone => write!(f, "eval scheduler ingress channel closed"),
            Self::Full => write!(f, "eval external-ingress lane is full"),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            Self::Transfer(error) => write!(f, "term transfer into eval VM failed: {error}"),
        }
    }
}

impl std::error::Error for EvalDispatchError {}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl From<TermTransferError> for EvalDispatchError {
    fn from(error: TermTransferError) -> Self {
        Self::Transfer(error)
    }
}

/// A cloneable, `Send` handle an off-VM caller uses to run `M:F(Args)` on
/// the VM and receive the outcome through a channel alias. Obtain one from
/// `Scheduler::eval_handle` (`dreamvm-sched` re-export).
///
/// The off-VM sibling of the on-slot native callback handle: it queues a
/// [`HostOp::Eval`] on the scheduler's bounded external-ingress lane and routes
/// the reply through the alias registry, so a caller with no device mailbox and
/// no on-slot `Env` receives the outcome.
#[derive(Clone)]
pub struct EvalHandle {
    ingress: BoundedHostOpSender,
    cleanup: TrustedHostOpSender,
    pending: EvalPending,
    live_node: LiveNodeIdentity,
    caller: Pid,
    notify: Arc<tokio::sync::Notify>,
    reply_scope: ReplyScope,
}

impl EvalHandle {
    /// Whether this VM has stopped accepting work through its external
    /// ingress lane.
    #[doc(hidden)]
    pub fn vm_ingress_is_closed(&self) -> bool {
        self.ingress.is_closed()
    }

    /// Borrow the VM identity shared by this handle's runtime.
    #[doc(hidden)]
    #[must_use]
    pub fn vm_identity_domain(&self) -> &VmIdentityDomain {
        self.live_node.domain()
    }

    /// Build a handle which shares a VM's live node identity.
    #[doc(hidden)]
    pub fn with_live_node(
        ingress: BoundedHostOpSender,
        cleanup: TrustedHostOpSender,
        pending: EvalPending,
        live_node: LiveNodeIdentity,
        caller: Pid,
        notify: Arc<tokio::sync::Notify>,
        reply_scope: ReplyScope,
    ) -> Self {
        assert!(
            reply_scope.belongs_to(live_node.domain()),
            "eval live-node and reply capabilities must share one VM identity"
        );
        Self {
            ingress,
            cleanup,
            pending,
            live_node,
            caller,
            notify,
            reply_scope,
        }
    }

    /// The VM identity used to validate process-home reply capabilities.
    #[doc(hidden)]
    pub fn reply_scope(&self) -> &ReplyScope {
        &self.reply_scope
    }

    /// Arm cancellation for one off-VM eval, call, or wait alias.
    ///
    /// The returned guard queues cleanup when dropped unless a terminal reply,
    /// timeout, or dispatch failure consumes it first. Cleanup rides the
    /// scheduler's VM-scoped trusted lane: `Drop` never waits for bounded
    /// external-ingress capacity, and a saturated request lane cannot lose the
    /// alias unregister (or an eval runner kill).
    pub fn cancel_on_drop(&self, alias: Ref) -> EvalCancellationGuard {
        EvalCancellationGuard {
            handle: self.clone(),
            alias: Some(alias),
        }
    }

    /// Poke the scheduler's idle-wake signal after a push, so a parked scheduler
    /// wakes and drains within one loop trip.
    fn wake(&self) {
        self.notify.notify_one();
    }

    /// The synthetic off-VM caller pid (the `From` this handle sends under).
    pub fn caller(&self) -> &Pid {
        &self.caller
    }

    /// The local node's name atom. Equivalent to `self.caller().node_atom()` (the
    /// synthetic off-VM caller pid is node-local by construction), named so a
    /// locality check reads directly rather than going through the synthetic
    /// caller pid.
    pub fn node(&self) -> erly_symbols::Atom {
        self.caller.node_atom()
    }

    /// The VM's live public node name.
    ///
    /// This starts as `nonode@nohost` for an ordinary embedded VM and changes
    /// when an attached distribution service assigns a named identity.
    #[doc(hidden)]
    #[must_use]
    pub fn live_node(&self) -> NodeName {
        self.live_node.name()
    }

    /// Mint a fresh channel-alias ref for one eval: the reply route and cancel
    /// key. The creation-0 `local_ref` shape (`make_ref/0` / monitor / timer
    /// refs share the node-wide counter) keeps the process table's internal
    /// local node. A VM named after construction resolves it through the same
    /// wire alias as existing pids and refs.
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::SchedulerGone`] when final VM teardown
    /// terminalized the retained handle's identity domain.
    pub fn mint_alias(&self) -> Result<Ref, EvalDispatchError> {
        match self
            .vm_identity_domain()
            .mint_ref(ref_counter_words(next_ref_counter()))
        {
            Ok(alias) => Ok(alias),
            Err(VmIdentityError::Terminal) => Err(EvalDispatchError::SchedulerGone),
            Err(error) => {
                unreachable!("the generated channel alias is always a valid ordinary ref: {error}")
            }
        }
    }

    /// Deposit `reply` under `alias`, then queue the eval, waiting for channel
    /// capacity if the bounded external-ingress lane is full. This parks an
    /// untrusted producer instead of growing VM memory without bound. The
    /// deposited sender is reclaimed if the scheduler is gone.
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::SchedulerGone`] if the VM stops accepting
    /// requests before this one is queued.
    ///
    /// # Cancellation
    ///
    /// The wait for ingress capacity happens before anything is deposited, so
    /// dropping the future there leaves no registry entry behind. Once the
    /// request is queued the eval runs to completion and its outcome arrives
    /// through `alias` unless cancelled with [`Self::cancel`] or
    /// [`EvalCancellationGuard`].
    pub async fn request(
        &self,
        alias: Ref,
        reply: CompletionSender,
        module: Atom,
        function: Atom,
        args: EvalArgs,
    ) -> Result<(), EvalDispatchError> {
        let args = self.transfer_args(args)?;
        let permit = self.reserve_ingress().await?;
        if publish_reserved(
            permit,
            self.deposit(alias.clone(), reply, module, function, args),
        )
        .is_err()
        {
            self.reclaim(&alias);
            return Err(EvalDispatchError::SchedulerGone);
        }
        self.wake();
        Ok(())
    }

    /// The non-blocking sibling of [`Self::request`]. It returns
    /// [`EvalDispatchError::Full`] when no ingress capacity is available.
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::Full`] when the ingress lane is full, or
    /// [`EvalDispatchError::SchedulerGone`] when it has closed.
    pub fn try_request(
        &self,
        alias: Ref,
        reply: CompletionSender,
        module: Atom,
        function: Atom,
        args: EvalArgs,
    ) -> Result<(), EvalDispatchError> {
        let args = self.transfer_args(args)?;
        let op = self.deposit(alias.clone(), reply, module, function, args);
        let result = self.ingress.try_send(op);
        self.wake();
        result.map_err(|e| {
            self.reclaim(&alias);
            bounded_dispatch_error(e)
        })
    }

    /// Cancel work keyed by `alias` after its caller times out or abandons it.
    ///
    /// Reclaims any not-yet-drained completion sender, then queues
    /// [`HostOp::CancelChannelAlias`]. Cleanup uses the VM-scoped trusted lane,
    /// so it never waits for or loses to saturated external-ingress capacity.
    /// A closed lane means the VM is already gone and has no surviving alias or
    /// eval runner to reclaim.
    ///
    /// # Cancellation
    ///
    /// This method performs no async work; await the future (or call
    /// [`Self::try_cancel`]) to ensure the cleanup op is queued. Dropping the
    /// future before it completes leaves the alias in place.
    pub async fn cancel(&self, alias: Ref) {
        self.queue_cancel(alias);
    }

    /// The non-blocking sibling of [`Self::cancel`].
    pub fn try_cancel(&self, alias: Ref) {
        self.queue_cancel(alias);
    }

    fn queue_cancel(&self, alias: Ref) {
        self.reclaim(&alias);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _ = self.cleanup.send(HostOp::CancelChannelAlias { alias });
        #[cfg(feature = "term-heap-kernel-migration")]
        let _ = self.cleanup.send(HostOp::CancelChannelAlias { alias });
        self.wake();
    }

    /// Register a monitor-only completion for `target`.
    ///
    /// The sender is deposited before the op becomes visible, matching calls
    /// and eval. Dropping the caller's cancellation guard removes both the
    /// alias and the local or remote monitor.
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::SchedulerGone`] if the VM stops accepting
    /// requests before this one is queued.
    ///
    /// # Cancellation
    ///
    /// Same drop behavior as [`Self::request`]: the capacity wait precedes the
    /// deposit, so dropping the future there leaves no registry entry and no
    /// monitor behind.
    pub async fn request_wait(
        &self,
        alias: Ref,
        reply: CompletionSender,
        target: Pid,
    ) -> Result<(), EvalDispatchError> {
        let permit = self.reserve_ingress().await?;
        if publish_reserved(permit, self.deposit_wait(alias.clone(), reply, target)).is_err() {
            self.reclaim(&alias);
            return Err(EvalDispatchError::SchedulerGone);
        }
        self.wake();
        Ok(())
    }

    /// Blocking sibling of [`Self::request_wait`].
    ///
    /// The caller must apply its runtime-context guard before entering this
    /// method. It waits for bounded ingress capacity rather than turning
    /// temporary backpressure into an operation failure.
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::SchedulerGone`] when the scheduler's
    /// ingress channel is closed, either already or while `blocking_send`
    /// waits for capacity. Unlike [`Self::request_wait`], this method uses
    /// `blocking_send` rather than a reserve-then-send split, so it never
    /// returns `Full` (it blocks for capacity instead) or `Transfer` (no
    /// term crosses the VM boundary here, only the pid, ref, and reply
    /// sender).
    pub fn request_wait_blocking(
        &self,
        alias: Ref,
        reply: CompletionSender,
        target: Pid,
    ) -> Result<(), EvalDispatchError> {
        let op = self.deposit_wait(alias.clone(), reply, target);
        let result = self.ingress.blocking_send(op);
        self.wake();
        result.map_err(|_| {
            self.reclaim(&alias);
            EvalDispatchError::SchedulerGone
        })
    }

    /// Deposit `reply` under `alias`, then queue an off-VM `gen_call`: register
    /// the reply channel alias and send the pre-built `'$gen_call'` `envelope`
    /// to `dest`, waiting for bounded ingress capacity. The reply routes back
    /// through the channel alias (the `reply_gen_call` local-alias route). The
    /// scheduler binds local calls to their resolved server before delivery;
    /// reply or server exit consumes the alias. The caller owns the timeout via
    /// [`Self::cancel`]. Reclaims on a gone scheduler.
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::SchedulerGone`] if the VM stops accepting
    /// requests before this one is queued.
    ///
    /// # Cancellation
    ///
    /// Same drop behavior as [`Self::request`]: the capacity wait precedes the
    /// deposit, so dropping the future there leaves no registry entry behind.
    /// Once the call is queued, reply, server exit, or cancellation consumes
    /// its single alias route.
    pub async fn request_call(
        &self,
        alias: Ref,
        reply: CompletionSender,
        dest: SendDest,
        envelope: OffVmCallSource,
    ) -> Result<(), EvalDispatchError> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let envelope = transfer_off_heap_term_to_vm(envelope, self.vm_identity_domain())?;
        let permit = self.reserve_ingress().await?;
        if publish_reserved(
            permit,
            self.deposit_call(alias.clone(), reply, dest, envelope),
        )
        .is_err()
        {
            self.reclaim(&alias);
            return Err(EvalDispatchError::SchedulerGone);
        }
        self.wake();
        Ok(())
    }

    /// The non-blocking sibling of [`Self::request_call`].
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::Full`] when the ingress lane is full, or
    /// [`EvalDispatchError::SchedulerGone`] when it has closed.
    pub fn try_request_call(
        &self,
        alias: Ref,
        reply: CompletionSender,
        dest: SendDest,
        envelope: OffVmCallSource,
    ) -> Result<(), EvalDispatchError> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let envelope = transfer_off_heap_term_to_vm(envelope, self.vm_identity_domain())?;
        let op = self.deposit_call(alias.clone(), reply, dest, envelope);
        let result = self.ingress.try_send(op);
        self.wake();
        result.map_err(|e| {
            self.reclaim(&alias);
            bounded_dispatch_error(e)
        })
    }

    /// Send `msg` to `dest` from the synthetic off-VM caller (no reply), waiting
    /// for bounded ingress capacity.
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::SchedulerGone`] if the VM stops accepting
    /// sends before this one is queued.
    ///
    /// # Cancellation
    ///
    /// Dropping the future while waiting for ingress capacity cancels the send
    /// with no VM-side effect. The message is delivered only once the future
    /// completes successfully.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send(&self, dest: SendDest, msg: OffHeapTerm) -> Result<(), EvalDispatchError> {
        let msg = transfer_off_heap_term_to_vm(msg, self.vm_identity_domain())?;
        let result = self
            .ingress
            .send(HostOp::OffVmSend {
                from: self.caller.clone(),
                dest,
                msg,
            })
            .await;
        self.wake();
        result.map_err(|_| EvalDispatchError::SchedulerGone)
    }

    /// Selected counterpart to [`Self::send`] retaining one semantic source
    /// until bounded ingress accepts the exact HostOp FIFO head.
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::SchedulerGone`] if shutdown seals or
    /// disconnects bounded scheduler ingress before publication.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub async fn send(
        &self,
        dest: SendDest,
        source: SelectedHostSendSource,
    ) -> Result<(), EvalDispatchError> {
        let result = self
            .ingress
            .send(HostOp::OffVmSendSource {
                from: self.caller.clone(),
                dest,
                source,
            })
            .await;
        self.wake();
        result.map_err(|_| EvalDispatchError::SchedulerGone)
    }

    /// Blocking counterpart to [`Self::send`]. Waits for bounded ingress
    /// capacity, then returns once the send has been queued. The scheduler
    /// delivers it asynchronously; this method does not wait for the receiver
    /// to consume the message.
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::SchedulerGone`] if the VM is no longer
    /// accepting sends.
    ///
    /// # Panics
    ///
    /// Panics when called from an asynchronous Tokio execution context. Use it
    /// from an ordinary OS thread or DREAM's thread process home.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send_blocking(&self, dest: SendDest, msg: OffHeapTerm) -> Result<(), EvalDispatchError> {
        let msg = transfer_off_heap_term_to_vm(msg, self.vm_identity_domain())?;
        let result = self.ingress.blocking_send(HostOp::OffVmSend {
            from: self.caller.clone(),
            dest,
            msg,
        });
        self.wake();
        result.map_err(|_| EvalDispatchError::SchedulerGone)
    }

    /// Selected blocking counterpart to [`Self::send`].
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::SchedulerGone`] if shutdown seals or
    /// disconnects bounded scheduler ingress before publication.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_blocking(
        &self,
        dest: SendDest,
        source: SelectedHostSendSource,
    ) -> Result<(), EvalDispatchError> {
        let result = self.ingress.blocking_send(HostOp::OffVmSendSource {
            from: self.caller.clone(),
            dest,
            source,
        });
        self.wake();
        result.map_err(|_| EvalDispatchError::SchedulerGone)
    }

    /// The non-blocking sibling of [`Self::send`].
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::Full`] when the ingress lane is full, or
    /// [`EvalDispatchError::SchedulerGone`] when it has closed.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn try_send(&self, dest: SendDest, msg: DreamTerm) -> Result<(), EvalDispatchError> {
        let msg =
            transfer_off_heap_term_to_vm(OffHeapTerm::detach(&msg), self.vm_identity_domain())?;
        let result = self.ingress.try_send(HostOp::OffVmSend {
            from: self.caller.clone(),
            dest,
            msg,
        });
        self.wake();
        result.map_err(bounded_dispatch_error)
    }

    /// Selected non-blocking counterpart to [`Self::send`].
    ///
    /// # Errors
    ///
    /// Returns [`EvalDispatchError::Full`] when bounded ingress has no
    /// capacity, or [`EvalDispatchError::SchedulerGone`] once it closes.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn try_send(
        &self,
        dest: SendDest,
        source: SelectedHostSendSource,
    ) -> Result<(), EvalDispatchError> {
        let result = self.ingress.try_send(HostOp::OffVmSendSource {
            from: self.caller.clone(),
            dest,
            source,
        });
        self.wake();
        result.map_err(bounded_dispatch_error)
    }

    /// Deposit the reply sender under `alias` and build the [`HostOp::Call`].
    fn deposit_call(
        &self,
        alias: Ref,
        reply: CompletionSender,
        dest: SendDest,
        envelope: OffVmCallSource,
    ) -> HostOp {
        self.pending
            .lock()
            .expect("eval registry poisoned")
            .insert(alias.clone(), reply);
        HostOp::Call {
            alias,
            from: self.caller.clone(),
            dest,
            envelope,
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn transfer_args(&self, args: EvalArgs) -> Result<EvalArgs, EvalDispatchError> {
        args.into_iter()
            .map(|arg| {
                transfer_off_heap_term_to_vm(arg, self.vm_identity_domain()).map_err(Into::into)
            })
            .collect()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn transfer_args(&self, args: EvalArgs) -> Result<EvalArgs, EvalDispatchError> {
        Ok(args)
    }

    fn deposit_wait(&self, alias: Ref, reply: CompletionSender, target: Pid) -> HostOp {
        self.pending
            .lock()
            .expect("eval registry poisoned")
            .insert(alias.clone(), reply);
        HostOp::Wait {
            alias,
            watcher: self.caller.clone(),
            target,
        }
    }

    /// Reserve one slot on the bounded external-ingress lane.
    ///
    /// Every awaiting dispatch takes its capacity wait here, *before* it
    /// deposits a completion sender, so a caller whose future is dropped mid-
    /// wait leaves nothing in the eval registry. `Permit::send` is synchronous
    /// and infallible, which is what lets the deposit and the queue happen with
    /// no suspension point between them.
    async fn reserve_ingress(&self) -> Result<BoundedHostOpPermit<'_>, EvalDispatchError> {
        self.ingress
            .reserve()
            .await
            .map_err(|_| EvalDispatchError::SchedulerGone)
    }

    /// Deposit the reply sender under `alias` and build the op. The deposit
    /// happens-before the op is visible to the drain (same `Mutex`), so the
    /// drain always finds the sender.
    fn deposit(
        &self,
        alias: Ref,
        reply: CompletionSender,
        module: Atom,
        function: Atom,
        args: EvalArgs,
    ) -> HostOp {
        self.pending
            .lock()
            .expect("eval registry poisoned")
            .insert(alias.clone(), reply);
        HostOp::Eval {
            alias,
            module,
            function,
            args,
        }
    }

    /// Reclaim a deposited sender (dispatch failed, or the caller cancelled
    /// before the drain saw the op). Dropping the sender drops the caller's
    /// reply route -- the caller observes its channel close.
    fn reclaim(&self, alias: &Ref) {
        self.pending
            .lock()
            .expect("eval registry poisoned")
            .remove(alias);
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn publish_reserved(permit: BoundedHostOpPermit<'_>, op: HostOp) -> Result<(), HostOp> {
    permit.send(op);
    Ok(())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn publish_reserved(
    permit: BoundedHostOpPermit<'_>,
    op: HostOp,
) -> Result<(), crate::SelectedHostOpRejected> {
    permit.send(op)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bounded_dispatch_error(error: BoundedHostOpTryError) -> EvalDispatchError {
    match error {
        tokio::sync::mpsc::error::TrySendError::Full(_) => EvalDispatchError::Full,
        tokio::sync::mpsc::error::TrySendError::Closed(_) => EvalDispatchError::SchedulerGone,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn bounded_dispatch_error(error: BoundedHostOpTryError) -> EvalDispatchError {
    if error.is_full() {
        EvalDispatchError::Full
    } else {
        EvalDispatchError::SchedulerGone
    }
}

/// Cancel-on-drop ownership for one off-VM eval, call, or wait route.
///
/// The guard is synchronous because destructors cannot await bounded ingress
/// capacity. Its VM-scoped [`EvalHandle`] queues one best-effort
/// [`HostOp::CancelChannelAlias`] on the scheduler's trusted lane. It
/// unregisters a call or wait alias and monitor, and additionally kills an eval
/// runner. `Option::take` makes explicit cancellation and normal completion
/// mutually exclusive with the destructor path.
pub struct EvalCancellationGuard {
    handle: EvalHandle,
    alias: Option<Ref>,
}

impl EvalCancellationGuard {
    /// A terminal reply or definitive dispatch failure leaves nothing for the
    /// destructor to cancel.
    pub fn disarm(&mut self) {
        self.alias.take();
    }

    /// Queue cleanup now and disarm the destructor path.
    pub fn cancel(&mut self) {
        if let Some(alias) = self.alias.take() {
            self.handle.queue_cancel(alias);
        }
    }
}

impl Drop for EvalCancellationGuard {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod cancellation_guard_tests {
    use super::*;

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn test_ingress(
        ingress: tokio::sync::mpsc::Sender<HostOp>,
        cleanup: std::sync::mpsc::Sender<HostOp>,
        _live_node: &LiveNodeIdentity,
        _reply_scope: &ReplyScope,
        _notify: &Arc<tokio::sync::Notify>,
    ) -> (BoundedHostOpSender, TrustedHostOpSender) {
        (ingress, cleanup)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn test_ingress(
        ingress: tokio::sync::mpsc::Sender<HostOp>,
        cleanup: std::sync::mpsc::Sender<HostOp>,
        live_node: &LiveNodeIdentity,
        reply_scope: &ReplyScope,
        notify: &Arc<tokio::sync::Notify>,
    ) -> (BoundedHostOpSender, TrustedHostOpSender) {
        let gate = crate::SelectedIngressGate::new();
        (
            crate::SelectedBoundedHostOpSender::new(ingress, gate.clone()),
            crate::HostOpSender::new(
                cleanup,
                Arc::clone(notify),
                reply_scope.clone(),
                live_node.clone(),
            )
            .with_selected_ingress_gate(gate),
        )
    }

    fn handle() -> (EvalHandle, std::sync::mpsc::Receiver<HostOp>) {
        let (ingress, _ingress_rx) = tokio::sync::mpsc::channel(1);
        let (cleanup, cleanup_rx) = std::sync::mpsc::channel();
        let node = Atom::from_utf8(b"guard@localhost").expect("valid node atom");
        let caller = erly_symbols::Pid::new(node.clone(), 1, 0, 0);
        let domain = VmIdentityDomain::new();
        let incarnation = domain.begin_distribution_incarnation().unwrap();
        let mut reservation = dreamvm_term::NodeIdentityReservation::select(
            NodeName::parse(node.as_str()).expect("valid node name"),
            caller.creation(),
        );
        domain
            .activate_distribution(&incarnation, &mut reservation)
            .unwrap();
        drop(incarnation);
        let caller = domain
            .classify_pid(caller, None)
            .expect("the activated test domain classifies its caller");
        let reply_scope = ReplyScope::from_domain(domain.clone());
        let live_node = LiveNodeIdentity::from_domain(domain);
        let notify = Arc::new(tokio::sync::Notify::new());
        let (ingress, cleanup) = test_ingress(ingress, cleanup, &live_node, &reply_scope, &notify);
        (
            EvalHandle::with_live_node(
                ingress,
                cleanup,
                EvalPending::default(),
                live_node,
                caller,
                notify,
                reply_scope,
            ),
            cleanup_rx,
        )
    }

    /// Build a handle whose bounded ingress lane stays open, returning the
    /// receiver so the test controls when capacity frees up.
    fn handle_with_ingress(capacity: usize) -> (EvalHandle, tokio::sync::mpsc::Receiver<HostOp>) {
        let (ingress, ingress_rx) = tokio::sync::mpsc::channel(capacity);
        let (cleanup, _cleanup_rx) = std::sync::mpsc::channel();
        let node = Atom::from_utf8(b"reserve@localhost").expect("valid node atom");
        let caller = erly_symbols::Pid::new(node.clone(), 1, 0, 0);
        let domain = VmIdentityDomain::new();
        let caller = domain
            .classify_pid(caller, None)
            .expect("an unnamed test domain classifies its caller");
        let reply_scope = ReplyScope::from_domain(domain.clone());
        let live_node = LiveNodeIdentity::from_domain(domain);
        let notify = Arc::new(tokio::sync::Notify::new());
        let (ingress, cleanup) = test_ingress(ingress, cleanup, &live_node, &reply_scope, &notify);
        (
            EvalHandle::with_live_node(
                ingress,
                cleanup,
                EvalPending::default(),
                live_node,
                caller,
                notify,
                reply_scope,
            ),
            ingress_rx,
        )
    }

    /// An awaiting dispatch takes its capacity wait before depositing, so a
    /// caller that gives up mid-wait (a timeout, a cancelled Tokio task) leaves
    /// nothing behind in the eval registry.
    #[tokio::test]
    async fn dropping_a_dispatch_awaiting_ingress_capacity_deposits_nothing() {
        let (handle, mut ingress_rx) = handle_with_ingress(1);
        let alias = handle.mint_alias().expect("mint live alias");

        // Fill the single ingress slot so the next dispatch must wait.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        handle
            .send(
                SendDest::LocalPid(handle.caller().clone()),
                dreamvm_term::OffHeapTerm::detach(&dreamvm_term::Term::int(1)),
            )
            .await
            .expect("the first send takes the only ingress slot");
        #[cfg(feature = "term-heap-kernel-migration")]
        handle
            .send(
                SendDest::LocalPid(handle.caller().clone()),
                SelectedHostSendSource::from_typed(1_i64),
            )
            .await
            .expect("the first send takes the only ingress slot");

        {
            let mut dispatch = std::pin::pin!(handle.request(
                alias.clone(),
                CompletionSender::new(|_| {}),
                Atom::known("m"),
                Atom::known("f"),
                Vec::new(),
            ));
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), &mut dispatch)
                    .await
                    .is_err(),
                "a saturated ingress lane must keep the dispatch waiting"
            );
        } // the abandoned dispatch future is dropped here

        assert!(
            handle
                .pending
                .lock()
                .expect("eval registry poisoned")
                .is_empty(),
            "a cancelled capacity wait must not leave a completion sender behind"
        );

        // The slot frees up and a retried dispatch deposits normally.
        ingress_rx.recv().await.expect("the queued send drains");
        handle
            .request(
                alias.clone(),
                CompletionSender::new(|_| {}),
                Atom::known("m"),
                Atom::known("f"),
                Vec::new(),
            )
            .await
            .expect("a retried dispatch queues once capacity frees");
        assert!(
            handle
                .pending
                .lock()
                .expect("eval registry poisoned")
                .contains_key(&alias),
            "a queued dispatch deposits its completion sender"
        );
    }

    #[test]
    fn explicit_cancel_disarms_drop_and_queues_once() {
        let (handle, cleanup_rx) = handle();
        let alias = handle.mint_alias().expect("mint live alias");
        let mut guard = handle.cancel_on_drop(alias.clone());

        guard.cancel();
        drop(guard);

        assert_eq!(
            cleanup_rx.try_recv(),
            Ok(HostOp::CancelChannelAlias { alias }),
            "explicit cancellation queues the cleanup op"
        );
        assert!(
            cleanup_rx.try_recv().is_err(),
            "dropping a cancelled guard must not queue a second op"
        );
    }

    #[test]
    fn normal_completion_disarms_drop_without_cleanup() {
        let (handle, cleanup_rx) = handle();
        let mut guard = handle.cancel_on_drop(handle.mint_alias().expect("mint live alias"));

        guard.disarm();
        drop(guard);

        assert!(
            cleanup_rx.try_recv().is_err(),
            "a terminal reply must leave no destructor cleanup"
        );
    }

    #[test]
    fn terminal_vm_rejects_alias_minting_without_panicking() {
        let (handle, _cleanup_rx) = handle();
        let owner = dreamvm_term::VmIdentityRuntimeOwner::new(handle.vm_identity_domain().clone());
        drop(owner);

        assert!(matches!(
            handle.mint_alias(),
            Err(EvalDispatchError::SchedulerGone)
        ));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[tokio::test]
    async fn selected_send_preserves_bounded_ingress_outcomes() {
        let (handle, mut ingress_rx) = handle_with_ingress(1);
        let first = Atom::known("first");
        let second = Atom::known("second");

        handle
            .send(
                SendDest::LocalName(first.clone()),
                SelectedHostSendSource::from_typed(1_i64),
            )
            .await
            .expect("the first selected send takes the bounded slot");
        assert!(matches!(
            handle.try_send(
                SendDest::LocalName(second.clone()),
                SelectedHostSendSource::from_typed(2_i64),
            ),
            Err(EvalDispatchError::Full)
        ));

        let Some(HostOp::OffVmSendSource { dest, .. }) = ingress_rx.recv().await else {
            panic!("the selected send reaches ingress as one semantic source")
        };
        assert_eq!(dest, SendDest::LocalName(first));

        handle
            .try_send(
                SendDest::LocalName(second.clone()),
                SelectedHostSendSource::from_typed(3_i64),
            )
            .expect("the non-blocking send succeeds after capacity opens");
        let Some(HostOp::OffVmSendSource { dest, .. }) = ingress_rx.recv().await else {
            panic!("the retried selected send reaches ingress once")
        };
        assert_eq!(dest, SendDest::LocalName(second));

        drop(ingress_rx);
        assert!(matches!(
            handle
                .send(
                    SendDest::LocalName(Atom::known("closed")),
                    SelectedHostSendSource::from_typed(4_i64),
                )
                .await,
            Err(EvalDispatchError::SchedulerGone)
        ));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_blocking_send_waits_for_the_same_fifo_slot() {
        let (handle, mut ingress_rx) = handle_with_ingress(1);
        let first = Atom::known("first");
        let second = Atom::known("second");
        handle
            .try_send(
                SendDest::LocalName(first.clone()),
                SelectedHostSendSource::from_typed(1_i64),
            )
            .expect("the first selected send fills the bounded slot");

        let blocking = handle.clone();
        let worker = std::thread::spawn(move || {
            blocking.send_blocking(
                SendDest::LocalName(second),
                SelectedHostSendSource::from_typed(2_i64),
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert!(
            !worker.is_finished(),
            "a full ingress lane retains the sender"
        );

        let first_op = ingress_rx
            .blocking_recv()
            .expect("the first FIFO entry remains at the head");
        let HostOp::OffVmSendSource { dest, .. } = first_op else {
            panic!("the first selected send keeps its semantic carrier")
        };
        assert_eq!(dest, SendDest::LocalName(first));
        worker
            .join()
            .expect("the blocking sender does not panic")
            .expect("the blocking sender queues after capacity opens");
        assert!(matches!(
            ingress_rx.blocking_recv(),
            Some(HostOp::OffVmSendSource { .. })
        ));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[tokio::test]
    async fn cancelling_selected_send_before_ingress_has_no_vm_effect() {
        let (handle, mut ingress_rx) = handle_with_ingress(1);
        handle
            .send(
                SendDest::LocalName(Atom::known("head")),
                SelectedHostSendSource::from_typed(1_i64),
            )
            .await
            .expect("the head fills the bounded lane");

        let mut waiting = Box::pin(handle.send(
            SendDest::LocalName(Atom::known("cancelled")),
            SelectedHostSendSource::from_typed(2_i64),
        ));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), &mut waiting)
                .await
                .is_err()
        );
        drop(waiting);

        assert!(matches!(
            ingress_rx.recv().await,
            Some(HostOp::OffVmSendSource { .. })
        ));
        assert!(matches!(
            ingress_rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }
}
