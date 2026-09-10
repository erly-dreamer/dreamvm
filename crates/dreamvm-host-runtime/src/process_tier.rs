//! Native processes backed by Tokio tasks, OS threads, or stackful fibers.
//!
//! Each process has an ordinary pid and mailbox. The scheduler forwards
//! messages to the selected execution home over a channel. The process answers
//! calls through its context, which retains its pid and scheduler-owned effect
//! lane.
//!
//! Spawning uses a separate initialization acknowledgement so the scheduler
//! never waits for code which it must itself drive. The body acknowledges by
//! calling `ready`, receiving its first message, or returning. Errors and
//! panics before that point are reported as initialization failures.
//!
//! # Exit behavior
//!
//! `Ok(())` exits normally, `Err(reason)` uses that reason, and a panic exits
//! with `{rust_panic, Message}`. A process trapping exits receives
//! [`Delivery::Exit`](dreamvm_messaging::Delivery::Exit). Otherwise the VM
//! closes its channel and the body should return promptly. `trap_exit` defaults
//! to `false`.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::mpsc::{Receiver as StdReceiver, RecvTimeoutError, Sender as StdSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_fiber::{Fiber, FiberBuild, FiberFuture};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_fiber::{FiberOutcome, exit_outcome, normal_result_term};

use crate::RuntimeHostEffects;
use crate::node::{ProcessHandle, SpawnError, VmScopeId};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_messaging::SelectedDeliveryProgress;
use dreamvm_messaging::runtime::{ReplyTarget, into_scoped_reply_parts};
use dreamvm_messaging::{
    Delivery, Dest, IntoDest, KernelMask, ProcessEffectError, ProcessMonitor, ReplyTo, Sig,
    classify_scoped,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_nif::OwnedDecodeCapacityRequest;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_nif::encode_owned_to_term;
use dreamvm_nif::{Decode, Encode, OwnedTerm};
#[cfg(test)]
use dreamvm_node_substrate::HostOpSender;
use dreamvm_node_substrate::{
    HostMonitorTarget, HostOp, ProcessEffectAck, ProcessEffectOutcome, SendDest,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::{
    SelectedHostSendPreparation, SelectedHostSendSource, SelectedNativeExitSource,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::ExitReason;
use dreamvm_process::{PendingMessage, PendingMessageTracker, PendingWorkLimits, SpawnOpts};
use dreamvm_resources::ResourceOwner;
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{
    ChildAdmission, ChildConfig, ChildPlan, ChildSeat, ChildSpawnError, ProcessLinkWitness,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTermRoleSelectionRejection;
use dreamvm_term::{
    OffHeapTerm, Pid as DreamPid, Ref as DreamRef, Term, next_ref_counter, ref_counter_words,
};
use erly_symbols::{Atom, NodeName};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::gen_supervisor_host::{ChildFactory, PlannedChild, StartedChild};

/// A body's boxed async closure: `FnOnce(AsyncCtx) -> impl Future`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) type AsyncBody = Box<
    dyn FnOnce(AsyncCtx) -> Pin<Box<dyn Future<Output = Result<(), ExitReason>> + Send>> + Send,
>;

/// A selected async body returns one rootless scheduler-buildable terminal.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) type AsyncBody = Box<
    dyn FnOnce(
            AsyncCtx,
        )
            -> Pin<Box<dyn Future<Output = Result<(), SelectedNativeExitSource>> + Send>>
        + Send,
>;

/// A body's boxed blocking closure: `FnOnce(ThreadCtx) -> Result<(), ExitReason>`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) type ThreadBody = Box<dyn FnOnce(ThreadCtx) -> Result<(), ExitReason> + Send>;

/// A selected thread body returns one rootless scheduler-buildable terminal.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) type ThreadBody =
    Box<dyn FnOnce(ThreadCtx) -> Result<(), SelectedNativeExitSource> + Send>;

/// A fiber body's boxed closure: `FnOnce(&mut Fiber) -> Result<(), ExitReason>`
/// The body's argument is `&mut Fiber`;
/// it waits on its mailbox with the `Fiber` receive verbs (`recv` / `recv_timeout`
/// / `recv_refs` / `sleep`) and returns `Result<(), ExitReason>` -- the
/// closure's return is the process-owned exit reason.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) type FiberBody =
    Box<dyn for<'y> FnOnce(&mut Fiber<'y>) -> Result<(), ExitReason> + Send>;

/// A selected fiber body returns one rootless scheduler-buildable terminal.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) type FiberBody =
    Box<dyn for<'y> FnOnce(&mut Fiber<'y>) -> Result<(), SelectedNativeExitSource> + Send>;

// ---------------------------------------------------------------------------
// ExitReason ergonomics: add constructors to the existing type rather than
// forking it.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
mod sealed_exit_reason {
    /// Seals [`super::ExitReasonExt`]: it is sugar over the concrete
    /// [`ExitReason`](dreamvm_process::ExitReason), never a generic extension
    /// point. Nothing consumes it generically, so a downstream impl could not
    /// be called through it -- sealing says so at the type level instead of
    /// leaving a trap.
    pub trait Sealed {}
    impl Sealed for dreamvm_process::ExitReason {}
}

/// Convenient [`ExitReason`] constructors for native process bodies.
///
/// With this extension trait in scope, a body may return
/// `Err(ExitReason::shutdown("reason"))` or
/// `Err(ExitReason::stop("reason"))` without constructing raw terms.
///
/// Sealed: implemented for `ExitReason` and nothing else.
///
/// **Stability: experimental.** The constructors may change before 1.0.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub trait ExitReasonExt: sealed_exit_reason::Sealed {
    /// `{shutdown, Reason}` -- the supervisor-honoured graceful stop
    /// (`:transient` restart reads it exactly as an Elixir child's).
    fn shutdown(reason: impl Encode) -> Self;
    /// An arbitrary abnormal reason term (the general let-it-crash exit).
    fn stop(reason: impl Encode) -> Self;
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl ExitReasonExt for ExitReason {
    fn shutdown(reason: impl Encode) -> Self {
        let inner = OffHeapTerm::detach(&dreamvm_nif::encode_owned_to_term(reason)).into_term();
        let tup = Term::tuple2(Term::atom(Atom::known("shutdown")), inner);
        ExitReason::Abnormal(OffHeapTerm::detach(&tup).into_term())
    }

    fn stop(reason: impl Encode) -> Self {
        ExitReason::Abnormal(
            OffHeapTerm::detach(&dreamvm_nif::encode_owned_to_term(reason)).into_term(),
        )
    }
}

/// Detach an [`ExitReason`] into the public owned term shared by the init-ACK
/// and process-exit paths. The two sentinels map to their message atoms
/// (`normal` / `killed`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn exit_reason_to_owned(r: ExitReason) -> OwnedTerm {
    let term = match r {
        ExitReason::Normal => Term::atom(Atom::known("normal")),
        ExitReason::Kill => Term::atom(Atom::known("killed")),
        ExitReason::Abnormal(t) => t,
    };
    OwnedTerm::from_raw(&term)
}

// ---------------------------------------------------------------------------
// The init handshake
// ---------------------------------------------------------------------------

/// The initialization acknowledgement a tier body sends its spawner.
pub(crate) enum InitAck {
    /// Init succeeded: the body reached its first `recv` / called `ready` /
    /// completed. The spawner returns the pid.
    Ready,
    /// The body raised (or panicked) BEFORE acking init: a typed init failure,
    /// distinguished from a running child that crashed (`proc_lib`'s
    /// init-failure-vs-crash distinction). `reason` is the exact BEAM reason.
    Failed {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        reason: OwnedTerm,
        cleanup: Option<dreamvm_sched::StartupCloseClaim>,
    },
    /// The Rust body constructor or body panicked before initialization.
    FactoryPanicked {
        message: String,
        cleanup: Option<dreamvm_sched::StartupCloseClaim>,
    },
}

/// A fire-once latch over the init-ACK sender, shared between the ctx (which
/// fires `Ready` on first recv / ready) and the drive finalizer (which fires
/// `Ready` on completion or `Failed` on a pre-ack fault). Sending is a no-op
/// after the first fire.
enum InitAckSender {
    Blocking(StdSender<InitAck>),
    Async(tokio::sync::oneshot::Sender<InitAck>),
}

#[derive(Clone)]
pub(crate) struct AckLatch {
    sender: std::sync::Arc<Mutex<Option<InitAckSender>>>,
    runtime: std::sync::Arc<std::sync::OnceLock<Arc<dreamvm_sched::ResidentRuntime>>>,
}

impl AckLatch {
    pub(crate) fn new(tx: StdSender<InitAck>) -> Self {
        Self {
            sender: std::sync::Arc::new(Mutex::new(Some(InitAckSender::Blocking(tx)))),
            runtime: std::sync::Arc::new(std::sync::OnceLock::new()),
        }
    }

    pub(crate) fn new_async(tx: tokio::sync::oneshot::Sender<InitAck>) -> Self {
        Self {
            sender: std::sync::Arc::new(Mutex::new(Some(InitAckSender::Async(tx)))),
            runtime: std::sync::Arc::new(std::sync::OnceLock::new()),
        }
    }

    pub(crate) fn bind_runtime(&self, runtime: Arc<dreamvm_sched::ResidentRuntime>) {
        assert!(
            self.runtime.set(runtime).is_ok(),
            "one init latch binds one exact resident runtime"
        );
    }

    /// Fire the ACK if it has not fired yet; a no-op otherwise.
    fn fire(&self, ack: InitAck) -> bool {
        if let Some(tx) = self.sender.lock().expect("ack latch poisoned").take() {
            return match tx {
                InitAckSender::Blocking(tx) => tx.send(ack).is_ok(),
                InitAckSender::Async(tx) => tx.send(ack).is_ok(),
            };
        }
        false
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn fail_initialization(&self, reason: OwnedTerm) -> bool {
        let Some(runtime) = self.runtime.get() else {
            return false;
        };
        let Some(tx) = self.sender.lock().expect("ack latch poisoned").take() else {
            return false;
        };
        let cleanup = runtime
            .fail_initialization_claim(ExitReason::from_exit_term(reason.clone().into_raw()));
        let selected = cleanup.is_some();
        match tx {
            InitAckSender::Blocking(tx) => {
                let _ = tx.send(InitAck::Failed { reason, cleanup });
            }
            InitAckSender::Async(tx) => {
                let _ = tx.send(InitAck::Failed { reason, cleanup });
            }
        }
        selected
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn fail_initialization(
        &self,
        source: SelectedNativeExitSource,
    ) -> Result<(), SelectedNativeExitSource> {
        let Some(runtime) = self.runtime.get() else {
            return Err(source);
        };
        let mut sender = self.sender.lock().expect("ack latch poisoned");
        let Some(tx) = sender.take() else {
            return Err(source);
        };
        let cleanup = match runtime.fail_initialization_claim(source) {
            Ok(cleanup) => cleanup,
            Err(source) => {
                *sender = Some(tx);
                return Err(source);
            }
        };
        drop(sender);
        match tx {
            InitAckSender::Blocking(tx) => {
                let _ = tx.send(InitAck::Failed {
                    cleanup: Some(cleanup),
                });
            }
            InitAckSender::Async(tx) => {
                let _ = tx.send(InitAck::Failed {
                    cleanup: Some(cleanup),
                });
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn fail_factory(&self, message: String) -> bool {
        let Some(runtime) = self.runtime.get() else {
            return false;
        };
        let Some(tx) = self.sender.lock().expect("ack latch poisoned").take() else {
            return false;
        };
        let reason = dreamvm_resources::rust_panic_reason(&message);
        let cleanup = runtime.fail_initialization_claim(ExitReason::from_exit_term(reason));
        let selected = cleanup.is_some();
        match tx {
            InitAckSender::Blocking(tx) => {
                let _ = tx.send(InitAck::FactoryPanicked { message, cleanup });
            }
            InitAckSender::Async(tx) => {
                let _ = tx.send(InitAck::FactoryPanicked { message, cleanup });
            }
        }
        selected
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn fail_factory(&self, message: String) -> bool {
        let Some(runtime) = self.runtime.get() else {
            return false;
        };
        let mut sender = self.sender.lock().expect("ack latch poisoned");
        let Some(tx) = sender.take() else {
            return false;
        };
        let cleanup = match runtime
            .fail_initialization_claim(SelectedNativeExitSource::rust_panic(&message))
        {
            Ok(cleanup) => cleanup,
            Err(source) => {
                crate::retire_selected_native_exit_source(source);
                *sender = Some(tx);
                return false;
            }
        };
        drop(sender);
        match tx {
            InitAckSender::Blocking(tx) => {
                let _ = tx.send(InitAck::FactoryPanicked {
                    message,
                    cleanup: Some(cleanup),
                });
            }
            InitAckSender::Async(tx) => {
                let _ = tx.send(InitAck::FactoryPanicked {
                    message,
                    cleanup: Some(cleanup),
                });
            }
        }
        true
    }

    async fn wait_startup_ready(&self) -> bool {
        let Some(runtime) = self.runtime.get() else {
            return false;
        };
        runtime.wait_startup_ready().await
    }

    fn wait_startup_ready_blocking(&self) -> bool {
        let Some(runtime) = self.runtime.get() else {
            return false;
        };
        runtime.wait_startup_ready_blocking()
    }

    fn startup_ready_now(&self) -> Option<bool> {
        self.runtime
            .get()
            .and_then(|runtime| runtime.startup_ready_now())
    }

    fn wait_startup_ready_fiber(&self, fiber: &mut Fiber<'_>) -> bool {
        if self.startup_ready_now() == Some(true) {
            return true;
        }
        // Park once even when Closing won before this observation. Exact owner
        // cleanup then drops the suspended coroutine; its terminal destructor
        // resume returns through this frame without issuing another fiber
        // verb outside an installed scheduler channel.
        if !fiber.park_startup_terminal() {
            return false;
        }
        self.startup_ready_now() == Some(true)
    }
}

// ---------------------------------------------------------------------------
// The task-is-pid bridge
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
type TaskBridgePayload = OffHeapTerm;
#[cfg(feature = "term-heap-kernel-migration")]
type TaskBridgePayload = OwnedTerm;

#[cfg(feature = "term-heap-kernel-migration")]
const TASK_BRIDGE_DELIVERY_WORK_BUDGET: usize = 64;

#[cfg(feature = "term-heap-kernel-migration")]
fn drop_selected_task_bridge_value_contained<T>(value: T) {
    let Some(incident) = std::panic::catch_unwind(AssertUnwindSafe(|| drop(value))).err() else {
        return;
    };
    if let Err(replacement) = std::panic::catch_unwind(AssertUnwindSafe(|| drop(incident))) {
        std::mem::forget(replacement);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn retire_selected_task_bridge_payload(source: OwnedTerm) {
    drop_selected_task_bridge_value_contained(source);
}

#[cfg(feature = "term-heap-kernel-migration")]
fn drive_selected_task_bridge_delivery<T: Decode>(
    source: OwnedTerm,
    kernel_mask: KernelMask,
    reply_scope: &dreamvm_messaging::ReplyScope,
) -> Delivery<T> {
    let mut progress = classify_scoped::<T>(source, kernel_mask, reply_scope)
        .resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET);
    loop {
        progress = match progress {
            SelectedDeliveryProgress::Pending { session, .. } => {
                session.resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET)
            }
            SelectedDeliveryProgress::NeedCapacity {
                session,
                request: OwnedDecodeCapacityRequest::CursorWork(required),
                ..
            } => {
                std::thread::yield_now();
                session
                    .reserve_cursor_capacity(required)
                    .resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET)
            }
            SelectedDeliveryProgress::NeedCapacity { session, .. } => {
                std::thread::yield_now();
                session.resume(TASK_BRIDGE_DELIVERY_WORK_BUDGET)
            }
            SelectedDeliveryProgress::RoleSelectionFailed {
                failure,
                draft,
                scope,
                work_charged,
            } if failure.rejection == OwnedTermRoleSelectionRejection::Storage => {
                std::thread::yield_now();
                SelectedDeliveryProgress::RoleSelectionFailed {
                    failure,
                    draft,
                    scope,
                    work_charged,
                }
                .retry_role_selection()
            }
            SelectedDeliveryProgress::RoleSelectionFailed {
                failure,
                draft,
                scope,
                ..
            } => {
                let rejection = failure.rejection;
                retire_selected_task_bridge_payload(failure.source);
                drop_selected_task_bridge_value_contained((failure.paths, draft, scope));
                panic!("selected task-bridge role selection invariant failed: {rejection:?}");
            }
            SelectedDeliveryProgress::Ready {
                delivery,
                retired_source,
                ..
            } => {
                if let Some(source) = retired_source {
                    retire_selected_task_bridge_payload(source);
                }
                return delivery;
            }
            SelectedDeliveryProgress::Failed { source, .. } => {
                retire_selected_task_bridge_payload(source);
                panic!("selected task-bridge delivery projection invariant failed");
            }
        };
    }
}

/// The `RustProcess` whose pid represents the tier process. It holds one channel sender
/// to the tier's task/thread and forwards each inbound mailbox term verbatim.
/// On exit `Drop` closes the channel, ending the body's receive loop.
///
/// The async tier's tokio sender is `Send + Sync`; the thread tier's
/// `std::sync::mpsc::Sender` is only `Send`, so it rides a `Mutex` to
/// satisfy the `RustProcess: Sync` bound (the send is a low-frequency mailbox
/// forward, not a hot path).
enum TaskBridgeHome {
    Async(UnboundedSender<PendingMessage<TaskBridgePayload>>),
    Thread(Mutex<StdSender<PendingMessage<TaskBridgePayload>>>),
}

struct TaskBridge {
    home: TaskBridgeHome,
    pending: PendingMessageTracker,
}

impl RustProcess for TaskBridge {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.pending.clone())
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn handle_message(&mut self, msg: Term) -> Vec<Term> {
        let msg = OffHeapTerm::detach(&msg);
        // A send failure means the task/thread already ended; drop the message
        // (the same fail-quiet the gen_server bridge uses).
        match &mut self.home {
            TaskBridgeHome::Async(tx) => {
                let _ = tx.send(self.pending.track(msg));
            }
            TaskBridgeHome::Thread(tx) => {
                // `handle_message` holds `&mut self`, so reach the sender through
                // the mutable borrow without locking.
                let _ = tx
                    .get_mut()
                    .expect("thread bridge poisoned")
                    .send(self.pending.track(msg));
            }
        }
        Vec::new()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm> {
        let pending = self.pending.track(msg);
        let (rejected, poisoned) = match &mut self.home {
            TaskBridgeHome::Async(tx) => (tx.send(pending).err().map(|error| error.0), false),
            TaskBridgeHome::Thread(tx) => match tx.get_mut() {
                Ok(tx) => (tx.send(pending).err().map(|error| error.0), false),
                Err(_) => (Some(pending), true),
            },
        };
        if let Some(rejected) = rejected {
            retire_selected_task_bridge_payload(rejected.into_inner());
        }
        assert!(!poisoned, "thread bridge poisoned");
        Vec::new()
    }
}

pub(crate) fn fresh_process_ref(
    identity_domain: &dreamvm_term::VmIdentityDomain,
) -> dreamvm_term::Ref {
    let words = ref_counter_words(next_ref_counter());
    identity_domain
        .mint_ref(words)
        .expect("fresh process monitor ref uses valid words")
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn timer_dest_to_term(
    identity_domain: &dreamvm_term::VmIdentityDomain,
    live_node: &NodeName,
    dest: impl IntoDest,
) -> Result<Term, ProcessEffectError> {
    match dest.into_dest() {
        Dest::Pid(pid) => {
            if pid.local_parts(identity_domain).is_none() {
                return Err(ProcessEffectError::RemoteUnsupported);
            }
            Ok(Term::pid(pid))
        }
        Dest::Name(name) => Ok(Term::atom(name)),
        Dest::NameOnNode(name, node) if &node == live_node => Ok(Term::atom(name)),
        Dest::NameOnNode(..) => Err(ProcessEffectError::RemoteUnsupported),
        Dest::Global(_) | Dest::Via(..) => Err(ProcessEffectError::UnroutableDestination),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn timer_dest_to_selected(
    identity_domain: &dreamvm_term::VmIdentityDomain,
    live_node: &NodeName,
    dest: impl IntoDest,
) -> Result<dreamvm_node_substrate::SelectedNativeTimerDestination, ProcessEffectError> {
    use dreamvm_node_substrate::SelectedNativeTimerDestination;

    match dest.into_dest() {
        Dest::Pid(pid) => {
            if pid.local_parts(identity_domain).is_none() {
                return Err(ProcessEffectError::RemoteUnsupported);
            }
            Ok(SelectedNativeTimerDestination::Pid(pid))
        }
        Dest::Name(name) => Ok(SelectedNativeTimerDestination::Name(name)),
        Dest::NameOnNode(name, node) if &node == live_node => {
            Ok(SelectedNativeTimerDestination::Name(name))
        }
        Dest::NameOnNode(..) => Err(ProcessEffectError::RemoteUnsupported),
        Dest::Alias(_) => Err(ProcessEffectError::UnroutableDestination),
        Dest::Global(_) | Dest::Via(..) => Err(ProcessEffectError::UnroutableDestination),
    }
}

/// Lower a Rust duration to the scheduler's relative millisecond clock.
///
/// Zero remains immediate. A nonzero fractional millisecond rounds up so a
/// timer cannot fire earlier than the duration its caller requested. Durations
/// beyond the scheduler's representation saturate.
pub(crate) fn duration_to_relative_ms(duration: Duration) -> u64 {
    if duration.is_zero() {
        return 0;
    }
    let millis = duration.as_nanos().div_ceil(1_000_000);
    u64::try_from(millis).unwrap_or(u64::MAX)
}

/// Cancel-on-drop ownership for one async timer arm.
///
/// The scheduler keeps the prepared timer off-wheel while this guard is armed.
/// Normal completion queues commit and disarms immediately before returning
/// the reference; every earlier drop queues cancellation instead.
struct TimerArmCancellationGuard {
    host_op_tx: RuntimeHostEffects,
    #[cfg(feature = "term-heap-kernel-migration")]
    subject: DreamPid,
    reference: Option<DreamRef>,
}

impl TimerArmCancellationGuard {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn new(host_op_tx: RuntimeHostEffects, reference: DreamRef) -> Self {
        Self {
            host_op_tx,
            reference: Some(reference),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn new(host_op_tx: RuntimeHostEffects, subject: DreamPid, reference: DreamRef) -> Self {
        Self {
            host_op_tx,
            subject,
            reference: Some(reference),
        }
    }

    fn disarm(&mut self) {
        self.reference.take();
    }
}

impl Drop for TimerArmCancellationGuard {
    fn drop(&mut self) {
        let Some(reference) = self.reference.take() else {
            return;
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _ = self.host_op_tx.send(HostOp::CancelNativeTimer {
            ref_: reference,
            ack: None,
        });
        #[cfg(feature = "term-heap-kernel-migration")]
        let _ = self.host_op_tx.send_selected_native_timer_access(
            self.subject.clone(),
            reference,
            true,
            None,
        );
    }
}

#[cfg(test)]
mod timer_duration_tests {
    use super::duration_to_relative_ms;
    use std::time::Duration;

    #[test]
    fn duration_lowering_never_shortens_a_timer() {
        assert_eq!(duration_to_relative_ms(Duration::ZERO), 0);
        assert_eq!(duration_to_relative_ms(Duration::from_nanos(1)), 1);
        assert_eq!(duration_to_relative_ms(Duration::from_micros(999)), 1);
        assert_eq!(duration_to_relative_ms(Duration::from_millis(1)), 1);
        assert_eq!(
            duration_to_relative_ms(Duration::from_millis(1) + Duration::from_nanos(1)),
            2
        );
        assert_eq!(
            duration_to_relative_ms(Duration::new(u64::MAX, 999_999_999)),
            u64::MAX
        );
    }
}

#[cfg(test)]
mod async_effect_cancellation_tests {
    use super::*;
    use dreamvm_resources::ResourceOwnerRegistry;
    use std::task::{Context, Poll, Waker};

    #[test]
    fn timer_handle_retains_local_authority_across_distribution_activation() {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let timer = fresh_process_ref(&domain);
        let token = domain
            .begin_distribution_incarnation()
            .expect("reserve distribution incarnation");
        let node = NodeName::parse("timer-authority@host").expect("node name");
        let mut reservation = dreamvm_term::NodeIdentityReservation::exact(node.clone(), 7)
            .expect("reserve wire identity");

        domain
            .activate_distribution(&token, &mut reservation)
            .expect("activate distribution");

        assert!(timer.local_parts(&domain).is_some());
        assert_eq!(timer.to_erly().node().as_str(), node.as_str());
        assert_eq!(timer.to_erly().creation(), 7);
        domain
            .finish_distribution_stop(token)
            .expect("finish distribution incarnation");
    }

    struct TestContext {
        ctx: AsyncCtx,
        inbound: UnboundedSender<PendingMessage<TaskBridgePayload>>,
        host_ops: StdReceiver<HostOp>,
        _registry: Arc<ResourceOwnerRegistry>,
    }

    fn test_context(node: &str) -> TestContext {
        let node_name = NodeName::parse(node).expect("valid node name");
        let (inbound_tx, inbound) = unbounded_channel();
        let (init_tx, _init_rx) = std::sync::mpsc::channel();
        let (host_op_tx, host_ops) = std::sync::mpsc::channel();
        let identity_domain = dreamvm_term::VmIdentityDomain::new();
        let incarnation = identity_domain
            .begin_distribution_incarnation()
            .expect("begin process-tier test incarnation");
        let mut reservation = dreamvm_term::NodeIdentityReservation::select(node_name, 0);
        identity_domain
            .activate_distribution(&incarnation, &mut reservation)
            .expect("activate process-tier test identity");
        drop(incarnation);
        let exact_pid = identity_domain
            .mint_pid(1, 0)
            .expect("valid test pid belongs to the process-tier domain");
        let host_op_tx = HostOpSender::without_wake_in_domain(host_op_tx, identity_domain);
        let registry = Arc::new(ResourceOwnerRegistry::new(
            host_op_tx.identity_domain().clone(),
        ));
        let resource_owner = registry
            .capture_live_process(exact_pid.clone())
            .expect("test process is live");
        TestContext {
            ctx: AsyncCtx {
                pid: exact_pid,
                inbound,
                ack: AckLatch::new(init_tx),
                host_op_tx: RuntimeHostEffects::trusted(host_op_tx),
                kernel_mask: KernelMask::EMPTY,
                trap_exit: false,
                resource_owner,
            },
            inbound: inbound_tx,
            host_ops,
            _registry: registry,
        }
    }

    fn dead_target(ctx: &AsyncCtx) -> DreamPid {
        ctx.host_op_tx
            .identity_domain()
            .mint_pid(99, 0)
            .expect("valid absent local pid")
    }

    #[test]
    fn dropping_acknowledged_timer_arm_cancels_before_commit() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("cancel@localhost");
        let pid = ctx.pid.clone();

        let mut arm = Box::pin(ctx.send_after(pid, Duration::ZERO, 42_u64));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            arm.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        let (reference, ack) = match host_ops.recv().expect("queued timer prepare") {
            HostOp::ArmNativeTimer {
                ref_,
                deferred: true,
                ack: Some(ack),
                ..
            } => (ref_, ack),
            other => panic!("expected timer prepare, got {other:?}"),
        };
        ack.complete(Ok(ProcessEffectOutcome::Done));
        drop(arm);

        match host_ops.recv().expect("queued timer compensation") {
            HostOp::CancelNativeTimer { ref_, ack: None } => assert_eq!(ref_, reference),
            other => panic!("expected timer cancellation, got {other:?}"),
        }
    }

    #[test]
    fn completed_timer_arm_commits_without_compensation() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("commit@localhost");
        let pid = ctx.pid.clone();

        let mut arm = Box::pin(ctx.send_after(pid, Duration::ZERO, 42_u64));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            arm.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        let (reference, ack) = match host_ops.recv().expect("queued timer prepare") {
            HostOp::ArmNativeTimer {
                ref_,
                deferred: true,
                ack: Some(ack),
                ..
            } => (ref_, ack),
            other => panic!("expected timer prepare, got {other:?}"),
        };
        ack.complete(Ok(ProcessEffectOutcome::Done));

        assert!(matches!(
            arm.as_mut().poll(&mut task_context),
            Poll::Ready(Ok(ref_)) if ref_ == reference
        ));
        drop(arm);
        match host_ops.recv().expect("queued timer commit") {
            HostOp::CommitNativeTimer { ref_ } => assert_eq!(ref_, reference),
            other => panic!("expected timer commit, got {other:?}"),
        }
        assert!(
            host_ops.try_recv().is_err(),
            "completed arms do not queue cancellation"
        );
    }

    #[test]
    fn dropping_acknowledged_monitor_does_not_publish_it() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("monitor-cancel@localhost");
        let dead_target = dead_target(&ctx);

        let mut monitor = Box::pin(ctx.monitor(dead_target));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            monitor.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        let ack = match host_ops.recv().expect("queued monitor prepare") {
            HostOp::Monitor {
                deferred: true,
                ack: Some(ack),
                ..
            } => ack,
            other => panic!("expected monitor prepare, got {other:?}"),
        };
        ack.complete(Ok(ProcessEffectOutcome::Done));
        drop(monitor);

        assert!(
            host_ops.try_recv().is_err(),
            "an abandoned monitor preparation has no published state to clean up"
        );
    }

    #[test]
    fn completed_monitor_queues_commit_before_returning_handle() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("monitor-commit@localhost");
        let pid = ctx.pid.clone();
        let dead_target = dead_target(&ctx);

        let mut monitor = Box::pin(ctx.monitor(dead_target.clone()));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            monitor.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        let (reference, ack) = match host_ops.recv().expect("queued monitor prepare") {
            HostOp::Monitor {
                ref_,
                deferred: true,
                ack: Some(ack),
                ..
            } => (ref_, ack),
            other => panic!("expected monitor prepare, got {other:?}"),
        };
        ack.complete(Ok(ProcessEffectOutcome::Done));

        assert!(matches!(
            monitor.as_mut().poll(&mut task_context),
            Poll::Ready(Ok(handle)) if handle.as_ref() == &reference
        ));
        match host_ops.recv().expect("queued monitor commit") {
            HostOp::CommitMonitor {
                from,
                target: HostMonitorTarget::Pid(target),
                ref_,
            } => {
                assert_eq!(from, pid);
                assert_eq!(target, dead_target);
                assert_eq!(ref_, reference);
            }
            other => panic!("expected monitor commit, got {other:?}"),
        }
    }

    #[test]
    fn dropped_link_before_or_after_prepare_ack_never_queues_commit() {
        for acknowledge_before_drop in [false, true] {
            let TestContext {
                mut ctx, host_ops, ..
            } = test_context("link-cancel@localhost");
            let target = dead_target(&ctx);
            let mut link = Box::pin(ctx.link(target));
            let mut task_context = Context::from_waker(Waker::noop());
            assert!(matches!(
                link.as_mut().poll(&mut task_context),
                Poll::Pending
            ));
            let ack = match host_ops.recv().expect("queued link prepare") {
                HostOp::Link {
                    deferred: true,
                    ack: Some(ack),
                    ..
                } => ack,
                other => panic!("expected link prepare, got {other:?}"),
            };
            if acknowledge_before_drop {
                ack.complete(Ok(ProcessEffectOutcome::LinkPrepared { commit: true }));
                drop(link);
            } else {
                drop(link);
                ack.complete(Ok(ProcessEffectOutcome::LinkPrepared { commit: true }));
            }
            assert!(
                host_ops.try_recv().is_err(),
                "an abandoned link preparation must not publish a link"
            );
        }
    }

    #[test]
    fn completed_link_queues_commit_in_the_returning_poll() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("link-commit@localhost");
        let from = ctx.pid.clone();
        let target = dead_target(&ctx);
        let mut link = Box::pin(ctx.link(target.clone()));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            link.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        let ack = match host_ops.recv().expect("queued link prepare") {
            HostOp::Link {
                deferred: true,
                ack: Some(ack),
                ..
            } => ack,
            other => panic!("expected link prepare, got {other:?}"),
        };
        ack.complete(Ok(ProcessEffectOutcome::LinkPrepared { commit: true }));

        assert!(matches!(
            link.as_mut().poll(&mut task_context),
            Poll::Ready(Ok(()))
        ));
        match host_ops.recv().expect("queued link commit") {
            HostOp::CommitLink {
                from: committed_from,
                to: committed_to,
            } => {
                assert_eq!(committed_from, from);
                assert_eq!(committed_to, target);
            }
            other => panic!("expected link commit, got {other:?}"),
        }
    }

    #[test]
    fn completed_preexisting_link_returns_without_a_commit() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("link-existing@localhost");
        let target = dead_target(&ctx);
        let mut link = Box::pin(ctx.link(target));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            link.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        let ack = match host_ops.recv().expect("queued link prepare") {
            HostOp::Link { ack: Some(ack), .. } => ack,
            other => panic!("expected link prepare, got {other:?}"),
        };
        ack.complete(Ok(ProcessEffectOutcome::LinkPrepared { commit: false }));

        assert!(matches!(
            link.as_mut().poll(&mut task_context),
            Poll::Ready(Ok(()))
        ));
        assert!(
            host_ops.try_recv().is_err(),
            "an existing link needs no publication or rollback"
        );
    }

    #[test]
    fn monitor_prepare_reports_vm_stop_without_commit() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("monitor-stop@localhost");
        let dead_target = dead_target(&ctx);

        let mut monitor = Box::pin(ctx.monitor(dead_target));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            monitor.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        let ack = match host_ops.recv().expect("queued monitor prepare") {
            HostOp::Monitor { ack: Some(ack), .. } => ack,
            other => panic!("expected monitor prepare, got {other:?}"),
        };
        drop(host_ops);
        ack.complete(Ok(ProcessEffectOutcome::Done));

        assert!(matches!(
            monitor.as_mut().poll(&mut task_context),
            Poll::Ready(Err(ProcessEffectError::VmStopped))
        ));
    }

    #[test]
    fn dropped_unlink_future_keeps_the_queued_removal() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("unlink-drop@localhost");
        let from = ctx.pid.clone();
        let target = dead_target(&ctx);
        let mut unlink = Box::pin(ctx.unlink(target.clone()));
        let mut task_context = Context::from_waker(Waker::noop());

        assert!(matches!(
            unlink.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        drop(unlink);

        match host_ops.recv().expect("queued unlink") {
            HostOp::Unlink {
                from: queued_from,
                to: queued_to,
                ack: Some(ack),
            } => {
                assert_eq!(queued_from, from);
                assert_eq!(queued_to, target);
                ack.complete(Ok(ProcessEffectOutcome::Done));
            }
            other => panic!("expected unlink, got {other:?}"),
        }
    }

    #[test]
    fn dropped_demonitor_future_keeps_the_queued_removal() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("demonitor-drop@localhost");
        let from = ctx.pid.clone();
        let monitor = ProcessMonitor::new(fresh_process_ref(ctx.host_op_tx.identity_domain()));
        let mut demonitor = Box::pin(ctx.demonitor(&monitor));
        let mut task_context = Context::from_waker(Waker::noop());

        assert!(matches!(
            demonitor.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        drop(demonitor);

        match host_ops.recv().expect("queued demonitor") {
            HostOp::Demonitor {
                from: queued_from,
                ref_,
                ack: Some(ack),
            } => {
                assert_eq!(queued_from, from);
                assert_eq!(&ref_, monitor.as_ref());
                ack.complete(Ok(ProcessEffectOutcome::Demonitored(true)));
            }
            other => panic!("expected demonitor, got {other:?}"),
        }
    }

    #[test]
    fn dropped_exit_future_keeps_the_queued_signal() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("exit-drop@localhost");
        let from = ctx.pid.clone();
        let target = dead_target(&ctx);
        let mut exit = Box::pin(ctx.exit(target.clone(), 42_i64));
        let mut task_context = Context::from_waker(Waker::noop());

        assert!(matches!(
            exit.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        drop(exit);

        match host_ops.recv().expect("queued exit signal") {
            HostOp::Exit {
                from: queued_from,
                to: queued_to,
                reason,
                ack: Some(ack),
            } => {
                assert_eq!(queued_from, from);
                assert_eq!(queued_to, target);
                assert_eq!(reason.into_term(), Term::int(42));
                ack.complete(Ok(ProcessEffectOutcome::Done));
            }
            other => panic!("expected exit signal, got {other:?}"),
        }
    }

    #[test]
    fn dropped_cancel_timer_future_keeps_the_queued_cancellation() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("cancel-timer-drop@localhost");
        let timer = fresh_process_ref(ctx.host_op_tx.identity_domain());
        let mut cancel = Box::pin(ctx.cancel_timer(&timer));
        let mut task_context = Context::from_waker(Waker::noop());

        assert!(matches!(
            cancel.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        drop(cancel);

        match host_ops.recv().expect("queued timer cancellation") {
            HostOp::CancelNativeTimer {
                ref_,
                ack: Some(ack),
            } => {
                assert_eq!(ref_, timer);
                ack.complete(Ok(ProcessEffectOutcome::TimerAccess(Some(10))));
            }
            other => panic!("expected timer cancellation, got {other:?}"),
        }
    }

    #[test]
    fn dropped_read_timer_future_keeps_the_queued_query() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("read-timer-drop@localhost");
        let timer = fresh_process_ref(ctx.host_op_tx.identity_domain());
        let mut read = Box::pin(ctx.read_timer(&timer));
        let mut task_context = Context::from_waker(Waker::noop());

        assert!(matches!(
            read.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        drop(read);

        match host_ops.recv().expect("queued timer read") {
            HostOp::ReadNativeTimer { ref_, ack } => {
                assert_eq!(ref_, timer);
                ack.complete(Ok(ProcessEffectOutcome::TimerAccess(Some(10))));
            }
            other => panic!("expected timer read, got {other:?}"),
        }
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    #[test]
    fn dropped_node_snapshot_future_keeps_events_typed() {
        let TestContext {
            mut ctx,
            inbound,
            host_ops,
            ..
        } = test_context("nodes-cancel@localhost");

        let mut subscribe = Box::pin(ctx.monitor_nodes());
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            subscribe.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        assert!(matches!(
            host_ops.recv().expect("queued node subscription"),
            HostOp::MonitorNodes { .. }
        ));
        drop(subscribe);

        let event = Term::tuple2(
            Term::atom(Atom::known("nodeup")),
            Term::atom(Atom::from_utf8(b"peer@localhost").expect("valid peer atom")),
        );
        inbound
            .send(PendingMessageTracker::new().track(OffHeapTerm::detach(&event)))
            .expect("queue node event");
        match ctx.try_recv::<u64>().expect("queued typed node event") {
            Delivery::NodeUp { node, .. } => assert_eq!(node.as_str(), "peer@localhost"),
            other => panic!("expected typed nodeup after snapshot cancellation, got {other:?}"),
        }
    }

    #[test]
    fn failed_node_subscription_enqueue_restores_decode_mask() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("nodes-stop@localhost");
        drop(host_ops);

        let mut subscribe = Box::pin(ctx.monitor_nodes());
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            subscribe.as_mut().poll(&mut task_context),
            Poll::Ready(Err(ProcessEffectError::VmStopped))
        ));
        drop(subscribe);
        assert_eq!(ctx.kernel_mask, KernelMask::EMPTY);
    }

    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    #[test]
    fn dropped_signal_subscription_future_keeps_events_typed() {
        let TestContext {
            mut ctx,
            inbound,
            host_ops,
            ..
        } = test_context("signal-cancel@localhost");

        let mut subscribe = Box::pin(ctx.trap_signal(Sig::Term));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            subscribe.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        match host_ops.recv().expect("queued signal subscription") {
            HostOp::TrapSignal { signal, ack, .. } => {
                assert_eq!(signal, Sig::Term);
                ack.complete(Ok(ProcessEffectOutcome::Done));
            }
            other => panic!("expected signal subscription, got {other:?}"),
        }
        drop(subscribe);

        let event = Term::tuple2(
            Term::atom(Atom::known("notify")),
            Term::atom(Atom::known("sigterm")),
        );
        inbound
            .send(PendingMessageTracker::new().track(OffHeapTerm::detach(&event)))
            .expect("queue signal event");
        assert!(matches!(
            ctx.try_recv::<u64>().expect("queued typed signal event"),
            Delivery::Signal(Sig::Term)
        ));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn failed_signal_subscription_enqueue_restores_decode_mask() {
        let TestContext {
            mut ctx, host_ops, ..
        } = test_context("signal-stop@localhost");
        drop(host_ops);

        let mut subscribe = Box::pin(ctx.trap_signal(Sig::Term));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            subscribe.as_mut().poll(&mut task_context),
            Poll::Ready(Err(ProcessEffectError::VmStopped))
        ));
        drop(subscribe);
        assert_eq!(ctx.kernel_mask, KernelMask::EMPTY);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn send_from_process_home<T>(
    from: &DreamPid,
    host_op_tx: &RuntimeHostEffects,
    dest: impl IntoDest,
    msg: T,
) -> Result<(), ProcessEffectError>
where
    T: Encode + Send + 'static,
{
    let dest = match dest.into_dest() {
        Dest::Pid(pid) if pid.local_parts(host_op_tx.identity_domain()).is_some() => {
            SendDest::LocalPid(pid)
        }
        Dest::Pid(pid) => SendDest::RemotePid(pid),
        Dest::Alias(alias_ref)
            if alias_ref
                .local_parts(host_op_tx.identity_domain())
                .is_some() =>
        {
            SendDest::LocalAliasRef { alias_ref }
        }
        Dest::Alias(alias_ref) => SendDest::AliasRef { alias_ref },
        Dest::Name(name) => SendDest::LocalName(name),
        Dest::NameOnNode(name, node) if node == host_op_tx.live_node() => SendDest::LocalName(name),
        Dest::NameOnNode(name, node) => SendDest::RemoteName { node, name },
        Dest::Global(_) | Dest::Via(..) => {
            return Err(ProcessEffectError::UnroutableDestination);
        }
    };
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let source = SelectedHostSendSource::from_typed(msg);
        return host_op_tx
            .send_selected_host_source(from.clone(), dest, source)
            .map_err(|source| {
                crate::retire_selected_host_send_source(source);
                ProcessEffectError::VmStopped
            });
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        host_op_tx
            .send(HostOp::Send {
                from: from.clone(),
                dest,
                msg: OffHeapTerm::detach(&encode_owned_to_term(msg)),
            })
            .map_err(|_| ProcessEffectError::VmStopped)
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn send_from_process_home(
    from: &DreamPid,
    host_op_tx: &RuntimeHostEffects,
    dest: impl IntoDest,
    msg: impl Encode,
) -> Result<(), ProcessEffectError> {
    let dest = match dest.into_dest() {
        Dest::Pid(pid) if pid.local_parts(host_op_tx.identity_domain()).is_some() => {
            SendDest::LocalPid(pid)
        }
        Dest::Pid(pid) => SendDest::RemotePid(pid),
        Dest::Name(name) => SendDest::LocalName(name),
        Dest::NameOnNode(name, node) if node == host_op_tx.live_node() => SendDest::LocalName(name),
        Dest::NameOnNode(name, node) => SendDest::RemoteName { node, name },
        Dest::Global(_) | Dest::Via(..) => {
            return Err(ProcessEffectError::UnroutableDestination);
        }
    };
    host_op_tx
        .send(HostOp::Send {
            from: from.clone(),
            dest,
            msg: OffHeapTerm::detach(&encode_owned_to_term(msg)),
        })
        .map_err(|_| ProcessEffectError::VmStopped)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn reply_from_process_home<T>(
    from: &DreamPid,
    host_op_tx: &RuntimeHostEffects,
    reply_to: ReplyTo,
    value: T,
) -> Result<(), ProcessEffectError>
where
    T: Encode + Send + 'static,
{
    #[cfg(feature = "term-heap-kernel-migration")]
    let (target, source) = dreamvm_messaging::runtime::into_scoped_node_reply_source(
        reply_to,
        host_op_tx.reply_scope(),
        value,
    )
    .map_err(|failure| ProcessEffectError::ReplyScope(failure.error))?;
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let (target, msg) = into_scoped_reply_parts(reply_to, host_op_tx.reply_scope(), value)
        .map_err(ProcessEffectError::ReplyScope)?;
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let dest = match target {
        ReplyTarget::Pid(pid) if pid.local_parts(host_op_tx.identity_domain()).is_some() => {
            SendDest::LocalPid(pid)
        }
        ReplyTarget::Pid(pid) => SendDest::RemotePid(pid),
        ReplyTarget::Alias(alias_ref)
            if alias_ref
                .local_parts(host_op_tx.identity_domain())
                .is_some() =>
        {
            SendDest::LocalAliasRef { alias_ref }
        }
        ReplyTarget::Alias(alias_ref) => SendDest::AliasRef { alias_ref },
    };
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        return host_op_tx
            .send_selected_reply_source(from.clone(), target, source)
            .map_err(|(_target, source)| {
                crate::retire_selected_node_reply_source(source);
                ProcessEffectError::VmStopped
            });
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        host_op_tx
            .send(HostOp::Send {
                from: from.clone(),
                dest,
                msg: OffHeapTerm::detach(&msg),
            })
            .map_err(|_| ProcessEffectError::VmStopped)
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn reply_from_process_home(
    from: &DreamPid,
    host_op_tx: &RuntimeHostEffects,
    reply_to: ReplyTo,
    value: impl Encode,
) -> Result<(), ProcessEffectError> {
    let (target, msg) = into_scoped_reply_parts(reply_to, host_op_tx.reply_scope(), value)
        .map_err(ProcessEffectError::ReplyScope)?;
    let dest = match target {
        ReplyTarget::Pid(pid) if pid.local_parts(host_op_tx.identity_domain()).is_some() => {
            SendDest::LocalPid(pid)
        }
        ReplyTarget::Pid(pid) => SendDest::RemotePid(pid),
        ReplyTarget::Alias(alias_ref)
            if alias_ref
                .local_parts(host_op_tx.identity_domain())
                .is_some() =>
        {
            SendDest::LocalAliasRef { alias_ref }
        }
        ReplyTarget::Alias(alias_ref) => SendDest::AliasRef { alias_ref },
    };
    host_op_tx
        .send(HostOp::Send {
            from: from.clone(),
            dest,
            msg: OffHeapTerm::detach(&msg),
        })
        .map_err(|_| ProcessEffectError::VmStopped)
}

// ---------------------------------------------------------------------------
// The async ctx
// ---------------------------------------------------------------------------

/// The pid, mailbox, messaging, and lifecycle effects available to an async
/// process body.
///
/// Receiving awaits a Tokio channel rather than suspending through a VM `Env`.
pub struct AsyncCtx {
    pid: DreamPid,
    inbound: UnboundedReceiver<PendingMessage<TaskBridgePayload>>,
    ack: AckLatch,
    host_op_tx: RuntimeHostEffects,
    kernel_mask: KernelMask,
    trap_exit: bool,
    resource_owner: ResourceOwner,
}

impl AsyncCtx {
    /// This process's pid.
    pub fn self_pid(&self) -> DreamPid {
        self.pid.clone()
    }

    /// Borrow the VM-scoped owner capability for this process.
    ///
    /// Pass it to `Resource::new_owned` or `track_owner`. The capability is
    /// minted while this pid is live; process exit revokes it before draining
    /// owner-down hooks, including clones retained by detached work.
    pub fn resource_owner(&self) -> &ResourceOwner {
        &self.resource_owner
    }

    /// Explicitly ack init success for a loop-less body (one that never calls
    /// [`recv`](Self::recv) before doing its work). Idempotent.
    pub fn ready(&mut self) {
        self.ack.fire(InitAck::Ready);
    }

    /// Send a typed message to a pid or registered name.
    ///
    /// This has OTP `!` semantics: the message is fire-and-forget, and sending
    /// to a pid that has already exited still succeeds.
    ///
    /// Local and remote pids, local names, and `{name, node}` destinations use
    /// the runtime's ordinary send path. `global` and `via` need a callback
    /// into BEAM and return [`ProcessEffectError::UnroutableDestination`].
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::UnroutableDestination`] for a `global` or
    /// `via` destination. Returns [`ProcessEffectError::VmStopped`] if the VM
    /// stops before the send can be queued. Once queued, the selected runtime
    /// owns the payload at its FIFO cutoff and performs encoding on the
    /// scheduler thread. A later construction or publication failure exits
    /// this process; it cannot retroactively fail this enqueue-only call.
    ///
    /// The selected runtime therefore accepts only owned encoders that are
    /// safe to move to the scheduler thread. Borrowed payloads, `Rc` values,
    /// and encoders tied to thread-local state are not accepted.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send<T>(&self, dest: impl IntoDest, msg: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        send_from_process_home(&self.pid, &self.host_op_tx, dest, msg)
    }

    /// Send a typed message to a pid or registered name.
    ///
    /// This has OTP `!` semantics: the message is fire-and-forget, and sending
    /// to a pid that has already exited still succeeds.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::UnroutableDestination`] for a `global` or
    /// `via` destination. Returns [`ProcessEffectError::VmStopped`] if the VM
    /// stops before the send can be queued.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send(&self, dest: impl IntoDest, msg: impl Encode) -> Result<(), ProcessEffectError> {
        send_from_process_home(&self.pid, &self.host_op_tx, dest, msg)
    }

    /// Answer a received gen call as this process.
    ///
    /// The reply follows the caller's pid or alias route and has ordinary OTP
    /// send semantics. A caller that has exited or cancelled its alias drops a
    /// late reply silently. The capability is consumed, preventing a second
    /// reply through the same value.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] when the VM stops before
    /// the reply can be queued. Once queued, the selected runtime owns the
    /// payload at its FIFO cutoff and performs encoding on the scheduler
    /// thread. A later construction or publication failure exits this process;
    /// it cannot retroactively fail this enqueue-only call.
    ///
    /// The selected runtime therefore accepts only owned encoders that are
    /// safe to move to the scheduler thread. Borrowed payloads, `Rc` values,
    /// and encoders tied to thread-local state are not accepted.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn reply<T>(&self, to: ReplyTo, value: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        reply_from_process_home(&self.pid, &self.host_op_tx, to, value)
    }

    /// Answer a received gen call as this process.
    ///
    /// The reply follows the caller's pid or alias route and consumes the
    /// one-shot reply capability.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] when the VM stops before the
    /// reply can be queued.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn reply(&self, to: ReplyTo, value: impl Encode) -> Result<(), ProcessEffectError> {
        reply_from_process_home(&self.pid, &self.host_op_tx, to, value)
    }

    /// Arm a one-shot timer that delivers `{timeout, Ref, msg}`.
    ///
    /// The scheduler uses millisecond precision. A nonzero fractional
    /// millisecond rounds up, so the timer never fires earlier than requested.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] if `dest` resolves to
    /// a non-local pid, or to a `{name, node}` pair naming a node other than
    /// this one. Returns [`ProcessEffectError::UnroutableDestination`] for a
    /// `global` or `via` destination. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the timer can
    /// be armed or the arm acknowledged.
    ///
    /// # Cancellation
    ///
    /// Dropping this future before it returns does not arm the timer. The poll
    /// that returns the reference queues its commit before completing.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn start_timer(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: impl Encode,
    ) -> Result<DreamRef, ProcessEffectError> {
        self.arm_timer(dest, delay, msg, true).await
    }

    /// Arm a selected one-shot timer from a scheduler-prepared message source.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub async fn start_timer<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.arm_timer(dest, delay, msg, true).await
    }

    /// Arm a one-shot timer that delivers the bare encoded message.
    ///
    /// The scheduler uses millisecond precision. A nonzero fractional
    /// millisecond rounds up, so the timer never fires earlier than requested.
    ///
    /// # Errors
    ///
    /// Same as [`Self::start_timer`]: [`ProcessEffectError::RemoteUnsupported`]
    /// for a non-local or other-node destination,
    /// [`ProcessEffectError::UnroutableDestination`] for `global` or `via`, and
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the timer is
    /// armed and acknowledged.
    ///
    /// # Cancellation
    ///
    /// Dropping this future before it returns does not arm the timer. The poll
    /// that returns the reference queues its commit before completing.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn send_after(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: impl Encode,
    ) -> Result<DreamRef, ProcessEffectError> {
        self.arm_timer(dest, delay, msg, false).await
    }

    /// Arm a selected one-shot timer which delivers the bare message.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub async fn send_after<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.arm_timer(dest, delay, msg, false).await
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    async fn arm_timer(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: impl Encode,
        wrapped: bool,
    ) -> Result<DreamRef, ProcessEffectError> {
        let dest = OffHeapTerm::detach(&timer_dest_to_term(
            self.host_op_tx.identity_domain(),
            &self.host_op_tx.live_node(),
            dest,
        )?);
        let reference = fresh_process_ref(self.host_op_tx.identity_domain());
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::ArmNativeTimer {
                ref_: reference.clone(),
                dest,
                after_ms: duration_to_relative_ms(delay),
                msg: OffHeapTerm::detach(&encode_owned_to_term(msg)),
                wrapped,
                deferred: true,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        let mut cancellation_guard =
            TimerArmCancellationGuard::new(self.host_op_tx.clone(), reference.clone());
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::Done => {
                self.host_op_tx
                    .send(HostOp::CommitNativeTimer {
                        ref_: reference.clone(),
                    })
                    .map_err(|_| ProcessEffectError::VmStopped)?;
                cancellation_guard.disarm();
                Ok(reference)
            }
            other => unreachable!("arm timer returned {other:?}"),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    async fn arm_timer<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
        wrapped: bool,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        let destination = timer_dest_to_selected(
            self.host_op_tx.identity_domain(),
            &self.host_op_tx.live_node(),
            dest,
        )?;
        let reference = fresh_process_ref(self.host_op_tx.identity_domain());
        let (ack, rx) = ProcessEffectAck::channel();
        let source = SelectedHostSendSource::from_typed(msg);
        if let Err(source) = self.host_op_tx.send_selected_native_timer_source(
            self.pid.clone(),
            reference.clone(),
            destination,
            duration_to_relative_ms(delay),
            source,
            wrapped,
            true,
            Some(ack),
        ) {
            crate::retire_selected_host_send_source(source);
            return Err(ProcessEffectError::VmStopped);
        }
        let mut cancellation_guard = TimerArmCancellationGuard::new(
            self.host_op_tx.clone(),
            self.pid.clone(),
            reference.clone(),
        );
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::Done => {
                self.host_op_tx
                    .send_selected_native_timer_commit(self.pid.clone(), reference.clone())
                    .map_err(|_| ProcessEffectError::VmStopped)?;
                cancellation_guard.disarm();
                Ok(reference)
            }
            other => unreachable!("arm timer returned {other:?}"),
        }
    }

    /// Cancel a timer and return how long it had left.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// cancellation can be queued or acknowledged. An unknown or already-fired
    /// `timer` is not an error: it resolves to `Ok(None)`.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the cancellation. Dropping the future after that
    /// point abandons the remaining-time result, but does not retract the
    /// cancellation.
    pub async fn cancel_timer(
        &mut self,
        timer: &DreamRef,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        self.access_timer(timer, true).await
    }

    /// Read a timer's remaining duration without cancelling it.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// read can be queued or acknowledged. An unknown or already-fired `timer`
    /// is not an error: it resolves to `Ok(None)`.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the read. Dropping the future after that point
    /// abandons its result; it does not cancel or modify the timer.
    pub async fn read_timer(
        &mut self,
        timer: &DreamRef,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        self.access_timer(timer, false).await
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    async fn access_timer(
        &mut self,
        timer: &DreamRef,
        cancel: bool,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        let op = if cancel {
            HostOp::CancelNativeTimer {
                ref_: timer.clone(),
                ack: Some(ack),
            }
        } else {
            HostOp::ReadNativeTimer {
                ref_: timer.clone(),
                ack,
            }
        };
        self.host_op_tx
            .send(op)
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::TimerAccess(remaining) => {
                Ok(remaining.map(Duration::from_millis))
            }
            other => unreachable!("timer access returned {other:?}"),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    async fn access_timer(
        &mut self,
        timer: &DreamRef,
        cancel: bool,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send_selected_native_timer_access(self.pid.clone(), timer.clone(), cancel, Some(ack))
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::TimerAccess(remaining) => {
                Ok(remaining.map(Duration::from_millis))
            }
            other => unreachable!("timer access returned {other:?}"),
        }
    }

    /// Establish a bidirectional link to a process.
    ///
    /// The link then has normal BEAM semantics: a target that lost the race
    /// with publication produces the corresponding link-exit at this process.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the link is validated. Returns
    /// [`ProcessEffectError::NoProcess`] if `target` is local but has already
    /// been fully reclaimed (not merely mid-exit) at validation time. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the link can
    /// be validated or acknowledged.
    ///
    /// # Cancellation
    ///
    /// Dropping this future before it returns does not create a link. The poll
    /// that returns success queues its commit before completing.
    pub async fn link(&mut self, target: DreamPid) -> Result<(), ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        let target_for_commit = target.clone();
        self.host_op_tx
            .send(HostOp::Link {
                from: self.pid.clone(),
                to: target,
                deferred: true,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::LinkPrepared { commit } => {
                if commit {
                    self.host_op_tx
                        .send(HostOp::CommitLink {
                            from: self.pid.clone(),
                            to: target_for_commit,
                        })
                        .map_err(|_| ProcessEffectError::VmStopped)?;
                }
                Ok(())
            }
            other => unreachable!("link returned {other:?}"),
        }
    }

    /// Remove a link to a process.
    ///
    /// Like BEAM's `unlink/1`, this is idempotent: an absent link or a target
    /// that has already exited still succeeds.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the unlink is applied. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the unlink can
    /// be queued or acknowledged.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the unlink. Dropping the future after that point
    /// abandons only its result; the queued unlink still takes effect.
    pub async fn unlink(&mut self, target: DreamPid) -> Result<(), ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Unlink {
                from: self.pid.clone(),
                to: target,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::Done => Ok(()),
            other => unreachable!("unlink returned {other:?}"),
        }
    }

    /// Send an `exit/2`-style signal to `target` with an arbitrary BEAM reason.
    ///
    /// A missing local pid is a successful no-op, matching BEAM. `normal` is
    /// ignored by a different non-trapping process, `kill` is untrappable, and
    /// a process trapping exits receives [`Delivery::Exit`]. A remote pid uses
    /// Erlang distribution when available; a native-only runtime returns
    /// [`ProcessEffectError::RemoteUnsupported`].
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the signal is applied. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the signal can
    /// be queued or acknowledged.
    ///
    /// # Panics
    ///
    /// Does not panic in the ordinary sense. When `target` is this process's
    /// own pid and the signal is fatal to it (`kill`, or any reason while not
    /// trapping exits), the acknowledged signal unwinds the calling task via
    /// [`std::panic::resume_unwind`] with a private rootless marker. The drive
    /// loop recognizes that marker as an already-published terminal, rather
    /// than reporting a second `{rust_panic, _}` exit.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the signal. Dropping the future after that point
    /// abandons only this acknowledgement; an accepted exit signal cannot be
    /// recalled.
    ///
    /// The selected runtime moves the owned encoder to the scheduler and
    /// acknowledges destination construction and publication. It may return
    /// [`ProcessEffectError::EncodingUnavailable`] before the signal becomes
    /// visible. Borrowed payloads, `Rc` values, and encoders tied to
    /// thread-local state are not accepted.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub async fn exit<T>(&mut self, target: DreamPid, reason: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let source = SelectedHostSendSource::from_typed(reason);
            let (ack, rx) = ProcessEffectAck::channel();
            if let Err(source) = self.host_op_tx.send_selected_exit_source(
                self.pid.clone(),
                target,
                source,
                Some(ack),
            ) {
                crate::retire_selected_host_send_source(source);
                return Err(ProcessEffectError::VmStopped);
            }
            return match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
                ProcessEffectOutcome::ExitAccepted { fatal_self: true } => {
                    raise_process_home_self_exit()
                }
                ProcessEffectOutcome::ExitAccepted { fatal_self: false } => Ok(()),
                other => unreachable!("exit returned {other:?}"),
            };
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let reason = OffHeapTerm::detach(&encode_owned_to_term(reason));
            let fatal_self_exit = target == self.pid
                && (ExitReason::from_exit_term(reason.clone().into_term()).is_kill()
                    || !self.trap_exit);
            let self_exit_term = fatal_self_exit.then(|| reason.clone());
            let (ack, rx) = ProcessEffectAck::channel();
            self.host_op_tx
                .send(HostOp::Exit {
                    from: self.pid.clone(),
                    to: target,
                    reason,
                    ack: Some(ack),
                })
                .map_err(|_| ProcessEffectError::VmStopped)?;
            match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
                ProcessEffectOutcome::Done if fatal_self_exit => raise_process_home_self_exit(
                    self_exit_term.expect("fatal self exit retains its reason"),
                ),
                ProcessEffectOutcome::Done => Ok(()),
                other => unreachable!("exit returned {other:?}"),
            }
        }
    }

    /// Send an `exit/2`-style signal to `target`.
    ///
    /// A missing local pid is a successful no-op. A fatal self-exit unwinds
    /// the body only after the scheduler acknowledges the signal.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`],
    /// [`ProcessEffectError::RemoteUnsupported`], or
    /// [`ProcessEffectError::VmStopped`] when the corresponding scheduler
    /// boundary rejects or cannot acknowledge the signal.
    ///
    /// # Panics
    ///
    /// A fatal self-exit uses a private unwind that the process drive loop
    /// converts into the ordinary process terminal.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub async fn exit(
        &mut self,
        target: DreamPid,
        reason: impl Encode,
    ) -> Result<(), ProcessEffectError> {
        let reason = OffHeapTerm::detach(&encode_owned_to_term(reason));
        let fatal_self_exit = target == self.pid
            && (ExitReason::from_exit_term(reason.clone().into_term()).is_kill()
                || !self.trap_exit);
        let self_exit_term = fatal_self_exit.then(|| reason.clone());
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Exit {
                from: self.pid.clone(),
                to: target,
                reason,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::Done if fatal_self_exit => raise_process_home_self_exit(
                self_exit_term.expect("fatal self exit retains its reason"),
            ),
            ProcessEffectOutcome::Done => Ok(()),
            other => unreachable!("exit returned {other:?}"),
        }
    }

    /// Monitor a process. A dead local target still returns a handle and queues
    /// an immediate `Delivery::Down` with reason `noproc`; an unreachable
    /// remote target produces `noconnection` through the distribution driver.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the monitor is validated. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the monitor
    /// can be validated or acknowledged.
    ///
    /// # Cancellation
    ///
    /// Dropping this future before it returns does not create a monitor. The
    /// poll that returns its handle queues the commit before completing.
    pub async fn monitor(
        &mut self,
        target: DreamPid,
    ) -> Result<ProcessMonitor, ProcessEffectError> {
        let reference = fresh_process_ref(self.host_op_tx.identity_domain());
        let (ack, rx) = ProcessEffectAck::channel();
        let target = HostMonitorTarget::Pid(target);
        self.host_op_tx
            .send(HostOp::Monitor {
                from: self.pid.clone(),
                target: target.clone(),
                ref_: reference.clone(),
                deferred: true,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::Done => {
                self.host_op_tx
                    .send(HostOp::CommitMonitor {
                        from: self.pid.clone(),
                        target,
                        ref_: reference.clone(),
                    })
                    .map_err(|_| ProcessEffectError::VmStopped)?;
                Ok(ProcessMonitor::new(reference))
            }
            other => unreachable!("monitor returned {other:?}"),
        }
    }

    /// Remove a monitor, returning whether it was still active.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the demonitor is applied. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the demonitor
    /// can be queued or acknowledged. A `monitor` this process is not (or no
    /// longer) watching through is not an error: it resolves to `Ok(false)`.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the demonitor. Dropping the future after that
    /// point abandons the active-state result, but does not retract the queued
    /// removal.
    pub async fn demonitor(
        &mut self,
        monitor: &ProcessMonitor,
    ) -> Result<bool, ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Demonitor {
                from: self.pid.clone(),
                ref_: monitor.as_ref().clone(),
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::Demonitored(active) => Ok(active),
            other => unreachable!("demonitor returned {other:?}"),
        }
    }

    /// Subscribe to typed node-up and node-down deliveries.
    ///
    /// The returned connected-node snapshot is taken after the subscription is
    /// armed. A concurrent connection may appear in both the snapshot and a
    /// later [`Delivery::NodeUp`], but it is not missed.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the subscription is applied. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// subscription can be queued or acknowledged; the kernel-mask bit
    /// [`recv`](Self::recv) uses to classify node deliveries is rolled back in
    /// that case.
    ///
    /// # Cancellation
    ///
    /// The subscription is committed once queued. Dropping this future
    /// abandons only the snapshot; later node events remain typed for this
    /// context.
    pub async fn monitor_nodes(&mut self) -> Result<Vec<NodeName>, ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        let previous_mask = self.kernel_mask;
        self.kernel_mask = self.kernel_mask.with(KernelMask::NODES);
        if self
            .host_op_tx
            .send(HostOp::MonitorNodes {
                subscriber: self.pid.clone(),
                ack,
            })
            .is_err()
        {
            self.kernel_mask = previous_mask;
            return Err(ProcessEffectError::VmStopped);
        }
        match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
            ProcessEffectOutcome::NodeSnapshot(nodes) => Ok(nodes),
            other => unreachable!("monitor nodes returned {other:?}"),
        }
    }

    /// Subscribe this process to typed deliveries for `signal`.
    ///
    /// Each occurrence arrives as [`Delivery::Signal`]. The subscription lasts
    /// until the process exits. Multiple calls for the same signal are
    /// idempotent. Native-only runtimes return
    /// [`ProcessEffectError::SignalUnsupported`].
    ///
    /// # Errors
    ///
    /// Without the `beam` feature, always returns
    /// [`ProcessEffectError::SignalUnsupported`]: this runtime has no OS-signal
    /// delivery path. With the `beam` feature, returns
    /// [`ProcessEffectError::ProcessGone`] if this process no longer exists
    /// when the subscription is applied, and
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// subscription can be queued or acknowledged; the kernel-mask bit
    /// [`recv`](Self::recv) uses to classify signal deliveries is rolled back
    /// in that case.
    ///
    /// # Cancellation
    ///
    /// The first poll queues the subscription. Dropping the future after that
    /// point abandons only its acknowledgement; a queued subscription stays in
    /// effect until the process exits.
    pub async fn trap_signal(&mut self, signal: Sig) -> Result<(), ProcessEffectError> {
        #[cfg(not(feature = "beam"))]
        {
            let _ = signal;
            Err(ProcessEffectError::SignalUnsupported)
        }

        #[cfg(feature = "beam")]
        {
            let (ack, rx) = ProcessEffectAck::channel();
            let previous_mask = self.kernel_mask;
            self.kernel_mask = self.kernel_mask.with(KernelMask::SIGNALS);
            if self
                .host_op_tx
                .send(HostOp::TrapSignal {
                    subscriber: self.pid.clone(),
                    signal,
                    ack,
                })
                .is_err()
            {
                self.kernel_mask = previous_mask;
                return Err(ProcessEffectError::VmStopped);
            }
            match rx.await.map_err(|_| ProcessEffectError::VmStopped)? {
                Ok(ProcessEffectOutcome::Done) => Ok(()),
                Ok(other) => unreachable!("trap signal returned {other:?}"),
                Err(error) => {
                    self.kernel_mask = previous_mask;
                    Err(error)
                }
            }
        }
    }

    /// Await the next message, classified into a typed [`Delivery`]. The first
    /// call acknowledges successful initialization. Returns `None` when the mailbox channel
    /// closes -- the pid was torn down VM-side (a non-trapping exit, or VM
    /// shutdown); the body must return promptly.
    ///
    /// # Cancellation
    ///
    /// Dropping this future abandons the wait and leaves the mailbox
    /// unchanged; a later receive can still consume the next message.
    pub async fn recv<T: Decode>(&mut self) -> Option<Delivery<T>> {
        self.ack.fire(InitAck::Ready);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let raw = self.inbound.recv().await?.into_inner();
            Some(classify_scoped::<T>(
                OwnedTerm::from_off_heap(raw),
                self.kernel_mask,
                self.host_op_tx.reply_scope(),
            ))
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let source = self.inbound.recv().await?.into_inner();
            Some(drive_selected_task_bridge_delivery::<T>(
                source,
                self.kernel_mask,
                self.host_op_tx.reply_scope(),
            ))
        }
    }

    /// Wait for at most `timeout` for the next message.
    ///
    /// The first call acknowledges successful initialization. A timeout leaves
    /// the mailbox unchanged; a later receive can consume the next message.
    ///
    /// # Errors
    ///
    /// Returns [`RecvTimeout::Timeout`] if `timeout` elapses with the mailbox
    /// empty. Returns [`RecvTimeout::Closed`] if the mailbox channel closes
    /// while waiting -- the pid was torn down VM-side.
    ///
    /// # Cancellation
    ///
    /// Dropping this future abandons the wait and leaves the mailbox
    /// unchanged, matching a timeout.
    pub async fn recv_timeout<T: Decode>(
        &mut self,
        timeout: Duration,
    ) -> Result<Delivery<T>, RecvTimeout> {
        self.ack.fire(InitAck::Ready);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            match tokio::time::timeout(timeout, self.inbound.recv()).await {
                Ok(Some(raw)) => Ok(classify_scoped::<T>(
                    OwnedTerm::from_off_heap(raw.into_inner()),
                    self.kernel_mask,
                    self.host_op_tx.reply_scope(),
                )),
                Ok(None) => Err(RecvTimeout::Closed),
                Err(_) => Err(RecvTimeout::Timeout),
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let source = match tokio::time::timeout(timeout, self.inbound.recv()).await {
                Ok(Some(source)) => source.into_inner(),
                Ok(None) => return Err(RecvTimeout::Closed),
                Err(_) => return Err(RecvTimeout::Timeout),
            };
            Ok(drive_selected_task_bridge_delivery::<T>(
                source,
                self.kernel_mask,
                self.host_op_tx.reply_scope(),
            ))
        }
    }

    /// Take the next queued message without waiting for a new one.
    ///
    /// The first call acknowledges successful initialization, even when the
    /// mailbox is empty. [`TryRecvError::Empty`] means no message is queued
    /// now; [`TryRecvError::Closed`] means the VM-side process was torn down
    /// and the body should return promptly.
    ///
    /// # Errors
    ///
    /// Returns [`TryRecvError::Empty`] if no message is queued right now.
    /// Returns [`TryRecvError::Closed`] if the mailbox channel has closed.
    pub fn try_recv<T: Decode>(&mut self) -> Result<Delivery<T>, TryRecvError> {
        self.ack.fire(InitAck::Ready);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            match self.inbound.try_recv() {
                Ok(raw) => Ok(classify_scoped::<T>(
                    OwnedTerm::from_off_heap(raw.into_inner()),
                    self.kernel_mask,
                    self.host_op_tx.reply_scope(),
                )),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => Err(TryRecvError::Empty),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    Err(TryRecvError::Closed)
                }
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let source = match self.inbound.try_recv() {
                Ok(source) => source.into_inner(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                    return Err(TryRecvError::Empty);
                }
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                    return Err(TryRecvError::Closed);
                }
            };
            Ok(drive_selected_task_bridge_delivery::<T>(
                source,
                self.kernel_mask,
                self.host_op_tx.reply_scope(),
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// The thread ctx
// ---------------------------------------------------------------------------

/// Why an async or thread process receive deadline returned no message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvTimeout {
    /// The deadline elapsed with the mailbox empty.
    Timeout,
    /// The mailbox channel closed -- the pid was torn down VM-side. The body
    /// must return promptly (the same signal as an unbounded receive returning
    /// `None`).
    Closed,
}

impl std::fmt::Display for RecvTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Timeout => f.write_str("receive timed out"),
            Self::Closed => f.write_str("process mailbox closed"),
        }
    }
}

