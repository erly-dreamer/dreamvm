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
                retire_native_home_value((failure.paths, draft, scope));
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

#[cfg(feature = "beam")]
struct ProcessApplyCancellation {
    mailbox: Arc<NativeMailbox>,
    effects: RuntimeHostEffects,
    pid: DreamPid,
    generation: u64,
    armed: bool,
}

#[cfg(feature = "beam")]
impl Drop for ProcessApplyCancellation {
    fn drop(&mut self) {
        if self.armed {
            self.mailbox.close();
            let _ = self.effects.send(HostOp::CancelProcessApply {
                pid: self.pid.clone(),
                generation: self.generation,
            });
        }
    }
}

/// One receive intent and one independently owned completion. Unread values
/// never enter this endpoint; they remain in the resident inbox.
#[derive(Default)]
pub(crate) struct NativeMailbox {
    state: Mutex<NativeMailboxState>,
}

#[derive(Default)]
struct NativeMailboxState {
    generation: u64,
    request: Option<NativeReceiveRequest>,
    closed: bool,
    scope_waker: Option<std::task::Waker>,
    owner_prompt: Option<NativeOwnerPrompt>,
}

/// The actual outstanding owner prompt, acknowledged only by endpoint service.
/// Its private receiver is inspected with `try_recv`, never polled or awaited.
struct NativeOwnerPrompt {
    ack: ProcessEffectAck,
    receive: tokio::sync::oneshot::Receiver<Result<ProcessEffectOutcome, ProcessEffectError>>,
}

#[derive(Clone, Copy)]
enum NativeReceivePurpose {
    Message,
    Service,
    System,
    SysMetadata,
}

pub(crate) enum NativeServiceMessage {
    Message(OwnedTerm),
    ParentExit(OwnedTerm),
}

enum NativeReceiveReply {
    Message(OwnedTerm),
    ParentExit(OwnedTerm),
    SysMetadata(dreamvm_process::ResidentNativeSysMetadata),
}
impl NativeReceiveReply {
    fn into_message(self) -> OwnedTerm {
        match self {
            Self::Message(message) => message,
            Self::SysMetadata(_) | Self::ParentExit(_) => {
                unreachable!("message receive retains its original purpose")
            }
        }
    }
}

struct NativeReceiveRequest {
    generation: u64,
    purpose: NativeReceivePurpose,
    deadline: Option<std::time::Instant>,
    probe: bool,
    claimed: bool,
    result: Option<Result<NativeReceiveReply, RecvTimeout>>,
    waker: Option<std::task::Waker>,
}

struct NativeReceiveGuard {
    mailbox: Arc<NativeMailbox>,
    effects: RuntimeHostEffects,
    generation: u64,
}

impl Drop for NativeReceiveGuard {
    fn drop(&mut self) {
        let retired = {
            let mut state = self
                .mailbox
                .state
                .lock()
                .expect("native receive endpoint poisoned");
            if state
                .request
                .as_ref()
                .is_some_and(|request| request.generation == self.generation)
            {
                state.request.take()
            } else {
                None
            }
        };
        // Owned delivery retirement and arbitrary resource destructors run
        // outside the endpoint lock. Owner service cancels source preparation.
        retire_native_home_value(retired);
        self.mailbox.prompt_owner(&self.effects);
    }
}

