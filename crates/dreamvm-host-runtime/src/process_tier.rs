//! Native processes backed by Tokio tasks, OS threads, or stackful fibers.
//!
//! Each process has an ordinary pid and mailbox. Async receive consumes resident
//! mail on demand; thread receive waits for that same resident owner. The process answers
//! calls through its context, which retains its pid and scheduler-owned effect
//! lane.
//!
//! Spawning uses a separate initialization acknowledgement so the scheduler
//! never waits for code which it must itself drive. The body acknowledges by
//! calling `ready`, reaching its first receive, probe or apply, or returning. Errors and
//! panics before that point are reported as initialization failures.
//!
//! # Exit behavior
//!
//! `Ok(())` exits normally, `Err(reason)` uses that reason, and a panic exits
//! with `{rust_panic, Message}`. A process trapping exits receives
//! [`Delivery::Exit`](dreamvm_messaging::Delivery::Exit). Otherwise the VM
//! closes its receive endpoint and the body should return promptly. `trap_exit` defaults
//! to `false`.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
#[cfg(test)]
use std::sync::mpsc::Receiver as StdReceiver;
use std::sync::mpsc::Sender as StdSender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_fiber::{Fiber, FiberBuild, FiberFuture};

use crate::RuntimeHostEffects;
use crate::node::{ProcessHandle, SpawnError, VmScopeId};

use dreamvm_messaging::SelectedDeliveryProgress;
use dreamvm_messaging::{
    Delivery, Dest, IntoDest, KernelMask, ProcessEffectError, ProcessMonitor, ReplyTo, Sig,
    classify_scoped,
};

use dreamvm_nif::OwnedDecodeCapacityRequest;

use dreamvm_nif::{Decode, Encode, OwnedTerm};
#[cfg(test)]
use dreamvm_node_substrate::HostOpSender;
use dreamvm_node_substrate::{
    HostMonitorTarget, HostOp, ProcessEffectAck, ProcessEffectOutcome, SendDest,
};

use dreamvm_node_substrate::{
    SelectedHostSendPreparation, SelectedHostSendSource, SelectedNativeExitSource,
};

use dreamvm_process::{PendingWorkLimits, SpawnOpts};
use dreamvm_resources::ResourceOwner;
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{
    ChildAdmission, ChildConfig, ChildPlan, ChildSeat, ChildSpawnError, ProcessLinkWitness,
};

use dreamvm_term::OwnedTermRoleSelectionRejection;
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef, next_ref_counter, ref_counter_words};

use erly_symbols::{Atom, NodeName};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::gen_supervisor_host::{ChildFactory, PlannedChild, StartedChild};
mod mailbox;
use mailbox::drive_selected_task_bridge_delivery;
pub(crate) use mailbox::{NativeMailbox, NativeServiceMessage, TaskBridge};
mod home_effects;
pub use home_effects::ProcessScopeError;
use home_effects::{TimerArmCancellationGuard, reply_from_process_home, send_from_process_home};
pub(crate) use home_effects::{
    duration_to_relative_ms, fresh_process_ref, timer_dest_to_selected, with_external_process,
};
mod async_ctx;
pub use async_ctx::AsyncCtx;
mod thread_ctx;
pub use thread_ctx::ThreadCtx;
mod spawn;
use spawn::raise_process_home_self_exit;
pub use spawn::{DEFAULT_THREAD_CEILING, ProcessSpec, ThreadTierPool};
pub(crate) use spawn::{
    async_spawn_factory, async_supervised_factory, fiber_supervised_factory, resolve_link_parent,
    sync_spawn_factory, thread_spawn_factory, thread_supervised_factory,
};

/// A selected async body returns one rootless scheduler-buildable terminal.
pub(crate) type AsyncBody = Box<
    dyn FnOnce(
            AsyncCtx,
        )
            -> Pin<Box<dyn Future<Output = Result<(), SelectedNativeExitSource>> + Send>>
        + Send,
>;

