//! Scheduler-owned child spawning for Rust hosts.
//!
//! Rust tasks cannot mutate scheduler-owned ProcessState or resident Store directly. They submit a
//! factory through [`SpawnChildRequest`] and await its result instead. A
//! successful request returns a [`ChildReceipt`], not a bare pid. The receipt
//! keeps cleanup ownership until the caller consumes the predeclared ready
//! terminal after initialization.

use std::sync::Arc;

use dreamvm_process::{
    DirectoryGeneration, LocalPidKey, NameRegError, RegName, ReservedProcess, SpawnOpts,
};

use dreamvm_term::OwnedTerm;
use dreamvm_term::Pid;
use erly_symbols::Atom;

use crate::Scheduler;
use crate::host_attachment::HostAttachmentKey;

fn retire_selected_native_exit_source(source: dreamvm_node_substrate::SelectedNativeExitSource) {
    if let Some(incident) = source.retire_with_incident() {
        crate::host_attachment::retire_panic_contained(incident);
    }
}

/// Exact issuance-time authority for one requested ready link.
///
/// A PID's wire fields are only an address. This value also retains the PID
/// directory and the generation that was current when the relationship was
/// requested. Admission and the consuming ready terminal both revalidate that
/// same generation, so a queued request cannot link a wire-equal replacement.
pub(crate) struct ReadyLinkAuthority {
    observed: ExactRequesterObservation,
    directory: Arc<dreamvm_process::PidDirectory>,
}

/// Exact request-time observation of one live resident generation.
///
/// A routed observation pins the generation's stable arrival cell. The local
/// form is available only while cross-scheduler routes are disabled and keeps
/// the VM-qualified resident key needed to revalidate the single owner table.
#[derive(Clone)]
enum ExactRequesterObservation {
    Routed(dreamvm_process::ResolvedPidRoute),
    Local {
        pid: Pid,
        key: LocalPidKey,
        generation: DirectoryGeneration,
    },
}

/// Non-owning proof that one successful DREAM child generation was accepted.
///
/// The witness carries no route pin and therefore does not delay PID reuse.
/// Its private fields can be minted only by a consuming ready claim. The
/// scheduler resolves it back to an exact pinned route before admitting a
/// linked child request.
#[derive(Clone)]
pub struct ProcessLinkWitness {
    pid: Pid,
    generation: DirectoryGeneration,
}

impl ReadyLinkAuthority {
    fn is_current(&self) -> bool {
        self.observed.is_current_in_directory(&self.directory)
    }

    fn pid(&self) -> &Pid {
        self.observed.pid()
    }
}

impl ExactRequesterObservation {
    fn pid(&self) -> &Pid {
        match self {
            Self::Routed(route) => route.key().pid(),
            Self::Local { pid, .. } => pid,
        }
    }

    fn is_current_in_directory(&self, directory: &dreamvm_process::PidDirectory) -> bool {
        match self {
            Self::Routed(route) => matches!(
                directory.re_resolve_route(route),
                dreamvm_process::PidRouteRelation::Current
                    | dreamvm_process::PidRouteRelation::Superseded { .. }
            ),
            Self::Local {
                pid, generation, ..
            } => {
                matches!(
                    directory.resolve_route(pid),
                    Err(dreamvm_process::PidMigrationError::RoutesDisabled)
                ) && directory.directory_generation(pid) == Some(*generation)
            }
        }
    }

    fn is_current_in_kernel(
        &self,
        kernel: &crate::ProcessKernel,
        directory: &dreamvm_process::PidDirectory,
    ) -> bool {
        if !self.is_current_in_directory(directory) {
            return false;
        }
        match self {
            Self::Routed(_) => true,
            Self::Local {
                pid,
                key,
                generation,
            } => kernel.matches_local_resident_observation(pid, key, *generation),
        }
    }
}

/// A typed single-child builder run once inside one exact admission.
pub type ChildBuilder = Box<
    dyn FnOnce(
            &mut ChildAdmission<'_>,
            ResidentRuntimeReceiver,
        ) -> Result<ChildSeat, ChildSpawnError>
        + Send,
>;

/// Complete private-admission input for one child request.
pub struct ChildPlan {
    opts: SpawnOpts,
    builder: ChildBuilder,
    runtime_installer: ResidentRuntimeInstaller,
    runtime_receiver: ResidentRuntimeReceiver,
    ready_link_witness: Option<ProcessLinkWitness>,
}

impl ChildPlan {
    /// Pair process admission policy with one consuming child builder.
    #[must_use]
    pub fn new(opts: SpawnOpts, builder: ChildBuilder) -> Self {
        let (runtime_installer, runtime_receiver) = resident_runtime_slot();
        Self {
            opts,
            builder,
            runtime_installer,
            runtime_receiver,
            ready_link_witness: None,
        }
    }

    /// Bind a ready link proven by a previously accepted process handle.
    #[doc(hidden)]
    #[must_use]
    pub fn linked_to_exact(mut self, witness: ProcessLinkWitness) -> Self {
        self.ready_link_witness = Some(witness);
        self
    }

    /// Observe only the inert seat identity after the builder succeeds.
    #[doc(hidden)]
    #[must_use]
    pub fn observe_seat(mut self, observer: impl FnOnce(&ChildSeat) + Send + 'static) -> Self {
        let builder = self.builder;
        self.builder = Box::new(move |admission, runtime_receiver| {
            let seat = builder(admission, runtime_receiver)?;
            observer(&seat);
            Ok(seat)
        });
        self
    }
}

/// A typed failure returned by a child factory.
pub type ChildSpawnError = Box<dyn std::error::Error + Send + Sync>;

/// Scheduler-owned admission failure before a child builder can complete.
#[derive(Debug, thiserror::Error)]
pub enum ChildAdmissionError {
    /// VM-wide process admission or resident-map capacity was exhausted.
    #[error("the VM process limit was reached")]
    ProcessLimit,
    /// The VM atom table could not admit a requested registered name.
    #[error("the VM atom limit was reached")]
    AtomLimit,
    /// The exact requester generation closed before owner acceptance.
    #[error("the child requester generation is no longer current")]
    RequesterGone,
    /// Startup dictionary storage or inherited term transfer was refused.
    #[error("child startup metadata could not be prepared")]
    StartupMetadata,
    /// The VM identity retired before child runtime wiring could be prepared.
    #[error("the VM stopped before child admission")]
    VmStopped,
    /// A request without exact requester authority attempted to declare a link.
    #[error("a ready link requires an exact bound requester")]
    UnboundLink,
    /// The requested registered name could not be committed.
    #[error("the child registered name `{name}` could not be committed: {reason:?}")]
    Name {
        /// Requested registered name.
        name: Atom,
        /// Stable registry rejection class.
        reason: NameRegError,
        /// Exact conflicting process or port for an occupied name.
        existing: Option<RegName>,
    },
    /// The requested initial link could not be established.
    #[error("the child or its requested link target was no longer live")]
    LinkFailed,
    /// The exact pending-spawn generation could not be activated.
    #[error("the child pending-spawn generation could not be activated")]
    ActivationFailed,
    /// One request attempted to seat more than its single reserved child.
    #[error("a child admission can seat exactly one execution kind")]
    AlreadySeated,
    /// A builder returned a receipt minted by another admission.
    #[error("the child builder returned a foreign admission receipt")]
    ForeignReceipt,
}

/// Why an exact resident child request was not queued.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ChildRequestSendError {
    /// The generation-bound requester closed before enqueue.
    #[error("the child requester generation is no longer current")]
    RequesterGone,
    /// The scheduler stopped accepting child requests.
    #[error("the scheduler stopped accepting child requests")]
    SchedulerGone,
}

/// Complete pre-activation configuration for one native child.
#[derive(Clone, Debug)]
pub struct ChildConfig {
    registration: Option<Atom>,
    trap_exit: bool,
    native_type: &'static str,
    startup: NativeChildStartup,
}

#[derive(Clone, Copy, Debug)]
enum NativeChildStartup {
    Plain,
    ProcLib,
}

impl ChildConfig {
    /// Configure one anonymous, unlinked native execution kind.
    #[must_use]
    pub const fn new(native_type: &'static str) -> Self {
        Self {
            registration: None,
            trap_exit: false,
            native_type,
            startup: NativeChildStartup::Plain,
        }
    }

    /// Install proc_lib-style ancestry and initial-call dictionary metadata.
    ///
    /// Service and supervisor factories select this before running their
    /// initializer. Plain process factories retain an empty dictionary.
    #[must_use]
    pub const fn proc_lib_startup(mut self) -> Self {
        self.startup = NativeChildStartup::ProcLib;
        self
    }

    /// Register the child under `name` before active publication.
    #[must_use]
    pub fn registered(mut self, name: Atom) -> Self {
        self.registration = Some(name);
        self
    }

    /// Configure `trap_exit` on the private resident.
    #[must_use]
    pub const fn trap_exit(mut self, enabled: bool) -> Self {
        self.trap_exit = enabled;
        self
    }
}

/// A child factory panicked while running on the scheduler thread.
///
/// The scheduler catches the unwind so one native child cannot take down the
/// VM. Higher runtime layers map this typed failure into their public spawn
/// error without asking callers to parse a diagnostic string.
#[derive(Debug)]
pub struct ChildFactoryPanic {
    message: String,
}

impl ChildFactoryPanic {
    pub(crate) fn new(message: String) -> Self {
        Self { message }
    }

    /// The bounded panic payload captured at the scheduler boundary.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for ChildFactoryPanic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "child factory panicked: {}", self.message)
    }
}

impl std::error::Error for ChildFactoryPanic {}

/// Result delivered for one scheduler-owned child admission.
pub type ChildResult = Result<ChildReceipt, ChildSpawnError>;

/// Inert proof that one admission seated its exact child.
///
/// This token exposes identity only. Runtime effects, sibling spawning,
/// resource ownership, and VM-global handles do not exist until the scheduler
/// accepts the successful builder result and converts this token into
/// [`ChildReceipt`].
pub struct ChildSeat {
    pid: Pid,
    generation: DirectoryGeneration,
    key: Arc<()>,
}

impl ChildSeat {
    /// Borrow the staged child's exact PID.
    #[must_use]
    pub fn pid(&self) -> &Pid {
        &self.pid
    }
}

/// Why the consuming ready terminal could not commit its exact child.
#[derive(Debug, thiserror::Error)]
pub enum ChildReadyError {
    /// The scheduler stopped before it could commit the terminal.
    #[error("the scheduler stopped before the child became ready")]
    SchedulerGone,
    /// The receipt no longer names the current admitted PID generation.
    #[error("the admitted child generation is no longer current")]
    StaleGeneration,
    /// The exact PendingSpawn execution owner could not publish Active.
    #[error("the admitted child generation could not be activated")]
    ActivationFailed,
    /// The predeclared parent was no longer linkable.
    #[error("the predeclared parent link could not be committed")]
    LinkFailed,
    /// The builder tried to finish a receipt before scheduler acceptance.
    #[error("the child receipt has not left its admission")]
    AdmissionIncomplete,
    /// The predeclared ready result receiver disappeared before delivery.
    #[error("the child ready result could not be delivered")]
    DeliveryFailed,
    /// Another pre-ready terminal won before the caller accepted the child.
    #[error("the child startup transaction already selected a terminal")]
    StartupTerminated,
}

type ChildReadyResult = Result<ChildReadyClaim, ChildReadyError>;

/// Buffered ownership transfer for an ordinary ready terminal.
///
/// Until the receiver consumes this value, dropping it closes the same PID
/// generation. External BEAM result delivery disarms the private claim because
/// that mailbox commit is already authoritative.
pub struct ChildReadyClaim {
    selected_release_prepared: bool,
    published_release: Option<SelectedStartupRelease>,
    published_cleanup: Option<ChildCleanupRequest>,
    pid: Option<Pid>,
    generation: DirectoryGeneration,
    runtime_slot: Arc<ResidentRuntimeSlot>,
    armed: bool,
}

impl ChildReadyClaim {
    /// Admit the existing release operation outside runtime owner loans.
    /// The same claim remains armed across parent destination retries. A fiber
    /// release only marks its startup park released; its runtime drive gate
    /// remains controlled by this original startup terminal until publication.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_selected_release(&mut self) -> Result<(), ChildReadyError> {
        if self.selected_release_prepared {
            return Ok(());
        }
        let mut slot = self
            .runtime_slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.armed || !slot.is_armed() || slot.cleanup.is_none() {
            return Err(ChildReadyError::StartupTerminated);
        }
        if slot.take_forced_ready_release_failure() {
            return Err(ChildReadyError::StartupTerminated);
        }
        let cleanup = slot.cleanup.as_ref().expect("qualified cleanup");
        match cleanup.kind {
            ChildExecutionKind::RustHost(_) => {}
            #[cfg(feature = "beam")]
            ChildExecutionKind::BeamIntent => return Err(ChildReadyError::AdmissionIncomplete),
            #[cfg(feature = "beam")]
            ChildExecutionKind::BeamFiber => {
                cleanup
                    .sender
                    .send(SpawnChildRequest::selected_release_startup_wait(
                        cleanup.pid.clone(),
                        cleanup.generation,
                        cleanup.kind,
                        Arc::downgrade(&self.runtime_slot),
                    ))
                    .map_err(|_| ChildReadyError::SchedulerGone)?;
            }
            #[cfg(not(feature = "beam"))]
            ChildExecutionKind::NativeFiber => {
                cleanup
                    .sender
                    .send(SpawnChildRequest::selected_release_startup_wait(
                        cleanup.pid.clone(),
                        cleanup.generation,
                        cleanup.kind,
                        Arc::downgrade(&self.runtime_slot),
                    ))
                    .map_err(|_| ChildReadyError::SchedulerGone)?;
            }
        }
        self.selected_release_prepared = true;
        Ok(())
    }

    /// Publish a preadmitted selected result while preserving the original claim.
    /// The closure contains only infallible destination and IP writes. Release
    /// enqueue, wake, cleanup destruction, and refusal occur outside this loan.
    pub(crate) fn try_publish_selected_with(
        &mut self,
        publish: impl FnOnce(),
    ) -> Result<(), ChildReadyError> {
        let mut slot = self
            .runtime_slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.selected_release_prepared {
            return Err(ChildReadyError::AdmissionIncomplete);
        }
        if !self.armed || !slot.is_armed() || slot.cleanup.is_none() {
            return Err(ChildReadyError::StartupTerminated);
        }
        publish();
        self.published_cleanup = slot.cleanup.take();
        self.published_release = slot.selected_release.take();
        slot.terminal = StartupTerminalState::Ready;
        self.armed = false;
        Ok(())
    }

    /// Retire the accepted ready source and notify only after all loans end.
    pub(crate) fn retire_selected_publication(mut self) -> std::thread::Result<()> {
        assert!(
            !self.armed && self.published_cleanup.is_some(),
            "selected ready publication retains its original cleanup source"
        );
        let mut first = None;
        if let Some(release) = self.published_release.take() {
            let sender = &self
                .published_cleanup
                .as_ref()
                .expect("published cleanup")
                .sender;
            if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Err(rejected) = sender.send(release.into_request()) {
                    // The first enqueue was admitted before publication. A
                    // sealed/disconnected owner now owns physical teardown.
                    drop(rejected.into_request());
                }
            })) {
                first = Some(incident);
            }
        }
        let notify = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.runtime_slot.changed.notify_one();
        }));
        if let Err(incident) = notify {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        self.runtime_slot.blocked.notify_all();
        let cleanup = self.published_cleanup.take();
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(cleanup)))
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn new(
        pid: Pid,
        generation: DirectoryGeneration,
        runtime_slot: Arc<ResidentRuntimeSlot>,
    ) -> Self {
        Self {
            selected_release_prepared: false,
            published_release: None,
            published_cleanup: None,
            pid: Some(pid),
            generation,
            runtime_slot,
            armed: true,
        }
    }

    /// Borrow the exact child PID while this claim retains cleanup ownership.
    ///
    /// # Panics
    ///
    /// Panics only if an internal caller observes a claim after consuming its
    /// move-only PID.
    #[must_use]
    pub fn pid(&self) -> &Pid {
        self.pid
            .as_ref()
            .expect("a ready claim can be consumed only once")
    }

    /// Force the next selected ready-release publication to fail, then pause
    /// its exact close before enqueueing it into the shutdown-fenced lane.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_force_next_selected_ready_release_failure(
        &self,
        reached: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        let mut state = self
            .runtime_slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(!state.force_ready_release_failure);
        state.force_ready_release_failure = true;
        assert!(
            state
                .close_enqueue_pause
                .replace(SelectedCloseEnqueuePause { reached, release })
                .is_none(),
            "one selected startup close pause may be armed at a time"
        );
    }

    /// Accept the child and disarm exact-generation cleanup.
    ///
    /// # Errors
    ///
    /// Returns [`ChildReadyError::StartupTerminated`] when failure,
    /// cancellation, or close selected the shared startup terminal first.
    pub fn consume(self) -> Result<Pid, ChildReadyError> {
        self.consume_terminal().map(|(pid, _)| pid)
    }

    /// Accept the child and retain its non-owning spawn-link witness.
    ///
    /// # Errors
    ///
    /// Returns [`ChildReadyError::StartupTerminated`] when failure,
    /// cancellation, or close selected the shared startup terminal first.
    #[doc(hidden)]
    pub fn consume_with_link_witness(self) -> Result<(Pid, ProcessLinkWitness), ChildReadyError> {
        let (pid, generation) = self.consume_terminal()?;
        let witness = ProcessLinkWitness {
            pid: pid.clone(),
            generation,
        };
        Ok((pid, witness))
    }

    fn consume_terminal(mut self) -> Result<(Pid, DirectoryGeneration), ChildReadyError> {
        if self.selected_release_prepared {
            self.try_publish_selected_with(|| {})?;
            let pid = self.pid.take().expect("one original ready PID");
            let generation = self.generation;
            if let Err(incident) = self.retire_selected_publication() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return Ok((pid, generation));
        }
        if !self.runtime_slot.accept_ready() {
            self.armed = false;
            self.pid.take();
            return Err(ChildReadyError::StartupTerminated);
        }
        self.armed = false;
        let pid = self
            .pid
            .take()
            .expect("a ready claim can be consumed only once");
        let generation = self.generation;
        Ok((pid, generation))
    }

    fn disarm_for_immediate_close(&mut self) -> Option<OwnerChildClose> {
        let close = self
            .runtime_slot
            .claim_close_for_owner(ChildCloseReason::Kill);
        self.armed = false;
        self.pid.take();
        close
    }
}

impl Drop for ChildReadyClaim {
    fn drop(&mut self) {
        if self.armed {
            self.runtime_slot.close();
            self.armed = false;
        }
        self.pid.take();
    }
}

/// Result of the single ready terminal before its internal acknowledgement.
///
/// The acknowledgement carries a move-only claim. Buffering it is not caller
/// acceptance: losing the receiver drops the claim and closes the exact
/// generation.
pub(crate) struct ChildReadyTerminal {
    result: ChildReadyResult,
    owner_close: Option<OwnerChildClose>,
}

impl ChildReadyTerminal {
    fn failed_with_owner_close(
        error: ChildReadyError,
        owner_close: Option<OwnerChildClose>,
    ) -> Self {
        Self {
            result: Err(error),
            owner_close,
        }
    }

    fn committed(claim: ChildReadyClaim) -> Self {
        Self {
            result: Ok(claim),
            owner_close: None,
        }
    }

    /// Take the failed terminal's owner-side cleanup before publishing error.
    pub(crate) fn take_failure_close(&mut self) -> Option<OwnerChildClose> {
        if self.result.is_err() {
            self.owner_close.take()
        } else {
            None
        }
    }

    /// Deliver the private acknowledgement and report whether the exact child
    /// must close.
    pub(crate) fn acknowledge(self, reply: ChildReadyReply) -> Option<OwnerChildClose> {
        match reply.send(self.result) {
            Ok(()) | Err(Err(_)) => self.owner_close,
            Err(Ok(mut claim)) => claim.disarm_for_immediate_close().or(self.owner_close),
        }
    }
}

pub(crate) enum ChildReadyReply {
    Async(tokio::sync::oneshot::Sender<ChildReadyResult>),
    Blocking(std::sync::mpsc::Sender<ChildReadyResult>),
}

impl ChildReadyReply {
    pub(crate) fn is_closed(&self) -> bool {
        match self {
            Self::Async(reply) => reply.is_closed(),
            Self::Blocking(_) => false,
        }
    }

    // Rejection returns the original move-only ready claim without allocating
    // or dropping its exact-generation close authority inside the channel.
    #[allow(clippy::result_large_err)]
    pub(crate) fn send(self, result: ChildReadyResult) -> Result<(), ChildReadyResult> {
        match self {
            Self::Async(reply) => reply.send(result),
            Self::Blocking(reply) => reply.send(result).map_err(|error| error.0),
        }
    }
}

type ChildActivationResult = Result<ChildActivationClaim, ChildReadyError>;

pub(crate) enum ChildActivationReply {
    Async(tokio::sync::oneshot::Sender<ChildActivationResult>),
    Blocking(std::sync::mpsc::Sender<ChildActivationResult>),
}

impl ChildActivationReply {
    pub(crate) fn is_closed(&self) -> bool {
        match self {
            Self::Async(reply) => reply.is_closed(),
            Self::Blocking(_) => false,
        }
    }

    pub(crate) fn send(self, result: ChildActivationResult) -> Result<(), ChildActivationResult> {
        match self {
            Self::Async(reply) => reply.send(result),
            Self::Blocking(reply) => reply.send(result).map_err(|error| error.0),
        }
    }
}

/// Buffered activation ownership for one exact PendingSpawn generation.
///
/// Merely sending this value does not let the installed body run. The receiver
/// consumes it in the poll that returns the active receipt; consumption opens
/// the drive gate and queues the owner-side release. Dropping it instead keeps
/// the gate closed and requests exact-generation cleanup.
pub struct ChildActivationClaim {
    pid: Option<Pid>,
    generation: DirectoryGeneration,
    kind: ChildExecutionKind,
    drive_gate: ChildDriveGate,
    runtime_slot: Arc<ResidentRuntimeSlot>,
    armed: bool,
}

impl ChildActivationClaim {
    pub(crate) fn new(
        pid: Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
        drive_gate: ChildDriveGate,
        runtime_slot: Arc<ResidentRuntimeSlot>,
    ) -> Self {
        Self {
            pid: Some(pid),
            generation,
            kind,
            drive_gate,
            runtime_slot,
            armed: true,
        }
    }

    fn consume(mut self, installation: ResidentRuntimeInstallation) -> Result<(), ChildReadyError> {
        let pid = self
            .pid
            .as_ref()
            .expect("an activation claim can be consumed only once");
        if !self.runtime_slot.matches_exact(pid, self.generation) {
            return Err(ChildReadyError::StaleGeneration);
        }
        self.runtime_slot
            .send_release_drive(self.kind, self.drive_gate.clone())?;
        if !installation.release(&self.drive_gate) {
            return Err(ChildReadyError::ActivationFailed);
        }
        self.pid.take();
        self.armed = false;
        Ok(())
    }

    pub(crate) fn disarm_for_immediate_close(&mut self) -> Option<OwnerChildClose> {
        self.pid.take();
        let close = self
            .runtime_slot
            .claim_close_for_owner(ChildCloseReason::Kill);
        self.armed = false;
        close
    }
}

impl Drop for ChildActivationClaim {
    fn drop(&mut self) {
        if self.armed {
            self.runtime_slot.close();
            self.armed = false;
        }
        self.pid.take();
    }
}

const CHILD_REQUEST_PENDING: u8 = 0;
const CHILD_REQUEST_ACCEPTED: u8 = 1;
const CHILD_REQUEST_CANCELED: u8 = 2;

pub(crate) struct ChildRequestAcceptance {
    state: std::sync::atomic::AtomicU8,
}

impl ChildRequestAcceptance {
    fn pending() -> Arc<Self> {
        Arc::new(Self {
            state: std::sync::atomic::AtomicU8::new(CHILD_REQUEST_PENDING),
        })
    }