impl NativeMailbox {
    fn prompt_owner(&self, effects: &RuntimeHostEffects) {
        let (retired, accepted) = {
            let mut state = self.state.lock().expect("native receive endpoint poisoned");
            if state.closed {
                return;
            }
            if let Some(prompt) = state.owner_prompt.as_mut()
                && matches!(
                    prompt.receive.try_recv(),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty)
                )
            {
                return;
            }
            let (ack, receive) = ProcessEffectAck::channel();
            let retired = state
                .owner_prompt
                .replace(NativeOwnerPrompt { ack, receive });
            // Publish while holding the endpoint lock: owner entry cannot
            // acknowledge this receipt before its prompt has been enqueued.
            (retired, effects.wake_scheduler())
        };
        retire_native_home_value(retired);
        if !accepted {
            self.close();
        }
    }

    pub(crate) fn ensure_live(&self) -> Result<(), ProcessEffectError> {
        if self.state.lock().expect("native context poisoned").closed {
            return Err(ProcessEffectError::ProcessGone);
        }
        Ok(())
    }

    pub(crate) async fn receive(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
    ) -> Result<OwnedTerm, RecvTimeout> {
        self.receive_selected(effects, timeout, probe, NativeReceivePurpose::Message)
            .await
            .map(NativeReceiveReply::into_message)
    }

    pub(crate) async fn receive_service(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
        suspended: bool,
    ) -> Result<NativeServiceMessage, RecvTimeout> {
        let purpose = if suspended {
            NativeReceivePurpose::System
        } else {
            NativeReceivePurpose::Service
        };
        match self
            .receive_selected(effects, timeout, probe, purpose)
            .await?
        {
            NativeReceiveReply::Message(message) => Ok(NativeServiceMessage::Message(message)),
            NativeReceiveReply::ParentExit(message) => {
                Ok(NativeServiceMessage::ParentExit(message))
            }
            NativeReceiveReply::SysMetadata(_) => {
                unreachable!("service receive retains its original purpose")
            }
        }
    }

    pub(crate) async fn sys_metadata(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
    ) -> Result<dreamvm_process::ResidentNativeSysMetadata, RecvTimeout> {
        match self
            .receive_selected(effects, None, false, NativeReceivePurpose::SysMetadata)
            .await?
        {
            NativeReceiveReply::SysMetadata(metadata) => Ok(metadata),
            NativeReceiveReply::Message(_) | NativeReceiveReply::ParentExit(_) => {
                unreachable!("metadata retains its original endpoint purpose")
            }
        }
    }

    async fn receive_selected(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
        purpose: NativeReceivePurpose,
    ) -> Result<NativeReceiveReply, RecvTimeout> {
        let (_guard, deadline) = self.begin_receive(effects, timeout, probe, purpose)?;
        self.prompt_owner(effects);
        // The timer only prompts the resident owner. It cannot select timeout
        // against mail or a candidate already undergoing bounded detachment.
        let mut timer =
            deadline.map(|deadline| Box::pin(tokio::time::sleep_until(deadline.into())));
        std::future::poll_fn(|context| {
            if let Some(sleep) = timer.as_mut()
                && sleep.as_mut().poll(context).is_ready()
            {
                self.prompt_owner(effects);
                timer = None;
            }
            let mut state = self.state.lock().expect("native receive endpoint poisoned");
            let closed = state.closed;
            let request = state
                .request
                .as_mut()
                .expect("an active receive retains its intent");
            if let Some(result) = request.result.take() {
                return std::task::Poll::Ready(result);
            }
            if closed {
                return std::task::Poll::Ready(Err(RecvTimeout::Closed));
            }
            request.waker = Some(context.waker().clone());
            std::task::Poll::Pending
        })
        .await
    }

    pub(crate) async fn apply(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        pid: &DreamPid,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> dreamvm_messaging::ProcessApplyResult {
        #[cfg(feature = "beam")]
        {
            let (receive, mut cancellation) =
                self.dispatch_apply(effects, pid, target, arguments, caught)?;
            let result = receive
                .await
                .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
            cancellation.armed = false;
            result
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = (effects, pid, caught);
            retire_native_home_value((target, arguments));
            self.ensure_live()
                .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
            Err(dreamvm_messaging::ProcessApplyError::Unavailable)
        }
    }

    #[cfg(feature = "beam")]
    fn apply_blocking(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        pid: &DreamPid,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> dreamvm_messaging::ProcessApplyResult {
        let (receive, mut cancellation) =
            self.dispatch_apply(effects, pid, target, arguments, caught)?;
        let result = receive
            .blocking_recv()
            .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
        cancellation.armed = false;
        result
    }

    fn begin_receive(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
        purpose: NativeReceivePurpose,
    ) -> Result<(NativeReceiveGuard, Option<std::time::Instant>), RecvTimeout> {
        let (generation, deadline) = {
            let mut state = self.state.lock().expect("native receive endpoint poisoned");
            if state.closed {
                return Err(RecvTimeout::Closed);
            }
            assert!(
                state.request.is_none(),
                "a process context owns one receive intent"
            );
            state.generation = state
                .generation
                .checked_add(1)
                .expect("native receive generation exhausted");
            let generation = state.generation;
            let deadline =
                timeout.and_then(|duration| std::time::Instant::now().checked_add(duration));
            state.request = Some(NativeReceiveRequest {
                generation,
                purpose,
                deadline,
                probe,
                claimed: false,
                result: None,
                waker: None,
            });
            (generation, deadline)
        };
        let guard = NativeReceiveGuard {
            mailbox: Arc::clone(self),
            effects: effects.clone(),
            generation,
        };
        Ok((guard, deadline))
    }

    fn receive_blocking(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        timeout: Option<Duration>,
        probe: bool,
    ) -> Result<OwnedTerm, RecvTimeout> {
        let (_guard, mut deadline) =
            self.begin_receive(effects, timeout, probe, NativeReceivePurpose::Message)?;
        let waker =
            std::task::Waker::from(Arc::new(crate::node::ThreadWake(std::thread::current())));
        self.prompt_owner(effects);
        loop {
            {
                let mut state = self.state.lock().expect("native receive endpoint poisoned");
                let closed = state.closed;
                let request = state
                    .request
                    .as_mut()
                    .expect("an active receive retains its intent");
                if let Some(result) = request.result.take() {
                    return result.map(NativeReceiveReply::into_message);
                }
                if closed {
                    return Err(RecvTimeout::Closed);
                }
                request.waker = Some(waker.clone());
            }
            if let Some(cutoff) = deadline {
                let remaining = cutoff.saturating_duration_since(std::time::Instant::now());
                if !remaining.is_zero() {
                    std::thread::park_timeout(remaining);
                    continue;
                }
                // Only the resident owner chooses timeout. Prompt it once,
                // then wait for its answer or closure without polling.
                self.prompt_owner(effects);
                deadline = None;
            }
            std::thread::park();
        }
    }

    #[cfg(feature = "beam")]
    fn dispatch_apply(
        self: &Arc<Self>,
        effects: &RuntimeHostEffects,
        pid: &DreamPid,
        target: dreamvm_node_substrate::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> Result<
        (
            tokio::sync::oneshot::Receiver<dreamvm_node_substrate::ProcessApplyResult>,
            ProcessApplyCancellation,
        ),
        dreamvm_node_substrate::ProcessApplyError,
    > {
        let pending = PendingProcessApply::new(target, arguments);
        let generation = {
            let mut state = self.state.lock().expect("native context poisoned");
            if state.closed {
                return Err(dreamvm_node_substrate::ProcessApplyError::Closed);
            }
            assert!(
                state.request.is_none(),
                "apply borrows one exclusive process context"
            );
            state.generation = state
                .generation
                .checked_add(1)
                .expect("process operation generation exhausted");
            state.generation
        };
        let (target, arguments) = pending.into_parts();
        let (ack, receive) = dreamvm_node_substrate::ProcessApplyAck::channel();
        effects
            .send(HostOp::ApplyInProcess {
                pid: pid.clone(),
                request: dreamvm_node_substrate::ProcessApplyRequest {
                    generation,
                    target,
                    arguments,
                    caught,
                    ack,
                },
            })
            .map_err(|_| dreamvm_node_substrate::ProcessApplyError::Closed)?;
        let cancellation = ProcessApplyCancellation {
            mailbox: Arc::clone(self),
            effects: effects.clone(),
            pid: pid.clone(),
            generation,
            armed: true,
        };
        Ok((receive, cancellation))
    }

    async fn scope_closed(&self) {
        std::future::poll_fn(|context| {
            let waker = context.waker().clone();
            let (poll, retired) = {
                let mut state = self.state.lock().expect("native receive endpoint poisoned");
                if state.closed {
                    (std::task::Poll::Ready(()), Some(waker))
                } else {
                    (std::task::Poll::Pending, state.scope_waker.replace(waker))
                }
            };
            retire_native_home_value(retired);
            poll
        })
        .await;
    }

    pub(crate) fn close(&self) {
        let (receive, scope, prompt) = {
            let mut state = self.state.lock().expect("native receive endpoint poisoned");
            state.closed = true;
            let receive = state
                .request
                .as_mut()
                .and_then(|request| request.waker.take());
            (receive, state.scope_waker.take(), state.owner_prompt.take())
        };
        retire_native_home_value(prompt);
        for waker in [receive, scope].into_iter().flatten() {
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| waker.wake()));
            if let Err(incident) = outcome {
                retire_native_home_value(incident);
            }
        }
    }
}