impl std::error::Error for RecvTimeout {}

/// Why a nonblocking mailbox receive returned no message.
///
/// This follows the same shape as Rust's channel `try_recv` errors while
/// keeping the channel implementation private to the process home.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryRecvError {
    /// No message is queued now. A later send may make one available.
    Empty,
    /// The VM-side process was torn down. The body should return promptly.
    Closed,
}

impl std::fmt::Display for TryRecvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => f.write_str("process mailbox is empty"),
            Self::Closed => f.write_str("process mailbox closed"),
        }
    }
}

impl std::error::Error for TryRecvError {}

/// The pid, mailbox, messaging, and lifecycle effects available to a thread
/// process body.
///
/// Receiving blocks this process's admitted OS thread. It does not suspend
/// through a VM `Env`.
pub struct ThreadCtx {
    pid: DreamPid,
    inbound: StdReceiver<PendingMessage<TaskBridgePayload>>,
    ack: AckLatch,
    host_op_tx: RuntimeHostEffects,
    kernel_mask: KernelMask,
    trap_exit: bool,
    resource_owner: ResourceOwner,
}

impl ThreadCtx {
    /// This process's pid.
    pub fn self_pid(&self) -> DreamPid {
        self.pid.clone()
    }

    /// Borrow the VM-scoped owner capability for this process.
    ///
    /// Pass it to `Resource::new_owned` or `track_owner`. The capability is
    /// minted while this pid is live; process exit revokes it before draining
    /// owner-down hooks, including clones retained by detached work.
    pub fn resource_owner(&self) -> &ResourceOwner {
        &self.resource_owner
    }

