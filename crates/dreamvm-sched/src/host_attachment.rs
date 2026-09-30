//! Scheduler-local ownership for opaque Rust process hosts.

use std::time::{Duration, Instant};

use dreamvm_process::{DirectoryGeneration, ExitReason};
use dreamvm_rust_process::{DriveOutcome, DriveRustProcess, ExitDisposition};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_rust_process::{
    RustHostFatalExit, SelectedNativeReceiveTrace, SelectedRustProcessDriveStop,
};
use dreamvm_term::{Pid, VmIdentityDomain};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;

#[cfg(feature = "term-heap-kernel-migration")]
type HostStoredExitReason = dreamvm_term::OwnedTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
type HostStoredExitReason = Term;

use crate::spawn_child::ChildDriveGate;

/// Exact receive-trace work retained before a native callback may run.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum PendingSelectedNativeReceiveSettlement {
    Native(SelectedNativeReceiveTrace),
    Recipe {
        tracer: Pid,
        recipe: dreamvm_process::ResidentSeqTraceReceiveRecipe,
    },
}

/// One selected host terminal emitted after its receive event settles.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedHostDriveExit {
    RustFatal(RustHostFatalExit),
    OwnerExitReady,
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedHostServiceWork<'host> {
    Drive(&'host mut dyn DriveRustProcess),
    Settle(PendingSelectedNativeReceiveSettlement),
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedHostServiceOutcome {
    Drive(Option<DriveOutcome>),
    Settle(Result<(), PendingSelectedNativeReceiveSettlement>),
}

/// One exact Rust-host send source retained behind the ordered HostOp cutoff.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
pub(crate) enum PendingSelectedRustHostSendSource {
    Reply(dreamvm_messaging::SelectedNodeReplySource),
    Host(dreamvm_node_substrate::SelectedHostSendSource),
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl PendingSelectedRustHostSendSource {
    fn retire_with_incident(self) -> Option<HostPanic> {
        match self {
            Self::Reply(source) => source.retire_with_incident(),
            Self::Host(source) => source.retire_with_incident(),
        }
    }
}

/// One exact Rust-host send retained behind the ordered HostOp cutoff.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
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
    Prepared(crate::task::PendingResidentSend),
}

/// Contained owner for a pending Rust-host send transaction.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
pub(crate) struct PendingSelectedRustHostSend {
    state: Option<PendingSelectedRustHostSendState>,
}

/// Preparation state for one callback-requested selected hosted exit.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum PendingSelectedHostedExitState {
    Source(dreamvm_node_substrate::SelectedHostedExitSource),
    Build {
        owned: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
        retirement_incident: bool,
    },
    Owned(dreamvm_term::OwnedTerm),
    Waiting,
}

/// Contained owner for the exact hosted-exit source at the HostOp FIFO head.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PendingSelectedHostedExit {
    state: Option<PendingSelectedHostedExitState>,
    ack: Option<dreamvm_node_substrate::SelectedHostedExitAck>,
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl PendingSelectedRustHostSend {
    pub(crate) fn unprepared_reply(
        target: dreamvm_messaging::runtime::ReplyTarget,
        source: dreamvm_messaging::SelectedNodeReplySource,
    ) -> Self {
        Self {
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
            state: Some(PendingSelectedRustHostSendState::Unprepared {
                target,
                source: PendingSelectedRustHostSendSource::Host(source),
            }),
        }
    }

    pub(crate) fn from_state(state: PendingSelectedRustHostSendState) -> Self {
        Self { state: Some(state) }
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
            Some(PendingSelectedRustHostSendState::Detaching { request, .. }) => Some(*request),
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
            Some(PendingSelectedRustHostSendState::Prepared(pending)) => {
                if let Some(incident) = pending.retire_with_incident() {
                    std::panic::resume_unwind(incident);
                }
            }
            other => drop(other),
        }))
        .err()
    }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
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
            Some(PendingSelectedRustHostSendState::Prepared(pending)) => {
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
    #[allow(dead_code)]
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

#[allow(dead_code)]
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
#[allow(dead_code)]
pub(crate) struct PreparedHostTerminalAttachment {
    pid: Pid,
    directory: DirectoryGeneration,
    key: HostAttachmentKey,
    phase: PreparedHostTerminalPhase,
}

#[allow(dead_code)]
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
    key: HostAttachmentKey,
    pid: Pid,
    phase: HostAttachmentPhase,
    /// Receive event which must publish before this host enters user code.
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_receive_trace: Option<PendingSelectedNativeReceiveSettlement>,
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_exit: bool,
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pending_send: Option<PendingSelectedRustHostSend>,
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_hosted_exit: Option<PendingSelectedHostedExit>,
}

/// Exact live Rust-host attachment retained across one resident root scope.
///
/// The attachment payload is deliberately opaque. Selected native values are
/// public [`dreamvm_term::OwnedTerm`] owners, never resident execution words,
/// so the complete process inventory needs only retain this exact keyed entry
/// while it enumerates the resident heap and mailbox roots.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct RustHostAttachmentRootAuthority<'scope> {
    entry: &'scope HostAttachmentEntry,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl RustHostAttachmentRootAuthority<'_> {
    pub(crate) fn key(&self) -> HostAttachmentKey {
        self.entry.key
    }

    pub(crate) fn retain(&self) {
        let HostAttachmentEntry {
            key: _,
            pid: _,
            phase,
            pending_receive_trace,
            pending_exit: _,
            #[cfg(feature = "beam")]
            pending_send,
            pending_hosted_exit,
        } = self.entry;
        assert!(
            matches!(phase, HostAttachmentPhase::Active(_)),
            "a RustHost root scope retains one live active attachment"
        );
        let _: &Option<PendingSelectedNativeReceiveSettlement> = pending_receive_trace;
        #[cfg(feature = "beam")]
        let _: &Option<PendingSelectedRustHostSend> = pending_send;
        let _: &Option<PendingSelectedHostedExit> = pending_hosted_exit;
    }

    pub(crate) fn reborrow(&self) -> RustHostAttachmentRootAuthority<'_> {
        RustHostAttachmentRootAuthority { entry: self.entry }
    }

    /// Whether this exact attachment still owes receive-trace publication.
    ///
    /// A native reply cannot enter sender-side encoding while the message
    /// which resumed its host is still hidden behind the receive-trace gate.
    /// Reading the bit through the keyed root authority avoids a second,
    /// unqualified host lookup between owner validation and heap admission.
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
#[allow(dead_code)]
pub(crate) struct CommittedPendingHostAttachment<'store> {
    store: Option<&'store mut HostAttachmentStore>,
    key: HostAttachmentKey,
    pid: Pid,
}

