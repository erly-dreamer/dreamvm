//! Scheduler-local ownership for opaque Rust process hosts.

use std::time::{Duration, Instant};

use dreamvm_process::DirectoryGeneration;
use dreamvm_rust_process::{DriveOutcome, DriveRustProcess, ExitDisposition};

use dreamvm_rust_process::{
    RustHostFatalExit, SelectedNativeReceiveTrace, SelectedRustProcessDriveStop,
};
use dreamvm_term::{Pid, VmIdentityDomain};

type HostStoredExitReason = dreamvm_term::OwnedTerm;

use crate::spawn_child::ChildDriveGate;

/// Exact receive-trace work retained before a native callback may run.
pub(crate) enum PendingSelectedNativeReceiveSettlement {
    Native(SelectedNativeReceiveTrace),
    Recipe {
        tracer: Pid,
        recipe: dreamvm_process::ResidentSeqTraceReceiveRecipe,
    },
}

/// One selected host terminal emitted after its receive event settles.
pub(crate) enum SelectedHostDriveExit {
    RustFatal(RustHostFatalExit),
    OwnerExitReady,
}

pub(crate) enum SelectedHostServiceWork<'host> {
    Drive(&'host mut dyn DriveRustProcess),
    Settle(PendingSelectedNativeReceiveSettlement),
}

pub(crate) enum SelectedHostServiceOutcome {
    Drive(Option<DriveOutcome>),
    Settle(Result<(), PendingSelectedNativeReceiveSettlement>),
}

/// One exact Rust-host send source retained behind the ordered HostOp cutoff.
#[cfg(feature = "beam")]
pub(crate) enum PendingSelectedRustHostSendSource {
    Reply(dreamvm_messaging::SelectedNodeSource),
    Host(dreamvm_node_substrate::SelectedHostSendSource),
}

#[cfg(feature = "beam")]
impl PendingSelectedRustHostSendSource {
    fn retire_with_incident(self) -> Option<HostPanic> {
        match self {
            Self::Reply(source) => source.retire_with_incident(),
            Self::Host(source) => source.retire_with_incident(),
        }
    }
}

/// One exact Rust-host send retained behind the ordered HostOp cutoff.
#[cfg(feature = "beam")]
// Prepared sends stay inline so a host effect can retain its exact ownership
// on refusal without allocating another holder.
#[allow(clippy::large_enum_variant)]
pub(crate) enum PendingSelectedRustHostSendState {
    Unprepared {
        target: crate::task::PendingResidentSendTarget,
        source: PendingSelectedRustHostSendSource,
    },
    Preflight {
        preflight: crate::task::PendingResidentSendPreflight,
        source: PendingSelectedRustHostSendSource,
    },
    Build {
        preflight: crate::task::PendingResidentSendPreflight,
        owned: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
        retirement_incident: bool,
    },
    Owned {
        preflight: crate::task::PendingResidentSendPreflight,
        source: dreamvm_term::OwnedTerm,
        retirement_incident: bool,
    },
    Detaching {
        preflight: crate::task::PendingResidentSendPreflight,
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        retirement_incident: bool,
    },
    PaidStart {
        preflight: crate::task::PendingResidentSendPreflight,
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        sources: dreamvm_process::ResidentSendSources,
        retirement_incident: bool,
    },
    PaidProgress {
        preflight: crate::task::PendingResidentSendPreflight,
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        sources: dreamvm_process::ResidentNativeSendPaidSources,
        retirement_incident: bool,
    },
    PaidFailed {
        preflight: crate::task::PendingResidentSendPreflight,
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        sources: dreamvm_process::ResidentNativeSendPaidSources,
        error: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
        retirement_incident: bool,
    },
    Repricing {
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        pending: crate::task::PendingResidentSend,
        phase: RustHostSendRepricePhase,
    },
    Prepared(crate::task::PendingResidentSend),
}

#[cfg(feature = "beam")]
pub(crate) enum RustHostSendRepricePhase {
    Start,
    Running,
    Failed(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
}

/// Admission purpose retained through hosted effect retries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RustHostEffectPurpose {
    Live,
    TerminalCallback,
}

/// Contained owner for a pending Rust-host send transaction.
#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedRustHostSend {
    purpose: RustHostEffectPurpose,
    state: Option<PendingSelectedRustHostSendState>,
}

/// Preparation state for one callback-requested selected hosted exit.
#[allow(
    clippy::large_enum_variant,
    reason = "hosted-exit phases transfer the original source and retained build plan without another allocation"
)]
pub(crate) enum PendingSelectedHostedExitState {
    Source(dreamvm_node_substrate::SelectedHostedExitSource),
    Build {
        owned: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
        retirement_incident: bool,
    },
    Owned(dreamvm_term::OwnedTerm),
    Waiting {
        callback_reason: Option<dreamvm_term::OwnedTerm>,
    },
}

/// Contained owner for the exact hosted-exit source at the HostOp FIFO head.
pub(crate) struct PendingSelectedHostedExit {
    state: Option<PendingSelectedHostedExitState>,
    ack: Option<dreamvm_node_substrate::SelectedHostedExitAck>,
}

/// The sole owned operation withholding later HostOps on this scheduler.
/// Opaque source owners and prepared deliveries retain no borrowed resident
/// words; source-detach words remain in the original inventoried resident.
struct PendingSelectedHostOperation {
    key: HostAttachmentKey,
    state: PendingSelectedHostOperationState,
}

#[allow(
    clippy::large_enum_variant,
    reason = "move the original FIFO operation without allocating another holder"
)]
enum PendingSelectedHostOperationState {
    #[cfg(feature = "beam")]
    Send(PendingSelectedRustHostSend),
    HostedExit(PendingSelectedHostedExit),
}

impl PendingSelectedHostedExit {
    pub(crate) fn source(
        source: dreamvm_node_substrate::SelectedHostedExitSource,
        ack: Option<dreamvm_node_substrate::SelectedHostedExitAck>,
    ) -> Self {
        Self {
            state: Some(PendingSelectedHostedExitState::Source(source)),
            ack,
        }
    }

    pub(crate) fn from_parts(
        state: PendingSelectedHostedExitState,
        ack: Option<dreamvm_node_substrate::SelectedHostedExitAck>,
    ) -> Self {
        Self {
            state: Some(state),
            ack,
        }
    }

    pub(crate) fn into_parts(
        mut self,
    ) -> (
        PendingSelectedHostedExitState,
        Option<dreamvm_node_substrate::SelectedHostedExitAck>,
    ) {
        (
            self.state
                .take()
                .expect("a pending hosted exit retains one exact state"),
            self.ack.take(),
        )
    }
}

impl Drop for PendingSelectedHostedExit {
    fn drop(&mut self) {
        if let Some(ack) = self.ack.take() {
            ack.complete(dreamvm_node_substrate::SelectedHostedExitBuildOutcome::Rejected);
        }
        let state = self.state.take();
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(state)))
        {
            retire_panic_contained(incident);
        }
    }
}

#[cfg(feature = "beam")]
impl PendingSelectedRustHostSend {
    pub(crate) fn unprepared_reply(
        target: dreamvm_messaging::runtime::ReplyTarget,
        source: dreamvm_messaging::SelectedNodeSource,
    ) -> Self {
        Self {
            purpose: RustHostEffectPurpose::Live,
            state: Some(PendingSelectedRustHostSendState::Unprepared {
                target: target.into(),
                source: PendingSelectedRustHostSendSource::Reply(source),
            }),
        }
    }

    pub(crate) fn unprepared_host(
        target: crate::task::PendingResidentSendTarget,
        source: dreamvm_node_substrate::SelectedHostSendSource,
    ) -> Self {
        Self {
            purpose: RustHostEffectPurpose::Live,
            state: Some(PendingSelectedRustHostSendState::Unprepared {
                target,
                source: PendingSelectedRustHostSendSource::Host(source),
            }),
        }
    }

    pub(crate) fn from_state_for(
        purpose: RustHostEffectPurpose,
        state: PendingSelectedRustHostSendState,
    ) -> Self {
        Self {
            purpose,
            state: Some(state),
        }
    }

    pub(crate) fn purpose(&self) -> RustHostEffectPurpose {
        self.purpose
    }

    pub(crate) fn for_terminal_callback(mut self) -> Self {
        self.purpose = RustHostEffectPurpose::TerminalCallback;
        self
    }

    pub(crate) fn into_state(mut self) -> PendingSelectedRustHostSendState {
        self.state
            .take()
            .expect("a pending RustHost send retains one exact state")
    }

    pub(crate) fn detach_request(
        &self,
    ) -> Option<dreamvm_process::ResidentSendSourceDetachRequest> {
        match self.state.as_ref() {
            Some(
                PendingSelectedRustHostSendState::Detaching { request, .. }
                | PendingSelectedRustHostSendState::PaidStart { request, .. }
                | PendingSelectedRustHostSendState::PaidProgress { request, .. }
                | PendingSelectedRustHostSendState::PaidFailed { request, .. }
                | PendingSelectedRustHostSendState::Repricing { request, .. },
            ) => Some(*request),
            Some(PendingSelectedRustHostSendState::Prepared(
                crate::task::PendingResidentSend::SourcesPrepared { preflight, .. },
            )) => match &preflight.completion {
                crate::task::PendingResidentSendCompletion::RustHost(request, _, _) => *request,
                _ => None,
            },
            Some(PendingSelectedRustHostSendState::Prepared(
                crate::task::PendingResidentSend::Prepared { completion, .. },
            )) => match completion {
                crate::task::PendingResidentSendCompletion::RustHost(request, _, _) => *request,
                _ => None,
            },
            Some(
                PendingSelectedRustHostSendState::Unprepared { .. }
                | PendingSelectedRustHostSendState::Preflight { .. }
                | PendingSelectedRustHostSendState::Build { .. }
                | PendingSelectedRustHostSendState::Owned { .. }
                | PendingSelectedRustHostSendState::Prepared(_),
            )
            | None => None,
        }
    }

    pub(crate) fn retire_with_incident(mut self) -> Option<HostPanic> {
        let state = self.state.take();
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match state {
            Some(PendingSelectedRustHostSendState::Unprepared { source, .. }) => {
                if let Some(incident) = source.retire_with_incident() {
                    std::panic::resume_unwind(incident);
                }
            }
            Some(PendingSelectedRustHostSendState::Preflight { source, .. }) => {
                if let Some(incident) = source.retire_with_incident() {
                    std::panic::resume_unwind(incident);
                }
            }
            Some(
                PendingSelectedRustHostSendState::Prepared(pending)
                | PendingSelectedRustHostSendState::Repricing { pending, .. },
            ) => {
                if let Some(incident) = pending.retire_with_incident() {
                    std::panic::resume_unwind(incident);
                }
            }
            other => drop(other),
        }))
        .err()
    }
}

#[cfg(feature = "beam")]
impl Drop for PendingSelectedRustHostSend {
    fn drop(&mut self) {
        let state = self.state.take();
        let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match state {
            Some(PendingSelectedRustHostSendState::Unprepared { source, .. }) => {
                if let Some(incident) = source.retire_with_incident() {
                    std::panic::resume_unwind(incident);
                }
            }
            Some(PendingSelectedRustHostSendState::Preflight { source, .. }) => {
                if let Some(incident) = source.retire_with_incident() {
                    std::panic::resume_unwind(incident);
                }
            }
            Some(
                PendingSelectedRustHostSendState::Prepared(pending)
                | PendingSelectedRustHostSendState::Repricing { pending, .. },
            ) => {
                if let Some(incident) = pending.retire_with_incident() {
                    std::panic::resume_unwind(incident);
                }
            }
            other => drop(other),
        }))
        .err();
        if let Some(incident) = incident {
            retire_panic_contained(incident);
        }
    }
}

/// One contained destructor or callback panic payload from a host attachment.
pub(crate) type HostPanic = Box<dyn std::any::Any + Send + 'static>;

/// Destroy one already-caught incident without allowing its payload
/// destructor to unwind the scheduler.
///
/// A hostile payload can panic while it is being dropped. Catch that second
/// incident as well. Its replacement payload cannot be destroyed recursively
/// without permitting an unbounded panic chain, so that final payload is the
/// sole deliberately leaked terminal object.
pub(crate) fn retire_panic_contained(payload: HostPanic) {
    if let Err(replacement) =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
    {
        std::mem::forget(replacement);
    }
}

/// VM-local packed PID coordinate used only inside one attachment store.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct ResidentKey(u64);