/// A selected thread body returns one rootless scheduler-buildable terminal.
pub(crate) type ThreadBody =
    Box<dyn FnOnce(ThreadCtx) -> Result<(), SelectedNativeExitSource> + Send>;

/// A selected fiber body returns one rootless scheduler-buildable terminal.
pub(crate) type FiberBody =
    Box<dyn for<'y> FnOnce(&mut Fiber<'y>) -> Result<(), SelectedNativeExitSource> + Send>;

// ---------------------------------------------------------------------------
// The init handshake
// ---------------------------------------------------------------------------

/// The initialization acknowledgement a tier body sends its spawner.
pub(crate) enum InitAck {
    /// Init succeeded: the body reached its first receive or apply, called `ready`, or
    /// completed. The spawner returns the pid.
    Ready,
    /// The body raised (or panicked) BEFORE acking init: a typed init failure,
    /// distinguished from a running child that crashed (`proc_lib`'s
    /// init-failure-vs-crash distinction). `reason` is the exact BEAM reason.
    Failed {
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

const TASK_BRIDGE_DELIVERY_WORK_BUDGET: usize = 64;

pub(crate) fn retire_native_home_value<T>(value: T) {
    let Some(incident) = std::panic::catch_unwind(AssertUnwindSafe(|| drop(value))).err() else {
        return;
    };
    if let Err(replacement) = std::panic::catch_unwind(AssertUnwindSafe(|| drop(incident))) {
        std::mem::forget(replacement);
    }
}

fn retire_selected_task_bridge_payload(source: OwnedTerm) {
    retire_native_home_value(source);
}

// The external call owns these sources even before its first poll or startup
// readiness. Cancellation retires known fields independently, without encoding.
struct BorrowedCallSources<D, R> {
    destination: Option<D>,
    request: Option<R>,
}
impl<D, R> BorrowedCallSources<D, R> {
    fn into_parts(mut self) -> (D, R) {
        (
            self.destination
                .take()
                .expect("one original call destination"),
            self.request.take().expect("one original call request"),
        )
    }
}
impl<D, R> Drop for BorrowedCallSources<D, R> {
    fn drop(&mut self) {
        retire_native_home_value(self.destination.take());
        retire_native_home_value(self.request.take());
    }
}

// Ordinary gen_server:call/3 arguments. Destinations use normal BEAM values,
// including {via, Module, Name}; the gen path owns their resolution.
struct ProcessCallArguments<D, R> {
    destination: D,
    request: R,
    timeout_millis: u128,
}

impl<D: Encode, R: Encode> Encode for ProcessCallArguments<D, R> {
    fn selected_owned_role_count(&self) -> usize {
        self.destination
            .selected_owned_role_count()
            .saturating_add(self.request.selected_owned_role_count())
    }

    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let destination = self.destination.encode_selected(context)?;
        let request = self.request.encode_selected(context)?;
        let timeout = match u64::try_from(self.timeout_millis) {
            Ok(millis) => context.unsigned(millis)?,
            Err(_) => self.timeout_millis.encode_selected(context)?,
        };
        let nil = context.nil()?;
        let tail = context.cons(timeout, nil)?;
        let tail = context.cons(request, tail)?;
        context.cons(destination, tail)
    }
}

impl<D: Encode, R: Encode> dreamvm_nif::imports::ProcessImportArguments
    for ProcessCallArguments<D, R>
{
    fn retire(self) -> std::thread::Result<()> {
        let Self {
            destination,
            request,
            timeout_millis: _,
        } = self;
        let mut incident = None;
        for retirement in [
            std::panic::catch_unwind(AssertUnwindSafe(|| drop(destination))),
            std::panic::catch_unwind(AssertUnwindSafe(|| drop(request))),
        ] {
            retain_process_argument_incident(&mut incident, retirement);
        }
        match incident {
            Some(incident) => Err(incident),
            None => Ok(()),
        }
    }
}

fn retain_process_argument_incident(
    first: &mut Option<Box<dyn std::any::Any + Send>>,
    retirement: std::thread::Result<()>,
) {
    if let Err(incident) = retirement {
        if first.is_none() {
            *first = Some(incident);
        } else {
            retire_native_home_value(incident);
        }
    }
}

/// Seal under the original VM identity before any execution lease or await.
/// Original sources and fresh roles retire independently on every refusal.
pub(crate) fn prepare_original_process_arguments<
    A: dreamvm_nif::imports::ProcessImportArguments,
>(
    effects: &RuntimeHostEffects,
    mailbox: Option<&NativeMailbox>,
    pid: &DreamPid,
    source: A,
) -> Result<dreamvm_nif::SelectedEncodeRecipeTransfer, dreamvm_messaging::ProcessApplyError> {
    use dreamvm_messaging::ProcessApplyError as Failure;
    let Some(mailbox) = mailbox.filter(|mailbox| mailbox.ensure_live().is_ok()) else {
        let retired = std::panic::catch_unwind(AssertUnwindSafe(|| source.retire()));
        retire_native_home_value(retired);
        return Err(Failure::Closed);
    };
    #[cfg(feature = "beam")]
    let domain = Some(effects.identity_domain());
    #[cfg(not(feature = "beam"))]
    let domain = None;
    use dreamvm_nif::imports::ProcessImportPreparationError as Preparation;
    match dreamvm_nif::imports::prepare_process_import_arguments(source, domain) {
        Ok(recipe) => Ok(recipe),
        Err(Preparation::Unavailable) => Err(Failure::Unavailable),
        Err(Preparation::Arguments) => Err(Failure::Arguments),
        Err(Preparation::Resources) => Err(Failure::Resources),
        Err(Preparation::Incident(incident)) => {
            mailbox.close();
            if let Err(source) = effects.send_selected_native_exit_source(
                pid.clone(),
                SelectedNativeExitSource::system_limit(),
            ) {
                crate::retire_selected_native_exit_source(source);
            }
            retire_native_home_value(incident);
            Err(Failure::Closed)
        }
    }
}

// Caller-side custody while the existing readiness receipt is outstanding.
pub(crate) struct PendingProcessApply {
    target: Option<dreamvm_messaging::ProcessApplyTarget>,
    arguments: Option<dreamvm_node_substrate::ProcessApplyArguments>,
}

impl PendingProcessApply {
    pub(crate) fn new(
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
    ) -> Self {
        Self {
            target: Some(target),
            arguments: Some(arguments),
        }
    }

