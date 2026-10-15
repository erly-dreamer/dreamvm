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
mod async_effect_cancellation_tests {
    use super::*;
    use dreamvm_resources::ResourceOwnerRegistry;
    use std::task::{Context, Poll, Waker};

    #[test]
    fn select_cancellation_before_owner_service_preserves_the_intent_boundary() {
        let mut test = test_context("async-cancel@host");
        let mailbox = Arc::clone(&test.ctx.mailbox);
        let mut receive = Box::pin(test.ctx.recv::<u64>());
        let mut context = Context::from_waker(Waker::noop());
        assert!(receive.as_mut().poll(&mut context).is_pending());
        assert!(mailbox.state.lock().unwrap().request.is_some());
        drop(receive);
        assert!(mailbox.state.lock().unwrap().request.is_none());
    }

    #[tokio::test]
    async fn select_cancellation_after_commit_retires_one_delivery() {
        let mut test = test_context("async-commit@host");
        let mailbox = Arc::clone(&test.ctx.mailbox);
        let mut receive = Box::pin(test.ctx.recv::<u64>());
        let mut context = Context::from_waker(Waker::noop());
        assert!(receive.as_mut().poll(&mut context).is_pending());
        let generation = mailbox.state.lock().unwrap().generation;
        let mut bridge = TaskBridge {
            mailbox: Arc::clone(&mailbox),
            selected: Some((
                generation,
                dreamvm_process::ResidentNativeMessageKind::Message,
            )),
            preparing: None,
        };
        // Ordinary owner dispatch publishes only after receive-trace settlement.
        bridge.handle_message_owned(OwnedTerm::portable_small(7).unwrap());
        assert!(
            mailbox
                .state
                .lock()
                .unwrap()
                .request
                .as_ref()
                .unwrap()
                .result
                .is_some()
        );
        tokio::select! {
            biased;
            () = std::future::ready(()) => {}
            _ = &mut receive => panic!("the control branch wins"),
        }
        drop(receive);
        assert!(mailbox.state.lock().unwrap().request.is_none());
        assert!(bridge.selected.is_none());
        // The completion is gone, never requeued, and close is independent of
        // a user's future being polled again.
        let mut next = Box::pin(test.ctx.recv::<u64>());
        assert!(next.as_mut().poll(&mut context).is_pending());
        drop(bridge);
        assert!(matches!(
            next.as_mut().poll(&mut context),
            Poll::Ready(None)
        ));
    }

    #[test]
    fn canceled_traced_completion_cannot_satisfy_a_new_receive() {
        let mut test = test_context("async-generation@host");
        let mailbox = Arc::clone(&test.ctx.mailbox);
        let mut context = Context::from_waker(Waker::noop());
        let mut first = Box::pin(test.ctx.recv::<u64>());
        assert!(first.as_mut().poll(&mut context).is_pending());
        let generation = mailbox.state.lock().unwrap().generation;
        drop(first);
        let mut next = Box::pin(test.ctx.recv::<u64>());
        assert!(next.as_mut().poll(&mut context).is_pending());
        let mut bridge = TaskBridge {
            mailbox: Arc::clone(&mailbox),
            selected: Some((
                generation,
                dreamvm_process::ResidentNativeMessageKind::Message,
            )),
            preparing: None,
        };
        bridge.handle_message_owned(OwnedTerm::portable_small(7).unwrap());
        assert!(next.as_mut().poll(&mut context).is_pending());
        assert!(bridge.selected.is_none());
    }