impl ResidentKey {
    fn from_pid(identity_domain: &VmIdentityDomain, pid: &Pid) -> Option<Self> {
        let (id, serial) = pid.local_parts(identity_domain)?;
        Some(Self((u64::from(id) << 32) | u64::from(serial)))
    }
}

/// Generation of one opaque attachment within a resident lifetime.
///
/// The current runtime permits one Rust host for one directory generation, so
/// only the initial value can be minted. Keeping this generation independently
/// typed prevents the ResidentStore authority from conflating directory and
/// attachment reuse.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct HostAttachmentGeneration(u64);

impl HostAttachmentGeneration {
    const INITIAL: Self = Self(1);
}

/// Exact scheduler-local identity for one Rust host attachment.
///
/// The packed resident coordinate is meaningful only after the owning store's
/// VM domain validates the full PID. Every operation repeats that validation
/// and compares the entry's retained PID, directory generation, and attachment
/// generation before touching the opaque host.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct HostAttachmentKey {
    resident: ResidentKey,
    directory: DirectoryGeneration,
    attachment: HostAttachmentGeneration,
}

impl HostAttachmentKey {
    /// The directory generation this key was validated against.
    pub(crate) const fn directory_generation(self) -> DirectoryGeneration {
        self.directory
    }

    pub(crate) fn validated(
        identity_domain: &VmIdentityDomain,
        pid: &Pid,
        directory: DirectoryGeneration,
    ) -> Option<Self> {
        Some(Self {
            resident: ResidentKey::from_pid(identity_domain, pid)?,
            directory,
            attachment: HostAttachmentGeneration::INITIAL,
        })
    }

    /// Whether this key still names the exact resident at `directory`.
    pub(crate) fn matches(
        self,
        identity_domain: &VmIdentityDomain,
        pid: &Pid,
        directory: DirectoryGeneration,
    ) -> bool {
        Self::validated(identity_domain, pid, directory) == Some(self)
    }
}

enum HostAttachmentPhase {
    Pending {
        host: Box<dyn DriveRustProcess>,
        gate: ChildDriveGate,
    },
    ActiveGated {
        host: Box<dyn DriveRustProcess>,
        gate: ChildDriveGate,
    },
    Active(Box<dyn DriveRustProcess>),
    /// The immediate terminal callback already ran. The composite resident
    /// close retains final payload destruction through this exact keyed phase.
    ///
    TerminalPending {
        host: Box<dyn DriveRustProcess>,
        /// Exact reason selected when this immediate terminal began.
        reason: HostStoredExitReason,
        callback_panic: Option<HostPanic>,
    },
    /// The host selected a deferred exit and has already been dropped. The
    /// exact key remains until the FIFO completion closes the process.
    Closing {
        /// `None` exists only while an allocation-free phase transition owns
        /// the payload locally. A published deferred tombstone always carries
        /// the exact begin-time reason.
        reason: Option<HostStoredExitReason>,
        drop_panic: Option<HostPanic>,
    },
}

/// Exact opaque host payload detached for one composite resident close.
///
/// The kernel's terminal close takes this once, after its directory close
/// claim, and destroys it under containment beside the resident body.
pub(crate) enum DetachedHostAttachment {
    Live(Box<dyn DriveRustProcess>),
    TerminalPending {
        host: Box<dyn DriveRustProcess>,
        // Retain the exact selected reason through contained destruction. The
        // relationship walk already owns its cloned ExitReason by this point.
        _reason: HostStoredExitReason,
        callback_panic: Option<HostPanic>,
    },
    DeferredTombstone {
        // Retain the exact begin-time reason until the composite close owns
        // attachment destruction. Selection reads the reason from the store
        // before the close claim, so the detached tail need only keep it live.
        _reason: HostStoredExitReason,
        drop_panic: Option<HostPanic>,
    },
}

impl DetachedHostAttachment {
    /// Destroy the payload without letting its destructor panic escape.
    pub(crate) fn drop_contained(self) -> Result<(), HostPanic> {
        match self {
            Self::Live(host) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(host)))
            }
            Self::TerminalPending {
                host,
                _reason: _,
                callback_panic,
            } => {
                let drop_panic =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(host))).err();
                callback_panic.or(drop_panic).map_or(Ok(()), Err)
            }
            Self::DeferredTombstone { drop_panic, .. } => drop_panic.map_or(Ok(()), Err),
        }
    }
}

/// Exact host phase observed before one composite resident terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreparedHostTerminalPhase {
    Live,
    TerminalPending,
    Deferred,
}

/// Move-only proof that one exact resident host or tombstone was validated.
///
/// This token carries no payload authority. It can only be consumed by the
/// scheduler-local store which minted it, after the resident close has passed
/// every other preflight.
pub(crate) struct PreparedHostTerminalAttachment {
    pid: Pid,
    directory: DirectoryGeneration,
    key: HostAttachmentKey,
    phase: PreparedHostTerminalPhase,
}

impl PreparedHostTerminalAttachment {
    pub(crate) fn is_live(&self) -> bool {
        self.phase == PreparedHostTerminalPhase::Live
    }

    pub(crate) fn is_deferred(&self) -> bool {
        self.phase == PreparedHostTerminalPhase::Deferred
    }

    pub(crate) fn is_terminal_pending(&self) -> bool {
        self.phase == PreparedHostTerminalPhase::TerminalPending
    }
}

/// Scheduler-selected lifecycle policy, independent of the external reason.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HostTerminalExitPolicy {
    Orderly,
    UntrappableKill,
    ShutdownCancellation,
}

/// Result of selecting one live host's terminal callback.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HostTerminalSelection {
    Immediate,
    Deferred,
}

impl HostAttachmentPhase {
    fn host(&self) -> Option<&dyn DriveRustProcess> {
        match self {
            Self::Pending { host, .. } | Self::ActiveGated { host, .. } | Self::Active(host) => {
                Some(host.as_ref())
            }
            Self::TerminalPending { .. } | Self::Closing { .. } => None,
        }
    }

    fn prepared_terminal_phase(&self) -> Option<PreparedHostTerminalPhase> {
        match self {
            Self::Pending { .. } | Self::ActiveGated { .. } | Self::Active(_) => {
                Some(PreparedHostTerminalPhase::Live)
            }
            Self::TerminalPending { .. } => Some(PreparedHostTerminalPhase::TerminalPending),
            Self::Closing {
                reason: Some(_), ..
            } => Some(PreparedHostTerminalPhase::Deferred),
            Self::Closing { reason: None, .. } => None,
        }
    }
}

struct HostAttachmentEntry {
    pending_request: Option<crate::process_kernel::ResidentRequestBox>,
    #[cfg(feature = "beam")]
    native_apply_generation: u64,
    key: HostAttachmentKey,
    pid: Pid,
    phase: HostAttachmentPhase,
    /// Receive event which must publish before this host enters user code.
    pending_receive_trace: Option<PendingSelectedNativeReceiveSettlement>,

    pending_exit: bool,
}

/// Original quiescent host entry retained while its process executes BEAM.
/// It owns detached Rust state only, never a resident execution word.
#[cfg(feature = "beam")]
pub(crate) struct ParkedRustHome {
    entry: Option<HostAttachmentEntry>,
}

#[cfg(feature = "beam")]
impl ParkedRustHome {
    pub(crate) fn key(&self) -> HostAttachmentKey {
        self.entry
            .as_ref()
            .expect("parked home retains its entry")
            .key
    }
}

#[cfg(feature = "beam")]
impl Drop for ParkedRustHome {
    fn drop(&mut self) {
        let entry = self.entry.take();
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(entry)))
        {
            retire_panic_contained(incident);
        }
    }
}

/// Exact live Rust-host attachment retained across one resident root scope.
///
/// The attachment payload is deliberately opaque. Selected native values are
/// public [`dreamvm_term::OwnedTerm`] owners, never resident execution words,
/// so the complete process inventory needs only retain this exact keyed entry
/// while it enumerates the resident heap and mailbox roots.
pub(crate) struct RustHostAttachmentRootAuthority<'scope> {
    entry: &'scope HostAttachmentEntry,
    purpose: RustHostEffectPurpose,
    retained_send: bool,
    owner_exit_prefix: bool,
}

impl RustHostAttachmentRootAuthority<'_> {
    #[cfg(feature = "beam")]
    pub(crate) fn key(&self) -> HostAttachmentKey {
        self.entry.key
    }

    pub(crate) fn retain(&self) {
        let HostAttachmentEntry {
            pending_request: _,
            #[cfg(feature = "beam")]
                native_apply_generation: _,
            key: _,
            pid: _,
            phase,
            pending_receive_trace,
            pending_exit: _,
        } = self.entry;
        assert!(
            match self.purpose {
                RustHostEffectPurpose::Live =>
                    matches!(phase, HostAttachmentPhase::Active(_))
                        || (self.owner_exit_prefix
                            && matches!(phase, HostAttachmentPhase::ActiveGated { .. }))
                        || (self.retained_send
                            && matches!(
                                phase,
                                HostAttachmentPhase::Pending { .. }
                                    | HostAttachmentPhase::ActiveGated { .. }
                            )),
                RustHostEffectPurpose::TerminalCallback => matches!(
                    phase,
                    HostAttachmentPhase::TerminalPending { .. }
                        | HostAttachmentPhase::Closing { .. }
                ),
            },
            "a RustHost root scope retains one live active attachment"
        );
        let _: &Option<PendingSelectedNativeReceiveSettlement> = pending_receive_trace;
    }

    #[cfg(feature = "beam")]
    pub(crate) fn reborrow(&self) -> RustHostAttachmentRootAuthority<'_> {
        RustHostAttachmentRootAuthority {
            entry: self.entry,
            purpose: self.purpose,
            retained_send: self.retained_send,
            owner_exit_prefix: self.owner_exit_prefix,
        }
    }

    /// Whether this exact attachment still owes receive-trace publication.
    ///
    /// A native reply cannot enter sender-side encoding while the message
    /// which resumed its host is still hidden behind the receive-trace gate.
    /// Reading the bit through the keyed root authority avoids a second,
    /// unqualified host lookup between owner validation and heap admission.
    #[cfg(feature = "beam")]
    pub(crate) fn receive_trace_pending(&self) -> bool {
        self.entry.pending_receive_trace.is_some()
    }
}

/// Capacity-complete host state prepared before PendingSpawn publication.
pub(crate) struct PreparedHostAttachment {
    key: HostAttachmentKey,
    pid: Pid,
    host: Option<Box<dyn DriveRustProcess>>,
    gate: ChildDriveGate,
}

impl Drop for PreparedHostAttachment {
    fn drop(&mut self) {
        if let Some(host) = self.host.take() {
            drop_host_contained(host);
        }
    }
}

/// One pending host attachment installed behind an admission rollback guard.
///
/// Dropping the guard removes the exact entry again and destroys the user
/// payload contained, so a failed admission never leaves an ownerless host
/// installed. [`Self::commit`] disarms it once the resident is published.
pub(crate) struct CommittedPendingHostAttachment<'store> {
    store: Option<&'store mut HostAttachmentStore>,
    key: HostAttachmentKey,
    pid: Pid,
}

impl CommittedPendingHostAttachment<'_> {
    pub(crate) fn commit(mut self) -> HostAttachmentKey {
        self.store = None;
        self.key
    }
}

impl Drop for CommittedPendingHostAttachment<'_> {
    fn drop(&mut self) {
        let Some(store) = self.store.take() else {
            return;
        };
        let index = store
            .entries
            .get_index_of(&self.key.resident)
            .filter(|index| {
                let entry = &store.entries[*index];
                HostAttachmentStore::entry_matches(entry, &self.pid, self.key)
                    && matches!(entry.phase, HostAttachmentPhase::Pending { .. })
            });
        let Some(index) = index else {
            if std::thread::panicking() {
                return;
            }
            panic!("an armed pending host attachment remains installed");
        };
        let _operation = store.take_operation_for(self.key);
        let entry = store
            .entries
            .shift_remove_index(index)
            .expect("the exact rollback seat remains installed")
            .1;
        let host = match entry.phase {
            HostAttachmentPhase::Pending { host, .. } => host,
            _ => unreachable!("the private pending attachment remains pending"),
        };
        drop_host_contained(host);
    }
}