    fn try_accept(&self) -> bool {
        self.state
            .compare_exchange(
                CHILD_REQUEST_PENDING,
                CHILD_REQUEST_ACCEPTED,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
    }

    fn cancel(&self) {
        let _ = self.state.compare_exchange(
            CHILD_REQUEST_PENDING,
            CHILD_REQUEST_CANCELED,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
        );
    }
}

/// Awaitable result for one child admission request.
///
/// Dropping this value before scheduler acceptance cancels the queued request
/// without reserving a PID or running its builder.
#[must_use = "dropping a pending child reply cancels its admission request"]
pub struct ChildReplyFuture {
    receiver: tokio::sync::oneshot::Receiver<ChildResult>,
    acceptance: Arc<ChildRequestAcceptance>,
    runtime_installer: Option<ResidentRuntimeInstaller>,
}

impl std::future::Future for ChildReplyFuture {
    type Output = Result<ChildResult, tokio::sync::oneshot::error::RecvError>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let this = self.get_mut();
        match std::pin::Pin::new(&mut this.receiver).poll(context) {
            std::task::Poll::Ready(Ok(Ok(mut receipt))) => {
                if let Err(error) = receipt.bind_runtime_installer(
                    this.runtime_installer
                        .take()
                        .expect("one child reply owns one runtime installer"),
                ) {
                    return std::task::Poll::Ready(Ok(Err(Box::new(error))));
                }
                std::task::Poll::Ready(Ok(Ok(receipt)))
            }
            std::task::Poll::Ready(result) => {
                this.runtime_installer.take();
                std::task::Poll::Ready(result)
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl Drop for ChildReplyFuture {
    fn drop(&mut self) {
        self.acceptance.cancel();
    }
}

/// Blocking result receiver for one child admission request.
///
/// Dropping this value before scheduler acceptance cancels the queued request
/// without reserving a PID or running its builder.
#[must_use = "dropping a pending child reply cancels its admission request"]
pub struct ChildReplyReceiver {
    receiver: std::sync::mpsc::Receiver<ChildResult>,
    acceptance: Arc<ChildRequestAcceptance>,
    runtime_installer: std::sync::Mutex<Option<ResidentRuntimeInstaller>>,
}

impl ChildReplyReceiver {
    fn bind_runtime(&self, result: ChildResult) -> ChildResult {
        match result {
            Ok(mut receipt) => {
                if let Err(error) = receipt.bind_runtime_installer(
                    self.runtime_installer
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take()
                        .expect("one child reply owns one runtime installer"),
                ) {
                    Err(Box::new(error))
                } else {
                    Ok(receipt)
                }
            }
            Err(error) => {
                self.runtime_installer
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                Err(error)
            }
        }
    }

    /// Wait for scheduler acceptance and the builder result.
    ///
    /// # Errors
    ///
    /// Returns [`std::sync::mpsc::RecvError`] when the scheduler drops the
    /// accepted reply lane without selecting a child result.
    pub fn recv(&self) -> Result<ChildResult, std::sync::mpsc::RecvError> {
        self.receiver.recv().map(|result| self.bind_runtime(result))
    }

    /// Wait up to `timeout` for scheduler acceptance and the builder result.
    ///
    /// # Errors
    ///
    /// Returns the channel's disconnected or timeout terminal when no child
    /// result becomes available within `timeout`.
    pub fn recv_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<ChildResult, std::sync::mpsc::RecvTimeoutError> {
        self.receiver
            .recv_timeout(timeout)
            .map(|result| self.bind_runtime(result))
    }

    /// Probe for a scheduler result without blocking.
    ///
    /// # Errors
    ///
    /// Returns the channel's empty or disconnected terminal when no child
    /// result is immediately available.
    pub fn try_recv(&self) -> Result<ChildResult, std::sync::mpsc::TryRecvError> {
        self.receiver
            .try_recv()
            .map(|result| self.bind_runtime(result))
    }
}

impl Drop for ChildReplyReceiver {
    fn drop(&mut self) {
        self.acceptance.cancel();
    }
}

pub(crate) enum SpawnChildReply {
    Async {
        reply: tokio::sync::oneshot::Sender<ChildResult>,
        acceptance: Arc<ChildRequestAcceptance>,
    },
    Blocking {
        reply: std::sync::mpsc::Sender<ChildResult>,
        acceptance: Arc<ChildRequestAcceptance>,
    },
}

pub(crate) enum AcceptedSpawnChildReply {
    Async(tokio::sync::oneshot::Sender<ChildResult>),
    Blocking(std::sync::mpsc::Sender<ChildResult>),
}

impl SpawnChildReply {
    pub(crate) fn try_accept(self) -> Result<AcceptedSpawnChildReply, Self> {
        let accepted = match &self {
            Self::Async { acceptance, .. } | Self::Blocking { acceptance, .. } => {
                acceptance.try_accept()
            }
        };
        if !accepted {
            return Err(self);
        }
        Ok(match self {
            Self::Async { reply, .. } => AcceptedSpawnChildReply::Async(reply),
            Self::Blocking { reply, .. } => AcceptedSpawnChildReply::Blocking(reply),
        })
    }
}

impl AcceptedSpawnChildReply {
    /// Deliver the sole accepted result, returning its cleanup owner when the
    /// receiver disappeared after acceptance.
    pub(crate) fn send(self, result: ChildResult) -> Result<(), Box<ChildResult>> {
        match self {
            Self::Async(reply) => reply.send(result).map_err(Box::new),
            Self::Blocking(reply) => reply.send(result).map_err(|error| Box::new(error.0)),
        }
    }
}

#[derive(Clone)]
pub(crate) struct ChildRequester {
    observed: ExactRequesterObservation,
    directory: Arc<dreamvm_process::PidDirectory>,
}

pub(crate) fn resolve_child_request_link(
    kernel: &crate::ProcessKernel,
    requester: Option<&ChildRequester>,
    ready_link: Option<ReadyLinkAuthority>,
    witness: Option<ProcessLinkWitness>,
) -> Result<Option<ReadyLinkAuthority>, ChildAdmissionError> {
    let directory = kernel.state().pid_directory_handle();
    if requester.is_some_and(|requester| {
        !Arc::ptr_eq(&requester.directory, &directory)
            || !requester
                .observed
                .is_current_in_kernel(kernel, &requester.directory)
    }) {
        return Err(ChildAdmissionError::RequesterGone);
    }
    let link = match (ready_link, witness) {
        (Some(_), Some(_)) => return Err(ChildAdmissionError::UnboundLink),
        (Some(link), None) => link,
        (None, Some(witness)) => {
            if directory.directory_generation(&witness.pid) != Some(witness.generation) {
                return Err(ChildAdmissionError::RequesterGone);
            }
            let observed = match directory.resolve_route(&witness.pid) {
                Ok(route) if route.key().directory_generation() == witness.generation => {
                    ExactRequesterObservation::Routed(route)
                }
                Err(dreamvm_process::PidMigrationError::RoutesDisabled) => {
                    let key =
                        LocalPidKey::validated(kernel.state().identity_domain(), &witness.pid)
                            .filter(|key| {
                                kernel.matches_local_resident_observation(
                                    &witness.pid,
                                    key,
                                    witness.generation,
                                )
                            })
                            .ok_or(ChildAdmissionError::RequesterGone)?;
                    ExactRequesterObservation::Local {
                        pid: witness.pid,
                        key,
                        generation: witness.generation,
                    }
                }
                Ok(_) | Err(_) => return Err(ChildAdmissionError::RequesterGone),
            };
            ReadyLinkAuthority {
                observed,
                directory,
            }
        }
        (None, None) => return Ok(None),
    };
    if !link.is_current() {
        return Err(ChildAdmissionError::RequesterGone);
    }
    Ok(Some(link))
}

/// Immutable source cohort retained by the existing child lifecycle lane.
/// Its requester route binds the original parent generation, not a wire PID.
#[cfg(feature = "beam")]
pub(crate) struct SelectedBeamBirthSource {
    pub(crate) lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    pub(crate) requester: dreamvm_process::ResolvedPidRoute,
    pub(crate) requester_directory: Arc<dreamvm_process::PidDirectory>,
    pub(crate) proc_routes: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    pub(crate) trace_inheritance: Option<dreamvm_trace::registry::SelectedLinkTraceInheritance>,
    pub(crate) parent_seq_trace: Option<crate::resident_store::PendingBeamSeqTrace>,
    pub(crate) request: dreamvm_process::SelectedLocalSpawnRequest,
    pub(crate) request_ref: Option<dreamvm_term::Ref>,
    pub(crate) group_leader: Pid,
    pub(crate) trace_flags: Option<u32>,
    pub(crate) arguments: dreamvm_process::SpawnIntentArgs,
    pub(crate) monitor_tag: Option<OwnedTerm>,
    pub(crate) seq_trace: Option<crate::resident_store::PendingBeamSeqTrace>,
}

/// The source remains available on effect-free target admission refusal.
#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "the admitted move-only source stays inline without a new fallible allocation"
)]
pub(crate) enum SelectedBeamBirthReply {
    Accepted(SelectedBeamBirthReceipt),
    Refused(SelectedBeamBirthSource),
    RequesterGone(SelectedBeamBirthSource),
}

/// The same startup cleanup baton changes purpose at parent publication.
#[cfg(feature = "beam")]
enum BeamBirthReceiptPhase {
    BeforeReply,
    ReplyPublished,
}

/// Move-only response of one target-owner birth transaction.
/// Before publication, dropping it closes the exact gated child. Afterwards,
/// cleanup requests gate release rather than killing a successfully born child.
#[cfg(feature = "beam")]
pub(crate) struct SelectedBeamBirthReceipt {
    pub(crate) pid: Pid,
    pub(crate) generation: DirectoryGeneration,
    pub(crate) source: Option<SelectedBeamBirthSource>,
    cleanup: Option<ChildCleanupRequest>,
    drive_gate: ChildDriveGate,
    phase: BeamBirthReceiptPhase,
    acknowledgement: Option<SelectedBeamBirthAcknowledgement>,
}

#[cfg(feature = "beam")]
impl SelectedBeamBirthReceipt {
    pub(crate) fn prepare(
        pid: Pid,
        generation: DirectoryGeneration,
        source: SelectedBeamBirthSource,
        sender: ChildRequestSender,
    ) -> (Self, ExactChildCleanup) {
        let cleanup =
            ExactChildCleanup::new(pid.clone(), generation, ChildExecutionKind::BeamIntent);
        let drive_gate = ChildDriveGate::closed();
        cleanup.bind_drive_gate(drive_gate.clone());
        let receipt = Self {
            pid: pid.clone(),
            generation,
            source: Some(source),
            cleanup: Some(ChildCleanupRequest {
                retired_release: None,
                pid,
                generation,
                kind: ChildExecutionKind::BeamIntent,
                sender,
                ticket: cleanup.ticket.clone(),
            }),
            drive_gate,
            phase: BeamBirthReceiptPhase::BeforeReply,
            acknowledgement: None,
        };
        (receipt, cleanup)
    }

    /// A failed PID publication remains private to the original seat rollback.
    pub(crate) fn disarm_private_rollback(&mut self) {
        self.cleanup.take();
    }

    pub(crate) fn into_source(mut self) -> SelectedBeamBirthSource {
        assert!(self.cleanup.is_none());
        self.source
            .take()
            .expect("birth receipt retains its source cohort")
    }

    /// Prepare the final child token before any parent semantic publication.
    pub(crate) fn prepare_acknowledgement(
        &mut self,
        seq_trace: Option<crate::resident_store::PendingBeamSeqTrace>,
        trace_flags: Option<u32>,
    ) {
        assert!(matches!(self.phase, BeamBirthReceiptPhase::BeforeReply));
        assert!(self.acknowledgement.is_none());
        let lifecycle = self
            .source
            .as_mut()
            .expect("the accepted birth retains its original source")
            .lifecycle
            .take();
        self.acknowledgement = Some(SelectedBeamBirthAcknowledgement {
            lifecycle,
            seq_trace,
            trace_flags,
        });
    }

    /// Borrow the original prepared ACK admission for parent publication.
    /// No permission is minted; final target ACK consumes this same permit.
    pub(crate) fn parent_publication_permit(
        &self,
    ) -> Option<&dreamvm_resources::trace_lifecycle::TraceLifecyclePermit> {
        self.acknowledgement
            .as_ref()
            .and_then(|ack| ack.lifecycle.as_ref())
    }

    pub(crate) fn reply_published(&mut self) {
        assert!(self.acknowledgement.is_some());
        self.phase = BeamBirthReceiptPhase::ReplyPublished;
    }

    /// Accepted enqueue moves the complete acknowledgement once. Refusal
    /// returns its original detached sources to this same completion receipt.
    pub(crate) fn try_release(&mut self) -> bool {
        assert!(matches!(self.phase, BeamBirthReceiptPhase::ReplyPublished));
        let Some(cleanup) = self.cleanup.as_ref() else {
            return true;
        };
        let request = SpawnChildRequest(SpawnChildRequestKind::BeamBirthRelease {
            pid: self.pid.clone(),
            generation: self.generation,
            drive_gate: self.drive_gate.clone(),
            acknowledgement: self
                .acknowledgement
                .take()
                .expect("one prepared birth acknowledgement"),
        });
        if let Err(error) = cleanup.sender.send(request) {
            let SpawnChildRequestKind::BeamBirthRelease {
                acknowledgement, ..
            } = error.into_request().into_kind()
            else {
                unreachable!("the existing lane returns the original birth acknowledgement")
            };
            let mut acknowledgement = acknowledgement;
            if let Some(permit) = acknowledgement.lifecycle.take() {
                cleanup.ticket.retain_lifecycle(permit);
            }
            self.acknowledgement = Some(acknowledgement);
            // This lane is unbounded. Its only refusal proves sealed ingress
            // or a disconnected receiver, so target teardown owns the seat.
            self.cleanup.take();
            return true;
        }
        self.cleanup.take();
        true
    }
}

#[cfg(feature = "beam")]
impl Drop for SelectedBeamBirthReceipt {
    fn drop(&mut self) {
        if matches!(self.phase, BeamBirthReceiptPhase::ReplyPublished) {
            // A successfully published unlinked child belongs to the runtime,
            // even if its caller exits before consuming the acknowledgement.
            let _ = self.try_release();
            // This unbounded mpsc lane refuses only after its ingress is sealed
            // or its receiver is disconnected. Target teardown then owns the
            // gated seat. Never reinterpret an
            // already published birth as a cancellation of the child.
            self.cleanup.take();
            return;
        }
        if let Some(cleanup) = self.cleanup.take() {
            let permit = self
                .acknowledgement
                .as_mut()
                .and_then(|ack| ack.lifecycle.take())
                .or_else(|| {
                    self.source
                        .as_mut()
                        .and_then(|source| source.lifecycle.take())
                });
            if let Some(permit) = permit {
                cleanup.ticket.retain_lifecycle(permit);
            }
            cleanup.close();
        }
    }
}

impl ExactChildCleanup {
    pub(crate) fn take_lifecycle(
        &self,
    ) -> Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit> {
        self.ticket.take_lifecycle()
    }
}

#[cfg(feature = "beam")]
impl ExactChildCleanup {
    pub(crate) fn beam_birth_reply_pending(&self) -> bool {
        self.kind == ChildExecutionKind::BeamIntent
            && !self
                .ticket
                .claimed
                .load(std::sync::atomic::Ordering::Acquire)
            && !self.drive_allowed()
    }
}
#[cfg(feature = "beam")]
pub(crate) struct BeamBirthRequest {
    pub(crate) source: SelectedBeamBirthSource,
    pub(crate) reply: tokio::sync::oneshot::Sender<SelectedBeamBirthReply>,
}

pub(crate) struct AdmitChildRequest {
    pub(crate) opts: SpawnOpts,
    pub(crate) builder: ChildBuilder,
    pub(crate) runtime_receiver: ResidentRuntimeReceiver,
    pub(crate) ready_link: Option<ReadyLinkAuthority>,
    pub(crate) ready_link_witness: Option<ProcessLinkWitness>,
    pub(crate) requester: Option<Box<ChildRequester>>,
    pub(crate) reply: SpawnChildReply,
}

#[allow(
    clippy::large_enum_variant,
    reason = "inline small ingress variants avoid extra heap allocation"
)]
pub(crate) enum SpawnChildRequestKind {
    #[cfg(feature = "beam")]
    BeamBirthRelease {
        pid: Pid,
        generation: DirectoryGeneration,
        drive_gate: ChildDriveGate,
        acknowledgement: SelectedBeamBirthAcknowledgement,
    },
    #[cfg(feature = "beam")]
    BeamBirth(Box<BeamBirthRequest>),
    Admit(Box<AdmitChildRequest>),
    Close {
        retired_release: Option<SelectedStartupRelease>,
        pid: Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
        reason: ChildCloseReason,
        ticket: Arc<StartupCloseTicket>,
    },
    Activate {
        pid: Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
        drive_gate: ChildDriveGate,
        runtime_slot: Arc<ResidentRuntimeSlot>,
        reply: ChildActivationReply,
    },
    ReleaseDrive {
        pid: Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
        drive_gate: ChildDriveGate,
    },
    ReleaseStartupWait {
        pid: Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
        runtime_slot: Option<std::sync::Weak<ResidentRuntimeSlot>>,
    },
    FinishReady {
        pid: Pid,
        generation: DirectoryGeneration,
        link_to: Option<ReadyLinkAuthority>,
        runtime_slot: Arc<ResidentRuntimeSlot>,
        reply: ChildReadyReply,
    },
}

/// A scheduler request to create or reap a native child process.
///
/// Use [`Self::new_async`] from an async caller and [`Self::new_blocking`] from
/// an explicitly blocking API. Successful replies carry the exact
/// [`ChildReceipt`] cleanup owner through the initialization handshake.
pub struct SpawnChildRequest(SpawnChildRequestKind);

const _: () = assert!(core::mem::size_of::<SpawnChildRequest>() <= 208);

impl SpawnChildRequest {
    pub(crate) fn from_kind(kind: SpawnChildRequestKind) -> Self {
        Self(kind)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn selected_beam_birth(
        source: SelectedBeamBirthSource,
    ) -> (Self, tokio::sync::oneshot::Receiver<SelectedBeamBirthReply>) {
        let (reply, receiver) = tokio::sync::oneshot::channel();
        (
            Self(SpawnChildRequestKind::BeamBirth(Box::new(
                BeamBirthRequest { source, reply },
            ))),
            receiver,
        )
    }

    /// Build a request whose reply can be awaited without blocking a Tokio
    /// worker.
    pub fn new_async(plan: ChildPlan) -> (Self, ChildReplyFuture) {
        let ChildPlan {
            opts,
            builder,
            runtime_installer,
            runtime_receiver,
            ready_link_witness,
        } = plan;
        let (reply, receiver) = tokio::sync::oneshot::channel();
        let acceptance = ChildRequestAcceptance::pending();
        (
            Self(SpawnChildRequestKind::Admit(Box::new(AdmitChildRequest {
                opts,
                builder,
                runtime_receiver,
                ready_link: None,
                ready_link_witness,
                requester: None,
                reply: SpawnChildReply::Async {
                    reply,
                    acceptance: Arc::clone(&acceptance),
                },
            }))),
            ChildReplyFuture {
                receiver,
                acceptance,
                runtime_installer: Some(runtime_installer),
            },
        )
    }

    /// Build a request for an explicitly blocking caller.
    pub fn new_blocking(plan: ChildPlan) -> (Self, ChildReplyReceiver) {
        let ChildPlan {
            opts,
            builder,
            runtime_installer,
            runtime_receiver,
            ready_link_witness,
        } = plan;
        let (reply, receiver) = std::sync::mpsc::channel();
        let acceptance = ChildRequestAcceptance::pending();
        (
            Self(SpawnChildRequestKind::Admit(Box::new(AdmitChildRequest {
                opts,
                builder,
                runtime_receiver,
                ready_link: None,
                ready_link_witness,
                requester: None,
                reply: SpawnChildReply::Blocking {
                    reply,
                    acceptance: Arc::clone(&acceptance),
                },
            }))),
            ChildReplyReceiver {
                receiver,
                acceptance,
                runtime_installer: std::sync::Mutex::new(Some(runtime_installer)),
            },
        )
    }

    /// Original ordinary BEAM startup controls follow the current resident.
    #[cfg(feature = "beam")]
    pub(crate) fn beam_owner_target(&self) -> Option<(&Pid, DirectoryGeneration)> {
        match &self.0 {
            SpawnChildRequestKind::BeamBirthRelease {
                pid, generation, ..
            }
            | SpawnChildRequestKind::Close {
                pid,
                generation,
                kind: ChildExecutionKind::BeamIntent,
                ..
            } => Some((pid, *generation)),
            _ => None,
        }
    }

    pub(crate) fn into_kind(self) -> SpawnChildRequestKind {
        self.0
    }

    fn bind_requester(mut self, requester: ChildRequester, ready_link: bool) -> Self {
        match &mut self.0 {
            SpawnChildRequestKind::Admit(admit) => {
                assert!(
                    admit.requester.is_none(),
                    "one child request has one exact requester"
                );
                assert!(
                    admit.ready_link.is_none(),
                    "an unbound request cannot carry a ready link"
                );
                if ready_link {
                    admit.ready_link = Some(ReadyLinkAuthority {
                        observed: requester.observed.clone(),
                        directory: Arc::clone(&requester.directory),
                    });
                }
                admit.requester = Some(Box::new(requester));
            }
            #[cfg(feature = "beam")]
            SpawnChildRequestKind::BeamBirth(_)
            | SpawnChildRequestKind::BeamBirthRelease { .. } => {
                panic!("BEAM birth already carries its exact requester route")
            }
            SpawnChildRequestKind::Close { .. }
            | SpawnChildRequestKind::Activate { .. }
            | SpawnChildRequestKind::ReleaseDrive { .. }
            | SpawnChildRequestKind::ReleaseStartupWait { .. }
            | SpawnChildRequestKind::FinishReady { .. } => {
                panic!("resident child authority applies only to admission")
            }
        }
        self
    }

    fn close(
        pid: Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
        reason: ChildCloseReason,
        ticket: Arc<StartupCloseTicket>,
    ) -> Self {
        Self(SpawnChildRequestKind::Close {
            retired_release: None,
            pid,
            generation,
            kind,
            reason,
            ticket,
        })
    }

    /// Settle any exact startup-close ownership when the scheduler request
    /// receiver has already stopped.
    pub(crate) fn reject_scheduler_stopped(self) {
        if let SpawnChildRequestKind::Close { reason, ticket, .. } = self.0 {
            settle_disconnected_child_close(reason, ticket);
        }
    }

    fn activate(
        pid: Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
        drive_gate: ChildDriveGate,
        runtime_slot: Arc<ResidentRuntimeSlot>,
        reply: ChildActivationReply,
    ) -> Self {
        Self(SpawnChildRequestKind::Activate {
            pid,
            generation,
            kind,
            drive_gate,
            runtime_slot,
            reply,
        })
    }

    pub(crate) fn release_drive(
        pid: Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
        drive_gate: ChildDriveGate,
    ) -> Self {
        Self(SpawnChildRequestKind::ReleaseDrive {
            pid,
            generation,
            kind,
            drive_gate,
        })
    }

    fn with_retired_release(mut self, release: Option<SelectedStartupRelease>) -> Self {
        let SpawnChildRequestKind::Close {
            retired_release, ..
        } = &mut self.0
        else {
            unreachable!("retired release belongs to the same close carrier");
        };
        *retired_release = release;
        self
    }

    fn selected_release_startup_wait(
        pid: Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
        runtime_slot: std::sync::Weak<ResidentRuntimeSlot>,
    ) -> Self {
        Self(SpawnChildRequestKind::ReleaseStartupWait {
            pid,
            generation,
            kind,
            runtime_slot: Some(runtime_slot),
        })
    }

    fn release_startup_wait(
        pid: Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
    ) -> Self {
        Self(SpawnChildRequestKind::ReleaseStartupWait {
            pid,
            generation,
            kind,
            runtime_slot: None,
        })
    }

    pub(crate) fn finish_ready(
        pid: Pid,
        generation: DirectoryGeneration,
        link_to: Option<ReadyLinkAuthority>,
        runtime_slot: Arc<ResidentRuntimeSlot>,
        reply: ChildReadyReply,
    ) -> Self {
        Self(SpawnChildRequestKind::FinishReady {
            pid,
            generation,
            link_to,
            runtime_slot,
            reply,
        })
    }
}

/// Shutdown-fenced sender for scheduler-owned child lifecycle requests.
///
/// The wrapper prevents a retained startup or cleanup authority from
/// publishing after the scheduler has sealed and drained its request lane.
#[derive(Clone)]
pub struct ChildRequestSender {
    sender: std::sync::mpsc::Sender<SpawnChildRequest>,
    ingress_gate: dreamvm_node_substrate::SelectedIngressGate,
    doorbell: Option<Arc<dreamvm_resources::scheduler_doorbell::SchedulerDoorbell>>,
    owner_wake: Option<Arc<tokio::sync::Notify>>,
}

/// Exact child lifecycle request rejected by the scheduler ingress lane.
///
/// Boxing keeps the error path pointer-sized while preserving the complete
/// move-only request for purpose-specific settlement.
#[must_use = "a rejected child request must be recovered and settled"]
pub struct ChildRequestEnqueueError(Box<SpawnChildRequest>);

impl ChildRequestEnqueueError {
    /// Recover the exact request rejected before scheduler publication.
    #[must_use]
    pub fn into_request(self) -> SpawnChildRequest {
        *self.0
    }
}

impl core::fmt::Debug for ChildRequestEnqueueError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ChildRequestEnqueueError")
            .finish_non_exhaustive()
    }
}

impl core::fmt::Display for ChildRequestEnqueueError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("the scheduler stopped accepting child requests")
    }
}

impl std::error::Error for ChildRequestEnqueueError {}

impl ChildRequestSender {
    /// Forward an original receiver-owned request without admitting a new
    /// lifecycle operation after the shared shutdown gate seals.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "failed forwarding returns the original admitted request without a new allocation or lifecycle admission"
    )]
    pub(crate) fn forward_admitted(
        &self,
        request: SpawnChildRequest,
    ) -> Result<(), SpawnChildRequest> {
        self.sender.send(request).map_err(|error| error.0)?;
        self.notify_owner();
        Ok(())
    }

    #[doc(hidden)]
    pub fn new(
        sender: std::sync::mpsc::Sender<SpawnChildRequest>,

        ingress_gate: dreamvm_node_substrate::SelectedIngressGate,
    ) -> Self {
        Self {
            sender,
            ingress_gate,
            doorbell: None,
            owner_wake: None,
        }
    }

    /// Bind the destination home's notice to this existing request lane.
    #[must_use]
    pub fn with_doorbell(
        mut self,
        doorbell: Arc<dreamvm_resources::scheduler_doorbell::SchedulerDoorbell>,
    ) -> Self {
        self.doorbell = Some(doorbell);
        self
    }

    /// Reuse the owning kernel's ingress wake for accepted lifecycle work.
    pub(crate) fn with_owner_wake(mut self, wake: Arc<tokio::sync::Notify>) -> Self {
        self.owner_wake = Some(wake);
        self
    }

    fn notify_owner(&self) {
        if let Some(doorbell) = &self.doorbell {
            doorbell.ring();
        }
        if let Some(wake) = &self.owner_wake {
            wake.notify_one();
        }
    }

    /// Queue one request before scheduler shutdown seals the lifecycle lane.
    ///
    /// # Errors
    ///
    /// Returns the exact request when the scheduler has sealed or disconnected
    /// the lane.
    ///
    /// # Panics
    ///
    /// Panics if the shutdown gate invokes its one-shot enqueue repeatedly
    /// or a rejected enqueue loses its retained request.
    pub fn send(&self, request: SpawnChildRequest) -> Result<(), ChildRequestEnqueueError> {
        {
            let mut pending = Some(request);
            let accepted = self.ingress_gate.with_open(|| {
                match self.sender.send(
                    pending
                        .take()
                        .expect("one shutdown-fenced child request enqueue"),
                ) {
                    Ok(()) => true,
                    Err(error) => {
                        pending = Some(error.0);
                        false
                    }
                }
            });
            if accepted == Some(true) {
                self.notify_owner();
                Ok(())
            } else {
                Err(ChildRequestEnqueueError(Box::new(pending.take().expect(
                    "a rejected child lane preserves its exact request",
                ))))
            }
        }
    }

    /// Run one selected child publication while shutdown admission is held
    /// open, without recursively acquiring the shared ingress gate.
    /// The closure reports whether its raw enqueue actually publishes work.
    fn with_open_raw(
        &self,
        publish: impl FnOnce(&std::sync::mpsc::Sender<SpawnChildRequest>) -> bool,
    ) -> Option<bool> {
        let result = self.ingress_gate.with_open(|| publish(&self.sender));
        if result == Some(true) {
            self.notify_owner();
        }
        result
    }
}

pub(crate) enum ChildCloseReason {
    Kill,

    Owned(dreamvm_process::SelectedStartupCloseReason),

    Source(dreamvm_node_substrate::SelectedNativeExitSource),
}

