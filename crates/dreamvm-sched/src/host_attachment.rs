//! Scheduler-local ownership for opaque Rust process hosts.

use std::time::{Duration, Instant};

use dreamvm_process::{DirectoryGeneration, ExitReason};
use dreamvm_rust_process::{DriveOutcome, DriveRustProcess, ExitDisposition};
use dreamvm_term::{Pid, Term, VmIdentityDomain};

use crate::spawn_child::ChildDriveGate;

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
/// typed prevents the later ResidentStore switch from conflating directory and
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
    #[allow(dead_code)]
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
    /// The host selected a deferred exit and has already been dropped. The
    /// exact key remains until the FIFO completion closes the process.
    Closing,
}

impl HostAttachmentPhase {
    fn host(&self) -> Option<&dyn DriveRustProcess> {
        match self {
            Self::Pending { host, .. } | Self::ActiveGated { host, .. } | Self::Active(host) => {
                Some(host.as_ref())
            }
            Self::Closing => None,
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
    host: Box<dyn DriveRustProcess>,
    gate: ChildDriveGate,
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
            .all(|entry| matches!(entry.phase, HostAttachmentPhase::Closing))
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
            host,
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

    /// Consume a prepared attachment after PendingSpawn publication.
    ///
    /// `prepare_pending` reserved capacity, so this publication tail does not
    /// grow the store allocation.
    pub(crate) fn install_pending(&mut self, prepared: PreparedHostAttachment) {
        assert!(
            !self.has_resident(prepared.key.resident),
            "a prepared Rust host cannot replace a live attachment"
        );
        self.entries.push(HostAttachmentEntry {
            key: prepared.key,
            pid: prepared.pid,
            phase: HostAttachmentPhase::Pending {
                host: prepared.host,
                gate: prepared.gate,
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

    /// Extract an exact active root attachment whose body never started.
    ///
    /// The caller must clean the resident and its other runtime authority
    /// before dropping the returned host. That ordering keeps a panicking user
    /// destructor from stranding a published resident. No exit callback runs:
    /// there is no execution owner to notify and no deferred completion that
    /// could close the resident later.
    pub(crate) fn take_unstarted_active(
        &mut self,
        pid: &Pid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
    ) -> Option<Box<dyn DriveRustProcess>> {
        if self.key_for(pid, directory) != Some(key) {
            return None;
        }
        let index = self.entries.iter().position(|entry| {
            Self::entry_matches(entry, pid, key)
                && matches!(&entry.phase, HostAttachmentPhase::Active(_))
        })?;
        let entry = self.entries.remove(index);
        match entry.phase {
            HostAttachmentPhase::Active(host) => Some(host),
            _ => unreachable!("the selected unstarted attachment must be active"),
        }
    }

    pub(crate) fn take_unstarted_current(
        &mut self,
        pid: &Pid,
        directory: DirectoryGeneration,
    ) -> Option<Box<dyn DriveRustProcess>> {
        let key = self.key_for(pid, directory)?;
        self.take_unstarted_active(pid, directory, key)
    }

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
                    HostAttachmentPhase::Active(_) | HostAttachmentPhase::Closing => false,
                }
        })
    }

    /// Publish the attachment's execution phase after process activation.
    ///
    /// The caller prevalidates the exact key and publishes the process-table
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
        let phase = std::mem::replace(&mut entry.phase, HostAttachmentPhase::Closing);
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
        let phase = std::mem::replace(&mut entry.phase, HostAttachmentPhase::Closing);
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

    /// Select the host's terminal action once and retain only an exact closing
    /// tombstone when its FIFO completion is deferred.
    pub(crate) fn begin_exit(&mut self, pid: &Pid, reason: Term) -> Option<bool> {
        let resident = ResidentKey::from_pid(&self.identity_domain, pid)?;
        let index = self.entries.iter().position(|entry| {
            entry.key.resident == resident && entry.pid == *pid && entry.phase.host().is_some()
        })?;
        let phase = std::mem::replace(&mut self.entries[index].phase, HostAttachmentPhase::Closing);
        let mut host = match phase {
            HostAttachmentPhase::Pending { host, .. }
            | HostAttachmentPhase::ActiveGated { host, .. }
            | HostAttachmentPhase::Active(host) => host,
            HostAttachmentPhase::Closing => unreachable!("host-bearing entry was selected"),
        };
        let deferred = matches!(host.exit(reason), ExitDisposition::Deferred);
        drop(host);
        if !deferred {
            self.entries.remove(index);
        }
        Some(deferred)
    }

    /// Complete an immediate or deferred process exit without selecting the
    /// host terminal twice.
    pub(crate) fn notify_exit(&mut self, pid: &Pid, reason: Term) {
        let Some(resident) = ResidentKey::from_pid(&self.identity_domain, pid) else {
            return;
        };
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.key.resident == resident && entry.pid == *pid)
        else {
            return;
        };
        let phase = std::mem::replace(&mut self.entries[index].phase, HostAttachmentPhase::Closing);
        match phase {
            HostAttachmentPhase::Pending { mut host, .. }
            | HostAttachmentPhase::ActiveGated { mut host, .. }
            | HostAttachmentPhase::Active(mut host) => {
                let _ = host.exit(reason);
            }
            HostAttachmentPhase::Closing => {}
        }
        self.entries.remove(index);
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
        self.entries
            .retain(|entry| !entry.phase.host().is_some_and(DriveRustProcess::is_closed));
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

    /// Bind the fixture's table as the resident scope for one drive pass.
    fn drive_through(
        table: &mut dreamvm_process::ProcessTable,
    ) -> impl FnMut(&Pid, &mut dyn DriveRustProcess) -> Option<DriveOutcome> {
        move |pid, host| {
            let process = table.get(pid)?;
            if process.has_deferred_message_builders() {
                return None;
            }
            let mut residents = dreamvm_process::ResidentOps::bind(table, None);
            Some(host.drive(&mut residents))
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
            .table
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
        let pid = kernel.table.spawn(SpawnOpts::default());
        let directory = generation(&kernel, &pid);
        let other_pid = kernel.table.spawn(SpawnOpts::default());
        let other_directory = generation(&kernel, &other_pid);
        let mut store = HostAttachmentStore::new(kernel.table.identity_domain().clone());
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
        let foreign_pid = foreign.table.spawn(SpawnOpts::default());
        assert!(
            HostAttachmentKey::validated(store.identity_domain(), &foreign_pid, directory)
                .is_none()
        );
    }

    #[test]
    fn pending_gate_selects_one_active_terminal_before_drive() {
        let mut kernel = crate::ProcessKernel::new();
        let pid = kernel.table.spawn(SpawnOpts::default());
        let directory = generation(&kernel, &pid);
        let mut store = HostAttachmentStore::new(kernel.table.identity_domain().clone());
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
            !store
                .drive_with(drive_through(&mut kernel.table), |_, _, _| {})
                .0
        );
        store.mark_active_gated(&pid, key, &gate);
        assert!(
            !store
                .drive_with(drive_through(&mut kernel.table), |_, _, _| {})
                .0
        );
        gate.release();
        assert!(store.release(&pid, directory, key, &gate));
        assert!(
            store
                .drive_with(drive_through(&mut kernel.table), |_, _, _| {})
                .0
        );
        assert_eq!(*order.lock().expect("drive order lock"), vec!["pending"]);
    }

    #[test]
    fn active_hosts_drive_in_insertion_order() {
        let mut kernel = crate::ProcessKernel::new();
        let first = kernel.table.spawn(SpawnOpts::default());
        let second = kernel.table.spawn(SpawnOpts::default());
        let first_generation = generation(&kernel, &first);
        let second_generation = generation(&kernel, &second);
        let mut store = HostAttachmentStore::new(kernel.table.identity_domain().clone());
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

        let (progressed, fatal) = store.drive_with(drive_through(&mut kernel.table), |_, _, _| {});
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
        let pid = kernel.table.spawn(SpawnOpts::default());
        let directory = generation(&kernel, &pid);
        let mut store = HostAttachmentStore::new(kernel.table.identity_domain().clone());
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
    fn deferred_exit_drops_once_and_completion_consumes_only_the_tombstone() {
        let mut kernel = crate::ProcessKernel::new();
        let pid = kernel.table.spawn(SpawnOpts::default());
        let directory = generation(&kernel, &pid);
        let mut store = HostAttachmentStore::new(kernel.table.identity_domain().clone());
        let order = Arc::new(Mutex::new(Vec::new()));
        let exits = Arc::new(AtomicUsize::new(0));
        let drops = Arc::new(AtomicUsize::new(0));
        let key = install_active(
            &mut store,
            host(pid.clone(), "deferred", &order, &exits, &drops, true),
            directory,
        );

        assert_eq!(
            store.begin_exit(&pid, Term::atom(erly_symbols::Atom::known("normal"))),
            Some(true)
        );
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(store.exact_key_matches(&pid, directory, key));
        assert!(store.is_empty());
        store.notify_exit(&pid, Term::atom(erly_symbols::Atom::known("normal")));
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(!store.exact_key_matches(&pid, directory, key));
    }

    #[test]
    fn immediate_exit_consumes_host_and_key_once() {
        let mut kernel = crate::ProcessKernel::new();
        let pid = kernel.table.spawn(SpawnOpts::default());
        let directory = generation(&kernel, &pid);
        let mut store = HostAttachmentStore::new(kernel.table.identity_domain().clone());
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

        assert_eq!(
            store.begin_exit(&pid, Term::atom(erly_symbols::Atom::known("normal"))),
            Some(false)
        );
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert!(!store.exact_key_matches(&pid, directory, key));
        store.notify_exit(&pid, Term::atom(erly_symbols::Atom::known("normal")));
        assert_eq!(exits.load(Ordering::SeqCst), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dropping_store_drops_each_live_host_once() {
        let drops = Arc::new(AtomicUsize::new(0));
        {
            let mut kernel = crate::ProcessKernel::new();
            let pid = kernel.table.spawn(SpawnOpts::default());
            let directory = generation(&kernel, &pid);
            let mut store = HostAttachmentStore::new(kernel.table.identity_domain().clone());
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