/// One installed active host that remains private until PID publication.
///
/// Drop removes the exact attachment before user payload destruction. The
/// caller declares the PID publication before this guard and the resident
/// guard after it, yielding resident, attachment, then `+P` rollback order.
pub(crate) struct CommittedActiveHostAttachment<'store> {
    store: Option<&'store mut HostAttachmentStore>,
    key: HostAttachmentKey,
    pid: Pid,
}

impl CommittedActiveHostAttachment<'_> {
    pub(crate) fn commit(mut self) -> HostAttachmentKey {
        self.store = None;
        self.key
    }
}

impl Drop for CommittedActiveHostAttachment<'_> {
    fn drop(&mut self) {
        let Some(store) = self.store.take() else {
            return;
        };
        let index = store
            .entries
            .get_index_of(&self.key.resident)
            .filter(|index| {
                let entry = &store.entries[*index];
                HostAttachmentStore::entry_matches(entry, &self.pid, self.key)
                    && matches!(entry.phase, HostAttachmentPhase::Active(_))
            });
        let Some(index) = index else {
            if std::thread::panicking() {
                return;
            }
            panic!("an armed private host attachment remains installed");
        };
        let _operation = store.take_operation_for(self.key);
        let entry = store
            .entries
            .shift_remove_index(index)
            .expect("the exact rollback seat remains installed")
            .1;
        let host = match entry.phase {
            HostAttachmentPhase::Active(host) => host,
            _ => unreachable!("the private active attachment remains active"),
        };
        drop_host_contained(host);
    }
}

/// Destroy one host payload without letting its panic escape a rollback.
fn drop_host_contained(host: Box<dyn DriveRustProcess>) {
    let already_panicking = std::thread::panicking();
    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(host)));
    if !already_panicking && let Err(payload) = dropped {
        std::panic::resume_unwind(payload);
    }
}

/// Capacity-complete active host prepared before resident publication.
pub(crate) struct PreparedActiveHostAttachment {
    key: HostAttachmentKey,
    pid: Pid,
    host: Option<Box<dyn DriveRustProcess>>,
}

impl PreparedActiveHostAttachment {
    pub(crate) const fn key(&self) -> HostAttachmentKey {
        self.key
    }
}

impl Drop for PreparedActiveHostAttachment {
    fn drop(&mut self) {
        if let Some(host) = self.host.take() {
            drop_host_contained(host);
        }
    }
}

#[derive(Debug)]
pub(crate) struct HostAttachmentCapacityError;

impl PreparedHostAttachment {
    pub(crate) const fn key(&self) -> HostAttachmentKey {
        self.key
    }
}

/// One scheduler's concrete opaque Rust-host attachment authority.
///
/// The ordered map preserves the established host drive order and resolves
/// exact resident keys without scanning unrelated PIDs. It is private storage,
/// not a second backend or generic attachment abstraction. Fiber ownership
/// remains in its separate thread-affine registry.
pub(crate) struct HostAttachmentStore {
    identity_domain: VmIdentityDomain,
    entries: indexmap::IndexMap<ResidentKey, HostAttachmentEntry>,
    ordered_operation: Option<PendingSelectedHostOperation>,
    #[cfg(test)]
    fail_next_active_prepare: bool,
    #[cfg(all(test, feature = "beam"))]
    fail_next_apply_restore: bool,
}