/// Generation-bound child-request lane for one seated resident.
///
/// The raw scheduler sender remains hidden. Retaining this handle past parent
/// exit or PID reuse cannot submit work for the replacement generation.
#[derive(Clone)]
pub struct ResidentChildSpawner {
    sender: ChildRequestSender,
    parent: ExactRequesterObservation,
    directory: Arc<dreamvm_process::PidDirectory>,
}

impl ResidentChildSpawner {
    pub(crate) fn new(
        sender: ChildRequestSender,
        parent: Pid,
        parent_key: LocalPidKey,
        generation: DirectoryGeneration,
        directory: Arc<dreamvm_process::PidDirectory>,
    ) -> Self {
        let parent = match directory.resolve_route(&parent) {
            Ok(route) => {
                assert_eq!(
                    route.key().directory_generation(),
                    generation,
                    "a seated resident runtime binds its exact directory generation"
                );
                ExactRequesterObservation::Routed(route)
            }
            Err(dreamvm_process::PidMigrationError::RoutesDisabled) => {
                ExactRequesterObservation::Local {
                    pid: parent,
                    key: parent_key,
                    generation,
                }
            }
            Err(error) => panic!("a seated resident retains exact PID identity: {error:?}"),
        };
        Self {
            sender,
            parent,
            directory,
        }
    }

    /// Submit one exact child request while the requester generation is live.
    ///
    /// # Errors
    ///
    /// Returns [`ChildRequestSendError::RequesterGone`] when the requester is
    /// stale and [`ChildRequestSendError::SchedulerGone`] when the owner has
    /// dropped its request receiver.
    pub fn send(&self, request: SpawnChildRequest) -> Result<(), ChildRequestSendError> {
        if !self.parent.is_current_in_directory(&self.directory) {
            drop(request);
            return Err(ChildRequestSendError::RequesterGone);
        }
        self.send_bound(request, false)
    }

    /// Submit one child whose ready terminal links it to this exact requester.
    ///
    /// # Errors
    ///
    /// Returns [`ChildRequestSendError::RequesterGone`] when the requester is
    /// stale and [`ChildRequestSendError::SchedulerGone`] when the owner has
    /// dropped its request receiver.
    pub fn send_linked(&self, request: SpawnChildRequest) -> Result<(), ChildRequestSendError> {
        if !self.parent.is_current_in_directory(&self.directory) {
            drop(request);
            return Err(ChildRequestSendError::RequesterGone);
        }
        self.send_bound(request, true)
    }

    fn send_bound(
        &self,
        request: SpawnChildRequest,
        ready_link: bool,
    ) -> Result<(), ChildRequestSendError> {
        self.sender
            .send(request.bind_requester(
                ChildRequester {
                    observed: self.parent.clone(),
                    directory: Arc::clone(&self.directory),
                },
                ready_link,
            ))
            .map_err(|_| ChildRequestSendError::SchedulerGone)
    }
}

fn establish_link(
    kernel: &mut crate::ProcessKernel,
    child: &Pid,
    parent: ReadyLinkAuthority,
) -> Result<(), ChildAdmissionError> {
    if !Arc::ptr_eq(&parent.directory, &kernel.state().pid_directory_handle())
        || !parent
            .directory
            .belongs_to_vm(kernel.state().identity_domain())
        || parent
            .pid()
            .local_parts(kernel.state().identity_domain())
            .is_none()
    {
        return Err(ChildAdmissionError::LinkFailed);
    }
    match parent.observed {
        ExactRequesterObservation::Routed(route) => {
            if kernel.contains_resident(route.key().pid()) {
                return kernel
                    .with_resident_ops(|residents| residents.link(child, route.key().pid()))
                    .then_some(())
                    .ok_or(ChildAdmissionError::LinkFailed);
            }
            let reserved = kernel
                .with_resident_mut(child, |process| process.try_reserve_ready_link().is_ok())
                .unwrap_or(false);
            if !reserved {
                return Err(ChildAdmissionError::LinkFailed);
            }
            let parent_pid = kernel
                .state()
                .stage_exact_ready_link(child, route)
                .ok_or(ChildAdmissionError::LinkFailed)?;
            kernel
                .with_resident_mut(child, |process| {
                    process.rare_mut().links.insert(parent_pid);
                })
                .ok_or(ChildAdmissionError::LinkFailed)
        }
        ExactRequesterObservation::Local {
            pid,
            key,
            generation,
        } => {
            if !matches!(
                parent.directory.resolve_route(&pid),
                Err(dreamvm_process::PidMigrationError::RoutesDisabled)
            ) || parent.directory.directory_generation(&pid) != Some(generation)
                || !kernel.matches_local_resident_observation(&pid, &key, generation)
                || !kernel.with_resident_ops(|residents| residents.link(child, &pid))
            {
                return Err(ChildAdmissionError::LinkFailed);
            }
            Ok(())
        }
    }
}

#[cfg(feature = "beam")]
fn scheduler_kernel_mut(scheduler: &mut Scheduler) -> &mut crate::ProcessKernel {
    &mut scheduler.kernel
}

#[cfg(not(feature = "beam"))]
fn scheduler_kernel_mut(scheduler: &mut Scheduler) -> &mut crate::ProcessKernel {
    scheduler
}

pub(crate) fn finish_child_ready(
    scheduler: &mut Scheduler,
    pid: Pid,
    generation: DirectoryGeneration,
    link_to: Option<ReadyLinkAuthority>,
    runtime_slot: Arc<ResidentRuntimeSlot>,
) -> ChildReadyTerminal {
    let kernel = scheduler_kernel_mut(scheduler);
    let prepared = runtime_slot.prepare_ready(|| {
        if kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            != Some(generation)
            || !kernel.contains_resident(&pid)
        {
            return Err(ChildReadyError::StaleGeneration);
        }
        if let Some(parent) = link_to
            && establish_link(kernel, &pid, parent).is_err()
        {
            return Err(ChildReadyError::LinkFailed);
        }
        Ok(())
    });
    if let Err((error, owner_close)) = prepared {
        return ChildReadyTerminal::failed_with_owner_close(error, owner_close);
    }
    let claim = ChildReadyClaim::new(pid, generation, runtime_slot);
    ChildReadyTerminal::committed(claim)
}

pub(crate) fn activate_child(
    scheduler: &mut Scheduler,
    pid: &Pid,
    generation: DirectoryGeneration,
    kind: ChildExecutionKind,
    drive_gate: &ChildDriveGate,
) -> Result<(), ChildAdmissionError> {
    match kind {
        ChildExecutionKind::RustHost(key) => scheduler_kernel_mut(scheduler)
            .activate_pending_rust_host(pid, generation, key, drive_gate)
            .then_some(())
            .ok_or(ChildAdmissionError::ActivationFailed),
        #[cfg(feature = "beam")]
        ChildExecutionKind::BeamIntent => Err(ChildAdmissionError::ActivationFailed),
        #[cfg(feature = "beam")]
        ChildExecutionKind::BeamFiber => {
            scheduler.activate_pending_child_fiber(pid, generation, drive_gate)
        }
        #[cfg(not(feature = "beam"))]
        ChildExecutionKind::NativeFiber => scheduler_kernel_mut(scheduler)
            .activate_pending_native_fiber(pid, generation, drive_gate)
            .then_some(())
            .ok_or(ChildAdmissionError::ActivationFailed),
    }
}

pub(crate) fn release_child_drive(
    scheduler: &mut Scheduler,
    pid: &Pid,
    generation: DirectoryGeneration,
    kind: ChildExecutionKind,
    drive_gate: &ChildDriveGate,
) -> bool {
    match kind {
        ChildExecutionKind::RustHost(key) => {
            scheduler_kernel_mut(scheduler).release_rust_host_gate(pid, generation, key, drive_gate)
        }
        #[cfg(feature = "beam")]
        ChildExecutionKind::BeamIntent => {
            // BEAM births require their complete token acknowledgement.
            false
        }
        #[cfg(feature = "beam")]
        ChildExecutionKind::BeamFiber => {
            scheduler.release_pending_child_fiber(pid, generation, drive_gate)
        }
        #[cfg(not(feature = "beam"))]
        ChildExecutionKind::NativeFiber => {
            scheduler_kernel_mut(scheduler).release_fiber_drive_gate(pid, generation, drive_gate)
        }
    }
}

pub(crate) fn child_drive_gate_matches(
    scheduler: &mut Scheduler,
    pid: &Pid,
    generation: DirectoryGeneration,
    kind: ChildExecutionKind,
    drive_gate: &ChildDriveGate,
) -> bool {
    #[cfg(feature = "beam")]
    let kernel = &mut scheduler.kernel;
    #[cfg(not(feature = "beam"))]
    let kernel = scheduler;
    match kind {
        ChildExecutionKind::RustHost(key) => {
            kernel.rust_host_gate_matches(pid, generation, key, drive_gate)
        }
        #[cfg(feature = "beam")]
        ChildExecutionKind::BeamIntent => {
            kernel.selected_beam_birth_gate_matches(pid, generation, drive_gate)
        }
        #[cfg(feature = "beam")]
        ChildExecutionKind::BeamFiber => {
            kernel.fiber_drive_gate_matches(pid, generation, drive_gate)
        }
        #[cfg(not(feature = "beam"))]
        ChildExecutionKind::NativeFiber => {
            kernel.fiber_drive_gate_matches(pid, generation, drive_gate)
        }
    }
}

pub(crate) fn serve_child_startup_release(
    scheduler: &mut Scheduler,
    request: SpawnChildRequest,
) -> bool {
    let SpawnChildRequest(SpawnChildRequestKind::ReleaseStartupWait {
        pid,
        generation,
        kind,
        runtime_slot,
    }) = request
    else {
        unreachable!("one original startup release");
    };
    if let Some(weak) = runtime_slot {
        let Some(runtime_slot) = weak.upgrade() else {
            return false;
        };
        let mut slot = runtime_slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match slot.terminal {
            StartupTerminalState::Armed => {
                let cleanup = slot
                    .cleanup
                    .as_ref()
                    .expect("armed release retains cleanup");
                assert!(
                    cleanup.pid == pid && cleanup.generation == generation && cleanup.kind == kind,
                    "selected release is qualified by its exact original cleanup"
                );
                assert!(
                    slot.selected_release.is_none(),
                    "one accepted original release source"
                );
                slot.selected_release = Some(SelectedStartupRelease {
                    pid,
                    generation,
                    kind,
                    runtime_slot: weak,
                });
                return true;
            }
            StartupTerminalState::Ready => {
                drop(slot);
            }
            StartupTerminalState::ClosePending(_) | StartupTerminalState::Closing(_) => {
                // Metadata retires only after the startup guard has ended.
                drop(slot);
                drop((pid, weak));
                return false;
            }
        }
    }
    release_child_startup_wait(scheduler, &pid, generation, kind)
}

pub(crate) fn release_child_startup_wait(
    scheduler: &mut Scheduler,
    pid: &Pid,
    generation: DirectoryGeneration,
    kind: ChildExecutionKind,
) -> bool {
    match kind {
        ChildExecutionKind::RustHost(_) => false,
        #[cfg(feature = "beam")]
        ChildExecutionKind::BeamIntent => false,
        #[cfg(feature = "beam")]
        ChildExecutionKind::BeamFiber => {
            scheduler.release_pending_child_startup_wait(pid, generation)
        }
        #[cfg(not(feature = "beam"))]
        ChildExecutionKind::NativeFiber => {
            scheduler_kernel_mut(scheduler).release_child_startup_wait(pid, generation)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChildExecutionKind {
    RustHost(HostAttachmentKey),
    #[cfg(feature = "beam")]
    BeamFiber,
    #[cfg(feature = "beam")]
    BeamIntent,
    #[cfg(not(feature = "beam"))]
    NativeFiber,
}

impl ChildExecutionKind {
    fn is_rust_host(self) -> bool {
        matches!(self, Self::RustHost(_))
    }
}

/// Shared release latch between one activation claim and scheduler drive.
///
/// The scheduler may publish the exact directory generation as Active before
/// the receiver polls its buffered activation result. The installed execution
/// owner consults this latch, and therefore cannot run until the receiver
/// consumes the claim in the same poll that returns [`ActiveChildReceipt`].
#[derive(Clone)]
pub(crate) struct ChildDriveGate(Arc<std::sync::atomic::AtomicBool>);

impl ChildDriveGate {
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self(released) = self;
        let _: &Arc<std::sync::atomic::AtomicBool> = released;
    }

    pub(crate) fn closed() -> Self {
        Self(Arc::new(std::sync::atomic::AtomicBool::new(false)))
    }

    pub(crate) fn release(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn is_released(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(crate) fn same_gate(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

struct StagedChild {
    pid: Pid,
    generation: DirectoryGeneration,
    kind: ChildExecutionKind,
    drive_gate: ChildDriveGate,
    startup_ticket: Arc<StartupCloseTicket>,

    abort_reason: dreamvm_process::SelectedStartupCloseReason,
}

/// One exact scheduler-local child admission.
///
/// The private reservation is created before the builder runs. Only the named
/// seating operations can publish it. They enter `PendingSpawn`, commit any
/// declared name, and install one execution kind behind a closed gate. The
/// later owner activation and ready-link terminals consume the same exact
/// generation. Dropping or aborting this value rolls back a private
/// reservation or closes an already seated child exactly once.
pub struct ChildAdmission<'a> {
    scheduler: &'a mut Scheduler,
    reserved: Option<ReservedProcess>,
    requester: Option<ChildRequester>,
    pending_plan_storage: Option<crate::resident_store::PreparedPendingPlanStorage>,
    seated: Option<StagedChild>,
    key: Arc<()>,
    ready_link: Option<ReadyLinkAuthority>,
    runtime_handle: Option<tokio::runtime::Handle>,
    #[cfg(feature = "beam")]
    eval_handle: Option<dreamvm_node_substrate::EvalHandle>,
}

impl<'a> ChildAdmission<'a> {
    pub(crate) fn new(
        scheduler: &'a mut Scheduler,
        opts: SpawnOpts,
        ready_link: Option<ReadyLinkAuthority>,
        requester: Option<&ChildRequester>,
    ) -> Result<Self, ChildAdmissionError> {
        let parent_group_leader = requester
            .map(|requester| {
                Self::kernel_mut_of(scheduler)
                    .with_resident(requester.observed.pid(), |parent| {
                        parent
                            .group_leader
                            .clone()
                            .unwrap_or_else(|| parent.pid.clone())
                    })
                    .ok_or(ChildAdmissionError::RequesterGone)
            })
            .transpose()?;
        #[cfg(feature = "beam")]
        let eval_handle = scheduler
            .try_eval_handle()
            .ok_or(ChildAdmissionError::VmStopped)?;
        let pending_plan_storage = crate::resident_store::PreparedPendingPlanStorage::try_new()
            .map_err(|_| ChildAdmissionError::ProcessLimit)?;
        let mut reserved = Self::kernel_mut_of(scheduler)
            .reserve_child_process(opts)
            .map_err(|_| ChildAdmissionError::ProcessLimit)?;
        if let Some(leader) = parent_group_leader {
            reserved.prepare_native_parent_group_leader(leader);
        }
        Ok(Self {
            scheduler,
            reserved: Some(reserved),
            requester: requester.cloned(),
            pending_plan_storage: Some(pending_plan_storage),
            seated: None,
            key: Arc::new(()),
            ready_link,
            runtime_handle: tokio::runtime::Handle::try_current().ok(),
            #[cfg(feature = "beam")]
            eval_handle: Some(eval_handle),
        })
    }

    #[cfg(feature = "beam")]
    fn kernel_mut_of(scheduler: &mut Scheduler) -> &mut crate::ProcessKernel {
        &mut scheduler.kernel
    }

    #[cfg(not(feature = "beam"))]
    fn kernel_mut_of(scheduler: &mut Scheduler) -> &mut crate::ProcessKernel {
        scheduler
    }

    fn kernel_mut(&mut self) -> &mut crate::ProcessKernel {
        Self::kernel_mut_of(self.scheduler)
    }

    /// Materialize one bounded ETF startup reason under this still-private
    /// child's empty process inventory.
    ///
    /// The returned immutable owner is detached before the child is seated or
    /// named. Any preparation, allocation, build, or publication rejection
    /// leaves admission private and returns `Err` so the caller can report a
    /// portable `system_limit` reason without opening another delivery lane.
    // Every admission refusal has the same portable system_limit disposition.
    #[allow(clippy::result_unit_err)]
    #[doc(hidden)]
    pub fn materialize_selected_child_admission_reason(
        &mut self,
        reason: &erly_etf::Term,
    ) -> Result<OwnedTerm, ()> {
        use dreamvm_gc::ProcessRecoverableOwnedTermBuildFailure;
        use dreamvm_node_substrate::SelectedHostSendPreparation;

        if self.seated.is_some() {
            return Err(());
        }
        let mut source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
            reason,
            Self::kernel_mut_of(self.scheduler)
                .state()
                .identity_domain(),
        )
        .map_err(|_| ())?;
        let (owned, plan) = match source.prepare() {
            SelectedHostSendPreparation::Owned { message } => {
                if let Some(incident) = source.retire_with_incident() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if message.can_import_into(
                    Self::kernel_mut_of(self.scheduler)
                        .state()
                        .identity_domain(),
                ) {
                    return Ok(message);
                }
                if let Some(incident) =
                    dreamvm_node_substrate::SelectedHostSendSource::from_owned(message)
                        .retire_with_incident()
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(());
            }
            SelectedHostSendPreparation::Ready {
                owned,
                plan,
                retirement_incident,
            } => {
                if retirement_incident {
                    if let Some(incident) = source.retire_with_incident() {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return Err(());
                }
                (owned, plan)
            }
            SelectedHostSendPreparation::Retry => {
                if let Some(incident) = source.retire_with_incident() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(());
            }
            SelectedHostSendPreparation::Fatal { incident } => {
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                if let Some(incident) = source.retire_with_incident() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(());
            }
        };
        if let Some(incident) = source.retire_with_incident() {
            crate::host_attachment::retire_panic_contained(incident);
        }

        let ChildAdmission {
            scheduler,
            reserved,
            ..
        } = self;
        let kernel = Self::kernel_mut_of(scheduler);
        let atom_table = kernel.state().atom_table();
        let term_lease = kernel.state().term_domain_lease();
        let reserved = reserved.as_mut().ok_or(())?;
        let mut owned = Some(owned);
        let mut plan = Some(plan);
        let mut detach_retirement = None;
        let built = reserved.with_initial_term_scope(|mut scope| {
            let installer = scope
                .prepare_guarded_owned_term_term_build(
                    term_lease,
                    &mut owned,
                    &mut plan,
                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                    |_admission| {
                        Ok::<_, core::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0))
                    },
                )
                .map_err(|_| ())?;
            match installer.build_owned(&mut detach_retirement) {
                Ok((reason, _objects, _words, retirement_incident)) => {
                    if retirement_incident {
                        return Err(());
                    }
                    Ok(reason)
                }
                Err(ProcessRecoverableOwnedTermBuildFailure::Install {
                    owned: retry_owned,
                    plan: retry_plan,
                    failure: _,
                }) => {
                    drop((retry_owned, retry_plan));
                    Err(())
                }
                Err(
                    ProcessRecoverableOwnedTermBuildFailure::Detach { .. }
                    | ProcessRecoverableOwnedTermBuildFailure::Publication { .. },
                ) => Err(()),
            }
        });
        if let Some(cancellation) = detach_retirement.take()
            && let Err(incident) = cancellation.retire()
        {
            crate::host_attachment::retire_panic_contained(incident);
            return Err(());
        }
        built
    }

    fn publish_pending(
        &mut self,
        tracker: Option<dreamvm_process::PendingMessageTracker>,
        plan: crate::resident_store::PendingPlan,
        prepared_attachment: crate::process_kernel::PreparedResidentAttachment,
        config: &ChildConfig,
        kind: ChildExecutionKind,
        drive_gate: ChildDriveGate,
    ) -> Result<(Pid, DirectoryGeneration), ChildAdmissionError> {
        if self.seated.is_some() {
            return Err(ChildAdmissionError::AlreadySeated);
        }
        let mut execution = crate::resident_store::ResidentExecution::PendingSpawn(
            self.pending_plan_storage
                .take()
                .ok_or(ChildAdmissionError::AlreadySeated)?
                .install(plan),
        );
        let mut reserved = self
            .reserved
            .take()
            .ok_or(ChildAdmissionError::AlreadySeated)?;
        reserved.prepare_native_child(tracker, config.trap_exit, config.native_type);
        let kernel = Self::kernel_mut_of(self.scheduler);
        if matches!(config.startup, NativeChildStartup::ProcLib) {
            let parent_ancestry = self
                .requester
                .as_ref()
                .map(|requester| {
                    let pid = requester.observed.pid().clone();
                    let name = kernel.state().registered_name(&pid);
                    let ancestors = kernel.child_startup_ancestors(&pid)?;
                    Ok::<_, ChildAdmissionError>((pid, name, ancestors))
                })
                .transpose()?;
            reserved
                .prepare_native_startup_dictionary(
                    kernel.state().term_domain_lease(),
                    kernel.state().atom_table(),
                    parent_ancestry,
                    config.native_type,
                )
                .map_err(|_| ChildAdmissionError::StartupMetadata)?;
        }
        #[cfg(not(feature = "beam"))]
        if kind == ChildExecutionKind::NativeFiber {
            reserved.prepare_pending_native_fiber();
        }
        let pid = reserved.pid().clone();
        let generation = reserved.directory_generation();

        let abort_reason = dreamvm_process::SelectedStartupCloseReason::from_owned(
            OwnedTerm::portable_atom(Atom::known("system_limit")),
        );
        let exact_cleanup = ExactChildCleanup::new(pid.clone(), generation, kind);
        let startup_ticket = Arc::clone(&exact_cleanup.ticket);
        let cleanup = match execution.view_mut() {
            #[cfg(feature = "beam")]
            crate::resident_store::ResidentExecutionViewMut::PendingSpawn(
                crate::resident_store::PendingPlan::BeamFiber { cleanup, .. },
            ) => cleanup,
            crate::resident_store::ResidentExecutionViewMut::PendingSpawn(
                crate::resident_store::PendingPlan::RustHost { cleanup, .. }
                | crate::resident_store::PendingPlan::Fiber { cleanup, .. },
            ) => cleanup,
            #[cfg(feature = "beam")]
            crate::resident_store::ResidentExecutionViewMut::PendingSpawn(
                crate::resident_store::PendingPlan::Beam(_, _),
            )
            | crate::resident_store::ResidentExecutionViewMut::Active => {
                unreachable!("child admission publishes one pending native owner")
            }
            #[cfg(not(feature = "beam"))]
            crate::resident_store::ResidentExecutionViewMut::Active => {
                unreachable!("child admission publishes one pending native owner")
            }
        };
        assert!(
            cleanup.replace(exact_cleanup).is_none(),
            "one child publication carries one exact startup cleanup"
        );
        #[cfg(feature = "beam")]
        let placement_directory = Some(self.scheduler.migration_override());
        #[cfg(not(feature = "beam"))]
        let placement_directory: Option<
            Arc<dreamvm_resources::cross_sched::MigrationOverride>,
        > = None;
        let (published, _) = self
            .kernel_mut()
            .publish_reserved_native_process(
                reserved,
                execution,
                prepared_attachment,
                placement_directory.as_deref(),
                || {},
            )
            .map_err(|_| ChildAdmissionError::ProcessLimit)?;
        debug_assert_eq!(published, pid);
        self.seated = Some(StagedChild {
            pid: pid.clone(),
            generation,
            kind,
            drive_gate,
            startup_ticket,

            abort_reason,
        });
        self.configure_pending(&pid, config.registration.as_ref())?;
        Ok((pid, generation))
    }

    fn configure_pending(
        &mut self,
        pid: &Pid,
        registration: Option<&Atom>,
    ) -> Result<(), ChildAdmissionError> {
        if let Some(requested) = registration {
            let interned = self
                .scheduler
                .atom_table()
                .intern(requested.as_str())
                .map_err(|_| ChildAdmissionError::AtomLimit)?;
            if let Err(failure) = self.kernel_mut().register_child_name(interned, pid.clone()) {
                let (reason, existing) = failure.into_parts();
                return Err(ChildAdmissionError::Name {
                    name: (*requested).clone(),
                    reason,
                    existing,
                });
            }
        }
        Ok(())
    }

    fn accepted_receipt(
        &mut self,
        staged: StagedChild,
        cleanup: ChildRequestSender,
    ) -> ChildReceipt {
        let cleanup_request = ChildCleanupRequest {
            retired_release: None,
            pid: staged.pid.clone(),
            generation: staged.generation,
            kind: staged.kind,
            sender: cleanup,
            ticket: Arc::clone(&staged.startup_ticket),
        };
        let resource_owner = staged
            .kind
            .is_rust_host()
            .then(|| self.scheduler.capture_resource_owner(&staged.pid))
            .flatten();
        let (directory, parent_key) = {
            let kernel = &Self::kernel_mut_of(self.scheduler);
            (
                kernel.state().pid_directory_handle(),
                LocalPidKey::validated(kernel.state().identity_domain(), &staged.pid)
                    .filter(|key| {
                        kernel.matches_local_resident_observation(
                            &staged.pid,
                            key,
                            staged.generation,
                        )
                    })
                    .expect("an accepted child retains its exact local key"),
            )
        };
        let resident_effects = dreamvm_node_substrate::ResidentHostEffects::bind(
            self.scheduler.host_op_sender(),
            staged.pid.clone(),
            staged.generation,
        );
        let child_spawner = ResidentChildSpawner::new(
            self.scheduler.spawn_child_sender(),
            staged.pid.clone(),
            parent_key,
            staged.generation,
            directory,
        );
        let runtime = Arc::new(ResidentRuntime {
            #[cfg(feature = "beam")]
            allocation_context: self
                .scheduler
                .vm_registries()
                .memory_accounting
                .context(dreamvm_alloc::AllocationCategory::Other),
            startup_slot: std::sync::OnceLock::new(),
            resource_owner: std::sync::Mutex::new(resource_owner),
            resident_effects,
            child_spawner,
            query_handle: dreamvm_node_substrate::QueryHandle::new(
                self.scheduler.substrate_query_sender(),
            ),
            pid_generator: self.scheduler.arc_pid_gen(),
            atom_table: self.scheduler.arc_atom_table(),
            runtime_handle: self.runtime_handle.take(),
            #[cfg(feature = "beam")]
            blocking_pool_accounting: Arc::clone(&self.scheduler.vm_registries().blocking_pool),
            #[cfg(feature = "beam")]
            os_monitor_state: Arc::clone(&self.scheduler.vm_registries().os_monitor),
            #[cfg(feature = "beam")]
            eval_handle: self
                .eval_handle
                .take()
                .expect("one accepted child consumes prepared eval authority"),
        });

        let abort_reason = staged.abort_reason;
        let receipt = ChildReceipt {
            core: Some(ChildReceiptCore {
                pid: Some(staged.pid),
                generation: staged.generation,
                unbound_cleanup: Some(cleanup_request),
                ready_link: self.ready_link.take(),
                runtime: Some(runtime),
                runtime_slot: None,
            }),
            execution_kind: staged.kind,
            drive_gate: staged.drive_gate,
            runtime_installer: None,
        };

        drop(abort_reason);
        receipt
    }

    /// Seat one exact Rust host as this admission's execution kind.
    ///
    /// # Errors
    ///
    /// Returns the exact admission or pending-publication error when this
    /// transaction has already seated a child or cannot publish the host.
    pub fn seat_rust_process<T: dreamvm_rust_process::RustProcess>(
        &mut self,
        process: T,
        config: ChildConfig,
    ) -> Result<ChildSeat, ChildSpawnError> {
        let reserved = self
            .reserved
            .as_ref()
            .ok_or(ChildAdmissionError::AlreadySeated)?;
        let reserved_pid = reserved.pid().clone();
        let generation = reserved.directory_generation();
        let (host, tracker) =
            dreamvm_rust_process::prepare_reserved_rust_process(reserved_pid, process);
        let gate = ChildDriveGate::closed();
        let prepared =
            self.kernel_mut()
                .prepare_pending_rust_host(Box::new(host), generation, gate.clone());
        let kind = ChildExecutionKind::RustHost(prepared.key());
        let execution = crate::resident_store::PendingPlan::RustHost {
            attachment: prepared.key(),
            drive_gate: Some(gate.clone()),
            cleanup: None,
        };
        let (pid, published_generation) = self.publish_pending(
            tracker,
            execution,
            crate::process_kernel::PreparedResidentAttachment::PendingRustHost(prepared),
            &config,
            kind,
            gate,
        )?;
        Ok(ChildSeat {
            pid,
            generation: published_generation,
            key: Arc::clone(&self.key),
        })
    }

    /// Seat one exact VM-owned fiber as this admission's execution kind.
    ///
    /// # Errors
    ///
    /// Returns the exact admission, publication, or resource-owner error when
    /// the fiber cannot be installed as this transaction's pending child.
    pub fn seat_fiber(
        &mut self,
        fiber: dreamvm_fiber::FiberFuture,
        config: ChildConfig,
    ) -> Result<ChildSeat, ChildSpawnError> {
        let install_identity_domain = fiber.identity_domain_setter();
        install_identity_domain(
            Self::kernel_mut_of(self.scheduler)
                .state()
                .identity_domain()
                .clone(),
        );
        let install_resource_owner = fiber.resource_owner_setter();
        let gate = ChildDriveGate::closed();
        #[cfg(feature = "beam")]
        let kind = ChildExecutionKind::BeamFiber;
        #[cfg(not(feature = "beam"))]
        let kind = ChildExecutionKind::NativeFiber;
        #[cfg(feature = "beam")]
        let (execution, prepared_attachment) = (
            crate::resident_store::PendingPlan::BeamFiber {
                fiber: Some(fiber),
                drive_gate: Some(gate.clone()),
                cleanup: None,
            },
            crate::process_kernel::PreparedResidentAttachment::None,
        );
        #[cfg(not(feature = "beam"))]
        let (execution, prepared_attachment) = {
            let reserved = self
                .reserved
                .as_ref()
                .ok_or(ChildAdmissionError::AlreadySeated)?;
            let pid = reserved.pid().clone();
            let generation = reserved.directory_generation();
            let prepared = self
                .kernel_mut()
                .prepare_pending_native_fiber(pid, generation, fiber)
                .map_err(|_| ChildAdmissionError::ProcessLimit)?;
            let attachment = prepared.key();
            (
                crate::resident_store::PendingPlan::Fiber {
                    attachment,
                    drive_gate: Some(gate.clone()),
                    cleanup: None,
                },
                crate::process_kernel::PreparedResidentAttachment::NativeFiber(Box::new(prepared)),
            )
        };
        let (pid, generation) =
            self.publish_pending(None, execution, prepared_attachment, &config, kind, gate)?;
        let resource_owner = self
            .scheduler
            .capture_resource_owner(&pid)
            .ok_or(ChildAdmissionError::ActivationFailed)?;
        install_resource_owner(resource_owner);
        Ok(ChildSeat {
            pid,
            generation,
            key: Arc::clone(&self.key),
        })
    }

    fn matches(&self, seat: &ChildSeat) -> bool {
        Arc::ptr_eq(&self.key, &seat.key)
            && self.seated.as_ref().is_some_and(|staged| {
                seat.pid == staged.pid && seat.generation == staged.generation
            })
    }

    /// Observe the exact startup terminal retained by the currently staged
    /// child without acquiring completion authority.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_staged_startup_completion_observation(
        &self,
    ) -> Option<TestStartupCompletionObservation> {
        self.seated
            .as_ref()
            .map(|staged| TestStartupCompletionObservation {
                ticket: Arc::clone(&staged.startup_ticket),
            })
    }

    pub(crate) fn accept(
        mut self,
        seat: ChildSeat,
        cleanup: ChildRequestSender,
    ) -> Result<ChildReceipt, ChildSpawnError> {
        if !self.matches(&seat) {
            return Err(Box::new(ChildAdmissionError::ForeignReceipt));
        }
        if self
            .ready_link
            .as_ref()
            .is_some_and(|parent| !parent.is_current())
        {
            return Err(Box::new(ChildAdmissionError::LinkFailed));
        }
        let staged = self
            .seated
            .take()
            .expect("a matching seat retains its pending child");
        Ok(self.accepted_receipt(staged, cleanup))
    }

    pub(crate) fn abort(&mut self) {
        self.reserved.take();
        if let Some(staged) = self.seated.take() {
            #[cfg(feature = "beam")]
            if staged.kind == ChildExecutionKind::BeamFiber {
                self.scheduler.reap_pending_fiber_bootstrap(&staged.pid);
            }

            self.scheduler.reap_failed_child_admission_owned(
                &staged.pid,
                staged.generation,
                staged.kind,
                staged.abort_reason,
                &staged.startup_ticket,
            );
        }
    }
}

impl Drop for ChildAdmission<'_> {
    fn drop(&mut self) {
        self.abort();
    }
}

/// Exact-generation runtime authority released only after activation.
///
/// A Pending receipt owns this value privately. Runtime wiring may install it
/// into a sealed slot, but no effect, query, sibling-spawn, PID-mint, or eval
/// handle is caller-visible until the activation claim is consumed.
pub struct ResidentRuntime {
    #[cfg(feature = "beam")]
    allocation_context: dreamvm_alloc::AccountingContext,
    startup_slot: std::sync::OnceLock<Arc<ResidentRuntimeSlot>>,
    resource_owner: std::sync::Mutex<Option<dreamvm_resources::ResourceOwner>>,
    resident_effects: dreamvm_node_substrate::ResidentHostEffects,
    child_spawner: ResidentChildSpawner,
    query_handle: dreamvm_node_substrate::QueryHandle,
    pid_generator: Arc<dreamvm_process::PidGenerator>,
    atom_table: Arc<dreamvm_atom_table::AtomTable>,
    runtime_handle: Option<tokio::runtime::Handle>,
    #[cfg(feature = "beam")]
    blocking_pool_accounting: Arc<dreamvm_resources::blocking_pool::BlockingPoolAccounting>,
    #[cfg(feature = "beam")]
    os_monitor_state: Arc<dreamvm_resources::os_monitor::OsMonitorState>,
    #[cfg(feature = "beam")]
    eval_handle: dreamvm_node_substrate::EvalHandle,
}

impl ResidentRuntime {
    /// Retains the admitted VM allocation owner for native host work.
    #[must_use]
    pub fn allocation_context(&self) -> Option<dreamvm_alloc::AccountingContext> {
        #[cfg(feature = "beam")]
        {
            Some(self.allocation_context.clone())
        }
        #[cfg(not(feature = "beam"))]
        {
            None
        }
    }

    fn bind_startup_slot(&self, slot: Arc<ResidentRuntimeSlot>) {
        assert!(
            self.startup_slot.set(slot).is_ok(),
            "one resident runtime binds one startup cleanup terminal"
        );
    }

    fn terminate_after_body_owner_loss(&self) {
        if let Err(source) = self.resident_effects.send_selected_native_exit_source(
            dreamvm_node_substrate::SelectedNativeExitSource::kill(),
        ) {
            retire_selected_native_exit_source(source);
        }
    }

    /// Select a source-free pre-ready failure and retain its completion claim.
    #[doc(hidden)]
    pub fn fail_initialization_claim(
        &self,
        source: dreamvm_node_substrate::SelectedNativeExitSource,
    ) -> Result<StartupCloseClaim, dreamvm_node_substrate::SelectedNativeExitSource> {
        let Some(slot) = self.startup_slot.get() else {
            return Err(source);
        };
        slot.close_with_native_source_claim(source)
    }

    /// Join the already selected pre-ready terminal without selecting a cause.
    ///
    /// This receipt cannot publish ready or claim cleanup. It only waits for
    /// the original scheduler-selected startup reason and owner retirement.
    #[doc(hidden)]
    pub fn selected_initialization_close_claim(&self) -> Option<StartupCloseClaim> {
        let slot = self.startup_slot.get()?;
        let state = slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let StartupTerminalState::Closing(selected) = &state.terminal else {
            return None;
        };
        Some(StartupCloseClaim {
            ticket: Arc::clone(&selected.ticket),
        })
    }

    /// Wait until the consuming ready terminal commits or startup closes.
    ///
    /// A body may acknowledge initialization before the spawning owner has
    /// consumed its ready claim. Waiting at that boundary prevents a
    /// short-lived body from publishing an ordinary exit before ready becomes
    /// authoritative. `false` means cancellation, timeout, or initialization
    /// failure won the same central startup terminal.
    #[doc(hidden)]
    pub async fn wait_startup_ready(&self) -> bool {
        let Some(slot) = self.startup_slot.get() else {
            return false;
        };
        slot.wait_startup_ready().await
    }

    /// Blocking counterpart to [`Self::wait_startup_ready`].
    #[doc(hidden)]
    pub fn wait_startup_ready_blocking(&self) -> bool {
        let Some(slot) = self.startup_slot.get() else {
            return false;
        };
        slot.wait_startup_ready_blocking()
    }

    /// Observe the startup terminal without blocking a scheduler-owned fiber.
    ///
    /// `None` means the ready-versus-close decision is still pending.
    #[doc(hidden)]
    #[must_use]
    pub fn startup_ready_now(&self) -> Option<bool> {
        self.startup_slot
            .get()
            .and_then(|slot| slot.startup_ready_now())
    }

    /// Take the exact generation-bound resource owner once.
    pub fn take_resource_owner(&self) -> Option<dreamvm_resources::ResourceOwner> {
        self.resource_owner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// Clone exact-generation semantic effects.
    #[must_use]
    pub fn resident_effects(&self) -> dreamvm_node_substrate::ResidentHostEffects {
        self.resident_effects.clone()
    }

    /// Clone the exact parent-bound child admission lane.
    #[must_use]
    pub fn child_spawner(&self) -> ResidentChildSpawner {
        self.child_spawner.clone()
    }

    /// Clone the closed read-only scheduler query handle.
    #[must_use]
    pub fn query_handle(&self) -> dreamvm_node_substrate::QueryHandle {
        self.query_handle.clone()
    }

    /// Clone the VM PID generator after exact activation.
    #[must_use]
    pub fn pid_generator(&self) -> Arc<dreamvm_process::PidGenerator> {
        Arc::clone(&self.pid_generator)
    }

    /// Clone the VM atom table after exact activation.
    #[must_use]
    pub fn atom_table(&self) -> Arc<dreamvm_atom_table::AtomTable> {
        Arc::clone(&self.atom_table)
    }

    /// Clone the VM executor used by child runtime planning when available.
    #[doc(hidden)]
    #[must_use]
    pub fn runtime_handle(&self) -> Option<tokio::runtime::Handle> {
        self.runtime_handle.clone()
    }

    /// Retain bounded-blocking accounting after exact activation.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn blocking_pool_accounting(
        &self,
    ) -> Arc<dreamvm_resources::blocking_pool::BlockingPoolAccounting> {
        Arc::clone(&self.blocking_pool_accounting)
    }

    /// Retain OS-monitor state after exact activation.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn os_monitor_state(&self) -> Arc<dreamvm_resources::os_monitor::OsMonitorState> {
        Arc::clone(&self.os_monitor_state)
    }

    /// Clone the off-VM evaluation handle after exact activation.
    #[cfg(feature = "beam")]
    #[must_use]
    pub fn eval_handle(&self) -> dreamvm_node_substrate::EvalHandle {
        self.eval_handle.clone()
    }
}

