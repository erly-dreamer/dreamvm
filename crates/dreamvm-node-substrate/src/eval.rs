//! The off-VM `eval` handle: run `M:F(Args)` on a fresh, crash-isolated,
//! BEAM-visible transient process and route the outcome back to an off-VM
//! caller (v0.8 C3, the R4 eval helper).
//!
//! # The primitive
//!
//! [`Node::eval`](../../dreamvm_host_runtime/struct.Node.html) and its blocking
//! twin need to evaluate an arbitrary Erlang/Elixir MFA from OUTSIDE the VM (a
//! tokio task or an OS thread) and get the value back. Unlike
//! [`NativeCallbackHandle`](crate::NativeCallbackHandle) -- which a native
//! ON-slot BIF site holds and whose reply rides a one-shot channel -- the eval
//! reply routes through a *channel alias* ([`AliasTarget::Channel`], the A3/R1
//! seam): the same reply substrate [`Node::call`] uses, so an off-VM caller has
//! ONE reply route for both `call` (a gen_server answers) and `eval` (the drain
//! synthesises the answer from the runner's outcome).
//!
//! # How it closes the `HostOp::ApplyMfa` gaps
//!
//! The eval design names three gaps in the shipped [`HostOp::ApplyMfa`] device
//! trampoline; [`HostOp::Eval`] closes all three:
//!
//! - **token-route -> alias.** The reply routes to a channel alias, not a
//!   device-mailbox token, so it is BEAM-honest reply hygiene (a late reply to a
//!   spent alias drops silently, inherited from the alias registry).
//! - **catch -> monitor.** The runner is a real transient process; the
//!   scheduler's own exit arm is the monitor -- it fires on ANY exit. Returns
//!   and raises use distinct tagged outcomes on the same reply route.
//! - **one-outstanding -> fresh alias.** Each eval mints a fresh alias ref +
//!   fresh [`CompletionSender`], so unlimited evals are outstanding at once.
//!
//! # The token indirection (why the sender is handed off out-of-band)
//!
//! The [`CompletionSender`] cannot ride the `Clone + Eq` [`HostOp`] wire (it is
//! a boxed `FnOnce`, neither `Clone` nor `Eq`), exactly as
//! [`NativeCallbackHandle`]'s one-shot sender cannot. So the handle deposits it
//! in the scheduler's [`EvalPending`] registry keyed by the caller-minted
//! `alias` BEFORE pushing the op; the drain pops it back out, registers the
//! channel alias, and spawns the runner. The `alias` is both the reply key and
//! the cancel key.
//!
//! # Backpressure
//!
//! An off-VM producer is untrusted, so the op rides the scheduler's BOUNDED
//! external-ingress lane (A4). [`EvalHandle::request`] awaits channel capacity
//! (the async caller parks on a full buffer -- never drops, never blocks a
//! scheduler thread); [`EvalHandle::try_request`] is the non-blocking sibling
//! for synchronous call sites (tests, the blocking twins).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_process::CompletionSender;
use dreamvm_term::{Term as DreamTerm, next_ref_counter, ref_counter_words};
use erly_symbols::{Atom, Pid, Ref};

use crate::{HostOp, SendDest};

/// The shared `alias -> reply-sender` handoff registry backing
/// [`HostOp::Eval`].
///
/// The [`EvalHandle`] inserts a [`CompletionSender`] here BEFORE pushing the op;
/// the scheduler drain pops it back out (a boxed `FnOnce` sender cannot ride the
/// `Clone + Eq` [`HostOp`] wire, so the caller-minted alias ref is the
/// indirection) and registers it as a channel alias in the process table.
/// Shared `Arc` so the handle (any tokio thread / OS thread) and the scheduler
/// thread both reach it. Empty for every scheduler with no eval consumer.
pub type EvalPending = Arc<Mutex<HashMap<Ref, CompletionSender>>>;

/// Why an eval could not be dispatched onto the scheduler's ingress lane.
#[derive(Debug)]
pub enum EvalDispatchError {
    /// The scheduler's external-ingress channel is closed (the VM is gone).
    SchedulerGone,
    /// The non-blocking [`EvalHandle::try_request`] found the bounded ingress
    /// lane full. The async [`EvalHandle::request`] awaits capacity instead of
    /// returning this.
    Full,
}

impl std::fmt::Display for EvalDispatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SchedulerGone => write!(f, "eval scheduler ingress channel closed"),
            Self::Full => write!(f, "eval external-ingress lane is full"),
        }
    }
}