/// One resident receive owner shared by native Rust execution homes.
pub(crate) struct TaskBridge {
    mailbox: Arc<NativeMailbox>,
    selected: Option<(u64, dreamvm_process::ResidentNativeMessageKind)>,
    preparing: Option<u64>,
}

impl TaskBridge {
    pub(crate) fn new(mailbox: Arc<NativeMailbox>) -> Self {
        Self {
            mailbox,
            selected: None,
            preparing: None,
        }
    }
}

impl RustProcess for TaskBridge {
    fn take_message_owned(
        &mut self,
        residents: &mut dreamvm_process::ResidentOps<'_>,
        pid: &DreamPid,
    ) -> Result<
        Option<(OwnedTerm, Option<dreamvm_process::OwnedSeqTraceToken>)>,
        dreamvm_process::ResidentNativeMailboxTakeFailure,
    > {
        let Self {
            mailbox,
            selected,
            preparing,
        } = self;
        let mut state = mailbox
            .state
            .lock()
            .expect("native receive endpoint poisoned");
        if let Some(prompt) = state.owner_prompt.as_ref() {
            // Complete before inspecting current intent. The private receiver
            // has no registered waker, so this cannot run user code under the
            // endpoint lock. A subsequent producer must publish a fresh prompt.
            prompt.ack.complete(Ok(ProcessEffectOutcome::Done));
        }
        let generation = state.request.as_ref().map(|request| request.generation);
        if preparing.is_some() && *preparing != generation {
            drop(state);
            residents.cancel_native_mailbox_receive(pid);
            *preparing = None;
            // The prompt which published a replacement intent may have been
            // consumed by this cleanup turn. Recheck it now instead of waiting
            // for an idle polling backstop.
            state = mailbox
                .state
                .lock()
                .expect("native receive endpoint poisoned");
        }
        let Some(request) = state.request.as_mut() else {
            return Ok(None);
        };
        if request.result.is_some() || selected.is_some() {
            return Ok(None);
        }
        let mut message_kind = dreamvm_process::ResidentNativeMessageKind::Message;
        let taken = match request.purpose {
            NativeReceivePurpose::Service | NativeReceivePurpose::System => residents
                .take_native_service_message_owned(
                    pid,
                    matches!(request.purpose, NativeReceivePurpose::System),
                )
                .map(|message| {
                    message.map(|(source, token, kind)| {
                        message_kind = kind;
                        (source, token)
                    })
                }),
            NativeReceivePurpose::Message => {
                dreamvm_rust_process::take_native_message_with_residents(residents, pid)
            }
            NativeReceivePurpose::SysMetadata => {
                match residents.take_native_sys_metadata_owned(pid) {
                    Ok(Some(metadata)) => {
                        *preparing = None;
                        request.result = Some(Ok(NativeReceiveReply::SysMetadata(metadata)));
                        let waker = request.waker.take();
                        drop(state);
                        if let Some(waker) = waker {
                            waker.wake();
                        }
                        return Ok(None);
                    }
                    Ok(None) => Ok(None),
                    Err(failure) => Err(failure),
                }
            }
        };
        match &taken {
            Ok(Some(_)) => {
                *selected = Some((request.generation, message_kind));
                *preparing = None;
            }
            Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. }) => {
                request.claimed = true;
                *preparing = Some(request.generation);
            }
            Ok(None)
                if !request.claimed
                    && (request.probe
                        || request
                            .deadline
                            .is_some_and(|deadline| std::time::Instant::now() >= deadline)) =>
            {
                request.result = Some(Err(RecvTimeout::Timeout));
                let waker = request.waker.take();
                drop(state);
                if let Some(waker) = waker {
                    waker.wake();
                }
                return Ok(None);
            }
            _ => {}
        }
        taken
    }

    fn handle_message_owned(&mut self, source: OwnedTerm) -> Vec<OwnedTerm> {
        let (retired, waker) = {
            let mut state = self
                .mailbox
                .state
                .lock()
                .expect("native receive endpoint poisoned");
            let selected = self.selected.take();
            match state.request.as_mut().filter(|request| {
                Some(request.generation) == selected.map(|(generation, _)| generation)
            }) {
                Some(request) => {
                    let (_, kind) = selected
                        .expect("the original selected message retains its generation and kind");
                    request.result = Some(Ok(match kind {
                        dreamvm_process::ResidentNativeMessageKind::Message => {
                            NativeReceiveReply::Message(source)
                        }
                        dreamvm_process::ResidentNativeMessageKind::ParentExit => {
                            NativeReceiveReply::ParentExit(source)
                        }
                    }));
                    (None, request.waker.take())
                }
                None => (Some(source), None),
            }
        };
        if let Some(source) = retired {
            retire_selected_task_bridge_payload(source);
        }
        if let Some(waker) = waker {
            waker.wake();
        }
        Vec::new()
    }
}