/// Consuming half of a sealed child-runtime wiring slot.
pub struct ResidentRuntimeInstaller {
    slot: Arc<ResidentRuntimeSlot>,
    armed: bool,
}

/// Body-side half of a sealed child-runtime wiring slot.
///
/// Dropping this half is sticky even before the scheduler binds exact cleanup.
/// A later bind observes the selected close, queues that cleanup, and refuses
/// activation instead of reviving an ownerless runtime.
pub struct ResidentRuntimeReceiver {
    slot: Arc<ResidentRuntimeSlot>,
    armed: bool,
}

pub(crate) struct SelectedStartupRelease {
    pid: Pid,
    generation: DirectoryGeneration,
    kind: ChildExecutionKind,
    runtime_slot: std::sync::Weak<ResidentRuntimeSlot>,
}
impl SelectedStartupRelease {
    fn into_request(self) -> SpawnChildRequest {
        SpawnChildRequest::selected_release_startup_wait(
            self.pid,
            self.generation,
            self.kind,
            self.runtime_slot,
        )
    }
}

pub(crate) struct ResidentRuntimeSlot {
    state: std::sync::Mutex<ResidentRuntimeSlotState>,
    changed: tokio::sync::Notify,
    blocked: std::sync::Condvar,
}

struct ResidentRuntimeSlotState {
    selected_release: Option<SelectedStartupRelease>,
    phase: ResidentRuntimePhase,
    cleanup: Option<ChildCleanupRequest>,
    terminal: StartupTerminalState,
    #[cfg(feature = "test-observability")]
    close_enqueue_pause: Option<SelectedCloseEnqueuePause>,
    #[cfg(feature = "test-observability")]
    force_ready_release_failure: bool,
}

#[cfg(feature = "test-observability")]
struct SelectedCloseEnqueuePause {
    reached: std::sync::mpsc::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

enum StartupTerminalState {
    Armed,
    Ready,
    ClosePending(ChildCloseReason),
    Closing(SelectedChildClose),
}

struct SelectedChildClose {
    reason: Option<ChildCloseReason>,
    ticket: Arc<StartupCloseTicket>,
}

pub(crate) struct StartupCloseTicket {
    lifecycle: std::sync::Mutex<Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>>,
    claimed: std::sync::atomic::AtomicBool,
    completed: std::sync::Mutex<bool>,

    selected_result: std::sync::Mutex<Option<Result<OwnedTerm, StartupCloseInterrupted>>>,
    changed: tokio::sync::Notify,
    blocked: std::sync::Condvar,
    runtime_binding: std::sync::Mutex<StartupRuntimeBinding>,
}

/// The scheduler stopped before it could construct an exact selected startup
/// failure reason.
///
/// This is distinct from an ordinary child exit. It is returned only when the
/// scheduler ingress or resident owner disappeared before the semantic source
/// reached its heap-authorized build terminal.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StartupCloseInterrupted;

impl core::fmt::Display for StartupCloseInterrupted {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str("scheduler stopped before publishing the startup exit reason")
    }
}

impl std::error::Error for StartupCloseInterrupted {}

/// Read-only observation of one exact child startup terminal.
///
/// Integration tests retain this after consuming a receipt to prove the
/// resident composite close settles the same startup ticket. It carries no
/// claim, completion, or resident authority.
#[doc(hidden)]
#[derive(Clone)]
pub struct TestStartupCompletionObservation {
    ticket: Arc<StartupCloseTicket>,
}

impl TestStartupCompletionObservation {
    /// Whether the exact startup terminal finished its contained close.
    #[must_use]
    pub fn is_completed(&self) -> bool {
        self.ticket.is_completed()
    }

    /// Whether the completed startup outcome is typed interruption.
    ///
    /// This observes the initializer receipt, not a process-exit fanout reason.
    #[cfg(feature = "test-observability")]
    #[must_use]
    pub fn is_interrupted(&self) -> bool {
        self.ticket.is_completed()
            && self
                .ticket
                .selected_result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(Result::is_err)
    }

    /// Portable atom carried by the completed selected startup close.
    #[cfg(feature = "test-observability")]
    #[must_use]
    pub fn selected_reason_atom(&self) -> Option<Atom> {
        if !self.ticket.is_completed() {
            return None;
        }
        self.selected_retained_reason_atom()
    }

    /// Portable atom already retained by an in-progress selected startup close.
    #[cfg(feature = "test-observability")]
    #[must_use]
    pub fn selected_retained_reason_atom(&self) -> Option<Atom> {
        self.ticket
            .selected_result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .and_then(OwnedTerm::as_portable_atom)
            .cloned()
    }
}

/// The one runtime slot this ticket's startup terminal answers to.
///
/// `selected` records a close chosen by the resident owner before the receipt
/// bound its slot, so the binding side can honour it without a second owner.
struct StartupRuntimeBinding {
    drive_gate: Option<ChildDriveGate>,
    slot: Option<std::sync::Weak<ResidentRuntimeSlot>>,

    terminal: SelectedStartupBindingTerminal,
}

enum SelectedStartupBindingTerminal {
    Armed,
    Closing(Option<ChildCloseReason>),
    Completed,
}

enum SelectedStartupBindingOutcome {
    Armed,
    Closing(Option<ChildCloseReason>),
    Completed,
}

impl StartupCloseTicket {
    fn new() -> Self {
        Self {
            lifecycle: std::sync::Mutex::new(None),
            claimed: std::sync::atomic::AtomicBool::new(false),
            completed: std::sync::Mutex::new(false),

            selected_result: std::sync::Mutex::new(None),
            changed: tokio::sync::Notify::new(),
            blocked: std::sync::Condvar::new(),
            runtime_binding: std::sync::Mutex::new(StartupRuntimeBinding {
                drive_gate: None,
                slot: None,

                terminal: SelectedStartupBindingTerminal::Armed,
            }),
        }
    }

