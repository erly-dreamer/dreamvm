//! Scheduler-local ownership for opaque Rust process hosts.

use std::time::{Duration, Instant};

use dreamvm_process::{DirectoryGeneration, ExitReason};
use dreamvm_rust_process::{DriveOutcome, DriveRustProcess, ExitDisposition};
use dreamvm_term::{Pid, Term, VmIdentityDomain};

#[cfg(feature = "term-heap-kernel-migration")]
type HostStoredExitReason = dreamvm_term::OwnedTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
type HostStoredExitReason = Term;

use crate::spawn_child::ChildDriveGate;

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

    #[cfg(feature = "beam")]
    pub(crate) fn contains(&self, pid: &Pid) -> bool {
        let Some(resident) = ResidentKey::from_pid(&self.identity_domain, pid) else {
            return false;
        };
        self.entries.iter().any(|entry| {
            entry.key.resident == resident && entry.pid == *pid && entry.phase.host().is_some()
        })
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
    /// `BeginHostedExit` is emitted by the drive task itself, so invoking
    /// `DriveRustProcess::exit` here would select the same terminal twice. The
    /// exact host payload remains installed for the later composite close.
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
}

#[cfg(test)]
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