    pub(crate) fn into_parts(
        mut self,
    ) -> (
        dreamvm_messaging::ProcessApplyTarget,
        dreamvm_node_substrate::ProcessApplyArguments,
    ) {
        (
            self.target.take().expect("one original apply target"),
            self.arguments.take().expect("one original argument owner"),
        )
    }
}

impl Drop for PendingProcessApply {
    fn drop(&mut self) {
        if let Some(target) = self.target.take() {
            retire_native_home_value(target);
        }
        if let Some(arguments) = self.arguments.take() {
            retire_process_apply_arguments(arguments);
        }
    }
}

// Retire each known owner independently after publication has been refused.
pub(crate) fn retire_process_apply_arguments(
    arguments: dreamvm_node_substrate::ProcessApplyArguments,
) {
    use dreamvm_node_substrate::ProcessApplyArguments;
    match arguments {
        ProcessApplyArguments::Owned(roles) => {
            for role in roles {
                retire_native_home_value(role);
            }
        }
        ProcessApplyArguments::Encoded { source, .. } => retire_native_home_value(source),
        ProcessApplyArguments::Prepared { recipe, .. } => {
            drop(dreamvm_nif::imports::PreparedProcessImport::new(*recipe));
        }
    }
}

// Borrowed inputs end here; only the original recipe crosses suspension.
pub(crate) fn prepare_process_call_arguments<D: Encode, R: Encode>(
    effects: &RuntimeHostEffects,
    mailbox: &NativeMailbox,
    pid: &DreamPid,
    destination: D,
    request: R,
    timeout: Duration,
) -> Result<dreamvm_node_substrate::ProcessApplyArguments, crate::CallError> {
    let recipe = prepare_original_process_arguments(
        effects,
        Some(mailbox),
        pid,
        ProcessCallArguments {
            destination,
            request,
            timeout_millis: timeout.as_millis(),
        },
    )
    .map_err(crate::CallError::Apply)?;
    Ok(dreamvm_node_substrate::ProcessApplyArguments::Prepared {
        arity: 3,
        recipe: Box::new(recipe),
    })
}

pub(crate) fn process_import_target(
    registration: &dreamvm_nif::imports::BeamImportRegistration,
) -> dreamvm_messaging::ProcessApplyTarget {
    dreamvm_messaging::ProcessApplyTarget::Mfa {
        module: erly_symbols::Atom::known(registration.module),
        function: erly_symbols::Atom::known(registration.function),
    }
}

pub(crate) fn process_import_arguments(
    registration: &dreamvm_nif::imports::BeamImportRegistration,
    recipe: dreamvm_nif::SelectedEncodeRecipeTransfer,
) -> dreamvm_node_substrate::ProcessApplyArguments {
    dreamvm_node_substrate::ProcessApplyArguments::Prepared {
        arity: registration.arity as usize,
        recipe: Box::new(recipe),
    }
}

pub(crate) use dreamvm_messaging::process_import_failure;

pub(crate) fn process_call_arguments<D: Encode + Send + 'static, R: Encode + Send + 'static>(
    destination: D,
    request: R,
    timeout: Duration,
) -> dreamvm_node_substrate::ProcessApplyArguments {
    dreamvm_node_substrate::ProcessApplyArguments::Encoded {
        arity: 3,
        source: dreamvm_nif::SelectedEncodeSource::from_owned(ProcessCallArguments {
            destination,
            request,
            timeout_millis: timeout.as_millis(),
        }),
    }
}

pub(crate) fn process_call_target() -> dreamvm_messaging::ProcessApplyTarget {
    dreamvm_messaging::ProcessApplyTarget::Mfa {
        module: Atom::known("gen_server"),
        function: Atom::known("call"),
    }
}

pub(crate) fn decode_service_init_delivery<T: Decode>(
    source: OwnedTerm,
    reply_scope: &dreamvm_messaging::ReplyScope,
) -> Delivery<T> {
    drive_selected_task_bridge_delivery(source, KernelMask::EMPTY, reply_scope)
}

#[cfg(test)]
mod async_effect_cancellation_tests;

/// Why an async or thread process receive deadline returned no message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvTimeout {
    /// The deadline elapsed with the mailbox empty.
    Timeout,
    /// The process or its execution context closed. The body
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

/// Why the resident owner's mailbox probe returned no delivery.
///
/// Async probes await the owner; thread probes block their admitted thread
/// for that roundtrip. Neither waits for a later arrival.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryRecvError {
    /// No message is eligible at the owner cutoff. A later send may add one.
    Empty,
    /// The process or its execution context closed. Return promptly.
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

// ---------------------------------------------------------------------------
// The async drive + finalize
// ---------------------------------------------------------------------------

type NativeBodyExitSource = SelectedNativeExitSource;

/// Render a caught panic payload to a `String` (mirrors `supervise::payload_string`).
pub(crate) fn payload_string(payload: Box<dyn std::any::Any + Send>) -> String {
    let message = if let Some(value) = payload.downcast_ref::<&str>() {
        (*value).to_owned()
    } else if let Some(value) = payload.downcast_ref::<String>() {
        value.clone()
    } else {
        "<non-string panic payload>".to_owned()
    };
    retire_native_home_value(payload);
    message
}

// ---------------------------------------------------------------------------
// The spec
// ---------------------------------------------------------------------------