    /// Move the original admitted birth into its existing startup compensation.
    /// This is not new admission. The exact close consumer must withdraw this
    /// permit before preparation and restore it on any source-preserving retry.
    #[cfg(feature = "beam")]
    pub(crate) fn retain_lifecycle(
        &self,
        permit: dreamvm_resources::trace_lifecycle::TraceLifecyclePermit,
    ) {
        let completed = self
            .completed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *completed {
            drop(completed);
            drop(permit);
            return;
        }
        let mut slot = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            slot.replace(permit).is_none(),
            "one original startup permit"
        );
        drop(slot);
        drop(completed);
    }

    pub(crate) fn take_lifecycle(
        &self,
    ) -> Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit> {
        self.lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    pub(crate) fn claim(&self) -> bool {
        self.claimed
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
    }

    pub(crate) fn complete(&self) {
        let mut completed = self
            .completed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *completed {
            return;
        }
        *completed = true;
        drop(completed);
        let runtime_slot = {
            #[allow(unused_mut)]
            let mut binding = self
                .runtime_binding
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);

            {
                binding.terminal = SelectedStartupBindingTerminal::Completed;
            }
            binding.slot.as_ref().and_then(std::sync::Weak::upgrade)
        };
        if let Some(slot) = runtime_slot {
            slot.complete_cleanup_ticket(self);
        }
        // Physical startup cleanup has completed. A close consumer normally
        // moved this permit into its own exact claim; sealed-lane teardown may
        // instead leave it on this same baton until here.
        drop(self.take_lifecycle());
        self.changed.notify_one();
        self.blocked.notify_all();
    }

    pub(crate) fn store_selected_reason(&self, reason: OwnedTerm) {
        let mut selected = self
            .selected_result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            selected.replace(Ok(reason)).is_none(),
            "one startup ticket retains exactly one selected exit reason"
        );
    }

    fn store_selected_reason_if_missing(&self, reason: OwnedTerm) {
        let mut selected = self
            .selected_result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if selected.is_none() {
            *selected = Some(Ok(reason));
        }
    }

    pub(crate) fn interrupt_selected_reason(&self) {
        let mut selected = self
            .selected_result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if selected.is_none() {
            *selected = Some(Err(StartupCloseInterrupted));
        }
    }

    fn bind_runtime_slot(&self, slot: &Arc<ResidentRuntimeSlot>) -> SelectedStartupBindingOutcome {
        let mut current = self
            .runtime_binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            current.slot.is_none(),
            "one startup ticket binds one runtime slot"
        );
        current.slot = Some(Arc::downgrade(slot));
        match &mut current.terminal {
            SelectedStartupBindingTerminal::Armed => SelectedStartupBindingOutcome::Armed,
            SelectedStartupBindingTerminal::Closing(reason) => {
                SelectedStartupBindingOutcome::Closing(reason.take())
            }
            SelectedStartupBindingTerminal::Completed => SelectedStartupBindingOutcome::Completed,
        }
    }

    #[cfg_attr(test, allow(dead_code))]
    pub(crate) fn is_completed(&self) -> bool {
        *self
            .completed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn wait_completed(&self) {
        loop {
            let notified = self.changed.notified();
            if *self
                .completed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
            {
                return;
            }
            notified.await;
        }
    }

    fn wait_completed_blocking(&self) {
        let mut completed = self
            .completed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*completed {
            completed = self
                .blocked
                .wait(completed)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

/// Receipt that waits until the scheduler owner finishes exact child cleanup.
#[doc(hidden)]
pub struct StartupCloseClaim {
    ticket: Arc<StartupCloseTicket>,
}

impl StartupCloseClaim {
    /// Wait without blocking a Tokio worker until resident cleanup completes.
    pub async fn wait(self) {
        self.ticket.wait_completed().await;
    }

    /// Block the current OS thread until resident cleanup completes.
    pub fn wait_blocking(self) {
        self.ticket.wait_completed_blocking();
    }

    /// Wait for selected cleanup and return the exact scheduler-built reason.
    ///
    /// # Errors
    ///
    /// Returns `StartupCloseInterrupted` when shutdown interrupts cleanup.
    ///
    /// # Panics
    ///
    /// Panics if cleanup completes without publishing its selected result.
    pub async fn wait_reason(self) -> Result<OwnedTerm, StartupCloseInterrupted> {
        self.ticket.wait_completed().await;
        self.ticket
            .selected_result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("a selected startup failure publishes its exact reason before completion")
    }

    /// Blocking counterpart to [`Self::wait_reason`].
    ///
    /// # Errors
    ///
    /// Returns `StartupCloseInterrupted` when shutdown interrupts cleanup.
    ///
    /// # Panics
    ///
    /// Panics if cleanup completes without publishing its selected result.
    pub fn wait_reason_blocking(self) -> Result<OwnedTerm, StartupCloseInterrupted> {
        self.ticket.wait_completed_blocking();
        self.ticket
            .selected_result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("a selected startup failure publishes its exact reason before completion")
    }
}

pub(crate) struct OwnerChildClose {
    reason: Option<ChildCloseReason>,
    ticket: Arc<StartupCloseTicket>,
}

impl OwnerChildClose {
    pub(crate) fn into_parts(mut self) -> (ChildCloseReason, Arc<StartupCloseTicket>) {
        let reason = self
            .reason
            .take()
            .expect("an unfinished owner close retains its exact reason");
        (reason, self.ticket)
    }

    #[cfg(any(feature = "beam", test))]
    pub(crate) fn complete(self) {
        self.ticket.complete();
    }
}

enum ResidentRuntimePhase {
    Waiting,
    Installed {
        runtime: Arc<ResidentRuntime>,
        drive_gate: ChildDriveGate,
    },
    Released {
        runtime: Arc<ResidentRuntime>,
    },
    Taken,
    Closed,
}

enum RuntimeCloseSelection {
    AwaitingCleanup(Option<Arc<ResidentRuntime>>),
    Bound {
        cleanup: ChildCleanupRequest,
        runtime: Option<Arc<ResidentRuntime>>,
    },
}

impl ResidentRuntimeSlotState {
    fn take_forced_ready_release_failure(&mut self) -> bool {
        #[cfg(feature = "test-observability")]
        {
            std::mem::take(&mut self.force_ready_release_failure)
        }
        #[cfg(not(feature = "test-observability"))]
        {
            false
        }
    }

    fn is_armed(&self) -> bool {
        matches!(self.terminal, StartupTerminalState::Armed)
    }

    fn select_close(&mut self, reason: ChildCloseReason) -> Option<RuntimeCloseSelection> {
        if !self.is_armed() {
            return None;
        }
        let runtime = match std::mem::replace(&mut self.phase, ResidentRuntimePhase::Closed) {
            ResidentRuntimePhase::Installed { runtime, .. }
            | ResidentRuntimePhase::Released { runtime } => Some(runtime),
            ResidentRuntimePhase::Waiting
            | ResidentRuntimePhase::Taken
            | ResidentRuntimePhase::Closed => None,
        };
        let Some(mut cleanup) = self.cleanup.take() else {
            self.terminal = StartupTerminalState::ClosePending(reason);
            return Some(RuntimeCloseSelection::AwaitingCleanup(runtime));
        };
        cleanup.retired_release = self.selected_release.take();
        self.terminal = StartupTerminalState::Closing(SelectedChildClose {
            reason: Some(reason),
            ticket: Arc::clone(&cleanup.ticket),
        });
        Some(RuntimeCloseSelection::Bound { cleanup, runtime })
    }

    fn select_late_cleanup_close(
        &mut self,
        ticket: &Arc<StartupCloseTicket>,
    ) -> (ChildCloseReason, Option<Arc<ResidentRuntime>>) {
        let reason = match &mut self.terminal {
            StartupTerminalState::ClosePending(reason) => {
                std::mem::replace(reason, ChildCloseReason::Kill)
            }
            StartupTerminalState::Armed
            | StartupTerminalState::Ready
            | StartupTerminalState::Closing(_) => ChildCloseReason::Kill,
        };
        let runtime = match std::mem::replace(&mut self.phase, ResidentRuntimePhase::Closed) {
            ResidentRuntimePhase::Installed { runtime, .. }
            | ResidentRuntimePhase::Released { runtime } => Some(runtime),
            ResidentRuntimePhase::Waiting
            | ResidentRuntimePhase::Taken
            | ResidentRuntimePhase::Closed => None,
        };
        if matches!(
            self.terminal,
            StartupTerminalState::Armed | StartupTerminalState::ClosePending(_)
        ) {
            self.terminal = StartupTerminalState::Closing(SelectedChildClose {
                reason: None,
                ticket: Arc::clone(ticket),
            });
        }
        (reason, runtime)
    }
}

/// Resident-owned startup terminal for one exact pending child.
///
/// The resident holds this half and is therefore the only terminal owner. The
/// body-side receipt retains only the corresponding [`ChildCleanupRequest`],
/// so a receipt can ask for cleanup but can never become a second owner.
///
/// Admission installs this half in the exact pending resident before the
/// corresponding receipt can escape. Activation consumes it through the
/// resident lease, while failed or abandoned startup leaves the same ticket
/// available to the composite terminal path.
pub(crate) struct ExactChildCleanup {
    pid: Pid,
    generation: DirectoryGeneration,
    kind: ChildExecutionKind,
    ticket: Arc<StartupCloseTicket>,
    runtime: Option<Arc<ResidentRuntime>>,
}

#[cfg(test)]
thread_local! {
    static STARTUP_RUNTIME_DROP_PANIC: std::cell::Cell<Option<&'static str>> =
        const { std::cell::Cell::new(None) };
}

/// Which side won the one-shot race between startup completion and close.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StartupTerminalSelection {
    CloseSelected,
    ReadyWon,
}

enum SelectedRuntimeTerminalSelection {
    CloseSelected(Option<Arc<ResidentRuntime>>),
    ReadyWon(ChildCloseReason),
    AlreadySelected(ChildCloseReason),
}

impl ExactChildCleanup {
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self {
            pid,
            generation,
            kind,
            ticket,
            runtime,
        } = self;
        let _: &Pid = pid;
        let _: &DirectoryGeneration = generation;
        let _: &ChildExecutionKind = kind;
        let _: &Arc<StartupCloseTicket> = ticket;
        let _: &Option<Arc<ResidentRuntime>> = runtime;
    }

    pub(crate) fn new(pid: Pid, generation: DirectoryGeneration, kind: ChildExecutionKind) -> Self {
        Self {
            pid,
            generation,
            kind,
            ticket: Arc::new(StartupCloseTicket::new()),
            runtime: None,
        }
    }

    /// Install the already admitted gate before seating publishes the resident.
    pub(crate) fn bind_drive_gate(&self, gate: ChildDriveGate) {
        let mut binding = self
            .ticket
            .runtime_binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            binding.drive_gate.replace(gate).is_none(),
            "one startup ticket retains one drive gate"
        );
    }

    pub(crate) fn drive_allowed(&self) -> bool {
        self.ticket
            .runtime_binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drive_gate
            .as_ref()
            .is_none_or(ChildDriveGate::is_released)
    }

    pub(crate) fn drive_gate_matches(&self, gate: &ChildDriveGate) -> bool {
        self.ticket
            .runtime_binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drive_gate
            .as_ref()
            .is_some_and(|current| current.same_gate(gate))
    }

    pub(crate) fn release_drive_gate(&self, gate: &ChildDriveGate) -> bool {
        let mut binding = self
            .ticket
            .runtime_binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !gate.is_released()
            || binding
                .drive_gate
                .as_ref()
                .is_none_or(|current| !current.same_gate(gate))
        {
            return false;
        }
        binding.drive_gate.take();
        true
    }

    pub(crate) fn matches(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
    ) -> bool {
        self.pid == *pid && self.generation == generation && self.kind == kind
    }

    pub(crate) fn matches_close(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
        ticket: &Arc<StartupCloseTicket>,
    ) -> bool {
        self.matches(pid, generation, kind) && Arc::ptr_eq(&self.ticket, ticket)
    }

    pub(crate) fn matches_claimed_close(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        ticket: &Arc<StartupCloseTicket>,
    ) -> bool {
        self.pid == *pid && self.generation == generation && Arc::ptr_eq(&self.ticket, ticket)
    }

    /// Whether another exact owner already completed this startup terminal.
    pub(crate) fn terminal_is_completed(&self) -> bool {
        self.ticket.is_completed()
    }

    /// Observe an already selected close belonging to this exact ticket.
    ///
    /// Shutdown keeps the resident cleanup baton until physical close. It
    /// does not replace the reason which won the startup close race.
    pub(crate) fn terminal_is_selected(&self) -> bool {
        let binding = self
            .ticket
            .runtime_binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match binding.slot.as_ref().and_then(std::sync::Weak::upgrade) {
            Some(slot) => {
                let slot = slot
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                matches!(&slot.terminal, StartupTerminalState::Closing(selected)
                    if Arc::ptr_eq(&selected.ticket, &self.ticket))
            }
            None => matches!(binding.terminal, SelectedStartupBindingTerminal::Closing(_)),
        }
    }

    pub(crate) fn complete(self) {
        self.ticket.complete();
    }

    /// Keep physical halt cleanup from publishing a synthetic init failure.
    pub(crate) fn interrupt_selected_reason(&self) {
        self.ticket.interrupt_selected_reason();
    }

    #[cfg(test)]
    pub(crate) fn completion_ticket(&self) -> Arc<StartupCloseTicket> {
        Arc::clone(&self.ticket)
    }

    #[cfg(test)]
    pub(crate) fn install_runtime_drop_panic(&mut self, label: &'static str) {
        STARTUP_RUNTIME_DROP_PANIC.with(|slot| {
            assert!(
                slot.replace(Some(label)).is_none(),
                "one owner thread arms at most one startup runtime drop probe"
            );
        });
    }

    /// Select the startup terminal with one move-only prepared reason role.
    pub(crate) fn select_selected_runtime_terminal(
        &mut self,
        reason: dreamvm_process::SelectedStartupCloseReason,
    ) -> Result<StartupTerminalSelection, ()> {
        self.select_selected_runtime_terminal_inner(reason, false)
            .map(|(selection, incident)| {
                if let Some(incident) = incident {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                selection
            })
    }

    /// Settle a fanout role while preserving an exact previously selected close.
    pub(crate) fn select_fanout_runtime_terminal(
        &mut self,
        reason: dreamvm_process::SelectedStartupCloseReason,
    ) -> Result<
        (
            StartupTerminalSelection,
            Option<crate::host_attachment::HostPanic>,
        ),
        (),
    > {
        self.select_selected_runtime_terminal_inner(reason, true)
    }

    fn select_selected_runtime_terminal_inner(
        &mut self,
        reason: dreamvm_process::SelectedStartupCloseReason,
        accept_existing: bool,
    ) -> Result<
        (
            StartupTerminalSelection,
            Option<crate::host_attachment::HostPanic>,
        ),
        (),
    > {
        let selected = ChildCloseReason::Owned(reason);
        let mut binding = self
            .ticket
            .runtime_binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = binding.slot.as_ref().and_then(std::sync::Weak::upgrade);
        let Some(slot) = slot else {
            match &mut binding.terminal {
                SelectedStartupBindingTerminal::Armed => {
                    binding.terminal = SelectedStartupBindingTerminal::Closing(Some(selected));
                    return Ok((StartupTerminalSelection::CloseSelected, None));
                }
                SelectedStartupBindingTerminal::Closing(_)
                | SelectedStartupBindingTerminal::Completed
                    if accept_existing =>
                {
                    drop(binding);
                    let incident =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(selected)))
                            .err();
                    return Ok((StartupTerminalSelection::CloseSelected, incident));
                }
                SelectedStartupBindingTerminal::Closing(_)
                | SelectedStartupBindingTerminal::Completed => return Err(()),
            }
        };
        match slot.select_exact_cleanup_terminal_selected(&self.ticket, selected)? {
            SelectedRuntimeTerminalSelection::CloseSelected(runtime) => {
                self.runtime = runtime;
                Ok((StartupTerminalSelection::CloseSelected, None))
            }
            SelectedRuntimeTerminalSelection::ReadyWon(unused) => {
                drop(binding);
                let incident =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(unused))).err();
                Ok((StartupTerminalSelection::ReadyWon, incident))
            }
            SelectedRuntimeTerminalSelection::AlreadySelected(unused) if accept_existing => {
                drop(binding);
                let incident =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(unused))).err();
                Ok((StartupTerminalSelection::CloseSelected, incident))
            }
            SelectedRuntimeTerminalSelection::AlreadySelected(_unused) => Err(()),
        }
    }

    /// Consume a startup terminal only when its runtime already won readiness.
    ///
    /// This selected-only probe needs no exit reason: a ready runtime owns no
    /// close request to populate. A non-ready slot remains completely intact
    /// for the later supplemental owned-reason transaction.
    #[cfg(any(feature = "beam", test))]
    pub(crate) fn select_ready_runtime_terminal(&mut self) -> bool {
        let binding = self
            .ticket
            .runtime_binding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(slot) = binding.slot.as_ref().and_then(std::sync::Weak::upgrade) else {
            return false;
        };
        slot.exact_cleanup_terminal_is_ready(&self.ticket)
    }

    pub(crate) fn drop_runtime_contained(&mut self) -> std::thread::Result<()> {
        let runtime = self.runtime.take();
        #[cfg(test)]
        let injected = STARTUP_RUNTIME_DROP_PANIC.with(std::cell::Cell::take);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(runtime);
            #[cfg(test)]
            if let Some(label) = injected {
                panic!("{label}");
            }
        }))
    }
}

/// Move-only request handle for the resident-owned startup terminal.
pub(crate) struct ChildCleanupRequest {
    retired_release: Option<SelectedStartupRelease>,
    pid: Pid,
    generation: DirectoryGeneration,
    kind: ChildExecutionKind,
    sender: ChildRequestSender,
    ticket: Arc<StartupCloseTicket>,
}

impl ChildCleanupRequest {
    fn close(self) {
        self.close_with_reason(ChildCloseReason::Kill);
    }

    fn close_with_reason(mut self, reason: ChildCloseReason) {
        let retired_release = self.retired_release.take();
        let request =
            SpawnChildRequest::close(self.pid, self.generation, self.kind, reason, self.ticket)
                .with_retired_release(retired_release);
        let rejected = self
            .sender
            .send(request)
            .err()
            .map(ChildRequestEnqueueError::into_request);
        if let Some(rejected) = rejected {
            // ProcessKernel drops its resident Store before its request
            // receiver. A disconnected receiver therefore means teardown has
            // already completed the resident cleanup this ticket observes.
            let SpawnChildRequest(SpawnChildRequestKind::Close { reason, ticket, .. }) = rejected
            else {
                unreachable!("a rejected child close returns the same request")
            };
            settle_disconnected_child_close(reason, ticket);
        }
    }
}

fn settle_disconnected_child_close(reason: ChildCloseReason, ticket: Arc<StartupCloseTicket>) {
    {
        settle_abandoned_selected_close_reason(reason, &ticket);
    };
    ticket.complete();
}

fn settle_abandoned_selected_close_reason(reason: ChildCloseReason, ticket: &StartupCloseTicket) {
    match reason {
        ChildCloseReason::Kill => {
            ticket.store_selected_reason_if_missing(OwnedTerm::portable_atom(Atom::known("killed")))
        }
        ChildCloseReason::Owned(reason) => {
            ticket.store_selected_reason_if_missing(reason.into_owned());
        }
        ChildCloseReason::Source(source) => {
            retire_selected_native_exit_source(source);
            ticket.interrupt_selected_reason();
        }
    }
}

struct ResidentRuntimeInstallation {
    slot: Arc<ResidentRuntimeSlot>,
    armed: bool,
}

impl ResidentRuntimeInstallation {
    fn release(mut self, expected_gate: &ChildDriveGate) -> bool {
        let mut slot = self
            .slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let phase = std::mem::replace(&mut slot.phase, ResidentRuntimePhase::Closed);
        match phase {
            ResidentRuntimePhase::Installed {
                runtime,
                drive_gate,
            } if drive_gate.same_gate(expected_gate) => {
                slot.phase = ResidentRuntimePhase::Released { runtime };
                drive_gate.release();
                self.armed = false;
                self.slot.changed.notify_one();
                self.slot.blocked.notify_all();
                true
            }
            other => {
                slot.phase = other;
                false
            }
        }
    }
}

impl Drop for ResidentRuntimeInstallation {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.slot.close();
    }
}

impl ResidentRuntimeSlot {
    #[cfg(any(feature = "beam", test))]
    fn exact_cleanup_terminal_is_ready(&self, ticket: &Arc<StartupCloseTicket>) -> bool {
        let slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        matches!(slot.terminal, StartupTerminalState::Ready)
            && slot
                .cleanup
                .as_ref()
                .is_some_and(|cleanup| Arc::ptr_eq(&cleanup.ticket, ticket))
    }

    fn select_exact_cleanup_terminal_selected(
        &self,
        ticket: &Arc<StartupCloseTicket>,
        reason: ChildCloseReason,
    ) -> Result<SelectedRuntimeTerminalSelection, ()> {
        let mut slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let StartupTerminalState::Closing(selected) = &slot.terminal {
            return Arc::ptr_eq(&selected.ticket, ticket)
                .then_some(SelectedRuntimeTerminalSelection::AlreadySelected(reason))
                .ok_or(());
        }
        if matches!(slot.terminal, StartupTerminalState::Ready) {
            return Ok(SelectedRuntimeTerminalSelection::ReadyWon(reason));
        }
        if !slot.is_armed()
            || slot
                .cleanup
                .as_ref()
                .is_none_or(|cleanup| !Arc::ptr_eq(&cleanup.ticket, ticket))
        {
            return Err(());
        }
        let runtime = match std::mem::replace(&mut slot.phase, ResidentRuntimePhase::Closed) {
            ResidentRuntimePhase::Installed { runtime, .. }
            | ResidentRuntimePhase::Released { runtime } => Some(runtime),
            ResidentRuntimePhase::Waiting
            | ResidentRuntimePhase::Taken
            | ResidentRuntimePhase::Closed => None,
        };
        let mut cleanup = slot
            .cleanup
            .take()
            .expect("an exact runtime terminal retains its request handle");
        cleanup.retired_release = slot.selected_release.take();
        slot.terminal = StartupTerminalState::Closing(SelectedChildClose {
            reason: Some(reason),
            ticket: Arc::clone(ticket),
        });
        drop(slot);
        drop(cleanup);
        Ok(SelectedRuntimeTerminalSelection::CloseSelected(runtime))
    }

    /// Release slot-held startup state once the resident finished cleanup.
    fn complete_cleanup_ticket(&self, ticket: &StartupCloseTicket) {
        let mut slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let reason = match &mut slot.terminal {
            StartupTerminalState::Closing(selected)
                if std::ptr::eq(Arc::as_ptr(&selected.ticket), ticket) =>
            {
                selected.reason.take()
            }
            _ => return,
        };
        let runtime = match std::mem::replace(&mut slot.phase, ResidentRuntimePhase::Closed) {
            ResidentRuntimePhase::Installed { runtime, .. }
            | ResidentRuntimePhase::Released { runtime } => Some(runtime),
            ResidentRuntimePhase::Waiting
            | ResidentRuntimePhase::Taken
            | ResidentRuntimePhase::Closed => None,
        };
        let cleanup = slot.cleanup.take();
        let retired_release = slot.selected_release.take();
        drop(slot);
        drop(retired_release);
        drop(cleanup);
        drop(runtime);

        if let Some(reason) = reason {
            settle_abandoned_selected_close_reason(reason, ticket);
        };
        self.changed.notify_one();
        self.blocked.notify_all();
    }

    fn matches_exact(&self, pid: &Pid, generation: DirectoryGeneration) -> bool {
        let slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.cleanup
            .as_ref()
            .is_some_and(|cleanup| cleanup.pid == *pid && cleanup.generation == generation)
    }

    fn bind_cleanup(self: &Arc<Self>, cleanup: ChildCleanupRequest) -> Result<(), ChildReadyError> {
        let ticket = Arc::clone(&cleanup.ticket);
        let mut slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(slot.phase, ResidentRuntimePhase::Waiting)
            && slot.cleanup.is_none()
            && slot.is_armed()
        {
            slot.cleanup = Some(cleanup);
            drop(slot);

            match ticket.bind_runtime_slot(self) {
                SelectedStartupBindingOutcome::Armed => {}
                SelectedStartupBindingOutcome::Closing(Some(reason)) => {
                    let SelectedRuntimeTerminalSelection::CloseSelected(runtime) = self
                        .select_exact_cleanup_terminal_selected(&ticket, reason)
                        .expect("a preselected unbound terminal matches its exact cleanup")
                    else {
                        unreachable!("a preselected close cannot lose to ready before binding")
                    };
                    drop(runtime);
                    if ticket.is_completed() {
                        self.complete_cleanup_ticket(&ticket);
                    }
                    self.changed.notify_one();
                    self.blocked.notify_all();
                    return Err(ChildReadyError::ActivationFailed);
                }
                SelectedStartupBindingOutcome::Closing(None)
                | SelectedStartupBindingOutcome::Completed => {
                    let mut slot = self
                        .state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    slot.cleanup.take();
                    slot.terminal = StartupTerminalState::Closing(SelectedChildClose {
                        reason: None,
                        ticket: Arc::clone(&ticket),
                    });
                    drop(slot);
                    self.changed.notify_one();
                    self.blocked.notify_all();
                    return Err(ChildReadyError::ActivationFailed);
                }
            }
            return Ok(());
        }

        {
            let sender = cleanup.sender.clone();
            let mut cleanup = Some(cleanup);
            let mut runtime = None;
            let opened = sender.with_open_raw(|raw| {
                let cleanup = cleanup
                    .take()
                    .expect("one late runtime binding retains its cleanup request");
                let (reason, selected_runtime) = slot.select_late_cleanup_close(&cleanup.ticket);
                runtime = selected_runtime;
                let request = SpawnChildRequest::close(
                    cleanup.pid,
                    cleanup.generation,
                    cleanup.kind,
                    reason,
                    cleanup.ticket,
                );
                if let Err(rejected) = raw.send(request) {
                    let SpawnChildRequest(SpawnChildRequestKind::Close { reason, ticket, .. }) =
                        rejected.0
                    else {
                        unreachable!("a rejected late close returns the same request")
                    };
                    settle_disconnected_child_close(reason, ticket);
                    false
                } else {
                    true
                }
            });
            if opened.is_none() {
                let cleanup = cleanup
                    .take()
                    .expect("a sealed late binding retains its cleanup request");
                let (reason, selected_runtime) = slot.select_late_cleanup_close(&cleanup.ticket);
                runtime = selected_runtime;
                settle_disconnected_child_close(reason, cleanup.ticket);
            }
            drop(slot);
            self.changed.notify_one();
            self.blocked.notify_all();
            drop(runtime);
            Err(ChildReadyError::ActivationFailed)
        }
    }

    fn send_activation(
        self: &Arc<Self>,
        kind: ChildExecutionKind,
        drive_gate: ChildDriveGate,
        reply: ChildActivationReply,
    ) -> Result<(), ChildReadyError> {
        let slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cleanup = slot
            .cleanup
            .as_ref()
            .filter(|_| slot.is_armed())
            .ok_or(ChildReadyError::ActivationFailed)?;
        cleanup
            .sender
            .send(SpawnChildRequest::activate(
                cleanup.pid.clone(),
                cleanup.generation,
                kind,
                drive_gate,
                Arc::clone(self),
                reply,
            ))
            .map_err(|_| ChildReadyError::SchedulerGone)
    }

    fn send_release_drive(
        &self,
        kind: ChildExecutionKind,
        drive_gate: ChildDriveGate,
    ) -> Result<(), ChildReadyError> {
        let slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cleanup = slot
            .cleanup
            .as_ref()
            .filter(|_| slot.is_armed())
            .ok_or(ChildReadyError::ActivationFailed)?;
        cleanup
            .sender
            .send(SpawnChildRequest::release_drive(
                cleanup.pid.clone(),
                cleanup.generation,
                kind,
                drive_gate,
            ))
            .map_err(|_| ChildReadyError::SchedulerGone)
    }

    fn send_finish_ready(
        self: &Arc<Self>,
        link_to: Option<ReadyLinkAuthority>,
        reply: ChildReadyReply,
    ) -> Result<(), ChildReadyError> {
        let slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cleanup = slot
            .cleanup
            .as_ref()
            .filter(|_| slot.is_armed())
            .ok_or(ChildReadyError::StartupTerminated)?;
        cleanup
            .sender
            .send(SpawnChildRequest::finish_ready(
                cleanup.pid.clone(),
                cleanup.generation,
                link_to,
                Arc::clone(self),
                reply,
            ))
            .map_err(|_| ChildReadyError::SchedulerGone)
    }

    fn accept_ready(&self) -> bool {
        let mut slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !slot.is_armed() || slot.cleanup.is_none() {
            return false;
        }

        let force_release_failure = slot.take_forced_ready_release_failure();

        let cleanup = slot
            .cleanup
            .as_ref()
            .expect("an armed startup transaction retains cleanup");
        let release = if force_release_failure {
            Err(())
        } else {
            match cleanup.kind {
                ChildExecutionKind::RustHost(_) => Ok(()),
                #[cfg(feature = "beam")]
                ChildExecutionKind::BeamIntent => Err(()),
                #[cfg(feature = "beam")]
                ChildExecutionKind::BeamFiber => cleanup
                    .sender
                    .send(SpawnChildRequest::release_startup_wait(
                        cleanup.pid.clone(),
                        cleanup.generation,
                        cleanup.kind,
                    ))
                    .map_err(|_| ()),
                #[cfg(not(feature = "beam"))]
                ChildExecutionKind::NativeFiber => cleanup
                    .sender
                    .send(SpawnChildRequest::release_startup_wait(
                        cleanup.pid.clone(),
                        cleanup.generation,
                        cleanup.kind,
                    ))
                    .map_err(|_| ()),
            }
        };
        if release.is_err() {
            {
                let _ = self.publish_selected_bound_close(slot, ChildCloseReason::Kill);
                return false;
            }
        }
        slot.cleanup.take();
        slot.terminal = StartupTerminalState::Ready;
        drop(slot);
        self.changed.notify_one();
        self.blocked.notify_all();
        true
    }

    fn startup_ready_now(&self) -> Option<bool> {
        let slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &slot.terminal {
            StartupTerminalState::Armed => None,
            StartupTerminalState::Ready => Some(true),
            StartupTerminalState::ClosePending(_) | StartupTerminalState::Closing(_) => Some(false),
        }
    }

    async fn wait_startup_ready(&self) -> bool {
        loop {
            let notified = self.changed.notified();
            if let Some(ready) = self.startup_ready_now() {
                return ready;
            }
            notified.await;
        }
    }

    fn wait_startup_ready_blocking(&self) -> bool {
        let mut slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            match &slot.terminal {
                StartupTerminalState::Armed => {
                    slot = self
                        .blocked
                        .wait(slot)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                StartupTerminalState::Ready => return true,
                StartupTerminalState::ClosePending(_) | StartupTerminalState::Closing(_) => {
                    return false;
                }
            }
        }
    }

    pub(crate) fn claim_close_for_owner(
        &self,
        reason: ChildCloseReason,
    ) -> Option<OwnerChildClose> {
        let mut slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut transitioned = None;
        if slot.is_armed() {
            match slot.select_close(reason)? {
                RuntimeCloseSelection::AwaitingCleanup(runtime) => {
                    drop(slot);
                    drop(runtime);
                    self.changed.notify_one();
                    self.blocked.notify_all();
                    return None;
                }
                RuntimeCloseSelection::Bound { cleanup, runtime } => {
                    transitioned = Some((cleanup, runtime));
                }
            }
        }
        let (reason, ticket) = match &mut slot.terminal {
            StartupTerminalState::Closing(selected)
                if selected.reason.is_some() && selected.ticket.claim() =>
            {
                (
                    selected
                        .reason
                        .take()
                        .expect("a claimed owner close retains its exact reason"),
                    Arc::clone(&selected.ticket),
                )
            }
            StartupTerminalState::Armed
            | StartupTerminalState::Ready
            | StartupTerminalState::ClosePending(_)
            | StartupTerminalState::Closing(_) => return None,
        };
        drop(slot);
        if let Some((cleanup, runtime)) = transitioned {
            drop(cleanup);
            drop(runtime);
            self.changed.notify_one();
            self.blocked.notify_all();
        }
        Some(OwnerChildClose {
            reason: Some(reason),
            ticket,
        })
    }

    pub(crate) fn run_while_armed<R>(&self, operation: impl FnOnce() -> R) -> Option<R> {
        let slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !slot.is_armed() || slot.cleanup.is_none() {
            return None;
        }
        Some(operation())
    }

    fn prepare_ready(
        &self,
        operation: impl FnOnce() -> Result<(), ChildReadyError>,
    ) -> Result<(), (ChildReadyError, Option<OwnerChildClose>)> {
        let mut slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !slot.is_armed() || slot.cleanup.is_none() {
            let owner_close = match &mut slot.terminal {
                StartupTerminalState::Closing(selected)
                    if selected.reason.is_some() && selected.ticket.claim() =>
                {
                    Some(OwnerChildClose {
                        reason: Some(
                            selected
                                .reason
                                .take()
                                .expect("a claimed ready close retains its exact reason"),
                        ),
                        ticket: Arc::clone(&selected.ticket),
                    })
                }
                StartupTerminalState::Armed
                | StartupTerminalState::Ready
                | StartupTerminalState::ClosePending(_)
                | StartupTerminalState::Closing(_) => None,
            };
            return Err((ChildReadyError::StartupTerminated, owner_close));
        }
        let Err(error) = operation() else {
            return Ok(());
        };
        let RuntimeCloseSelection::Bound { cleanup, runtime } = slot
            .select_close(ChildCloseReason::Kill)
            .expect("an armed startup transaction retains its cleanup baton")
        else {
            unreachable!("ready preparation runs only after cleanup binding")
        };
        let owner_close = if cleanup.ticket.claim() {
            let StartupTerminalState::Closing(selected) = &mut slot.terminal else {
                unreachable!("a bound startup failure selected its close")
            };
            selected.reason.take().map(|reason| OwnerChildClose {
                reason: Some(reason),
                ticket: Arc::clone(&cleanup.ticket),
            })
        } else {
            None
        };
        drop(slot);
        drop(cleanup);
        drop(runtime);
        self.changed.notify_one();
        self.blocked.notify_all();
        Err((error, owner_close))
    }

    fn is_closed_or_taken(&self) -> bool {
        matches!(
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .phase,
            ResidentRuntimePhase::Closed | ResidentRuntimePhase::Taken
        )
    }

    fn close(&self) {
        let _ = self.close_with_reason(ChildCloseReason::Kill);
    }