    #[cfg(feature = "beam")]
    #[test]
    fn resident_service_polls_initial_and_arrival_work_but_not_idle_hosts() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Host {
            polls: Arc<AtomicUsize>,
            messages: Arc<AtomicUsize>,
        }
        impl RustProcess for Host {
            fn take_message_owned(
                &mut self,
                residents: &mut dreamvm_process::ResidentOps<'_>,
                pid: &DreamPid,
            ) -> Result<
                Option<(OwnedTerm, Option<dreamvm_process::OwnedSeqTraceToken>)>,
                dreamvm_process::ResidentNativeMailboxTakeFailure,
            > {
                self.polls.fetch_add(1, Ordering::SeqCst);
                dreamvm_rust_process::take_native_message_with_residents(residents, pid)
            }
            fn handle_message_owned(&mut self, message: OwnedTerm) -> Vec<OwnedTerm> {
                assert_eq!(message.as_portable_small(), Some(19));
                self.messages.fetch_add(1, Ordering::SeqCst);
                Vec::new()
            }
        }
        std::thread::Builder::new()
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let mut scheduler = dreamvm_sched::Scheduler::new(
                    dreamvm_atom_table::AtomTable::default(),
                    dreamvm_bif_erlang::BifTable::new(),
                )
                .unwrap();
                let polls = Arc::new(AtomicUsize::new(0));
                let messages = Arc::new(AtomicUsize::new(0));
                let pid = scheduler
                    .admit_root_rust_host(
                        Host {
                            polls: Arc::clone(&polls),
                            messages: Arc::clone(&messages),
                        },
                        dreamvm_sched::RootRustHostConfig::new(
                            SpawnOpts::default(),
                            "owner-service",
                        ),
                    )
                    .unwrap();
                assert!(matches!(scheduler.run(), dreamvm_sched::RunResult::Drained));
                assert_eq!(polls.load(Ordering::SeqCst), 1);
                for _ in 0..32 {
                    scheduler.run_one();
                }
                assert_eq!(polls.load(Ordering::SeqCst), 1);
                assert!(
                    scheduler
                        .test_deliver_owned_message(&pid, OwnedTerm::portable_small(19).unwrap())
                );
                assert!(matches!(scheduler.run(), dreamvm_sched::RunResult::Drained));
                assert_eq!(messages.load(Ordering::SeqCst), 1);
                assert_eq!(
                    scheduler.test_with_resident(&pid, |process| process.pending_message_len()),
                    Some(0)
                );
                let settled = polls.load(Ordering::SeqCst);
                assert!(settled > 1);
                for _ in 0..32 {
                    scheduler.run_one();
                }
                assert_eq!(polls.load(Ordering::SeqCst), settled);
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn canceled_bounded_detach_retires_before_a_new_receive_generation() {
        std::thread::Builder::new()
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn(|| {
                let mut scheduler = dreamvm_sched::Scheduler::new(
                    dreamvm_atom_table::AtomTable::default(),
                    dreamvm_bif_erlang::BifTable::new(),
                )
                .expect("test scheduler");
                let mailbox = Arc::new(NativeMailbox::default());
                let pid = scheduler
                    .admit_root_rust_host(
                        TaskBridge {
                            mailbox: Arc::clone(&mailbox),
                            selected: None,
                            preparing: None,
                        },
                        dreamvm_sched::RootRustHostConfig::new(SpawnOpts::default(), "test-async"),
                    )
                    .expect("admit original async bridge");
                let effects = RuntimeHostEffects::Resident(
                    dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
                        scheduler.host_op_sender(),
                        pid.clone(),
                    )
                    .expect("bind original resident generation"),
                );
                assert!(
                    scheduler
                        .test_deliver_owned_message(&pid, OwnedTerm::portable_small(11).unwrap())
                );
                let mut context = Context::from_waker(Waker::noop());
                let mut first = Box::pin(mailbox.receive(&effects, None, false));
                assert!(first.as_mut().poll(&mut context).is_pending());
                scheduler.run_one();
                let original = scheduler
                    .test_with_resident(&pid, |process| {
                        process.resident_native_mailbox_detach_request()
                    })
                    .flatten()
                    .expect("original bounded detach retains its source");
                drop(first);
                let mut next = Box::pin(mailbox.receive(&effects, None, false));
                assert!(next.as_mut().poll(&mut context).is_pending());
                scheduler.run_one();
                let current = scheduler
                    .test_with_resident(&pid, |process| {
                        process.resident_native_mailbox_detach_request()
                    })
                    .flatten();
                assert_ne!(
                    current,
                    Some(original),
                    "new receive cannot inherit old candidate preparation"
                );
                assert_eq!(
                    scheduler.test_with_resident(&pid, |process| process.pending_message_len()),
                    Some(1)
                );
                let mut result = None;
                for _ in 0..100 {
                    scheduler.run_one();
                    if let Poll::Ready(value) = next.as_mut().poll(&mut context) {
                        result = Some(value.expect("bounded receive succeeds"));
                        break;
                    }
                }
                assert_eq!(
                    result
                        .expect("bounded receive completes")
                        .as_portable_small(),
                    Some(11)
                );
                assert_eq!(
                    scheduler.test_with_resident(&pid, |process| process.pending_message_len()),
                    Some(0)
                );
            })
            .expect("spawn canonical scheduler stack")
            .join()
            .unwrap();
    }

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
        // Keep receive open while exercising host effects without a mailbox producer.
        _mailbox: Arc<NativeMailbox>,
        host_ops: StdReceiver<HostOp>,
        _registry: Arc<ResourceOwnerRegistry>,
        // Retain the domain owner while selected effects resolve the published process.
        _table: dreamvm_process::ProcessTable,
    }

    fn test_context(node: &str) -> TestContext {
        let node_name = NodeName::parse(node).expect("valid node name");
        let mailbox = Arc::new(NativeMailbox::default());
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
        let table = dreamvm_process::ProcessTable::new_in_domain(
            Arc::new(dreamvm_atom_table::AtomTable::default()),
            identity_domain.clone(),
        );
        let directory = table.pid_directory_handle();
        let (exact_pid, _generation) = directory
            .publish_observation_fixture()
            .expect("publish process-tier test process");
        let host_op_tx = HostOpSender::without_wake_in_domain(host_op_tx, identity_domain)
            .with_pid_directory(directory);
        let registry = Arc::new(ResourceOwnerRegistry::new(
            host_op_tx.identity_domain().clone(),
        ));
        let resource_owner = registry
            .capture_live_process(exact_pid.clone())
            .expect("test process is live");
        TestContext {
            ctx: AsyncCtx {
                pid: exact_pid,
                mailbox: Arc::clone(&mailbox),
                ack: AckLatch::new(init_tx),
                host_op_tx: RuntimeHostEffects::trusted(host_op_tx),
                kernel_mask: KernelMask::EMPTY,
                resource_owner,
            },
            _mailbox: mailbox,
            host_ops,
            _registry: registry,
            _table: table,
        }
    }

    #[test]
    fn native_owner_prompt_coalesces_cancellation_and_rearm_until_service() {
        let test = test_context("coalesced-native-prompts@host");
        let RuntimeHostEffects::Trusted(sender) = &test.ctx.host_op_tx else {
            unreachable!("the unit fixture exposes its original effect channel")
        };
        let effects = RuntimeHostEffects::resident(
            dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
                sender.clone(),
                test.ctx.pid.clone(),
            )
            .unwrap(),
        );
        let mailbox = &test.ctx.mailbox;
        let mut context = Context::from_waker(Waker::noop());
        for _ in 0..1024 {
            let mut receive = Box::pin(mailbox.receive(&effects, None, false));
            assert!(receive.as_mut().poll(&mut context).is_pending());
            drop(receive);
        }
        let HostOp::Resident {
            subject,
            op: dreamvm_node_substrate::ResidentHostOp::Service,
            ..
        } = test.host_ops.try_recv().expect("one outstanding prompt")
        else {
            panic!("an endpoint prompt preserves its exact resident wrapper")
        };
        assert_eq!(subject, test.ctx.pid);
        assert!(test.host_ops.try_recv().is_err());

        // Nomination alone does not acknowledge the endpoint receipt. Model
        // the actual owner's mutex-protected entry, before it inspects intent.
        mailbox
            .state
            .lock()
            .unwrap()
            .owner_prompt
            .as_ref()
            .unwrap()
            .ack
            .complete(Ok(ProcessEffectOutcome::Done));
        let mut receive = Box::pin(mailbox.receive(&effects, None, false));
        assert!(receive.as_mut().poll(&mut context).is_pending());
        drop(receive);
        assert!(matches!(
            test.host_ops.try_recv(),
            Ok(HostOp::Resident {
                op: dreamvm_node_substrate::ResidentHostOp::Service,
                ..
            })
        ));
        assert!(test.host_ops.try_recv().is_err());
        mailbox.close();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn lost_thread_apply_completion_refuses_effects_before_pid_teardown() {
        let TestContext {
            ctx,
            host_ops,
            _registry: registry,
            _table,
            ..
        } = test_context("thread-lost-apply@host");
        let pid = ctx.pid.clone();
        let caller = std::thread::spawn(move || {
            let mut ctx = ThreadCtx {
                pid: ctx.pid,
                mailbox: ctx.mailbox,
                ack: ctx.ack,
                host_op_tx: ctx.host_op_tx,
                kernel_mask: ctx.kernel_mask,
                resource_owner: ctx.resource_owner,
            };
            // This synthetic owner has no startup receipt. Exercise the
            // actual post-ready completion consumer; real spawning tests
            // separately qualify the public wrapper's ready fence.
            assert!(matches!(
                ctx.mailbox.apply_blocking(
                    &ctx.host_op_tx,
                    &ctx.pid,
                    dreamvm_messaging::ProcessApplyTarget::Mfa {
                        module: Atom::known("erlang"),
                        function: Atom::known("self"),
                    },
                    dreamvm_node_substrate::ProcessApplyArguments::Owned(vec![]),
                    false,
                ),
                Err(dreamvm_node_substrate::ProcessApplyError::Closed)
            ));
            assert_eq!(
                ctx.send(ctx.self_pid(), 1_u64),
                Err(ProcessEffectError::ProcessGone)
            );
            assert_eq!(
                ctx.link(ctx.self_pid()),
                Err(ProcessEffectError::ProcessGone)
            );
            assert_eq!(
                ctx.monitor(ctx.self_pid()),
                Err(ProcessEffectError::ProcessGone)
            );
            assert_eq!(
                ctx.send_after(ctx.self_pid(), Duration::ZERO, 1_u64),
                Err(ProcessEffectError::ProcessGone)
            );
            assert_eq!(
                ctx.trap_signal(Sig::Winch),
                Err(ProcessEffectError::ProcessGone)
            );
            assert!(matches!(ctx.probe::<u64>(), Err(TryRecvError::Closed)));
        });
        let HostOp::ApplyInProcess { request, .. } = host_ops
            .recv_timeout(Duration::from_secs(5))
            .expect("original apply dispatched")
        else {
            panic!("expected original apply request");
        };
        let generation = request.generation;
        drop(request.ack);
        caller.join().unwrap();
        // Cancellation is still queued. The original published PID remains
        // live, so these refusals cannot rely on eventual scheduler teardown.
        assert!(registry.capture_live_process(pid.clone()).is_ok());
        assert!(
            matches!(host_ops.recv_timeout(Duration::from_secs(5)).unwrap(),
            HostOp::CancelProcessApply { pid: canceled, generation: canceled_generation }
            if canceled == pid && canceled_generation == generation)
        );
        assert!(matches!(
            host_ops.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty | std::sync::mpsc::TryRecvError::Disconnected)
        ));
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
            _table,
            mut ctx,
            host_ops,
            ..
        } = test_context("cancel@localhost");
        let pid = ctx.pid.clone();

        let mut arm = Box::pin(ctx.send_after(pid, Duration::ZERO, 42_u64));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            arm.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        let (reference, ack) = match host_ops.recv().expect("queued timer prepare") {
            HostOp::Resident {
                op:
                    dreamvm_node_substrate::ResidentHostOp::ArmNativeTimerSource {
                        ref_,
                        deferred: true,
                        ack: Some(ack),
                        ..
                    },
                ..
            } => (ref_, ack),
            other => panic!("expected timer prepare, got {other:?}"),
        };
        ack.complete(Ok(ProcessEffectOutcome::Done));
        drop(arm);

        match host_ops.recv().expect("queued timer compensation") {
            HostOp::Resident {
                op: dreamvm_node_substrate::ResidentHostOp::CancelNativeTimer { ref_, ack: None },
                ..
            } => assert_eq!(ref_, reference),
            other => panic!("expected timer cancellation, got {other:?}"),
        }
    }

    #[test]
    fn completed_timer_arm_commits_without_compensation() {
        let TestContext {
            _table,
            mut ctx,
            host_ops,
            ..
        } = test_context("commit@localhost");
        let pid = ctx.pid.clone();

        let mut arm = Box::pin(ctx.send_after(pid, Duration::ZERO, 42_u64));
        let mut task_context = Context::from_waker(Waker::noop());
        assert!(matches!(
            arm.as_mut().poll(&mut task_context),
            Poll::Pending
        ));
        let (reference, ack) = match host_ops.recv().expect("queued timer prepare") {
            HostOp::Resident {
                op:
                    dreamvm_node_substrate::ResidentHostOp::ArmNativeTimerSource {
                        ref_,
                        deferred: true,
                        ack: Some(ack),
                        ..
                    },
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
            HostOp::Resident {
                op: dreamvm_node_substrate::ResidentHostOp::CommitNativeTimer { ref_ },
                ..
            } => assert_eq!(ref_, reference),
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
            _table,
            mut ctx,
            host_ops,
            ..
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
            _table,
            mut ctx,
            host_ops,
            ..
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
                _table,
                mut ctx,
                host_ops,
                ..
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
            _table,
            mut ctx,
            host_ops,
            ..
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
            _table,
            mut ctx,
            host_ops,
            ..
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
            _table,
            mut ctx,
            host_ops,
            ..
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
            _table,
            mut ctx,
            host_ops,
            ..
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
            _table,
            mut ctx,
            host_ops,
            ..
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
            _table,
            mut ctx,
            host_ops,
            ..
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
            HostOp::Resident {
                subject: queued_from,
                op:
                    dreamvm_node_substrate::ResidentHostOp::ExitSource {
                        to: queued_to,
                        source: _source,
                        ack: Some(ack),
                    },
                ..
            } => {
                assert_eq!(queued_from, from);
                assert_eq!(queued_to, target);
                ack.complete(Ok(ProcessEffectOutcome::Done));
            }
            other => panic!("expected exit signal, got {other:?}"),
        }
    }

    #[test]
    fn dropped_cancel_timer_future_keeps_the_queued_cancellation() {
        let TestContext {
            _table,
            mut ctx,
            host_ops,
            ..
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
            HostOp::Resident {
                op:
                    dreamvm_node_substrate::ResidentHostOp::CancelNativeTimer {
                        ref_,
                        ack: Some(ack),
                    },
                ..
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
            _table,
            mut ctx,
            host_ops,
            ..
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
            HostOp::Resident {
                op: dreamvm_node_substrate::ResidentHostOp::ReadNativeTimer { ref_, ack },
                ..
            } => {
                assert_eq!(ref_, timer);
                ack.complete(Ok(ProcessEffectOutcome::TimerAccess(Some(10))));
            }
            other => panic!("expected timer read, got {other:?}"),
        }
    }

    #[test]
    fn failed_node_subscription_enqueue_restores_decode_mask() {
        let TestContext {
            _table,
            mut ctx,
            host_ops,
            ..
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

    #[cfg(feature = "beam")]
    #[test]
    fn failed_signal_subscription_enqueue_restores_decode_mask() {
        let TestContext {
            _table,
            mut ctx,
            host_ops,
            ..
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

/// The pid, mailbox, messaging, and lifecycle effects available to an async
/// process body.
///
/// Receive awaits the resident mailbox owner without occupying a VM scheduler.
pub struct AsyncCtx {
    pid: DreamPid,
    mailbox: Arc<NativeMailbox>,
    ack: AckLatch,
    host_op_tx: RuntimeHostEffects,
    kernel_mask: KernelMask,
    resource_owner: ResourceOwner,
}

impl AsyncCtx {
    fn ensure_live(&self) -> Result<(), ProcessEffectError> {
        self.mailbox.ensure_live()
    }

    /// Enter a BEAM function as this process and resume with its result.
    ///
    /// The applied function shares this pid, mailbox, dictionary and group
    /// leader. An uncaught BEAM exception terminates this process. Use
    /// [`Self::apply_caught`] to inspect an exception and continue. Missing
    /// initial code uses ordinary runtime loading and error-handler rules; an
    /// embedded runtime does not load code automatically.
    ///
    /// # Errors
    ///
    /// Reports unavailable BEAM execution, rejected argument installation or
    /// storage admission, and a closed process. Missing exports follow ordinary
    /// BEAM exception rules. No companion process is created.
    ///
    /// # Cancellation
    ///
    /// After dispatch, dropping this future before it returns terminates the
    /// process and closes its context, including when a result was published
    /// concurrently. Later context operations refuse. Returning a result
    /// disarms cancellation.
    #[cfg(feature = "beam")]
    pub async fn apply(
        &mut self,
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Mfa { module, function },
            arguments,
            false,
        )
        .await
    }

    /// Enter BEAM as this process and return exceptions to the Rust continuation.
    ///
    /// An exception preserves its class, original reason and BEAM stacktrace.
    /// The same dictionary, unread mailbox and group leader survive return or
    /// exception. Initial targets use the runtime's ordinary code-loading policy.
    ///
    /// # Errors
    ///
    /// Returns the exact caught exception or the admission errors from
    /// [`Self::apply`]. Cancellation has the same process-terminal policy.
    #[cfg(feature = "beam")]
    pub async fn apply_caught(
        &mut self,
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Mfa { module, function },
            arguments,
            true,
        )
        .await
    }

    /// Invoke an owned BEAM fun as this process and resume with its result.
    ///
    /// The fun shares this pid, mailbox, dictionary and group leader. Its
    /// initial target uses ordinary code-loading policy. Builtin funs need no
    /// loaded OTP wrapper module. An uncaught exception terminates this
    /// process; use [`Self::apply_fun_caught`] to inspect it and continue.
    /// Entry failures such as `badfun` and `badarity` include the runtime's
    /// `dreamvm_native_apply:apply/2` frame. Accepted tail calls discard that
    /// frame, including when the called function raises.
    ///
    /// # Errors
    ///
    /// Returns the admission and closed-process errors from [`Self::apply`].
    ///
    /// # Cancellation
    ///
    /// Dropping a dispatched call before it returns terminates this process,
    /// with the same policy as [`Self::apply`].
    #[cfg(feature = "beam")]
    pub async fn apply_fun(
        &mut self,
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Fun(fun),
            arguments,
            false,
        )
        .await
    }

    /// Invoke an owned BEAM fun and return exceptions to this continuation.
    ///
    /// Exceptions retain their exact class, reason and BEAM stacktrace,
    /// including the entry-failure frame described by [`Self::apply_fun`].
    /// The fun's initial target uses ordinary code-loading policy; builtin
    /// funs need no loaded OTP wrapper. The first apply acknowledges readiness.
    ///
    /// # Errors
    ///
    /// Returns the caught exception or admission errors from [`Self::apply_fun`].
    #[cfg(feature = "beam")]
    pub async fn apply_fun_caught(
        &mut self,
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Fun(fun),
            arguments,
            true,
        )
        .await
    }

    #[cfg(feature = "beam")]
    async fn apply_owned(
        &mut self,
        target: dreamvm_node_substrate::ProcessApplyTarget,
        arguments: Vec<OwnedTerm>,
        caught: bool,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_arguments(
            target,
            dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
            caught,
        )
        .await
    }

    async fn apply_arguments(
        &mut self,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> dreamvm_messaging::ProcessApplyResult {
        let pending = PendingProcessApply::new(target, arguments);
        self.ensure_live()
            .map_err(|_| dreamvm_node_substrate::ProcessApplyError::Closed)?;
        self.ack.fire(InitAck::Ready);
        if !self.ack.wait_startup_ready().await {
            return Err(dreamvm_node_substrate::ProcessApplyError::Closed);
        }
        let (target, arguments) = pending.into_parts();
        #[cfg(feature = "beam")]
        {
            self.mailbox
                .apply(&self.host_op_tx, &self.pid, target, arguments, caught)
                .await
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = caught;
            retire_native_home_value(target);
            retire_native_home_value(arguments);
            Err(dreamvm_messaging::ProcessApplyError::Unavailable)
        }
    }

    /// Call a typed service request as this process through `gen_server:call/3`.
    ///
    /// Pass a BEAM destination such as a pid, registered atom, or a
    /// `(via, module, name)` tuple. Registry callbacks run under this pid and
    /// dictionary. Selective receive leaves unrelated mail unread. The timeout
    /// is passed in milliseconds and bounds ordinary BEAM reply waiting;
    /// registry resolution follows the registry's own behavior.
    ///
    /// Destination and request may borrow local non-Send state. They encode and
    /// retire on the caller's executor before their owned recipe enters the
    /// original process heap. An encoding or subsequent preparation retirement
    /// panic closes the process with `system_limit`; capacity refusal remains a
    /// typed error. Dropping an unpolled call only retires its inputs.
    ///
    /// Dropping an active call terminates this process.
    ///
    /// # Errors
    ///
    /// Returns [`crate::CallError::Apply`] for admission errors or exact caught
    /// BEAM exceptions, including timeout and calling self. A runtime without
    /// BEAM execution reports `Unavailable`. Reply decoding uses the request's
    /// associated reply type and reports ordinary codec errors.
    pub fn call<R, D>(
        &mut self,
        destination: D,
        request: R,
        timeout: Duration,
    ) -> impl std::future::Future<Output = Result<R::Reply, crate::CallError>>
    where
        R: dreamvm_messaging::Request,
        D: Encode,
    {
        let sources = BorrowedCallSources {
            destination: Some(destination),
            request: Some(request),
        };
        async move {
            self.ensure_live().map_err(|_| {
                crate::CallError::Apply(dreamvm_messaging::ProcessApplyError::Closed)
            })?;
            self.ack.fire(InitAck::Ready);
            if !self.ack.wait_startup_ready().await {
                return Err(crate::CallError::Apply(
                    dreamvm_messaging::ProcessApplyError::Closed,
                ));
            }
            let (destination, request) = sources.into_parts();
            #[cfg(not(feature = "beam"))]
            {
                let _ = timeout;
                let mut incident = None;
                for retirement in [
                    std::panic::catch_unwind(AssertUnwindSafe(|| drop(destination))),
                    std::panic::catch_unwind(AssertUnwindSafe(|| drop(request))),
                ] {
                    if let Err(later) = retirement {
                        if incident.is_none() {
                            incident = Some(later);
                        } else {
                            retire_native_home_value(later);
                        }
                    }
                }
                if let Some(incident) = incident {
                    self.mailbox.close();
                    if let Err(source) = self.host_op_tx.send_selected_native_exit_source(
                        self.pid.clone(),
                        SelectedNativeExitSource::system_limit(),
                    ) {
                        crate::retire_selected_native_exit_source(source);
                    }
                    retire_native_home_value(incident);
                    return Err(crate::CallError::Apply(
                        dreamvm_messaging::ProcessApplyError::Closed,
                    ));
                }
                Err(crate::CallError::Apply(
                    dreamvm_messaging::ProcessApplyError::Unavailable,
                ))
            }
            #[cfg(feature = "beam")]
            {
                let arguments =
                    self.prepare_borrowed_call_arguments(destination, request, timeout)?;
                self.apply_arguments(process_call_target(), arguments, true)
                    .await
                    .map_err(crate::CallError::Apply)
                    .and_then(crate::node::decode_process_call_reply)
            }
        }
    }

    #[cfg(feature = "beam")]
    fn prepare_borrowed_call_arguments<D: Encode, R: Encode>(
        &self,
        destination: D,
        request: R,
        timeout: Duration,
    ) -> Result<dreamvm_node_substrate::ProcessApplyArguments, crate::CallError> {
        prepare_process_call_arguments(
            &self.host_op_tx,
            &self.mailbox,
            &self.pid,
            destination,
            request,
            timeout,
        )
    }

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
    pub fn send<T>(&self, dest: impl IntoDest, msg: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.ensure_live()?;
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
    pub fn reply<T>(&self, to: ReplyTo, value: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.ensure_live()?;
        reply_from_process_home(&self.pid, &self.host_op_tx, to, value)
    }

    /// Arm a one-shot timer delivering `{timeout, Reference, Message}`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] for a remote destination,
    /// or [`ProcessEffectError::UnroutableDestination`] for an alias or registry
    /// destination. Returns [`ProcessEffectError::VmStopped`] if the arm or its
    /// acknowledgement cannot complete, or the scheduler's typed preparation
    /// failure if it refuses the timer source.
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

    /// Arm a one-shot timer delivering the bare message.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] for a remote destination,
    /// or [`ProcessEffectError::UnroutableDestination`] for an alias or registry
    /// destination. Returns [`ProcessEffectError::VmStopped`] if the arm or its
    /// acknowledgement cannot complete, or the scheduler's typed preparation
    /// failure if it refuses the timer source.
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
        self.ensure_live()?;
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

    async fn access_timer(
        &mut self,
        timer: &DreamRef,
        cancel: bool,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        self.ensure_live()?;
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
        self.ensure_live()?;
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
        self.ensure_live()?;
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
    pub async fn exit<T>(&mut self, target: DreamPid, reason: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        {
            let source = SelectedHostSendSource::from_typed(reason);
            self.ensure_live()?;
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
            match rx.await.map_err(|_| ProcessEffectError::VmStopped)?? {
                ProcessEffectOutcome::ExitAccepted { fatal_self: true } => {
                    raise_process_home_self_exit()
                }
                ProcessEffectOutcome::ExitAccepted { fatal_self: false } => Ok(()),
                other => unreachable!("exit returned {other:?}"),
            }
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
        self.ensure_live()?;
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
        self.ensure_live()?;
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
        self.ensure_live()?;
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
            self.ensure_live()?;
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

    /// Await the next message from this process's resident mailbox.
    ///
    /// The first call acknowledges initialization. Returns `None` after
    /// process exit or VM shutdown. Unread mail stays visible to BEAM and
    /// standard process introspection until the scheduler commits the receive.
    ///
    /// # Cancellation
    ///
    /// Dropping before scheduler commit leaves the message unread. Dropping
    /// after commit discards the delivery, including when a `select!` branch
    /// wins concurrently. Receive-trace settlement still completes exactly
    /// once. Use one exclusive context for receive and BEAM apply.
    pub async fn recv<T: Decode>(&mut self) -> Option<Delivery<T>> {
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive(&self.host_op_tx, None, false)
            .await
            .ok()?;
        Some(drive_selected_task_bridge_delivery::<T>(
            source,
            self.kernel_mask,
            self.host_op_tx.reply_scope(),
        ))
    }

    /// Receive with a deadline selected by the resident mailbox owner.
    ///
    /// Mail available at the owner cutoff is considered before timeout. Once
    /// a candidate is claimed, its bounded detachment may finish after the
    /// deadline. Returns `Closed` after process exit or VM shutdown.
    ///
    /// # Cancellation
    ///
    /// Dropping before commit preserves unread mail. Dropping after commit
    /// discards the owned delivery, just as for [`Self::recv`].
    /// # Errors
    ///
    /// Returns [`RecvTimeout::Timeout`] if the owner cutoff reaches the deadline
    /// before taking mail, or [`RecvTimeout::Closed`] if the process closes.
    pub async fn recv_timeout<T: Decode>(
        &mut self,
        timeout: Duration,
    ) -> Result<Delivery<T>, RecvTimeout> {
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive(&self.host_op_tx, Some(timeout), false)
            .await?;
        Ok(drive_selected_task_bridge_delivery::<T>(
            source,
            self.kernel_mask,
            self.host_op_tx.reply_scope(),
        ))
    }

    /// Ask the resident owner to inspect currently eligible mail.
    ///
    /// This probe awaits an owner turn; it does not wait for a new arrival.
    /// A selected large message may need several bounded detach turns.
    /// Cancellation has the same commit boundary as [`Self::recv`].
    ///
    /// # Errors
    ///
    /// Returns `Empty` at the owner's empty cutoff, or `Closed` after exit.
    pub async fn probe<T: Decode>(&mut self) -> Result<Delivery<T>, TryRecvError> {
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive(&self.host_op_tx, None, true)
            .await
            .map_err(|error| match error {
                RecvTimeout::Timeout => TryRecvError::Empty,
                RecvTimeout::Closed => TryRecvError::Closed,
            })?;
        Ok(drive_selected_task_bridge_delivery::<T>(
            source,
            self.kernel_mask,
            self.host_op_tx.reply_scope(),
        ))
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

/// The pid, mailbox, messaging, and lifecycle effects available to a thread
/// process body.
///
/// Receiving blocks this process's admitted OS thread. It does not suspend
/// through a VM `Env`. After this execution context closes, all messaging,
/// timer and lifecycle effects refuse with [`ProcessEffectError::ProcessGone`]
/// before enqueue, even while PID teardown is pending. Apply reports `Closed`.
pub struct ThreadCtx {
    pid: DreamPid,
    mailbox: Arc<NativeMailbox>,
    ack: AckLatch,
    host_op_tx: RuntimeHostEffects,
    kernel_mask: KernelMask,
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
    pub fn send<T>(&self, dest: impl IntoDest, msg: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.mailbox.ensure_live()?;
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
    pub fn reply<T>(&self, to: ReplyTo, value: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.mailbox.ensure_live()?;
        reply_from_process_home(&self.pid, &self.host_op_tx, to, value)
    }

    /// Arm a one-shot timer delivering `{timeout, Reference, Message}`.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] for a remote destination,
    /// or [`ProcessEffectError::UnroutableDestination`] for an alias or registry
    /// destination. Returns [`ProcessEffectError::VmStopped`] if the arm or its
    /// acknowledgement cannot complete, or the scheduler's typed preparation
    /// failure if it refuses the timer source.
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

    /// Arm a one-shot timer delivering the bare message.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessEffectError::RemoteUnsupported`] for a remote destination,
    /// or [`ProcessEffectError::UnroutableDestination`] for an alias or registry
    /// destination. Returns [`ProcessEffectError::VmStopped`] if the arm or its
    /// acknowledgement cannot complete, or the scheduler's typed preparation
    /// failure if it refuses the timer source.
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
        self.mailbox.ensure_live()?;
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

    fn access_timer(
        &mut self,
        timer: &DreamRef,
        cancel: bool,
    ) -> Result<Option<Duration>, ProcessEffectError> {
        self.mailbox.ensure_live()?;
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
        self.mailbox.ensure_live()?;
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
        self.mailbox.ensure_live()?;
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
    pub fn exit<T>(&mut self, target: DreamPid, reason: T) -> Result<(), ProcessEffectError>
    where
        T: Encode + Send + 'static,
    {
        self.mailbox.ensure_live()?;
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
            match rx
                .blocking_recv()
                .map_err(|_| ProcessEffectError::VmStopped)??
            {
                ProcessEffectOutcome::ExitAccepted { fatal_self: true } => {
                    raise_process_home_self_exit()
                }
                ProcessEffectOutcome::ExitAccepted { fatal_self: false } => Ok(()),
                other => unreachable!("exit returned {other:?}"),
            }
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
        self.mailbox.ensure_live()?;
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
        self.mailbox.ensure_live()?;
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
        self.mailbox.ensure_live()?;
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
    /// A closed execution context returns [`ProcessEffectError::ProcessGone`].
    /// For a live context without the `beam` feature, returns
    /// [`ProcessEffectError::SignalUnsupported`]: this runtime has no OS-signal
    /// delivery path. With the `beam` feature, returns
    /// [`ProcessEffectError::ProcessGone`] if this process no longer exists
    /// when the subscription is applied, and
    /// [`ProcessEffectError::VmStopped`] if the VM stops before the
    /// subscription can be applied or acknowledged.
    pub fn trap_signal(&mut self, signal: Sig) -> Result<(), ProcessEffectError> {
        self.mailbox.ensure_live()?;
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

    /// Block this admitted thread until the resident owner takes a message.
    ///
    /// The first receive acknowledges readiness. Unread messages stay in this
    /// process's ordinary mailbox. Returns `None` after process or VM closure.
    pub fn recv<T: Decode>(&mut self) -> Option<Delivery<T>> {
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive_blocking(&self.host_op_tx, None, false)
            .ok()?;
        Some(drive_selected_task_bridge_delivery::<T>(
            source,
            self.kernel_mask,
            self.host_op_tx.reply_scope(),
        ))
    }

    /// Ask the resident owner for its next message or an empty observation.
    ///
    /// This blocks the admitted thread for the owner roundtrip, including
    /// bounded message detachment. It does not wait for a later arrival. The
    /// first probe acknowledges readiness.
    ///
    /// # Errors
    /// Returns [`TryRecvError::Empty`] when no message exists at the owner
    /// cutoff, or [`TryRecvError::Closed`] after process or VM closure.
    pub fn probe<T: Decode>(&mut self) -> Result<Delivery<T>, TryRecvError> {
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive_blocking(&self.host_op_tx, None, true)
            .map_err(|error| match error {
                RecvTimeout::Timeout => TryRecvError::Empty,
                RecvTimeout::Closed => TryRecvError::Closed,
            })?;
        Ok(drive_selected_task_bridge_delivery::<T>(
            source,
            self.kernel_mask,
            self.host_op_tx.reply_scope(),
        ))
    }

    /// Block this thread until mail or the resident owner's deadline cutoff.
    ///
    /// A local timer prompts the owner; it never chooses timeout ahead of an
    /// already claimed message. The first receive acknowledges readiness.
    ///
    /// # Errors
    /// Returns [`RecvTimeout::Timeout`] when the owner deadline expires without
    /// mail, or [`RecvTimeout::Closed`] after process or VM closure.
    pub fn recv_timeout<T: Decode>(
        &mut self,
        timeout: Duration,
    ) -> Result<Delivery<T>, RecvTimeout> {
        self.ack.fire(InitAck::Ready);
        let source = self
            .mailbox
            .receive_blocking(&self.host_op_tx, Some(timeout), false)?;
        Ok(drive_selected_task_bridge_delivery::<T>(
            source,
            self.kernel_mask,
            self.host_op_tx.reply_scope(),
        ))
    }

    /// Enter an exported BEAM function as this process.
    ///
    /// This admitted thread parks while the ordinary scheduler runs BEAM under
    /// the same pid, mailbox, dictionary and group leader. Return resumes this
    /// exact thread. Initial targets use ordinary runtime loading and
    /// error-handler rules, including explicit code admission in embedded
    /// runtimes. An uncaught exception terminates this process; use
    /// [`Self::apply_caught`] to inspect exceptions and continue.
    ///
    /// # Errors
    /// Returns unavailable-execution, argument, storage or closed-process
    /// errors. Missing exports follow ordinary BEAM exception rules.
    #[cfg(feature = "beam")]
    pub fn apply(
        &mut self,
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Mfa { module, function },
            arguments,
            false,
        )
    }

    /// Enter BEAM as this process and resume this thread with a caught exception.
    ///
    /// The exception retains its exact class, reason and BEAM stacktrace. The
    /// initial target uses ordinary code-loading policy. The first apply
    /// acknowledges readiness.
    ///
    /// # Errors
    /// Returns a caught exception or the admission errors from [`Self::apply`].
    #[cfg(feature = "beam")]
    pub fn apply_caught(
        &mut self,
        module: Atom,
        function: Atom,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Mfa { module, function },
            arguments,
            true,
        )
    }

    /// Invoke an owned BEAM fun as this process and resume with its result.
    ///
    /// The fun shares this pid, mailbox, dictionary and group leader. Its
    /// initial target uses ordinary code-loading policy. Builtin funs need no
    /// loaded OTP wrapper module. An uncaught exception terminates this
    /// process; use [`Self::apply_fun_caught`] to inspect it and continue.
    /// Entry failures such as `badfun` and `badarity` include the runtime's
    /// `dreamvm_native_apply:apply/2` frame. Accepted tail calls discard that
    /// frame, including when the called function raises.
    /// The original OS thread resumes after the applied call, retaining its
    /// pool permit and finalizer throughout the operation.
    ///
    /// # Errors
    ///
    /// Returns the admission and closed-process errors from [`Self::apply`].
    #[cfg(feature = "beam")]
    pub fn apply_fun(
        &mut self,
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Fun(fun),
            arguments,
            false,
        )
    }

    /// Invoke an owned BEAM fun and return exceptions to this continuation.
    ///
    /// Exceptions retain their exact class, reason and BEAM stacktrace,
    /// including the entry-failure frame described by [`Self::apply_fun`].
    /// The fun's initial target uses ordinary code-loading policy; builtin
    /// funs need no loaded OTP wrapper. The first apply acknowledges readiness.
    ///
    /// # Errors
    ///
    /// Returns the caught exception or admission errors from [`Self::apply_fun`].
    #[cfg(feature = "beam")]
    pub fn apply_fun_caught(
        &mut self,
        fun: OwnedTerm,
        arguments: Vec<OwnedTerm>,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_owned(
            dreamvm_node_substrate::ProcessApplyTarget::Fun(fun),
            arguments,
            true,
        )
    }

    #[cfg(feature = "beam")]
    fn apply_owned(
        &mut self,
        target: dreamvm_node_substrate::ProcessApplyTarget,
        arguments: Vec<OwnedTerm>,
        caught: bool,
    ) -> Result<OwnedTerm, dreamvm_node_substrate::ProcessApplyError> {
        self.apply_arguments(
            target,
            dreamvm_node_substrate::ProcessApplyArguments::Owned(arguments),
            caught,
        )
    }

    fn apply_arguments(
        &mut self,
        target: dreamvm_messaging::ProcessApplyTarget,
        arguments: dreamvm_node_substrate::ProcessApplyArguments,
        caught: bool,
    ) -> dreamvm_messaging::ProcessApplyResult {
        let pending = PendingProcessApply::new(target, arguments);
        self.ensure_apply_ready()?;
        let (target, arguments) = pending.into_parts();
        #[cfg(feature = "beam")]
        {
            self.mailbox
                .apply_blocking(&self.host_op_tx, &self.pid, target, arguments, caught)
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = caught;
            retire_native_home_value(target);
            retire_native_home_value(arguments);
            Err(dreamvm_messaging::ProcessApplyError::Unavailable)
        }
    }

    fn ensure_apply_ready(&self) -> Result<(), dreamvm_messaging::ProcessApplyError> {
        self.mailbox
            .ensure_live()
            .map_err(|_| dreamvm_messaging::ProcessApplyError::Closed)?;
        self.ack.fire(InitAck::Ready);
        if self.ack.wait_startup_ready_blocking() {
            Ok(())
        } else {
            Err(dreamvm_messaging::ProcessApplyError::Closed)
        }
    }

    /// Call a typed service request as this process on the original OS thread.
    ///
    /// This uses `gen_server:call/3` with a pid, registered atom or ordinary
    /// BEAM registry tuple. Registry callbacks observe this pid and dictionary;
    /// unrelated resident mail remains unread. The millisecond timeout bounds
    /// ordinary BEAM reply waiting, while registry resolution follows its own
    /// behavior. The admitted thread and permit remain owned through the call.
    /// Destination and request may borrow local non-Send values. After the
    /// original startup receipt is accepted, they encode and retire on this
    /// thread before BEAM runs. An encoding or source-retirement panic closes
    /// the original process with `system_limit`; capacity refusal stays typed.
    ///
    /// # Errors
    ///
    /// Returns [`crate::CallError::Apply`] for admission errors and exact caught
    /// exceptions, including timeout and calling self. Without BEAM execution,
    /// reports `Unavailable`. The request determines the decoded reply type.
    pub fn call<R, D>(
        &mut self,
        destination: D,
        request: R,
        timeout: Duration,
    ) -> Result<R::Reply, crate::CallError>
    where
        R: dreamvm_messaging::Request,
        D: Encode,
    {
        let sources = BorrowedCallSources {
            destination: Some(destination),
            request: Some(request),
        };
        self.ensure_apply_ready().map_err(crate::CallError::Apply)?;
        let (destination, request) = sources.into_parts();
        let arguments = prepare_process_call_arguments(
            &self.host_op_tx,
            &self.mailbox,
            &self.pid,
            destination,
            request,
            timeout,
        )?;
        self.apply_arguments(process_call_target(), arguments, true)
            .map_err(crate::CallError::Apply)
            .and_then(crate::node::decode_process_call_reply)
    }
}

// ---------------------------------------------------------------------------
// The async drive + finalize
// ---------------------------------------------------------------------------

type NativeBodyExitSource = SelectedNativeExitSource;

enum TaskFault {
    Exit(NativeBodyExitSource),

    AlreadyPublished,
    Panic(String),
}

/// Private unwind payload that makes a fatal async or thread self-exit a
/// terminal body boundary. The supported catch points translate it to an
/// ordinary process exit instead of `{rust_panic, _}`.
#[derive(Debug)]
struct SelectedNativeSelfExit;

fn raise_process_home_self_exit() -> ! {
    std::panic::resume_unwind(Box::new(SelectedNativeSelfExit))
}

fn task_fault_from_panic(payload: Box<dyn std::any::Any + Send>) -> TaskFault {
    {
        return match payload.downcast::<SelectedNativeSelfExit>() {
            Ok(_) => TaskFault::AlreadyPublished,
            Err(payload) => TaskFault::Panic(
                dreamvm_resources::truncate_panic_message(&payload_string(payload)).to_owned(),
            ),
        };
    }
}

/// Select one rootless selected terminal or consume it into the sole
/// pre-ready startup close transaction.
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
    latch.fail_initialization(source).err()
}

/// Publish one selected rootless terminal after ready becomes authoritative.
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
    /// Create a selected process whose Tokio body returns one rootless native
    /// exit source. The scheduler constructs the exact terminal reason under
    /// the process's resident heap authority.
    ///
    /// # Compiler recursion budget
    ///
    /// Some async bodies retain the runtime's concrete term and effect graph
    /// across an await. If rustc reports `E0275` while evaluating `Send` or
    /// `Sync` for that graph, add this attribute at your consumer crate's root:
    ///
    /// ```ignore
    /// #![recursion_limit = "256"]
    /// ```
    ///
    /// Dependency crate attributes do not set the consumer's recursion budget.
    /// This adjustment is needed only for compositions that exceed rustc's
    /// default budget; it does not change the body's `Send` requirement.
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
    /// Create a selected process whose OS-thread body returns one rootless
    /// native exit source. The scheduler constructs the exact terminal reason
    /// under resident authority.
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
    /// Create a selected process whose VM-owned fiber returns one rootless
    /// native exit source.
    ///
    /// The source remains outside resident words while the startup arbiter
    /// selects initialization failure or ordinary completion. On ordinary
    /// completion the scheduler prepares it once under the exact parked
    /// process and builds the exit exception with the complete root inventory.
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
            let mailbox = Arc::new(NativeMailbox::default());
            let seat = seat_tier_bridge(
                admission,
                TaskBridge {
                    mailbox: Arc::clone(&mailbox),
                    selected: None,
                    preparing: None,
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
                let accounting = runtime.allocation_context().map(|context| {
                    context.with_category(dreamvm_alloc::AllocationCategory::Processes)
                });
                let drive = async move {
                    task_latch.bind_runtime(Arc::clone(&runtime));
                    let host_op_tx = RuntimeHostEffects::resident(runtime.resident_effects());
                    let resource_owner = runtime
                        .take_resource_owner()
                        .expect("an activated async process retains its resource owner");
                    let ctx = AsyncCtx {
                        pid: task_pid.clone(),
                        mailbox,
                        ack: task_latch.clone(),
                        host_op_tx: host_op_tx.clone(),
                        kernel_mask: KernelMask::EMPTY,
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

                            let reason = SelectedNativeExitSource::rust_panic(&message);
                            publish_terminal(reason, &task_latch, &host_op_tx, &task_pid).await;
                            return;
                        }
                    };
                    drive_async(fut, task_latch, host_op_tx, task_pid, service).await;
                };
                let drive = crate::supervise::AccountedFuture::new(drive, accounting);
                drive.await;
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
            let mailbox = Arc::new(NativeMailbox::default());
            let seat = seat_tier_bridge(
                admission,
                TaskBridge {
                    mailbox: Arc::clone(&mailbox),
                    selected: None,
                    preparing: None,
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
                    let accounting = runtime.allocation_context().map(|context| {
                        context.with_category(dreamvm_alloc::AllocationCategory::Processes)
                    });
                    let _allocation_scope = accounting
                        .as_ref()
                        .map(dreamvm_alloc::AccountingContext::enter);
                    thread_latch.bind_runtime(Arc::clone(&runtime));
                    let host_op_tx = RuntimeHostEffects::resident(runtime.resident_effects());
                    let resource_owner = runtime
                        .take_resource_owner()
                        .expect("an activated thread process retains its resource owner");
                    let ctx = ThreadCtx {
                        pid: thread_pid.clone(),
                        mailbox,
                        ack: thread_latch.clone(),
                        host_op_tx: host_op_tx.clone(),
                        kernel_mask: KernelMask::EMPTY,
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
        crate::retire_selected_native_exit_source(reason);
        return;
    }

    if let Err(source) = host_op_tx.send_selected_native_exit_source(pid.clone(), reason) {
        crate::retire_selected_native_exit_source(source);
    }
}

// ---------------------------------------------------------------------------
// The fiber tier: a VM-owned coroutine stack represented by a pid
// ---------------------------------------------------------------------------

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
struct SelectedFiberExitResumeRecipe {
    source: SelectedHostSendSource,
    identity_domain: dreamvm_term::VmIdentityDomain,
}

impl dreamvm_error::ResumeRecipe for SelectedFiberExitResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        let Self {
            mut source,
            identity_domain,
        } = *self;
        match source.prepare_in(&identity_domain) {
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

fn selected_fiber_exit_completion(
    source: SelectedNativeExitSource,
    latch: &AckLatch,
) -> dreamvm_error::TrapCompletion {
    dreamvm_error::TrapCompletion::Resume(Box::new(SelectedFiberExitResumeRecipe {
        source: source.into_host_send_source(),
        identity_domain: latch
            .runtime
            .get()
            .expect("a completing fiber retains its activated runtime")
            .resident_effects()
            .identity_domain()
            .clone(),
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
                Err(source) => selected_fiber_exit_completion(source, &done_latch),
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
                    Err(source) => selected_fiber_exit_completion(source, &done_latch),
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

impl dreamvm_nif::imports::PrepareProcessImportHost for AsyncCtx {
    fn prepare_process_import<A: dreamvm_nif::imports::ProcessImportArguments>(
        &mut self,
        registration: &dreamvm_nif::imports::BeamImportRegistration,
        arguments: A,
    ) -> Result<dreamvm_nif::SelectedEncodeRecipeTransfer, dreamvm_nif::ImportError> {
        prepare_original_process_arguments(
            &self.host_op_tx,
            Some(&self.mailbox),
            &self.pid,
            arguments,
        )
        .map_err(|failure| process_import_failure(failure, registration))
    }
}

impl dreamvm_nif::imports::AsyncProcessImportHost for AsyncCtx {
    async fn invoke_process_import(
        &mut self,
        registration: &'static dreamvm_nif::imports::BeamImportRegistration,
        arguments: dreamvm_nif::SelectedEncodeRecipeTransfer,
    ) -> Result<OwnedTerm, dreamvm_nif::ImportError> {
        self.apply_arguments(
            process_import_target(registration),
            process_import_arguments(registration, arguments),
            true,
        )
        .await
        .map_err(|failure| process_import_failure(failure, registration))
    }
}

impl dreamvm_nif::imports::PrepareProcessImportHost for ThreadCtx {
    fn prepare_process_import<A: dreamvm_nif::imports::ProcessImportArguments>(
        &mut self,
        registration: &dreamvm_nif::imports::BeamImportRegistration,
        arguments: A,
    ) -> Result<dreamvm_nif::SelectedEncodeRecipeTransfer, dreamvm_nif::ImportError> {
        prepare_original_process_arguments(
            &self.host_op_tx,
            Some(&self.mailbox),
            &self.pid,
            arguments,
        )
        .map_err(|failure| process_import_failure(failure, registration))
    }
}

impl dreamvm_nif::imports::BlockingProcessImportHost for ThreadCtx {
    fn invoke_process_import(
        &mut self,
        registration: &dreamvm_nif::imports::BeamImportRegistration,
        arguments: dreamvm_nif::SelectedEncodeRecipeTransfer,
    ) -> Result<OwnedTerm, dreamvm_nif::ImportError> {
        self.apply_arguments(
            process_import_target(registration),
            process_import_arguments(registration, arguments),
            true,
        )
        .map_err(|failure| process_import_failure(failure, registration))
    }
}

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