impl HostAttachmentStore {
    pub(crate) fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            entries: indexmap::IndexMap::new(),
            ordered_operation: None,
            #[cfg(test)]
            fail_next_active_prepare: false,
            #[cfg(all(test, feature = "beam"))]
            fail_next_apply_restore: false,
        }
    }

    #[cfg_attr(not(feature = "beam"), allow(dead_code))]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries
            .values()
            .all(|entry| matches!(entry.phase, HostAttachmentPhase::Closing { .. }))
    }

    /// Whether no exact host attachment or deferred tombstone remains.
    ///
    /// Unlike [`Self::is_empty`], this distinguishes a retained `Closing`
    /// tombstone from a completely drained attachment registry. Scheduler
    /// destruction may cross a thread only in the latter state.
    pub(crate) fn is_vacant(&self) -> bool {
        self.entries.is_empty() && self.ordered_operation.is_none()
    }

    fn take_operation_for(
        &mut self,
        key: HostAttachmentKey,
    ) -> Option<PendingSelectedHostOperation> {
        if self
            .ordered_operation
            .as_ref()
            .is_some_and(|head| head.key == key)
        {
            self.ordered_operation.take()
        } else {
            None
        }
    }

    fn hosted_exit_for(&self, key: HostAttachmentKey) -> Option<&PendingSelectedHostedExit> {
        let head = self
            .ordered_operation
            .as_ref()
            .filter(|head| head.key == key)?;
        match &head.state {
            PendingSelectedHostOperationState::HostedExit(pending) => Some(pending),
            #[cfg(feature = "beam")]
            PendingSelectedHostOperationState::Send(_) => None,
        }
    }

    fn selected_send_key(&self) -> Option<HostAttachmentKey> {
        let head = self.ordered_operation.as_ref()?;
        match head.state {
            #[cfg(feature = "beam")]
            PendingSelectedHostOperationState::Send(_) => Some(head.key),
            PendingSelectedHostOperationState::HostedExit(_) => None,
        }
    }

    fn key_for(&self, pid: &Pid, directory: DirectoryGeneration) -> Option<HostAttachmentKey> {
        HostAttachmentKey::validated(&self.identity_domain, pid, directory)
    }

    fn entry_matches(entry: &HostAttachmentEntry, pid: &Pid, key: HostAttachmentKey) -> bool {
        entry.key == key && entry.pid == *pid
    }

    fn has_resident(&self, resident: ResidentKey) -> bool {
        self.entries.contains_key(&resident)
    }

    fn entry_for_pid(&self, pid: &Pid) -> Option<&HostAttachmentEntry> {
        let resident = ResidentKey::from_pid(&self.identity_domain, pid)?;
        self.entries
            .get(&resident)
            .filter(|entry| entry.pid == *pid)
    }

    fn entry_for_pid_mut(&mut self, pid: &Pid) -> Option<&mut HostAttachmentEntry> {
        let resident = ResidentKey::from_pid(&self.identity_domain, pid)?;
        self.entries
            .get_mut(&resident)
            .filter(|entry| entry.pid == *pid)
    }

    fn install_entry(&mut self, entry: HostAttachmentEntry) {
        assert!(
            self.entries.len() < self.entries.capacity(),
            "the complete host seat is reserved before publication"
        );
        let indexmap::map::Entry::Vacant(seat) = self.entries.entry(entry.key.resident) else {
            panic!("one resident generation retains at most one host attachment");
        };
        seat.insert(entry);
    }

    /// Reserve all required store capacity and bind one closed host before the
    /// process is published as PendingSpawn.
    pub(crate) fn prepare_pending(
        &mut self,
        host: Box<dyn DriveRustProcess>,
        directory: DirectoryGeneration,
        gate: ChildDriveGate,
    ) -> PreparedHostAttachment {
        let pid = host.pid().clone();
        let key = self
            .key_for(&pid, directory)
            .expect("a Rust host attachment belongs to this VM");
        assert!(
            !self.has_resident(key.resident),
            "one resident generation owns at most one Rust host attachment"
        );
        self.entries.reserve(1);
        PreparedHostAttachment {
            key,
            pid,
            host: Some(host),
            gate,
        }
    }

    /// Reserve the active drive-set seat before the resident becomes visible.
    ///
    /// The returned host remains privately owned by the token. A capacity
    /// failure drops it without adding an attachment, while a successful
    /// prepare leaves [`Self::install_prepared_active`] as an allocation-free
    /// consuming tail.
    pub(crate) fn prepare_active(
        &mut self,
        host: Box<dyn DriveRustProcess>,
        directory: DirectoryGeneration,
    ) -> Result<PreparedActiveHostAttachment, HostAttachmentCapacityError> {
        let pid = host.pid().clone();
        let key = self
            .key_for(&pid, directory)
            .expect("a Rust host attachment belongs to this VM");
        assert!(
            !self.has_resident(key.resident),
            "one resident generation owns at most one Rust host attachment"
        );
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_active_prepare) {
            return Err(HostAttachmentCapacityError);
        }
        self.entries
            .try_reserve(1)
            .map_err(|_| HostAttachmentCapacityError)?;
        Ok(PreparedActiveHostAttachment {
            key,
            pid,
            host: Some(host),
        })
    }

    #[cfg(test)]
    pub(crate) fn fail_next_active_prepare(&mut self) {
        self.fail_next_active_prepare = true;
    }

    /// Consume a prepared attachment before PendingSpawn publication.
    ///
    /// `prepare_pending` reserved capacity, so this private installation tail
    /// does not grow the store allocation. Its caller keeps the returned
    /// rollback guard armed until the exact resident and PID publish.
    pub(crate) fn install_pending(&mut self, mut prepared: PreparedHostAttachment) {
        assert!(
            !self.has_resident(prepared.key.resident),
            "a prepared Rust host cannot replace a live attachment"
        );
        self.install_entry(HostAttachmentEntry {
            pending_request: None,
            #[cfg(feature = "beam")]
            native_apply_generation: 0,
            key: prepared.key,
            pid: prepared.pid.clone(),
            phase: HostAttachmentPhase::Pending {
                host: prepared
                    .host
                    .take()
                    .expect("one prepared pending host owns its payload"),
                gate: prepared.gate.clone(),
            },

            pending_receive_trace: None,

            pending_exit: false,
        });
    }

    /// Consume one capacity-complete host immediately after resident
    /// publication and before any optional name registration or caller regains
    /// control.
    pub(crate) fn install_prepared_active(
        &mut self,
        mut prepared: PreparedActiveHostAttachment,
    ) -> HostAttachmentKey {
        assert!(
            !self.has_resident(prepared.key.resident),
            "a prepared Rust host cannot replace a live attachment"
        );
        self.install_entry(HostAttachmentEntry {
            pending_request: None,
            #[cfg(feature = "beam")]
            native_apply_generation: 0,
            key: prepared.key,
            pid: prepared.pid.clone(),
            phase: HostAttachmentPhase::Active(
                prepared
                    .host
                    .take()
                    .expect("a prepared active host retains its payload"),
            ),

            pending_receive_trace: None,

            pending_exit: false,
        });
        prepared.key
    }

    /// Install one pending host behind an armed private rollback guard.
    pub(crate) fn install_private_pending(
        &mut self,
        prepared: PreparedHostAttachment,
    ) -> CommittedPendingHostAttachment<'_> {
        let key = prepared.key;
        let pid = prepared.pid.clone();
        self.install_pending(prepared);
        CommittedPendingHostAttachment {
            store: Some(self),
            key,
            pid,
        }
    }

    /// Install one active host behind an armed private rollback guard.
    pub(crate) fn install_private_active(
        &mut self,
        prepared: PreparedActiveHostAttachment,
    ) -> CommittedActiveHostAttachment<'_> {
        let key = prepared.key;
        let pid = prepared.pid.clone();
        let _ = self.install_prepared_active(prepared);
        CommittedActiveHostAttachment {
            store: Some(self),
            key,
            pid,
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn begin_process_apply(&mut self, pid: &Pid, generation: u64) -> bool {
        let Some(entry) = self
            .entry_for_pid_mut(pid)
            .filter(|entry| matches!(entry.phase, HostAttachmentPhase::Active(_)))
        else {
            return false;
        };
        if generation <= entry.native_apply_generation {
            return false;
        }
        entry.native_apply_generation = generation;
        true
    }

    #[cfg(feature = "beam")]
    pub(crate) fn matches_process_apply(&self, pid: &Pid, generation: u64) -> bool {
        self.entry_for_pid(pid)
            .is_some_and(|entry| entry.native_apply_generation == generation)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn park_for_apply(
        &mut self,
        pid: &Pid,
        key: HostAttachmentKey,
    ) -> Option<ParkedRustHome> {
        let index = self
            .entries
            .get_index_of(&key.resident)
            .filter(|index| Self::entry_matches(&self.entries[*index], pid, key))?;
        let entry = &self.entries[index];
        if !matches!(entry.phase, HostAttachmentPhase::Active(_))
            || entry.pending_receive_trace.is_some()
            || entry.pending_exit
            || self
                .ordered_operation
                .as_ref()
                .is_some_and(|head| head.key == entry.key)
            || entry
                .phase
                .host()
                .is_some_and(|host| host.has_pending_selected_message())
        {
            return None;
        }
        Some(ParkedRustHome {
            entry: Some(
                self.entries
                    .swap_remove_index(index)
                    .expect("the exact apply seat remains installed")
                    .1,
            ),
        })
    }

    #[cfg(feature = "beam")]
    pub(crate) fn reserve_apply_restore(&mut self) -> bool {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_apply_restore) {
            return false;
        }
        self.entries.try_reserve(1).is_ok()
    }

    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn reject_next_apply_restore_for_test(&mut self) {
        self.fail_next_apply_restore = true;
    }

    #[cfg(feature = "beam")]
    pub(crate) fn restore_after_apply(&mut self, mut home: ParkedRustHome) {
        let entry = home
            .entry
            .take()
            .expect("one native parent retains one original host");
        assert!(!self.has_resident(entry.key.resident));
        assert!(self.entries.len() < self.entries.capacity());
        self.install_entry(entry);
    }

    pub(crate) fn contains(&self, pid: &Pid) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let Some(resident) = ResidentKey::from_pid(&self.identity_domain, pid) else {
            return false;
        };
        self.entries.get(&resident).is_some_and(|entry| {
            entry.key.resident == resident && entry.pid == *pid && entry.phase.host().is_some()
        })
    }

    /// Retain one exact active host entry for a purpose-specific root scope.
    pub(crate) fn exact_active_root_authority(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
    ) -> Option<RustHostAttachmentRootAuthority<'_>> {
        let key = self.key_for(pid, directory)?;
        let entry = self
            .entries
            .get(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))?;
        if !matches!(entry.phase, HostAttachmentPhase::Active(_)) {
            return None;
        }
        Some(RustHostAttachmentRootAuthority {
            entry,
            purpose: RustHostEffectPurpose::Live,
            retained_send: false,
            owner_exit_prefix: false,
        })
    }

    /// Retain startup ownership for one already withdrawn exact send source.
    #[cfg(feature = "beam")]
    pub(crate) fn exact_retained_send_root_authority(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
    ) -> Option<RustHostAttachmentRootAuthority<'_>> {
        if self.key_for(pid, directory) != Some(key) {
            return None;
        }
        let entry = self
            .entries
            .get(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))?;
        if !matches!(
            entry.phase,
            HostAttachmentPhase::Pending { .. }
                | HostAttachmentPhase::ActiveGated { .. }
                | HostAttachmentPhase::Active(_)
        ) {
            return None;
        }
        Some(RustHostAttachmentRootAuthority {
            entry,
            purpose: RustHostEffectPurpose::Live,
            retained_send: true,
            owner_exit_prefix: false,
        })
    }

    /// Retain the exact terminal host or tombstone for a close-qualified scope.
    #[cfg(feature = "beam")]
    pub(crate) fn exact_callback_root_authority(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
    ) -> Option<RustHostAttachmentRootAuthority<'_>> {
        let key = self.key_for(pid, directory)?;
        let entry = self
            .entries
            .get(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))?;
        if !matches!(
            entry.phase,
            HostAttachmentPhase::TerminalPending { .. } | HostAttachmentPhase::Closing { .. }
        ) {
            return None;
        }
        Some(RustHostAttachmentRootAuthority {
            entry,
            purpose: RustHostEffectPurpose::TerminalCallback,
            retained_send: false,
            owner_exit_prefix: false,
        })
    }

    #[cfg(feature = "beam")]
    pub(crate) fn owner_exit_identity(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
    ) -> Option<HostAttachmentKey> {
        let key = self.key_for(pid, directory)?;
        self.exact_owner_exit_root_authority(pid, directory, key)
            .map(|authority| authority.key())
    }

    /// Retain an exact live or activation-gated host only for closing its inbox prefix.
    #[cfg(feature = "beam")]
    pub(crate) fn exact_owner_exit_root_authority(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
    ) -> Option<RustHostAttachmentRootAuthority<'_>> {
        if self.key_for(pid, directory) != Some(key) {
            return None;
        }
        let entry = self
            .entries
            .get(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))?;
        if !matches!(
            entry.phase,
            HostAttachmentPhase::Active(_) | HostAttachmentPhase::ActiveGated { .. }
        ) {
            return None;
        }
        Some(RustHostAttachmentRootAuthority {
            entry,
            purpose: RustHostEffectPurpose::Live,
            retained_send: false,
            owner_exit_prefix: true,
        })
    }

    pub(crate) fn pids(&self) -> impl Iterator<Item = &Pid> {
        self.entries
            .values()
            .filter(|entry| entry.phase.host().is_some())
            .map(|entry| &entry.pid)
    }

    pub(crate) fn pending_matches(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
        gate: &ChildDriveGate,
    ) -> bool {
        if self.key_for(pid, directory) != Some(key) {
            return false;
        }
        self.entries.get(&key.resident).is_some_and(|entry| {
            Self::entry_matches(entry, pid, key)
                && match &entry.phase {
                    HostAttachmentPhase::Pending {
                        gate: installed, ..
                    }
                    | HostAttachmentPhase::ActiveGated {
                        gate: installed, ..
                    } => installed.same_gate(gate),
                    HostAttachmentPhase::Active(_)
                    | HostAttachmentPhase::TerminalPending { .. }
                    | HostAttachmentPhase::Closing { .. } => false,
                }
        })
    }

    /// Publish the attachment's execution phase after process activation.
    ///
    /// The caller prevalidates the exact key and publishes the resident
    /// activation first. This consuming phase change is then infallible.
    pub(crate) fn mark_active_gated(
        &mut self,
        pid: &Pid,
        key: HostAttachmentKey,
        gate: &ChildDriveGate,
    ) {
        let entry = self
            .entries
            .get_mut(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))
            .expect("validated pending Rust host remains installed");
        let phase = std::mem::replace(
            &mut entry.phase,
            HostAttachmentPhase::Closing {
                reason: None,
                drop_panic: None,
            },
        );
        entry.phase = match phase {
            HostAttachmentPhase::Pending {
                host,
                gate: installed,
            } if installed.same_gate(gate) => HostAttachmentPhase::ActiveGated {
                host,
                gate: installed,
            },
            other => {
                entry.phase = other;
                panic!("validated Rust host activation retains its exact closed gate")
            }
        };
    }

    /// Borrow only an exact activated attachment whose installed runtime released its gate.
    pub(crate) fn released_gated_identity(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
    ) -> Option<(HostAttachmentKey, ChildDriveGate)> {
        let key = self.key_for(pid, directory)?;
        let entry = self
            .entries
            .get(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))?;
        let HostAttachmentPhase::ActiveGated { gate, .. } = &entry.phase else {
            return None;
        };
        gate.is_released().then(|| (key, gate.clone()))
    }

    pub(crate) fn release(
        &mut self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
        gate: &ChildDriveGate,
    ) -> bool {
        if !gate.is_released() || self.key_for(pid, directory) != Some(key) {
            return false;
        }
        let Some(entry) = self
            .entries
            .get_mut(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))
        else {
            return false;
        };
        let phase = std::mem::replace(
            &mut entry.phase,
            HostAttachmentPhase::Closing {
                reason: None,
                drop_panic: None,
            },
        );
        match phase {
            HostAttachmentPhase::ActiveGated {
                host,
                gate: installed,
            } if installed.same_gate(gate) => {
                entry.phase = HostAttachmentPhase::Active(host);
                true
            }
            other => {
                entry.phase = other;
                false
            }
        }
    }

    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn exact_key_matches(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
    ) -> bool {
        self.key_for(pid, directory) == Some(key)
            && self
                .entries
                .get(&key.resident)
                .is_some_and(|entry| Self::entry_matches(entry, pid, key))
    }

    /// Validate the exact payload or deferred tombstone named by a resident.
    #[cfg(test)]
    pub(crate) fn exact_terminal_matches(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
    ) -> bool {
        key.matches(&self.identity_domain, pid, directory)
            && self
                .entries
                .get(&key.resident)
                .is_some_and(|entry| Self::entry_matches(entry, pid, key))
    }

    /// Whether any phase remains installed for this exact full PID.
    ///
    /// Composite resident preflight uses this to reject an opposite-kind or
    /// attachment-free resident before lifecycle authority is claimed. Unlike
    /// [`Self::contains`], terminal tombstones deliberately count here.
    pub(crate) fn has_terminal_entry(&self, pid: &Pid) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let Some(resident) = ResidentKey::from_pid(&self.identity_domain, pid) else {
            return false;
        };
        self.entries
            .get(&resident)
            .is_some_and(|entry| entry.key.resident == resident && entry.pid == *pid)
    }

    /// Prevalidate one exact payload or tombstone without moving it.
    pub(crate) fn prepare_terminal_attachment(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
    ) -> Option<PreparedHostTerminalAttachment> {
        if !key.matches(&self.identity_domain, pid, directory) {
            return None;
        }
        let entry = self
            .entries
            .get(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))?;
        let phase = entry.phase.prepared_terminal_phase()?;
        Some(PreparedHostTerminalAttachment {
            pid: pid.clone(),
            directory,
            key,
            phase,
        })
    }

    /// Whether one exact host still owes its pre-callback receive event.
    pub(crate) fn receive_trace_pending(&self, pid: &Pid) -> bool {
        self.entry_for_pid(pid).is_some_and(|entry| {
            matches!(entry.phase, HostAttachmentPhase::Active(_))
                && entry.pending_receive_trace.is_some()
        })
    }

    /// Whether the ordered HostOp lane is blocked by one Rust-host send.
    #[cfg(feature = "beam")]
    pub(crate) fn selected_send_pending(&self) -> bool {
        self.selected_send_key().is_some()
    }

    /// Whether one move-only Rust-host operation blocks the ordered HostOp
    /// lane.
    pub(crate) fn selected_operation_pending(&self) -> bool {
        self.ordered_operation.is_some()
    }

    /// Install a fully admitted request in its existing native execution home.
    pub(crate) fn install_request(
        &mut self,
        pid: &Pid,
        directory: DirectoryGeneration,
        request: crate::process_kernel::ResidentRequestBox,
    ) -> Result<(), crate::process_kernel::ResidentRequestBox> {
        let Some(entry) = self.entry_for_pid_mut(pid).filter(|entry| {
            entry.key.directory_generation() == directory
                && matches!(entry.phase, HostAttachmentPhase::Active(_))
                && entry.pending_request.is_none()
        }) else {
            return Err(request);
        };
        entry.pending_request = Some(request);
        Ok(())
    }

    pub(crate) fn take_request(
        &mut self,
        pid: &Pid,
    ) -> Option<crate::process_kernel::ResidentRequestBox> {
        self.entry_for_pid_mut(pid)?.pending_request.take()
    }

    pub(crate) fn restore_request(
        &mut self,
        pid: &Pid,
        request: crate::process_kernel::ResidentRequestBox,
    ) -> Result<(), crate::process_kernel::ResidentRequestBox> {
        let Some(entry) = self.entry_for_pid_mut(pid) else {
            return Err(request);
        };
        assert!(
            entry.pending_request.is_none(),
            "one native home owns one request transaction"
        );
        entry.pending_request = Some(request);
        Ok(())
    }

    pub(crate) fn request_slot_available(&self, pid: &Pid, directory: DirectoryGeneration) -> bool {
        self.entry_for_pid(pid).is_some_and(|entry| {
            entry.key.directory_generation() == directory
                && matches!(entry.phase, HostAttachmentPhase::Active(_))
                && entry.pending_request.is_none()
        })
    }

    pub(crate) fn request_pending(&self, pid: &Pid) -> bool {
        self.entry_for_pid(pid)
            .is_some_and(|entry| entry.pending_request.is_some())
    }

    pub(crate) fn request_blocks_effect(&self, pid: &Pid) -> bool {
        self.entry_for_pid(pid)
            .and_then(|entry| entry.pending_request.as_ref())
            .is_some_and(|request| request[0].blocks_later_effect())
    }

    pub(crate) fn request_needs_service(&self, pid: &Pid) -> bool {
        self.entry_for_pid(pid)
            .and_then(|entry| entry.pending_request.as_ref())
            .is_some_and(|request| request[0].needs_service())
    }

    /// Identify the selected hosted exit currently blocking later HostOps.
    pub(crate) fn selected_hosted_exit_identity(
        &self,
    ) -> Option<(Pid, DirectoryGeneration, HostAttachmentKey)> {
        let head = self.ordered_operation.as_ref()?;
        self.hosted_exit_for(head.key)?;
        let entry = self
            .entries
            .get(&head.key.resident)
            .filter(|entry| entry.key == head.key)?;
        Some((entry.pid.clone(), head.key.directory_generation(), head.key))
    }

    /// Identify the sole Rust-host send blocking the ordered HostOp lane.
    #[cfg(feature = "beam")]
    pub(crate) fn selected_send_identity(
        &self,
    ) -> Option<(Pid, DirectoryGeneration, HostAttachmentKey)> {
        let key = self.selected_send_key()?;
        let entry = self
            .entries
            .get(&key.resident)
            .filter(|entry| entry.key == key)?;
        Some((entry.pid.clone(), key.directory_generation(), key))
    }

    /// Return one active host's exact root-scope identity without exposing its
    /// attachment payload.
    pub(crate) fn active_identity(
        &self,
        pid: &Pid,
    ) -> Option<(DirectoryGeneration, HostAttachmentKey)> {
        let entry = self
            .entry_for_pid(pid)
            .filter(|entry| matches!(entry.phase, HostAttachmentPhase::Active(_)))?;
        Some((entry.key.directory_generation(), entry.key))
    }

    /// A native callback may publish effects after selecting its own exit.
    /// The terminal-pending phase still owns that callback and its exact
    /// generation until the ordered completion fence closes it.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn selected_native_effect_identity(
        &self,
        pid: &Pid,
    ) -> Option<(DirectoryGeneration, HostAttachmentKey)> {
        let entry = self.entry_for_pid(pid).filter(|entry| {
            matches!(
                entry.phase,
                HostAttachmentPhase::Active(_) | HostAttachmentPhase::TerminalPending { .. }
            )
        })?;
        Some((entry.key.directory_generation(), entry.key))
    }

    /// Install one exact-generation reply before later HostOps may advance.
    #[cfg(feature = "beam")]
    // Refusal returns the original move-only operation without allocating.
    #[allow(clippy::result_large_err)]
    pub(crate) fn install_selected_send(
        &mut self,
        pid: &Pid,
        directory: DirectoryGeneration,
        pending: PendingSelectedRustHostSend,
    ) -> Result<(), PendingSelectedRustHostSend> {
        if self.selected_operation_pending() {
            return Err(pending);
        }
        let Some(key) = self.key_for(pid, directory) else {
            return Err(pending);
        };
        let Some(entry) = self
            .entries
            .get(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))
        else {
            return Err(pending);
        };
        let phase_matches = match pending.purpose() {
            RustHostEffectPurpose::Live => matches!(
                entry.phase,
                HostAttachmentPhase::Pending { .. }
                    | HostAttachmentPhase::ActiveGated { .. }
                    | HostAttachmentPhase::Active(_)
            ),
            RustHostEffectPurpose::TerminalCallback => matches!(
                entry.phase,
                HostAttachmentPhase::TerminalPending { .. } | HostAttachmentPhase::Closing { .. }
            ),
        };
        if !phase_matches {
            return Err(pending);
        }
        self.ordered_operation = Some(PendingSelectedHostOperation {
            key,
            state: PendingSelectedHostOperationState::Send(pending),
        });
        Ok(())
    }

    /// Install one callback-requested hosted exit before later HostOps may
    /// advance.
    // Refusal returns the original move-only operation without allocating.
    #[allow(clippy::result_large_err)]
    pub(crate) fn install_selected_hosted_exit(
        &mut self,
        pid: &Pid,
        directory: DirectoryGeneration,
        pending: PendingSelectedHostedExit,
    ) -> Result<(), PendingSelectedHostedExit> {
        if self.selected_operation_pending() {
            return Err(pending);
        }
        let Some(key) = self.key_for(pid, directory) else {
            return Err(pending);
        };
        let Some(entry) = self
            .entries
            .get(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))
        else {
            return Err(pending);
        };
        if !matches!(entry.phase, HostAttachmentPhase::Active(_)) {
            return Err(pending);
        }
        self.ordered_operation = Some(PendingSelectedHostOperation {
            key,
            state: PendingSelectedHostOperationState::HostedExit(pending),
        });
        Ok(())
    }

    /// Withdraw the selected hosted-exit head for one bounded preparation
    /// pass.
    pub(crate) fn take_selected_hosted_exit(
        &mut self,
    ) -> Option<(
        Pid,
        DirectoryGeneration,
        HostAttachmentKey,
        PendingSelectedHostedExit,
    )> {
        let (pid, directory, key) = self.selected_hosted_exit_identity()?;
        let head = self
            .ordered_operation
            .take()
            .expect("the selected operation remains owned");
        #[cfg(feature = "beam")]
        let pending = match head.state {
            PendingSelectedHostOperationState::HostedExit(pending) => pending,
            PendingSelectedHostOperationState::Send(_) => {
                unreachable!("the selected head is a hosted exit")
            }
        };
        #[cfg(not(feature = "beam"))]
        let PendingSelectedHostOperationState::HostedExit(pending) = head.state;
        Some((pid, directory, key, pending))
    }

    /// Restore one exact hosted-exit pass without accepting a later HostOp.
    // Refusal returns the original move-only operation without allocating.
    #[allow(clippy::result_large_err)]
    pub(crate) fn restore_selected_hosted_exit(
        &mut self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
        pending: PendingSelectedHostedExit,
    ) -> Result<(), PendingSelectedHostedExit> {
        if self.selected_operation_pending() || !key.matches(&self.identity_domain, pid, directory)
        {
            return Err(pending);
        }
        let Some(entry) = self
            .entries
            .get(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))
        else {
            return Err(pending);
        };
        if matches!(entry.phase, HostAttachmentPhase::Closing { .. }) {
            return Err(pending);
        }
        self.ordered_operation = Some(PendingSelectedHostOperation {
            key,
            state: PendingSelectedHostOperationState::HostedExit(pending),
        });
        Ok(())
    }

    /// Validate a callback effect against the exact parked host close.
    pub(crate) fn terminal_callback_matches(
        &self,
        prepared: &PreparedHostTerminalAttachment,
        pid: &Pid,
        directory: DirectoryGeneration,
    ) -> bool {
        prepared.pid == *pid
            && prepared.directory == directory
            && self
                .entries
                .get(&prepared.key.resident)
                .is_some_and(|entry| {
                    Self::entry_matches(entry, pid, prepared.key)
                        && matches!(
                            entry.phase,
                            HostAttachmentPhase::TerminalPending { .. }
                                | HostAttachmentPhase::Closing { .. }
                        )
                })
    }

    /// Whether one prepared live host is owned by its callback-requested exit
    /// producer rather than by a scheduler callback.
    pub(crate) fn callback_exit_waiting(&self, prepared: &PreparedHostTerminalAttachment) -> bool {
        self.entries
            .get(&prepared.key.resident)
            .is_some_and(|entry| {
                Self::entry_matches(entry, &prepared.pid, prepared.key)
                    && matches!(
                        self.hosted_exit_for(prepared.key)
                            .and_then(|pending| pending.state.as_ref()),
                        Some(PendingSelectedHostedExitState::Waiting { .. })
                    )
            })
    }

    /// Whether the callback abandoned its build result after owner-exit
    /// selection began.
    #[cfg(feature = "beam")]
    pub(crate) fn selected_hosted_exit_callback_abandoned(&self, pid: &Pid) -> bool {
        self.entry_for_pid(pid)
            .and_then(|entry| self.hosted_exit_for(entry.key))
            .and_then(|pending| pending.ack.as_ref())
            .is_some_and(dreamvm_node_substrate::SelectedHostedExitAck::is_closed)
    }

    /// Release the rootless FIFO cutoff after the complete owner-exit
    /// transaction is parked for the callback's later completion fence.
    pub(crate) fn complete_selected_hosted_exit_preparation(&mut self, pid: &Pid) -> bool {
        let Some(entry) = self.entry_for_pid(pid) else {
            return false;
        };
        if self.hosted_exit_for(entry.key).is_none() {
            return false;
        }
        let key = entry.key;
        let head = self
            .take_operation_for(key)
            .expect("the exact hosted exit remains selected");
        #[cfg(feature = "beam")]
        let pending = match head.state {
            PendingSelectedHostOperationState::HostedExit(pending) => pending,
            PendingSelectedHostOperationState::Send(_) => {
                unreachable!("the exact head is a hosted exit")
            }
        };
        #[cfg(not(feature = "beam"))]
        let PendingSelectedHostOperationState::HostedExit(pending) = head.state;
        let (state, ack) = pending.into_parts();
        let PendingSelectedHostedExitState::Waiting { callback_reason } = state else {
            panic!("only a prepared hosted exit releases its HostOp cutoff");
        };
        if let (Some(ack), Some(reason)) = (ack, callback_reason) {
            let _ =
                ack.complete(dreamvm_node_substrate::SelectedHostedExitBuildOutcome::Ready(reason));
        }
        true
    }

    /// Withdraw the sole ordered Rust-host send for one settlement attempt.
    #[cfg(feature = "beam")]
    pub(crate) fn take_selected_send(
        &mut self,
    ) -> Option<(
        Pid,
        DirectoryGeneration,
        HostAttachmentKey,
        PendingSelectedRustHostSend,
    )> {
        let (pid, directory, key) = self.selected_send_identity()?;
        let head = self
            .ordered_operation
            .take()
            .expect("the selected operation remains owned");
        let pending = match head.state {
            PendingSelectedHostOperationState::Send(pending) => pending,
            PendingSelectedHostOperationState::HostedExit(_) => {
                unreachable!("the selected head is a send")
            }
        };
        Some((pid, directory, key, pending))
    }

    /// Restore one exact retry without accepting a later HostOp.
    #[cfg(feature = "beam")]
    // Refusal returns the original move-only operation without allocating.
    #[allow(clippy::result_large_err)]
    pub(crate) fn restore_selected_send(
        &mut self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
        pending: PendingSelectedRustHostSend,
    ) -> Result<(), PendingSelectedRustHostSend> {
        if self.selected_operation_pending() || !key.matches(&self.identity_domain, pid, directory)
        {
            return Err(pending);
        }
        let Some(entry) = self
            .entries
            .get(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))
        else {
            return Err(pending);
        };
        let phase_matches = match pending.purpose() {
            RustHostEffectPurpose::Live => matches!(
                entry.phase,
                HostAttachmentPhase::Pending { .. }
                    | HostAttachmentPhase::ActiveGated { .. }
                    | HostAttachmentPhase::Active(_)
            ),
            RustHostEffectPurpose::TerminalCallback => matches!(
                entry.phase,
                HostAttachmentPhase::TerminalPending { .. } | HostAttachmentPhase::Closing { .. }
            ),
        };
        if !phase_matches {
            return Err(pending);
        }
        self.ordered_operation = Some(PendingSelectedHostOperation {
            key,
            state: PendingSelectedHostOperationState::Send(pending),
        });
        Ok(())
    }

    /// Arm one rootless terminal marker behind an unpublished receive event.
    ///
    /// The corresponding reason remains in the resident's inventoried
    /// pending-owner-exit holder. This store retains no term or root authority.
    pub(crate) fn arm_exit_behind_receive_trace(
        &mut self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
    ) -> bool {
        if !key.matches(&self.identity_domain, pid, directory) {
            return false;
        }
        let Some(entry) = self
            .entries
            .get_mut(&key.resident)
            .filter(|entry| Self::entry_matches(entry, pid, key))
        else {
            return false;
        };
        if entry.pending_receive_trace.is_none() || entry.pending_exit {
            return false;
        }
        entry.pending_exit = true;
        true
    }

    /// Refresh a pre-callback proof to the exact terminal phase retained by
    /// the same key after an immediate or deferred callback.
    pub(crate) fn refresh_prepared_terminal_attachment(
        &self,
        prepared: &PreparedHostTerminalAttachment,
    ) -> Option<PreparedHostTerminalAttachment> {
        self.prepare_terminal_attachment(&prepared.pid, prepared.directory, prepared.key)
    }

    /// Select one live host callback with two distinct move-only reason roles.
    ///
    /// The callback role crosses into the implementation. The attachment role
    /// stays with the keyed terminal phase until physical resident close, so a
    /// deferred callback cannot recreate or view the process-owned graph.
    pub(crate) fn select_terminal_exit_owned(
        &mut self,
        prepared: &PreparedHostTerminalAttachment,
        callback_reason: dreamvm_process::SelectedRustHostCallbackReason,
        attachment_reason: dreamvm_process::SelectedRustHostAttachmentReason,
        force_immediate: bool,
        policy: HostTerminalExitPolicy,
        mark_exiting: impl FnOnce(),
    ) -> Result<HostTerminalSelection, ()> {
        if prepared.phase != PreparedHostTerminalPhase::Live
            || !prepared
                .key
                .matches(&self.identity_domain, &prepared.pid, prepared.directory)
        {
            return Err(());
        }
        let Some(index) = self
            .entries
            .get_index_of(&prepared.key.resident)
            .filter(|index| {
                let entry = &self.entries[*index];
                Self::entry_matches(entry, &prepared.pid, prepared.key)
                    && matches!(
                        entry.phase.prepared_terminal_phase(),
                        Some(PreparedHostTerminalPhase::Live)
                    )
            })
        else {
            return Err(());
        };

        mark_exiting();
        let phase = std::mem::replace(
            &mut self.entries[index].phase,
            HostAttachmentPhase::Closing {
                reason: None,
                drop_panic: None,
            },
        );
        let mut host = match phase {
            HostAttachmentPhase::Pending { host, .. }
            | HostAttachmentPhase::ActiveGated { host, .. }
            | HostAttachmentPhase::Active(host) => host,
            HostAttachmentPhase::TerminalPending { .. } | HostAttachmentPhase::Closing { .. } => {
                unreachable!("the exact live host phase was revalidated")
            }
        };
        let callback = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if policy == HostTerminalExitPolicy::UntrappableKill {
                drop(callback_reason);
                host.kill();
                ExitDisposition::Immediate
            } else if policy == HostTerminalExitPolicy::ShutdownCancellation {
                drop(callback_reason);
                host.shutdown()
            } else {
                host.exit_owned(callback_reason.into_owned())
            }
        }));
        let attachment_reason = attachment_reason.into_owned();
        match callback {
            Ok(ExitDisposition::Deferred) if !force_immediate => {
                let drop_panic =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(host))).err();
                self.entries[index].phase = HostAttachmentPhase::Closing {
                    reason: Some(attachment_reason),
                    drop_panic,
                };
                Ok(HostTerminalSelection::Deferred)
            }
            Ok(ExitDisposition::Immediate | ExitDisposition::Deferred) => {
                self.entries[index].phase = HostAttachmentPhase::TerminalPending {
                    host,
                    reason: attachment_reason,
                    callback_panic: None,
                };
                Ok(HostTerminalSelection::Immediate)
            }
            Err(callback_panic) => {
                self.entries[index].phase = HostAttachmentPhase::TerminalPending {
                    host,
                    reason: attachment_reason,
                    callback_panic: Some(callback_panic),
                };
                Ok(HostTerminalSelection::Immediate)
            }
        }
    }

    /// Retain a callback-requested selected terminal without invoking the
    /// host's exit callback a second time.
    pub(crate) fn mark_terminal_pending_owned(
        &mut self,
        prepared: &PreparedHostTerminalAttachment,
        reason: dreamvm_process::SelectedRustHostAttachmentReason,
        mark_exiting: impl FnOnce(),
    ) -> Result<(), ()> {
        if prepared.phase != PreparedHostTerminalPhase::Live
            || !prepared
                .key
                .matches(&self.identity_domain, &prepared.pid, prepared.directory)
        {
            return Err(());
        }
        let Some(index) = self
            .entries
            .get_index_of(&prepared.key.resident)
            .filter(|index| {
                let entry = &self.entries[*index];
                Self::entry_matches(entry, &prepared.pid, prepared.key)
                    && matches!(
                        entry.phase.prepared_terminal_phase(),
                        Some(PreparedHostTerminalPhase::Live)
                    )
                    && self.hosted_exit_for(entry.key).is_some()
            })
        else {
            return Err(());
        };
        mark_exiting();
        let phase = std::mem::replace(
            &mut self.entries[index].phase,
            HostAttachmentPhase::Closing {
                reason: None,
                drop_panic: None,
            },
        );
        let host = match phase {
            HostAttachmentPhase::Pending { host, .. }
            | HostAttachmentPhase::ActiveGated { host, .. }
            | HostAttachmentPhase::Active(host) => host,
            HostAttachmentPhase::TerminalPending { .. } | HostAttachmentPhase::Closing { .. } => {
                unreachable!("the callback-owned host phase was revalidated")
            }
        };
        self.entries[index].phase = HostAttachmentPhase::TerminalPending {
            host,
            reason: reason.into_owned(),
            callback_panic: None,
        };
        Ok(())
    }

    /// Detach one exact host payload or deferred tombstone.
    ///
    /// The kernel calls this only after validating the exact terminal key and
    /// after its directory close claim. Exclusive scheduler ownership makes this an
    /// infallible consuming tail.
    fn take_exact_terminal(
        &mut self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
    ) -> Option<DetachedHostAttachment> {
        if !key.matches(&self.identity_domain, pid, directory) {
            return None;
        }
        let index = self
            .entries
            .get_index_of(&key.resident)
            .filter(|index| Self::entry_matches(&self.entries[*index], pid, key))?;
        let _operation = self.take_operation_for(key);
        let entry = self
            .entries
            .shift_remove_index(index)
            .expect("the exact terminal seat remains installed")
            .1;
        Some(match entry.phase {
            HostAttachmentPhase::Pending { host, .. }
            | HostAttachmentPhase::ActiveGated { host, .. }
            | HostAttachmentPhase::Active(host) => DetachedHostAttachment::Live(host),
            HostAttachmentPhase::TerminalPending {
                host,
                reason,
                callback_panic,
            } => DetachedHostAttachment::TerminalPending {
                host,
                _reason: reason,
                callback_panic,
            },
            HostAttachmentPhase::Closing {
                reason: Some(reason),
                drop_panic,
            } => DetachedHostAttachment::DeferredTombstone {
                _reason: reason,
                drop_panic,
            },
            HostAttachmentPhase::Closing { reason: None, .. } => {
                unreachable!("an exact terminal take cannot observe an in-flight phase move")
            }
        })
    }

    /// Consume the exact payload or tombstone proven by terminal preflight.
    ///
    /// The scheduler owns the store exclusively between preparation and this
    /// tail. A missing or replaced phase is therefore an invariant violation,
    /// never a silent detach miss.
    pub(crate) fn take_prepared_terminal(
        &mut self,
        prepared: PreparedHostTerminalAttachment,
    ) -> DetachedHostAttachment {
        self.take_exact_terminal(&prepared.pid, prepared.directory, prepared.key)
            .expect("a prepared host terminal remains exact until detach")
    }

    /// The caller supplies a cancellation-only Drive service when permitting
    /// this exact send-head owner through. Ordinary callbacks remain gated.
    pub(crate) fn drive_selected_pid_with_mode(
        &mut self,
        pid: &Pid,
        cancellation_only: bool,
        service: impl for<'host> FnMut(
            &Pid,
            SelectedHostServiceWork<'host>,
        ) -> SelectedHostServiceOutcome,
        observe: impl FnMut(&'static str, u32, Duration),
    ) -> (bool, Vec<(Pid, SelectedHostDriveExit)>, bool) {
        let send_head = if cancellation_only {
            None
        } else {
            self.selected_send_key()
        };
        Self::drive_selected_entries_with(
            self.entry_for_pid_mut(pid)
                .into_iter()
                .filter(|entry| cancellation_only || entry.pending_request.is_none()),
            send_head,
            service,
            observe,
        )
    }

    #[cfg(test)]
    pub(crate) fn drive_selected_with(
        &mut self,
        service: impl for<'host> FnMut(
            &Pid,
            SelectedHostServiceWork<'host>,
        ) -> SelectedHostServiceOutcome,
        observe: impl FnMut(&'static str, u32, Duration),
    ) -> (bool, Vec<(Pid, SelectedHostDriveExit)>) {
        let send_head = self.selected_send_key();
        let (progressed, exits, _) = Self::drive_selected_entries_with(
            self.entries.values_mut(),
            send_head,
            service,
            observe,
        );
        (progressed, exits)
    }

    fn drive_selected_entries_with<'entry>(
        entries: impl Iterator<Item = &'entry mut HostAttachmentEntry>,
        send_head: Option<HostAttachmentKey>,
        mut service: impl for<'host> FnMut(
            &Pid,
            SelectedHostServiceWork<'host>,
        ) -> SelectedHostServiceOutcome,
        mut observe: impl FnMut(&'static str, u32, Duration),
    ) -> (bool, Vec<(Pid, SelectedHostDriveExit)>, bool) {
        let mut progressed = false;
        let mut fatal_exits = Vec::new();
        let mut retry = false;
        for entry in entries {
            if matches!(entry.phase, HostAttachmentPhase::ActiveGated { .. }) {
                retry = true;
            }
            let HostAttachmentPhase::Active(host) = &mut entry.phase else {
                continue;
            };
            let host_pid = &entry.pid;
            if let Some(trace) = entry.pending_receive_trace.take() {
                let SelectedHostServiceOutcome::Settle(settled) =
                    service(host_pid, SelectedHostServiceWork::Settle(trace))
                else {
                    panic!("a selected settlement service returns a settlement outcome")
                };
                match settled {
                    Ok(()) => {
                        progressed = true;
                        if std::mem::take(&mut entry.pending_exit) {
                            fatal_exits
                                .push((host_pid.clone(), SelectedHostDriveExit::OwnerExitReady));
                        }
                    }
                    Err(trace) => {
                        entry.pending_receive_trace = Some(trace);
                        retry = true;
                    }
                }
                continue;
            }
            if send_head == Some(entry.key) {
                retry = true;
                continue;
            }
            dreamvm_resources::async_bif::set_current_pid(host_pid.clone());
            let started = Instant::now();
            let SelectedHostServiceOutcome::Drive(outcome) =
                service(host_pid, SelectedHostServiceWork::Drive(host.as_mut()))
            else {
                panic!("a selected host drive service returns a drive outcome")
            };
            dreamvm_resources::async_bif::clear_current_pid();
            let Some(outcome) = outcome else {
                retry = true;
                continue;
            };
            let DriveOutcome {
                messages,
                detach_work_performed,
                receive_trace,
                stop,
            } = outcome;
            observe(host.type_name(), messages, started.elapsed());
            progressed |= detach_work_performed != 0;
            match stop {
                SelectedRustProcessDriveStop::ReceiveTracePending => {
                    let trace = receive_trace
                        .expect("a selected trace boundary retains its exact event roots");
                    assert!(
                        host.has_pending_selected_message(),
                        "a trace boundary retains the callback message"
                    );
                    entry.pending_receive_trace =
                        Some(PendingSelectedNativeReceiveSettlement::Native(trace));
                    progressed = true;
                }
                SelectedRustProcessDriveStop::MessageDispatched => {
                    assert!(receive_trace.is_none());
                    progressed = true;
                }
                SelectedRustProcessDriveStop::MailboxEmpty => {
                    assert!(receive_trace.is_none());
                }
                SelectedRustProcessDriveStop::Retry(rejection) => {
                    assert!(receive_trace.is_none());
                    // A bounded detach frontier needs another owner turn,
                    // rather than the capacity-refusal backoff.
                    progressed |= matches!(
                        rejection,
                        dreamvm_process::ResidentNativeMailboxTakeFailure::Pending
                    );
                    retry = true;
                }
                SelectedRustProcessDriveStop::Fatal(reason) => {
                    assert!(receive_trace.is_none());
                    fatal_exits.push((host_pid.clone(), SelectedHostDriveExit::RustFatal(reason)));
                }
            }
        }
        (progressed, fatal_exits, retry)
    }

    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn install_pending_receive_recipe_for_test(
        &mut self,
        pid: &Pid,
        tracer: Pid,
        recipe: dreamvm_process::ResidentSeqTraceReceiveRecipe,
    ) {
        let entry = self
            .entry_for_pid_mut(pid)
            .expect("the fixture host is installed");
        assert!(matches!(entry.phase, HostAttachmentPhase::Active(_)));
        assert!(entry.pending_receive_trace.is_none());
        entry.pending_receive_trace =
            Some(PendingSelectedNativeReceiveSettlement::Recipe { tracer, recipe });
    }
}