    fn receiver_lost(&self) {
        let mut slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(slot.terminal, StartupTerminalState::Ready) {
            let runtime = match std::mem::replace(&mut slot.phase, ResidentRuntimePhase::Closed) {
                ResidentRuntimePhase::Installed { runtime, .. }
                | ResidentRuntimePhase::Released { runtime } => Some(runtime),
                ResidentRuntimePhase::Waiting
                | ResidentRuntimePhase::Taken
                | ResidentRuntimePhase::Closed => None,
            };
            drop(slot);
            self.changed.notify_one();
            self.blocked.notify_all();
            if let Some(runtime) = runtime {
                runtime.terminate_after_body_owner_loss();
            }
            return;
        }

        {
            if slot.cleanup.is_some() {
                let _ = self.publish_selected_bound_close(slot, ChildCloseReason::Kill);
                return;
            }
            let selected = slot.select_close(ChildCloseReason::Kill);
            let runtime = match selected {
                Some(RuntimeCloseSelection::AwaitingCleanup(runtime)) => runtime,
                Some(RuntimeCloseSelection::Bound { .. }) => {
                    unreachable!("a cleanup-free receiver loss cannot be bound")
                }
                None => return,
            };
            drop(slot);
            self.changed.notify_one();
            self.blocked.notify_all();
            drop(runtime);
        }
    }

    fn close_with_reason(&self, reason: ChildCloseReason) -> bool {
        self.close_with_reason_claim(reason).is_some()
    }

    fn close_with_reason_claim(&self, reason: ChildCloseReason) -> Option<StartupCloseClaim> {
        {
            let mut slot = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.cleanup.is_none() {
                let RuntimeCloseSelection::AwaitingCleanup(runtime) = slot.select_close(reason)?
                else {
                    unreachable!("a cleanup-free runtime close cannot be bound")
                };
                drop(slot);
                drop(runtime);
                self.changed.notify_one();
                self.blocked.notify_all();
                return None;
            }
            self.publish_selected_bound_close(slot, reason).ok()
        }
    }

    /// Select one bound startup close and make its exact request durable in
    /// the same shutdown-gate critical section.
    fn publish_selected_bound_close(
        &self,
        mut slot: std::sync::MutexGuard<'_, ResidentRuntimeSlotState>,
        reason: ChildCloseReason,
    ) -> Result<StartupCloseClaim, ChildCloseReason> {
        let Some(sender) = slot
            .cleanup
            .as_ref()
            .filter(|_| slot.is_armed())
            .map(|cleanup| cleanup.sender.clone())
        else {
            return Err(reason);
        };
        let mut pending_reason = Some(reason);
        let mut published = None;
        let opened = sender.with_open_raw(|raw| {
            let selected = slot
                .select_close(
                    pending_reason
                        .take()
                        .expect("one selected runtime close retains its exact reason"),
                )
                .expect("an armed bound runtime accepts one selected close");
            let RuntimeCloseSelection::Bound { cleanup, runtime } = selected else {
                unreachable!("a selected bound close retains its cleanup request")
            };
            let claim = StartupCloseClaim {
                ticket: Arc::clone(&cleanup.ticket),
            };
            let reason = match &mut slot.terminal {
                StartupTerminalState::Closing(selected)
                    if Arc::ptr_eq(&selected.ticket, &cleanup.ticket) =>
                {
                    selected
                        .reason
                        .take()
                        .expect("a runtime close retains its exact selected reason")
                }
                StartupTerminalState::Armed
                | StartupTerminalState::Ready
                | StartupTerminalState::ClosePending(_)
                | StartupTerminalState::Closing(_) => {
                    unreachable!("a bound runtime close selects its exact terminal")
                }
            };
            #[cfg(feature = "test-observability")]
            if let Some(pause) = slot.close_enqueue_pause.take() {
                let _ = pause.reached.send(());
                let _ = pause
                    .release
                    .recv_timeout(std::time::Duration::from_secs(5));
            }
            let request = SpawnChildRequest::close(
                cleanup.pid,
                cleanup.generation,
                cleanup.kind,
                reason,
                cleanup.ticket,
            )
            .with_retired_release(cleanup.retired_release);
            let rejected = raw.send(request).err().map(|error| error.0);
            let accepted = rejected.is_none();
            drop(slot);
            if let Some(rejected) = rejected {
                let SpawnChildRequest(SpawnChildRequestKind::Close { reason, ticket, .. }) =
                    rejected
                else {
                    unreachable!("a rejected child close returns the same request")
                };
                settle_disconnected_child_close(reason, ticket);
            }
            published = Some((claim, runtime));
            accepted
        });
        if opened.is_none() {
            return Err(pending_reason
                .take()
                .expect("a sealed selected close retains its exact reason"));
        }
        let (claim, runtime) = published.expect("an open selected close publishes once");
        self.changed.notify_one();
        self.blocked.notify_all();
        drop(runtime);
        Ok(claim)
    }

    fn close_with_native_source_claim(
        &self,
        source: dreamvm_node_substrate::SelectedNativeExitSource,
    ) -> Result<StartupCloseClaim, dreamvm_node_substrate::SelectedNativeExitSource> {
        let slot = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !slot.is_armed() || slot.cleanup.is_none() {
            return Err(source);
        }
        match self.publish_selected_bound_close(slot, ChildCloseReason::Source(source)) {
            Ok(claim) => Ok(claim),
            Err(ChildCloseReason::Source(source)) => Err(source),
            Err(ChildCloseReason::Kill | ChildCloseReason::Owned(_)) => {
                unreachable!("a rejected native close retains the same source role")
            }
        }
    }
}

impl Drop for ResidentRuntimeInstaller {
    fn drop(&mut self) {
        if self.armed {
            self.slot.close();
        }
    }
}

/// Create one sealed runtime slot for a child body.
#[doc(hidden)]
#[must_use]
pub fn resident_runtime_slot() -> (ResidentRuntimeInstaller, ResidentRuntimeReceiver) {
    let slot = Arc::new(ResidentRuntimeSlot {
        state: std::sync::Mutex::new(ResidentRuntimeSlotState {
            selected_release: None,
            phase: ResidentRuntimePhase::Waiting,
            cleanup: None,
            terminal: StartupTerminalState::Armed,
            #[cfg(feature = "test-observability")]
            close_enqueue_pause: None,
            #[cfg(feature = "test-observability")]
            force_ready_release_failure: false,
        }),
        changed: tokio::sync::Notify::new(),
        blocked: std::sync::Condvar::new(),
    });
    (
        ResidentRuntimeInstaller {
            slot: Arc::clone(&slot),
            armed: true,
        },
        ResidentRuntimeReceiver { slot, armed: true },
    )
}

/// Exercise one bound selected close against an open gate whose raw receiver
/// is disconnected, returning only value observations of the terminal.
#[cfg(all(feature = "beam", feature = "test-observability"))]
#[doc(hidden)]
#[must_use]
pub fn test_bound_selected_close_raw_disconnect(
    scheduler: &mut crate::Scheduler,
) -> (bool, bool, bool, bool) {
    let pid = scheduler.test_admit_resident(SpawnOpts::default());
    let generation = scheduler
        .test_resident_generation(&pid)
        .expect("the isolated probe retains one exact resident generation");
    let kind = ChildExecutionKind::RustHost(
        HostAttachmentKey::validated(scheduler.vm_identity_domain(), &pid, generation)
            .expect("the isolated probe PID belongs to its kernel"),
    );
    let (raw, raw_receiver) = std::sync::mpsc::channel();
    let sender = ChildRequestSender::new(raw, dreamvm_node_substrate::SelectedIngressGate::new());
    let cleanup = ExactChildCleanup::new(pid.clone(), generation, kind);
    let request = ChildCleanupRequest {
        retired_release: None,
        pid: pid.clone(),
        generation,
        kind,
        sender,
        ticket: Arc::clone(&cleanup.ticket),
    };
    let slot = Arc::new(ResidentRuntimeSlot {
        state: std::sync::Mutex::new(ResidentRuntimeSlotState {
            selected_release: None,
            phase: ResidentRuntimePhase::Waiting,
            cleanup: None,
            terminal: StartupTerminalState::Armed,
            close_enqueue_pause: None,
            force_ready_release_failure: false,
        }),
        changed: tokio::sync::Notify::new(),
        blocked: std::sync::Condvar::new(),
    });
    slot.bind_cleanup(request)
        .expect("the isolated probe binds one exact cleanup request");
    drop(raw_receiver);

    let claim = slot
        .close_with_reason_claim(ChildCloseReason::Kill)
        .expect("the bound slot returns its exact completion claim");
    let exact_ticket = Arc::ptr_eq(&claim.ticket, &cleanup.ticket);
    let synchronously_completed = cleanup.ticket.is_completed();
    let killed = claim
        .wait_reason_blocking()
        .ok()
        .and_then(|reason| reason.as_portable_atom().cloned())
        .is_some_and(|reason| reason.as_str() == "killed");
    let second_close_refused = slot
        .close_with_reason_claim(ChildCloseReason::Kill)
        .is_none();

    scheduler.terminate_process(&pid, dreamvm_process::ExitReason::Kill);
    (
        exact_ticket,
        synchronously_completed,
        killed,
        second_close_refused,
    )
}

impl ResidentRuntimeReceiver {
    /// Take the installed runtime once after the activation claim opens.
    pub fn take_if_active(&mut self) -> Option<Arc<ResidentRuntime>> {
        let mut slot = self
            .slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match std::mem::replace(&mut slot.phase, ResidentRuntimePhase::Taken) {
            ResidentRuntimePhase::Released { runtime } => {
                self.armed = false;
                Some(runtime)
            }
            other => {
                slot.phase = other;
                None
            }
        }
    }

    /// Wait until exact activation releases and then take the runtime once.
    ///
    /// Closing the child or dropping the activation transaction wakes the
    /// waiter and returns [`ChildReadyError::ActivationFailed`].
    ///
    /// # Errors
    ///
    /// Returns [`ChildReadyError::ActivationFailed`] when the exact child
    /// closes before its activation claim releases the sealed runtime.
    pub async fn wait_active(mut self) -> Result<Arc<ResidentRuntime>, ChildReadyError> {
        let slot = Arc::clone(&self.slot);
        loop {
            let notified = slot.changed.notified();
            if let Some(runtime) = self.take_if_active() {
                return Ok(runtime);
            }
            if slot.is_closed_or_taken() {
                return Err(ChildReadyError::ActivationFailed);
            }
            notified.await;
        }
    }

    /// Block until exact activation releases and then take the runtime once.
    ///
    /// # Errors
    ///
    /// Returns [`ChildReadyError::ActivationFailed`] when the exact child
    /// closes before its activation claim releases the sealed runtime.
    pub fn wait_active_blocking(mut self) -> Result<Arc<ResidentRuntime>, ChildReadyError> {
        let mut slot = self
            .slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            let phase = std::mem::replace(&mut slot.phase, ResidentRuntimePhase::Taken);
            match phase {
                ResidentRuntimePhase::Released { runtime } => {
                    self.armed = false;
                    drop(slot);
                    return Ok(runtime);
                }
                ResidentRuntimePhase::Closed | ResidentRuntimePhase::Taken => {
                    slot.phase = phase;
                    drop(slot);
                    return Err(ChildReadyError::ActivationFailed);
                }
                ResidentRuntimePhase::Waiting | ResidentRuntimePhase::Installed { .. } => {
                    slot.phase = phase;
                    slot = self
                        .slot
                        .blocked
                        .wait(slot)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
            }
        }
    }
}

impl Drop for ResidentRuntimeReceiver {
    fn drop(&mut self) {
        if self.armed {
            self.slot.receiver_lost();
        }
    }
}

/// Closed receiver-side wiring applied before the drive gate opens.
#[must_use = "activation wiring must be consumed by the pending receipt"]
pub struct ChildActivationWiring {
    runtime: ResidentRuntimeInstaller,
}

impl ChildActivationWiring {
    /// Bind activation to one sealed body-side runtime slot.
    pub fn runtime(installer: ResidentRuntimeInstaller) -> Self {
        Self { runtime: installer }
    }

    fn install(
        mut self,
        runtime: Arc<ResidentRuntime>,
        drive_gate: &ChildDriveGate,
    ) -> Result<ResidentRuntimeInstallation, ChildReadyError> {
        let mut slot = self
            .runtime
            .slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &slot.phase {
            ResidentRuntimePhase::Waiting if slot.cleanup.is_some() => {
                slot.phase = ResidentRuntimePhase::Installed {
                    runtime,
                    drive_gate: drive_gate.clone(),
                };
            }
            ResidentRuntimePhase::Waiting
            | ResidentRuntimePhase::Installed { .. }
            | ResidentRuntimePhase::Released { .. }
            | ResidentRuntimePhase::Taken
            | ResidentRuntimePhase::Closed => {
                return Err(ChildReadyError::ActivationFailed);
            }
        }
        drop(slot);
        self.runtime.armed = false;
        Ok(ResidentRuntimeInstallation {
            slot: Arc::clone(&self.runtime.slot),
            armed: true,
        })
    }
}

struct ChildReceiptCore {
    pid: Option<Pid>,
    generation: DirectoryGeneration,
    unbound_cleanup: Option<ChildCleanupRequest>,
    ready_link: Option<ReadyLinkAuthority>,
    runtime: Option<Arc<ResidentRuntime>>,
    runtime_slot: Option<Arc<ResidentRuntimeSlot>>,
}

impl ChildReceiptCore {
    fn pid(&self) -> &Pid {
        self.pid.as_ref().expect("an armed receipt retains its PID")
    }
}

impl Drop for ChildReceiptCore {
    fn drop(&mut self) {
        if let Some(slot) = self.runtime_slot.take() {
            slot.close();
            self.pid.take();
            self.unbound_cleanup.take();
        } else if self.pid.take().is_some()
            && let Some(cleanup) = self.unbound_cleanup.take()
        {
            cleanup.close();
        }
    }
}

/// PendingSpawn cleanup ownership delivered after builder acceptance.
///
/// This type exposes identity and a consuming activation terminal only. The
/// installed body remains undriven, and all runtime capabilities remain
/// private until activation returns [`ActiveChildReceipt`].
pub struct ChildReceipt {
    core: Option<ChildReceiptCore>,
    execution_kind: ChildExecutionKind,
    drive_gate: ChildDriveGate,
    runtime_installer: Option<ResidentRuntimeInstaller>,
}

impl ChildReceipt {
    fn bind_runtime_installer(
        &mut self,
        installer: ResidentRuntimeInstaller,
    ) -> Result<(), ChildReadyError> {
        let slot = Arc::clone(&installer.slot);
        let core = self
            .core
            .as_mut()
            .expect("a pending receipt binds runtime before consumption");
        let cleanup = core
            .unbound_cleanup
            .take()
            .expect("an accepted pending receipt retains one cleanup baton");
        if let Err(error) = slot.bind_cleanup(cleanup) {
            core.pid.take();
            core.runtime.take();
            return Err(error);
        }
        core.runtime
            .as_ref()
            .expect("an accepted pending receipt retains its sealed runtime")
            .bind_startup_slot(Arc::clone(&slot));
        assert!(
            self.runtime_installer.replace(installer).is_none(),
            "one pending receipt binds one runtime installer"
        );
        assert!(
            core.runtime_slot.replace(slot).is_none(),
            "one pending receipt binds one runtime slot"
        );
        Ok(())
    }

    /// Borrow the exact pending child PID.
    ///
    /// # Panics
    ///
    /// Panics only if an internal caller observes a pending receipt after its
    /// move-only core has been consumed.
    #[must_use]
    pub fn pid(&self) -> &Pid {
        self.core
            .as_ref()
            .expect("a pending receipt can be consumed only once")
            .pid()
    }

    /// Retain a read-only completion observation for an integration test.
    #[doc(hidden)]
    #[must_use]
    pub fn test_startup_completion_observation(&self) -> TestStartupCompletionObservation {
        let core = self
            .core
            .as_ref()
            .expect("a pending receipt can be consumed only once");
        let ticket = if let Some(cleanup) = core.unbound_cleanup.as_ref() {
            Arc::clone(&cleanup.ticket)
        } else {
            let slot = core
                .runtime_slot
                .as_ref()
                .expect("an accepted receipt binds one runtime slot");
            let state = slot
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(
                &state
                    .cleanup
                    .as_ref()
                    .expect("an armed receipt retains one exact cleanup request")
                    .ticket,
            )
        };
        TestStartupCompletionObservation { ticket }
    }

    pub(crate) fn disarm_for_immediate_close(
        mut self,
    ) -> (Pid, DirectoryGeneration, OwnerChildClose) {
        let mut core = self
            .core
            .take()
            .expect("a pending receipt can be closed only once");
        let pid = core
            .pid
            .take()
            .expect("an armed pending receipt retains its PID");
        let close = if let Some(cleanup) = core.unbound_cleanup.take() {
            assert!(cleanup.ticket.claim(), "an unbound cleanup ticket is fresh");
            OwnerChildClose {
                reason: Some(ChildCloseReason::Kill),
                ticket: cleanup.ticket,
            }
        } else if let Some(slot) = core.runtime_slot.take() {
            slot.claim_close_for_owner(ChildCloseReason::Kill)
                .expect("an armed pending receipt owns one cleanup terminal")
        } else {
            panic!("an armed pending receipt retains one cleanup terminal")
        };
        (pid, core.generation, close)
    }

    /// Install closed body wiring and publish the exact child Active.
    ///
    /// # Errors
    ///
    /// Returns the exact admission, activation, startup, or scheduler terminal
    /// selected before the runtime can be released.
    ///
    /// # Panics
    ///
    /// Resumes a panic raised while installing the sealed runtime after first
    /// dropping this receipt so exact cleanup remains armed.
    pub async fn activate(mut self) -> Result<ActiveChildReceipt, ChildReadyError> {
        let (runtime_slot, runtime) = {
            let core = self
                .core
                .as_mut()
                .ok_or(ChildReadyError::AdmissionIncomplete)?;
            let runtime_slot = core
                .runtime_slot
                .as_ref()
                .ok_or(ChildReadyError::AdmissionIncomplete)?;
            let runtime = core
                .runtime
                .take()
                .ok_or(ChildReadyError::AdmissionIncomplete)?;
            (runtime_slot, runtime)
        };
        let wiring = ChildActivationWiring::runtime(
            self.runtime_installer
                .take()
                .ok_or(ChildReadyError::AdmissionIncomplete)?,
        );
        let installed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            wiring.install(runtime, &self.drive_gate)
        }));
        let installation = match installed {
            Ok(Ok(installation)) => installation,
            Ok(Err(error)) => return Err(error),
            Err(payload) => {
                drop(self);
                std::panic::resume_unwind(payload);
            }
        };
        let (reply, receiver) = tokio::sync::oneshot::channel();
        runtime_slot.send_activation(
            self.execution_kind,
            self.drive_gate.clone(),
            ChildActivationReply::Async(reply),
        )?;
        let claim = receiver
            .await
            .map_err(|_| ChildReadyError::SchedulerGone)??;
        claim.consume(installation)?;
        Ok(ActiveChildReceipt {
            core: self.core.take(),
        })
    }

    /// Blocking counterpart to [`Self::activate`].
    ///
    /// # Errors
    ///
    /// Returns the exact admission, activation, startup, or scheduler terminal
    /// selected before the runtime can be released.
    ///
    /// # Panics
    ///
    /// Resumes a panic raised while installing the sealed runtime after first
    /// dropping this receipt so exact cleanup remains armed.
    pub fn activate_blocking(mut self) -> Result<ActiveChildReceipt, ChildReadyError> {
        let (runtime_slot, runtime) = {
            let core = self
                .core
                .as_mut()
                .ok_or(ChildReadyError::AdmissionIncomplete)?;
            let runtime_slot = core
                .runtime_slot
                .as_ref()
                .ok_or(ChildReadyError::AdmissionIncomplete)?;
            let runtime = core
                .runtime
                .take()
                .ok_or(ChildReadyError::AdmissionIncomplete)?;
            (runtime_slot, runtime)
        };
        let wiring = ChildActivationWiring::runtime(
            self.runtime_installer
                .take()
                .ok_or(ChildReadyError::AdmissionIncomplete)?,
        );
        let installed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            wiring.install(runtime, &self.drive_gate)
        }));
        let installation = match installed {
            Ok(Ok(installation)) => installation,
            Ok(Err(error)) => return Err(error),
            Err(payload) => {
                drop(self);
                std::panic::resume_unwind(payload);
            }
        };
        let (reply, receiver) = std::sync::mpsc::channel();
        runtime_slot.send_activation(
            self.execution_kind,
            self.drive_gate.clone(),
            ChildActivationReply::Blocking(reply),
        )?;
        let claim = receiver
            .recv()
            .map_err(|_| ChildReadyError::SchedulerGone)??;
        claim.consume(installation)?;
        Ok(ActiveChildReceipt {
            core: self.core.take(),
        })
    }
}

impl std::fmt::Debug for ChildReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ChildReceipt")
            .field("pid", &self.core.as_ref().map(ChildReceiptCore::pid))
            .finish_non_exhaustive()
    }
}

/// Active cleanup ownership for one exact admitted child.
///
/// Dropping before the consuming ready terminal closes the exact generation.
/// Body runtime authority travels only through its sealed installed receiver;
/// this lifecycle receipt cannot duplicate or steal that authority.
pub struct ActiveChildReceipt {
    core: Option<ChildReceiptCore>,
}

impl ActiveChildReceipt {
    /// Borrow the exact active child PID.
    ///
    /// # Panics
    ///
    /// Panics only if an internal caller observes an active receipt after its
    /// move-only core has been consumed.
    #[must_use]
    pub fn pid(&self) -> &Pid {
        self.core
            .as_ref()
            .expect("an active receipt can be consumed only once")
            .pid()
    }

    /// Pause the next selected close after its exact reason leaves the slot
    /// and before it enters the shutdown-fenced child lane.
    #[cfg(feature = "test-observability")]
    #[doc(hidden)]
    pub fn test_pause_next_selected_close_before_enqueue(
        &self,
        reached: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        let slot = self
            .core
            .as_ref()
            .and_then(|core| core.runtime_slot.as_ref())
            .expect("an active receipt retains its startup runtime slot");
        let mut state = slot
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(
            state
                .close_enqueue_pause
                .replace(SelectedCloseEnqueuePause { reached, release })
                .is_none(),
            "one selected startup close pause may be armed at a time"
        );
    }

    /// Commit the predeclared ready terminal without blocking a Tokio worker.
    ///
    /// # Errors
    ///
    /// Returns the exact startup, link, delivery, or scheduler terminal that
    /// wins before the ready claim is consumed.
    pub async fn finish_ready(self) -> Result<Pid, ChildReadyError> {
        self.finish_ready_claim()
            .await
            .and_then(ChildReadyClaim::consume)
    }

    /// Commit ready while retaining cleanup until a downstream owner accepts.
    #[doc(hidden)]
    pub async fn finish_ready_claim(mut self) -> Result<ChildReadyClaim, ChildReadyError> {
        let core = self
            .core
            .as_mut()
            .expect("an active receipt can be finished only once");
        let (reply, receiver) = tokio::sync::oneshot::channel();
        let ready_link = core.ready_link.take();
        let runtime_slot = core
            .runtime_slot
            .as_ref()
            .ok_or(ChildReadyError::AdmissionIncomplete)?;
        runtime_slot.send_finish_ready(ready_link, ChildReadyReply::Async(reply))?;
        let result = receiver.await.map_err(|_| ChildReadyError::SchedulerGone)?;
        if result.is_ok() {
            let core = self
                .core
                .as_mut()
                .expect("an active receipt can be finished only once");
            core.pid.take();
            core.runtime_slot.take();
            core.unbound_cleanup.take();
        }
        result
    }

    /// Blocking ready terminal retaining the downstream cleanup claim.
    #[doc(hidden)]
    pub fn finish_ready_claim_blocking(mut self) -> Result<ChildReadyClaim, ChildReadyError> {
        let core = self
            .core
            .as_mut()
            .expect("an active receipt can be finished only once");
        let (reply, receiver) = std::sync::mpsc::channel();
        let ready_link = core.ready_link.take();
        let runtime_slot = core
            .runtime_slot
            .as_ref()
            .ok_or(ChildReadyError::AdmissionIncomplete)?;
        runtime_slot.send_finish_ready(ready_link, ChildReadyReply::Blocking(reply))?;
        let result = receiver
            .recv()
            .map_err(|_| ChildReadyError::SchedulerGone)?;
        if result.is_ok() {
            let core = self
                .core
                .as_mut()
                .expect("an active receipt can be finished only once");
            core.pid.take();
            core.runtime_slot.take();
            core.unbound_cleanup.take();
        }
        result
    }

    /// Blocking consuming ready terminal.
    ///
    /// # Errors
    ///
    /// Returns the exact startup, link, delivery, or scheduler terminal that
    /// wins before the ready claim is consumed.
    pub fn finish_ready_blocking(self) -> Result<Pid, ChildReadyError> {
        self.finish_ready_claim_blocking()
            .and_then(ChildReadyClaim::consume)
    }
}

impl std::fmt::Debug for ActiveChildReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ActiveChildReceipt")
            .field("pid", &self.core.as_ref().map(ChildReceiptCore::pid))
            .finish_non_exhaustive()
    }
}

/// Final child sequence source prepared by the original parent completion.
#[cfg(feature = "beam")]
pub(crate) struct SelectedBeamBirthAcknowledgement {
    pub(crate) lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    pub(crate) seq_trace: Option<crate::resident_store::PendingBeamSeqTrace>,
    pub(crate) trace_flags: Option<u32>,
}

/// Existing target lane carrying its owner's publication wake.
#[cfg(feature = "beam")]
#[derive(Clone)]
pub(crate) struct SelectedBeamBirthRoute {
    pub(crate) sender: ChildRequestSender,
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_process::SpawnOpts;
    use dreamvm_term::OwnedTerm;
    use erly_symbols::Atom;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn test_scheduler(atom_table: dreamvm_atom_table::AtomTable) -> crate::Scheduler {
        #[cfg(feature = "beam")]
        {
            crate::Scheduler::new(atom_table, dreamvm_bif_erlang::BifTable::new())
                .expect("qualified test VM clock")
        }
        #[cfg(not(feature = "beam"))]
        {
            crate::ProcessKernel::with_atom_table(atom_table)
        }
    }

    struct IdleProcess;

    impl dreamvm_rust_process::RustProcess for IdleProcess {
        fn handle_message_owned(&mut self, _msg: OwnedTerm) {}
    }