impl std::error::Error for EvalDispatchError {}

/// A cloneable, `Send` handle an off-VM caller uses to run `M:F(Args)` on
/// the VM and receive the outcome through a channel alias. Obtain one from
/// `Scheduler::eval_handle` (`dreamvm-sched` re-export).
///
/// The off-VM sibling of [`NativeCallbackHandle`]: it queues a [`HostOp::Eval`]
/// on the scheduler's BOUNDED external-ingress lane and routes the reply through
/// the alias registry, so a caller with no device mailbox and no on-slot Env
/// receives the outcome.
#[derive(Clone)]
pub struct EvalHandle {
    ingress: tokio::sync::mpsc::Sender<HostOp>,
    pending: EvalPending,
    node: Atom,
    caller: Pid,
    notify: Arc<tokio::sync::Notify>,
}

impl EvalHandle {
    /// Whether two handles feed the same VM-owned eval registry.
    ///
    /// Used by the host facade to scope process handles without exposing the
    /// registry itself. Every `Scheduler::eval_handle` for one VM clones the
    /// same registry `Arc`; independent VMs never do.
    #[doc(hidden)]
    pub fn shares_vm_ingress_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pending, &other.pending)
    }

    /// Build a handle from the scheduler's eval wiring. Called by
    /// `Scheduler::eval_handle`; not constructed directly by consumers.
    ///
    /// `caller` is the synthetic off-VM origin pid (one per handle, minted from
    /// the scheduler's pid generator): the `from` of a [`Self::send`] and the
    /// inner `From` pid of a [`Self::request_call`] envelope. The alias carries
    /// the reply route, so this pid is only the send origin, never a reply
    /// target -- an honest "this came from outside the VM" identity.
    ///
    /// `notify` is the scheduler's idle-wake signal: the handle pokes it after
    /// every push so an idle-parked scheduler drains the op within one loop trip
    /// instead of waiting out the park backstop.
    pub fn new(
        ingress: tokio::sync::mpsc::Sender<HostOp>,
        pending: EvalPending,
        node: Atom,
        caller: Pid,
        notify: Arc<tokio::sync::Notify>,
    ) -> Self {
        Self {
            ingress,
            pending,
            node,
            caller,
            notify,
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

    /// The local node's name atom. Equivalent to `self.caller().node()` (the
    /// synthetic off-VM caller pid is node-local by construction), named so a
    /// locality check reads as what it means rather than the indirect
    /// caller-pid spelling (the known-issues papercut from the D1 lane).
    pub fn node(&self) -> &erly_symbols::Atom {
        self.caller.node()
    }

    /// Mint a fresh channel-alias ref for one eval: the reply route AND the
    /// cancel key. The creation-0 `local_ref` shape (`make_ref/0` / monitor /
    /// timer refs share the node-wide counter), stamped with the live node so it
    /// resolves as a local alias on this node -- identical to
    /// [`DreamSubstrateTx::local_ref`](crate::DreamSubstrateTx) so the drain and
    /// the alias registry treat it exactly like any locally-minted ref.
    pub fn mint_alias(&self) -> Ref {
        let counter = next_ref_counter();
        let (lo, hi) = ref_counter_words(counter);
        Ref::new(self.node.clone(), 0, &[lo, hi, 0])
            .expect("3-word local ref is always constructible")
    }

    /// Deposit `reply` under `alias`, then queue the eval, AWAITING channel
    /// capacity if the bounded external-ingress lane is full (the backpressure
    /// story: an untrusted producer parks instead of growing VM memory). The
    /// deposited sender is reclaimed if the scheduler is gone.
    pub async fn request(
        &self,
        alias: Ref,
        reply: CompletionSender,
        module: Atom,
        function: Atom,
        args: Vec<DreamTerm>,
    ) -> Result<(), EvalDispatchError> {
        let op = self.deposit(alias.clone(), reply, module, function, args);
        let result = self.ingress.send(op).await;
        self.wake();
        result.map_err(|_| {
            self.reclaim(&alias);
            EvalDispatchError::SchedulerGone
        })
    }

    /// The non-blocking sibling of [`Self::request`]: deposit + `try_send`,
    /// returning [`EvalDispatchError::Full`] rather than awaiting. For
    /// synchronous call sites (the blocking twins, sched-level tests).
    pub fn try_request(
        &self,
        alias: Ref,
        reply: CompletionSender,
        module: Atom,
        function: Atom,
        args: Vec<DreamTerm>,
    ) -> Result<(), EvalDispatchError> {
        let op = self.deposit(alias.clone(), reply, module, function, args);
        let result = self.ingress.try_send(op);
        self.wake();
        result.map_err(|e| {
            self.reclaim(&alias);
            match e {
                tokio::sync::mpsc::error::TrySendError::Full(_) => EvalDispatchError::Full,
                tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                    EvalDispatchError::SchedulerGone
                }
            }
        })
    }

    /// Cancel the eval keyed by `alias` (the caller's timeout fired). Reclaims
    /// any not-yet-drained reply sender so it does not leak, then queues the
    /// [`HostOp::CancelEval`] that unregisters the channel alias and kills the
    /// runner. Best-effort on the ingress: a closed/full lane just means the
    /// runner is torn down at the next drain that DOES see the op (or, if the
    /// scheduler is gone, never -- there is nothing left to leak into).
    pub async fn cancel(&self, alias: Ref) {
        self.reclaim(&alias);
        let _ = self.ingress.send(HostOp::CancelEval { alias }).await;
        self.wake();
    }

    /// The non-blocking sibling of [`Self::cancel`].
    pub fn try_cancel(&self, alias: Ref) {
        self.reclaim(&alias);
        let _ = self.ingress.try_send(HostOp::CancelEval { alias });
        self.wake();
    }

    /// Deposit `reply` under `alias`, then queue an off-VM `gen_call`: register
    /// the reply channel alias and send the pre-built `'$gen_call'` `envelope` to
    /// `dest`. AWAITS ingress capacity (backpressure). The reply routes back
    /// through the channel alias (the `reply_gen_call` local-alias route); the
    /// caller owns the timeout via [`Self::cancel`]. Reclaims on a gone
    /// scheduler.
    pub async fn request_call(
        &self,
        alias: Ref,
        reply: CompletionSender,
        dest: SendDest,
        envelope: DreamTerm,
    ) -> Result<(), EvalDispatchError> {
        let op = self.deposit_call(alias.clone(), reply, dest, envelope);
        let result = self.ingress.send(op).await;
        self.wake();
        result.map_err(|_| {
            self.reclaim(&alias);
            EvalDispatchError::SchedulerGone
        })
    }

    /// The non-blocking sibling of [`Self::request_call`].
    pub fn try_request_call(
        &self,
        alias: Ref,
        reply: CompletionSender,
        dest: SendDest,
        envelope: DreamTerm,
    ) -> Result<(), EvalDispatchError> {
        let op = self.deposit_call(alias.clone(), reply, dest, envelope);
        let result = self.ingress.try_send(op);
        self.wake();
        result.map_err(|e| {
            self.reclaim(&alias);
            match e {
                tokio::sync::mpsc::error::TrySendError::Full(_) => EvalDispatchError::Full,
                tokio::sync::mpsc::error::TrySendError::Closed(_) => {
                    EvalDispatchError::SchedulerGone
                }
            }
        })
    }

    /// Send `msg` to `dest` from the synthetic off-VM caller (no reply). AWAITS
    /// ingress capacity (backpressure).
    pub async fn send(&self, dest: SendDest, msg: DreamTerm) -> Result<(), EvalDispatchError> {
        let result = self
            .ingress
            .send(HostOp::Send {
                from: self.caller.clone(),
                dest,
                msg,
            })
            .await;
        self.wake();
        result.map_err(|_| EvalDispatchError::SchedulerGone)
    }

    /// The non-blocking sibling of [`Self::send`].
    pub fn try_send(&self, dest: SendDest, msg: DreamTerm) -> Result<(), EvalDispatchError> {
        let result = self.ingress.try_send(HostOp::Send {
            from: self.caller.clone(),
            dest,
            msg,
        });
        self.wake();
        result.map_err(|e| match e {
            tokio::sync::mpsc::error::TrySendError::Full(_) => EvalDispatchError::Full,
            tokio::sync::mpsc::error::TrySendError::Closed(_) => EvalDispatchError::SchedulerGone,
        })
    }

    /// Deposit the reply sender under `alias` and build the [`HostOp::Call`].
    fn deposit_call(
        &self,
        alias: Ref,
        reply: CompletionSender,
        dest: SendDest,
        envelope: DreamTerm,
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

    /// Deposit the reply sender under `alias` and build the op. The deposit
    /// happens-before the op is visible to the drain (same `Mutex`), so the
    /// drain always finds the sender.
    fn deposit(
        &self,
        alias: Ref,
        reply: CompletionSender,
        module: Atom,
        function: Atom,
        args: Vec<DreamTerm>,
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