#[cfg(all(test, feature = "beam"))]
mod selected_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use dreamvm_process::{ResidentSeqTraceReceiveRecipe, SpawnOpts};
    use dreamvm_rust_process::SelectedRustProcessDriveStop;
    use dreamvm_term::OwnedTerm;
    use dreamvm_trace::message::TraceTimestampSnapshot;

    use super::*;

    struct SelectedTestHost {
        pid: Pid,
        pending_message: Arc<AtomicBool>,
        exits: Arc<AtomicUsize>,
    }

    impl DriveRustProcess for SelectedTestHost {
        fn pid(&self) -> &Pid {
            &self.pid
        }

        fn type_name(&self) -> &'static str {
            "selected-test-host"
        }

        fn drive(&mut self, _residents: &mut dreamvm_process::ResidentOps<'_, '_>) -> DriveOutcome {
            panic!("the attachment test service owns selected host dispatch")
        }

        fn has_pending_selected_message(&self) -> bool {
            self.pending_message.load(Ordering::SeqCst)
        }

        fn exit_owned(&mut self, _reason: OwnedTerm) -> ExitDisposition {
            self.exits.fetch_add(1, Ordering::SeqCst);
            ExitDisposition::Immediate
        }

        fn is_closed(&self) -> bool {
            false
        }
    }

    struct Fixture {
        kernel: crate::ProcessKernel,
        store: HostAttachmentStore,
        pid: Pid,
        key: HostAttachmentKey,
        directory: DirectoryGeneration,
        tracer: Pid,
        recipe: ResidentSeqTraceReceiveRecipe,
        pending_message: Arc<AtomicBool>,
        callbacks: Arc<AtomicUsize>,
    }

    fn fixture() -> Fixture {
        let mut kernel = crate::ProcessKernel::new();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let tracer = kernel.spawn_resident(SpawnOpts::default());
        let directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("the resident has one directory generation");
        let pending_message = Arc::new(AtomicBool::new(true));
        let mut store = HostAttachmentStore::new(kernel.state().identity_domain().clone());
        let prepared = store
            .prepare_active(
                Box::new(SelectedTestHost {
                    pid: pid.clone(),
                    pending_message: Arc::clone(&pending_message),
                    exits: Arc::new(AtomicUsize::new(0)),
                }),
                directory,
            )
            .expect("the fixture attachment reserves");
        let key = store.install_prepared_active(prepared);
        let recipe = ResidentSeqTraceReceiveRecipe::new(
            OwnedTerm::portable_atom(erly_symbols::Atom::known("callback_message")),
            OwnedTerm::portable_atom(erly_symbols::Atom::known("receive_label")),
            3,
            4,
            None,
            pid.clone(),
            TraceTimestampSnapshot::None,
        );
        Fixture {
            kernel,
            store,
            pid,
            key,
            directory,
            tracer,
            recipe,
            pending_message,
            callbacks: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn drive_outcome() -> DriveOutcome {
        DriveOutcome {
            messages: 1,
            detach_work_performed: 0,
            receive_trace: None,
            stop: SelectedRustProcessDriveStop::MessageDispatched,
        }
    }

    #[test]
    fn one_ordered_operation_excludes_other_hosts_and_retires_with_its_owner() {
        struct Source {
            encodes: Arc<AtomicUsize>,
            drops: Arc<AtomicUsize>,
        }
        impl dreamvm_nif::Encode for Source {
            fn encode<'build>(
                &self,
                context: &mut dreamvm_nif::EncodeContext<'build, '_>,
            ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection>
            {
                self.encodes.fetch_add(1, Ordering::SeqCst);
                dreamvm_nif::Encode::encode(&17_u64, context)
            }
        }
        impl Drop for Source {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
            }
        }
        let Fixture {
            mut kernel,
            mut store,
            pid,
            key,
            directory,
            pending_message,
            ..
        } = fixture();
        pending_message.store(false, Ordering::SeqCst);
        let other = kernel.spawn_resident(SpawnOpts::default());
        let other_directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&other)
            .expect("the other resident has its exact directory generation");
        let prepared = store
            .prepare_active(
                Box::new(SelectedTestHost {
                    pid: other.clone(),
                    pending_message: Arc::new(AtomicBool::new(false)),
                    exits: Arc::new(AtomicUsize::new(0)),
                }),
                other_directory,
            )
            .unwrap();
        let other_key = store.install_prepared_active(prepared);
        let encodes = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let send = PendingSelectedRustHostSend::unprepared_host(
            crate::task::PendingResidentSendTarget::Pid(pid.clone()),
            dreamvm_node_substrate::SelectedHostSendSource::from_typed(Source {
                encodes: Arc::clone(&encodes),
                drops: Arc::clone(&drops),
            }),
        );
        let exit = || {
            PendingSelectedHostedExit::from_parts(
                PendingSelectedHostedExitState::Owned(OwnedTerm::portable_atom(
                    erly_symbols::Atom::known("normal"),
                )),
                None,
            )
        };
        store
            .install_selected_hosted_exit(&other, other_directory, exit())
            .unwrap_or_else(|_| panic!("one exact exit owns the FIFO head"));
        let send = store
            .install_selected_send(&pid, directory, send)
            .expect_err("another host's send cannot overtake an exit");
        assert!(store.selected_operation_pending());
        assert!(!store.selected_send_pending());
        assert_eq!(
            store.selected_hosted_exit_identity(),
            Some((other.clone(), other_directory, other_key))
        );
        let (_, _, _, pending_exit) = store.take_selected_hosted_exit().unwrap();
        store
            .restore_selected_hosted_exit(&other, other_directory, other_key, pending_exit)
            .unwrap_or_else(|_| panic!("the same exact exit restores its head"));
        drop(store.take_selected_hosted_exit().unwrap().3);

        store
            .install_selected_send(&pid, directory, send)
            .unwrap_or_else(|_| panic!("the refused send retains its original source"));
        assert!(
            store
                .install_selected_hosted_exit(&other, other_directory, exit())
                .is_err()
        );
        assert_eq!(encodes.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert!(store.park_for_apply(&pid, key).is_none());
        let parked = store
            .park_for_apply(&other, other_key)
            .expect("a different owner has no pending operation");
        store.restore_after_apply(parked);
        drop(
            store
                .take_exact_terminal(&other, other_directory, other_key)
                .unwrap(),
        );
        assert_eq!(
            store.selected_send_identity(),
            Some((pid.clone(), directory, key))
        );
        assert_eq!(drops.load(Ordering::SeqCst), 0);

        let (_, _, _, send) = store.take_selected_send().unwrap();
        let stale = HostAttachmentKey {
            attachment: HostAttachmentGeneration(2),
            ..key
        };
        let send = store
            .restore_selected_send(&pid, directory, stale, send)
            .expect_err("a stale attachment cannot own the returned source");
        assert!(!store.selected_operation_pending());
        store
            .restore_selected_send(&pid, directory, key, send)
            .unwrap_or_else(|_| panic!("the original exact owner retains its retry"));
        drop(store.take_exact_terminal(&pid, directory, key).unwrap());
        assert!(store.is_vacant());
        assert!(!store.selected_operation_pending());
        assert_eq!(encodes.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn empty_host_membership_skips_pid_projection_and_populated_checks_provenance() {
        use dreamvm_term::storage_access_observation::snapshot;

        let Fixture {
            kernel, store, pid, ..
        } = fixture();
        let empty = HostAttachmentStore::new(store.identity_domain.clone());
        let foreign = VmIdentityDomain::new()
            .mint_pid(pid.id(), pid.serial())
            .unwrap();
        let before = snapshot().pid_local_parts_calls;
        for query in [&pid, &foreign] {
            assert!(!empty.contains(query));
            assert!(!empty.has_terminal_entry(query));
        }
        assert_eq!(snapshot().pid_local_parts_calls, before);
        assert!(store.contains(&pid));
        assert!(store.has_terminal_entry(&pid));
        assert!(!store.contains(&foreign));
        assert!(!store.has_terminal_entry(&foreign));
        assert_eq!(snapshot().pid_local_parts_calls - before, 4);

        // A populated registry still qualifies the VM lifecycle. Keep the
        // fixture runtime alive above, then verify its terminal refusal.
        drop(kernel);
        assert!(!store.contains(&pid));
        assert!(!store.has_terminal_entry(&pid));
    }

    #[test]
    fn keyed_host_slots_preserve_sparse_identity_and_original_removal_order() {
        let Fixture {
            kernel: _kernel,
            mut store,
            pid,
            key,
            directory,
            pending_message,
            ..
        } = fixture();
        pending_message.store(false, Ordering::SeqCst);
        let additional = [(1 << 20, 3), (1 << 20, 4), (17, 9)]
            .map(|(id, serial)| store.identity_domain.mint_pid(id, serial).unwrap());
        let mut keys = Vec::new();
        for added in &additional {
            let prepared = store
                .prepare_active(
                    Box::new(SelectedTestHost {
                        pid: added.clone(),
                        pending_message: Arc::new(AtomicBool::new(false)),
                        exits: Arc::new(AtomicUsize::new(0)),
                    }),
                    directory,
                )
                .unwrap();
            let capacity = store.entries.capacity();
            keys.push(store.install_prepared_active(prepared));
            assert_eq!(store.entries.capacity(), capacity);
        }
        assert_ne!(keys[0].resident, keys[1].resident);
        assert_eq!(store.entries.len(), 4);
        for (added, added_key) in additional.iter().zip(&keys) {
            assert!(store.contains(added));
            assert_eq!(store.active_identity(added), Some((directory, *added_key)));
            assert!(
                store
                    .exact_active_root_authority(added, directory)
                    .is_some()
            );
            let wrong_attachment = HostAttachmentKey {
                attachment: HostAttachmentGeneration(2),
                ..*added_key
            };
            assert!(!store.exact_key_matches(added, directory, wrong_attachment));
        }
        let other = crate::ProcessKernel::new();
        let foreign = other
            .state()
            .identity_domain()
            .mint_pid(1 << 20, 3)
            .unwrap();
        assert!(!store.contains(&foreign));
        assert!(store.active_identity(&foreign).is_none());

        let parked = store.park_for_apply(&pid, key).unwrap();
        assert!(!store.contains(&pid));
        assert_eq!(
            store.pids().cloned().collect::<Vec<_>>(),
            [
                additional[2].clone(),
                additional[0].clone(),
                additional[1].clone()
            ]
        );
        assert!(store.reserve_apply_restore());
        store.restore_after_apply(parked);
        assert_eq!(store.active_identity(&pid), Some((directory, key)));
        assert_eq!(
            store.pids().cloned().collect::<Vec<_>>(),
            [
                additional[2].clone(),
                additional[0].clone(),
                additional[1].clone(),
                pid.clone()
            ]
        );
        drop(
            store
                .take_exact_terminal(&additional[0], directory, keys[0])
                .unwrap(),
        );
        assert_eq!(
            store.pids().cloned().collect::<Vec<_>>(),
            [additional[2].clone(), additional[1].clone(), pid]
        );
    }

    #[test]
    fn keyed_terminal_host_cannot_be_overwritten_by_another_binding() {
        let Fixture {
            kernel: _kernel,
            mut store,
            pid,
            key,
            directory,
            ..
        } = fixture();
        let entry = store.entries.get_mut(&key.resident).unwrap();
        let HostAttachmentPhase::Active(host) = std::mem::replace(
            &mut entry.phase,
            HostAttachmentPhase::Closing {
                reason: None,
                drop_panic: None,
            },
        ) else {
            panic!("the fixture starts active")
        };
        entry.phase = HostAttachmentPhase::TerminalPending {
            host,
            reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
            callback_panic: None,
        };
        assert!(
            store
                .exact_callback_root_authority(&pid, directory)
                .is_some()
        );
        assert!(store.active_identity(&pid).is_none());
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                store.prepare_active(
                    Box::new(SelectedTestHost {
                        pid: pid.clone(),
                        pending_message: Arc::new(AtomicBool::new(false)),
                        exits: Arc::new(AtomicUsize::new(0)),
                    }),
                    directory,
                )
            }))
            .is_err()
        );
        assert_eq!(store.entries.len(), 1);
        assert!(store.exact_key_matches(&pid, directory, key));
        drop(store.take_exact_terminal(&pid, directory, key).unwrap());
        assert!(store.is_vacant());
    }

    #[test]
    fn terminal_callback_send_requires_the_original_closing_attachment() {
        let Fixture {
            mut kernel,
            mut store,
            pid,
            key,
            directory,
            tracer,
            ..
        } = fixture();
        let close = |store: &mut HostAttachmentStore, key: HostAttachmentKey| {
            let entry = store.entries.get_mut(&key.resident).unwrap();
            let HostAttachmentPhase::Active(host) = std::mem::replace(
                &mut entry.phase,
                HostAttachmentPhase::Closing {
                    reason: None,
                    drop_panic: None,
                },
            ) else {
                panic!("the test closes the actual active attachment")
            };
            entry.phase = HostAttachmentPhase::TerminalPending {
                host,
                reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
                callback_panic: None,
            };
        };
        let pending = || {
            PendingSelectedRustHostSend::unprepared_host(
                crate::task::PendingResidentSendTarget::Pid(tracer.clone()),
                dreamvm_node_substrate::SelectedHostSendSource::from_typed(
                    erly_symbols::Atom::known("false"),
                ),
            )
        };
        close(&mut store, key);
        let original = store
            .prepare_terminal_attachment(&pid, directory, key)
            .unwrap();
        assert!(store.terminal_callback_matches(&original, &pid, directory));
        let other_directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&tracer)
            .unwrap();
        assert_ne!(directory, other_directory);
        assert!(!store.terminal_callback_matches(&original, &pid, other_directory));
        let refused = store
            .install_selected_send(&pid, directory, pending())
            .expect_err("ordinary late sends cannot cross the close");
        drop(refused);
        store
            .install_selected_send(&pid, directory, pending().for_terminal_callback())
            .unwrap_or_else(|_| panic!("the original close accepts its callback"));
        let (_, _, taken_key, accepted) = store.take_selected_send().unwrap();
        assert_eq!(taken_key, key);
        if let Some(incident) = accepted.retire_with_incident() {
            retire_panic_contained(incident);
        }
        drop(store.take_exact_terminal(&pid, directory, key).unwrap());
        assert!(!store.terminal_callback_matches(&original, &pid, directory));
        assert!(
            store
                .install_selected_send(&pid, directory, pending().for_terminal_callback())
                .is_err()
        );

        let replacement_pid = kernel.spawn_resident(SpawnOpts::default());
        let replacement_directory = kernel
            .state()
            .pid_directory_handle()
            .directory_generation(&replacement_pid)
            .unwrap();
        assert_ne!(directory, replacement_directory);
        let replacement = store
            .prepare_active(
                Box::new(SelectedTestHost {
                    pid: replacement_pid.clone(),
                    pending_message: Arc::new(AtomicBool::new(false)),
                    exits: Arc::new(AtomicUsize::new(0)),
                }),
                replacement_directory,
            )
            .unwrap();
        let replacement_key = store.install_prepared_active(replacement);
        assert_ne!(key, replacement_key);
        close(&mut store, replacement_key);
        assert!(!store.terminal_callback_matches(&original, &pid, directory));
        assert!(!store.terminal_callback_matches(
            &original,
            &replacement_pid,
            replacement_directory,
        ));
        let replacement = store
            .prepare_terminal_attachment(&replacement_pid, replacement_directory, replacement_key)
            .unwrap();
        assert!(store.terminal_callback_matches(
            &replacement,
            &replacement_pid,
            replacement_directory,
        ));
    }

    #[test]
    fn pending_send_retry_blocks_callback_and_retains_the_exact_head() {
        let Fixture {
            kernel: _kernel,
            mut store,
            pid,
            key,
            directory,
            callbacks,
            ..
        } = fixture();
        let gate = ChildDriveGate::closed();
        let entry = store
            .entries
            .values_mut()
            .find(|entry| entry.pid == pid)
            .unwrap();
        let phase = std::mem::replace(
            &mut entry.phase,
            HostAttachmentPhase::Closing {
                reason: None,
                drop_panic: None,
            },
        );
        let HostAttachmentPhase::Active(host) = phase else {
            panic!("the fixture starts with one live host");
        };
        entry.phase = HostAttachmentPhase::Pending {
            host,
            gate: gate.clone(),
        };
        let source = dreamvm_node_substrate::SelectedHostSendSource::from_typed(17_u64);
        store
            .install_selected_send(
                &pid,
                directory,
                PendingSelectedRustHostSend::unprepared_host(
                    crate::task::PendingResidentSendTarget::Pid(pid.clone()),
                    source,
                ),
            )
            .unwrap_or_else(|_| panic!("the exact startup attachment retains one send head"));

        let (_, _, _, pending) = store
            .take_selected_send()
            .expect("withdraw the startup FIFO head");
        store
            .restore_selected_send(&pid, directory, key, pending)
            .unwrap_or_else(|_| panic!("the exact pending attachment retains its retry source"));
        assert!(store.exact_active_root_authority(&pid, directory).is_none());
        store
            .exact_retained_send_root_authority(&pid, directory, key)
            .unwrap()
            .retain();
        assert!(store.released_gated_identity(&pid, directory).is_none());
        store.mark_active_gated(&pid, key, &gate);
        assert!(store.exact_active_root_authority(&pid, directory).is_none());
        store
            .exact_retained_send_root_authority(&pid, directory, key)
            .unwrap()
            .retain();
        let (progressed, exits) = store.drive_selected_with(
            |_, _| panic!("a gated retained source cannot dispatch a host callback"),
            |_, _, _| {},
        );
        assert!(!progressed);
        assert!(exits.is_empty());
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
        let (_, _, _, pending) = store
            .take_selected_send()
            .expect("withdraw the gated FIFO head");
        store
            .restore_selected_send(&pid, directory, key, pending)
            .unwrap_or_else(|_| panic!("the exact gated attachment retains its retry source"));
        assert_eq!(
            store.selected_send_identity(),
            Some((pid.clone(), directory, key))
        );
        assert!(store.released_gated_identity(&pid, directory).is_none());
        assert!(!store.release(&pid, directory, key, &gate));
        gate.release();
        {
            let (released_key, released_gate) = store
                .released_gated_identity(&pid, directory)
                .expect("only the exact released activation qualifies an effect");
            assert_eq!(released_key, key);
            assert!(released_gate.same_gate(&gate));
            assert!(store.release(&pid, directory, released_key, &released_gate));
            assert!(store.released_gated_identity(&pid, directory).is_none());
        }
        assert!(store.exact_active_root_authority(&pid, directory).is_some());

        let (progressed, exits) = store.drive_selected_with(
            |_pid, work| match work {
                SelectedHostServiceWork::Drive(_) => {
                    panic!("a pending send blocks the native callback")
                }
                SelectedHostServiceWork::Settle(_) => {
                    panic!("the fixture has no receive event to settle")
                }
            },
            |_, _, _| {},
        );
        assert!(!progressed);
        assert!(exits.is_empty());
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
        assert!(store.selected_send_pending());
        assert_eq!(
            store.selected_send_identity(),
            Some((pid.clone(), directory, key))
        );

        let (taken_pid, taken_directory, taken_key, pending) = store
            .take_selected_send()
            .expect("one settlement attempt withdraws the exact head");
        assert_eq!(taken_pid, pid);
        assert_eq!(taken_directory, directory);
        assert_eq!(taken_key, key);
        assert!(!store.selected_send_pending());
        store
            .restore_selected_send(&taken_pid, taken_directory, taken_key, pending)
            .unwrap_or_else(|_| panic!("a retry restores the exact head"));
        assert!(store.selected_send_pending());
        assert_eq!(store.selected_send_identity(), Some((pid, directory, key)));
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);

        let (_, _, _, pending) = store
            .take_selected_send()
            .expect("test teardown withdraws the retained source");
        if let Some(incident) = pending.retire_with_incident() {
            retire_panic_contained(incident);
        }
    }

    #[test]
    fn pending_host_send_retry_restores_the_same_semantic_source_head() {
        let Fixture {
            kernel: _kernel,
            mut store,
            pid,
            key,
            directory,
            callbacks,
            ..
        } = fixture();
        let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
            &erly_etf::Term::Integer(41),
            &store.identity_domain,
        )
        .expect("the bounded integer compiles into one semantic source");
        store
            .install_selected_send(
                &pid,
                directory,
                PendingSelectedRustHostSend::unprepared_host(
                    crate::task::PendingResidentSendTarget::Pid(pid.clone()),
                    source,
                ),
            )
            .unwrap_or_else(|_| panic!("the active host accepts one semantic send head"));

        let (taken_pid, taken_directory, taken_key, pending) = store
            .take_selected_send()
            .expect("one attempt withdraws the semantic source");
        assert_eq!(taken_pid, pid);
        assert_eq!(taken_directory, directory);
        assert_eq!(taken_key, key);
        assert!(!store.selected_send_pending());
        store
            .restore_selected_send(&taken_pid, taken_directory, taken_key, pending)
            .unwrap_or_else(|_| panic!("recoverable pressure restores the exact semantic head"));
        assert_eq!(
            store.selected_send_identity(),
            Some((pid.clone(), directory, key))
        );
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);

        let (_, _, _, pending) = store
            .take_selected_send()
            .expect("test teardown withdraws the retained source");
        assert!(pending.retire_with_incident().is_none());
    }

    #[test]
    fn receive_settlement_retry_blocks_callback_until_a_later_pass() {
        let Fixture {
            kernel: _kernel,
            mut store,
            pid,
            tracer,
            recipe,
            pending_message,
            callbacks,
            ..
        } = fixture();
        store.install_pending_receive_recipe_for_test(&pid, tracer, recipe);

        let (progressed, exits) = store.drive_selected_with(
            |_pid, work| match work {
                SelectedHostServiceWork::Settle(pending) => {
                    SelectedHostServiceOutcome::Settle(Err(pending))
                }
                SelectedHostServiceWork::Drive(_) => panic!("retry cannot dispatch the callback"),
            },
            |_, _, _| {},
        );
        assert!(!progressed);
        assert!(exits.is_empty());
        assert!(store.receive_trace_pending(&pid));
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);

        let (progressed, exits) = store.drive_selected_with(
            |_pid, work| match work {
                SelectedHostServiceWork::Settle(_) => SelectedHostServiceOutcome::Settle(Ok(())),
                SelectedHostServiceWork::Drive(_) => {
                    panic!("the settlement pass cannot dispatch the callback")
                }
            },
            |_, _, _| {},
        );
        assert!(progressed);
        assert!(exits.is_empty());
        assert!(!store.receive_trace_pending(&pid));
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);

        let callback_count = Arc::clone(&callbacks);
        let pending = Arc::clone(&pending_message);
        let (progressed, exits) = store.drive_selected_with(
            move |_pid, work| match work {
                SelectedHostServiceWork::Drive(_) => {
                    assert!(pending.swap(false, Ordering::SeqCst));
                    callback_count.fetch_add(1, Ordering::SeqCst);
                    SelectedHostServiceOutcome::Drive(Some(drive_outcome()))
                }
                SelectedHostServiceWork::Settle(_) => {
                    panic!("the settled host cannot repeat its receive event")
                }
            },
            |_, _, _| {},
        );
        assert!(progressed);
        assert!(exits.is_empty());
        assert_eq!(callbacks.load(Ordering::SeqCst), 1);
        assert!(!pending_message.load(Ordering::SeqCst));
    }

    #[test]
    fn exact_root_authority_observes_the_receive_trace_gate() {
        let Fixture {
            kernel: _kernel,
            mut store,
            pid,
            directory,
            tracer,
            recipe,
            ..
        } = fixture();
        {
            let authority = store
                .exact_active_root_authority(&pid, directory)
                .expect("the exact active attachment lends its root authority");
            assert!(!authority.receive_trace_pending());
        }

        store.install_pending_receive_recipe_for_test(&pid, tracer, recipe);
        let authority = store
            .exact_active_root_authority(&pid, directory)
            .expect("the trace-gated attachment remains the exact active owner");
        assert!(authority.receive_trace_pending());
    }

    #[test]
    fn trace_blocked_exit_becomes_ready_without_dispatching_callback() {
        let Fixture {
            kernel: _kernel,
            mut store,
            pid,
            key,
            directory,
            tracer,
            recipe,
            callbacks,
            ..
        } = fixture();
        store.install_pending_receive_recipe_for_test(&pid, tracer, recipe);
        assert!(store.arm_exit_behind_receive_trace(&pid, directory, key));

        let (progressed, exits) = store.drive_selected_with(
            |_pid, work| match work {
                SelectedHostServiceWork::Settle(_) => SelectedHostServiceOutcome::Settle(Ok(())),
                SelectedHostServiceWork::Drive(_) => {
                    panic!("an exit-ready settlement cannot dispatch the callback")
                }
            },
            |_, _, _| {},
        );
        assert!(progressed);
        assert_eq!(callbacks.load(Ordering::SeqCst), 0);
        assert_eq!(exits.len(), 1);
        assert!(matches!(exits[0].1, SelectedHostDriveExit::OwnerExitReady));
    }
}