    /// Explicitly ack init success for a loop-less body. Idempotent.
    pub fn ready(&mut self) {
        self.ack.fire(InitAck::Ready);
    }

    /// Send a typed message to a pid or registered name.
    ///
    /// This has OTP `!` semantics: the message is fire-and-forget, and sending
    /// to a pid that has already exited still succeeds.
    ///
    /// Local and remote pids, local names, and `{name, node}` destinations use
    /// the runtime's ordinary send path. `global` and `via` need a callback
    /// into BEAM and return [`ProcessEffectError::UnroutableDestination`].
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::UnroutableDestination`] for a `global` or
    /// `via` destination. Returns [`ProcessEffectError::VmStopped`] if the VM
    /// stops before the send can be queued. Once queued, the selected runtime
    /// owns the payload at its FIFO cutoff and performs encoding on the
    /// scheduler thread. A later construction or publication failure exits
    /// this process; it cannot retroactively fail this enqueue-only call.
    ///
    /// The selected runtime therefore accepts only owned encoders that are
    /// safe to move to the scheduler thread. Borrowed payloads, `Rc` values,
    /// and encoders tied to thread-local state are not accepted.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send<T>(&self, dest: impl IntoDest, msg: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        send_from_process_home(&self.pid, &self.host_op_tx, dest, msg)
    }

    /// Send a typed message to a pid or registered name.
    ///
    /// This has OTP `!` semantics: the message is fire-and-forget, and sending
    /// to a pid that has already exited still succeeds.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::UnroutableDestination`] for a `global` or
    /// `via` destination. Returns [`ProcessEffectError::VmStopped`] if the VM
    /// stops before the send can be queued.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send(&self, dest: impl IntoDest, msg: impl Encode) -> Result<(), ProcessEffectError> {
        send_from_process_home(&self.pid, &self.host_op_tx, dest, msg)
    }

    /// Answer a received gen call as this process.
    ///
    /// The reply follows the caller's pid or alias route and has ordinary OTP
    /// send semantics. A caller that has exited or cancelled its alias drops a
    /// late reply silently. The capability is consumed, preventing a second
    /// reply through the same value.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] when the VM stops before
    /// the reply can be queued. Once queued, the selected runtime owns the
    /// payload at its FIFO cutoff and performs encoding on the scheduler
    /// thread. A later construction or publication failure exits this process;
    /// it cannot retroactively fail this enqueue-only call.
    ///
    /// The selected runtime therefore accepts only owned encoders that are
    /// safe to move to the scheduler thread. Borrowed payloads, `Rc` values,
    /// and encoders tied to thread-local state are not accepted.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn reply<T>(&self, to: ReplyTo, value: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        reply_from_process_home(&self.pid, &self.host_op_tx, to, value)
    }

    /// Answer a received gen call as this process.
    ///
    /// The reply follows the caller's pid or alias route and consumes the
    /// one-shot reply capability.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] when the VM stops before the
    /// reply can be queued.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn reply(&self, to: ReplyTo, value: impl Encode) -> Result<(), ProcessEffectError> {
        reply_from_process_home(&self.pid, &self.host_op_tx, to, value)
    }

    /// Arm a one-shot timer that delivers `{timeout, Ref, msg}`.
    ///
    /// The scheduler uses millisecond precision. A nonzero fractional
    /// millisecond rounds up, so the timer never fires earlier than requested.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] if `dest` resolves to
    /// a non-local pid, or to a `{name, node}` pair naming a node other than
    /// this one. Returns [`ProcessEffectError::UnroutableDestination`] for a
    /// `global` or `via` destination. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the timer can
    /// be armed or the arm acknowledged.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn start_timer(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: impl Encode,
    ) -> Result<DreamRef, ProcessEffectError> {
        self.arm_timer(dest, delay, msg, true)
    }

    /// Arm a selected one-shot timer from a scheduler-prepared message source.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn start_timer<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.arm_timer(dest, delay, msg, true)
    }

    /// Arm a one-shot timer that delivers the bare encoded message.
    ///
    /// The scheduler uses millisecond precision. A nonzero fractional
    /// millisecond rounds up, so the timer never fires earlier than requested.
    ///
    /// # Errors
    ///
    /// Same as [`Self::start_timer`]: [`ProcessEffectError::RemoteUnsupported`]
    /// for a non-local or other-node destination,
    /// [`ProcessEffectError::UnroutableDestination`] for `global` or `via`, and
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the timer is
    /// armed and acknowledged.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn send_after(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: impl Encode,
    ) -> Result<DreamRef, ProcessEffectError> {
        self.arm_timer(dest, delay, msg, false)
    }

    /// Arm a selected one-shot timer which delivers the bare message.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn send_after<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.arm_timer(dest, delay, msg, false)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn arm_timer(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: impl Encode,
        wrapped: bool,
    ) -> Result<DreamRef, ProcessEffectError> {
        let dest = timer_dest_to_term(
            self.host_op_tx.identity_domain(),
            &self.host_op_tx.live_node(),
            dest,
        )?;
        let reference = fresh_process_ref(self.host_op_tx.identity_domain());
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::ArmNativeTimer {
                ref_: reference.clone(),
                dest: OffHeapTerm::detach(&dest),
                after_ms: duration_to_relative_ms(delay),
                msg: OffHeapTerm::detach(&encode_owned_to_term(msg)),
                wrapped,
                deferred: false,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::Done => Ok(reference),
            other => unreachable!("arm timer returned {other:?}"),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn arm_timer<T>(
        &mut self,
        dest: impl IntoDest,
        delay: Duration,
        msg: T,
        wrapped: bool,
    ) -> Result<DreamRef, ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        let destination = timer_dest_to_selected(
            self.host_op_tx.identity_domain(),
            &self.host_op_tx.live_node(),
            dest,
        )?;
        let reference = fresh_process_ref(self.host_op_tx.identity_domain());
        let (ack, rx) = ProcessEffectAck::channel();
        let source = SelectedHostSendSource::from_typed(msg);
        if let Err(source) = self.host_op_tx.send_selected_native_timer_source(
            self.pid.clone(),
            reference.clone(),
            destination,
            duration_to_relative_ms(delay),
            source,
            wrapped,
            false,
            Some(ack),
        ) {
            crate::retire_selected_host_send_source(source);
            return Err(ProcessEffectError::VmStopped);
        }
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::Done => Ok(reference),
            other => unreachable!("arm timer returned {other:?}"),
        }
    }

    /// Cancel a timer and return how long it had left.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// cancellation can be queued or acknowledged. An unknown or already-fired
    /// `timer` is not an error: it resolves to `Ok(None)`.
    pub fn cancel_timer(
        &mut self,
        timer: &DreamRef,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        self.access_timer(timer, true)
    }

    /// Read a timer's remaining duration without cancelling it.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// read can be queued or acknowledged. An unknown or already-fired `timer`
    /// is not an error: it resolves to `Ok(None)`.
    pub fn read_timer(&mut self, timer: &DreamRef) -> Result<Option<Duration>, ProcessEffectError> {
        self.access_timer(timer, false)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn access_timer(
        &mut self,
        timer: &DreamRef,
        cancel: bool,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        let op = if cancel {
            HostOp::CancelNativeTimer {
                ref_: timer.clone(),
                ack: Some(ack),
            }
        } else {
            HostOp::ReadNativeTimer {
                ref_: timer.clone(),
                ack,
            }
        };
        self.host_op_tx
            .send(op)
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::TimerAccess(remaining) => {
                Ok(remaining.map(Duration::from_millis))
            }
            other => unreachable!("timer access returned {other:?}"),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn access_timer(
        &mut self,
        timer: &DreamRef,
        cancel: bool,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send_selected_native_timer_access(self.pid.clone(), timer.clone(), cancel, Some(ack))
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::TimerAccess(remaining) => {
                Ok(remaining.map(Duration::from_millis))
            }
            other => unreachable!("timer access returned {other:?}"),
        }
    }

    /// Establish a bidirectional link to a process.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the link is applied. Returns
    /// [`ProcessEffectError::NoProcess`] if `target` is local but the link
    /// could not be published against it (the target has already exited).
    /// Returns [`ProcessEffectError::RemoteUnsupported`] if `target` is not
    /// local and this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the link can
    /// be applied or acknowledged.
    pub fn link(&mut self, target: DreamPid) -> Result<(), ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Link {
                from: self.pid.clone(),
                to: target,
                deferred: false,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::Done => Ok(()),
            other => unreachable!("link returned {other:?}"),
        }
    }

    /// Remove a link to a process.
    ///
    /// Like BEAM's `unlink/1`, this is idempotent: an absent link or a target
    /// that has already exited still succeeds.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the unlink is applied. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the unlink can
    /// be applied or acknowledged.
    pub fn unlink(&mut self, target: DreamPid) -> Result<(), ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Unlink {
                from: self.pid.clone(),
                to: target,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::Done => Ok(()),
            other => unreachable!("unlink returned {other:?}"),
        }
    }

    /// Send an `exit/2`-style signal to `target` with an arbitrary BEAM reason.
    ///
    /// A missing local pid is a successful no-op, matching BEAM. `normal` is
    /// ignored by a different non-trapping process, `kill` is untrappable, and
    /// a process trapping exits receives [`Delivery::Exit`]. A remote pid uses
    /// Erlang distribution when available; a native-only runtime returns
    /// [`ProcessEffectError::RemoteUnsupported`].
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the signal is applied. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the signal can
    /// be queued or acknowledged.
    ///
    /// # Panics
    ///
    /// Does not panic in the ordinary sense. When `target` is this process's
    /// own pid and the signal is fatal to it (`kill`, or any reason while not
    /// trapping exits), the acknowledged signal unwinds the calling thread via
    /// [`std::panic::resume_unwind`] with a private rootless marker. The thread
    /// finalizer recognizes that marker as an already-published terminal,
    /// rather than reporting a second `{rust_panic, _}` exit.
    ///
    /// The selected runtime moves the owned encoder to the scheduler and
    /// acknowledges destination construction and publication. It may return
    /// [`ProcessEffectError::EncodingUnavailable`] before the signal becomes
    /// visible. Borrowed payloads, `Rc` values, and encoders tied to
    /// thread-local state are not accepted.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn exit<T>(&mut self, target: DreamPid, reason: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let source = SelectedHostSendSource::from_typed(reason);
            let (ack, rx) = ProcessEffectAck::channel();
            if let Err(source) = self.host_op_tx.send_selected_exit_source(
                self.pid.clone(),
                target,
                source,
                Some(ack),
            ) {
                crate::retire_selected_host_send_source(source);
                return Err(ProcessEffectError::VmStopped);
            }
            return match rx
                .blocking_recv()
                .map_err(|_| ProcessEffectError::VmStopped)??
            {
                ProcessEffectOutcome::ExitAccepted { fatal_self: true } => {
                    raise_process_home_self_exit()
                }
                ProcessEffectOutcome::ExitAccepted { fatal_self: false } => Ok(()),
                other => unreachable!("exit returned {other:?}"),
            };
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let reason = OffHeapTerm::detach(&encode_owned_to_term(reason));
            let fatal_self_exit = target == self.pid
                && (ExitReason::from_exit_term(reason.clone().into_term()).is_kill()
                    || !self.trap_exit);
            let self_exit_term = fatal_self_exit.then(|| reason.clone());
            let (ack, rx) = ProcessEffectAck::channel();
            self.host_op_tx
                .send(HostOp::Exit {
                    from: self.pid.clone(),
                    to: target,
                    reason,
                    ack: Some(ack),
                })
                .map_err(|_| ProcessEffectError::VmStopped)?;
            match rx
                .blocking_recv()
                .map_err(|_| ProcessEffectError::VmStopped)??
            {
                ProcessEffectOutcome::Done if fatal_self_exit => raise_process_home_self_exit(
                    self_exit_term.expect("fatal self exit retains its reason"),
                ),
                ProcessEffectOutcome::Done => Ok(()),
                other => unreachable!("exit returned {other:?}"),
            }
        }
    }

    /// Send an `exit/2`-style signal to `target`.
    ///
    /// A missing local pid is a successful no-op. A fatal self-exit unwinds
    /// the body only after the scheduler acknowledges the signal.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`],
    /// [`ProcessEffectError::RemoteUnsupported`], or
    /// [`ProcessEffectError::VmStopped`] when the corresponding scheduler
    /// boundary rejects or cannot acknowledge the signal.
    ///
    /// # Panics
    ///
    /// A fatal self-exit uses a private unwind that the process drive loop
    /// converts into the ordinary process terminal.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn exit(
        &mut self,
        target: DreamPid,
        reason: impl Encode,
    ) -> Result<(), ProcessEffectError> {
        let reason = OffHeapTerm::detach(&encode_owned_to_term(reason));
        let fatal_self_exit = target == self.pid
            && (ExitReason::from_exit_term(reason.clone().into_term()).is_kill()
                || !self.trap_exit);
        let self_exit_term = fatal_self_exit.then(|| reason.clone());
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Exit {
                from: self.pid.clone(),
                to: target,
                reason,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::Done if fatal_self_exit => raise_process_home_self_exit(
                self_exit_term.expect("fatal self exit retains its reason"),
            ),
            ProcessEffectOutcome::Done => Ok(()),
            other => unreachable!("exit returned {other:?}"),
        }
    }

    /// Monitor a process.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the monitor is applied. Returns
    /// [`ProcessEffectError::RemoteUnsupported`] if `target` is not local and
    /// this runtime has no distribution identity. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the monitor
    /// can be applied or acknowledged.
    pub fn monitor(&mut self, target: DreamPid) -> Result<ProcessMonitor, ProcessEffectError> {
        let reference = fresh_process_ref(self.host_op_tx.identity_domain());
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Monitor {
                from: self.pid.clone(),
                target: HostMonitorTarget::Pid(target),
                ref_: reference.clone(),
                deferred: false,
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::Done => Ok(ProcessMonitor::new(reference)),
            other => unreachable!("monitor returned {other:?}"),
        }
    }

    /// Remove a monitor, returning whether it was still active.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the demonitor is applied. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the demonitor
    /// can be applied or acknowledged. A `monitor` this process is not (or no
    /// longer) watching through is not an error: it resolves to `Ok(false)`.
    pub fn demonitor(&mut self, monitor: &ProcessMonitor) -> Result<bool, ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::Demonitor {
                from: self.pid.clone(),
                ref_: monitor.as_ref().clone(),
                ack: Some(ack),
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::Demonitored(active) => Ok(active),
            other => unreachable!("demonitor returned {other:?}"),
        }
    }

    /// Subscribe to typed node-up and node-down deliveries.
    ///
    /// The returned connected-node snapshot is taken after the subscription is
    /// armed. A concurrent connection may appear in both the snapshot and a
    /// later [`Delivery::NodeUp`], but it is not missed.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::ProcessGone`] if this process no longer
    /// exists when the subscription is applied. Returns
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// subscription can be applied or acknowledged.
    pub fn monitor_nodes(&mut self) -> Result<Vec<NodeName>, ProcessEffectError> {
        let (ack, rx) = ProcessEffectAck::channel();
        self.host_op_tx
            .send(HostOp::MonitorNodes {
                subscriber: self.pid.clone(),
                ack,
            })
            .map_err(|_| ProcessEffectError::VmStopped)?;
        match rx
            .blocking_recv()
            .map_err(|_| ProcessEffectError::VmStopped)??
        {
            ProcessEffectOutcome::NodeSnapshot(nodes) => {
                self.kernel_mask = self.kernel_mask.with(KernelMask::NODES);
                Ok(nodes)
            }
            other => unreachable!("monitor nodes returned {other:?}"),
        }
    }

    /// Subscribe this process to typed deliveries for `signal`.
    ///
    /// Each occurrence arrives as [`Delivery::Signal`]. The subscription lasts
    /// until the process exits. Multiple calls for the same signal are
    /// idempotent. Native-only runtimes return
    /// [`ProcessEffectError::SignalUnsupported`].
    ///
    /// # Errors
    ///
    /// Without the `beam` feature, always returns
    /// [`ProcessEffectError::SignalUnsupported`]: this runtime has no OS-signal
    /// delivery path. With the `beam` feature, returns
    /// [`ProcessEffectError::ProcessGone`] if this process no longer exists
    /// when the subscription is applied, and
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// subscription can be applied or acknowledged.
    pub fn trap_signal(&mut self, signal: Sig) -> Result<(), ProcessEffectError> {
        #[cfg(not(feature = "beam"))]
        {
            let _ = signal;
            Err(ProcessEffectError::SignalUnsupported)
        }

        #[cfg(feature = "beam")]
        {
            let (ack, rx) = ProcessEffectAck::channel();
            self.host_op_tx
                .send(HostOp::TrapSignal {
                    subscriber: self.pid.clone(),
                    signal,
                    ack,
                })
                .map_err(|_| ProcessEffectError::VmStopped)?;
            match rx
                .blocking_recv()
                .map_err(|_| ProcessEffectError::VmStopped)??
            {
                ProcessEffectOutcome::Done => {
                    self.kernel_mask = self.kernel_mask.with(KernelMask::SIGNALS);
                    Ok(())
                }
                other => unreachable!("trap signal returned {other:?}"),
            }
        }
    }

    /// Block until the next message, classified into a typed [`Delivery`]. The
    /// first call acknowledges successful initialization. Returns `None` when the mailbox
    /// channel closes -- the pid was torn down VM-side; the body must return
    /// promptly.
    pub fn recv<T: Decode>(&mut self) -> Option<Delivery<T>> {
        self.ack.fire(InitAck::Ready);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            let raw = self.inbound.recv().ok()?.into_inner();
            Some(classify_scoped::<T>(
                OwnedTerm::from_off_heap(raw),
                self.kernel_mask,
                self.host_op_tx.reply_scope(),
            ))
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let source = self.inbound.recv().ok()?.into_inner();
            Some(drive_selected_task_bridge_delivery::<T>(
                source,
                self.kernel_mask,
                self.host_op_tx.reply_scope(),
            ))
        }
    }

    /// Take the next queued message without waiting for a new one.
    ///
    /// The first call acknowledges successful initialization, even when the
    /// mailbox is empty. [`TryRecvError::Empty`] means no message is queued
    /// now; [`TryRecvError::Closed`] means the VM-side process was torn down
    /// and the body should return promptly.
    ///
    /// # Errors
    ///
    /// Returns [`TryRecvError::Empty`] if no message is queued right now.
    /// Returns [`TryRecvError::Closed`] if the mailbox channel has closed.
    pub fn try_recv<T: Decode>(&mut self) -> Result<Delivery<T>, TryRecvError> {
        self.ack.fire(InitAck::Ready);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            match self.inbound.try_recv() {
                Ok(raw) => Ok(classify_scoped::<T>(
                    OwnedTerm::from_off_heap(raw.into_inner()),
                    self.kernel_mask,
                    self.host_op_tx.reply_scope(),
                )),
                Err(std::sync::mpsc::TryRecvError::Empty) => Err(TryRecvError::Empty),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(TryRecvError::Closed),
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let source = match self.inbound.try_recv() {
                Ok(source) => source.into_inner(),
                Err(std::sync::mpsc::TryRecvError::Empty) => return Err(TryRecvError::Empty),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    return Err(TryRecvError::Closed);
                }
            };
            Ok(drive_selected_task_bridge_delivery::<T>(
                source,
                self.kernel_mask,
                self.host_op_tx.reply_scope(),
            ))
        }
    }

    /// Block for at most `timeout` for the next message. The first call
    /// acknowledges successful initialization.
    ///
    /// # Errors
    ///
    /// Returns [`RecvTimeout::Timeout`] if `timeout` elapses with the mailbox
    /// empty. Returns [`RecvTimeout::Closed`] if the mailbox channel closes
    /// while waiting -- the pid was torn down VM-side.
    pub fn recv_timeout<T: Decode>(
        &mut self,
        timeout: Duration,
    ) -> Result<Delivery<T>, RecvTimeout> {
        self.ack.fire(InitAck::Ready);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            match self.inbound.recv_timeout(timeout) {
                Ok(raw) => Ok(classify_scoped::<T>(
                    OwnedTerm::from_off_heap(raw.into_inner()),
                    self.kernel_mask,
                    self.host_op_tx.reply_scope(),
                )),
                Err(RecvTimeoutError::Timeout) => Err(RecvTimeout::Timeout),
                Err(RecvTimeoutError::Disconnected) => Err(RecvTimeout::Closed),
            }
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            let source = match self.inbound.recv_timeout(timeout) {
                Ok(source) => source.into_inner(),
                Err(RecvTimeoutError::Timeout) => return Err(RecvTimeout::Timeout),
                Err(RecvTimeoutError::Disconnected) => return Err(RecvTimeout::Closed),
            };
            Ok(drive_selected_task_bridge_delivery::<T>(
                source,
                self.kernel_mask,
                self.host_op_tx.reply_scope(),
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// The async drive + finalize
// ---------------------------------------------------------------------------

/// A tier body's terminal fault (an `Err` return or a caught panic).
#[cfg(not(feature = "term-heap-kernel-migration"))]
type NativeBodyExitSource = ExitReason;
#[cfg(feature = "term-heap-kernel-migration")]
type NativeBodyExitSource = SelectedNativeExitSource;

enum TaskFault {
    Exit(NativeBodyExitSource),
    #[cfg(feature = "term-heap-kernel-migration")]
    AlreadyPublished,
    Panic(String),
}

/// Private unwind payload that makes a fatal async or thread self-exit a
/// terminal body boundary. The supported catch points translate it to an
/// ordinary process exit instead of `{rust_panic, _}`.
#[derive(Debug)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct ProcessHomeSelfExit(OffHeapTerm);

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn raise_process_home_self_exit(reason: OffHeapTerm) -> ! {
    std::panic::resume_unwind(Box::new(ProcessHomeSelfExit(reason)))
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug)]
struct SelectedNativeSelfExit;

#[cfg(feature = "term-heap-kernel-migration")]
fn raise_process_home_self_exit() -> ! {
    std::panic::resume_unwind(Box::new(SelectedNativeSelfExit))
}

fn task_fault_from_panic(payload: Box<dyn std::any::Any + Send>) -> TaskFault {
    #[cfg(feature = "term-heap-kernel-migration")]
    {
        return match payload.downcast::<SelectedNativeSelfExit>() {
            Ok(_) => TaskFault::AlreadyPublished,
            Err(payload) => TaskFault::Panic(
                dreamvm_resources::truncate_panic_message(&payload_string(payload)).to_owned(),
            ),
        };
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    match payload.downcast::<ProcessHomeSelfExit>() {
        Ok(exit) => TaskFault::Exit(ExitReason::from_exit_term(exit.0.into_term())),
        Err(payload) => TaskFault::Panic(
            dreamvm_resources::truncate_panic_message(&payload_string(payload)).to_owned(),
        ),
    }
}

/// Select the one post-ready process exit, or consume a pre-ready failure.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn select_terminal_reason(
    outcome: Result<(), TaskFault>,
    latch: &AckLatch,
    service: &str,
) -> Option<Option<OffHeapTerm>> {
    match outcome {
        Ok(()) => {
            // Completion acks init success (the loop-less-body case) if no recv
            // fired it first; then a clean `normal` teardown.
            let _ = latch.fire(InitAck::Ready);
            Some(None)
        }
        Err(fault) => {
            let reason = match fault {
                TaskFault::Exit(r) => exit_reason_to_owned(r),
                TaskFault::Panic(msg) => {
                    // Loud, like the supervised host watcher: a native-process
                    // panic is never silent.
                    tracing::error!(
                        service,
                        payload = %msg,
                        "native tier process panicked; exiting {{rust_panic, Msg}}"
                    );
                    OwnedTerm::from_raw(&dreamvm_resources::rust_panic_reason(&msg))
                }
            };
            // Pre-ack -> InitFailed to the spawner (no-op if already acked, i.e.
            // a post-ack fault, which instead reaches peers via the exit below).
            if latch.fail_initialization(reason.clone()) {
                return None;
            }
            Some(Some(OffHeapTerm::detach(&reason.into_raw())))
        }
    }
}

/// Select one rootless selected terminal or consume it into the sole
/// pre-ready startup close transaction.
#[cfg(feature = "term-heap-kernel-migration")]
fn select_terminal_reason(
    outcome: Result<(), TaskFault>,
    latch: &AckLatch,
    service: &str,
) -> Option<SelectedNativeExitSource> {
    let source = match outcome {
        Ok(()) => {
            let _ = latch.fire(InitAck::Ready);
            return Some(SelectedNativeExitSource::normal());
        }
        Err(TaskFault::AlreadyPublished) => return None,
        Err(TaskFault::Exit(source)) => source,
        Err(TaskFault::Panic(message)) => {
            tracing::error!(
                service,
                payload = %message,
                "native tier process panicked; exiting {{rust_panic, Msg}}"
            );
            SelectedNativeExitSource::rust_panic(&message)
        }
    };
    match latch.fail_initialization(source) {
        Ok(()) => None,
        Err(source) => Some(source),
    }
}

/// Publish one already-selected body exit after ready becomes authoritative.
#[cfg(not(feature = "term-heap-kernel-migration"))]
async fn publish_terminal(
    reason: Option<OffHeapTerm>,
    latch: &AckLatch,
    host_op_tx: &RuntimeHostEffects,
    pid: &DreamPid,
) {
    if !latch.wait_startup_ready().await {
        return;
    }
    let _ = host_op_tx.send(HostOp::TerminateLocal {
        pid: pid.clone(),
        reason,
    });
}

/// Publish one selected rootless terminal after ready becomes authoritative.
#[cfg(feature = "term-heap-kernel-migration")]
async fn publish_terminal(
    source: SelectedNativeExitSource,
    latch: &AckLatch,
    host_op_tx: &RuntimeHostEffects,
    pid: &DreamPid,
) {
    if !latch.wait_startup_ready().await {
        crate::retire_selected_native_exit_source(source);
        return;
    }
    if let Err(source) = host_op_tx.send_selected_native_exit_source(pid.clone(), source) {
        crate::retire_selected_native_exit_source(source);
    }
}

/// Drive an async-tier body to completion, catching a panic so it becomes the
/// `{rust_panic, Msg}` exit rather than aborting a runtime worker.
async fn drive_async(
    fut: Pin<Box<dyn Future<Output = Result<(), NativeBodyExitSource>> + Send>>,
    latch: AckLatch,
    host_op_tx: RuntimeHostEffects,
    pid: DreamPid,
    service: String,
) {
    use futures_util::FutureExt as _;
    let outcome = match AssertUnwindSafe(fut).catch_unwind().await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(reason)) => Err(TaskFault::Exit(reason)),
        Err(payload) => Err(task_fault_from_panic(payload)),
    };
    let Some(reason) = select_terminal_reason(outcome, &latch, &service) else {
        return;
    };
    publish_terminal(reason, &latch, &host_op_tx, &pid).await;
}