impl Drop for TaskBridge {
    fn drop(&mut self) {
        self.mailbox.close();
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

    subject: DreamPid,
    reference: Option<DreamRef>,
}

impl TimerArmCancellationGuard {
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
mod async_effect_cancellation_tests;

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

    {
        let source = SelectedHostSendSource::from_typed(msg);
        host_op_tx
            .send_selected_host_source(from.clone(), dest, source)
            .map_err(|source| {
                crate::retire_selected_host_send_source(source);
                ProcessEffectError::VmStopped
            })
    }
}

fn reply_from_process_home<T>(
    from: &DreamPid,
    host_op_tx: &RuntimeHostEffects,
    reply_to: ReplyTo,
    value: T,
) -> Result<(), ProcessEffectError>
where
    T: Encode + Send + 'static,
{
    let (target, source) = dreamvm_messaging::runtime::into_scoped_node_reply_source(
        reply_to,
        host_op_tx.reply_scope(),
        value,
    )
    .map_err(|failure| ProcessEffectError::ReplyScope(failure.error))?;

    {
        host_op_tx
            .send_selected_reply_source(from.clone(), target, source)
            .map_err(|(_target, source)| {
                crate::retire_selected_node_reply_source(source);
                ProcessEffectError::VmStopped
            })
    }
}

// ---------------------------------------------------------------------------
// The async ctx
// ---------------------------------------------------------------------------

/// A failure to admit or complete an external Rust process scope.
#[derive(Debug, thiserror::Error)]
pub enum ProcessScopeError {
    /// The original process could not start.
    #[error("process scope admission failed: {0}")]
    Spawn(#[from] SpawnError),
    /// The original process exited or its VM stopped before the body returned.
    #[error("process scope closed before its body returned")]
    Closed,
    /// The external body panicked; the same process exits with `rust_panic`.
    #[error("process scope body panicked: {0}")]
    Panicked(String),
}

struct ExternalScopeCompletion<F, R> {
    mailbox: Option<Arc<NativeMailbox>>,
    source: Option<F>,
    sender: Option<tokio::sync::oneshot::Sender<Option<Result<(), SelectedNativeExitSource>>>>,
    future: Option<crate::supervise::AccountedFuture<F>>,
    outcome: Option<Result<R, ProcessScopeError>>,
}

impl<F, R> ExternalScopeCompletion<F, R> {
    fn finish(&mut self, outcome: Option<Result<(), SelectedNativeExitSource>>) {
        if let Some(sender) = self.sender.take()
            && let Err(outcome) = sender.send(outcome)
        {
            retire_native_home_value(outcome);
        }
    }
}

impl<F, R> Drop for ExternalScopeCompletion<F, R> {
    fn drop(&mut self) {
        retire_native_home_value(self.source.take());
        retire_native_home_value(self.future.take());
        retire_native_home_value(self.outcome.take());
        if let Some(mailbox) = self.mailbox.as_ref() {
            let retired = {
                mailbox
                    .state
                    .lock()
                    .expect("native receive endpoint poisoned")
                    .scope_waker
                    .take()
            };
            retire_native_home_value(retired);
            let live = mailbox.ensure_live().is_ok();
            self.finish(if live {
                Some(Err(SelectedNativeExitSource::kill()))
            } else {
                None
            });
        }
    }
}

pub(crate) fn with_external_process<R, F>(
    node: &crate::Node,
    body: F,
) -> impl std::future::Future<Output = Result<R, ProcessScopeError>>
where
    F: AsyncFnOnce(&mut AsyncCtx) -> R,
{
    let mut admission = ExternalScopeCompletion::<F, ()> {
        mailbox: None,
        source: Some(body),
        sender: None,
        future: None,
        outcome: None,
    };
    async move {
        use futures_util::FutureExt as _;
        let (context_sender, context_receiver) = tokio::sync::oneshot::channel();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let _process = node
            .spawn_process(ProcessSpec::async_task(move |mut context| async move {
                context.ready();
                if let Err(context) = context_sender.send(context) {
                    retire_native_home_value(context);
                    return Err(SelectedNativeExitSource::kill());
                }
                match receiver.await {
                    Ok(Some(outcome)) => outcome,
                    Ok(None) => raise_process_home_self_exit(),
                    Err(_) => Err(SelectedNativeExitSource::kill()),
                }
            }))
            .await?;
        let mut context = context_receiver
            .await
            .map_err(|_| ProcessScopeError::Closed)?;
        let mailbox = Arc::clone(&context.mailbox);
        let accounting = context
            .ack
            .runtime
            .get()
            .and_then(|runtime| runtime.allocation_context())
            .map(|context| context.with_category(dreamvm_alloc::AllocationCategory::Processes));
        let body = admission
            .source
            .take()
            .expect("one scope retains its body before admission");
        drop(admission);
        let future = AssertUnwindSafe(async { body(&mut context).await }).catch_unwind();
        let mut completion = ExternalScopeCompletion {
            mailbox: Some(Arc::clone(&mailbox)),
            source: None,
            sender: Some(sender),
            future: Some(crate::supervise::AccountedFuture::new(future, accounting)),
            outcome: None,
        };
        completion.outcome = Some(tokio::select! {
            biased;
            () = mailbox.scope_closed() => Err(ProcessScopeError::Closed),
            outcome = completion.future.as_mut().expect("one scope owns its original body") => outcome.map_err(|payload| ProcessScopeError::Panicked(payload_string(payload))),
        });
        retire_native_home_value(completion.future.take());
        if mailbox.ensure_live().is_err() {
            retire_native_home_value(completion.outcome.take());
            completion.outcome = Some(Err(ProcessScopeError::Closed));
        }
        let terminal = if mailbox.ensure_live().is_err() {
            None
        } else {
            Some(
                match completion.outcome.as_ref().expect("body has one terminal") {
                    Ok(_) => Ok(()),
                    Err(ProcessScopeError::Panicked(message)) => {
                        Err(SelectedNativeExitSource::rust_panic(message))
                    }
                    Err(_) => Err(SelectedNativeExitSource::kill()),
                },
            )
        };
        completion.finish(terminal);
        mailbox.scope_closed().await;
        let outcome = completion
            .outcome
            .take()
            .expect("one body outcome reaches its caller");
        drop(completion);
        retire_native_home_value(context);
        outcome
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

#[cfg(test)]
mod external_scope_retirement_tests {
    use super::*;

    #[test]
    fn unpublished_scope_result_retires_under_containment() {
        struct Value(Arc<std::sync::atomic::AtomicUsize>);
        impl Drop for Value {
            fn drop(&mut self) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                panic!("unpublished scope result retirement");
            }
        }
        let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        let completion = ExternalScopeCompletion {
            mailbox: Some(Arc::new(NativeMailbox::default())),
            source: None,
            sender: Some(sender),
            future: Some(crate::supervise::AccountedFuture::new(
                std::future::pending::<()>(),
                None,
            )),
            outcome: Some(Ok(Value(Arc::clone(&drops)))),
        };
        assert!(std::panic::catch_unwind(AssertUnwindSafe(|| drop(completion))).is_ok());
        assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(matches!(receiver.try_recv(), Ok(Some(Err(_)))));
    }
}