    #[test]
    fn child_sender_alone_wakes_a_parked_process_kernel() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the ingress wake test runtime starts");
        let _entered = runtime.enter();
        let mut kernel = crate::ProcessKernel::new();
        assert!(!kernel.external_ingress_is_active());
        let sender = kernel.spawn_child_sender();
        assert!(!kernel.external_ingress_is_active());
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(|admission, _receiver| {
                admission.seat_rust_process(IdleProcess, ChildConfig::new("wake-child"))
            }),
        );
        let (request, _reply) = SpawnChildRequest::new_blocking(plan);
        std::thread::spawn(move || sender.send(request).expect("the child lane remains open"))
            .join()
            .expect("the child producer publishes its request");
        assert!(!kernel.external_ingress_is_active());

        // Publication before park retains a permit when the child lane is
        // the kernel's only off-owner producer.
        let started = std::time::Instant::now();
        kernel.park_for_io_public(10_000);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "child publication wakes its owner before the idle backstop"
        );
        assert!(kernel.take_one_spawn_child_request().is_some());
    }

    #[test]
    fn first_child_publication_wakes_a_dormant_process_kernel() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the ingress wake test runtime starts");
        let _entered = runtime.enter();
        let mut kernel = crate::ProcessKernel::new();
        let sender = kernel.spawn_child_sender();
        assert!(!kernel.external_ingress_is_active());
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(|admission, _receiver| {
                admission.seat_rust_process(IdleProcess, ChildConfig::new("wake-child"))
            }),
        );
        let (request, _reply) = SpawnChildRequest::new_blocking(plan);
        let producer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(50));
            sender.send(request).expect("the child lane remains open");
        });

        let started = std::time::Instant::now();
        kernel.park_for_io_public(10_000);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "the first child publication wakes its owner before the idle backstop"
        );
        producer
            .join()
            .expect("the child producer publishes its request");
        assert!(!kernel.external_ingress_is_active());
        assert!(kernel.take_one_spawn_child_request().is_some());
    }

    struct DropTrackedProcess(Arc<AtomicUsize>);

    impl Drop for DropTrackedProcess {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl dreamvm_rust_process::RustProcess for DropTrackedProcess {
        fn handle_message_owned(&mut self, _msg: OwnedTerm) {}
    }

    struct PanicDropProcess(Arc<AtomicBool>);

    impl Drop for PanicDropProcess {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
            panic!("post-seat host payload drop");
        }
    }

    impl dreamvm_rust_process::RustProcess for PanicDropProcess {
        fn handle_message_owned(&mut self, _msg: OwnedTerm) {}
    }

    fn armed_slot() -> (
        Arc<ResidentRuntimeSlot>,
        std::sync::mpsc::Receiver<SpawnChildRequest>,
    ) {
        armed_slot_with(|scheduler, pid, generation| {
            ChildExecutionKind::RustHost(
                HostAttachmentKey::validated(scheduler.vm_identity_domain(), pid, generation)
                    .expect("the test PID belongs to its kernel"),
            )
        })
    }

    #[cfg(feature = "beam")]
    fn armed_slot_for(
        kind: ChildExecutionKind,
    ) -> (
        Arc<ResidentRuntimeSlot>,
        std::sync::mpsc::Receiver<SpawnChildRequest>,
    ) {
        armed_slot_with(|_, _, _| kind)
    }

    fn armed_slot_with(
        make_kind: impl FnOnce(&crate::Scheduler, &Pid, DirectoryGeneration) -> ChildExecutionKind,
    ) -> (
        Arc<ResidentRuntimeSlot>,
        std::sync::mpsc::Receiver<SpawnChildRequest>,
    ) {
        let (slot, _cleanup, receiver) = armed_slot_and_cleanup(make_kind);
        (slot, receiver)
    }

    fn armed_slot_and_cleanup(
        make_kind: impl FnOnce(&crate::Scheduler, &Pid, DirectoryGeneration) -> ChildExecutionKind,
    ) -> (
        Arc<ResidentRuntimeSlot>,
        ExactChildCleanup,
        std::sync::mpsc::Receiver<SpawnChildRequest>,
    ) {
        let (slot, cleanup, request, receiver) = unbound_startup_terminal(make_kind);
        assert!(slot.bind_cleanup(request).is_ok());
        (slot, cleanup, receiver)
    }

    fn unbound_startup_terminal(
        make_kind: impl FnOnce(&crate::Scheduler, &Pid, DirectoryGeneration) -> ChildExecutionKind,
    ) -> (
        Arc<ResidentRuntimeSlot>,
        ExactChildCleanup,
        ChildCleanupRequest,
        std::sync::mpsc::Receiver<SpawnChildRequest>,
    ) {
        let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let pid = scheduler.test_admit_resident(SpawnOpts::default());
        let generation = scheduler
            .test_resident_generation(&pid)
            .expect("a resident test PID has one current generation");
        let kind = make_kind(&scheduler, &pid, generation);
        let (sender, receiver) = std::sync::mpsc::channel();
        let sender =
            ChildRequestSender::new(sender, dreamvm_node_substrate::SelectedIngressGate::new());
        let cleanup = ExactChildCleanup::new(pid, generation, kind);
        let request = ChildCleanupRequest {
            retired_release: None,
            pid: cleanup.pid.clone(),
            generation: cleanup.generation,
            kind: cleanup.kind,
            sender,
            ticket: Arc::clone(&cleanup.ticket),
        };
        let slot = Arc::new(ResidentRuntimeSlot {
            state: std::sync::Mutex::new(ResidentRuntimeSlotState {
                selected_release: None,
                phase: ResidentRuntimePhase::Waiting,
                cleanup: None,
                terminal: StartupTerminalState::Armed,
                #[cfg(feature = "test-observability")]
                close_enqueue_pause: None,
                #[cfg(feature = "test-observability")]
                force_ready_release_failure: false,
            }),
            changed: tokio::sync::Notify::new(),
            blocked: std::sync::Condvar::new(),
        });
        (slot, cleanup, request, receiver)
    }

    #[test]
    fn a_ready_startup_wins_the_terminal_over_a_later_resident_close() {
        let (slot, mut cleanup, _requests) =
            armed_slot_and_cleanup(|scheduler, pid, generation| {
                ChildExecutionKind::RustHost(
                    HostAttachmentKey::validated(scheduler.vm_identity_domain(), pid, generation)
                        .expect("the test PID belongs to its kernel"),
                )
            });
        assert!(slot.accept_ready());
        assert!(matches!(
            cleanup.select_selected_runtime_terminal(
                dreamvm_process::SelectedStartupCloseReason::from_owned(OwnedTerm::portable_atom(
                    Atom::known("killed")
                ),),
            ),
            Ok(StartupTerminalSelection::ReadyWon)
        ));
        assert!(
            matches!(
                cleanup
                    .ticket
                    .runtime_binding
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .terminal,
                SelectedStartupBindingTerminal::Armed
            ),
            "ready does not arm a second startup terminal"
        );
        assert!(!cleanup.ticket.is_completed());
    }

    #[test]
    fn a_resident_close_selection_takes_the_terminal_before_ready() {
        let (slot, mut cleanup, _requests) =
            armed_slot_and_cleanup(|scheduler, pid, generation| {
                ChildExecutionKind::RustHost(
                    HostAttachmentKey::validated(scheduler.vm_identity_domain(), pid, generation)
                        .expect("the test PID belongs to its kernel"),
                )
            });
        assert!(matches!(
            cleanup.select_selected_runtime_terminal(
                dreamvm_process::SelectedStartupCloseReason::from_owned(OwnedTerm::portable_atom(
                    Atom::known("killed")
                ),),
            ),
            Ok(StartupTerminalSelection::CloseSelected)
        ));
        assert!(
            !slot.accept_ready(),
            "a selected close leaves no armed startup for ready"
        );
        assert!(!cleanup.ticket.is_completed());
        cleanup.complete();
    }

    #[test]
    fn an_unbound_close_selection_refuses_the_later_runtime_binding() {
        let (slot, mut cleanup, request, _requests) =
            unbound_startup_terminal(|scheduler, pid, generation| {
                ChildExecutionKind::RustHost(
                    HostAttachmentKey::validated(scheduler.vm_identity_domain(), pid, generation)
                        .expect("the test PID belongs to its kernel"),
                )
            });
        assert!(matches!(
            cleanup.select_selected_runtime_terminal(
                dreamvm_process::SelectedStartupCloseReason::from_owned(OwnedTerm::portable_atom(
                    Atom::known("killed")
                ),),
            ),
            Ok(StartupTerminalSelection::CloseSelected)
        ));
        assert!(matches!(
            slot.bind_cleanup(request),
            Err(ChildReadyError::ActivationFailed)
        ));
        assert!(
            !slot.accept_ready(),
            "a preselected close survives its late binding"
        );
    }

    fn pending_receipt_with_config(
        config: ChildConfig,
    ) -> (crate::Scheduler, ChildReceipt, ResidentRuntimeReceiver) {
        let mut kernel = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let request_sender = kernel.spawn_child_sender();
        let (runtime_sender, runtime_receiver) = std::sync::mpsc::channel();
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(move |admission, receiver| {
                runtime_sender
                    .send(receiver)
                    .expect("the test retains its runtime receiver");
                admission.seat_rust_process(IdleProcess, config)
            }),
        );
        let (request, reply) = SpawnChildRequest::new_blocking(plan);
        request_sender
            .send(request)
            .expect("the process kernel retains child ingress");
        let _ = kernel.run_one();
        let receipt = reply
            .recv()
            .expect("the scheduler delivers admission")
            .expect("the child is admitted");
        let runtime_receiver = runtime_receiver
            .recv()
            .expect("the builder delivered its inert receiver");
        (kernel, receipt, runtime_receiver)
    }

    fn pending_receipt() -> (crate::Scheduler, ChildReceipt, ResidentRuntimeReceiver) {
        pending_receipt_with_config(ChildConfig::new("test-child"))
    }

    #[test]
    fn plain_native_admission_has_no_dictionary_heap_words() {
        let (scheduler, receipt, _runtime) = pending_receipt();
        #[cfg(feature = "beam")]
        let kernel = &scheduler.kernel;
        #[cfg(not(feature = "beam"))]
        let kernel = &scheduler;
        assert_eq!(kernel.resident_memory_stats().total_heap_words, 0);
        kernel
            .with_resident(receipt.pid(), |process| {
                assert!(
                    process
                        .native_process_dictionary()
                        .is_none_or(dreamvm_term::ResidentProcessDictionary::is_empty)
                );
                assert!(process.initial_call.is_some());
            })
            .expect("original pending resident");
    }

    #[cfg(feature = "beam")]
    #[test]
    fn scheduler_set_native_child_publishes_and_rolls_back_its_static_home() {
        const N: usize = 2;

        let primary = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let domain = primary.vm_identity_domain().clone();
        let mut schedulers = crate::SchedulerSet::build(primary, N).into_schedulers();
        let mut owner = schedulers.remove(1);
        let sibling = schedulers.remove(0);
        owner
            .kernel
            .claim_resident_home()
            .expect("native-child admission runs on its selected Store home");
        let placement = owner.migration_override();

        let mut attempts = 0usize;
        let mut admitted = Vec::new();
        let pid = loop {
            let mut admission = ChildAdmission::new(&mut owner, SpawnOpts::default(), None, None)
                .expect("the owner reserves one native child");
            let seat = admission
                .seat_rust_process(IdleProcess, ChildConfig::new("placed-native-child"))
                .expect("the native child is seated");
            let pid = seat.pid.clone();
            attempts += 1;
            if crate::home_index(&pid, &domain, N) != Some(1) {
                assert_eq!(placement.get(&pid), Some(1));
                assert!(admission.scheduler.test_contains_resident(&pid));
                assert!(!sibling.test_contains_resident(&pid));
                drop(admission);
                break pid;
            }
            let cleanup = admission.scheduler.spawn_child_sender();
            admitted.push(
                admission
                    .accept(seat, cleanup)
                    .expect("the default-home child is retained for the next reservation"),
            );
            assert!(
                attempts < 64,
                "the test PID stream must exercise a non-default scheduler home"
            );
        };

        assert_eq!(placement.get(&pid), None);
        assert!(!owner.test_contains_resident(&pid));
        drop(admitted);
        let _ = owner.run_one();
    }

    fn install_pending_runtime(
        receipt: &mut ChildReceipt,
    ) -> (ResidentRuntimeInstallation, Arc<ResidentRuntimeSlot>) {
        let slot = Arc::clone(
            receipt
                .core
                .as_ref()
                .and_then(|core| core.runtime_slot.as_ref())
                .expect("accepted receipt binds its exact runtime slot"),
        );
        let runtime = receipt
            .core
            .as_mut()
            .and_then(|core| core.runtime.take())
            .expect("pending receipt retains one runtime value");
        let wiring = ChildActivationWiring::runtime(
            receipt
                .runtime_installer
                .take()
                .expect("pending receipt retains one installer"),
        );
        let installation = wiring
            .install(runtime, &receipt.drive_gate)
            .expect("a live receiver accepts the sealed runtime");
        (installation, slot)
    }

    fn child_plan() -> (
        ChildPlan,
        std::sync::mpsc::Receiver<ResidentRuntimeReceiver>,
    ) {
        let (runtime_sender, runtime_receiver) = std::sync::mpsc::channel();
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(move |admission, receiver| {
                runtime_sender
                    .send(receiver)
                    .expect("the test body retains its sealed runtime receiver");
                admission.seat_rust_process(IdleProcess, ChildConfig::new("test-child"))
            }),
        );
        (plan, runtime_receiver)
    }

    /// Run `operation` on its own thread while this thread plays the owning
    /// scheduler. The bound is wall time, not a count of slots: on a loaded host
    /// the transaction thread can be descheduled for far longer than a thousand
    /// idle slots take, which once failed this helper's callers in 26ms.
    fn drive_blocking<T: Send + 'static>(
        scheduler: &mut crate::Scheduler,
        operation: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        let operation = std::thread::spawn(operation);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while std::time::Instant::now() < deadline {
            let _ = scheduler.run_one();
            if operation.is_finished() {
                return operation
                    .join()
                    .expect("the transaction thread does not panic");
            }
            std::thread::sleep(std::time::Duration::from_micros(50));
        }
        panic!("the blocking child transaction did not complete");
    }

    fn local_resident_spawner(
        scheduler: &mut crate::Scheduler,
        parent: &Pid,
    ) -> ResidentChildSpawner {
        scheduler
            .test_child_spawner_for(parent)
            .expect("the parent has one current resident child lane")
    }

    fn finish_linked_child(
        scheduler: &mut crate::Scheduler,
        spawner: &ResidentChildSpawner,
    ) -> (Pid, ProcessLinkWitness) {
        let (plan, runtime_receiver) = child_plan();
        let (request, reply) = SpawnChildRequest::new_blocking(plan);
        spawner
            .send_linked(request)
            .expect("the current resident submits one linked child");
        let _ = scheduler.run_one();
        let receipt = reply
            .recv()
            .expect("the owner returns one admission result")
            .expect("the exact child is admitted PendingSpawn");
        let mut runtime_receiver = runtime_receiver
            .recv()
            .expect("the body retains its inert runtime receiver");
        // This owner drive processes activation before the caller consumes its
        // claim. It must return without polling the still-sealed Rust host.
        let active = drive_blocking(scheduler, move || receipt.activate_blocking())
            .expect("the exact PendingSpawn child activates");
        let _ = scheduler.run_one();
        assert!(
            runtime_receiver.take_if_active().is_some(),
            "runtime authority appears only after activation claim consumption"
        );
        let claim = drive_blocking(scheduler, move || active.finish_ready_claim_blocking())
            .expect("the exact ready terminal commits");
        claim
            .consume_with_link_witness()
            .expect("the result receiver accepts the ready child")
    }

    #[test]
    fn atom_admission_failure_drops_body_and_releases_process_slot() {
        const CAP: u32 = 5_000;
        let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::new(CAP));
        scheduler
            .atom_table()
            .intern("killed")
            .expect("cleanup's fixed exit atom fits before saturation");
        let mut suffix = 0u32;
        while scheduler.atom_table().len() < CAP {
            scheduler
                .atom_table()
                .intern(&format!("child_admission_cap_filler_{suffix}"))
                .expect("the test fills the atom table to its cap");
            suffix += 1;
        }
        let baseline = u32::try_from(scheduler.test_resident_count())
            .expect("the test resident count fits +P");
        scheduler.set_max_processes(baseline + 1);
        let drops = Arc::new(AtomicUsize::new(0));
        let process_drops = Arc::clone(&drops);
        let registration = Atom::from_utf8(b"unadmitted_child_name").expect("test atom");
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(move |admission, _receiver| {
                admission.seat_rust_process(
                    DropTrackedProcess(process_drops),
                    ChildConfig::new("atom-limit-child").registered(registration),
                )
            }),
        );
        let (request, reply) = SpawnChildRequest::new_blocking(plan);
        scheduler
            .spawn_child_sender()
            .send(request)
            .expect("the scheduler retains admission ingress");
        let _ = scheduler.run_one();

        let error = reply
            .recv()
            .expect("atom admission returns one typed result")
            .expect_err("a full atom table rejects the requested name");
        assert!(matches!(
            error.downcast_ref::<ChildAdmissionError>(),
            Some(ChildAdmissionError::AtomLimit)
        ));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(scheduler.test_resident_count(), baseline as usize);

        let replacement = scheduler
            .try_test_admit_resident(SpawnOpts::default())
            .expect("failed named admission returns its sole +P slot");
        scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
    }

    #[test]
    fn post_seat_registration_failure_contains_host_drop_and_releases_process_slot() {
        const CAP: u32 = 5_000;
        let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::new(CAP));
        scheduler
            .atom_table()
            .intern("killed")
            .expect("cleanup's fixed exit atom fits before saturation");
        let mut suffix = 0u32;
        while scheduler.atom_table().len() < CAP {
            scheduler
                .atom_table()
                .intern(&format!("panicking_child_admission_cap_filler_{suffix}"))
                .expect("the test fills the atom table to its cap");
            suffix += 1;
        }
        let baseline = u32::try_from(scheduler.test_resident_count())
            .expect("the test resident count fits +P");
        scheduler.set_max_processes(baseline + 1);
        let dropped = Arc::new(AtomicBool::new(false));
        let drop_probe = Arc::clone(&dropped);
        let registration = Atom::from_utf8(b"panicking_unadmitted_child").expect("test atom");
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(move |admission, _receiver| {
                admission.seat_rust_process(
                    PanicDropProcess(drop_probe),
                    ChildConfig::new("panicking-post-seat-child").registered(registration),
                )
            }),
        );
        let (request, reply) = SpawnChildRequest::new_blocking(plan);
        scheduler
            .spawn_child_sender()
            .send(request)
            .expect("the scheduler retains admission ingress");
        let _ = scheduler.run_one();
        let error = reply
            .recv()
            .expect("post-seat rollback reports one typed result")
            .expect_err("the full atom table rejects the requested name");
        assert!(matches!(
            error.downcast_ref::<ChildAdmissionError>(),
            Some(ChildAdmissionError::AtomLimit)
        ));
        assert!(dropped.load(Ordering::SeqCst));
        assert_eq!(scheduler.test_resident_count(), baseline as usize);

        let replacement = scheduler
            .try_test_admit_resident(SpawnOpts::default())
            .expect("post-seat rollback returns its sole +P slot");
        scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
    }

    #[test]
    fn builder_failure_after_registration_reaps_name_body_and_process_slot() {
        let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let baseline = u32::try_from(scheduler.test_resident_count())
            .expect("the test resident count fits +P");
        scheduler.set_max_processes(baseline + 1);
        let registration = Atom::from_utf8(b"failed_registered_child").expect("test atom");
        let name = scheduler
            .atom_table()
            .intern(registration.as_str())
            .expect("the test name fits the atom table");
        let drops = Arc::new(AtomicUsize::new(0));
        let process_drops = Arc::clone(&drops);
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(move |admission, _receiver| {
                let _seat = admission.seat_rust_process(
                    DropTrackedProcess(process_drops),
                    ChildConfig::new("failed-registered-child").registered(registration),
                )?;
                Err(Box::new(std::io::Error::other(
                    "injected post-registration builder failure",
                )) as ChildSpawnError)
            }),
        );
        let (request, reply) = SpawnChildRequest::new_blocking(plan);
        scheduler
            .spawn_child_sender()
            .send(request)
            .expect("the scheduler retains admission ingress");
        let _ = scheduler.run_one();

        let error = reply
            .recv()
            .expect("builder failure returns one typed result")
            .expect_err("the injected builder failure rejects admission");
        assert_eq!(
            error.to_string(),
            "injected post-registration builder failure"
        );
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(
            scheduler.test_with_resident_ops(|residents| residents.whereis_name(&name)),
            None
        );
        assert_eq!(scheduler.test_resident_count(), baseline as usize);

        let replacement = scheduler
            .try_test_admit_resident(SpawnOpts::default())
            .expect("post-registration rollback returns its sole +P slot");
        scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
    }

    #[test]
    fn prebind_receiver_loss_closes_after_late_cleanup_binding() {
        for receiver_lost_after_seat in [false, true] {
            let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::default());
            let baseline = u32::try_from(scheduler.test_resident_count())
                .expect("the test resident count fits +P");
            scheduler.set_max_processes(baseline + 1);
            let registration = Atom::from_utf8(if receiver_lost_after_seat {
                b"receiver_lost_after_pending"
            } else {
                b"receiver_lost_before_pending"
            })
            .expect("test atom");
            let name = scheduler
                .atom_table()
                .intern(registration.as_str())
                .expect("the test name fits the atom table");
            let drops = Arc::new(AtomicUsize::new(0));
            let process_drops = Arc::clone(&drops);
            let plan = ChildPlan::new(
                SpawnOpts::default(),
                Box::new(move |admission, receiver| {
                    if receiver_lost_after_seat {
                        let seat = admission.seat_rust_process(
                            DropTrackedProcess(process_drops),
                            ChildConfig::new("receiver-loss-child").registered(registration),
                        )?;
                        drop(receiver);
                        Ok(seat)
                    } else {
                        drop(receiver);
                        admission.seat_rust_process(
                            DropTrackedProcess(process_drops),
                            ChildConfig::new("receiver-loss-child").registered(registration),
                        )
                    }
                }),
            );
            let (request, reply) = SpawnChildRequest::new_blocking(plan);
            scheduler
                .spawn_child_sender()
                .send(request)
                .expect("the scheduler retains admission ingress");
            let _ = scheduler.run_one();

            let mut receipt = reply
                .receiver
                .recv()
                .expect("the owner delivers the pending receipt")
                .expect("the builder seats its exact child");
            let pid = receipt.pid().clone();
            assert_eq!(
                scheduler.test_with_resident_ops(|residents| residents.whereis_name(&name)),
                Some(RegName::Pid(pid.clone()))
            );
            let runtime = Arc::downgrade(
                receipt
                    .core
                    .as_ref()
                    .and_then(|core| core.runtime.as_ref())
                    .expect("the unbound receipt retains one runtime"),
            );
            let installer = reply
                .runtime_installer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
                .expect("the result receiver retains one installer");
            let slot = Arc::clone(&installer.slot);
            assert!(matches!(
                slot.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .terminal,
                StartupTerminalState::ClosePending(ChildCloseReason::Kill)
            ));
            assert!(matches!(
                receipt.bind_runtime_installer(installer),
                Err(ChildReadyError::ActivationFailed)
            ));
            drop(receipt);
            assert!(
                runtime.upgrade().is_none(),
                "failed late binding cannot retain a runtime-slot cycle"
            );
            assert_eq!(drops.load(Ordering::SeqCst), 0);

            let _ = scheduler.run_one();
            assert_eq!(drops.load(Ordering::SeqCst), 1);
            assert_eq!(
                scheduler.test_with_resident_ops(|residents| residents.whereis_name(&name)),
                None
            );
            assert_eq!(scheduler.test_resident_count(), baseline as usize);

            let replacement = scheduler
                .try_test_admit_resident(SpawnOpts::default())
                .expect("receiver loss returns the exact +P slot");
            scheduler
                .test_with_resident_ops(|residents| {
                    residents.register_name(name.clone(), replacement.clone())
                })
                .expect("receiver loss returns the exact registered name");
            scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
            assert_eq!(
                scheduler.test_with_resident_ops(|residents| residents.whereis_name(&name)),
                None
            );
        }
    }

    #[test]
    fn prebind_receiver_and_result_loss_close_in_the_accepting_drain() {
        let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let baseline = u32::try_from(scheduler.test_resident_count())
            .expect("the test resident count fits +P");
        scheduler.set_max_processes(baseline + 1);
        let registration = Atom::from_utf8(b"lost_prebind_result").expect("test atom");
        let name = scheduler
            .atom_table()
            .intern(registration.as_str())
            .expect("the test name fits the atom table");
        let drops = Arc::new(AtomicUsize::new(0));
        let process_drops = Arc::clone(&drops);
        let (seated_tx, seated_rx) = std::sync::mpsc::channel();
        let (continue_tx, continue_rx) = std::sync::mpsc::channel();
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(move |admission, receiver| {
                drop(receiver);
                let seat = admission.seat_rust_process(
                    DropTrackedProcess(process_drops),
                    ChildConfig::new("lost-prebind-result").registered(registration),
                )?;
                seated_tx
                    .send(seat.pid().clone())
                    .expect("the result-loss observer remains live");
                continue_rx
                    .recv()
                    .expect("the result-loss barrier remains live");
                Ok(seat)
            }),
        );
        let (request, reply) = SpawnChildRequest::new_blocking(plan);
        scheduler
            .spawn_child_sender()
            .send(request)
            .expect("the scheduler retains admission ingress");
        let dropper = std::thread::spawn(move || {
            let pid = seated_rx.recv().expect("the builder seats one child");
            drop(reply);
            continue_tx
                .send(())
                .expect("the accepted builder remains live");
            pid
        });

        let _ = scheduler.run_one();
        let pid = dropper.join().expect("the result dropper does not panic");
        assert!(!scheduler.test_with_resident_ops(|residents| residents.is_alive(&pid)));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(
            scheduler.test_with_resident_ops(|residents| residents.whereis_name(&name)),
            None
        );
        assert_eq!(scheduler.test_resident_count(), baseline as usize);
        let replacement = scheduler
            .try_test_admit_resident(SpawnOpts::default())
            .expect("same-drain result loss returns the exact +P slot");
        scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
    }

    #[test]
    fn ready_and_initialization_failure_share_one_terminal_baton() {
        let (ready_slot, ready_requests) = armed_slot();
        assert!(ready_slot.accept_ready(), "ready wins from Armed");
        assert!(
            !ready_slot.close_with_reason(ChildCloseReason::Owned(
                dreamvm_process::SelectedStartupCloseReason::from_owned(OwnedTerm::portable_atom(
                    Atom::known("late_failure")
                ),),
            )),
            "a post-ready initialization failure is not a second terminal"
        );
        assert!(ready_requests.try_recv().is_err());

        let (failed_slot, failed_requests) = armed_slot();
        let reason = dreamvm_process::SelectedStartupCloseReason::from_owned(
            OwnedTerm::portable_atom(Atom::known("init_failed")),
        );
        assert!(failed_slot.close_with_reason(ChildCloseReason::Owned(reason)));
        assert!(
            !failed_slot.accept_ready(),
            "the selected failure beats ready"
        );
        assert!(
            failed_slot
                .claim_close_for_owner(ChildCloseReason::Kill)
                .is_none(),
            "the durable request owns the selected failure reason"
        );
        let request = failed_requests
            .recv()
            .expect("failure queues its exact owner request");
        let SpawnChildRequestKind::Close { reason, ticket, .. } = request.into_kind() else {
            panic!("initialization failure must queue one Close request");
        };
        assert!(ticket.claim(), "the queued owner claims the terminal once");
        let ChildCloseReason::Owned(reason) = reason else {
            panic!("the selected initialization failure retains its reason");
        };
        assert_eq!(
            reason.into_owned().as_portable_atom(),
            Some(&Atom::known("init_failed")),
        );
        ticket.complete();
        assert!(
            !ticket.claim(),
            "the queued request is inert after same-drain owner application"
        );
    }

    #[test]
    fn startup_terminal_wakes_async_and_blocking_completion_waiters() {
        let (ready_slot, ready_requests) = armed_slot();
        let blocking_slot = Arc::clone(&ready_slot);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let blocking = std::thread::spawn(move || {
            started_tx.send(()).expect("test barrier remains live");
            blocking_slot.wait_startup_ready_blocking()
        });
        started_rx.recv().expect("blocking waiter starts");
        assert!(ready_slot.accept_ready());
        assert!(blocking.join().expect("blocking waiter does not panic"));
        assert!(ready_requests.try_recv().is_err());

        let (ready_slot, ready_requests) = armed_slot();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime builds");
        runtime.block_on(async move {
            let waiting = {
                let slot = Arc::clone(&ready_slot);
                tokio::spawn(async move { slot.wait_startup_ready().await })
            };
            tokio::task::yield_now().await;
            assert!(ready_slot.accept_ready());
            assert!(waiting.await.expect("async waiter does not panic"));
            assert!(ready_requests.try_recv().is_err());
        });

        let (closed_slot, closed_requests) = armed_slot();
        let blocking_slot = Arc::clone(&closed_slot);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let blocking = std::thread::spawn(move || {
            started_tx.send(()).expect("test barrier remains live");
            blocking_slot.wait_startup_ready_blocking()
        });
        started_rx.recv().expect("closing waiter starts");
        let claim = closed_slot
            .close_with_reason_claim(ChildCloseReason::Kill)
            .expect("cancellation selects the startup terminal");
        assert!(!blocking.join().expect("closing waiter does not panic"));
        let request = closed_requests.recv().expect("close reaches the owner");
        let SpawnChildRequestKind::Close { ticket, .. } = request.into_kind() else {
            panic!("cancellation must queue one Close request");
        };
        assert!(ticket.claim());
        ticket.complete();
        claim.wait_blocking();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn ready_before_the_fiber_park_publishes_one_exact_cold_wake() {
        let (slot, requests) = armed_slot_for(ChildExecutionKind::BeamFiber);

        assert!(slot.accept_ready());
        assert_eq!(slot.startup_ready_now(), Some(true));
        let request = requests
            .recv()
            .expect("the ready terminal publishes its exact fiber wake");
        assert!(matches!(
            request.into_kind(),
            SpawnChildRequestKind::ReleaseStartupWait {
                kind: ChildExecutionKind::BeamFiber,
                ..
            }
        ));
        assert!(
            !slot.accept_ready(),
            "the central ready terminal cannot publish a duplicate wake"
        );
        assert!(requests.try_recv().is_err());

        let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let (slot, requests) = armed_slot_for(ChildExecutionKind::BeamFiber);
        let (pid, generation) = {
            let state = slot
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let cleanup = state.cleanup.as_ref().expect("original fiber cleanup");
            (cleanup.pid.clone(), cleanup.generation)
        };
        let mut claim = ChildReadyClaim::new(pid, generation, Arc::clone(&slot));
        claim
            .prepare_selected_release()
            .expect("admit original release before result");
        let original = requests.recv().expect("one admitted release source");
        assert!(serve_child_startup_release(&mut scheduler, original));
        assert_eq!(
            slot.startup_ready_now(),
            None,
            "Armed has not published Ready"
        );
        assert!(
            slot.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .selected_release
                .is_some(),
            "Armed retains the exact source instead of waking the fiber"
        );
        assert!(
            requests.try_recv().is_err(),
            "holding a release produces no second request"
        );
        claim
            .prepare_selected_release()
            .expect("heap retry reuses admitted release");
        assert!(
            requests.try_recv().is_err(),
            "retry cannot enqueue a duplicate release"
        );
        claim
            .try_publish_selected_with(|| {})
            .expect("scalar Ready publication");
        assert_eq!(slot.startup_ready_now(), Some(true));
        assert!(
            requests.try_recv().is_err(),
            "publication has no enqueue under its lock"
        );
        claim
            .retire_selected_publication()
            .expect("postlease forwards original source");
        assert!(matches!(
            requests.recv().expect("postlease release").into_kind(),
            SpawnChildRequestKind::ReleaseStartupWait {
                runtime_slot: Some(_),
                ..
            }
        ));
        assert!(
            requests.try_recv().is_err(),
            "exactly one postpublication wake source"
        );

        let (slot, requests) = armed_slot_for(ChildExecutionKind::BeamFiber);
        let (pid, generation) = {
            let state = slot
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let cleanup = state.cleanup.as_ref().expect("abort cleanup");
            (cleanup.pid.clone(), cleanup.generation)
        };
        let mut claim = ChildReadyClaim::new(pid, generation, Arc::clone(&slot));
        claim
            .prepare_selected_release()
            .expect("abort release admitted");
        assert!(serve_child_startup_release(
            &mut scheduler,
            requests.recv().expect("abort source")
        ));
        drop(claim);
        assert_eq!(slot.startup_ready_now(), Some(false));
        assert!(
            slot.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .selected_release
                .is_none(),
            "close withdraws retained source"
        );
        assert!(matches!(
            requests.recv().expect("original close carrier").into_kind(),
            SpawnChildRequestKind::Close {
                retired_release: Some(_),
                ..
            }
        ));
        assert!(
            requests.try_recv().is_err(),
            "abort cannot expose StartupReleased"
        );
    }

    #[test]
    fn initialization_failure_reply_waits_for_owner_cleanup_completion() {
        let (slot, requests) = armed_slot();
        let claim = slot
            .close_with_reason_claim(ChildCloseReason::Kill)
            .expect("failure selects the startup terminal");
        assert_eq!(slot.startup_ready_now(), Some(false));
        let request = requests.recv().expect("failure queues exact cleanup");
        let SpawnChildRequestKind::Close { ticket, .. } = request.into_kind() else {
            panic!("initialization failure must queue one Close request");
        };
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            claim.wait_blocking();
            done_tx.send(()).expect("completion observer remains live");
        });
        assert!(matches!(
            done_rx.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        assert!(ticket.claim());
        ticket.complete();
        done_rx.recv().expect("owner completion wakes the reply");
        waiter.join().expect("completion waiter does not panic");
    }

    #[test]
    fn disconnected_selected_close_settles_each_exact_reason() {
        fn disconnected_request() -> (ChildCleanupRequest, Arc<StartupCloseTicket>) {
            let (_slot, _cleanup, request, receiver) =
                unbound_startup_terminal(|scheduler, pid, generation| {
                    ChildExecutionKind::RustHost(
                        HostAttachmentKey::validated(
                            scheduler.vm_identity_domain(),
                            pid,
                            generation,
                        )
                        .expect("the test PID belongs to its kernel"),
                    )
                });
            let ticket = Arc::clone(&request.ticket);
            drop(receiver);
            (request, ticket)
        }

        let (request, ticket) = disconnected_request();
        request.close_with_reason(ChildCloseReason::Kill);
        assert!(ticket.is_completed());
        let killed = ticket
            .selected_result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("disconnected Kill publishes one result")
            .expect("portable Kill needs no scheduler materialization");
        assert_eq!(
            killed
                .as_portable_atom()
                .expect("Kill settles as a portable atom")
                .as_str(),
            "killed"
        );

        let (request, ticket) = disconnected_request();
        let owned = OwnedTerm::portable_atom(Atom::known("disconnected_owned"));
        request.close_with_reason(ChildCloseReason::Owned(
            dreamvm_process::SelectedStartupCloseReason::from_owned(owned),
        ));
        assert!(ticket.is_completed());
        let owned = ticket
            .selected_result
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("disconnected Owned publishes one result")
            .expect("an owned close remains materialized");
        assert_eq!(
            owned
                .as_portable_atom()
                .expect("the owned fixture remains portable")
                .as_str(),
            "disconnected_owned"
        );

        let (request, ticket) = disconnected_request();
        request.close_with_reason(ChildCloseReason::Source(
            dreamvm_node_substrate::SelectedNativeExitSource::kill(),
        ));
        assert!(ticket.is_completed());
        assert!(matches!(
            ticket
                .selected_result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take(),
            Some(Err(StartupCloseInterrupted))
        ));
    }

    #[test]
    fn queued_and_direct_close_race_applies_exactly_once() {
        let (direct_slot, direct_requests) = armed_slot();
        let direct = direct_slot
            .claim_close_for_owner(ChildCloseReason::Kill)
            .expect("the direct owner claims cleanup once");
        direct.complete();
        assert!(
            !direct_slot.close_with_reason(ChildCloseReason::Kill),
            "direct application prevents a second queued terminal"
        );
        assert!(direct_requests.try_recv().is_err());

        let (queued_slot, queued_requests) = armed_slot();
        assert!(queued_slot.close_with_reason(ChildCloseReason::Kill));
        let queued_request = queued_requests.recv().expect("queued close request");
        let SpawnChildRequestKind::Close { ticket, .. } = queued_request.into_kind() else {
            panic!("startup cleanup queues Close");
        };
        assert!(ticket.claim(), "the queued application can win once");
        ticket.complete();
        assert!(
            queued_slot
                .claim_close_for_owner(ChildCloseReason::Kill)
                .is_none(),
            "a late direct application cannot reap twice"
        );
    }

    #[test]
    fn sealed_child_lane_returns_a_late_ready_request_without_publication() {
        let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let pid = scheduler.test_admit_resident(SpawnOpts::default());
        let generation = scheduler
            .test_resident_generation(&pid)
            .expect("the ready fixture has one generation");
        let gate = dreamvm_node_substrate::SelectedIngressGate::new();
        let (raw, receiver) = std::sync::mpsc::channel();
        let sender = ChildRequestSender::new(raw, gate.clone());
        gate.close();
        let kind = ChildExecutionKind::RustHost(
            HostAttachmentKey::validated(scheduler.vm_identity_domain(), &pid, generation)
                .expect("the late ready request belongs to this kernel"),
        );

        let rejected = sender
            .send(SpawnChildRequest::release_startup_wait(
                pid, generation, kind,
            ))
            .expect_err("shutdown sealing rejects a late ready release")
            .into_request();
        assert!(matches!(
            rejected.into_kind(),
            SpawnChildRequestKind::ReleaseStartupWait { .. }
        ));
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn ready_setup_failure_claims_cleanup_before_reporting_error() {
        let (slot, requests) = armed_slot();
        let result = slot.prepare_ready(|| Err(ChildReadyError::LinkFailed));
        let Err((ChildReadyError::LinkFailed, Some(close))) = result else {
            panic!("link failure must return its same-drain close authority");
        };
        assert!(matches!(
            close.reason.as_ref(),
            Some(ChildCloseReason::Kill)
        ));
        close.complete();
        assert!(!slot.accept_ready());
        assert!(requests.try_recv().is_err());
    }

    #[test]
    fn blocking_runtime_wait_uses_one_predicate_for_release_and_close() {
        let (_kernel, mut receipt, mut receiver) = pending_receipt();
        let (installation, _slot) = install_pending_runtime(&mut receipt);
        assert!(
            receiver.take_if_active().is_none(),
            "installed runtime stays sealed before release"
        );
        assert!(installation.release(&receipt.drive_gate));
        assert!(
            receiver.take_if_active().is_some(),
            "release before the body probe is retained as state"
        );
        assert!(
            receiver.take_if_active().is_none(),
            "the sealed runtime has exactly one body-side owner"
        );

        let (_kernel, mut receipt, receiver) = pending_receipt();
        let (installation, slot) = install_pending_runtime(&mut receipt);
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            started_tx.send(()).expect("test barrier remains live");
            receiver.wait_active_blocking()
        });
        started_rx.recv().expect("waiter reached its barrier");
        slot.blocked.notify_all();
        assert!(installation.release(&receipt.drive_gate));
        assert!(
            waiter.join().expect("waiter does not panic").is_ok(),
            "spurious notification followed by release cannot lose the wake"
        );

        let (mut kernel, mut receipt, receiver) = pending_receipt();
        let (_installation, slot) = install_pending_runtime(&mut receipt);
        let pid = receipt.pid().clone();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            started_tx.send(()).expect("test barrier remains live");
            receiver.wait_active_blocking()
        });
        started_rx.recv().expect("waiter reached its barrier");
        slot.close();
        assert!(matches!(
            waiter.join().expect("waiter does not panic"),
            Err(ChildReadyError::ActivationFailed)
        ));
        let _ = kernel.run_one();
        assert!(!kernel.test_contains_resident(&pid));
    }

    #[test]
    fn receiver_loss_before_runtime_install_closes_pending_generation() {
        let (mut kernel, receipt, receiver) = pending_receipt();
        let pid = receipt.pid().clone();
        drop(receiver);
        assert!(matches!(
            receipt.activate_blocking(),
            Err(ChildReadyError::ActivationFailed)
        ));
        let _ = kernel.run_one();
        assert!(!kernel.test_contains_resident(&pid));
    }

    #[test]
    fn activation_mismatch_releases_directory_guard_before_exact_cleanup() {
        let (mut scheduler, receipt, receiver) = pending_receipt();
        let pid = receipt.pid().clone();
        let ticket = {
            let slot = receipt
                .core
                .as_ref()
                .and_then(|core| core.runtime_slot.as_ref())
                .expect("an accepted receipt binds its exact runtime slot");
            let state = slot
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Arc::clone(
                &state
                    .cleanup
                    .as_ref()
                    .expect("the runtime slot retains the exact cleanup request")
                    .ticket,
            )
        };
        let mismatch = crate::process_kernel::force_pending_native_activation_mismatch();

        assert!(matches!(
            drive_blocking(&mut scheduler, move || receipt.activate_blocking()),
            Err(ChildReadyError::ActivationFailed)
        ));
        drop(mismatch);

        for _ in 0..3 {
            if ticket.is_completed() {
                break;
            }
            let _ = scheduler.run_one();
        }
        assert!(
            ticket.is_completed(),
            "the exact startup cleanup remains settleable after mismatch"
        );
        assert!(!scheduler.test_contains_resident(&pid));
        assert_eq!(scheduler.test_resident_generation(&pid), None);
        assert!(matches!(
            receiver.wait_active_blocking(),
            Err(ChildReadyError::ActivationFailed)
        ));
    }

    #[test]
    fn activation_future_cancellation_makes_the_late_owner_reply_inert() {
        let registration = Atom::from_utf8(b"cancelled_pending_child").expect("test atom");
        let (mut kernel, receipt, receiver) = pending_receipt_with_config(
            ChildConfig::new("cancelled-pending-child").registered(registration.clone()),
        );
        let pid = receipt.pid().clone();
        let name = kernel
            .atom_table()
            .intern(registration.as_str())
            .expect("the admitted name remains interned");
        assert_eq!(
            kernel.test_with_resident_ops(|residents| residents.whereis_name(&name)),
            Some(RegName::Pid(pid.clone()))
        );
        let mut activation = Box::pin(receipt.activate());
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        assert!(matches!(
            std::future::Future::poll(activation.as_mut(), &mut context),
            std::task::Poll::Pending
        ));
        drop(activation);

        let _ = kernel.run_one();
        assert!(
            !kernel.test_contains_resident(&pid),
            "failed activation delivery closes in the same owner drain"
        );
        assert!(matches!(
            receiver.wait_active_blocking(),
            Err(ChildReadyError::ActivationFailed)
        ));
        let _ = kernel.run_one();
        assert!(!kernel.test_contains_resident(&pid));
        assert_eq!(
            kernel.test_with_resident_ops(|residents| residents.whereis_name(&name)),
            None
        );
    }

    #[test]
    fn dropping_a_buffered_ready_claim_closes_the_exact_child() {
        let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let (plan, runtime_receiver) = child_plan();
        let (request, reply) = SpawnChildRequest::new_blocking(plan);
        scheduler
            .spawn_child_sender()
            .send(request)
            .expect("the scheduler retains child ingress");
        let _ = scheduler.run_one();
        let receipt = reply
            .recv()
            .expect("the owner delivers admission")
            .expect("the child is admitted PendingSpawn");
        let pid = receipt.pid().clone();
        let mut runtime_receiver = runtime_receiver
            .recv()
            .expect("the body retains its sealed runtime receiver");
        let active = drive_blocking(&mut scheduler, move || receipt.activate_blocking())
            .expect("the child activates");
        let _ = scheduler.run_one();
        assert!(runtime_receiver.take_if_active().is_some());
        let claim = drive_blocking(&mut scheduler, move || active.finish_ready_claim_blocking())
            .expect("the owner buffers one armed ready claim");
        drop(claim);
        let _ = scheduler.run_one();
        assert!(
            !scheduler.test_contains_resident(&pid),
            "buffering success is not caller acceptance"
        );
    }

    #[test]
    fn receiver_loss_after_ready_retires_an_untaken_runtime() {
        let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let baseline = u32::try_from(scheduler.test_resident_count())
            .expect("the test resident count fits +P");
        scheduler.set_max_processes(baseline + 1);
        let registration = Atom::from_utf8(b"ready_receiver_lost").expect("test atom");
        let name = scheduler
            .atom_table()
            .intern(registration.as_str())
            .expect("the test name fits the atom table");
        let drops = Arc::new(AtomicUsize::new(0));
        let process_drops = Arc::clone(&drops);
        let (receiver_tx, receiver_rx) = std::sync::mpsc::channel();
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(move |admission, receiver| {
                receiver_tx
                    .send(receiver)
                    .expect("the test retains the sealed receiver");
                admission.seat_rust_process(
                    DropTrackedProcess(process_drops),
                    ChildConfig::new("ready-receiver-lost").registered(registration),
                )
            }),
        );
        let (request, reply) = SpawnChildRequest::new_blocking(plan);
        scheduler
            .spawn_child_sender()
            .send(request)
            .expect("the scheduler retains admission ingress");
        let _ = scheduler.run_one();
        let receipt = reply
            .recv()
            .expect("the owner delivers admission")
            .expect("the child is admitted PendingSpawn");
        let pid = receipt.pid().clone();
        let runtime = Arc::downgrade(
            receipt
                .core
                .as_ref()
                .and_then(|core| core.runtime.as_ref())
                .expect("the pending receipt retains one runtime"),
        );
        let receiver = receiver_rx
            .recv()
            .expect("the body retains its sealed receiver");
        let active = drive_blocking(&mut scheduler, move || receipt.activate_blocking())
            .expect("the exact child activates");
        let claim = drive_blocking(&mut scheduler, move || active.finish_ready_claim_blocking())
            .expect("the owner commits one ready claim");
        assert_eq!(claim.consume().expect("the caller accepts ready"), pid);
        assert!(
            runtime.upgrade().is_some(),
            "ready alone leaves the runtime for its body receiver"
        );

        drop(receiver);
        assert!(
            runtime.upgrade().is_none(),
            "post-ready receiver loss must break the sealed runtime cycle"
        );
        assert!(scheduler.test_with_resident_ops(|residents| residents.is_alive(&pid)));
        let _ = scheduler.run_one();
        for _ in 0..4 {
            if !scheduler.test_with_resident_ops(|residents| residents.is_alive(&pid)) {
                break;
            }
            let _ = scheduler.run_one();
        }
        assert!(!scheduler.test_with_resident_ops(|residents| residents.is_alive(&pid)));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(
            scheduler.test_with_resident_ops(|residents| residents.whereis_name(&name)),
            None
        );
        assert_eq!(scheduler.test_resident_count(), baseline as usize);

        let replacement = scheduler
            .try_test_admit_resident(SpawnOpts::default())
            .expect("body-owner loss returns the exact +P slot");
        scheduler
            .test_with_resident_ops(|residents| {
                residents.register_name(name.clone(), replacement.clone())
            })
            .expect("body-owner loss returns the exact registered name");
        scheduler.terminate_process(&replacement, dreamvm_process::ExitReason::Kill);
        assert_eq!(
            scheduler.test_with_resident_ops(|residents| residents.whereis_name(&name)),
            None
        );
    }

    #[test]
    fn receiver_loss_after_install_closes_pending_generation_once() {
        let registration = Atom::from_utf8(b"lost_installed_child").expect("test atom");
        let (mut kernel, mut receipt, receiver) = pending_receipt_with_config(
            ChildConfig::new("lost-installed-child").registered(registration.clone()),
        );
        let (installation, _slot) = install_pending_runtime(&mut receipt);
        let pid = receipt.pid().clone();
        let name = kernel
            .atom_table()
            .intern(registration.as_str())
            .expect("the admitted name remains interned");
        assert_eq!(
            kernel.test_with_resident_ops(|residents| residents.whereis_name(&name)),
            Some(RegName::Pid(pid.clone()))
        );
        drop(receiver);
        assert!(
            !installation.release(&receipt.drive_gate),
            "a lost body owner cannot publish runtime authority"
        );
        drop(receipt);
        let _ = kernel.run_one();
        assert!(
            !kernel.test_contains_resident(&pid),
            "the receiver's sole cleanup baton closes the pending generation"
        );
        let _ = kernel.run_one();
        assert!(!kernel.test_contains_resident(&pid));
        assert_eq!(
            kernel.test_with_resident_ops(|residents| residents.whereis_name(&name)),
            None
        );
    }

    #[test]
    fn single_scheduler_exact_local_request_links_before_ready() {
        let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let parent = scheduler.test_admit_resident(SpawnOpts::default());
        let spawner = local_resident_spawner(&mut scheduler, &parent);
        assert!(matches!(
            spawner.parent,
            ExactRequesterObservation::Local { .. }
        ));

        let (child, _) = finish_linked_child(&mut scheduler, &spawner);
        assert!(
            scheduler
                .test_with_resident(&child, |process| {
                    process.group_leader.as_ref() == Some(&parent)
                        && process
                            .native_process_dictionary()
                            .is_none_or(dreamvm_term::ResidentProcessDictionary::is_empty)
                })
                .unwrap_or(false),
            "plain linked startup inherits group leader without proc_lib metadata"
        );
        assert!(
            scheduler
                .test_with_resident(&parent, |process| {
                    process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&child))
                })
                .unwrap_or(false)
        );
        assert!(
            scheduler
                .test_with_resident(&child, |process| {
                    process
                        .rare_opt()
                        .is_some_and(|rare| rare.links.contains(&parent))
                })
                .unwrap_or(false),
            "both link halves exist before the ready claim is observable"
        );
    }

    #[test]
    fn stale_link_witness_is_rejected_before_child_reservation() {
        let mut scheduler = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let parent = scheduler.test_admit_resident(SpawnOpts::default());
        let generation = scheduler
            .test_resident_generation(&parent)
            .expect("the parent has one current generation");
        let witness = ProcessLinkWitness {
            pid: parent.clone(),
            generation,
        };
        scheduler.terminate_process(&parent, dreamvm_process::ExitReason::Kill);
        let resident_count = scheduler.test_resident_count();
        let built = Arc::new(AtomicBool::new(false));
        let built_by_child = Arc::clone(&built);
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(move |admission, _receiver| {
                built_by_child.store(true, Ordering::SeqCst);
                admission.seat_rust_process(IdleProcess, ChildConfig::new("stale-link-child"))
            }),
        )
        .linked_to_exact(witness);
        let (request, reply) = SpawnChildRequest::new_blocking(plan);
        scheduler
            .spawn_child_sender()
            .send(request)
            .expect("the scheduler retains admission ingress");
        let _ = scheduler.run_one();
        let error = reply
            .recv()
            .expect("stale authority returns one typed result")
            .expect_err("a dead generation cannot authorize a ready link");
        assert!(matches!(
            error.downcast_ref::<ChildAdmissionError>(),
            Some(ChildAdmissionError::RequesterGone)
        ));
        assert!(!built.load(Ordering::SeqCst));
        assert_eq!(scheduler.test_resident_count(), resident_count);
    }

    #[test]
    fn foreign_vm_link_witness_is_rejected_before_child_reservation() {
        let mut source = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let parent = source.test_admit_resident(SpawnOpts::default());
        let witness = ProcessLinkWitness {
            pid: parent.clone(),
            generation: source
                .test_resident_generation(&parent)
                .expect("the source parent has one current generation"),
        };

        let mut destination = test_scheduler(dreamvm_atom_table::AtomTable::default());
        let resident_count = destination.test_resident_count();
        let built = Arc::new(AtomicBool::new(false));
        let built_by_child = Arc::clone(&built);
        let plan = ChildPlan::new(
            SpawnOpts::default(),
            Box::new(move |admission, _receiver| {
                built_by_child.store(true, Ordering::SeqCst);
                admission.seat_rust_process(IdleProcess, ChildConfig::new("foreign-link-child"))
            }),
        )
        .linked_to_exact(witness);
        let (request, reply) = SpawnChildRequest::new_blocking(plan);
        destination
            .spawn_child_sender()
            .send(request)
            .expect("the destination retains admission ingress");
        let _ = destination.run_one();
        let error = reply
            .recv()
            .expect("foreign authority returns one typed result")
            .expect_err("a foreign VM witness cannot authorize a ready link");
        assert!(matches!(
            error.downcast_ref::<ChildAdmissionError>(),
            Some(ChildAdmissionError::RequesterGone)
        ));
        assert!(!built.load(Ordering::SeqCst));
        assert_eq!(destination.test_resident_count(), resident_count);
    }

    #[test]
    fn cut1_spawn_child_request_size_bound() {
        let bytes = core::mem::size_of::<SpawnChildRequest>();
        println!("SpawnChildRequest={bytes}");
        assert!(bytes <= 208);
    }
}