/// Render a caught panic payload to a `String` (mirrors `supervise::payload_string`).
pub(crate) fn payload_string(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_owned()
    }
}

// ---------------------------------------------------------------------------
// The spec
// ---------------------------------------------------------------------------

/// A local spawn spec for a native process home.
///
/// The home type is inferred from [`ProcessSpec::async_task`],
/// [`ProcessSpec::thread`], or [`ProcessSpec::fiber`]. It makes home-specific
/// options compile-time facts: only a fiber spec has [`stack_size`](Self::stack_size),
/// and every spec is started through [`Node::spawn_process`](crate::Node::spawn_process)
/// without repeating the home at the call site.
#[must_use = "a process specification does nothing until it is spawned or added to a supervisor"]
pub struct ProcessSpec<H> {
    pub(crate) registration: Option<Atom>,
    pub(crate) home: H,
    pub(crate) link_to_parent: Option<ProcessHandle>,
    pub(crate) trap_exit: bool,
    pub(crate) init_timeout: Option<Duration>,
    pub(crate) pending_work_limits: PendingWorkLimits,
}

impl ProcessSpec<crate::home::AsyncTask> {
    /// Create a process whose body runs as a Tokio task.
    ///
    /// The body receives with `ctx.recv().await` and returns
    /// `Result<(), ExitReason>`. The process is anonymous by default and is
    /// addressed through the handle [`Node::spawn_process`](crate::Node::spawn_process)
    /// returns. Use [`registered`](Self::registered) when BEAM code or another
    /// process needs to find it by name.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn async_task<F, Fut>(body: F) -> Self
    where
        F: FnOnce(AsyncCtx) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), ExitReason>> + Send + 'static,
    {
        Self {
            registration: None,
            home: crate::home::AsyncTask {
                body: Box::new(move |ctx| Box::pin(body(ctx))),
            },
            link_to_parent: None,
            trap_exit: false,
            init_timeout: None,
            pending_work_limits: PendingWorkLimits::new(),
        }
    }

    /// Create a selected process whose Tokio body returns one rootless native
    /// exit source. The scheduler constructs the exact terminal reason under
    /// the process's resident heap authority.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn async_task<F, Fut>(body: F) -> Self
    where
        F: FnOnce(AsyncCtx) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), SelectedNativeExitSource>> + Send + 'static,
    {
        Self {
            registration: None,
            home: crate::home::AsyncTask {
                body: Box::new(move |ctx| Box::pin(body(ctx))),
            },
            link_to_parent: None,
            trap_exit: false,
            init_timeout: None,
            pending_work_limits: PendingWorkLimits::new(),
        }
    }
}