#[allow(dead_code)]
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
        let index = store.entries.iter().position(|entry| {
            HostAttachmentStore::entry_matches(entry, &self.pid, self.key)
                && matches!(entry.phase, HostAttachmentPhase::Pending { .. })
        });
        let Some(index) = index else {
            if std::thread::panicking() {
                return;
            }
            panic!("an armed pending host attachment remains installed");
        };
        let entry = store.entries.remove(index);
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
#[allow(dead_code)]
pub(crate) struct CommittedActiveHostAttachment<'store> {
    store: Option<&'store mut HostAttachmentStore>,
    key: HostAttachmentKey,
    pid: Pid,
}

#[allow(dead_code)]
impl CommittedActiveHostAttachment<'_> {
    pub(crate) const fn key(&self) -> HostAttachmentKey {
        self.key
    }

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
        let index = store.entries.iter().position(|entry| {
            HostAttachmentStore::entry_matches(entry, &self.pid, self.key)
                && matches!(entry.phase, HostAttachmentPhase::Active(_))
        });
        let Some(index) = index else {
            if std::thread::panicking() {
                return;
            }
            panic!("an armed private host attachment remains installed");
        };
        let entry = store.entries.remove(index);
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

#[allow(dead_code)]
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
/// The `Vec` preserves the established host drive order. It is private storage,
/// not a second backend or generic attachment abstraction. Fiber ownership
/// remains in its separate thread-affine registry.
pub(crate) struct HostAttachmentStore {
    identity_domain: VmIdentityDomain,
    entries: Vec<HostAttachmentEntry>,
    #[cfg(test)]
    fail_next_active_prepare: bool,
}

impl HostAttachmentStore {
    pub(crate) fn new(identity_domain: VmIdentityDomain) -> Self {
        Self {
            identity_domain,
            entries: Vec::new(),
            #[cfg(test)]
            fail_next_active_prepare: false,
        }
    }