impl ProcessSpec<crate::home::Thread> {
    /// Create a process whose body runs on an admitted OS thread.
    ///
    /// Choose this home for blocking libraries, FFI, or thread-affine work. The
    /// body receives with `ctx.recv()` or `ctx.recv_timeout(..)` and returns
    /// `Result<(), ExitReason>`. Spawning past the configured thread ceiling
    /// returns [`SpawnError::ThreadPoolSaturated`](crate::SpawnError)
    /// instead of queueing an unbounded thread.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn thread<F>(body: F) -> Self
    where
        F: FnOnce(ThreadCtx) -> Result<(), ExitReason> + Send + 'static,
    {
        Self {
            registration: None,
            home: crate::home::Thread {
                body: Box::new(body),
            },
            link_to_parent: None,
            trap_exit: false,
            init_timeout: None,
            pending_work_limits: PendingWorkLimits::new(),
        }
    }

    /// Create a selected process whose OS-thread body returns one rootless
    /// native exit source. The scheduler constructs the exact terminal reason
    /// under resident authority.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn thread<F>(body: F) -> Self
    where
        F: FnOnce(ThreadCtx) -> Result<(), SelectedNativeExitSource> + Send + 'static,
    {
        Self {
            registration: None,
            home: crate::home::Thread {
                body: Box::new(body),
            },
            link_to_parent: None,
            trap_exit: false,
            init_timeout: None,
            pending_work_limits: PendingWorkLimits::new(),
        }
    }
}

impl ProcessSpec<crate::home::Fiber> {
    /// Create a process whose body runs on a VM-owned coroutine stack.
    ///
    /// The body uses blocking-style Rust while cooperating with the scheduler.
    /// It waits on its mailbox with the [`Fiber`] receive methods
    /// (`fib.recv()` / `recv_timeout` / `recv_refs` / `sleep`) and returns
    /// `Result<(), ExitReason>`. Choose this home for short, latency-coupled
    /// receive loops that benefit from a straight-line
    /// stack rather than a callback state machine.
    ///
    /// The process is anonymous by default. Spawn through
    /// [`Node::spawn_process`](crate::Node::spawn_process). Builders: [`registered`](Self::registered), [`stack_size`](Self::stack_size),
    /// [`link_to_parent`](Self::link_to_parent), [`trap_exit`](Self::trap_exit),
    /// [`init_timeout`](Self::init_timeout).
    ///
    /// The [`Fiber`] handle also provides pid, send, call, eval, link, unlink,
    /// monitor, demonitor, node monitoring, reply, and one-shot timer
    /// operations. Eval returns `dreamvm_fiber::EvalError::Unavailable` when
    /// the runtime was built without a BEAM engine.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn fiber<F>(body: F) -> Self
    where
        F: for<'y> FnOnce(&mut Fiber<'y>) -> Result<(), ExitReason> + Send + 'static,
    {
        Self {
            registration: None,
            home: crate::home::Fiber {
                body: Box::new(body),
                stack_bytes: None,
            },
            link_to_parent: None,
            trap_exit: false,
            init_timeout: None,
            pending_work_limits: PendingWorkLimits::new(),
        }
    }

    /// Create a selected process whose VM-owned fiber returns one rootless
    /// native exit source.
    ///
    /// The source remains outside resident words while the startup arbiter
    /// selects initialization failure or ordinary completion. On ordinary
    /// completion the scheduler prepares it once under the exact parked
    /// process and builds the exit exception with the complete root inventory.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn fiber<F>(body: F) -> Self
    where
        F: for<'y> FnOnce(&mut Fiber<'y>) -> Result<(), SelectedNativeExitSource> + Send + 'static,
    {
        Self {
            registration: None,
            home: crate::home::Fiber {
                body: Box::new(body),
                stack_bytes: None,
            },
            link_to_parent: None,
            trap_exit: false,
            init_timeout: None,
            pending_work_limits: PendingWorkLimits::new(),
        }
    }

    /// Set the fiber coroutine stack size in bytes (default
    /// [`dreamvm_fiber::DEFAULT_STACK_BYTES`], 1 MiB).
    pub fn stack_size(mut self, bytes: usize) -> Self {
        self.home.stack_bytes = Some(bytes);
        self
    }
}