    #[cfg_attr(not(feature = "beam"), allow(dead_code))]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries
            .iter()
            .all(|entry| matches!(entry.phase, HostAttachmentPhase::Closing { .. }))
    }

    /// Whether no exact host attachment or deferred tombstone remains.
    ///
    /// Unlike [`Self::is_empty`], this distinguishes a retained `Closing`
    /// tombstone from a completely drained attachment registry. Scheduler
    /// destruction may cross a thread only in the latter state.
    pub(crate) fn is_vacant(&self) -> bool {
        self.entries.is_empty()
    }

    fn key_for(&self, pid: &Pid, directory: DirectoryGeneration) -> Option<HostAttachmentKey> {
        HostAttachmentKey::validated(&self.identity_domain, pid, directory)
    }

    fn entry_matches(entry: &HostAttachmentEntry, pid: &Pid, key: HostAttachmentKey) -> bool {
        entry.key == key && entry.pid == *pid
    }

    fn has_resident(&self, resident: ResidentKey) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.key.resident == resident)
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
        self.entries.push(HostAttachmentEntry {
            key: prepared.key,
            pid: prepared.pid.clone(),
            phase: HostAttachmentPhase::Pending {
                host: prepared
                    .host
                    .take()
                    .expect("one prepared pending host owns its payload"),
                gate: prepared.gate.clone(),
            },
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_receive_trace: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_exit: false,
            #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
            pending_send: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_hosted_exit: None,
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
        self.entries.push(HostAttachmentEntry {
            key: prepared.key,
            pid: prepared.pid.clone(),
            phase: HostAttachmentPhase::Active(
                prepared
                    .host
                    .take()
                    .expect("a prepared active host retains its payload"),
            ),
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_receive_trace: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_exit: false,
            #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
            pending_send: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_hosted_exit: None,
        });
        prepared.key
    }

    /// Install one pending host behind an armed private rollback guard.
    #[allow(dead_code)]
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
    #[allow(dead_code)]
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

    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn contains(&self, pid: &Pid) -> bool {
        let Some(resident) = ResidentKey::from_pid(&self.identity_domain, pid) else {
            return false;
        };
        self.entries.iter().any(|entry| {
            entry.key.resident == resident && entry.pid == *pid && entry.phase.host().is_some()
        })
    }

    /// Retain one exact active host entry for a purpose-specific root scope.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn exact_active_root_authority(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
    ) -> Option<RustHostAttachmentRootAuthority<'_>> {
        let key = self.key_for(pid, directory)?;
        let entry = self
            .entries
            .iter()
            .find(|entry| Self::entry_matches(entry, pid, key))?;
        if !matches!(entry.phase, HostAttachmentPhase::Active(_)) {
            return None;
        }
        Some(RustHostAttachmentRootAuthority { entry })
    }

    pub(crate) fn pids(&self) -> impl Iterator<Item = &Pid> {
        self.entries
            .iter()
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
        self.entries.iter().any(|entry| {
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
            .iter_mut()
            .find(|entry| Self::entry_matches(entry, pid, key))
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
            .iter_mut()
            .find(|entry| Self::entry_matches(entry, pid, key))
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

    #[cfg(test)]
    pub(crate) fn exact_key_matches(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
    ) -> bool {
        self.key_for(pid, directory) == Some(key)
            && self
                .entries
                .iter()
                .any(|entry| Self::entry_matches(entry, pid, key))
    }

    /// Validate the exact payload or deferred tombstone named by a resident.
    #[allow(dead_code)]
    pub(crate) fn exact_terminal_matches(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
    ) -> bool {
        key.matches(&self.identity_domain, pid, directory)
            && self
                .entries
                .iter()
                .any(|entry| Self::entry_matches(entry, pid, key))
    }

    /// Whether any phase remains installed for this exact full PID.
    ///
    /// Composite resident preflight uses this to reject an opposite-kind or
    /// attachment-free resident before lifecycle authority is claimed. Unlike
    /// [`Self::contains`], terminal tombstones deliberately count here.
    #[allow(dead_code)]
    pub(crate) fn has_terminal_entry(&self, pid: &Pid) -> bool {
        let Some(resident) = ResidentKey::from_pid(&self.identity_domain, pid) else {
            return false;
        };
        self.entries
            .iter()
            .any(|entry| entry.key.resident == resident && entry.pid == *pid)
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
            .iter()
            .find(|entry| Self::entry_matches(entry, pid, key))?;
        let phase = entry.phase.prepared_terminal_phase()?;
        Some(PreparedHostTerminalAttachment {
            pid: pid.clone(),
            directory,
            key,
            phase,
        })
    }

    /// Whether one exact host still owes its pre-callback receive event.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn receive_trace_pending(&self, pid: &Pid) -> bool {
        self.entries.iter().any(|entry| {
            entry.pid == *pid
                && matches!(entry.phase, HostAttachmentPhase::Active(_))
                && entry.pending_receive_trace.is_some()
        })
    }

    /// Whether the ordered HostOp lane is blocked by one Rust-host send.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn selected_send_pending(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.pending_send.is_some())
    }

    /// Whether one move-only Rust-host operation blocks the ordered HostOp
    /// lane.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn selected_operation_pending(&self) -> bool {
        self.entries.iter().any(|entry| {
            #[cfg(feature = "beam")]
            if entry.pending_send.is_some() {
                return true;
            }
            entry.pending_hosted_exit.is_some()
        })
    }

    /// Identify the selected hosted exit currently blocking later HostOps.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn selected_hosted_exit_identity(
        &self,
    ) -> Option<(Pid, DirectoryGeneration, HostAttachmentKey)> {
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.pending_hosted_exit.is_some())?;
        Some((
            entry.pid.clone(),
            entry.key.directory_generation(),
            entry.key,
        ))
    }

    /// Identify the sole Rust-host send blocking the ordered HostOp lane.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn selected_send_identity(
        &self,
    ) -> Option<(Pid, DirectoryGeneration, HostAttachmentKey)> {
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.pending_send.is_some())?;
        Some((
            entry.pid.clone(),
            entry.key.directory_generation(),
            entry.key,
        ))
    }

    /// Return one active host's exact root-scope identity without exposing its
    /// attachment payload.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn active_identity(
        &self,
        pid: &Pid,
    ) -> Option<(DirectoryGeneration, HostAttachmentKey)> {
        let entry = self.entries.iter().find(|entry| {
            entry.pid == *pid && matches!(entry.phase, HostAttachmentPhase::Active(_))
        })?;
        Some((entry.key.directory_generation(), entry.key))
    }

    /// A native callback may publish effects after selecting its own exit.
    /// The terminal-pending phase still owns that callback and its exact
    /// generation until the ordered completion fence closes it.
    #[cfg(all(not(feature = "beam"), feature = "term-heap-kernel-migration"))]
    pub(crate) fn selected_native_effect_identity(
        &self,
        pid: &Pid,
    ) -> Option<(DirectoryGeneration, HostAttachmentKey)> {
        let entry = self.entries.iter().find(|entry| {
            entry.pid == *pid
                && matches!(
                    entry.phase,
                    HostAttachmentPhase::Active(_) | HostAttachmentPhase::TerminalPending { .. }
                )
        })?;
        Some((entry.key.directory_generation(), entry.key))
    }

    /// Install one exact-generation reply before later HostOps may advance.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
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
            .iter_mut()
            .find(|entry| Self::entry_matches(entry, pid, key))
        else {
            return Err(pending);
        };
        if !matches!(entry.phase, HostAttachmentPhase::Active(_)) || entry.pending_send.is_some() {
            return Err(pending);
        }
        entry.pending_send = Some(pending);
        Ok(())
    }

    /// Install one callback-requested hosted exit before later HostOps may
    /// advance.
    #[cfg(feature = "term-heap-kernel-migration")]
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
            .iter_mut()
            .find(|entry| Self::entry_matches(entry, pid, key))
        else {
            return Err(pending);
        };
        if !matches!(entry.phase, HostAttachmentPhase::Active(_))
            || entry.pending_hosted_exit.is_some()
        {
            return Err(pending);
        }
        entry.pending_hosted_exit = Some(pending);
        Ok(())
    }

    /// Withdraw the selected hosted-exit head for one bounded preparation
    /// pass.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn take_selected_hosted_exit(
        &mut self,
    ) -> Option<(
        Pid,
        DirectoryGeneration,
        HostAttachmentKey,
        PendingSelectedHostedExit,
    )> {
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| entry.pending_hosted_exit.is_some())?;
        Some((
            entry.pid.clone(),
            entry.key.directory_generation(),
            entry.key,
            entry
                .pending_hosted_exit
                .take()
                .expect("a selected hosted exit retains its source"),
        ))
    }

    /// Restore one exact hosted-exit pass without accepting a later HostOp.
    #[cfg(feature = "term-heap-kernel-migration")]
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
            .iter_mut()
            .find(|entry| Self::entry_matches(entry, pid, key))
        else {
            return Err(pending);
        };
        if entry.pending_hosted_exit.is_some()
            || matches!(entry.phase, HostAttachmentPhase::Closing { .. })
        {
            return Err(pending);
        }
        entry.pending_hosted_exit = Some(pending);
        Ok(())
    }

    /// Whether one prepared live host is owned by its callback-requested exit
    /// producer rather than by a scheduler callback.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn callback_exit_waiting(&self, prepared: &PreparedHostTerminalAttachment) -> bool {
        self.entries.iter().any(|entry| {
            Self::entry_matches(entry, &prepared.pid, prepared.key)
                && matches!(
                    entry
                        .pending_hosted_exit
                        .as_ref()
                        .map(|pending| pending.state.as_ref()),
                    Some(Some(PendingSelectedHostedExitState::Waiting))
                )
        })
    }

    /// Whether the callback abandoned its build result after owner-exit
    /// selection began.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn selected_hosted_exit_callback_abandoned(&self, pid: &Pid) -> bool {
        self.entries
            .iter()
            .find(|entry| entry.pid == *pid)
            .and_then(|entry| entry.pending_hosted_exit.as_ref())
            .and_then(|pending| pending.ack.as_ref())
            .is_some_and(dreamvm_node_substrate::SelectedHostedExitAck::is_closed)
    }

    /// Release the rootless FIFO cutoff after the complete owner-exit
    /// transaction is parked for the callback's later completion fence.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn complete_selected_hosted_exit_preparation(&mut self, pid: &Pid) -> bool {
        let Some(entry) = self.entries.iter_mut().find(|entry| entry.pid == *pid) else {
            return false;
        };
        let Some(pending) = entry.pending_hosted_exit.take() else {
            return false;
        };
        let (state, ack) = pending.into_parts();
        assert!(
            matches!(state, PendingSelectedHostedExitState::Waiting),
            "only a prepared hosted exit releases its HostOp cutoff"
        );
        drop(ack);
        true
    }

    /// Withdraw the sole ordered Rust-host send for one settlement attempt.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn take_selected_send(
        &mut self,
    ) -> Option<(
        Pid,
        DirectoryGeneration,
        HostAttachmentKey,
        PendingSelectedRustHostSend,
    )> {
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| entry.pending_send.is_some())?;
        Some((
            entry.pid.clone(),
            entry.key.directory_generation(),
            entry.key,
            entry
                .pending_send
                .take()
                .expect("a selected send candidate retains its holder"),
        ))
    }

    /// Restore one exact retry without accepting a later HostOp.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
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
            .iter_mut()
            .find(|entry| Self::entry_matches(entry, pid, key))
        else {
            return Err(pending);
        };
        if !matches!(entry.phase, HostAttachmentPhase::Active(_)) || entry.pending_send.is_some() {
            return Err(pending);
        }
        entry.pending_send = Some(pending);
        Ok(())
    }

    /// Arm one rootless terminal marker behind an unpublished receive event.
    ///
    /// The corresponding reason remains in the resident's inventoried
    /// pending-owner-exit holder. This store retains no term or root authority.
    #[cfg(feature = "term-heap-kernel-migration")]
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
            .iter_mut()
            .find(|entry| Self::entry_matches(entry, pid, key))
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
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn refresh_prepared_terminal_attachment(
        &self,
        prepared: &PreparedHostTerminalAttachment,
    ) -> Option<PreparedHostTerminalAttachment> {
        self.prepare_terminal_attachment(&prepared.pid, prepared.directory, prepared.key)
    }

    /// Select a live host's terminal callback exactly once.
    ///
    /// `mark_exiting` runs after exact phase revalidation and before user code.
    /// A callback panic is retained with the payload, while a deferred host is
    /// destroyed under containment and leaves only its exact begin-time reason
    /// and destructor panic. `force_immediate` implements untrappable kill by
    /// declining a host's request to defer.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn select_terminal_exit(
        &mut self,
        prepared: &PreparedHostTerminalAttachment,
        reason: Term,
        force_immediate: bool,
        mark_exiting: impl FnOnce(),
    ) -> Result<HostTerminalSelection, ()> {
        if prepared.phase != PreparedHostTerminalPhase::Live
            || !prepared
                .key
                .matches(&self.identity_domain, &prepared.pid, prepared.directory)
        {
            return Err(());
        }
        let Some(index) = self.entries.iter().position(|entry| {
            Self::entry_matches(entry, &prepared.pid, prepared.key)
                && matches!(
                    entry.phase.prepared_terminal_phase(),
                    Some(PreparedHostTerminalPhase::Live)
                )
        }) else {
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
        let callback =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| host.exit(reason.clone())));
        match callback {
            Ok(ExitDisposition::Deferred) if !force_immediate => {
                let drop_panic =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(host))).err();
                self.entries[index].phase = HostAttachmentPhase::Closing {
                    reason: Some(reason),
                    drop_panic,
                };
                Ok(HostTerminalSelection::Deferred)
            }
            Ok(ExitDisposition::Immediate | ExitDisposition::Deferred) => {
                self.entries[index].phase = HostAttachmentPhase::TerminalPending {
                    host,
                    reason,
                    callback_panic: None,
                };
                Ok(HostTerminalSelection::Immediate)
            }
            Err(callback_panic) => {
                self.entries[index].phase = HostAttachmentPhase::TerminalPending {
                    host,
                    reason,
                    callback_panic: Some(callback_panic),
                };
                Ok(HostTerminalSelection::Immediate)
            }
        }
    }

    /// Select one live host callback with two distinct move-only reason roles.
    ///
    /// The callback role crosses into the implementation. The attachment role
    /// stays with the keyed terminal phase until physical resident close, so a
    /// deferred callback cannot recreate or view the process-owned graph.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn select_terminal_exit_owned(
        &mut self,
        prepared: &PreparedHostTerminalAttachment,
        callback_reason: dreamvm_process::SelectedRustHostCallbackReason,
        attachment_reason: dreamvm_process::SelectedRustHostAttachmentReason,
        force_immediate: bool,
        mark_exiting: impl FnOnce(),
    ) -> Result<HostTerminalSelection, ()> {
        if prepared.phase != PreparedHostTerminalPhase::Live
            || !prepared
                .key
                .matches(&self.identity_domain, &prepared.pid, prepared.directory)
        {
            return Err(());
        }
        let Some(index) = self.entries.iter().position(|entry| {
            Self::entry_matches(entry, &prepared.pid, prepared.key)
                && matches!(
                    entry.phase.prepared_terminal_phase(),
                    Some(PreparedHostTerminalPhase::Live)
                )
        }) else {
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
            host.exit_owned(callback_reason.into_owned())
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

    /// Retain a host-owned terminal request without calling its callback.
    ///
    /// This inverse helper retains the host payload without invoking
    /// `DriveRustProcess::exit` again. Selected `BeginHostedExitSource` parks a
    /// generation-bound owner-exit transaction through its separate terminal.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn mark_terminal_pending(
        &mut self,
        prepared: &PreparedHostTerminalAttachment,
        reason: Term,
        mark_exiting: impl FnOnce(),
    ) -> Result<(), ()> {
        if prepared.phase != PreparedHostTerminalPhase::Live
            || !prepared
                .key
                .matches(&self.identity_domain, &prepared.pid, prepared.directory)
        {
            return Err(());
        }
        let Some(index) = self.entries.iter().position(|entry| {
            Self::entry_matches(entry, &prepared.pid, prepared.key)
                && matches!(
                    entry.phase.prepared_terminal_phase(),
                    Some(PreparedHostTerminalPhase::Live)
                )
        }) else {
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
                unreachable!("the exact live host phase was revalidated")
            }
        };
        self.entries[index].phase = HostAttachmentPhase::TerminalPending {
            host,
            reason,
            callback_panic: None,
        };
        Ok(())
    }

    /// Retain a callback-requested selected terminal without invoking the
    /// host's exit callback a second time.
    #[cfg(feature = "term-heap-kernel-migration")]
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
        let Some(index) = self.entries.iter().position(|entry| {
            Self::entry_matches(entry, &prepared.pid, prepared.key)
                && matches!(
                    entry.phase.prepared_terminal_phase(),
                    Some(PreparedHostTerminalPhase::Live)
                )
                && entry.pending_hosted_exit.is_some()
        }) else {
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

    /// Return the exact begin-time reason retained by a deferred tombstone.
    #[allow(dead_code)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn exact_deferred_reason(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
    ) -> Option<Term> {
        if !key.matches(&self.identity_domain, pid, directory) {
            return None;
        }
        self.entries.iter().find_map(|entry| {
            if !Self::entry_matches(entry, pid, key) {
                return None;
            }
            match &entry.phase {
                HostAttachmentPhase::Closing {
                    reason: Some(reason),
                    ..
                } => Some(reason.clone()),
                _ => None,
            }
        })
    }

    /// Read the exact begin-time reason selected by a prepared tombstone.
    #[allow(dead_code)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn prepared_deferred_reason(
        &self,
        prepared: &PreparedHostTerminalAttachment,
    ) -> Option<Term> {
        (prepared.phase == PreparedHostTerminalPhase::Deferred)
            .then(|| self.exact_deferred_reason(&prepared.pid, prepared.directory, prepared.key))
            .flatten()
    }

    /// Read the exact retained reason from either completed host terminal
    /// phase without moving its payload or tombstone.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn prepared_terminal_reason(
        &self,
        prepared: &PreparedHostTerminalAttachment,
    ) -> Option<Term> {
        if !matches!(
            prepared.phase,
            PreparedHostTerminalPhase::TerminalPending | PreparedHostTerminalPhase::Deferred
        ) || !prepared
            .key
            .matches(&self.identity_domain, &prepared.pid, prepared.directory)
        {
            return None;
        }
        self.entries.iter().find_map(|entry| {
            if !Self::entry_matches(entry, &prepared.pid, prepared.key) {
                return None;
            }
            match &entry.phase {
                HostAttachmentPhase::TerminalPending { reason, .. }
                | HostAttachmentPhase::Closing {
                    reason: Some(reason),
                    ..
                } => Some(reason.clone()),
                _ => None,
            }
        })
    }

    /// Detach one exact host payload or deferred tombstone.
    ///
    /// The kernel calls this only after `exact_terminal_matches` and after its
    /// directory close claim. Exclusive scheduler ownership makes this an
    /// infallible consuming tail.
    #[allow(dead_code)]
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
            .iter()
            .position(|entry| Self::entry_matches(entry, pid, key))?;
        let entry = self.entries.remove(index);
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

    /// Drive active hosts in insertion order through one caller-supplied
    /// resident scope.
    ///
    /// `drive` owns the resident authority: it decides whether the host may run
    /// at all (`None` skips it without recording work) and supplies the
    /// `ResidentOps` scope when it may. The attachment store keeps the exact
    /// keyed payloads and the insertion order; it holds no resident storage of
    /// its own and never recovers one.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn drive_with(
        &mut self,
        mut drive: impl FnMut(&Pid, &mut dyn DriveRustProcess) -> Option<DriveOutcome>,
        mut observe: impl FnMut(&'static str, u32, Duration),
    ) -> (bool, Vec<(Pid, ExitReason)>) {
        let mut progressed = false;
        let mut fatal_exits = Vec::new();
        for entry in &mut self.entries {
            let HostAttachmentPhase::Active(host) = &mut entry.phase else {
                continue;
            };
            let host_pid = entry.pid.clone();
            dreamvm_resources::async_bif::set_current_pid(host_pid.clone());
            let started = Instant::now();
            let outcome = drive(&host_pid, host.as_mut());
            dreamvm_resources::async_bif::clear_current_pid();
            let Some(outcome) = outcome else {
                continue;
            };
            progressed |= outcome.messages > 0;
            observe(host.type_name(), outcome.messages, started.elapsed());
            if let Some(reason) = outcome.fatal_exit {
                fatal_exits.push((host_pid, reason));
            }
        }
        (progressed, fatal_exits)
    }

    /// Drive selected hosts while settling each receive event first.
    ///
    /// A token-carrying mailbox removal arms `pending_receive_trace` and the
    /// host retains the callback message. This method never calls that host
    /// again in the same pass. A later pass first publishes the retained event
    /// through `settle`; only a successful settlement permits a subsequent
    /// pass to enter user code.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn drive_selected_with(
        &mut self,
        mut service: impl for<'host> FnMut(
            &Pid,
            SelectedHostServiceWork<'host>,
        ) -> SelectedHostServiceOutcome,
        mut observe: impl FnMut(&'static str, u32, Duration),
    ) -> (bool, Vec<(Pid, SelectedHostDriveExit)>) {
        let mut progressed = false;
        let mut fatal_exits = Vec::new();
        for entry in &mut self.entries {
            let HostAttachmentPhase::Active(host) = &mut entry.phase else {
                continue;
            };
            let host_pid = entry.pid.clone();
            if let Some(trace) = entry.pending_receive_trace.take() {
                let SelectedHostServiceOutcome::Settle(settled) =
                    service(&host_pid, SelectedHostServiceWork::Settle(trace))
                else {
                    panic!("a selected settlement service returns a settlement outcome")
                };
                match settled {
                    Ok(()) => {
                        progressed = true;
                        if std::mem::take(&mut entry.pending_exit) {
                            fatal_exits.push((host_pid, SelectedHostDriveExit::OwnerExitReady));
                        }
                    }
                    Err(trace) => entry.pending_receive_trace = Some(trace),
                }
                continue;
            }
            #[cfg(feature = "beam")]
            if entry.pending_send.is_some() {
                continue;
            }
            dreamvm_resources::async_bif::set_current_pid(host_pid.clone());
            let started = Instant::now();
            let SelectedHostServiceOutcome::Drive(outcome) =
                service(&host_pid, SelectedHostServiceWork::Drive(host.as_mut()))
            else {
                panic!("a selected host drive service returns a drive outcome")
            };
            dreamvm_resources::async_bif::clear_current_pid();
            let Some(outcome) = outcome else {
                continue;
            };
            let DriveOutcome {
                messages,
                receive_trace,
                stop,
            } = outcome;
            observe(host.type_name(), messages, started.elapsed());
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
                SelectedRustProcessDriveStop::MailboxEmpty
                | SelectedRustProcessDriveStop::Retry(_) => {
                    assert!(receive_trace.is_none());
                }
                SelectedRustProcessDriveStop::Fatal(reason) => {
                    assert!(receive_trace.is_none());
                    fatal_exits.push((host_pid, SelectedHostDriveExit::RustFatal(reason)));
                }
            }
        }
        (progressed, fatal_exits)
    }

    #[cfg(all(test, feature = "term-heap-kernel-migration"))]
    pub(crate) fn install_pending_receive_recipe_for_test(
        &mut self,
        pid: &Pid,
        tracer: Pid,
        recipe: dreamvm_process::ResidentSeqTraceReceiveRecipe,
    ) {
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| entry.pid == *pid)
            .expect("the fixture host is installed");
        assert!(matches!(entry.phase, HostAttachmentPhase::Active(_)));
        assert!(entry.pending_receive_trace.is_none());
        entry.pending_receive_trace =
            Some(PendingSelectedNativeReceiveSettlement::Recipe { tracer, recipe });
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use dreamvm_process::SpawnOpts;
    use dreamvm_rust_process::{DriveOutcome, ExitDisposition};

    use super::*;

    /// Reborrow the fixture's exact resident scope for one drive pass.
    fn drive_through<'borrow, 'ops>(
        residents: &'borrow mut dreamvm_process::ResidentOps<'ops>,
    ) -> impl FnMut(&Pid, &mut dyn DriveRustProcess) -> Option<DriveOutcome> + 'borrow {
        move |pid, host| {
            if residents.has_deferred_message_builders(pid) {
                return None;
            }
            Some(host.drive(&mut *residents))
        }
    }

    struct TestHost {
        pid: Pid,
        name: &'static str,
        order: Arc<Mutex<Vec<&'static str>>>,
        exits: Arc<AtomicUsize>,
        drops: Arc<AtomicUsize>,
        deferred: bool,
        closed: bool,
    }

    impl Drop for TestHost {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl DriveRustProcess for TestHost {
        fn pid(&self) -> &Pid {
            &self.pid
        }

        fn type_name(&self) -> &'static str {
            self.name
        }

        fn drive(&mut self, _residents: &mut dreamvm_process::ResidentOps<'_>) -> DriveOutcome {
            self.order.lock().expect("drive order lock").push(self.name);
            DriveOutcome {
                messages: 1,
                fatal_exit: None,
            }
        }

        fn exit(&mut self, _reason: Term) -> ExitDisposition {
            self.exits.fetch_add(1, Ordering::SeqCst);
            self.closed = true;
            if self.deferred {
                ExitDisposition::Deferred
            } else {
                ExitDisposition::Immediate
            }
        }

        fn is_closed(&self) -> bool {
            self.closed
        }
    }

    fn host(
        pid: Pid,
        name: &'static str,
        order: &Arc<Mutex<Vec<&'static str>>>,
        exits: &Arc<AtomicUsize>,
        drops: &Arc<AtomicUsize>,
        deferred: bool,
    ) -> Box<dyn DriveRustProcess> {
        Box::new(TestHost {
            pid,
            name,
            order: Arc::clone(order),
            exits: Arc::clone(exits),
            drops: Arc::clone(drops),
            deferred,
            closed: false,
        })
    }

    fn generation(kernel: &crate::ProcessKernel, pid: &Pid) -> DirectoryGeneration {
        kernel
            .state()
            .pid_directory_handle()
            .directory_generation(pid)
            .expect("a resident PID has one directory generation")
    }

    fn install_active(
        store: &mut HostAttachmentStore,
        host: Box<dyn DriveRustProcess>,
        directory: DirectoryGeneration,
    ) -> HostAttachmentKey {
        let prepared = store
            .prepare_active(host, directory)
            .expect("test attachment capacity");
        store.install_prepared_active(prepared)
    }

    #[test]
    fn key_rejects_foreign_pid_and_stale_directory_generation() {
        let mut kernel = crate::ProcessKernel::new();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = generation(&kernel, &pid);
        let other_pid = kernel.spawn_resident(SpawnOpts::default());
        let other_directory = generation(&kernel, &other_pid);
        let mut store = HostAttachmentStore::new(kernel.state().identity_domain().clone());
        let key = HostAttachmentKey::validated(store.identity_domain(), &pid, directory)
            .expect("local PID validates");
        let order = Arc::new(Mutex::new(Vec::new()));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        install_active(
            &mut store,
            host(pid.clone(), "current", &order, &exits, &drops, false),
            directory,
        );

        assert_ne!(directory, other_directory);
        assert!(store.exact_key_matches(&pid, directory, key));
        assert!(!store.exact_key_matches(&pid, other_directory, key));

        let mut foreign = crate::ProcessKernel::new();
        let foreign_pid = foreign.spawn_resident(SpawnOpts::default());
        assert!(
            HostAttachmentKey::validated(store.identity_domain(), &foreign_pid, directory)
                .is_none()
        );
    }

    #[test]
    fn pending_gate_selects_one_active_terminal_before_drive() {
        let mut kernel = crate::ProcessKernel::new();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = generation(&kernel, &pid);
        let mut store = HostAttachmentStore::new(kernel.state().identity_domain().clone());
        let order = Arc::new(Mutex::new(Vec::new()));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let gate = ChildDriveGate::closed();
        let prepared = store.prepare_pending(
            host(pid.clone(), "pending", &order, &exits, &drops, false),
            directory,
            gate.clone(),
        );
        let key = prepared.key();
        store.install_pending(prepared);

        assert!(store.pending_matches(&pid, directory, key, &gate));
        assert!(!store.release(&pid, directory, key, &gate));
        assert!(
            !kernel
                .with_resident_ops(|residents| {
                    store.drive_with(drive_through(residents), |_, _, _| {})
                })
                .0
        );
        store.mark_active_gated(&pid, key, &gate);
        assert!(
            !kernel
                .with_resident_ops(|residents| {
                    store.drive_with(drive_through(residents), |_, _, _| {})
                })
                .0
        );
        gate.release();
        assert!(store.release(&pid, directory, key, &gate));
        assert!(
            kernel
                .with_resident_ops(|residents| {
                    store.drive_with(drive_through(residents), |_, _, _| {})
                })
                .0
        );
        assert_eq!(*order.lock().expect("drive order lock"), vec!["pending"]);
    }

    #[test]
    fn active_hosts_drive_in_insertion_order() {
        let mut kernel = crate::ProcessKernel::new();
        let first = kernel.spawn_resident(SpawnOpts::default());
        let second = kernel.spawn_resident(SpawnOpts::default());
        let first_generation = generation(&kernel, &first);
        let second_generation = generation(&kernel, &second);
        let mut store = HostAttachmentStore::new(kernel.state().identity_domain().clone());
        let order = Arc::new(Mutex::new(Vec::new()));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        install_active(
            &mut store,
            host(first, "first", &order, &exits, &drops, false),
            first_generation,
        );
        install_active(
            &mut store,
            host(second, "second", &order, &exits, &drops, false),
            second_generation,
        );

        let (progressed, fatal) = kernel.with_resident_ops(|residents| {
            store.drive_with(drive_through(residents), |_, _, _| {})
        });
        assert!(progressed);
        assert!(fatal.is_empty());
        assert_eq!(
            *order.lock().expect("drive order lock"),
            vec!["first", "second"]
        );
    }

    #[test]
    fn duplicate_attachment_is_rejected_without_replacing_the_owner() {
        let mut kernel = crate::ProcessKernel::new();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = generation(&kernel, &pid);
        let mut store = HostAttachmentStore::new(kernel.state().identity_domain().clone());
        let order = Arc::new(Mutex::new(Vec::new()));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        install_active(
            &mut store,
            host(pid.clone(), "first", &order, &exits, &drops, false),
            directory,
        );

        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            install_active(
                &mut store,
                host(pid, "second", &order, &exits, &drops, false),
                directory,
            );
        }));
        assert!(rejected.is_err());
        assert_eq!(store.pids().count(), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_terminal_take_detaches_a_live_host_and_a_deferred_tombstone_exactly_once() {
        let mut kernel = crate::ProcessKernel::new();
        let live_pid = kernel.spawn_resident(SpawnOpts::default());
        let deferred_pid = kernel.spawn_resident(SpawnOpts::default());
        let live_generation = generation(&kernel, &live_pid);
        let deferred_generation = generation(&kernel, &deferred_pid);
        let mut store = HostAttachmentStore::new(kernel.state().identity_domain().clone());
        let order = Arc::new(Mutex::new(Vec::new()));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let live_key = install_active(
            &mut store,
            host(live_pid.clone(), "live", &order, &exits, &drops, false),
            live_generation,
        );
        let deferred_key = install_active(
            &mut store,
            host(
                deferred_pid.clone(),
                "deferred",
                &order,
                &exits,
                &drops,
                true,
            ),
            deferred_generation,
        );

        // A live host is detached without its terminal callback: the composite
        // resident close owns both the callback order and the destruction.
        assert!(store.exact_terminal_matches(&live_pid, live_generation, live_key));
        assert!(
            store
                .exact_deferred_reason(&live_pid, live_generation, live_key)
                .is_none()
        );
        let detached = store
            .take_exact_terminal(&live_pid, live_generation, live_key)
            .expect("the installed live host is the exact terminal");
        assert!(matches!(detached, DetachedHostAttachment::Live(_)));
        assert_eq!(exits.load(Ordering::SeqCst), 0);
        assert!(detached.drop_contained().is_ok());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(!store.exact_terminal_matches(&live_pid, live_generation, live_key));
        assert!(
            store
                .take_exact_terminal(&live_pid, live_generation, live_key)
                .is_none(),
            "a detached terminal cannot be taken twice"
        );

        // A deferred tombstone keeps the exact begin-time reason and destroys
        // nothing further: its payload is already gone.
        let normal = Term::atom(erly_symbols::Atom::known("normal"));
        let prepared = store
            .prepare_terminal_attachment(&deferred_pid, deferred_generation, deferred_key)
            .expect("the deferred host has an exact live terminal");
        assert_eq!(
            store.select_terminal_exit(&prepared, normal.clone(), false, || {}),
            Ok(HostTerminalSelection::Deferred)
        );
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        assert_eq!(
            store.exact_deferred_reason(&deferred_pid, deferred_generation, deferred_key),
            Some(normal)
        );
        let detached = store
            .take_exact_terminal(&deferred_pid, deferred_generation, deferred_key)
            .expect("the deferred tombstone is the exact terminal");
        assert!(matches!(
            detached,
            DetachedHostAttachment::DeferredTombstone { .. }
        ));
        assert!(detached.drop_contained().is_ok());
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert!(store.is_empty());
    }

    #[test]
    fn a_terminal_take_rejects_a_stale_directory_generation() {
        let mut kernel = crate::ProcessKernel::new();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = generation(&kernel, &pid);
        let other = kernel.spawn_resident(SpawnOpts::default());
        let stale = generation(&kernel, &other);
        assert_ne!(directory, stale);
        let mut store = HostAttachmentStore::new(kernel.state().identity_domain().clone());
        let order = Arc::new(Mutex::new(Vec::new()));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let key = install_active(
            &mut store,
            host(pid.clone(), "live", &order, &exits, &drops, false),
            directory,
        );

        assert!(!store.exact_terminal_matches(&pid, stale, key));
        assert!(store.take_exact_terminal(&pid, stale, key).is_none());
        assert!(store.exact_terminal_matches(&pid, directory, key));
        assert_eq!(drops.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn deferred_exit_drops_once_and_completion_consumes_only_the_tombstone() {
        let mut kernel = crate::ProcessKernel::new();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = generation(&kernel, &pid);
        let mut store = HostAttachmentStore::new(kernel.state().identity_domain().clone());
        let order = Arc::new(Mutex::new(Vec::new()));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let key = install_active(
            &mut store,
            host(pid.clone(), "deferred", &order, &exits, &drops, true),
            directory,
        );

        let prepared = store
            .prepare_terminal_attachment(&pid, directory, key)
            .expect("the deferred host has an exact live terminal");
        assert_eq!(
            store.select_terminal_exit(
                &prepared,
                Term::atom(erly_symbols::Atom::known("normal")),
                false,
                || {},
            ),
            Ok(HostTerminalSelection::Deferred)
        );
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(store.exact_key_matches(&pid, directory, key));
        let detached = store
            .take_exact_terminal(&pid, directory, key)
            .expect("deferred completion consumes the exact tombstone");
        assert!(detached.drop_contained().is_ok());
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(!store.exact_key_matches(&pid, directory, key));
    }

    #[test]
    fn immediate_exit_consumes_host_and_key_once() {
        let mut kernel = crate::ProcessKernel::new();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let directory = generation(&kernel, &pid);
        let mut store = HostAttachmentStore::new(kernel.state().identity_domain().clone());
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let key = install_active(
            &mut store,
            host(
                pid.clone(),
                "immediate",
                &Arc::new(Mutex::new(Vec::new())),
                &exits,
                &drops,
                false,
            ),
            directory,
        );

        let prepared = store
            .prepare_terminal_attachment(&pid, directory, key)
            .expect("the immediate host has an exact live terminal");
        assert_eq!(
            store.select_terminal_exit(
                &prepared,
                Term::atom(erly_symbols::Atom::known("normal")),
                false,
                || {},
            ),
            Ok(HostTerminalSelection::Immediate)
        );
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        let detached = store
            .take_exact_terminal(&pid, directory, key)
            .expect("immediate completion consumes the exact payload");
        assert!(detached.drop_contained().is_ok());
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(!store.exact_key_matches(&pid, directory, key));
    }

    #[test]
    fn dropping_store_drops_each_live_host_once() {
        let drops = Arc::new(AtomicUsize::new(0));
        {
            let mut kernel = crate::ProcessKernel::new();
            let pid = kernel.spawn_resident(SpawnOpts::default());
            let directory = generation(&kernel, &pid);
            let mut store = HostAttachmentStore::new(kernel.state().identity_domain().clone());
            install_active(
                &mut store,
                host(
                    pid,
                    "drop",
                    &Arc::new(Mutex::new(Vec::new())),
                    &Arc::new(AtomicUsize::new(0)),
                    &drops,
                    false,
                ),
                directory,
            );
        }
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    impl HostAttachmentStore {
        fn identity_domain(&self) -> &VmIdentityDomain {
            &self.identity_domain
        }
    }
}

#[cfg(all(test, feature = "beam", feature = "term-heap-kernel-migration"))]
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

        fn drive(&mut self, _residents: &mut dreamvm_process::ResidentOps<'_>) -> DriveOutcome {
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
        store: HostAttachmentStore,
        pid: Pid,
        key: HostAttachmentKey,
        directory: DirectoryGeneration,
        reply_ref: dreamvm_term::Ref,
        tracer: Pid,
        recipe: ResidentSeqTraceReceiveRecipe,
        pending_message: Arc<AtomicBool>,
        callbacks: Arc<AtomicUsize>,
    }

    fn fixture() -> Fixture {
        let mut kernel = crate::ProcessKernel::new();
        let pid = kernel.spawn_resident(SpawnOpts::default());
        let tracer = kernel.spawn_resident(SpawnOpts::default());
        let reply_ref = kernel.state().mint_ref();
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
            store,
            pid,
            key,
            directory,
            reply_ref,
            tracer,
            recipe,
            pending_message,
            callbacks: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn drive_outcome() -> DriveOutcome {
        DriveOutcome {
            messages: 1,
            receive_trace: None,
            stop: SelectedRustProcessDriveStop::MessageDispatched,
        }
    }

    #[test]
    fn pending_send_retry_blocks_callback_and_retains_the_exact_head() {
        let Fixture {
            mut store,
            pid,
            key,
            directory,
            reply_ref,
            callbacks,
            ..
        } = fixture();
        let reply = dreamvm_messaging::ReplyTo::from_selected_parts(
            pid.clone(),
            reply_ref,
            OwnedTerm::portable_atom(erly_symbols::Atom::known("reply_tag")),
            false,
        );
        let (target, source) = reply
            .into_unscoped_node_reply_source(17_i64)
            .expect("the unscoped reply retains one semantic source");
        store
            .install_selected_send(
                &pid,
                directory,
                PendingSelectedRustHostSend::unprepared_reply(target, source),
            )
            .expect("the exact active attachment accepts one send head");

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
            .expect("a retry restores the exact head");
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
            .expect("the active host accepts one semantic send head");

        let (taken_pid, taken_directory, taken_key, pending) = store
            .take_selected_send()
            .expect("one attempt withdraws the semantic source");
        assert_eq!(taken_pid, pid);
        assert_eq!(taken_directory, directory);
        assert_eq!(taken_key, key);
        assert!(!store.selected_send_pending());
        store
            .restore_selected_send(&taken_pid, taken_directory, taken_key, pending)
            .expect("recoverable pressure restores the exact semantic head");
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
            mut store,
            pid,
            directory,
            tracer,
            recipe,
            ..
        } = fixture();
        let authority = store
            .exact_active_root_authority(&pid, directory)
            .expect("the exact active attachment lends its root authority");
        assert!(!authority.receive_trace_pending());
        drop(authority);

        store.install_pending_receive_recipe_for_test(&pid, tracer, recipe);
        let authority = store
            .exact_active_root_authority(&pid, directory)
            .expect("the trace-gated attachment remains the exact active owner");
        assert!(authority.receive_trace_pending());
    }

    #[test]
    fn trace_blocked_exit_becomes_ready_without_dispatching_callback() {
        let Fixture {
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