impl<H> ProcessSpec<H> {
    /// Register the process under `name` when it starts.
    ///
    /// Registration is explicit because most Rust callers already hold the
    /// returned [`ProcessHandle`](crate::ProcessHandle). A name is useful when
    /// BEAM code or independently started processes need a stable destination.
    /// Starting a second process with the same name fails with an
    /// `already_started` error.
    pub fn registered(mut self, name: Atom) -> Self {
        self.registration = Some(name);
        self
    }

    /// Link the spawned process to `parent` at spawn time, atomically.
    ///
    /// A handle returned by a successful DREAM spawn retains the exact live
    /// generation needed to authorize this relationship. A handle imported
    /// from a raw PID returns [`SpawnError::UnverifiedProcessHandle`]. Starting
    /// through another VM returns [`SpawnError::ForeignProcessHandle`]. Both
    /// failures happen before a child is reserved. After initialization, the
    /// exact link commits before a successful spawn result is observable. If
    /// that exact parent stops first, startup returns
    /// [`SpawnError::LinkParentGone`].
    pub fn link_to_parent(mut self, parent: ProcessHandle) -> Self {
        self.link_to_parent = Some(parent);
        self
    }

    /// Set `trap_exit` (default `false`, the OTP process default). A trapping
    /// process reads [`Delivery::Exit`](dreamvm_messaging::Delivery::Exit) from
    /// its mailbox instead of dying on a linked peer's exit.
    pub fn trap_exit(mut self, trap: bool) -> Self {
        self.trap_exit = trap;
        self
    }

    /// Bound the init handshake: the spawner waits at most `timeout` for the
    /// body to ack init. Default: infinity (matching `proc_lib:start_link`). On
    /// a finite timeout expiring the process is killed and the spawn returns a
    /// typed init timeout.
    pub fn init_timeout(mut self, timeout: Duration) -> Self {
        self.init_timeout = Some(timeout);
        self
    }

    /// Apply process-local pending-message and pending-signal limits.
    pub fn pending_work_limits(mut self, limits: PendingWorkLimits) -> Self {
        self.pending_work_limits = limits;
        self
    }
}

pub(crate) fn async_supervised_factory(
    make_spec: Arc<dyn Fn() -> ProcessSpec<crate::home::AsyncTask> + Send + Sync>,
    _thread_pool: Arc<ThreadTierPool>,
    scope: VmScopeId,
) -> ChildFactory {
    Arc::new(move || {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = make_spec();
        let link_to_parent = resolve_link_parent(&scope, link_to_parent)?;
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let plan = async_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            AckLatch::new_async(ack_tx),
            pending_work_limits,
        );
        Ok(PlannedChild::new(plan, move |pid| {
            StartedChild::initializing(pid, ack_rx, init_timeout)
        }))
    })
}

pub(crate) fn thread_supervised_factory(
    make_spec: Arc<dyn Fn() -> ProcessSpec<crate::home::Thread> + Send + Sync>,
    thread_pool: Arc<ThreadTierPool>,
    scope: VmScopeId,
) -> ChildFactory {
    Arc::new(move || {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = make_spec();
        let link_to_parent = resolve_link_parent(&scope, link_to_parent)?;
        let permit = thread_pool
            .try_acquire()
            .ok_or_else(|| -> ChildSpawnError {
                Box::new(SpawnError::ThreadPoolSaturated {
                    ceiling: thread_pool.ceiling(),
                })
            })?;
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let plan = thread_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            AckLatch::new_async(ack_tx),
            permit,
            pending_work_limits,
        );
        Ok(PlannedChild::new(plan, move |pid| {
            StartedChild::initializing(pid, ack_rx, init_timeout)
        }))
    })
}

pub(crate) fn fiber_supervised_factory(
    make_spec: Arc<dyn Fn() -> ProcessSpec<crate::home::Fiber> + Send + Sync>,
    _thread_pool: Arc<ThreadTierPool>,
    scope: VmScopeId,
) -> ChildFactory {
    Arc::new(move || {
        let ProcessSpec {
            registration,
            home,
            link_to_parent,
            trap_exit,
            init_timeout,
            pending_work_limits,
        } = make_spec();
        let link_to_parent = resolve_link_parent(&scope, link_to_parent)?;
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        let plan = sync_spawn_factory(
            home.body,
            registration,
            link_to_parent,
            trap_exit,
            home.stack_bytes
                .unwrap_or(dreamvm_fiber::DEFAULT_STACK_BYTES),
            AckLatch::new_async(ack_tx),
            pending_work_limits,
        )
        .map_err(|error| -> ChildSpawnError { Box::new(error) })?;
        Ok(PlannedChild::new(plan, move |pid| {
            StartedChild::initializing(pid, ack_rx, init_timeout)
        }))
    })
}

pub(crate) fn resolve_link_parent(
    scope: &VmScopeId,
    parent: Option<ProcessHandle>,
) -> Result<Option<ProcessLinkWitness>, SpawnError> {
    parent
        .map(|parent| parent.into_link_witness(scope))
        .transpose()
}

// ---------------------------------------------------------------------------
// The spawn factory (runs on the scheduler thread)
// ---------------------------------------------------------------------------

/// Seat one task or thread bridge in an exact child admission.
fn seat_tier_bridge(
    admission: &mut ChildAdmission<'_>,
    bridge: TaskBridge,
    registration: &Option<Atom>,
    trap_exit: bool,
    native_type: &'static str,
) -> Result<ChildSeat, ChildSpawnError> {
    let mut config = ChildConfig::new(native_type).trap_exit(trap_exit);
    if let Some(name) = registration {
        config = config.registered(name.clone());
    }
    admission.seat_rust_process(bridge, config)
}

/// Build the [`ChildPlan`] for an async-tier spawn: it admits the child,
/// sets flags + links, installs the bridge host, spawns the drive task on the
/// VM's runtime, and returns the pid immediately. The scheduler-thread factory
/// never blocks on initialization. The `latch` (built caller-side) carries the
/// init ack back to the spawner.
pub(crate) fn async_spawn_factory(
    body: AsyncBody,
    registration: Option<Atom>,
    link_to_parent: Option<ProcessLinkWitness>,
    trap_exit: bool,
    latch: AckLatch,
    pending_work_limits: PendingWorkLimits,
) -> ChildPlan {
    let opts = SpawnOpts {
        pending_work_limits,
        ..SpawnOpts::default()
    };
    let plan = ChildPlan::new(
        opts,
        Box::new(move |admission, runtime_receiver| {
            let pending = PendingMessageTracker::new();
            let (inbound_tx, inbound_rx) = unbounded_channel::<PendingMessage<TaskBridgePayload>>();
            let seat = seat_tier_bridge(
                admission,
                TaskBridge {
                    home: TaskBridgeHome::Async(inbound_tx),
                    pending,
                },
                &registration,
                trap_exit,
                "async",
            )?;
            let pid = seat.pid().clone();
            let task_pid = pid.clone();
            let task_latch = latch.clone();
            let service = registration.as_ref().map_or_else(
                || "async process".to_owned(),
                |name| name.as_str().to_owned(),
            );
            // The drive task rides the VM's own runtime (Handle::current() resolves
            // on the entered scheduler thread, exactly as spawn_gen_server relies on).
            tokio::runtime::Handle::current().spawn(async move {
                let Ok(runtime) = runtime_receiver.wait_active().await else {
                    return;
                };
                task_latch.bind_runtime(Arc::clone(&runtime));
                let host_op_tx = RuntimeHostEffects::resident(runtime.resident_effects());
                let resource_owner = runtime
                    .take_resource_owner()
                    .expect("an activated async process retains its resource owner");
                let ctx = AsyncCtx {
                    pid: task_pid.clone(),
                    inbound: inbound_rx,
                    ack: task_latch.clone(),
                    host_op_tx: host_op_tx.clone(),
                    kernel_mask: KernelMask::EMPTY,
                    trap_exit,
                    resource_owner,
                };
                let fut = match std::panic::catch_unwind(AssertUnwindSafe(|| body(ctx))) {
                    Ok(fut) => fut,
                    Err(payload) => {
                        let message =
                            dreamvm_resources::truncate_panic_message(&payload_string(payload))
                                .to_owned();
                        tracing::error!(
                            service,
                            payload = %message,
                            "native tier process factory panicked"
                        );
                        if task_latch.fail_factory(message.clone()) {
                            return;
                        }
                        #[cfg(not(feature = "term-heap-kernel-migration"))]
                        let reason = Some(OffHeapTerm::detach(
                            &dreamvm_resources::rust_panic_reason(&message),
                        ));
                        #[cfg(feature = "term-heap-kernel-migration")]
                        let reason = SelectedNativeExitSource::rust_panic(&message);
                        publish_terminal(reason, &task_latch, &host_op_tx, &task_pid).await;
                        return;
                    }
                };
                drive_async(fut, task_latch, host_op_tx, task_pid, service).await;
            });
            Ok(seat)
        }),
    );
    match link_to_parent {
        Some(witness) => plan.linked_to_exact(witness),
        None => plan,
    }
}

// ---------------------------------------------------------------------------
// The thread tier: a bounded OS-thread pool
// ---------------------------------------------------------------------------

/// Admission control for thread-home processes.
///
/// Each process owns one named OS thread while it runs. A hard permit ceiling
/// prevents unbounded thread creation, and a permit returns to the pool when
/// its process exits. Spawning at capacity returns
/// [`SpawnError::ThreadPoolSaturated`](crate::SpawnError).
pub struct ThreadTierPool {
    permits: Arc<Semaphore>,
    ceiling: usize,
}

/// The default thread-tier ceiling when the embedder names none.
pub const DEFAULT_THREAD_CEILING: usize = 128;

impl ThreadTierPool {
    /// A pool with `ceiling` concurrent thread-tier processes.
    pub fn new(ceiling: usize) -> Arc<Self> {
        Arc::new(Self {
            permits: Arc::new(Semaphore::new(ceiling)),
            ceiling,
        })
    }

    /// Take one permit without blocking, or `None` if the pool is at its
    /// ceiling. The permit is held for the OS thread's whole life and dropped
    /// (returned) when it exits.
    pub(crate) fn try_acquire(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.permits).try_acquire_owned().ok()
    }

    pub(crate) fn ceiling(&self) -> usize {
        self.ceiling
    }
}

/// Build the [`ChildPlan`] for a thread-tier spawn: it admits the child,
/// sets flags + links, installs the bridge host, spawns the named OS thread
/// carrying the pool `permit`, and returns the pid immediately. The thread
/// blocks on its mailbox; on exit it returns the permit (drops it) and pushes
/// the terminating host-op.
pub(crate) fn thread_spawn_factory(
    body: ThreadBody,
    registration: Option<Atom>,
    link_to_parent: Option<ProcessLinkWitness>,
    trap_exit: bool,
    latch: AckLatch,
    permit: OwnedSemaphorePermit,
    pending_work_limits: PendingWorkLimits,
) -> ChildPlan {
    let opts = SpawnOpts {
        pending_work_limits,
        ..SpawnOpts::default()
    };
    let plan = ChildPlan::new(
        opts,
        Box::new(move |admission, runtime_receiver| {
            let pending = PendingMessageTracker::new();
            let (inbound_tx, inbound_rx) =
                std::sync::mpsc::channel::<PendingMessage<TaskBridgePayload>>();
            let seat = seat_tier_bridge(
                admission,
                TaskBridge {
                    home: TaskBridgeHome::Thread(Mutex::new(inbound_tx)),
                    pending,
                },
                &registration,
                trap_exit,
                "thread",
            )?;
            let pid = seat.pid().clone();
            let service = registration.as_ref().map_or_else(
                || "dreamvm-native-thread".to_owned(),
                |name| name.as_str().to_owned(),
            );
            if service.as_bytes().contains(&0) {
                return Err(Box::new(SpawnError::ThreadCreation {
                    source: std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "thread name contains a NUL byte",
                    ),
                }));
            }
            let thread_pid = pid.clone();
            let thread_latch = latch.clone();
            let spawned = std::thread::Builder::new()
                .name(service.clone())
                .spawn(move || {
                    let Ok(runtime) = runtime_receiver.wait_active_blocking() else {
                        drop(permit);
                        return;
                    };
                    thread_latch.bind_runtime(Arc::clone(&runtime));
                    let host_op_tx = RuntimeHostEffects::resident(runtime.resident_effects());
                    let resource_owner = runtime
                        .take_resource_owner()
                        .expect("an activated thread process retains its resource owner");
                    let ctx = ThreadCtx {
                        pid: thread_pid.clone(),
                        inbound: inbound_rx,
                        ack: thread_latch.clone(),
                        host_op_tx: host_op_tx.clone(),
                        kernel_mask: KernelMask::EMPTY,
                        trap_exit,
                        resource_owner,
                    };
                    let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| body(ctx)));
                    // Publish termination only after replacement capacity is
                    // available. Otherwise a supervisor can observe this
                    // process's exit while its thread still holds the permit
                    // and count a spurious saturation as a failed restart.
                    drop(permit);
                    finalize_thread(outcome, &thread_latch, &host_op_tx, &thread_pid, &service);
                });
            if let Err(error) = spawned {
                return Err(Box::new(SpawnError::ThreadCreation { source: error }));
            }
            Ok(seat)
        }),
    );
    match link_to_parent {
        Some(witness) => plan.linked_to_exact(witness),
        None => plan,
    }
}

/// Apply a thread body's outcome (its `catch_unwind` result), mapping a caught
/// panic to the `{rust_panic, Msg}` fault, then applying the same startup
/// terminal fence as [`publish_terminal`].
/// the same init-ack + terminating-host-op contract as the async tier.
fn finalize_thread(
    outcome: std::thread::Result<Result<(), NativeBodyExitSource>>,
    latch: &AckLatch,
    host_op_tx: &RuntimeHostEffects,
    pid: &DreamPid,
    service: &str,
) {
    let mapped = match outcome {
        Ok(Ok(())) => Ok(()),
        Ok(Err(reason)) => Err(TaskFault::Exit(reason)),
        Err(payload) => Err(task_fault_from_panic(payload)),
    };
    let Some(reason) = select_terminal_reason(mapped, latch, service) else {
        return;
    };
    if !latch.wait_startup_ready_blocking() {
        #[cfg(feature = "term-heap-kernel-migration")]
        crate::retire_selected_native_exit_source(reason);
        return;
    }
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let _ = host_op_tx.send(HostOp::TerminateLocal {
        pid: pid.clone(),
        reason,
    });
    #[cfg(feature = "term-heap-kernel-migration")]
    if let Err(source) = host_op_tx.send_selected_native_exit_source(pid.clone(), reason) {
        crate::retire_selected_native_exit_source(source);
    }
}

// ---------------------------------------------------------------------------
// The fiber tier: a VM-owned coroutine stack represented by a pid
// ---------------------------------------------------------------------------

#[cfg(feature = "term-heap-kernel-migration")]
fn contain_selected_fiber_terminal_incident(incident: dreamvm_messaging::SelectedNodeReplyPanic) {
    if let Err(replacement) = std::panic::catch_unwind(AssertUnwindSafe(|| drop(incident))) {
        std::mem::forget(replacement);
    }
}

/// Destination-scoped continuation for one selected fiber exit.
///
/// Body completion constructs this local recipe before
/// [`AckLatch::wait_startup_ready_fiber`]. The coroutine returns it to the
/// scheduler only after `Ready` wins the startup arbiter. If `Closing` wins,
/// the scheduler's contained pending-future retirement drops the recipe and
/// its exact source instead. Preparation therefore happens once, only after
/// return, while the scheduler holds the exact parked process and its complete
/// root inventory.
#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedFiberExitResumeRecipe {
    source: SelectedHostSendSource,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_error::ResumeRecipe for SelectedFiberExitResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let Self { mut source } = *self;
        match source.prepare() {
            SelectedHostSendPreparation::Ready {
                owned,
                plan,
                retirement_incident,
            } => {
                let mut incident = retirement_incident;
                if let Some(payload) = source.retire_with_incident() {
                    contain_selected_fiber_terminal_incident(payload);
                    incident = true;
                }
                let settled =
                    context.raise_owned_terms_build(dreamvm_error::Class::Exit, owned, plan);
                match settled {
                    Ok(disposition) if !incident => Ok(disposition),
                    Ok(_) => Err(dreamvm_error::ResumeFailure::new(
                        dreamvm_error::ResumeFailureKind::Panicked,
                        true,
                    )),
                    Err(failure) => Err(dreamvm_error::ResumeFailure::new(
                        failure.kind(),
                        incident || failure.retirement_incident(),
                    )),
                }
            }
            SelectedHostSendPreparation::Retry => {
                let incident = source.retire_with_incident().is_some_and(|payload| {
                    contain_selected_fiber_terminal_incident(payload);
                    true
                });
                Err(dreamvm_error::ResumeFailure::new(
                    dreamvm_error::ResumeFailureKind::Build,
                    incident,
                ))
            }
            SelectedHostSendPreparation::Fatal { incident } => {
                let mut retirement_incident = incident.is_some();
                if let Some(payload) = incident {
                    contain_selected_fiber_terminal_incident(payload);
                }
                if let Some(payload) = source.retire_with_incident() {
                    contain_selected_fiber_terminal_incident(payload);
                    retirement_incident = true;
                }
                Err(dreamvm_error::ResumeFailure::new(
                    dreamvm_error::ResumeFailureKind::Build,
                    retirement_incident,
                ))
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_fiber_exit_completion(
    source: SelectedNativeExitSource,
) -> dreamvm_error::TrapCompletion {
    dreamvm_error::TrapCompletion::Resume(Box::new(SelectedFiberExitResumeRecipe {
        source: source.into_host_send_source(),
    }))
}

/// Build the [`ChildPlan`] for a fiber (`sync`) spawn.
///
/// The `FiberFuture` is built on the caller thread (wrapping the body's result
/// into the configured fiber terminal and firing the [`AckLatch`] at the right
/// moments), then moved into the `Send` factory. It is first polled and dropped
/// on the scheduler thread, where the pinned-future and `unsafe impl Send`
/// invariants hold. The init handshake mirrors the async tier exactly:
///
/// - the first receive verb fires `InitAck::Ready` (the body reached its
///   receive loop -- `on_init_ack`);
/// - a loop-less body's completion fires `Ready` (the wrapper's `Ok` arm);
/// - a pre-ack `Err` fires `InitFailed` (the wrapper's `Err` arm; idempotent,
///   so a post-ack `Err` is a no-op and reaches links/monitors via the exit);
/// - a pre-ack caught panic fires `InitFailed` before its terminal can resume.
///
/// Fails only if the coroutine stack allocation fails.
pub(crate) fn sync_spawn_factory(
    body: FiberBody,
    registration: Option<Atom>,
    link_to_parent: Option<ProcessLinkWitness>,
    trap_exit: bool,
    stack_bytes: usize,
    latch: AckLatch,
    pending_work_limits: PendingWorkLimits,
) -> Result<ChildPlan, SpawnError> {
    let opts = SpawnOpts {
        pending_work_limits,
        ..SpawnOpts::default()
    };
    let plan = ChildPlan::new(
        opts,
        Box::new(move |admission, mut runtime_receiver| {
            let mut config = ChildConfig::new("fiber").trap_exit(trap_exit);
            if let Some(name) = registration {
                config = config.registered(name);
            }
            let runtime_latch = latch.clone();
            let gated_body: FiberBody = Box::new(move |fiber| {
                let runtime = runtime_receiver
                    .take_if_active()
                    .expect("a fiber body runs only after exact activation");
                runtime_latch.bind_runtime(runtime);
                body(fiber)
            });
            let fiber = prepare_fiber(gated_body, None, stack_bytes, latch)?;
            admission.seat_fiber(fiber, config)
        }),
    );
    Ok(match link_to_parent {
        Some(witness) => plan.linked_to_exact(witness),
        None => plan,
    })
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn prepare_fiber(
    body: FiberBody,
    registration: Option<&Atom>,
    stack_bytes: usize,
    latch: AckLatch,
) -> Result<FiberFuture, SpawnError> {
    if stack_bytes > isize::MAX as usize {
        return Err(SpawnError::FiberStackAllocation {
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "fiber stack size exceeds the platform address range",
            ),
        });
    }
    let service = registration.map_or_else(
        || "fiber process".to_owned(),
        |name| name.as_str().to_owned(),
    );
    let ack_hook = latch.clone();
    let done_latch = latch;
    let build = FiberBuild {
        label: service,
        stack_bytes,
        on_init_ack: Some(Box::new(move || {
            let _ = ack_hook.fire(InitAck::Ready);
        })),
        // The wrapper below catches the complete user body so it can preserve
        // the startup terminal before the FiberFuture publishes completion.
        on_pre_ack_fault: None,
    };
    let fiber = FiberFuture::from_body(build, move |fib: &mut Fiber| -> FiberOutcome {
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| body(fib)));
        let outcome = match outcome {
            Ok(Ok(())) => {
                // Completion acks init if no receive verb did (a loop-less body).
                let _ = done_latch.fire(InitAck::Ready);
                Ok(normal_result_term())
            }
            Ok(Err(reason)) => {
                // Pre-ack Err -> typed InitFailed (idempotent: a no-op if a
                // receive verb already acked, i.e. a post-ack Err); the abnormal
                // exit reaches links/monitors via the FiberOutcome::Err.
                let reason = exit_reason_to_owned(reason);
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _ = done_latch.fail_initialization(reason.clone());
                #[cfg(feature = "term-heap-kernel-migration")]
                let _ = done_latch.fail_fiber_initialization(reason.clone());
                exit_outcome(reason.into_raw())
            }
            Err(payload) => {
                let message =
                    dreamvm_resources::truncate_panic_message(&payload_string(payload)).to_owned();
                tracing::error!(
                    payload = %message,
                    "native fiber panicked; exiting {{rust_panic, Msg}}"
                );
                let reason = OwnedTerm::from_raw(&dreamvm_resources::rust_panic_reason(&message));
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let _ = done_latch.fail_initialization(reason.clone());
                #[cfg(feature = "term-heap-kernel-migration")]
                let _ = done_latch.fail_fiber_initialization(reason.clone());
                exit_outcome(reason.into_raw())
            }
        };
        // A false return happens only on the one destructor resume after exact
        // owner cleanup selected Closing. Returning then unwinds the destroyed
        // coroutine; it does not publish a competing ordinary resident exit.
        let _ = done_latch.wait_startup_ready_fiber(fib);
        outcome
    })
    .map_err(|source| SpawnError::FiberStackAllocation { source })?;
    Ok(fiber)
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) fn prepare_fiber(
    body: FiberBody,
    registration: Option<&Atom>,
    stack_bytes: usize,
    latch: AckLatch,
) -> Result<FiberFuture, SpawnError> {
    if stack_bytes > isize::MAX as usize {
        return Err(SpawnError::FiberStackAllocation {
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "fiber stack size exceeds the platform address range",
            ),
        });
    }
    let service = registration.map_or_else(
        || "fiber process".to_owned(),
        |name| name.as_str().to_owned(),
    );
    let ack_hook = latch.clone();
    let done_latch = latch;
    let build = FiberBuild {
        label: service,
        stack_bytes,
        on_init_ack: Some(Box::new(move || {
            let _ = ack_hook.fire(InitAck::Ready);
        })),
        // User body panics are caught below so their exact startup source can
        // pass through the same arbiter as an explicit `Err`.
        on_pre_ack_fault: None,
    };
    let fiber = FiberFuture::from_body(build, move |fib: &mut Fiber| {
        let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| body(fib)));
        let completion = match outcome {
            Ok(Ok(())) => {
                let _ = done_latch.fire(InitAck::Ready);
                dreamvm_fiber::selected_normal_completion()
            }
            Ok(Err(source)) => match done_latch.fail_initialization(source) {
                Ok(()) => dreamvm_fiber::selected_normal_completion(),
                Err(source) => selected_fiber_exit_completion(source),
            },
            Err(payload) => {
                let message =
                    dreamvm_resources::truncate_panic_message(&payload_string(payload)).to_owned();
                tracing::error!(
                    payload = %message,
                    "native fiber panicked; exiting {{rust_panic, Msg}}"
                );
                let source = SelectedNativeExitSource::rust_panic(&message);
                match done_latch.fail_initialization(source) {
                    Ok(()) => dreamvm_fiber::selected_normal_completion(),
                    Err(source) => selected_fiber_exit_completion(source),
                }
            }
        };
        // A false return happens only on the one destructor resume after exact
        // owner cleanup selected Closing. Its placeholder is never published.
        let _ = done_latch.wait_startup_ready_fiber(fib);
        completion
    })
    .map_err(|source| SpawnError::FiberStackAllocation { source })?;
    Ok(fiber)
}
