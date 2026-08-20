//! Scheduler-local resident ownership and run membership.
//!
//! This module is the one physical owner of scheduler-resident process bodies.
//! A stable indexed arena keeps one boxed body at one generation-stamped slot;
//! intrusive FIFO lanes make run membership exhaustive instead of mirroring it
//! in a second set. A [`RunLease`] extracts the body while borrowing the whole
//! store, so callbacks may rehash the index or touch peers without retaining a
//! map-entry borrow. An armed lease restores its body as `RecoveryPending` on
//! unwind. The scheduler owner alone selects the later disposition.

#[cfg(test)]
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;
use std::thread::ThreadId;

use dreamvm_process::{
    DirectoryGeneration, PidDirectory, PidMigrationError, PidRouteRelation, Process,
    ProcessPriority, ProcessStatus, ResidentCloseClaim, ResolvedPidRoute, ResolvedPidRouteState,
    RouteEpoch, RuntimePidPublication, RuntimeResidentCandidate, RuntimeResidentPhase,
};
use dreamvm_process::{ProcessState, SpawnOpts};
#[cfg(feature = "beam")]
use dreamvm_process::{SpawnIntent, SpawnLimitError};
use dreamvm_term::{OffHeapTerm, Pid, Ref as DreamRef, VmIdentityDomain};

#[cfg(feature = "beam")]
use crate::Task;
use crate::host_attachment::HostAttachmentKey;
use crate::spawn_child::{ChildDriveGate, ExactChildCleanup, StartupTerminalSelection};
#[cfg(feature = "beam")]
use dreamvm_fiber::FiberFuture;

const RESCHEDULE_LOW: u8 = 8;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct SlotId(u32);

impl SlotId {
    const NONE: Self = Self(u32::MAX);

    fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Default)]
struct ResidentHasher(u64);

impl Hasher for ResidentHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut value = 0_u64;
        for (shift, byte) in bytes.iter().copied().take(8).enumerate() {
            value |= u64::from(byte) << (shift * 8);
        }
        self.0 = value;
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = value;
    }
}

type ResidentIndex = HashMap<ResidentKey, SlotId, BuildHasherDefault<ResidentHasher>>;

/// Private packed coordinate inside one validated VM domain.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ResidentKey(u64);

impl ResidentKey {
    fn from_pid(domain: &VmIdentityDomain, pid: &Pid) -> Option<Self> {
        let (id, serial) = pid.local_parts(domain)?;
        Some(Self(u64::from(id) | (u64::from(serial) << 32)))
    }

    fn from_local_key(
        domain: &VmIdentityDomain,
        key: &dreamvm_process::LocalPidKey,
    ) -> Option<Self> {
        let (id, serial) = key.local_parts(domain)?;
        Some(Self(u64::from(id) | (u64::from(serial) << 32)))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SlotGeneration(u32);

impl SlotGeneration {
    const INITIAL: Self = Self(1);

    fn checked_next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LeaseGeneration(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ResidentGeneration(u64);

impl ResidentGeneration {
    const INITIAL: Self = Self(1);

    fn checked_next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QueueLane {
    Max,
    High,
    Normal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum QueuePriority {
    Max,
    High,
    Normal,
    Low,
}

impl QueueLane {
    const fn index(self) -> usize {
        match self {
            Self::Max => 0,
            Self::High => 1,
            Self::Normal => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct QueueGap {
    lane: QueueLane,
    schedule_count: u8,
    prev: SlotId,
    next: SlotId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LeaseOrigin {
    Parked,
    Queued(QueueGap),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Membership {
    Parked,
    Queued(QueueGap),
    Leased {
        lease: LeaseGeneration,
        origin: LeaseOrigin,
    },
    Closing {
        lease: LeaseGeneration,
        origin: LeaseOrigin,
    },
    Vacant {
        free_next: SlotId,
    },
    RecoveryPending {
        lease: LeaseGeneration,
        origin: LeaseOrigin,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RecoveryMarker {
    address: ResidentAddress,
    lease: LeaseGeneration,
    origin: LeaseOrigin,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Lane {
    head: SlotId,
    tail: SlotId,
}

impl Lane {
    const EMPTY: Self = Self {
        head: SlotId::NONE,
        tail: SlotId::NONE,
    };
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct FiberAttachmentGeneration(u64);

impl FiberAttachmentGeneration {
    pub(crate) const INITIAL: Self = Self(1);

    pub(crate) fn checked_next(self) -> Option<Self> {
        self.0.checked_add(1).map(Self)
    }
}

/// Exact association with one scheduler-thread-affine fiber payload.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct FiberAttachmentKey {
    resident: ResidentKey,
    directory: DirectoryGeneration,
    attachment: FiberAttachmentGeneration,
}

impl FiberAttachmentKey {
    pub(crate) fn validated(
        identity_domain: &VmIdentityDomain,
        pid: &Pid,
        directory: DirectoryGeneration,
        attachment: FiberAttachmentGeneration,
    ) -> Option<Self> {
        if attachment.0 == 0 {
            return None;
        }
        Some(Self {
            resident: ResidentKey::from_pid(identity_domain, pid)?,
            directory,
            attachment,
        })
    }

    pub(crate) const fn directory_generation(self) -> DirectoryGeneration {
        self.directory
    }

    pub(crate) const fn attachment_generation(self) -> FiberAttachmentGeneration {
        self.attachment
    }

    pub(crate) fn matches(
        self,
        identity_domain: &VmIdentityDomain,
        pid: &Pid,
        directory: DirectoryGeneration,
    ) -> bool {
        Self::validated(identity_domain, pid, directory, self.attachment) == Some(self)
    }
}

/// Exact parked native parent while BEAM is the sole active execution mode.
pub(crate) enum ParkedAttachment {
    RustHost(HostAttachmentKey),
    Fiber(FiberAttachmentKey),
}

/// Post-seat construction authority before one execution owner activates.
pub(crate) enum PendingPlan {
    #[cfg(feature = "beam")]
    Beam(SpawnIntent),
    #[cfg(feature = "beam")]
    BeamFiber {
        fiber: Option<FiberFuture>,
        drive_gate: Option<ChildDriveGate>,
        cleanup: Option<ExactChildCleanup>,
    },
    RustHost {
        attachment: HostAttachmentKey,
        drive_gate: Option<ChildDriveGate>,
        cleanup: Option<ExactChildCleanup>,
    },
    Fiber {
        attachment: FiberAttachmentKey,
        drive_gate: Option<ChildDriveGate>,
        cleanup: Option<ExactChildCleanup>,
    },
}

/// One active execution owner for a resident.
pub(crate) enum ActiveExecution {
    Taskless,
    #[cfg(feature = "beam")]
    Beam {
        execution: Box<Task<crate::LatencyPolicy>>,
        parked_parent: Option<ParkedAttachment>,
    },
    RustHost(HostAttachmentKey),
    Fiber(FiberAttachmentKey),
}

/// Exhaustive pending or active execution association.
pub(crate) enum ResidentExecution {
    PendingSpawn(PendingPlan),
    Active(ActiveExecution),
}

/// Exhaustive execution classification returned by a typed lease projection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResidentExecutionKind {
    PendingSpawn,
    Taskless,
    Beam,
    RustHost,
    Fiber,
}

impl ResidentExecution {
    fn kind(&self) -> ResidentExecutionKind {
        match self {
            Self::PendingSpawn(_) => ResidentExecutionKind::PendingSpawn,
            Self::Active(ActiveExecution::Taskless) => ResidentExecutionKind::Taskless,
            #[cfg(feature = "beam")]
            Self::Active(ActiveExecution::Beam { .. }) => ResidentExecutionKind::Beam,
            Self::Active(ActiveExecution::RustHost(_)) => ResidentExecutionKind::RustHost,
            Self::Active(ActiveExecution::Fiber(_)) => ResidentExecutionKind::Fiber,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResidentTerminalAttachment {
    None,
    RustHost(HostAttachmentKey),
    Fiber(FiberAttachmentKey),
}

impl ResidentExecution {
    // Only the BEAM build distinguishes a fiber by its process flag; the
    // native build answers from the execution union alone.
    #[cfg_attr(not(feature = "beam"), allow(unused_variables))]
    fn startup_child_kind(
        &self,
        process: &Process,
    ) -> Option<crate::spawn_child::ChildExecutionKind> {
        match self {
            Self::PendingSpawn(PendingPlan::RustHost { attachment, .. })
            | Self::Active(ActiveExecution::RustHost(attachment)) => Some(
                crate::spawn_child::ChildExecutionKind::RustHost(*attachment),
            ),
            #[cfg(feature = "beam")]
            Self::PendingSpawn(PendingPlan::BeamFiber { .. }) => {
                Some(crate::spawn_child::ChildExecutionKind::BeamFiber)
            }
            #[cfg(feature = "beam")]
            Self::Active(ActiveExecution::Beam { .. }) if process.flags.is_fiber => {
                Some(crate::spawn_child::ChildExecutionKind::BeamFiber)
            }
            #[cfg(not(feature = "beam"))]
            Self::PendingSpawn(PendingPlan::Fiber { .. })
            | Self::Active(ActiveExecution::Fiber(_)) => {
                Some(crate::spawn_child::ChildExecutionKind::NativeFiber)
            }
            _ => None,
        }
    }

    pub(crate) fn terminal_attachment(&self) -> ResidentTerminalAttachment {
        match self {
            #[cfg(feature = "beam")]
            Self::PendingSpawn(PendingPlan::Beam(_) | PendingPlan::BeamFiber { .. }) => {
                ResidentTerminalAttachment::None
            }
            Self::PendingSpawn(PendingPlan::RustHost { attachment, .. })
            | Self::Active(ActiveExecution::RustHost(attachment)) => {
                ResidentTerminalAttachment::RustHost(*attachment)
            }
            Self::PendingSpawn(PendingPlan::Fiber { attachment, .. })
            | Self::Active(ActiveExecution::Fiber(attachment)) => {
                ResidentTerminalAttachment::Fiber(*attachment)
            }
            Self::Active(ActiveExecution::Taskless) => ResidentTerminalAttachment::None,
            #[cfg(feature = "beam")]
            Self::Active(ActiveExecution::Beam { parked_parent, .. }) => match parked_parent {
                None => ResidentTerminalAttachment::None,
                Some(ParkedAttachment::RustHost(key)) => ResidentTerminalAttachment::RustHost(*key),
                Some(ParkedAttachment::Fiber(key)) => ResidentTerminalAttachment::Fiber(*key),
            },
        }
    }

    fn priority(&self, process: &Process) -> QueuePriority {
        Self::priority_value(process.flags.priority)
    }

    fn priority_value(priority: ProcessPriority) -> QueuePriority {
        match priority {
            ProcessPriority::Max => QueuePriority::Max,
            ProcessPriority::High => QueuePriority::High,
            ProcessPriority::Normal => QueuePriority::Normal,
            ProcessPriority::Low => QueuePriority::Low,
        }
    }

    fn attachments_match(
        &self,
        domain: &VmIdentityDomain,
        pid: &Pid,
        directory: DirectoryGeneration,
    ) -> bool {
        let host = |key: HostAttachmentKey| key.matches(domain, pid, directory);
        let fiber = |key: FiberAttachmentKey| key.matches(domain, pid, directory);
        match self {
            #[cfg(feature = "beam")]
            Self::PendingSpawn(PendingPlan::Beam(_) | PendingPlan::BeamFiber { .. }) => true,
            Self::PendingSpawn(PendingPlan::RustHost { attachment, .. })
            | Self::Active(ActiveExecution::RustHost(attachment)) => host(*attachment),
            Self::PendingSpawn(PendingPlan::Fiber { attachment, .. })
            | Self::Active(ActiveExecution::Fiber(attachment)) => fiber(*attachment),
            Self::Active(ActiveExecution::Taskless) => true,
            #[cfg(feature = "beam")]
            Self::Active(ActiveExecution::Beam { parked_parent, .. }) => {
                parked_parent.as_ref().is_none_or(|parent| match parent {
                    ParkedAttachment::RustHost(key) => host(*key),
                    ParkedAttachment::Fiber(key) => fiber(*key),
                })
            }
        }
    }

    fn has_external_attachment(&self) -> bool {
        match self {
            #[cfg(feature = "beam")]
            Self::PendingSpawn(PendingPlan::Beam(_) | PendingPlan::BeamFiber { .. }) => false,
            Self::PendingSpawn(PendingPlan::RustHost { .. } | PendingPlan::Fiber { .. }) => true,
            Self::Active(ActiveExecution::Taskless) => false,
            #[cfg(feature = "beam")]
            Self::Active(ActiveExecution::Beam { parked_parent, .. }) => parked_parent.is_some(),
            Self::Active(ActiveExecution::RustHost(_) | ActiveExecution::Fiber(_)) => true,
        }
    }

    fn accepts_admission(
        &self,
        phase: RuntimeResidentPhase,
        membership: InitialMembership,
    ) -> bool {
        match (phase, self, membership) {
            (
                RuntimeResidentPhase::PendingSpawn,
                Self::PendingSpawn(_),
                InitialMembership::Parked,
            ) => true,
            (
                RuntimeResidentPhase::Active,
                Self::Active(ActiveExecution::Taskless)
                | Self::Active(ActiveExecution::RustHost(_))
                | Self::Active(ActiveExecution::Fiber(_)),
                InitialMembership::Parked,
            ) => true,
            #[cfg(feature = "beam")]
            (
                RuntimeResidentPhase::Active,
                Self::Active(ActiveExecution::Beam { .. }),
                InitialMembership::Queued,
            ) => true,
            _ => false,
        }
    }
}

/// Complete resident payload owned by one stable slot.
pub(crate) struct ResidentBody {
    #[cfg(test)]
    terminal_status_drop_probe: Option<Arc<std::sync::atomic::AtomicBool>>,
    #[cfg(test)]
    drop_probe: Option<ResidentDropProbe>,
    /// Execution and every detached root precede `process` so terminal drop
    /// retires tasks and attachment associations before their heap owner.
    pub(crate) execution: ResidentExecution,
    /// Monitor tags move with their owning resident. Keeping these tags in a
    /// scheduler-global map made the previous split-record migration lose
    /// resident-owned detached terms.
    pub(crate) monitor_tags: HashMap<DreamRef, OffHeapTerm>,
    /// Exact startup terminal after PendingSpawn activation and before ready.
    pub(crate) startup_cleanup: Option<ExactChildCleanup>,
    pub(crate) startup_drive_gate: Option<ChildDriveGate>,
    pending_self_gc: bool,
    pending_self_system_task: bool,
    pending_self_signal_drain: bool,
    /// The heap-owning process is deliberately the final dropped field.
    pub(crate) process: Process,
}

/// Owned process-exit facts captured while the exact resident lease is armed.
///
/// The snapshot is scheduler-private because it joins concrete resident body
/// state with later cross-resident emissions. Nothing in the process layer can
/// use it to recover a resident body or publish lifecycle state.
pub(crate) struct ResidentExitEffects {
    pub(crate) links: Vec<Pid>,
    pub(crate) monitors_in: Vec<(DreamRef, Pid, Option<dreamvm_term::AtomIndex>)>,
    pub(crate) monitors_out: Vec<(DreamRef, dreamvm_process::OutgoingMonitorTarget)>,
    pub(crate) suspended_by: Vec<Pid>,
    pub(crate) suspending_local: Vec<Pid>,
    pub(crate) suspending_remote: Vec<Pid>,
    pub(crate) pending_introspect: Vec<dreamvm_process::PendingIntrospect>,
    pub(crate) failed_system_tasks: Vec<(Pid, dreamvm_term::Term, &'static str)>,
    pub(crate) failed_system_signals: Vec<dreamvm_process::Signal>,
    pub(crate) post_fatal_relationships: Vec<dreamvm_process::Signal>,
    pub(crate) receive_timer: Option<DreamRef>,
    pub(crate) fiber_wake_timer: Option<DreamRef>,
    pub(crate) exit_seq_token: Option<dreamvm_process::SeqTraceToken>,
}

/// Allocation-complete buffers for one exact resident exit snapshot.
pub(crate) struct PreparedResidentExitEffects {
    effects: ResidentExitEffects,
}

#[cfg(test)]
struct ResidentDropProbe;

#[cfg(test)]
impl Drop for ResidentDropProbe {
    fn drop(&mut self) {
        panic!("injected resident-body destructor panic");
    }
}

impl ResidentBody {
    pub(crate) fn new(process: Process, mut execution: ResidentExecution) -> Box<Self> {
        let (startup_cleanup, startup_drive_gate) = match &mut execution {
            #[cfg(feature = "beam")]
            ResidentExecution::PendingSpawn(PendingPlan::BeamFiber {
                cleanup,
                drive_gate,
                ..
            })
            | ResidentExecution::PendingSpawn(PendingPlan::RustHost {
                cleanup,
                drive_gate,
                ..
            })
            | ResidentExecution::PendingSpawn(PendingPlan::Fiber {
                cleanup,
                drive_gate,
                ..
            }) => (cleanup.take(), drive_gate.take()),
            #[cfg(not(feature = "beam"))]
            ResidentExecution::PendingSpawn(PendingPlan::RustHost {
                cleanup,
                drive_gate,
                ..
            })
            | ResidentExecution::PendingSpawn(PendingPlan::Fiber {
                cleanup,
                drive_gate,
                ..
            }) => (cleanup.take(), drive_gate.take()),
            _ => (None, None),
        };
        if startup_cleanup.is_some() {
            debug_assert_eq!(process.status, ProcessStatus::Created);
        }
        Box::new(Self {
            #[cfg(test)]
            terminal_status_drop_probe: None,
            #[cfg(test)]
            drop_probe: None,
            execution,
            monitor_tags: HashMap::new(),
            startup_cleanup,
            startup_drive_gate,
            pending_self_gc: false,
            pending_self_system_task: false,
            pending_self_signal_drain: false,
            process,
        })
    }

    /// Require terminal destruction to observe `Exited` before dropping any
    /// resident-owned field.
    #[cfg(test)]
    pub(crate) fn install_terminal_status_drop_probe(
        &mut self,
        observed: Arc<std::sync::atomic::AtomicBool>,
    ) {
        assert!(
            self.terminal_status_drop_probe.replace(observed).is_none(),
            "one resident body carries at most one terminal status probe"
        );
    }

    #[cfg(test)]
    pub(crate) fn install_terminal_body_drop_panic(&mut self) {
        assert!(
            self.drop_probe.replace(ResidentDropProbe).is_none(),
            "one resident body carries at most one terminal drop probe"
        );
    }
}

struct ResidentSlot {
    key: ResidentKey,
    directory_generation: Option<DirectoryGeneration>,
    route_epoch: Option<RouteEpoch>,
    resident_generation: ResidentGeneration,
    body: Option<Box<ResidentBody>>,
    membership: Membership,
    slot_generation: SlotGeneration,
}

impl ResidentSlot {
    fn vacant(next: SlotId) -> Self {
        Self {
            key: ResidentKey(0),
            directory_generation: None,
            route_epoch: None,
            resident_generation: ResidentGeneration::INITIAL,
            body: None,
            membership: Membership::Vacant { free_next: next },
            slot_generation: SlotGeneration::INITIAL,
        }
    }
}

#[derive(Debug)]
pub(crate) enum ResidentSeatError {
    ForeignPid,
    ProcessIdentity,
    StaleDirectory,
    Route(PidMigrationError),
    Duplicate,
    Allocation,
    Capacity,
    SlotCoordinateExhausted,
    SlotGenerationExhausted,
    ResidentGenerationExhausted,
    LeaseGenerationExhausted,
    AttachmentGenerationExhausted,
    HomeUnclaimed,
    WrongHome,
    RecoveryPending,
    AdmissionMismatch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InitialMembership {
    Parked,
    Queued,
}

/// Explicit peer disposition selected while the current lease stays active.
pub(crate) enum PeerDisposition {
    Restore,
    Parked,
    Queued {
        front: bool,
    },
    #[cfg(test)]
    Close,
}

/// Exact resident identity returned by one completed seat.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ResidentAddress {
    key: ResidentKey,
    directory: DirectoryGeneration,
    route: Option<RouteEpoch>,
    resident: ResidentGeneration,
    slot: SlotId,
    slot_generation: SlotGeneration,
}

impl ResidentAddress {
    pub(crate) const fn directory_generation(self) -> DirectoryGeneration {
        self.directory
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DequeuePlan {
    address: ResidentAddress,
    rotations: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct EnqueuePlan {
    lane: QueueLane,
    schedule_count: u8,
    front: bool,
    endpoint: SlotId,
}

/// Exact resident-coupled pending-work discovery owner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PendingResidentKind {
    Spawn,
    Introspect,
    Trap,
}

#[derive(Clone, Copy)]
pub(crate) struct PreparedPendingResident {
    address: ResidentAddress,
    kind: PendingResidentKind,
    insert: bool,
}

#[derive(Default)]
struct PendingResidentIndex {
    order: Vec<ResidentAddress>,
    members: HashSet<SlotId>,
}

impl PendingResidentIndex {
    fn prepare_insert(&mut self, slot: SlotId) -> Result<bool, ResidentSeatError> {
        if self.members.contains(&slot) {
            return Ok(false);
        }
        self.order
            .try_reserve(1)
            .map_err(|_| ResidentSeatError::Allocation)?;
        self.members
            .try_reserve(1)
            .map_err(|_| ResidentSeatError::Allocation)?;
        Ok(true)
    }

    fn insert_prepared(&mut self, address: ResidentAddress) {
        let _ = self.members.insert(address.slot);
        self.order.push(address);
    }

    fn remove(&mut self, slot: SlotId) {
        if self.members.remove(&slot) {
            self.order.retain(|address| address.slot != slot);
        }
    }

    fn take(&mut self) -> Vec<ResidentAddress> {
        self.members.clear();
        std::mem::take(&mut self.order)
    }
}

/// Capacity-complete, generation-validated insertion borrow for one resident.
pub(crate) struct PreparedResidentSeat<'store> {
    store: &'store mut ResidentStore,
    pid: Pid,
    address: ResidentAddress,
    next_slot_generation: SlotGeneration,
    limited: bool,
}

/// Capacity-complete private runtime admission bound to its PID publication.
///
/// This token owns the opaque process candidate, so the private reservation
/// cannot disappear while a reusable resident seat survives. The publication
/// borrow ends when installation returns the armed rollback guard.
pub(crate) struct PreparedRuntimeResidentSeat<'store, 'publication> {
    seat: PreparedResidentSeat<'store>,
    candidate: RuntimeResidentCandidate,
    publication: &'publication RuntimePidPublication,
    execution: ResidentExecution,
    membership: InitialMembership,
    enqueue: Option<EnqueuePlan>,
    pending_spawn: bool,
}

/// One installed but not yet directory-visible resident.
///
/// Drop removes the exact private slot, lane, pending, and limited membership.
/// The caller declares the matching publication before this guard, so rollback
/// completes before the private directory cell and `+P` reservation retire.
#[must_use = "a private resident seat must publish its PID or roll back"]
pub(crate) struct CommittedResidentSeat<'store> {
    store: Option<&'store mut ResidentStore>,
    address: ResidentAddress,
    prior_slot: Option<ResidentSlot>,
    prior_free_head: SlotId,
    prior_resident_generation: ResidentGeneration,
}

/// Armed resident half of one SchedulerSet initial-route adoption.
pub(crate) struct CommittedResidentInitialRoute<'store> {
    store: Option<&'store mut ResidentStore>,
    address: ResidentAddress,
}

impl CommittedResidentInitialRoute<'_> {
    pub(crate) fn commit(mut self) {
        self.store = None;
    }
}

impl Drop for CommittedResidentInitialRoute<'_> {
    fn drop(&mut self) {
        let Some(store) = self.store.take() else {
            return;
        };
        let slot = &mut store.arena[self.address.slot.index()];
        if slot.slot_generation == self.address.slot_generation
            && slot.resident_generation == self.address.resident
            && slot.route_epoch == Some(RouteEpoch::INITIAL)
        {
            slot.route_epoch = None;
        }
        for pending in [
            &mut store.pending_spawn,
            &mut store.pending_introspect,
            &mut store.pending_trap,
        ] {
            if pending.members.contains(&self.address.slot)
                && let Some(address) = pending
                    .order
                    .iter_mut()
                    .find(|pending| pending.slot == self.address.slot)
                && address.route == Some(RouteEpoch::INITIAL)
            {
                address.route = None;
            }
        }
    }
}

impl<'store> PreparedRuntimeResidentSeat<'store, '_> {
    /// Install the concrete body through an allocation-free mutation tail.
    pub(crate) fn install(self) -> CommittedResidentSeat<'store> {
        let Self {
            seat,
            candidate,
            publication,
            execution,
            membership: _,
            enqueue,
            pending_spawn,
        } = self;
        let mut process = candidate
            .into_process(publication)
            .expect("a prepared runtime seat retains its exact candidate");
        process.status = match publication.phase() {
            RuntimeResidentPhase::Active => dreamvm_process::ProcessStatus::Runnable,
            RuntimeResidentPhase::PendingSpawn => dreamvm_process::ProcessStatus::Created,
        };
        let body = ResidentBody::new(process, execution);
        let PreparedResidentSeat {
            store,
            pid: _,
            address,
            next_slot_generation,
            limited,
        } = seat;
        let prior_free_head = store.free_head;
        let prior_resident_generation = address.resident;
        let prior_slot = if store.free_head == address.slot {
            let replacement = ResidentSlot::vacant(SlotId::NONE);
            Some(std::mem::replace(
                &mut store.arena[address.slot.index()],
                replacement,
            ))
        } else {
            debug_assert_eq!(address.slot.index(), store.arena.len());
            store.arena.push(ResidentSlot::vacant(SlotId::NONE));
            None
        };
        if let Some(prior) = prior_slot.as_ref() {
            store.free_head = match prior.membership {
                Membership::Vacant { free_next } => free_next,
                _ => unreachable!("a prepared reused slot remains vacant"),
            };
        }
        let slot = &mut store.arena[address.slot.index()];
        slot.key = address.key;
        slot.directory_generation = Some(address.directory);
        slot.route_epoch = address.route;
        slot.resident_generation = address.resident;
        slot.slot_generation = next_slot_generation;
        slot.body = Some(body);
        slot.membership = Membership::Parked;
        let _ = store.index.insert(address.key, address.slot);
        if limited {
            let _ = store.limited_residents.insert(address.slot);
        }
        if pending_spawn {
            store.pending_spawn.insert_prepared(address);
        }
        if let Some(plan) = enqueue {
            store.enqueue_prevalidated(address.slot, plan);
        }
        CommittedResidentSeat {
            store: Some(store),
            address,
            prior_slot,
            prior_free_head,
            prior_resident_generation,
        }
    }
}

impl CommittedResidentSeat<'_> {
    pub(crate) fn address(&self) -> ResidentAddress {
        self.address
    }

    /// Disarm private rollback after the directory publication succeeds.
    pub(crate) fn commit(mut self) -> ResidentAddress {
        self.store = None;
        self.address
    }

    fn rollback(&mut self) {
        let Some(store) = self.store.take() else {
            return;
        };
        let slot_id = self.address.slot;
        if matches!(
            store.arena[slot_id.index()].membership,
            Membership::Queued(_)
        ) {
            store.unlink_queued_prevalidated(slot_id);
        }
        store.remove_pending_slot(slot_id);
        store.limited_residents.remove(&slot_id);
        let _ = store.index.remove(&self.address.key);
        let body = store.arena[slot_id.index()].body.take();
        if let Some(prior) = self.prior_slot.take() {
            store.arena[slot_id.index()] = prior;
        } else {
            let removed = store
                .arena
                .pop()
                .expect("a private appended resident remains the arena tail");
            debug_assert!(removed.body.is_none());
        }
        store.free_head = self.prior_free_head;
        store.next_resident_generation = self.prior_resident_generation;
        drop(body);
    }
}

impl Drop for CommittedResidentSeat<'_> {
    fn drop(&mut self) {
        self.rollback();
    }
}

impl PreparedResidentSeat<'_> {
    pub(crate) fn publish(
        self,
        body: Box<ResidentBody>,
        membership: InitialMembership,
    ) -> Result<ResidentAddress, (ResidentSeatError, Box<ResidentBody>)> {
        if body.process.pid != self.pid {
            return Err((ResidentSeatError::ProcessIdentity, body));
        }
        if !body.execution.attachments_match(
            &self.store.identity_domain,
            &self.pid,
            self.address.directory,
        ) {
            return Err((ResidentSeatError::ProcessIdentity, body));
        }
        let enqueue = if membership == InitialMembership::Queued {
            match self
                .store
                .prevalidate_enqueue(body.execution.priority(&body.process), false)
            {
                Ok(plan) => Some(plan),
                Err(error) => return Err((error, body)),
            }
        } else {
            None
        };
        Ok(self.publish_validated(body, enqueue))
    }

    fn publish_validated(
        self,
        body: Box<ResidentBody>,
        enqueue: Option<EnqueuePlan>,
    ) -> ResidentAddress {
        let Self {
            store,
            pid: _,
            address,
            next_slot_generation,
            limited,
        } = self;
        let slot_id = address.slot;
        let reused_free_next = if store.free_head == slot_id {
            match store.arena[slot_id.index()].membership {
                Membership::Vacant { free_next } => Some(free_next),
                _ => panic!("a prepared reused slot stays vacant"),
            }
        } else {
            assert_eq!(slot_id.index(), store.arena.len());
            None
        };
        assert!(!store.index.contains_key(&address.key));
        if limited {
            assert!(!store.limited_residents.contains(&slot_id));
        }

        if let Some(free_next) = reused_free_next {
            store.free_head = free_next;
        } else {
            store.arena.push(ResidentSlot::vacant(SlotId::NONE));
        }
        let slot = &mut store.arena[slot_id.index()];
        slot.key = address.key;
        slot.directory_generation = Some(address.directory);
        slot.route_epoch = address.route;
        slot.resident_generation = address.resident;
        slot.slot_generation = next_slot_generation;
        slot.body = Some(body);
        slot.membership = Membership::Parked;
        let _ = store.index.insert(address.key, slot_id);
        if limited {
            let _ = store.limited_residents.insert(slot_id);
        }
        if let Some(plan) = enqueue {
            store.enqueue_prevalidated(slot_id, plan);
        }
        address
    }
}

/// One scheduler's stable-slot resident and run-membership authority.
pub(crate) struct ResidentStore {
    identity_domain: VmIdentityDomain,
    directory: Arc<PidDirectory>,
    home: usize,
    home_thread: Option<ThreadId>,
    index: ResidentIndex,
    arena: Vec<ResidentSlot>,
    free_head: SlotId,
    lanes: [Lane; 3],
    next_lease_generation: LeaseGeneration,
    next_resident_generation: ResidentGeneration,
    recovery: Option<RecoveryMarker>,
    pending_wakeups: Vec<Pid>,
    pending_fiber_apply_cancels: Vec<Pid>,
    limited_residents: HashSet<SlotId>,
    pending_spawn: PendingResidentIndex,
    pending_introspect: PendingResidentIndex,
    pending_trap: PendingResidentIndex,
    #[cfg(test)]
    dequeue_validation_visits: Cell<usize>,
    #[cfg(test)]
    fail_next_exit_ingress_prepare: bool,
    #[cfg(all(test, feature = "test-observability"))]
    fail_next_beam_child_publication: bool,
}

impl ResidentStore {
    /// Consume staged wake obligations into authoritative run membership.
    ///
    /// Duplicate or already-queued residents retain their existing queue
    /// position. The reusable buffer is restored after the pass, so a busy
    /// scheduler does not allocate a new wake vector per slot.
    ///
    /// This is the MEMBERSHIP half only. It queues every parked nominee, and
    /// deliberately applies no eligibility rule: a `Suspended` resident, a
    /// plain-trap `TrapWaiting` resident with nothing to receive, and a
    /// resident whose task the scheduler has not seated are all queued here
    /// just like a `Waiting` receiver. The scheduler's own wake drain owns
    /// that translation (`run_loop::drain`'s classification of each nominee
    /// before it enqueues), and the run loop must keep owning it when the
    /// store becomes the resident owner. Calling this in its place schedules
    /// residents BEAM says are not runnable, which the backend differential
    /// cannot see: it compares against the table's wake NOMINATIONS, which
    /// over-approximate for exactly this reason.
    pub(crate) fn drain_pending_wakeups(&mut self) -> Result<usize, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let mut wakes = std::mem::take(&mut self.pending_wakeups);
        let mut queued = 0usize;
        for pid in wakes.drain(..) {
            let Some(lease) = self.lease_pid(&pid)? else {
                continue;
            };
            if matches!(lease.origin, LeaseOrigin::Parked) {
                lease.finish_queued(false);
                queued = queued.saturating_add(1);
            } else {
                lease.restore_origin()?;
            }
        }
        debug_assert!(self.pending_wakeups.is_empty());
        self.pending_wakeups = wakes;
        Ok(queued)
    }

    pub(crate) fn new(
        identity_domain: VmIdentityDomain,
        directory: Arc<PidDirectory>,
        home: usize,
    ) -> Self {
        assert!(directory.belongs_to_vm(&identity_domain));
        Self {
            identity_domain,
            directory,
            home,
            home_thread: None,
            index: ResidentIndex::default(),
            arena: Vec::new(),
            free_head: SlotId::NONE,
            lanes: [Lane::EMPTY; 3],
            next_lease_generation: LeaseGeneration(1),
            next_resident_generation: ResidentGeneration::INITIAL,
            recovery: None,
            pending_wakeups: Vec::new(),
            pending_fiber_apply_cancels: Vec::new(),
            limited_residents: HashSet::new(),
            pending_spawn: PendingResidentIndex::default(),
            pending_introspect: PendingResidentIndex::default(),
            pending_trap: PendingResidentIndex::default(),
            #[cfg(test)]
            dequeue_validation_visits: Cell::new(0),
            #[cfg(test)]
            fail_next_exit_ingress_prepare: false,
            #[cfg(all(test, feature = "test-observability"))]
            fail_next_beam_child_publication: false,
        }
    }

    pub(crate) const fn home(&self) -> usize {
        self.home
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    /// Bind live execution and terminal destruction to the final scheduler
    /// thread after the aggregate scheduler ownership graph has moved there.
    pub(crate) fn claim_current_thread(&mut self) -> Result<(), ResidentSeatError> {
        let current = std::thread::current().id();
        match self.home_thread {
            None => {
                self.home_thread = Some(current);
                Ok(())
            }
            Some(home) if home == current => Ok(()),
            Some(_) => Err(ResidentSeatError::WrongHome),
        }
    }

    pub(crate) fn take_pending_fiber_apply_cancels(&mut self) -> Vec<Pid> {
        std::mem::take(&mut self.pending_fiber_apply_cancels)
    }

    /// Queue one BEAM runner abandoned by an exiting fiber.
    ///
    /// The runner is a resident of this owner that has to be cancelled from
    /// outside the walk that discovered it, because the walk holds the dying
    /// resident. This is the owner-side buffer the removal walks nominate
    /// into; the scheduler drains it with
    /// [`Self::take_pending_fiber_apply_cancels`].
    pub(crate) fn queue_fiber_apply_cancel(&mut self, runner: Pid) {
        self.pending_fiber_apply_cancels.push(runner);
    }

    fn require_home(&self) -> Result<(), ResidentSeatError> {
        match self.home_thread {
            None => Err(ResidentSeatError::HomeUnclaimed),
            Some(home) if home == std::thread::current().id() => Ok(()),
            Some(_) => Err(ResidentSeatError::WrongHome),
        }
    }

    pub(crate) fn prepare_seat(
        &mut self,
        pid: &Pid,
        directory_generation: DirectoryGeneration,
        route: Option<&ResolvedPidRoute>,
        process: &Process,
    ) -> Result<PreparedResidentSeat<'_>, ResidentSeatError> {
        if self.directory.directory_generation(pid) != Some(directory_generation) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let route_epoch = self.validate_route(pid, directory_generation, route)?;
        self.prepare_seat_inner(
            pid,
            directory_generation,
            route_epoch,
            &process.pid,
            !process.pending_work_limits().is_empty(),
        )
    }

    /// Join one exact private process candidate to its concrete execution seat.
    /// Admit one BEAM child that has NO local parent at all.
    ///
    /// An inbound `SPAWN_REQUEST` names its requester on a peer node, so there
    /// is no local parent to inherit from and no slice for the admission to
    /// run in: the child is created at a scheduler boundary, from a drain.
    ///
    /// This is deliberately a separate operation rather than a parentless arm
    /// of [`RunLease::admit_beam_child`]. That one requires the parent's own
    /// lease and is right to refuse without it -- a LOCAL spawn genuinely does
    /// run in the parent's slice, and a caller reaching it unleased genuinely
    /// is a scheduler bug. Widening it would delete a real check to serve a
    /// case that is not the same case.
    ///
    /// The child is seated `PendingSpawn` and PARKED, matching the standalone
    /// table, whose parentless spawn leaves the child `Created` and off every
    /// run queue. The caller owes it the wake nomination the table's own
    /// boundary spawn makes, and the pool's drain owns the translation from
    /// that nomination to a run-queue entry.
    #[cfg(feature = "beam")]
    pub(crate) fn admit_boundary_beam_child(
        &mut self,
        state: &mut ProcessState,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Pid, SpawnLimitError> {
        let reserved = state.reserve_child_process(opts, self.home())?;
        let (candidate, mut publication) = reserved
            .into_runtime_admission()
            .map_err(|_| SpawnLimitError)?;
        let child = candidate.pid().clone();
        let seat = self
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::PendingSpawn(PendingPlan::Beam(intent)),
                InitialMembership::Parked,
            )
            .map_err(|_| SpawnLimitError)?;
        let resident = seat.install();
        if !publication.try_publish() {
            return Err(SpawnLimitError);
        }
        let _ = resident.commit();
        Ok(child)
    }

    pub(crate) fn prepare_runtime_seat<'store, 'publication>(
        &'store mut self,
        candidate: RuntimeResidentCandidate,
        publication: &'publication RuntimePidPublication,
        execution: ResidentExecution,
        membership: InitialMembership,
    ) -> Result<PreparedRuntimeResidentSeat<'store, 'publication>, ResidentSeatError> {
        if !publication.matches(&candidate, &self.directory, self.home)
            || !execution.accepts_admission(candidate.phase(), membership)
            || !execution.attachments_match(
                &self.identity_domain,
                candidate.pid(),
                candidate.directory_generation(),
            )
        {
            return Err(ResidentSeatError::AdmissionMismatch);
        }
        let enqueue = if membership == InitialMembership::Queued {
            Some(self.prevalidate_enqueue(
                ResidentExecution::priority_value(candidate.priority()),
                false,
            )?)
        } else {
            None
        };
        let phase = candidate.phase();
        let pid = candidate.pid().clone();
        let generation = candidate.directory_generation();
        let route_epoch = candidate.route_epoch();
        let seat = self.prepare_seat_inner(
            &pid,
            generation,
            route_epoch,
            candidate.pid(),
            candidate.has_pending_work_limits(),
        )?;
        let pending_spawn = phase == RuntimeResidentPhase::PendingSpawn;
        if pending_spawn {
            match seat.store.pending_spawn.prepare_insert(seat.address.slot) {
                Ok(true) => {}
                Ok(false) => {
                    seat.store.next_resident_generation = seat.address.resident;
                    return Err(ResidentSeatError::Duplicate);
                }
                Err(error) => {
                    seat.store.next_resident_generation = seat.address.resident;
                    return Err(error);
                }
            }
        }
        Ok(PreparedRuntimeResidentSeat {
            seat,
            candidate,
            publication,
            execution,
            membership,
            enqueue,
            pending_spawn,
        })
    }

    /// Seat one already reserved runtime mailbox as a taskless resident.
    ///
    /// The nonresident file-device bridge is the only host that mints its PID
    /// before its mailbox is seated, so its reservation arrives armed and
    /// private. `bind_fresh_runtime_process` joins that reservation to a
    /// concrete candidate and this transaction publishes the pid only once the
    /// slot is installed, so a failed seat leaves no discoverable pid behind.
    ///
    /// Answers `false`, consuming the reservation, when the supposedly fresh
    /// pid already names a resident.
    pub(crate) fn publish_runtime_mailbox(
        &mut self,
        state: &mut ProcessState,
        pid: &Pid,
        reservation: dreamvm_process::FreshPidReservation,
    ) -> bool {
        if !matches!(self.observe(pid), Ok(None)) {
            drop(reservation);
            return false;
        }
        let defaults = state.spawn_defaults().get();
        let process = Process::new_with_defaults(
            state.identity_domain().clone(),
            pid.clone(),
            SpawnOpts::default(),
            &defaults,
        );
        let home = self.home();
        let Ok(reserved) = state.bind_fresh_runtime_process(process, reservation, home) else {
            return false;
        };
        let Ok((candidate, mut publication)) = reserved.into_runtime_admission() else {
            return false;
        };
        let Ok(seat) = self.prepare_runtime_seat(
            candidate,
            &publication,
            ResidentExecution::Active(ActiveExecution::Taskless),
            InitialMembership::Parked,
        ) else {
            return false;
        };
        let resident = seat.install();
        if !publication.try_publish() {
            return false;
        }
        let _ = resident.commit();
        true
    }

    fn prepare_seat_inner(
        &mut self,
        pid: &Pid,
        directory_generation: DirectoryGeneration,
        route_epoch: Option<RouteEpoch>,
        process_pid: &Pid,
        limited: bool,
    ) -> Result<PreparedResidentSeat<'_>, ResidentSeatError> {
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let key = ResidentKey::from_pid(&self.identity_domain, pid)
            .ok_or(ResidentSeatError::ForeignPid)?;
        if process_pid != pid {
            return Err(ResidentSeatError::ProcessIdentity);
        }
        if self.index.contains_key(&key) {
            return Err(ResidentSeatError::Duplicate);
        }
        let resident = self
            .next_resident_generation
            .checked_next()
            .ok_or(ResidentSeatError::ResidentGenerationExhausted)?;
        self.index
            .try_reserve(1)
            .map_err(|_| ResidentSeatError::Allocation)?;
        if limited {
            self.limited_residents
                .try_reserve(1)
                .map_err(|_| ResidentSeatError::Allocation)?;
        }
        let (slot, next_slot_generation) = if self.free_head == SlotId::NONE {
            if self.arena.len() >= SlotId::NONE.index() {
                return Err(ResidentSeatError::SlotCoordinateExhausted);
            }
            let coordinate = u32::try_from(self.arena.len())
                .map_err(|_| ResidentSeatError::SlotCoordinateExhausted)?;
            self.arena
                .try_reserve(1)
                .map_err(|_| ResidentSeatError::Allocation)?;
            (SlotId(coordinate), SlotGeneration::INITIAL)
        } else {
            let slot = self.free_head;
            let vacant = &self.arena[slot.index()];
            if !matches!(vacant.membership, Membership::Vacant { .. }) {
                return Err(ResidentSeatError::SlotCoordinateExhausted);
            }
            let generation = vacant
                .slot_generation
                .checked_next()
                .ok_or(ResidentSeatError::SlotGenerationExhausted)?;
            (slot, generation)
        };
        let address = ResidentAddress {
            key,
            directory: directory_generation,
            route: route_epoch,
            resident: self.next_resident_generation,
            slot,
            slot_generation: next_slot_generation,
        };
        self.next_resident_generation = resident;
        Ok(PreparedResidentSeat {
            store: self,
            pid: pid.clone(),
            address,
            next_slot_generation,
            limited,
        })
    }

    fn validate_route(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        observed: Option<&ResolvedPidRoute>,
    ) -> Result<Option<RouteEpoch>, ResidentSeatError> {
        match (self.directory.resolve_route(pid), observed) {
            (Err(PidMigrationError::RoutesDisabled), None) => Ok(None),
            (Err(error), _) => Err(ResidentSeatError::Route(error)),
            (Ok(_), None) => Err(ResidentSeatError::Route(PidMigrationError::MissingRoute)),
            (Ok(_), Some(route)) => {
                if route.key().pid() != pid || route.key().directory_generation() != directory {
                    return Err(ResidentSeatError::Route(PidMigrationError::StaleGeneration));
                }
                if self.directory.re_resolve_route(route) != PidRouteRelation::Current {
                    return Err(ResidentSeatError::Route(PidMigrationError::StaleEpoch));
                }
                match route.state() {
                    ResolvedPidRouteState::PendingSpawn { home }
                    | ResolvedPidRouteState::Active { home }
                        if home == self.home => {}
                    ResolvedPidRouteState::PendingSpawn { .. }
                    | ResolvedPidRouteState::Active { .. } => {
                        return Err(ResidentSeatError::Route(PidMigrationError::StaleSource));
                    }
                    ResolvedPidRouteState::Moving { .. } => {
                        return Err(ResidentSeatError::Route(PidMigrationError::NotActive));
                    }
                }
                Ok(Some(route.key().route_epoch()))
            }
        }
    }

    fn current_address(&self, slot_id: SlotId) -> Result<ResidentAddress, ResidentSeatError> {
        #[cfg(test)]
        self.dequeue_validation_visits
            .set(self.dequeue_validation_visits.get().saturating_add(1));
        let slot = self
            .arena
            .get(slot_id.index())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let pid = &body.process.pid;
        let directory = slot
            .directory_generation
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let route = match self.directory.resolve_route(pid) {
            Ok(route) => Some(route),
            Err(PidMigrationError::RoutesDisabled) => None,
            Err(error) => return Err(ResidentSeatError::Route(error)),
        };
        let epoch = self.validate_route(pid, directory, route.as_ref())?;
        if epoch != slot.route_epoch
            || ResidentKey::from_pid(&self.identity_domain, pid) != Some(slot.key)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        if !body
            .execution
            .attachments_match(&self.identity_domain, pid, directory)
        {
            return Err(ResidentSeatError::ProcessIdentity);
        }
        Ok(ResidentAddress {
            key: slot.key,
            directory,
            route: epoch,
            resident: slot.resident_generation,
            slot: slot_id,
            slot_generation: slot.slot_generation,
        })
    }

    pub(crate) fn observe(&self, pid: &Pid) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        let Some(key) = ResidentKey::from_pid(&self.identity_domain, pid) else {
            return Err(ResidentSeatError::ForeignPid);
        };
        let Some(slot) = self.index.get(&key).copied() else {
            return Ok(None);
        };
        self.current_address(slot).map(Some)
    }

    pub(crate) fn matches_local_observation(
        &self,
        pid: &Pid,
        key: &dreamvm_process::LocalPidKey,
        generation: DirectoryGeneration,
    ) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(false);
        };
        let exact_key = ResidentKey::from_local_key(&self.identity_domain, key)
            .ok_or(ResidentSeatError::ForeignPid)?;
        let body = self.arena[address.slot.index()]
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        Ok(address.directory == generation
            && ResidentKey::from_pid(&self.identity_domain, &body.process.pid) == Some(exact_key)
            && body.process.pid == *pid)
    }

    /// Borrow one exact resident through the sole live mutable authority.
    pub(crate) fn lease_pid(
        &mut self,
        pid: &Pid,
    ) -> Result<Option<RunLease<'_>>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        self.lease(address).map(Some)
    }

    /// Snapshot resident PID addresses without granting body authority.
    pub(crate) fn resident_pids(&self) -> Result<Vec<Pid>, ResidentSeatError> {
        self.index
            .values()
            .copied()
            .map(|slot| {
                let address = self.current_address(slot)?;
                self.arena[slot.index()]
                    .body
                    .as_ref()
                    .map(|body| body.process.pid.clone())
                    .ok_or(ResidentSeatError::StaleDirectory)
                    .inspect(|pid| {
                        debug_assert_eq!(
                            ResidentKey::from_pid(&self.identity_domain, pid),
                            Some(address.key)
                        );
                    })
            })
            .collect()
    }

    /// Whether any resident carries an explicit pending-work constraint.
    ///
    /// A membership-emptiness question, not a listing. The obvious substitute
    /// -- asking [`Self::pending_work_limited_pids`] whether it is empty --
    /// allocates a pid vector on a path both owners deliberately keep
    /// allocation-free, because the scheduler asks it once per drive pass and
    /// the common answer is `false`.
    pub(crate) fn has_pending_work_limited_residents(&self) -> bool {
        !self.limited_residents.is_empty()
    }

    /// Hand a drained wake buffer back so the steady state reuses one
    /// allocation.
    ///
    /// [`Self::drain_pending_wakeups`] restores its own buffer, but that drain
    /// is the membership half only and the run loop owns the eligibility
    /// translation, so the run loop drains through
    /// [`Self::take_pending_wakeups`] and returns the buffer here.
    pub(crate) fn restore_wakeups_buffer(&mut self, buffer: Vec<Pid>) {
        debug_assert!(
            buffer.is_empty(),
            "a restored wake buffer is already drained"
        );
        if self.pending_wakeups.is_empty() {
            self.pending_wakeups = buffer;
        }
    }

    pub(crate) fn pending_work_limited_pids(&self) -> Result<Vec<Pid>, ResidentSeatError> {
        self.limited_residents
            .iter()
            .copied()
            .map(|slot| {
                let address = self.current_address(slot)?;
                self.arena[address.slot.index()]
                    .body
                    .as_ref()
                    .map(|body| body.process.pid.clone())
                    .ok_or(ResidentSeatError::StaleDirectory)
            })
            .collect()
    }

    /// Snapshot residents at or above one effective pending-work limit.
    ///
    /// Signal overload wins when both limits are reached, matching the
    /// scheduler's terminal-reason priority before the resident-store switch.
    pub(crate) fn pending_work_overloads(
        &self,
        defaults: dreamvm_process::PendingWorkLimits,
    ) -> Result<
        Vec<(
            Pid,
            dreamvm_process::PendingWorkKind,
            dreamvm_process::PendingWorkLimit,
        )>,
        ResidentSeatError,
    > {
        let mut overloaded = Vec::new();
        let mut inspect = |slot| -> Result<(), ResidentSeatError> {
            let address = self.current_address(slot)?;
            let body = self.arena[address.slot.index()]
                .body
                .as_ref()
                .ok_or(ResidentSeatError::StaleDirectory)?;
            let limits = defaults.tightened_with(body.process.pending_work_limits());
            if let Some(limit) = limits
                .pending_signals()
                .filter(|limit| body.process.pending_signal_len() as u64 >= limit.get())
            {
                overloaded.push((
                    body.process.pid.clone(),
                    dreamvm_process::PendingWorkKind::PendingSignals,
                    limit,
                ));
            } else if let Some(limit) = limits
                .pending_messages()
                .filter(|limit| body.process.pending_message_len() as u64 >= limit.get())
            {
                overloaded.push((
                    body.process.pid.clone(),
                    dreamvm_process::PendingWorkKind::PendingMessages,
                    limit,
                ));
            }
            Ok(())
        };
        if !defaults.is_empty() {
            for slot in self.index.values().copied() {
                inspect(slot)?;
            }
        } else {
            for slot in self.limited_residents.iter().copied() {
                inspect(slot)?;
            }
        }
        Ok(overloaded)
    }

    /// Snapshot residents at or above their effective pending-message limit.
    pub(crate) fn pending_message_overloads(
        &self,
        defaults: dreamvm_process::PendingWorkLimits,
    ) -> Result<Vec<(Pid, dreamvm_process::PendingWorkLimit)>, ResidentSeatError> {
        let mut overloaded = Vec::new();
        let mut inspect = |slot| -> Result<(), ResidentSeatError> {
            let address = self.current_address(slot)?;
            let body = self.arena[address.slot.index()]
                .body
                .as_ref()
                .ok_or(ResidentSeatError::StaleDirectory)?;
            let Some(limit) = defaults
                .tightened_with(body.process.pending_work_limits())
                .pending_messages()
            else {
                return Ok(());
            };
            if body.process.pending_message_len() as u64 >= limit.get() {
                overloaded.push((body.process.pid.clone(), limit));
            }
            Ok(())
        };
        if defaults.pending_messages().is_some() {
            for slot in self.index.values().copied() {
                inspect(slot)?;
            }
        } else {
            for slot in self.limited_residents.iter().copied() {
                inspect(slot)?;
            }
        }
        Ok(overloaded)
    }

    /// Return one owned resident identity for a scheduler-scoped observation.
    pub(crate) fn first_resident_pid(&self) -> Option<Pid> {
        self.index.values().find_map(|slot| {
            self.arena[slot.index()]
                .body
                .as_ref()
                .map(|body| body.process.pid.clone())
        })
    }

    /// Observe one resident's owned memory scalar without exposing its body.
    pub(crate) fn process_memory_bytes(
        &self,
        pid: &Pid,
    ) -> Result<Option<usize>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        Ok(self.arena[address.slot.index()]
            .body
            .as_ref()
            .map(|body| body.process.memory_bytes()))
    }

    pub(crate) fn resident_pid_if_alive(
        &self,
        pid: &Pid,
        observe_pending_fatal_exit: bool,
    ) -> Result<Option<Pid>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        let process = &self.arena[address.slot.index()]
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?
            .process;
        let alive = match process.status {
            ProcessStatus::Created
            | ProcessStatus::Runnable
            | ProcessStatus::Running
            | ProcessStatus::Waiting
            | ProcessStatus::TrapWaiting
            | ProcessStatus::Hibernated
            | ProcessStatus::Suspended => true,
            ProcessStatus::Exiting(_) | ProcessStatus::Exited => false,
        };
        Ok((alive
            && (!observe_pending_fatal_exit
                || !process.inbox.pending_fatal_exit(process.flags.trap_exit)))
        .then(|| process.pid.clone()))
    }

    /// Read one resident in place.
    ///
    /// The lease is the sole MUTABLE resident authority (ADR 0043); a read
    /// needs no withdrawal, because a resident that is not leased still owns
    /// its slot. Answers `Ok(None)` for a pid this owner does not hold.
    pub(crate) fn with_resident<R>(
        &self,
        pid: &Pid,
        read: impl FnOnce(&Process) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        let body = self.arena[address.slot.index()]
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        Ok(Some(read(&body.process)))
    }

    /// Mutate one resident under a lease that republishes its exact prior
    /// queue membership.
    ///
    /// This is the ordinary shape for a field-level change that does not move
    /// the resident between run lanes - a reduction charge, a flag, a mailbox
    /// or timer field. The lease is real: acquisition consumes the one
    /// membership token and `restore_origin` republishes exactly it, so an
    /// unwind still leaves the slot recoverable.
    ///
    /// It deliberately CANNOT be used to change scheduling state. Under the
    /// store the run lanes *are* the membership, so a status or priority
    /// change has to name its new membership through a disposition
    /// (`finish_parked`, `finish_queued`, or a close). Restoring the prior
    /// membership around such a change would leave a runnable resident off
    /// every lane - a silently lost wake. The debug tripwire below is what
    /// keeps a mechanical conversion of an old `get_mut` call site honest.
    pub(crate) fn with_resident_mut<R>(
        &mut self,
        pid: &Pid,
        write: impl FnOnce(&mut Process) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        let Some(mut lease) = self.lease_pid(pid)? else {
            return Ok(None);
        };
        #[cfg(debug_assertions)]
        let before = (
            lease.process().status.clone(),
            lease.process().flags.priority,
        );
        let value = write(lease.process_mut());
        #[cfg(debug_assertions)]
        assert_eq!(
            (
                lease.process().status.clone(),
                lease.process().flags.priority
            ),
            before,
            "a membership-preserving resident write cannot change scheduling \
             state; take an explicit lease and name its disposition"
        );
        lease.restore_origin()?;
        Ok(Some(value))
    }
    /// Resolve one exact resident address from a packed local key.
    fn observe_key(
        &self,
        key: &dreamvm_process::LocalPidKey,
    ) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        let Some(key) = ResidentKey::from_local_key(&self.identity_domain, key) else {
            return Err(ResidentSeatError::ForeignPid);
        };
        let Some(slot) = self.index.get(&key).copied() else {
            return Ok(None);
        };
        self.current_address(slot).map(Some)
    }

    /// Borrow one validated resident body for the duration of a shared read.
    fn resident_body(&self, address: ResidentAddress) -> &ResidentBody {
        self.arena[address.slot.index()]
            .body
            .as_deref()
            .expect("an observed resident slot retains its body")
    }

    /// Read any resident while no resident is leased.
    ///
    /// This is the lease-less counterpart to [`RunLease::visit_any_process`].
    /// With no body held out of the arena there is no current resident to
    /// special-case and no withdrawal ledger to consult, so the shared store
    /// borrow reaches every slot directly.
    pub(crate) fn visit_any_process(
        &self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        let Some(address) = self
            .observe(pid)
            .expect("an idle resident callback observes a coherent store")
        else {
            visit(None);
            return;
        };
        visit(Some(&self.resident_body(address).process));
    }

    /// Read any resident by packed local key while no resident is leased.
    pub(crate) fn visit_any_process_by_key(
        &self,
        key: &dreamvm_process::LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        let Some(address) = self
            .observe_key(key)
            .expect("an idle resident callback observes a coherent store")
        else {
            visit(None);
            return;
        };
        visit(Some(&self.resident_body(address).process));
    }

    /// Mutate any resident while no resident is leased, preserving membership.
    ///
    /// The lease arm of this operation restores the peer's exact adjacency
    /// ([`PeerDisposition::Restore`]); this arm restores the resident's exact
    /// origin, which is the same promise from the other side of the lease.
    pub(crate) fn visit_any_process_mut(
        &mut self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        let Some(mut lease) = self
            .lease_pid(pid)
            .expect("an idle resident callback observes a coherent store")
        else {
            visit(None);
            return;
        };
        visit(Some(lease.process_mut()));
        lease
            .restore_origin()
            .expect("an idle resident callback restores its exact resident");
    }

    /// Mutate any resident by packed local key while no resident is leased.
    pub(crate) fn visit_any_process_by_key_mut(
        &mut self,
        key: &dreamvm_process::LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        let Some(address) = self
            .observe_key(key)
            .expect("an idle resident callback observes a coherent store")
        else {
            visit(None);
            return;
        };
        let mut lease = self
            .lease(address)
            .expect("an idle resident callback leases its observed resident");
        visit(Some(lease.process_mut()));
        lease
            .restore_origin()
            .expect("an idle resident callback restores its exact resident");
    }

    /// Mutate one resident and name its exact membership, with no lease held.
    ///
    /// This is the lease-less counterpart to [`RunLease::with_peer_body_mut`].
    /// A caller which changes runnable, parked, or terminal state must use
    /// this surface rather than [`Self::with_resident_mut`], because under the
    /// store the run lanes *are* the membership.
    pub(crate) fn with_resident_body_disposed<R>(
        &mut self,
        pid: &Pid,
        visit: impl FnOnce(&mut ResidentBody) -> (R, PeerDisposition),
    ) -> Result<Option<R>, ResidentSeatError> {
        let Some(mut lease) = self.lease_pid(pid)? else {
            return Ok(None);
        };
        let (value, disposition) = visit(lease.body_mut());
        match disposition {
            PeerDisposition::Restore => lease.restore_origin()?,
            PeerDisposition::Parked => lease.finish_parked(),
            PeerDisposition::Queued { front } => lease.finish_queued(front),
            #[cfg(test)]
            PeerDisposition::Close => {
                return Err(ResidentSeatError::StaleDirectory);
            }
        }
        Ok(Some(value))
    }

    /// Retire one resident of this owner while no resident is leased.
    ///
    /// This is the lease-less counterpart to
    /// [`RunLease::begin_close_with_claim`]. Most removals reach the
    /// store from a slot boundary rather than from inside the dying
    /// resident's own slice -- a cascade, a kill, a shutdown sweep -- so the
    /// resident is leased for the close alone. Answers `false` when the pid
    /// names no resident, leaving the caller's claim unspent.
    pub(crate) fn retire_resident(
        &mut self,
        pid: &Pid,
        directory_claim: ResidentCloseClaim,
    ) -> Result<bool, ResidentSeatError> {
        let Some(lease) = self.lease_pid(pid)? else {
            return Ok(false);
        };
        lease.begin_close_with_claim(directory_claim).finish();
        Ok(true)
    }

    /// Mutate two residents as one operation, with no lease held.
    ///
    /// The first resident is leased and the second withdrawn beneath it, so
    /// the unwind ordering matches [`RunLease::with_two_peer_bodies_mut`]
    /// exactly one resident higher up.
    pub(crate) fn with_two_resident_bodies_mut<R>(
        &mut self,
        first: &Pid,
        second: &Pid,
        visit: impl FnOnce(&mut ResidentBody, &mut ResidentBody) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        if first == second {
            return Err(ResidentSeatError::Duplicate);
        }
        let Some(mut lease) = self.lease_pid(first)? else {
            return Ok(None);
        };
        let visited = lease.with_peer_body_mut(second, |first, second| {
            (visit(first, second), PeerDisposition::Restore)
        });
        let visited = match visited {
            Ok(visited) => visited,
            Err(error) => {
                lease.restore_origin()?;
                return Err(error);
            }
        };
        lease.restore_origin()?;
        Ok(visited)
    }

    /// Snapshot every resident PID while no resident is leased.
    pub(crate) fn resident_pid_list(&self) -> Vec<Pid> {
        self.resident_pids()
            .expect("an idle resident callback observes a coherent store")
    }

    /// The number of residents this owner holds.
    pub(crate) fn resident_count(&self) -> usize {
        self.index.len()
    }

    /// Visit every resident without allocating a PID staging vector.
    pub(crate) fn visit_residents(&self, mut visit: impl for<'resident> FnMut(&'resident Process)) {
        for slot in &self.arena {
            if let Some(body) = slot.body.as_deref() {
                visit(&body.process);
            }
        }
    }

    /// Whether any resident is indexed under `kind`.
    pub(crate) fn has_pending(&self, kind: PendingResidentKind) -> bool {
        match kind {
            PendingResidentKind::Spawn => !self.pending_spawn.order.is_empty(),
            PendingResidentKind::Introspect => !self.pending_introspect.order.is_empty(),
            PendingResidentKind::Trap => !self.pending_trap.order.is_empty(),
        }
    }

    /// Reserve a pending-index insertion for one resident, with no lease held.
    pub(crate) fn prepare_pending_pid(
        &mut self,
        pid: &Pid,
        kind: PendingResidentKind,
    ) -> Result<PreparedPendingResident, ResidentSeatError> {
        let address = self
            .observe(pid)?
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let insert = self.pending_index_mut(kind).prepare_insert(address.slot)?;
        Ok(PreparedPendingResident {
            address,
            kind,
            insert,
        })
    }

    /// Apply a reserved pending-index insertion.
    pub(crate) fn commit_prepared_pending(&mut self, prepared: PreparedPendingResident) {
        if prepared.insert {
            self.pending_index_mut(prepared.kind)
                .insert_prepared(prepared.address);
        }
    }

    /// Nominate a resident for a slot-boundary wake.
    pub(crate) fn queue_wakeup(&mut self, pid: Pid) {
        self.pending_wakeups.push(pid);
    }

    /// Whether any resident has been nominated for a wake.
    pub(crate) fn has_pending_wakeups(&self) -> bool {
        !self.pending_wakeups.is_empty()
    }

    /// Take every nomination staged since the last drain.
    pub(crate) fn take_pending_wakeups(&mut self) -> Vec<Pid> {
        std::mem::take(&mut self.pending_wakeups)
    }

    /// Select the largest local resident using the legacy deterministic tie.
    pub(crate) fn largest_process_memory(&self) -> Result<Option<(Pid, usize)>, ResidentSeatError> {
        let mut largest: Option<(Pid, usize)> = None;
        for slot in self.index.values().copied() {
            let address = self.current_address(slot)?;
            let body = self.arena[address.slot.index()]
                .body
                .as_ref()
                .ok_or(ResidentSeatError::StaleDirectory)?;
            let candidate = (body.process.pid.clone(), body.process.memory_bytes());
            if largest.as_ref().is_none_or(|(pid, bytes)| {
                candidate.1 > *bytes
                    || (candidate.1 == *bytes
                        && (candidate.0.id(), candidate.0.serial()) < (pid.id(), pid.serial()))
            }) {
                largest = Some(candidate);
            }
        }
        Ok(largest)
    }

    pub(crate) fn stopped_len(&self) -> usize {
        self.index.len()
    }

    pub(crate) fn stopped_resident_routes(
        &self,
    ) -> Vec<(
        Pid,
        DirectoryGeneration,
        Arc<dreamvm_process::InboxProducer>,
    )> {
        self.arena
            .iter()
            .filter_map(|slot| {
                let body = slot.body.as_ref()?;
                let generation = slot.directory_generation?;
                (slot.route_epoch.is_none()).then(|| {
                    (
                        body.process.pid.clone(),
                        generation,
                        body.process.inbox.producer(),
                    )
                })
            })
            .collect()
    }

    /// Adopt the initial route in the concrete slot before directory publish.
    pub(crate) fn install_initial_route(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        home: usize,
    ) -> Result<CommittedResidentInitialRoute<'_>, ResidentSeatError> {
        if home != self.home || self.recovery.is_some() {
            return Err(ResidentSeatError::WrongHome);
        }
        let key = ResidentKey::from_pid(&self.identity_domain, pid)
            .ok_or(ResidentSeatError::ForeignPid)?;
        let slot_id = *self
            .index
            .get(&key)
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let slot = &self.arena[slot_id.index()];
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if body.process.pid != *pid
            || slot.directory_generation != Some(generation)
            || slot.route_epoch.is_some()
            || matches!(
                slot.membership,
                Membership::Vacant { .. } | Membership::Closing { .. }
            )
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        for pending in [
            &self.pending_spawn,
            &self.pending_introspect,
            &self.pending_trap,
        ] {
            if pending.members.contains(&slot_id)
                && !pending
                    .order
                    .iter()
                    .any(|pending| pending.slot == slot_id && pending.route.is_none())
            {
                return Err(ResidentSeatError::StaleDirectory);
            }
        }
        let address = ResidentAddress {
            key,
            directory: generation,
            route: Some(RouteEpoch::INITIAL),
            resident: slot.resident_generation,
            slot: slot_id,
            slot_generation: slot.slot_generation,
        };
        self.arena[slot_id.index()].route_epoch = Some(RouteEpoch::INITIAL);
        for pending in [
            &mut self.pending_spawn,
            &mut self.pending_introspect,
            &mut self.pending_trap,
        ] {
            if pending.members.contains(&slot_id) {
                let pending_address = pending
                    .order
                    .iter_mut()
                    .find(|pending| pending.slot == slot_id)
                    .ok_or(ResidentSeatError::StaleDirectory)?;
                if pending_address.route.is_some() {
                    return Err(ResidentSeatError::StaleDirectory);
                }
                pending_address.route = Some(RouteEpoch::INITIAL);
            }
        }
        Ok(CommittedResidentInitialRoute {
            store: Some(self),
            address,
        })
    }

    pub(crate) fn mark_pending(
        &mut self,
        address: ResidentAddress,
        kind: PendingResidentKind,
    ) -> Result<bool, ResidentSeatError> {
        self.prevalidate_address(address)?;
        let pending = self.pending_index_mut(kind);
        if !pending.prepare_insert(address.slot)? {
            return Ok(false);
        }
        pending.insert_prepared(address);
        Ok(true)
    }

    pub(crate) fn take_pending(&mut self, kind: PendingResidentKind) -> Vec<ResidentAddress> {
        self.pending_index_mut(kind).take()
    }

    /// Drain one publication index into the exact resident PIDs it named.
    ///
    /// Publication order is preserved, which is what makes the answer
    /// comparable with `ProcessTable`'s exact-pid index. The two differ in
    /// what a STALE candidate does: the table keys by pid and hands every
    /// published identity back for the drain to revalidate, while a
    /// generation-checked address whose slot was retired or reseated cannot
    /// name a resident at all and is dropped here. A resident that merely
    /// lost the work between publication and drain is still handed back on
    /// both owners, because the drains do their own validation.
    pub(crate) fn pending_pids(&mut self, kind: PendingResidentKind) -> Vec<Pid> {
        let published = self.take_pending(kind);
        published
            .into_iter()
            .filter(|address| self.prevalidate_address(*address).is_ok())
            .map(|address| self.resident_body(address).process.pid.clone())
            .collect()
    }

    fn pending_index_mut(&mut self, kind: PendingResidentKind) -> &mut PendingResidentIndex {
        match kind {
            PendingResidentKind::Spawn => &mut self.pending_spawn,
            PendingResidentKind::Introspect => &mut self.pending_introspect,
            PendingResidentKind::Trap => &mut self.pending_trap,
        }
    }

    fn remove_pending_slot(&mut self, slot: SlotId) {
        self.pending_spawn.remove(slot);
        self.pending_introspect.remove(slot);
        self.pending_trap.remove(slot);
    }

    fn retire_closed_slot(&mut self, address: ResidentAddress) {
        assert_eq!(
            self.index.remove(&address.key),
            Some(address.slot),
            "one terminal close retires its exact resident index"
        );
        self.limited_residents.remove(&address.slot);
        self.remove_pending_slot(address.slot);
        let slot = &mut self.arena[address.slot.index()];
        assert_eq!(slot.slot_generation, address.slot_generation);
        assert_eq!(slot.resident_generation, address.resident);
        assert!(matches!(slot.membership, Membership::Closing { .. }));
        assert!(slot.body.is_none());
        slot.directory_generation = None;
        slot.route_epoch = None;
        slot.membership = Membership::Vacant {
            free_next: self.free_head,
        };
        self.free_head = address.slot;
    }

    pub(crate) fn dequeue(&mut self) -> Result<Option<RunLease<'_>>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let Some(lane) = [QueueLane::Max, QueueLane::High, QueueLane::Normal]
            .into_iter()
            .find(|lane| self.lanes[lane.index()].head != SlotId::NONE)
        else {
            return Ok(None);
        };
        self.next_lease_generation
            .0
            .checked_add(1)
            .ok_or(ResidentSeatError::LeaseGenerationExhausted)?;
        let plan = self.prevalidate_dequeue(lane)?;
        self.apply_rotations(plan.rotations);
        debug_assert_eq!(self.lanes[lane.index()].head, plan.address.slot);
        Ok(Some(self.lease_prevalidated(plan.address)))
    }

    pub(crate) fn lease(
        &mut self,
        address: ResidentAddress,
    ) -> Result<RunLease<'_>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        self.prevalidate_address(address)?;
        let origin = match self.arena[address.slot.index()].membership {
            Membership::Parked => LeaseOrigin::Parked,
            Membership::Queued(gap) => LeaseOrigin::Queued(gap),
            Membership::Leased { .. }
            | Membership::Closing { .. }
            | Membership::Vacant { .. }
            | Membership::RecoveryPending { .. } => {
                return Err(ResidentSeatError::StaleDirectory);
            }
        };
        self.next_lease_generation
            .0
            .checked_add(1)
            .ok_or(ResidentSeatError::LeaseGenerationExhausted)?;
        if let LeaseOrigin::Queued(gap) = origin {
            self.prevalidate_gap(address.slot, gap)?;
        }
        Ok(self.lease_prevalidated(address))
    }

    /// Reclaim one exact unwind-restored body for an explicit disposition.
    ///
    /// Ordinary dequeue remains blocked while any recovery is pending. The
    /// scheduler must either restore the saved membership or reclaim the exact
    /// address and select a fresh parked, queued, or terminal disposition.
    pub(crate) fn recover(
        &mut self,
        address: ResidentAddress,
    ) -> Result<RunLease<'_>, ResidentSeatError> {
        self.require_home()?;
        let marker = self.recovery.ok_or(ResidentSeatError::StaleDirectory)?;
        if marker.address != address {
            return Err(ResidentSeatError::StaleDirectory);
        }
        if self.current_address(address.slot)? != marker.address {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let origin = match self.arena[address.slot.index()].membership {
            Membership::RecoveryPending { lease, origin }
                if lease == marker.lease && origin == marker.origin =>
            {
                origin
            }
            _ => return Err(ResidentSeatError::StaleDirectory),
        };
        if let LeaseOrigin::Queued(gap) = origin {
            self.prevalidate_recovery_gap(address.slot, gap)?;
        }
        let lease = self.next_lease_generation;
        let next = LeaseGeneration(
            lease
                .0
                .checked_add(1)
                .ok_or(ResidentSeatError::LeaseGenerationExhausted)?,
        );
        let body = self.arena[address.slot.index()]
            .body
            .take()
            .expect("a prevalidated recovery owns its body");
        self.arena[address.slot.index()].membership = Membership::Leased { lease, origin };
        self.recovery = None;
        self.next_lease_generation = next;
        Ok(RunLease {
            store: Some(self),
            address,
            lease_generation: lease,
            origin,
            body: Some(body),
            _thread_bound: PhantomData,
        })
    }

    fn lease_prevalidated(&mut self, address: ResidentAddress) -> RunLease<'_> {
        let origin = match self.arena[address.slot.index()].membership {
            Membership::Parked => LeaseOrigin::Parked,
            Membership::Queued(gap) => LeaseOrigin::Queued(gap),
            _ => unreachable!("a prevalidated resident is leasable"),
        };
        let lease = self.next_lease_generation;
        let next = LeaseGeneration(
            lease
                .0
                .checked_add(1)
                .expect("lease generation was prevalidated"),
        );
        if matches!(origin, LeaseOrigin::Queued(_)) {
            self.unlink_queued_prevalidated(address.slot);
        }
        let body = self.arena[address.slot.index()]
            .body
            .take()
            .expect("a prevalidated leasable resident owns its body");
        self.arena[address.slot.index()].membership = Membership::Leased { lease, origin };
        self.next_lease_generation = next;
        RunLease {
            store: Some(self),
            address,
            lease_generation: lease,
            origin,
            body: Some(body),
            _thread_bound: PhantomData,
        }
    }

    fn prevalidate_dequeue(&self, lane: QueueLane) -> Result<DequeuePlan, ResidentSeatError> {
        let head = self.lanes[lane.index()].head;
        let Membership::Queued(head_gap) = self.arena[head.index()].membership else {
            return Err(ResidentSeatError::StaleDirectory);
        };
        if head_gap.lane != lane || head_gap.prev != SlotId::NONE {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let head_address = self.current_address(head)?;
        if lane != QueueLane::Normal
            || head_gap.schedule_count <= 1
            || head_gap.next == SlotId::NONE
        {
            self.prevalidate_gap(head, head_gap)?;
            return Ok(DequeuePlan {
                address: head_address,
                rotations: 0,
            });
        }

        // Dry-simulate only the entries the legacy countdown loop would
        // actually inspect. One conceptual round visits FIFO order looking
        // for the count that reaches zero in that round. A count-one normal
        // entry after one low head therefore validates two residents, not the
        // entire lane. When every entry is low this performs the same bounded
        // work as the rotations that follow.
        let mut rotations = 0_usize;
        for selected_count in 1..=RESCHEDULE_LOW {
            let mut slot = head;
            let mut previous = SlotId::NONE;
            loop {
                let Membership::Queued(gap) = self.arena[slot.index()].membership else {
                    return Err(ResidentSeatError::StaleDirectory);
                };
                if gap.lane != lane
                    || gap.prev != previous
                    || gap.schedule_count == 0
                    || gap.schedule_count > RESCHEDULE_LOW
                {
                    return Err(ResidentSeatError::StaleDirectory);
                }
                self.prevalidate_gap(slot, gap)?;
                let address = if selected_count == 1 && slot == head {
                    head_address
                } else {
                    self.current_address(slot)?
                };
                if gap.schedule_count == selected_count {
                    if rotations > 0 {
                        let tail = self.lanes[lane.index()].tail;
                        let Membership::Queued(tail_gap) = self.arena[tail.index()].membership
                        else {
                            return Err(ResidentSeatError::StaleDirectory);
                        };
                        self.prevalidate_gap(tail, tail_gap)?;
                    }
                    return Ok(DequeuePlan { address, rotations });
                }
                rotations = rotations
                    .checked_add(1)
                    .ok_or(ResidentSeatError::SlotCoordinateExhausted)?;
                if gap.next == SlotId::NONE {
                    if self.lanes[lane.index()].tail != slot {
                        return Err(ResidentSeatError::StaleDirectory);
                    }
                    break;
                }
                previous = slot;
                slot = gap.next;
            }
        }
        Err(ResidentSeatError::StaleDirectory)
    }

    fn prevalidate_address(&self, address: ResidentAddress) -> Result<(), ResidentSeatError> {
        let Some(indexed) = self.index.get(&address.key) else {
            return Err(ResidentSeatError::StaleDirectory);
        };
        if *indexed != address.slot {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let slot = &self.arena[address.slot.index()];
        if slot.key != address.key
            || slot.directory_generation != Some(address.directory)
            || slot.route_epoch != address.route
            || slot.resident_generation != address.resident
            || slot.slot_generation != address.slot_generation
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let current = self.current_address(address.slot)?;
        (current == address)
            .then_some(())
            .ok_or(ResidentSeatError::StaleDirectory)
    }

    fn prevalidate_extracted(
        &self,
        address: ResidentAddress,
        body: &ResidentBody,
    ) -> Result<(), ResidentSeatError> {
        if self.index.get(&address.key) != Some(&address.slot) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let slot = self
            .arena
            .get(address.slot.index())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if slot.key != address.key
            || slot.directory_generation != Some(address.directory)
            || slot.route_epoch != address.route
            || slot.resident_generation != address.resident
            || slot.slot_generation != address.slot_generation
            || slot.body.is_some()
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let pid = &body.process.pid;
        if ResidentKey::from_pid(&self.identity_domain, pid) != Some(address.key)
            || self.directory.directory_generation(pid) != Some(address.directory)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let route = match self.directory.resolve_route(pid) {
            Ok(route) => Some(route),
            Err(PidMigrationError::RoutesDisabled) => None,
            Err(error) => return Err(ResidentSeatError::Route(error)),
        };
        if self.validate_route(pid, address.directory, route.as_ref())? != address.route
            || !body
                .execution
                .attachments_match(&self.identity_domain, pid, address.directory)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    fn apply_rotations(&mut self, rotations: usize) {
        for _ in 0..rotations {
            let slot_id = self.lanes[QueueLane::Normal.index()].head;
            let Membership::Queued(gap) = self.arena[slot_id.index()].membership else {
                panic!("a dry-validated run lane head remains queued")
            };
            let count = gap
                .schedule_count
                .checked_sub(1)
                .expect("a dry-validated countdown stays positive");
            assert!(count > 0 && gap.next != SlotId::NONE);
            let tail = self.lanes[QueueLane::Normal.index()].tail;
            self.unlink_queued_prevalidated(slot_id);
            self.enqueue_existing_tail(slot_id, QueueLane::Normal, count, tail);
        }
    }

    fn prevalidate_enqueue(
        &self,
        priority: QueuePriority,
        front: bool,
    ) -> Result<EnqueuePlan, ResidentSeatError> {
        let (lane, schedule_count) = match priority {
            QueuePriority::Max => (QueueLane::Max, 1),
            QueuePriority::High => (QueueLane::High, 1),
            QueuePriority::Normal => (QueueLane::Normal, 1),
            QueuePriority::Low if front => (QueueLane::Normal, 1),
            QueuePriority::Low => (QueueLane::Normal, RESCHEDULE_LOW),
        };
        let lane_state = self.lanes[lane.index()];
        if (lane_state.head == SlotId::NONE) != (lane_state.tail == SlotId::NONE) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let endpoint = if front {
            lane_state.head
        } else {
            lane_state.tail
        };
        if endpoint != SlotId::NONE {
            let Membership::Queued(gap) = self.arena[endpoint.index()].membership else {
                return Err(ResidentSeatError::StaleDirectory);
            };
            if gap.lane != lane
                || (front && gap.prev != SlotId::NONE)
                || (!front && gap.next != SlotId::NONE)
            {
                return Err(ResidentSeatError::StaleDirectory);
            }
            self.prevalidate_gap(endpoint, gap)?;
        }
        Ok(EnqueuePlan {
            lane,
            schedule_count,
            front,
            endpoint,
        })
    }

    fn enqueue_prevalidated(&mut self, slot_id: SlotId, plan: EnqueuePlan) {
        if plan.front {
            self.enqueue_existing_front(slot_id, plan.lane, plan.schedule_count, plan.endpoint);
        } else {
            self.enqueue_existing_tail(slot_id, plan.lane, plan.schedule_count, plan.endpoint);
        }
    }

    fn enqueue_existing_tail(
        &mut self,
        slot_id: SlotId,
        lane: QueueLane,
        schedule_count: u8,
        tail: SlotId,
    ) {
        debug_assert_eq!(self.lanes[lane.index()].tail, tail);
        if tail == SlotId::NONE {
            self.lanes[lane.index()].head = slot_id;
        } else {
            let Membership::Queued(mut gap) = self.arena[tail.index()].membership else {
                panic!("a run lane tail must be queued")
            };
            gap.next = slot_id;
            self.arena[tail.index()].membership = Membership::Queued(gap);
        }
        self.arena[slot_id.index()].membership = Membership::Queued(QueueGap {
            lane,
            schedule_count,
            prev: tail,
            next: SlotId::NONE,
        });
        self.lanes[lane.index()].tail = slot_id;
    }

    fn enqueue_existing_front(
        &mut self,
        slot_id: SlotId,
        lane: QueueLane,
        schedule_count: u8,
        head: SlotId,
    ) {
        debug_assert_eq!(self.lanes[lane.index()].head, head);
        if head == SlotId::NONE {
            self.lanes[lane.index()].tail = slot_id;
        } else {
            let Membership::Queued(mut gap) = self.arena[head.index()].membership else {
                panic!("a run lane head must be queued")
            };
            gap.prev = slot_id;
            self.arena[head.index()].membership = Membership::Queued(gap);
        }
        self.arena[slot_id.index()].membership = Membership::Queued(QueueGap {
            lane,
            schedule_count,
            prev: SlotId::NONE,
            next: head,
        });
        self.lanes[lane.index()].head = slot_id;
    }

    fn prevalidate_gap(&self, slot_id: SlotId, gap: QueueGap) -> Result<(), ResidentSeatError> {
        if self.arena[slot_id.index()].membership != Membership::Queued(gap) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let lane = &self.lanes[gap.lane.index()];
        if gap.prev == SlotId::NONE {
            if lane.head != slot_id {
                return Err(ResidentSeatError::StaleDirectory);
            }
        } else {
            let Membership::Queued(previous) = self.arena[gap.prev.index()].membership else {
                return Err(ResidentSeatError::StaleDirectory);
            };
            if previous.lane != gap.lane || previous.next != slot_id {
                return Err(ResidentSeatError::StaleDirectory);
            }
        }
        if gap.next == SlotId::NONE {
            if lane.tail != slot_id {
                return Err(ResidentSeatError::StaleDirectory);
            }
        } else {
            let Membership::Queued(next) = self.arena[gap.next.index()].membership else {
                return Err(ResidentSeatError::StaleDirectory);
            };
            if next.lane != gap.lane || next.prev != slot_id {
                return Err(ResidentSeatError::StaleDirectory);
            }
        }
        Ok(())
    }

    fn unlink_queued_prevalidated(&mut self, slot_id: SlotId) {
        let Membership::Queued(gap) = self.arena[slot_id.index()].membership else {
            panic!("only prevalidated queued membership can be unlinked")
        };
        let lane = gap.lane.index();
        if gap.prev == SlotId::NONE {
            self.lanes[lane].head = gap.next;
        } else if let Membership::Queued(mut previous) = self.arena[gap.prev.index()].membership {
            previous.next = gap.next;
            self.arena[gap.prev.index()].membership = Membership::Queued(previous);
        }
        if gap.next == SlotId::NONE {
            self.lanes[lane].tail = gap.prev;
        } else if let Membership::Queued(mut next) = self.arena[gap.next.index()].membership {
            next.prev = gap.prev;
            self.arena[gap.next.index()].membership = Membership::Queued(next);
        }
        self.arena[slot_id.index()].membership = Membership::Parked;
    }

    fn restore_recovery_body(
        &mut self,
        address: ResidentAddress,
        lease_generation: LeaseGeneration,
        origin: LeaseOrigin,
        body: Box<ResidentBody>,
    ) {
        assert!(
            self.recovery.is_none(),
            "a whole-store lease permits one exact recovery owner"
        );
        let slot = &mut self.arena[address.slot.index()];
        assert_eq!(slot.slot_generation, address.slot_generation);
        assert_eq!(slot.resident_generation, address.resident);
        assert_eq!(
            slot.membership,
            Membership::Leased {
                lease: lease_generation,
                origin,
            }
        );
        assert!(slot.body.replace(body).is_none());
        slot.membership = Membership::RecoveryPending {
            lease: lease_generation,
            origin,
        };
        self.recovery = Some(RecoveryMarker {
            address,
            lease: lease_generation,
            origin,
        });
    }

    pub(crate) fn restore_one_recovery(&mut self) -> Result<bool, ResidentSeatError> {
        let Some(marker) = self.recovery else {
            return Ok(false);
        };
        let slot_id = marker.address.slot;
        let origin = marker.origin;
        if self.current_address(slot_id)? != marker.address {
            return Err(ResidentSeatError::StaleDirectory);
        }
        if !matches!(
            self.arena[slot_id.index()].membership,
            Membership::RecoveryPending { lease, origin: saved }
                if lease == marker.lease && saved == origin
        ) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        if let LeaseOrigin::Queued(gap) = origin {
            self.prevalidate_recovery_gap(slot_id, gap)?;
        }
        match origin {
            LeaseOrigin::Parked => {
                self.arena[slot_id.index()].membership = Membership::Parked;
            }
            LeaseOrigin::Queued(gap) => self.restore_gap(slot_id, gap),
        }
        self.recovery = None;
        Ok(true)
    }

    fn prevalidate_recovery_gap(
        &self,
        slot_id: SlotId,
        gap: QueueGap,
    ) -> Result<(), ResidentSeatError> {
        let lane = &self.lanes[gap.lane.index()];
        if gap.prev == SlotId::NONE {
            if lane.head != gap.next {
                return Err(ResidentSeatError::StaleDirectory);
            }
        } else {
            let Membership::Queued(previous) = self.arena[gap.prev.index()].membership else {
                return Err(ResidentSeatError::StaleDirectory);
            };
            if previous.lane != gap.lane || previous.next != gap.next {
                return Err(ResidentSeatError::StaleDirectory);
            }
        }
        if gap.next == SlotId::NONE {
            if lane.tail != gap.prev {
                return Err(ResidentSeatError::StaleDirectory);
            }
        } else {
            let Membership::Queued(next) = self.arena[gap.next.index()].membership else {
                return Err(ResidentSeatError::StaleDirectory);
            };
            if next.lane != gap.lane || next.prev != gap.prev {
                return Err(ResidentSeatError::StaleDirectory);
            }
        }
        if !matches!(
            self.arena[slot_id.index()].membership,
            Membership::RecoveryPending {
                origin: LeaseOrigin::Queued(saved),
                ..
            } if saved == gap
        ) || self.arena[slot_id.index()].body.is_none()
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    fn prevalidate_withdrawn_gap(
        &self,
        slot_id: SlotId,
        gap: QueueGap,
    ) -> Result<(), ResidentSeatError> {
        let lane = &self.lanes[gap.lane.index()];
        if gap.prev == SlotId::NONE {
            if lane.head != gap.next {
                return Err(ResidentSeatError::StaleDirectory);
            }
        } else {
            let Membership::Queued(previous) = self.arena[gap.prev.index()].membership else {
                return Err(ResidentSeatError::StaleDirectory);
            };
            if previous.lane != gap.lane || previous.next != gap.next {
                return Err(ResidentSeatError::StaleDirectory);
            }
        }
        if gap.next == SlotId::NONE {
            if lane.tail != gap.prev {
                return Err(ResidentSeatError::StaleDirectory);
            }
        } else {
            let Membership::Queued(next) = self.arena[gap.next.index()].membership else {
                return Err(ResidentSeatError::StaleDirectory);
            };
            if next.lane != gap.lane || next.prev != gap.prev {
                return Err(ResidentSeatError::StaleDirectory);
            }
        }
        if !matches!(
            self.arena[slot_id.index()].membership,
            Membership::Leased {
                origin: LeaseOrigin::Queued(saved),
                ..
            } if saved == gap
        ) || self.arena[slot_id.index()].body.is_some()
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    fn restore_gap(&mut self, slot_id: SlotId, gap: QueueGap) {
        if gap.prev == SlotId::NONE {
            self.lanes[gap.lane.index()].head = slot_id;
        } else if let Membership::Queued(mut previous) = self.arena[gap.prev.index()].membership {
            previous.next = slot_id;
            self.arena[gap.prev.index()].membership = Membership::Queued(previous);
        }
        if gap.next == SlotId::NONE {
            self.lanes[gap.lane.index()].tail = slot_id;
        } else if let Membership::Queued(mut next) = self.arena[gap.next.index()].membership {
            next.prev = slot_id;
            self.arena[gap.next.index()].membership = Membership::Queued(next);
        }
        self.arena[slot_id.index()].membership = Membership::Queued(gap);
    }
}

impl Drop for ResidentStore {
    fn drop(&mut self) {
        if !self.index.is_empty()
            && let Some(home) = self.home_thread
        {
            assert_eq!(
                home,
                std::thread::current().id(),
                "claimed resident bodies retire on their scheduler home"
            );
        }
    }
}

/// Whole-store-borrowing owner of one extracted resident body.
pub(crate) struct RunLease<'store> {
    store: Option<&'store mut ResidentStore>,
    address: ResidentAddress,
    lease_generation: LeaseGeneration,
    origin: LeaseOrigin,
    body: Option<Box<ResidentBody>>,
    _thread_bound: PhantomData<Rc<()>>,
}

impl<'store> RunLease<'store> {
    fn store(&self) -> &ResidentStore {
        self.store
            .as_deref()
            .expect("an armed lease retains its resident store")
    }

    fn store_mut(&mut self) -> &mut ResidentStore {
        self.store
            .as_deref_mut()
            .expect("an armed lease retains its resident store")
    }

    pub(crate) fn body(&self) -> &ResidentBody {
        self.body.as_deref().expect("an armed lease owns its body")
    }

    pub(crate) fn body_mut(&mut self) -> &mut ResidentBody {
        self.body
            .as_deref_mut()
            .expect("an armed lease owns its body")
    }

    pub(crate) fn address(&self) -> ResidentAddress {
        self.address
    }

    pub(crate) fn process(&self) -> &Process {
        &self.body().process
    }

    pub(crate) fn process_mut(&mut self) -> &mut Process {
        &mut self.body_mut().process
    }

    /// Project one active BEAM execution without hollowing out its resident.
    ///
    /// The fresh higher-ranked scope splits the boxed task, current resident
    /// state, and peer store into disjoint safe borrows. No reference derived
    /// from the lease can escape `run`, and a panic leaves the lease armed so
    /// its ordinary `RecoveryPending` drop path remains authoritative.
    #[cfg(feature = "beam")]
    pub(crate) fn with_active_beam<R>(
        &mut self,
        run: impl for<'scope> FnOnce(ActiveBeamLeaseScope<'scope>) -> R,
    ) -> Result<R, ResidentExecutionKind> {
        self.prevalidate();
        let kind = self.body().execution.kind();
        if kind != ResidentExecutionKind::Beam {
            return Err(kind);
        }

        let address = self.address;
        let lease_generation = self.lease_generation;
        let origin = &mut self.origin;
        let store = self
            .store
            .as_deref_mut()
            .expect("an armed lease retains its resident store");
        let ResidentBody {
            #[cfg(test)]
                terminal_status_drop_probe: _,
            #[cfg(test)]
                drop_probe: _,
            execution,
            monitor_tags,
            startup_cleanup: _,
            startup_drive_gate: _,
            pending_self_gc,
            pending_self_system_task,
            pending_self_signal_drain,
            process,
        } = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its resident body");
        let ResidentExecution::Active(ActiveExecution::Beam {
            execution,
            parked_parent,
        }) = execution
        else {
            unreachable!("the execution kind was classified before projection")
        };

        Ok(run(ActiveBeamLeaseScope {
            task: execution.as_mut(),
            resident: ActiveBeamResidentScope {
                parked_parent,
                monitor_tags,
                pending_self_gc,
                pending_self_system_task,
                pending_self_signal_drain,
                process,
                store,
                address,
                lease_generation,
                origin,
                _thread_bound: PhantomData,
            },
        }))
    }

    pub(crate) fn prepare_exit_ingress(
        &mut self,
    ) -> Result<
        (
            Vec<dreamvm_process::StagedEntry>,
            dreamvm_process::PreparedExitSignals,
        ),
        dreamvm_process::PrepareExitError,
    > {
        #[cfg(test)]
        if std::mem::take(&mut self.store_mut().fail_next_exit_ingress_prepare) {
            return Err(dreamvm_process::PrepareExitError::Allocation(
                Vec::<u8>::new()
                    .try_reserve(usize::MAX)
                    .expect_err("the injected capacity exceeds isize::MAX"),
            ));
        }
        self.process_mut().prepare_exit_ingress()
    }

    /// Reserve every resident-proportional exit-snapshot buffer.
    ///
    /// Inbox-owned signal buffers are reserved while admission is serialized
    /// by `Process::prepare_exit_ingress`; this prepares only body-owned facts.
    pub(crate) fn prepare_exit_effects(
        &mut self,
    ) -> Result<PreparedResidentExitEffects, ResidentSeatError> {
        let process = self.process();
        let mut effects = ResidentExitEffects {
            links: Vec::new(),
            monitors_in: Vec::new(),
            monitors_out: Vec::new(),
            suspended_by: Vec::new(),
            suspending_local: Vec::new(),
            suspending_remote: Vec::new(),
            pending_introspect: Vec::new(),
            failed_system_tasks: Vec::new(),
            failed_system_signals: Vec::new(),
            post_fatal_relationships: Vec::new(),
            receive_timer: None,
            fiber_wake_timer: None,
            exit_seq_token: None,
        };
        if let Some(rare) = process.rare_opt() {
            effects
                .links
                .try_reserve_exact(rare.links.len())
                .map_err(|_| ResidentSeatError::Allocation)?;
            effects
                .monitors_in
                .try_reserve_exact(rare.monitors_in.len())
                .map_err(|_| ResidentSeatError::Allocation)?;
            effects
                .monitors_out
                .try_reserve_exact(rare.monitors_out.len())
                .map_err(|_| ResidentSeatError::Allocation)?;
            effects
                .suspended_by
                .try_reserve_exact(rare.suspenders.len())
                .map_err(|_| ResidentSeatError::Allocation)?;
            effects
                .suspending_local
                .try_reserve_exact(rare.suspending.len())
                .map_err(|_| ResidentSeatError::Allocation)?;
            effects
                .suspending_remote
                .try_reserve_exact(rare.suspending_remote.len())
                .map_err(|_| ResidentSeatError::Allocation)?;
            effects
                .pending_introspect
                .try_reserve_exact(rare.pending_introspect.len())
                .map_err(|_| ResidentSeatError::Allocation)?;
            effects
                .failed_system_tasks
                .try_reserve_exact(
                    rare.pending_system_gc
                        .len()
                        .checked_add(rare.pending_system_code_checks.len())
                        .ok_or(ResidentSeatError::Capacity)?,
                )
                .map_err(|_| ResidentSeatError::Allocation)?;
        }
        let fiber_apply_runner = process.fiber_park().and_then(|park| match park {
            dreamvm_process::FiberPark::ResolverPending { runner }
            | dreamvm_process::FiberPark::EvalPending { runner, .. } => runner.clone(),
            _ => None,
        });
        if fiber_apply_runner.is_some() {
            self.store_mut()
                .pending_fiber_apply_cancels
                .try_reserve(1)
                .map_err(|_| ResidentSeatError::Allocation)?;
        }
        Ok(PreparedResidentExitEffects { effects })
    }

    /// Consume the preallocated buffers after ingress is sealed and folded.
    pub(crate) fn capture_exit_effects(
        &mut self,
        status: dreamvm_process::ExitStatusReason,
        prepared: PreparedResidentExitEffects,
        prepared_signals: dreamvm_process::PreparedExitSignals,
    ) -> ResidentExitEffects {
        let mut effects = prepared.effects;
        let (relationships, system_tasks) = prepared_signals.into_parts();
        effects.post_fatal_relationships = relationships;
        effects.failed_system_signals = system_tasks;
        let process = self.process_mut();
        if process.rare_opt().is_some() {
            for signal in &effects.post_fatal_relationships {
                match signal {
                    dreamvm_process::Signal::Unlink { from, .. } => {
                        let rare = process.rare_mut();
                        if !rare.links_unlinking.contains_key(from) {
                            rare.links.remove(from);
                            rare.priority_links.remove(from);
                        }
                    }
                    dreamvm_process::Signal::Demonitor { ref_id, .. } => {
                        process.remove_incoming_monitor(ref_id);
                    }
                    _ => {}
                }
            }
        }
        let fiber_apply_runner = process.fiber_park().and_then(|park| match park {
            dreamvm_process::FiberPark::ResolverPending { runner }
            | dreamvm_process::FiberPark::EvalPending { runner, .. } => runner.clone(),
            _ => None,
        });
        if let Some(rare) = process.rare_opt() {
            effects.links.extend(rare.links.iter().cloned());
            effects.links.sort();
            effects
                .monitors_in
                .extend(rare.monitors_in.iter().map(|(reference, observer)| {
                    (
                        reference.clone(),
                        observer.clone(),
                        rare.name_monitors_in.get(reference).cloned(),
                    )
                }));
            effects.monitors_out.extend(
                rare.monitors_out
                    .iter()
                    .map(|(reference, target)| (reference.clone(), target.clone())),
            );
            effects.suspended_by.extend(rare.suspenders.keys().cloned());
            effects
                .suspending_local
                .extend(rare.suspending.iter().cloned());
            effects
                .suspending_remote
                .extend(rare.suspending_remote.iter().cloned());
            effects.fiber_wake_timer = rare.fiber_wake_timer.clone();
        }
        effects.exit_seq_token = process.advance_seq_trace_for_send().map(|mut token| {
            token.detach_label_off_heap();
            token
        });

        let process = self.process_mut();
        if let Some(rare) = process.rare_opt_mut() {
            effects
                .pending_introspect
                .append(&mut rare.pending_introspect);
            for request in rare.pending_system_gc.drain(..) {
                effects.failed_system_tasks.push((
                    request.requester,
                    request.request_id.into_term(),
                    "garbage_collect",
                ));
            }
            for request in rare.pending_system_code_checks.drain(..) {
                effects.failed_system_tasks.push((
                    request.requester,
                    request.request_id.into_term(),
                    "check_process_code",
                ));
            }
        }
        effects.receive_timer = process.take_armed_receive_timer();
        effects.fiber_wake_timer = process.take_fiber_wake_timer().or(effects.fiber_wake_timer);
        process.transition_to_exiting(status);

        if let Some(runner) = fiber_apply_runner.as_ref() {
            self.store_mut()
                .pending_fiber_apply_cancels
                .push(runner.clone());
        }

        effects
    }

    /// Validate the resident-owned startup terminal against its exact body.
    pub(crate) fn startup_cleanup_matches(&self) -> bool {
        let Some(cleanup) = self.body().startup_cleanup.as_ref() else {
            return true;
        };
        self.body()
            .execution
            .startup_child_kind(&self.body().process)
            .is_some_and(|kind| {
                cleanup.matches(&self.body().process.pid, self.address.directory, kind)
            })
    }

    /// Select the exact startup terminal before the one-way PID close claim.
    ///
    /// A runtime which already published `Ready` won the startup race. Its
    /// slot no longer owns a cleanup request, so this disarms the resident
    /// startup terminal and lets ordinary process exit continue without
    /// publishing a second startup completion.
    pub(crate) fn select_startup_terminal(&mut self, reason: dreamvm_process::ExitReason) -> bool {
        let selection = {
            let Some(cleanup) = self.body_mut().startup_cleanup.as_mut() else {
                return true;
            };
            cleanup.select_runtime_terminal(reason)
        };
        match selection {
            Ok(StartupTerminalSelection::CloseSelected) => true,
            Ok(StartupTerminalSelection::ReadyWon) => {
                self.body_mut().startup_cleanup.take();
                true
            }
            Err(()) => false,
        }
    }

    pub(crate) fn startup_drive_allowed(&self) -> bool {
        self.body()
            .startup_drive_gate
            .as_ref()
            .is_none_or(ChildDriveGate::is_released)
    }

    /// Activate one exact native child without releasing its startup terminal.
    pub(crate) fn activate_pending_native_child(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        gate: &ChildDriveGate,
    ) -> bool {
        if !self.addresses_pid(pid)
            || self.address.directory != generation
            || self.process().status != ProcessStatus::Created
        {
            return false;
        }
        let matches = match (&self.body().execution, kind) {
            (
                ResidentExecution::PendingSpawn(PendingPlan::RustHost {
                    attachment,
                    cleanup,
                    ..
                }),
                crate::spawn_child::ChildExecutionKind::RustHost(expected),
            ) => {
                *attachment == expected
                    && cleanup.is_none()
                    && self.body().startup_cleanup.is_some()
                    && self
                        .body()
                        .startup_drive_gate
                        .as_ref()
                        .is_some_and(|current| current.same_gate(gate))
            }
            #[cfg(feature = "beam")]
            (
                ResidentExecution::PendingSpawn(PendingPlan::BeamFiber { cleanup, .. }),
                crate::spawn_child::ChildExecutionKind::BeamFiber,
            ) => {
                cleanup.is_none()
                    && self.body().startup_cleanup.is_some()
                    && self
                        .body()
                        .startup_drive_gate
                        .as_ref()
                        .is_some_and(|current| current.same_gate(gate))
            }
            #[cfg(not(feature = "beam"))]
            (
                ResidentExecution::PendingSpawn(PendingPlan::Fiber { cleanup, .. }),
                crate::spawn_child::ChildExecutionKind::NativeFiber,
            ) => {
                cleanup.is_none()
                    && self.body().startup_cleanup.is_some()
                    && self
                        .body()
                        .startup_drive_gate
                        .as_ref()
                        .is_some_and(|current| current.same_gate(gate))
            }
            _ => false,
        };
        if !matches {
            return false;
        }
        match kind {
            crate::spawn_child::ChildExecutionKind::RustHost(attachment) => {
                self.body_mut().execution =
                    ResidentExecution::Active(ActiveExecution::RustHost(attachment));
                self.process_mut().status = ProcessStatus::Runnable;
            }
            #[cfg(feature = "beam")]
            crate::spawn_child::ChildExecutionKind::BeamFiber => {
                self.process_mut().status = ProcessStatus::TrapWaiting;
            }
            #[cfg(not(feature = "beam"))]
            crate::spawn_child::ChildExecutionKind::NativeFiber => {
                let attachment = match self.body().execution {
                    ResidentExecution::PendingSpawn(PendingPlan::Fiber { attachment, .. }) => {
                        attachment
                    }
                    _ => unreachable!("a matched native child retains its fiber attachment"),
                };
                self.body_mut().execution =
                    ResidentExecution::Active(ActiveExecution::Fiber(attachment));
                self.process_mut().status = ProcessStatus::TrapWaiting;
            }
        }
        true
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_pending_beam_fiber_activation(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
    ) -> Result<(FiberFuture, ProcessPriority), ResidentSeatError> {
        if !self.addresses_pid(pid)
            || self.address.directory != generation
            || self.process().status != ProcessStatus::Created
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let ResidentExecution::PendingSpawn(PendingPlan::BeamFiber { fiber, .. }) =
            &mut self.body_mut().execution
        else {
            return Err(ResidentSeatError::AdmissionMismatch);
        };
        let fiber = fiber.take().ok_or(ResidentSeatError::AdmissionMismatch)?;
        Ok((fiber, self.process().flags.priority))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn commit_pending_beam_fiber_activation(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        gate: &ChildDriveGate,
        task: Task<crate::LatencyPolicy>,
    ) -> bool {
        if !self.addresses_pid(pid)
            || self.address.directory != generation
            || self.process().status != ProcessStatus::Created
        {
            return false;
        }
        let ResidentExecution::PendingSpawn(PendingPlan::BeamFiber { fiber, cleanup, .. }) =
            &self.body().execution
        else {
            return false;
        };
        if fiber.is_some()
            || cleanup.is_some()
            || self.body().startup_cleanup.is_none()
            || self
                .body()
                .startup_drive_gate
                .as_ref()
                .is_none_or(|current| !current.same_gate(gate))
        {
            return false;
        }
        self.body_mut().execution = ResidentExecution::Active(ActiveExecution::Beam {
            execution: Box::new(task),
            parked_parent: None,
        });
        self.process_mut().flags.is_fiber = true;
        self.process_mut()
            .set_fiber_park(dreamvm_process::FiberPark::StartupWaiting);
        self.process_mut().status = ProcessStatus::TrapWaiting;
        true
    }

    pub(crate) fn pending_child_gate_matches(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        gate: &ChildDriveGate,
    ) -> bool {
        if !self.addresses_pid(pid) || self.address.directory != generation {
            return false;
        }
        let gate_matches = self
            .body()
            .startup_drive_gate
            .as_ref()
            .is_some_and(|current| current.same_gate(gate));
        gate_matches
            && match (&self.body().execution, kind) {
                (
                    ResidentExecution::Active(ActiveExecution::RustHost(attachment)),
                    crate::spawn_child::ChildExecutionKind::RustHost(expected),
                ) => *attachment == expected,
                #[cfg(feature = "beam")]
                (
                    ResidentExecution::Active(ActiveExecution::Beam { .. }),
                    crate::spawn_child::ChildExecutionKind::BeamFiber,
                ) => self.process().flags.is_fiber,
                #[cfg(not(feature = "beam"))]
                (
                    ResidentExecution::Active(ActiveExecution::Fiber(_)),
                    crate::spawn_child::ChildExecutionKind::NativeFiber,
                ) => true,
                _ => false,
            }
    }

    pub(crate) fn release_pending_child_gate(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
        gate: &ChildDriveGate,
    ) -> bool {
        if !gate.is_released() || !self.pending_child_gate_matches(pid, generation, kind, gate) {
            return false;
        }
        self.body_mut().startup_drive_gate.take();
        true
    }

    #[cfg(feature = "beam")]
    pub(crate) fn release_beam_fiber_startup_wait(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
    ) -> bool {
        if !self.addresses_pid(pid)
            || self.address.directory != generation
            || self.process().status != ProcessStatus::TrapWaiting
            || !self.process().flags.is_fiber
        {
            return false;
        }
        match self.process_mut().take_fiber_park() {
            Some(dreamvm_process::FiberPark::StartupWaiting) => {
                self.process_mut()
                    .set_fiber_park(dreamvm_process::FiberPark::StartupReleased);
                true
            }
            Some(other) => {
                self.process_mut().set_fiber_park(other);
                false
            }
            None => false,
        }
    }

    pub(crate) fn finish_pending_child_ready(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        kind: crate::spawn_child::ChildExecutionKind,
    ) -> bool {
        if !self.addresses_pid(pid) || self.address.directory != generation {
            return false;
        }
        let execution_matches = match (&self.body().execution, kind) {
            (
                ResidentExecution::Active(ActiveExecution::RustHost(current)),
                crate::spawn_child::ChildExecutionKind::RustHost(expected),
            ) => *current == expected,
            #[cfg(feature = "beam")]
            (
                ResidentExecution::Active(ActiveExecution::Beam { .. }),
                crate::spawn_child::ChildExecutionKind::BeamFiber,
            ) => self.process().flags.is_fiber,
            #[cfg(not(feature = "beam"))]
            (
                ResidentExecution::Active(ActiveExecution::Fiber(_)),
                crate::spawn_child::ChildExecutionKind::NativeFiber,
            ) => true,
            _ => false,
        };
        if !execution_matches
            || self
                .body()
                .startup_cleanup
                .as_ref()
                .is_none_or(|cleanup| !cleanup.matches(pid, generation, kind))
        {
            return false;
        }
        #[cfg(feature = "beam")]
        if kind == crate::spawn_child::ChildExecutionKind::BeamFiber
            && !self.release_beam_fiber_startup_wait(pid, generation)
        {
            return false;
        }
        self.body_mut().startup_cleanup.take();
        true
    }

    /// Admit one BEAM child through the exact current-parent lease.
    ///
    /// Every allocation and relationship capacity check precedes the private
    /// resident install. The parent mutation and resident seat stay armed for
    /// rollback until directory publication makes the child live.
    #[cfg(feature = "beam")]
    pub(crate) fn admit_beam_child(
        &mut self,
        state: &mut ProcessState,
        parent: &Pid,
        opts: SpawnOpts,
        intent: SpawnIntent,
        linked: bool,
    ) -> Result<Option<Pid>, SpawnLimitError> {
        self.prevalidate();
        if !self.addresses_pid(parent) {
            return if linked {
                Ok(None)
            } else {
                Err(SpawnLimitError)
            };
        }
        let store = self
            .store
            .as_deref_mut()
            .expect("an armed lease retains its resident store");
        let parent = &mut self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its parent body")
            .process;
        let reserved = state.reserve_child_process(opts, store.home())?;
        let (mut candidate, mut publication) = reserved
            .into_runtime_admission()
            .map_err(|_| SpawnLimitError)?;
        let prepared_parent = candidate.prepare_beam_child(parent, linked)?;
        let child = candidate.pid().clone();
        #[cfg(all(test, feature = "test-observability"))]
        let fail_publication = std::mem::take(&mut store.fail_next_beam_child_publication);
        let seat = match store.prepare_runtime_seat(
            candidate,
            &publication,
            ResidentExecution::PendingSpawn(PendingPlan::Beam(intent)),
            InitialMembership::Parked,
        ) {
            Ok(seat) => seat,
            Err(_) => {
                prepared_parent.discard(parent);
                return Err(SpawnLimitError);
            }
        };
        let resident = seat.install();
        let applied_parent = prepared_parent.apply(parent);
        #[cfg(all(test, feature = "test-observability"))]
        if fail_publication {
            publication.corrupt_private_publication_for_test();
        }
        if !publication.try_publish() {
            return Err(SpawnLimitError);
        }
        let _ = resident.commit();
        applied_parent.commit();
        Ok(Some(child))
    }

    /// Admit one BEAM child with no local parent while this lease is armed.
    ///
    /// The lease revalidates itself first and then hands the admission to the
    /// store, exactly as the parent-slice admission does: seating a new
    /// resident does not touch the withdrawn body.
    #[cfg(feature = "beam")]
    pub(crate) fn admit_boundary_beam_child(
        &mut self,
        state: &mut ProcessState,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Pid, SpawnLimitError> {
        self.prevalidate();
        self.store_mut()
            .admit_boundary_beam_child(state, opts, intent)
    }

    fn addresses_pid(&self, pid: &Pid) -> bool {
        ResidentKey::from_pid(&self.store().identity_domain, pid) == Some(self.address.key)
    }

    pub(crate) fn is_current_pid(&self, pid: &Pid) -> bool {
        self.addresses_pid(pid)
    }

    fn addresses_key(&self, key: &dreamvm_process::LocalPidKey) -> bool {
        ResidentKey::from_local_key(&self.store().identity_domain, key) == Some(self.address.key)
    }

    fn address_by_pid(&self, pid: &Pid) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        match self.store().observe(pid) {
            Err(ResidentSeatError::ForeignPid) => Ok(None),
            result => result,
        }
    }

    fn address_by_key(
        &self,
        key: &dreamvm_process::LocalPidKey,
    ) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        let Some(key) = ResidentKey::from_local_key(&self.store().identity_domain, key) else {
            return Ok(None);
        };
        let Some(slot) = self.store().index.get(&key).copied() else {
            return Ok(None);
        };
        self.store().current_address(slot).map(Some)
    }

    pub(crate) fn visit_process(
        &self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        if self.addresses_pid(pid) {
            visit(Some(self.process()));
        } else {
            visit(None);
        }
    }

    pub(crate) fn visit_process_mut(
        &mut self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        if self.addresses_pid(pid) {
            visit(Some(self.process_mut()));
        } else {
            visit(None);
        }
    }

    pub(crate) fn visit_process_by_key(
        &self,
        key: &dreamvm_process::LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        if self.addresses_key(key) {
            visit(Some(self.process()));
        } else {
            visit(None);
        }
    }

    pub(crate) fn visit_process_by_key_mut(
        &mut self,
        key: &dreamvm_process::LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        if self.addresses_key(key) {
            visit(Some(self.process_mut()));
        } else {
            visit(None);
        }
    }

    /// Read any resident of this owner without withdrawing its body.
    ///
    /// A lease holds the current body out of the arena, so every other slot is
    /// reachable through the shared store borrow. Reads therefore need neither
    /// the withdrawal ledger nor a mutable lease, which is what lets shared
    /// `ResidentOps` callbacks observe a peer under `&self`.
    pub(crate) fn visit_any_process(
        &self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        if self.addresses_pid(pid) {
            visit(Some(self.process()));
            return;
        }
        let Some(peer) = self
            .address_by_pid(pid)
            .expect("an active resident callback observes a coherent store")
        else {
            visit(None);
            return;
        };
        visit(Some(&self.read_peer_body(peer).process));
    }

    pub(crate) fn visit_any_process_mut(
        &mut self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        if self.addresses_pid(pid) {
            visit(Some(self.process_mut()));
            return;
        }
        let Some(peer) = self
            .address_by_pid(pid)
            .expect("an active resident callback observes a coherent store")
        else {
            visit(None);
            return;
        };
        self.with_peer_mut(peer, |_, peer| {
            visit(Some(&mut peer.process));
            ((), PeerDisposition::Restore)
        })
        .expect("an active resident callback restores its exact peer");
    }

    /// Read any resident of this owner by packed local key, without a
    /// withdrawal. See [`RunLease::visit_any_process`].
    pub(crate) fn visit_any_process_by_key(
        &self,
        key: &dreamvm_process::LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        if self.addresses_key(key) {
            visit(Some(self.process()));
            return;
        }
        let Some(peer) = self
            .address_by_key(key)
            .expect("an active resident callback observes a coherent store")
        else {
            visit(None);
            return;
        };
        visit(Some(&self.read_peer_body(peer).process));
    }

    /// Borrow one noncurrent resident body for the duration of a shared read.
    ///
    /// The address is revalidated first, so a stale coordinate cannot alias a
    /// recycled slot.
    fn read_peer_body(&self, peer: ResidentAddress) -> &ResidentBody {
        assert_ne!(
            peer.slot, self.address.slot,
            "a peer read never addresses the leased slot"
        );
        self.store()
            .prevalidate_address(peer)
            .expect("an active resident callback observes a live peer");
        self.store().arena[peer.slot.index()]
            .body
            .as_deref()
            .expect("a nonleased resident slot retains its body")
    }

    pub(crate) fn visit_any_process_by_key_mut(
        &mut self,
        key: &dreamvm_process::LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        if self.addresses_key(key) {
            visit(Some(self.process_mut()));
            return;
        }
        let Some(peer) = self
            .address_by_key(key)
            .expect("an active resident callback observes a coherent store")
        else {
            visit(None);
            return;
        };
        self.with_peer_mut(peer, |_, peer| {
            visit(Some(&mut peer.process));
            ((), PeerDisposition::Restore)
        })
        .expect("an active resident callback restores its exact peer");
    }

    pub(crate) fn resident_pids(&self) -> Vec<Pid> {
        self.store()
            .index
            .values()
            .copied()
            .map(|slot| {
                if slot == self.address.slot {
                    self.process().pid.clone()
                } else {
                    self.store().arena[slot.index()]
                        .body
                        .as_ref()
                        .expect("a nonleased resident slot retains its body")
                        .process
                        .pid
                        .clone()
                }
            })
            .collect()
    }

    pub(crate) fn resident_count(&self) -> usize {
        self.store().index.len()
    }

    /// Visit every resident without allocating a PID staging vector.
    pub(crate) fn visit_residents(&self, mut visit: impl for<'resident> FnMut(&'resident Process)) {
        visit(self.process());
        for (index, slot) in self.store().arena.iter().enumerate() {
            if index == self.address.slot.index() {
                continue;
            }
            if let Some(body) = slot.body.as_deref() {
                visit(&body.process);
            }
        }
    }

    pub(crate) fn has_pending(&self, kind: PendingResidentKind) -> bool {
        self.store().has_pending(kind)
    }

    /// Reserve a pending-index insertion for one resident under this lease.
    ///
    /// The two arms cannot share a validation. `ResidentStore::
    /// prevalidate_address` re-derives the address from the SEATED slot, and
    /// the leased resident's body is withdrawn from the arena, so asking it
    /// about the lease's own address always answers `StaleDirectory` -- and
    /// the caller reads that as "no such resident". The leased arm therefore
    /// uses the lease's own authority, which is the check that knows a
    /// withdrawn body is the correct state.
    ///
    /// The leased arm is not a rare one: a trap future that returns
    /// `Poll::Pending` inside a slice republishes the resident running that
    /// slice, and the failure is silent -- the resident is simply never
    /// polled again.
    pub(crate) fn prepare_pending_pid(
        &mut self,
        pid: &Pid,
        kind: PendingResidentKind,
    ) -> Result<PreparedPendingResident, ResidentSeatError> {
        let address = if self.addresses_pid(pid) {
            self.prevalidate();
            self.address
        } else {
            let address = self
                .address_by_pid(pid)?
                .ok_or(ResidentSeatError::StaleDirectory)?;
            self.store().prevalidate_address(address)?;
            address
        };
        let insert = self
            .store_mut()
            .pending_index_mut(kind)
            .prepare_insert(address.slot)?;
        Ok(PreparedPendingResident {
            address,
            kind,
            insert,
        })
    }

    pub(crate) fn commit_pending(&mut self, prepared: PreparedPendingResident) {
        self.store_mut().commit_prepared_pending(prepared);
    }

    /// Drain one publication index into the exact resident PIDs it named.
    ///
    /// The leased resident can be its own candidate -- a slice that parks
    /// itself on a trap publishes its own address -- and its body is
    /// withdrawn from the arena, so the lease answers for its own slot and
    /// the store answers for every other.
    pub(crate) fn pending_pids(&mut self, kind: PendingResidentKind) -> Vec<Pid> {
        let current = self.address;
        let published = self.store_mut().take_pending(kind);
        let mut pids = Vec::with_capacity(published.len());
        for address in published {
            if address.slot == current.slot {
                if address == current {
                    pids.push(self.process().pid.clone());
                }
                continue;
            }
            if self.store().prevalidate_address(address).is_ok() {
                pids.push(self.read_peer_body(address).process.pid.clone());
            }
        }
        pids
    }

    pub(crate) fn take_pending_wakeups(&mut self) -> Vec<Pid> {
        self.store_mut().take_pending_wakeups()
    }

    pub(crate) fn has_pending_wakeups(&self) -> bool {
        self.store().has_pending_wakeups()
    }

    pub(crate) fn queue_wakeup(&mut self, pid: Pid) {
        self.store_mut().queue_wakeup(pid);
    }

    pub(crate) fn queue_fiber_apply_cancel(&mut self, runner: Pid) {
        self.store_mut().queue_fiber_apply_cancel(runner);
    }

    pub(crate) fn insert_monitor_tag(&mut self, monitor_ref: DreamRef, tag: OffHeapTerm) {
        self.body_mut().monitor_tags.insert(monitor_ref, tag);
    }

    pub(crate) fn take_monitor_tag(&mut self, monitor_ref: &DreamRef) -> Option<OffHeapTerm> {
        self.body_mut().monitor_tags.remove(monitor_ref)
    }

    pub(crate) fn remove_monitor_tag(&mut self, monitor_ref: &DreamRef) {
        self.body_mut().monitor_tags.remove(monitor_ref);
    }

    pub(crate) fn request_self_gc(&mut self) {
        self.body_mut().pending_self_gc = true;
    }

    pub(crate) fn take_self_gc(&mut self) -> bool {
        std::mem::take(&mut self.body_mut().pending_self_gc)
    }

    pub(crate) fn request_self_system_task(&mut self) {
        self.body_mut().pending_self_system_task = true;
    }

    pub(crate) fn take_self_system_task(&mut self) -> bool {
        std::mem::take(&mut self.body_mut().pending_self_system_task)
    }

    pub(crate) fn request_self_signal_drain(&mut self) {
        self.body_mut().pending_self_signal_drain = true;
    }

    pub(crate) fn take_self_signal_drain(&mut self) -> bool {
        std::mem::take(&mut self.body_mut().pending_self_signal_drain)
    }

    /// Visit one exact peer while retaining the current resident lease.
    ///
    /// The peer guard restores its saved queue adjacency before the current
    /// lease unwinds. Neither body nor the peer's membership can escape.
    pub(crate) fn with_peer_mut<R>(
        &mut self,
        peer: ResidentAddress,
        visit: impl FnOnce(&mut ResidentBody, &mut ResidentBody) -> (R, PeerDisposition),
    ) -> Result<R, ResidentSeatError> {
        self.prevalidate();
        if peer.slot == self.address.slot {
            return Err(ResidentSeatError::Duplicate);
        }
        let current_address = self.address;
        let current_lease = self.lease_generation;
        let current = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its current body");
        let store = self
            .store
            .as_deref_mut()
            .expect("an armed lease retains its resident store");
        let mut peer = PeerWithdrawal::new(store, peer)?;
        let (value, disposition) = visit(current, peer.body_mut());
        peer.finish(
            disposition,
            current_address,
            current_lease,
            &mut self.origin,
        )?;
        Ok(value)
    }

    /// Mutate one noncurrent resident and select its exact membership before
    /// the peer body returns to the store.
    ///
    /// This is the semantic counterpart to the body-only visitor used by
    /// ordinary field updates. Operations which change runnable, parked, or
    /// terminal state must use this surface so a changed process status cannot
    /// be restored into stale queue membership.
    pub(crate) fn with_peer_process_mut<R>(
        &mut self,
        pid: &Pid,
        visit: impl FnOnce(&mut Process, &mut Process) -> (R, PeerDisposition),
    ) -> Result<Option<R>, ResidentSeatError> {
        if self.addresses_pid(pid) {
            return Err(ResidentSeatError::Duplicate);
        }
        let Some(peer) = self.address_by_pid(pid)? else {
            return Ok(None);
        };
        self.with_peer_mut(peer, |current, peer| {
            visit(&mut current.process, &mut peer.process)
        })
        .map(Some)
    }

    pub(crate) fn with_peer_body_mut<R>(
        &mut self,
        pid: &Pid,
        visit: impl FnOnce(&mut ResidentBody, &mut ResidentBody) -> (R, PeerDisposition),
    ) -> Result<Option<R>, ResidentSeatError> {
        if self.addresses_pid(pid) {
            return Err(ResidentSeatError::Duplicate);
        }
        let Some(peer) = self.address_by_pid(pid)? else {
            return Ok(None);
        };
        self.with_peer_mut(peer, visit).map(Some)
    }

    /// Mutate two exact noncurrent residents as one unwind-safe operation.
    ///
    /// Both residents are validated before either body is withdrawn. Their
    /// queue positions are then restored in reverse withdrawal order, so an
    /// unwind cannot leave either peer detached or invalidate the current
    /// lease's saved gap. This narrow surface exists for semantic operations
    /// such as an I/O-reply intercept which must retire both halves of a
    /// monitor owned by two residents other than the current sender.
    pub(crate) fn with_two_peer_bodies_mut<R>(
        &mut self,
        first: &Pid,
        second: &Pid,
        visit: impl FnOnce(&mut ResidentBody, &mut ResidentBody, &mut ResidentBody) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        if first == second || self.addresses_pid(first) || self.addresses_pid(second) {
            return Err(ResidentSeatError::Duplicate);
        }
        let Some(first) = self.address_by_pid(first)? else {
            return Ok(None);
        };
        let Some(second) = self.address_by_pid(second)? else {
            return Ok(None);
        };
        if first.slot == second.slot {
            return Err(ResidentSeatError::Duplicate);
        }
        let current = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its current body");
        let current_address = self.address;
        let current_lease = self.lease_generation;
        let original_origin = self.origin;
        let store = self
            .store
            .as_deref_mut()
            .expect("an armed lease retains its resident store");
        let mut peers = PeerPairWithdrawal::new(store, first, second)?;
        let repaired_after_first = repair_origin_after_peer_withdrawal(
            original_origin,
            peers.first.address.slot,
            peers.first.origin,
        )?;
        let repaired_origin = repair_origin_after_peer_withdrawal(
            repaired_after_first,
            peers.second.address.slot,
            peers.second.origin,
        )?;
        peers.commit_current_origin(
            current_address,
            current_lease,
            original_origin,
            repaired_origin,
        );
        self.origin = repaired_origin;
        let (first, second) = peers.bodies_mut();
        let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            visit(current, first, second)
        }));
        peers.restore();
        peers.commit_current_origin(
            current_address,
            current_lease,
            repaired_origin,
            original_origin,
        );
        self.origin = original_origin;
        match value {
            Ok(value) => Ok(Some(value)),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    pub(crate) fn finish_parked(mut self) {
        self.prevalidate();
        let body = self.body.take().expect("an armed lease owns its body");
        let address = self.address;
        let slot = &mut self.store_mut().arena[address.slot.index()];
        slot.body = Some(body);
        slot.membership = Membership::Parked;
    }

    pub(crate) fn finish_queued(mut self, front: bool) {
        self.prevalidate();
        let priority = self.body().execution.priority(&self.body().process);
        let plan = self
            .store()
            .prevalidate_enqueue(priority, front)
            .expect("the run lane stays valid until disposition");
        let body = self.body.take().expect("an armed lease owns its body");
        let address = self.address;
        let slot = &mut self.store_mut().arena[address.slot.index()];
        slot.body = Some(body);
        slot.membership = Membership::Parked;
        self.store_mut().enqueue_prevalidated(address.slot, plan);
    }

    pub(crate) fn restore_origin(mut self) -> Result<(), ResidentSeatError> {
        self.prevalidate();
        if let LeaseOrigin::Queued(gap) = self.origin {
            let slot = self.address.slot;
            self.store_mut().prevalidate_withdrawn_gap(slot, gap)?;
        }
        let body = self.body.take().expect("an armed lease owns its body");
        let address = self.address;
        self.store_mut().arena[address.slot.index()].body = Some(body);
        match self.origin {
            LeaseOrigin::Parked => {
                self.store_mut().arena[address.slot.index()].membership = Membership::Parked;
            }
            LeaseOrigin::Queued(gap) => self.store_mut().restore_gap(address.slot, gap),
        }
        Ok(())
    }

    /// Join an already claimed exact PID-directory close to this resident.
    ///
    /// The kernel prevalidates every external attachment before asking
    /// `ProcessState` for `directory_claim`. Once that one-way claim exists,
    /// this tail contains no fallible operation and cannot restore the body to
    /// runnable membership.
    pub(crate) fn begin_close_with_claim(
        mut self,
        directory_claim: ResidentCloseClaim,
    ) -> CloseTransaction<'store> {
        self.body_mut().process.transition_to_exited();
        #[cfg(test)]
        if let Some(observed) = self.body().terminal_status_drop_probe.as_ref() {
            assert_eq!(self.body().process.status, ProcessStatus::Exited);
            observed.store(true, std::sync::atomic::Ordering::Release);
        }
        let body = self.body.take().expect("an armed lease owns its body");
        let address = self.address;
        let lease_generation = self.lease_generation;
        let origin = self.origin;
        self.store_mut().arena[address.slot.index()].membership = Membership::Closing {
            lease: lease_generation,
            origin,
        };
        CloseTransaction {
            store: self.store.take().expect("an armed lease retains its store"),
            address,
            body: Some(body),
            directory_claim: Some(directory_claim),
            _thread_bound: PhantomData,
        }
    }

    pub(crate) fn prevalidate_close(&self) -> Result<(), ResidentSeatError> {
        self.store()
            .prevalidate_extracted(self.address, self.body())?;
        let slot = self
            .store()
            .arena
            .get(self.address.slot.index())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if slot.slot_generation != self.address.slot_generation
            || slot.resident_generation != self.address.resident
            || slot.membership
                != (Membership::Leased {
                    lease: self.lease_generation,
                    origin: self.origin,
                })
            || slot.body.is_some()
            || self.store().recovery.is_some()
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    #[cfg(test)]
    fn begin_close(self) -> Result<CloseTransaction<'store>, Self> {
        self.prevalidate();
        if self.body().execution.has_external_attachment() {
            return Err(self);
        }
        let Some(directory_claim) = self
            .store()
            .directory
            .claim_resident_close(&self.body().process.pid, self.address.directory)
        else {
            return Err(self);
        };
        Ok(self.begin_close_with_claim(directory_claim))
    }

    fn prevalidate(&self) {
        self.store()
            .prevalidate_extracted(self.address, self.body())
            .expect("an armed lease retains exact lifecycle authority");
        let slot = &self.store().arena[self.address.slot.index()];
        assert_eq!(slot.slot_generation, self.address.slot_generation);
        assert_eq!(slot.resident_generation, self.address.resident);
        assert_eq!(
            slot.membership,
            Membership::Leased {
                lease: self.lease_generation,
                origin: self.origin,
            }
        );
        assert!(slot.body.is_none());
    }
}

impl Drop for RunLease<'_> {
    fn drop(&mut self) {
        let Some(body) = self.body.take() else {
            return;
        };
        let store = self
            .store
            .take()
            .expect("an armed lease retains its resident store");
        store.restore_recovery_body(self.address, self.lease_generation, self.origin, body);
    }
}

/// Current-resident fields exposed to a peer operation during one BEAM scope.
///
/// Execution is deliberately absent: the same scope lends the task through a
/// separate method, so a semantic peer callback cannot recover or replace it.
pub(crate) struct CurrentResidentProjection<'scope> {
    pub(crate) process: &'scope mut Process,
    pub(crate) monitor_tags: &'scope mut HashMap<DreamRef, OffHeapTerm>,
}

/// Fresh-scope projection of one active BEAM [`RunLease`].
///
/// The scope must be consumed to split the task from resident semantics. That
/// one-way split lets a run slice hold both disjoint borrows at once without a
/// placeholder, pointer projection, or borrow from the wrapper itself.
#[cfg(feature = "beam")]
pub(crate) struct ActiveBeamLeaseScope<'scope> {
    task: &'scope mut Task<crate::LatencyPolicy>,
    resident: ActiveBeamResidentScope<'scope>,
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamLeaseScope<'scope> {
    pub(crate) fn into_parts(
        self,
    ) -> (
        &'scope mut Task<crate::LatencyPolicy>,
        ActiveBeamResidentScope<'scope>,
    ) {
        let Self { task, resident } = self;
        (task, resident)
    }
}

/// Resident semantics split from one active BEAM lease.
///
/// This half carries the current process, resident-local state, guarded peer
/// store, and saved queue origin. It deliberately cannot recover or replace
/// the task lent beside it by [`ActiveBeamLeaseScope::into_parts`].
#[cfg(feature = "beam")]
pub(crate) struct ActiveBeamResidentScope<'scope> {
    parked_parent: &'scope mut Option<ParkedAttachment>,
    monitor_tags: &'scope mut HashMap<DreamRef, OffHeapTerm>,
    pending_self_gc: &'scope mut bool,
    pending_self_system_task: &'scope mut bool,
    pending_self_signal_drain: &'scope mut bool,
    process: &'scope mut Process,
    store: &'scope mut ResidentStore,
    address: ResidentAddress,
    lease_generation: LeaseGeneration,
    origin: &'scope mut LeaseOrigin,
    _thread_bound: PhantomData<Rc<()>>,
}

#[cfg(feature = "beam")]
impl ActiveBeamResidentScope<'_> {
    pub(crate) fn process(&self) -> &Process {
        self.process
    }

    pub(crate) fn process_mut(&mut self) -> &mut Process {
        self.process
    }

    pub(crate) const fn address(&self) -> ResidentAddress {
        self.address
    }

    pub(crate) fn terminal_attachment(&self) -> ResidentTerminalAttachment {
        match self.parked_parent.as_ref() {
            None => ResidentTerminalAttachment::None,
            Some(ParkedAttachment::RustHost(key)) => ResidentTerminalAttachment::RustHost(*key),
            Some(ParkedAttachment::Fiber(key)) => ResidentTerminalAttachment::Fiber(*key),
        }
    }

    fn addresses_pid(&self, pid: &Pid) -> bool {
        ResidentKey::from_pid(&self.store.identity_domain, pid) == Some(self.address.key)
    }

    pub(crate) fn is_current_pid(&self, pid: &Pid) -> bool {
        self.addresses_pid(pid)
    }

    fn addresses_key(&self, key: &dreamvm_process::LocalPidKey) -> bool {
        ResidentKey::from_local_key(&self.store.identity_domain, key) == Some(self.address.key)
    }

    fn address_by_pid(&self, pid: &Pid) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        match self.store.observe(pid) {
            Err(ResidentSeatError::ForeignPid) => Ok(None),
            result => result,
        }
    }

    fn address_by_key(
        &self,
        key: &dreamvm_process::LocalPidKey,
    ) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        let Some(key) = ResidentKey::from_local_key(&self.store.identity_domain, key) else {
            return Ok(None);
        };
        let Some(slot) = self.store.index.get(&key).copied() else {
            return Ok(None);
        };
        self.store.current_address(slot).map(Some)
    }

    fn prevalidate(&self) -> Result<(), ResidentSeatError> {
        if self.store.index.get(&self.address.key) != Some(&self.address.slot)
            || ResidentKey::from_pid(&self.store.identity_domain, &self.process.pid)
                != Some(self.address.key)
            || self.store.directory.directory_generation(&self.process.pid)
                != Some(self.address.directory)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let slot = self
            .store
            .arena
            .get(self.address.slot.index())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if slot.key != self.address.key
            || slot.directory_generation != Some(self.address.directory)
            || slot.route_epoch != self.address.route
            || slot.resident_generation != self.address.resident
            || slot.slot_generation != self.address.slot_generation
            || slot.body.is_some()
            || slot.membership
                != (Membership::Leased {
                    lease: self.lease_generation,
                    origin: *self.origin,
                })
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let attachment_matches = match self.parked_parent.as_ref() {
            None => true,
            Some(ParkedAttachment::RustHost(key)) => key.matches(
                &self.store.identity_domain,
                &self.process.pid,
                self.address.directory,
            ),
            Some(ParkedAttachment::Fiber(key)) => key.matches(
                &self.store.identity_domain,
                &self.process.pid,
                self.address.directory,
            ),
        };
        attachment_matches
            .then_some(())
            .ok_or(ResidentSeatError::StaleDirectory)
    }

    fn read_peer_body(&self, peer: ResidentAddress) -> &ResidentBody {
        assert_ne!(peer.slot, self.address.slot);
        self.store
            .prevalidate_address(peer)
            .expect("an active BEAM scope observes a live peer");
        self.store.arena[peer.slot.index()]
            .body
            .as_deref()
            .expect("a nonleased resident slot retains its body")
    }

    pub(crate) fn visit_any_process(
        &self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        if self.addresses_pid(pid) {
            visit(Some(self.process));
            return;
        }
        let Some(peer) = self
            .address_by_pid(pid)
            .expect("an active BEAM scope observes a coherent store")
        else {
            visit(None);
            return;
        };
        visit(Some(&self.read_peer_body(peer).process));
    }

    pub(crate) fn visit_any_process_mut(
        &mut self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        if self.addresses_pid(pid) {
            visit(Some(self.process));
            return;
        }
        let Some(peer) = self
            .address_by_pid(pid)
            .expect("an active BEAM scope observes a coherent store")
        else {
            visit(None);
            return;
        };
        self.with_peer_process_address_mut(peer, |_, peer| {
            visit(Some(peer));
            ((), PeerDisposition::Restore)
        })
        .expect("an active BEAM scope restores its exact peer");
    }

    pub(crate) fn visit_any_process_by_key(
        &self,
        key: &dreamvm_process::LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        if self.addresses_key(key) {
            visit(Some(self.process));
            return;
        }
        let Some(peer) = self
            .address_by_key(key)
            .expect("an active BEAM scope observes a coherent store")
        else {
            visit(None);
            return;
        };
        visit(Some(&self.read_peer_body(peer).process));
    }

    pub(crate) fn visit_any_process_by_key_mut(
        &mut self,
        key: &dreamvm_process::LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident mut Process>),
    ) {
        if self.addresses_key(key) {
            visit(Some(self.process));
            return;
        }
        let Some(peer) = self
            .address_by_key(key)
            .expect("an active BEAM scope observes a coherent store")
        else {
            visit(None);
            return;
        };
        self.with_peer_process_address_mut(peer, |_, peer| {
            visit(Some(peer));
            ((), PeerDisposition::Restore)
        })
        .expect("an active BEAM scope restores its exact peer");
    }

    pub(crate) fn resident_pids(&self) -> Vec<Pid> {
        self.store
            .index
            .values()
            .copied()
            .map(|slot| {
                if slot == self.address.slot {
                    self.process.pid.clone()
                } else {
                    self.store.arena[slot.index()]
                        .body
                        .as_ref()
                        .expect("a nonleased resident slot retains its body")
                        .process
                        .pid
                        .clone()
                }
            })
            .collect()
    }

    pub(crate) fn resident_count(&self) -> usize {
        self.store.index.len()
    }

    pub(crate) fn visit_residents(&self, mut visit: impl for<'resident> FnMut(&'resident Process)) {
        visit(self.process);
        for (index, slot) in self.store.arena.iter().enumerate() {
            if index != self.address.slot.index()
                && let Some(body) = slot.body.as_deref()
            {
                visit(&body.process);
            }
        }
    }

    pub(crate) fn has_pending(&self, kind: PendingResidentKind) -> bool {
        self.store.has_pending(kind)
    }

    pub(crate) fn prepare_pending_pid(
        &mut self,
        pid: &Pid,
        kind: PendingResidentKind,
    ) -> Result<PreparedPendingResident, ResidentSeatError> {
        let address = if self.addresses_pid(pid) {
            self.prevalidate()?;
            self.address
        } else {
            let address = self
                .address_by_pid(pid)?
                .ok_or(ResidentSeatError::StaleDirectory)?;
            self.store.prevalidate_address(address)?;
            address
        };
        let insert = self
            .store
            .pending_index_mut(kind)
            .prepare_insert(address.slot)?;
        Ok(PreparedPendingResident {
            address,
            kind,
            insert,
        })
    }

    pub(crate) fn commit_pending(&mut self, prepared: PreparedPendingResident) {
        self.store.commit_prepared_pending(prepared);
    }

    pub(crate) fn pending_pids(&mut self, kind: PendingResidentKind) -> Vec<Pid> {
        let current = self.address;
        let published = self.store.take_pending(kind);
        let mut pids = Vec::with_capacity(published.len());
        for address in published {
            if address.slot == current.slot {
                if address == current {
                    pids.push(self.process.pid.clone());
                }
            } else if self.store.prevalidate_address(address).is_ok() {
                pids.push(self.read_peer_body(address).process.pid.clone());
            }
        }
        pids
    }

    pub(crate) fn take_pending_wakeups(&mut self) -> Vec<Pid> {
        self.store.take_pending_wakeups()
    }

    pub(crate) fn has_pending_wakeups(&self) -> bool {
        self.store.has_pending_wakeups()
    }

    pub(crate) fn queue_wakeup(&mut self, pid: Pid) {
        self.store.queue_wakeup(pid);
    }

    pub(crate) fn queue_fiber_apply_cancel(&mut self, runner: Pid) {
        self.store.queue_fiber_apply_cancel(runner);
    }

    pub(crate) fn insert_monitor_tag(&mut self, monitor_ref: DreamRef, tag: OffHeapTerm) {
        self.monitor_tags.insert(monitor_ref, tag);
    }

    pub(crate) fn take_monitor_tag(&mut self, monitor_ref: &DreamRef) -> Option<OffHeapTerm> {
        self.monitor_tags.remove(monitor_ref)
    }

    pub(crate) fn remove_monitor_tag(&mut self, monitor_ref: &DreamRef) {
        self.monitor_tags.remove(monitor_ref);
    }

    pub(crate) fn request_self_gc(&mut self) {
        *self.pending_self_gc = true;
    }

    pub(crate) fn take_self_gc(&mut self) -> bool {
        std::mem::take(self.pending_self_gc)
    }

    pub(crate) fn request_self_system_task(&mut self) {
        *self.pending_self_system_task = true;
    }

    pub(crate) fn take_self_system_task(&mut self) -> bool {
        std::mem::take(self.pending_self_system_task)
    }

    pub(crate) fn request_self_signal_drain(&mut self) {
        *self.pending_self_signal_drain = true;
    }

    pub(crate) fn take_self_signal_drain(&mut self) -> bool {
        std::mem::take(self.pending_self_signal_drain)
    }

    fn with_peer_process_address_mut<R>(
        &mut self,
        peer: ResidentAddress,
        visit: impl FnOnce(&mut Process, &mut Process) -> (R, PeerDisposition),
    ) -> Result<R, ResidentSeatError> {
        self.prevalidate()?;
        if peer.slot == self.address.slot {
            return Err(ResidentSeatError::Duplicate);
        }
        let mut peer = PeerWithdrawal::new(self.store, peer)?;
        let (value, disposition) = visit(self.process, &mut peer.body_mut().process);
        peer.finish(
            disposition,
            self.address,
            self.lease_generation,
            self.origin,
        )?;
        Ok(value)
    }

    pub(crate) fn with_peer_process_mut<R>(
        &mut self,
        pid: &Pid,
        visit: impl FnOnce(&mut Process, &mut Process) -> (R, PeerDisposition),
    ) -> Result<Option<R>, ResidentSeatError> {
        if self.addresses_pid(pid) {
            return Err(ResidentSeatError::Duplicate);
        }
        let Some(peer) = self.address_by_pid(pid)? else {
            return Ok(None);
        };
        self.with_peer_process_address_mut(peer, visit).map(Some)
    }

    pub(crate) fn with_peer_body_mut<R>(
        &mut self,
        pid: &Pid,
        visit: impl FnOnce(CurrentResidentProjection<'_>, &mut ResidentBody) -> (R, PeerDisposition),
    ) -> Result<Option<R>, ResidentSeatError> {
        if self.addresses_pid(pid) {
            return Err(ResidentSeatError::Duplicate);
        }
        let Some(peer_address) = self.address_by_pid(pid)? else {
            return Ok(None);
        };
        self.prevalidate()?;
        let mut peer = PeerWithdrawal::new(self.store, peer_address)?;
        let current = CurrentResidentProjection {
            process: self.process,
            monitor_tags: self.monitor_tags,
        };
        let (value, disposition) = visit(current, peer.body_mut());
        peer.finish(
            disposition,
            self.address,
            self.lease_generation,
            self.origin,
        )?;
        Ok(Some(value))
    }

    pub(crate) fn with_two_peer_bodies_mut<R>(
        &mut self,
        first: &Pid,
        second: &Pid,
        visit: impl FnOnce(CurrentResidentProjection<'_>, &mut ResidentBody, &mut ResidentBody) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        if first == second || self.addresses_pid(first) || self.addresses_pid(second) {
            return Err(ResidentSeatError::Duplicate);
        }
        let Some(first) = self.address_by_pid(first)? else {
            return Ok(None);
        };
        let Some(second) = self.address_by_pid(second)? else {
            return Ok(None);
        };
        if first.slot == second.slot {
            return Err(ResidentSeatError::Duplicate);
        }
        self.prevalidate()?;
        let original_origin = *self.origin;
        let mut peers = PeerPairWithdrawal::new(self.store, first, second)?;
        let repaired_after_first = repair_origin_after_peer_withdrawal(
            original_origin,
            peers.first.address.slot,
            peers.first.origin,
        )?;
        let repaired_origin = repair_origin_after_peer_withdrawal(
            repaired_after_first,
            peers.second.address.slot,
            peers.second.origin,
        )?;
        peers.commit_current_origin(
            self.address,
            self.lease_generation,
            original_origin,
            repaired_origin,
        );
        *self.origin = repaired_origin;
        let (first, second) = peers.bodies_mut();
        let current = CurrentResidentProjection {
            process: self.process,
            monitor_tags: self.monitor_tags,
        };
        let value = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            visit(current, first, second)
        }));
        peers.restore();
        peers.commit_current_origin(
            self.address,
            self.lease_generation,
            repaired_origin,
            original_origin,
        );
        *self.origin = original_origin;
        match value {
            Ok(value) => Ok(Some(value)),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    pub(crate) fn admit_beam_child(
        &mut self,
        state: &mut ProcessState,
        parent: &Pid,
        opts: SpawnOpts,
        intent: SpawnIntent,
        linked: bool,
    ) -> Result<Option<Pid>, SpawnLimitError> {
        self.prevalidate().map_err(|_| SpawnLimitError)?;
        if !self.addresses_pid(parent) {
            return if linked {
                Ok(None)
            } else {
                Err(SpawnLimitError)
            };
        }
        let reserved = state.reserve_child_process(opts, self.store.home())?;
        let (mut candidate, mut publication) = reserved
            .into_runtime_admission()
            .map_err(|_| SpawnLimitError)?;
        let prepared_parent = candidate.prepare_beam_child(self.process, linked)?;
        let child = candidate.pid().clone();
        #[cfg(all(test, feature = "test-observability"))]
        let fail_publication = std::mem::take(&mut self.store.fail_next_beam_child_publication);
        let seat = match self.store.prepare_runtime_seat(
            candidate,
            &publication,
            ResidentExecution::PendingSpawn(PendingPlan::Beam(intent)),
            InitialMembership::Parked,
        ) {
            Ok(seat) => seat,
            Err(_) => {
                prepared_parent.discard(self.process);
                return Err(SpawnLimitError);
            }
        };
        let resident = seat.install();
        let applied_parent = prepared_parent.apply(self.process);
        #[cfg(all(test, feature = "test-observability"))]
        if fail_publication {
            publication.corrupt_private_publication_for_test();
        }
        if !publication.try_publish() {
            return Err(SpawnLimitError);
        }
        let _ = resident.commit();
        applied_parent.commit();
        Ok(Some(child))
    }

    pub(crate) fn admit_boundary_beam_child(
        &mut self,
        state: &mut ProcessState,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Pid, SpawnLimitError> {
        self.prevalidate().map_err(|_| SpawnLimitError)?;
        self.store.admit_boundary_beam_child(state, opts, intent)
    }
}

/// Allocation-free temporary owner of one peer withdrawn under a run lease.
///
/// Withdrawal is same-owner body access: the peer stays resident on this
/// scheduler and its exact queue position is restored on drop. It is not
/// movement, and nothing here transfers residency to another owner.
struct PeerWithdrawal<'store> {
    store: &'store mut ResidentStore,
    address: ResidentAddress,
    lease_generation: LeaseGeneration,
    origin: LeaseOrigin,
    body: Option<Box<ResidentBody>>,
    _thread_bound: PhantomData<Rc<()>>,
}

/// Allocation-free temporary owner of two peers withdrawn under one lease.
///
/// Same-owner access like [`PeerWithdrawal`], for the operations that need two
/// bodies at once. Both peers keep their residency and their queue adjacency.
struct PeerPairWithdrawal<'store> {
    store: &'store mut ResidentStore,
    first: WithdrawnPeer,
    second: WithdrawnPeer,
    _thread_bound: PhantomData<Rc<()>>,
}

struct WithdrawnPeer {
    address: ResidentAddress,
    lease_generation: LeaseGeneration,
    origin: LeaseOrigin,
    body: Option<Box<ResidentBody>>,
}

impl<'store> PeerPairWithdrawal<'store> {
    fn new(
        store: &'store mut ResidentStore,
        first: ResidentAddress,
        second: ResidentAddress,
    ) -> Result<Self, ResidentSeatError> {
        if store.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        store.prevalidate_address(first)?;
        store.prevalidate_address(second)?;
        Self::prevalidate_leasable(store, first)?;
        Self::prevalidate_leasable(store, second)?;
        let first_lease = store.next_lease_generation;
        let second_lease = LeaseGeneration(
            first_lease
                .0
                .checked_add(1)
                .ok_or(ResidentSeatError::LeaseGenerationExhausted)?,
        );
        let next = LeaseGeneration(
            second_lease
                .0
                .checked_add(1)
                .ok_or(ResidentSeatError::LeaseGenerationExhausted)?,
        );

        let first = Self::withdraw_prevalidated(store, first, first_lease);
        // The first unlink updates an adjacent second peer's exact gap. Save
        // that current gap so reverse restoration reconstructs the original
        // lane without synthesizing adjacency.
        let second = Self::withdraw_prevalidated(store, second, second_lease);
        store.next_lease_generation = next;
        Ok(Self {
            store,
            first,
            second,
            _thread_bound: PhantomData,
        })
    }

    fn prevalidate_leasable(
        store: &ResidentStore,
        address: ResidentAddress,
    ) -> Result<(), ResidentSeatError> {
        match store.arena[address.slot.index()].membership {
            Membership::Parked => Ok(()),
            Membership::Queued(gap) => store.prevalidate_gap(address.slot, gap),
            Membership::Leased { .. }
            | Membership::Closing { .. }
            | Membership::Vacant { .. }
            | Membership::RecoveryPending { .. } => Err(ResidentSeatError::StaleDirectory),
        }
    }

    fn withdraw_prevalidated(
        store: &mut ResidentStore,
        address: ResidentAddress,
        lease_generation: LeaseGeneration,
    ) -> WithdrawnPeer {
        let origin = match store.arena[address.slot.index()].membership {
            Membership::Parked => LeaseOrigin::Parked,
            Membership::Queued(gap) => {
                store
                    .prevalidate_gap(address.slot, gap)
                    .expect("a previously validated peer gap remains coherent");
                store.unlink_queued_prevalidated(address.slot);
                LeaseOrigin::Queued(gap)
            }
            _ => unreachable!("a prevalidated peer is leasable"),
        };
        let body = store.arena[address.slot.index()]
            .body
            .take()
            .expect("a prevalidated peer owns its body");
        store.arena[address.slot.index()].membership = Membership::Leased {
            lease: lease_generation,
            origin,
        };
        WithdrawnPeer {
            address,
            lease_generation,
            origin,
            body: Some(body),
        }
    }

    fn bodies_mut(&mut self) -> (&mut ResidentBody, &mut ResidentBody) {
        let first = self
            .first
            .body
            .as_deref_mut()
            .expect("an armed peer pair owns its first body");
        let second = self
            .second
            .body
            .as_deref_mut()
            .expect("an armed peer pair owns its second body");
        (first, second)
    }

    fn restore(&mut self) {
        Self::restore_one(self.store, &mut self.second);
        Self::restore_one(self.store, &mut self.first);
    }

    fn commit_current_origin(
        &mut self,
        address: ResidentAddress,
        lease: LeaseGeneration,
        expected: LeaseOrigin,
        replacement: LeaseOrigin,
    ) {
        let slot = &mut self.store.arena[address.slot.index()];
        assert_eq!(
            slot.membership,
            Membership::Leased {
                lease,
                origin: expected,
            },
            "a paired withdrawal retains the current lease gap"
        );
        assert!(slot.body.is_none());
        slot.membership = Membership::Leased {
            lease,
            origin: replacement,
        };
    }

    fn restore_one(store: &mut ResidentStore, peer: &mut WithdrawnPeer) {
        let Some(body) = peer.body.take() else {
            return;
        };
        store
            .prevalidate_extracted(peer.address, &body)
            .expect("a paired peer retains exact lifecycle authority");
        let slot = &store.arena[peer.address.slot.index()];
        assert_eq!(
            slot.membership,
            Membership::Leased {
                lease: peer.lease_generation,
                origin: peer.origin,
            }
        );
        assert!(slot.body.is_none());
        if let LeaseOrigin::Queued(gap) = peer.origin {
            store
                .prevalidate_withdrawn_gap(peer.address.slot, gap)
                .expect("paired peer queue adjacency remains restorable");
        }
        store.arena[peer.address.slot.index()].body = Some(body);
        match peer.origin {
            LeaseOrigin::Parked => {
                store.arena[peer.address.slot.index()].membership = Membership::Parked;
            }
            LeaseOrigin::Queued(gap) => store.restore_gap(peer.address.slot, gap),
        }
    }
}

impl Drop for PeerPairWithdrawal<'_> {
    fn drop(&mut self) {
        self.restore();
    }
}

fn repair_origin_after_peer_withdrawal(
    current_origin: LeaseOrigin,
    peer_slot: SlotId,
    peer_origin: LeaseOrigin,
) -> Result<LeaseOrigin, ResidentSeatError> {
    let LeaseOrigin::Queued(mut current) = current_origin else {
        return Ok(current_origin);
    };
    let LeaseOrigin::Queued(peer) = peer_origin else {
        return Ok(current_origin);
    };
    if current.lane != peer.lane {
        return Ok(current_origin);
    }
    if current.prev == peer_slot {
        if peer.next != current.next {
            return Err(ResidentSeatError::StaleDirectory);
        }
        current.prev = peer.prev;
    }
    if current.next == peer_slot {
        if peer.prev != current.prev {
            return Err(ResidentSeatError::StaleDirectory);
        }
        current.next = peer.next;
    }
    Ok(LeaseOrigin::Queued(current))
}

impl<'store> PeerWithdrawal<'store> {
    fn new(
        store: &'store mut ResidentStore,
        address: ResidentAddress,
    ) -> Result<Self, ResidentSeatError> {
        if store.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        store.prevalidate_address(address)?;
        let origin = match store.arena[address.slot.index()].membership {
            Membership::Parked => LeaseOrigin::Parked,
            Membership::Queued(gap) => {
                store.prevalidate_gap(address.slot, gap)?;
                LeaseOrigin::Queued(gap)
            }
            Membership::Leased { .. }
            | Membership::Closing { .. }
            | Membership::Vacant { .. }
            | Membership::RecoveryPending { .. } => {
                return Err(ResidentSeatError::StaleDirectory);
            }
        };
        let lease = store.next_lease_generation;
        let next = LeaseGeneration(
            lease
                .0
                .checked_add(1)
                .ok_or(ResidentSeatError::LeaseGenerationExhausted)?,
        );
        if matches!(origin, LeaseOrigin::Queued(_)) {
            store.unlink_queued_prevalidated(address.slot);
        }
        let body = store.arena[address.slot.index()]
            .body
            .take()
            .expect("a prevalidated peer owns its body");
        store.arena[address.slot.index()].membership = Membership::Leased { lease, origin };
        store.next_lease_generation = next;
        Ok(Self {
            store,
            address,
            lease_generation: lease,
            origin,
            body: Some(body),
            _thread_bound: PhantomData,
        })
    }

    fn body_mut(&mut self) -> &mut ResidentBody {
        self.body
            .as_deref_mut()
            .expect("an armed peer withdrawal owns its body")
    }

    fn finish(
        &mut self,
        disposition: PeerDisposition,
        current_address: ResidentAddress,
        current_lease: LeaseGeneration,
        current_origin: &mut LeaseOrigin,
    ) -> Result<(), ResidentSeatError> {
        match disposition {
            PeerDisposition::Restore => {
                self.restore();
                Ok(())
            }
            PeerDisposition::Parked => {
                self.prevalidate()?;
                let repaired = self.repair_current_origin_after_withdrawal(*current_origin)?;
                self.commit_current_origin(
                    current_address,
                    current_lease,
                    current_origin,
                    repaired,
                );
                let body = self
                    .body
                    .take()
                    .expect("an armed peer withdrawal owns its body");
                let slot = &mut self.store.arena[self.address.slot.index()];
                slot.body = Some(body);
                slot.membership = Membership::Parked;
                Ok(())
            }
            PeerDisposition::Queued { front } => {
                self.prevalidate()?;
                let removed = self.repair_current_origin_after_withdrawal(*current_origin)?;
                let priority = self
                    .body
                    .as_ref()
                    .expect("an armed peer withdrawal owns its body")
                    .execution
                    .priority(
                        &self
                            .body
                            .as_ref()
                            .expect("an armed peer withdrawal owns its body")
                            .process,
                    );
                let plan = self.store.prevalidate_enqueue(priority, front)?;
                let repaired = self.repair_current_origin_after_enqueue(removed, plan)?;
                self.commit_current_origin(
                    current_address,
                    current_lease,
                    current_origin,
                    repaired,
                );
                let body = self
                    .body
                    .take()
                    .expect("an armed peer withdrawal owns its body");
                let slot = &mut self.store.arena[self.address.slot.index()];
                slot.body = Some(body);
                slot.membership = Membership::Parked;
                self.store.enqueue_prevalidated(self.address.slot, plan);
                Ok(())
            }
            #[cfg(test)]
            PeerDisposition::Close => {
                self.prevalidate()?;
                let repaired = self.repair_current_origin_after_withdrawal(*current_origin)?;
                if self
                    .body
                    .as_ref()
                    .expect("an armed peer withdrawal owns its body")
                    .execution
                    .has_external_attachment()
                {
                    return Err(ResidentSeatError::StaleDirectory);
                }
                let claim = self
                    .store
                    .directory
                    .claim_resident_close(
                        &self
                            .body
                            .as_ref()
                            .expect("an armed peer withdrawal owns its body")
                            .process
                            .pid,
                        self.address.directory,
                    )
                    .ok_or(ResidentSeatError::StaleDirectory)?;
                self.commit_current_origin(
                    current_address,
                    current_lease,
                    current_origin,
                    repaired,
                );
                self.body
                    .as_mut()
                    .expect("an armed peer withdrawal owns its body")
                    .process
                    .transition_to_exited();
                let body = self
                    .body
                    .take()
                    .expect("an armed peer withdrawal owns its body");
                self.store.arena[self.address.slot.index()].membership = Membership::Closing {
                    lease: self.lease_generation,
                    origin: self.origin,
                };
                let dropped = drop_terminal_resident_body(body);
                self.store.retire_closed_slot(self.address);
                assert!(
                    claim.finish(),
                    "a peer close retains its exact directory generation"
                );
                if let Err(payload) = dropped {
                    std::panic::resume_unwind(payload);
                }
                Ok(())
            }
        }
    }

    fn repair_current_origin_after_withdrawal(
        &self,
        current_origin: LeaseOrigin,
    ) -> Result<LeaseOrigin, ResidentSeatError> {
        let LeaseOrigin::Queued(mut current) = current_origin else {
            return Ok(current_origin);
        };
        let LeaseOrigin::Queued(peer) = self.origin else {
            return Ok(current_origin);
        };
        if current.lane != peer.lane {
            return Ok(current_origin);
        }
        if current.prev == self.address.slot {
            if peer.next != current.next {
                return Err(ResidentSeatError::StaleDirectory);
            }
            current.prev = peer.prev;
        }
        if current.next == self.address.slot {
            if peer.prev != current.prev {
                return Err(ResidentSeatError::StaleDirectory);
            }
            current.next = peer.next;
        }
        Ok(LeaseOrigin::Queued(current))
    }

    fn repair_current_origin_after_enqueue(
        &self,
        current_origin: LeaseOrigin,
        plan: EnqueuePlan,
    ) -> Result<LeaseOrigin, ResidentSeatError> {
        let LeaseOrigin::Queued(mut current) = current_origin else {
            return Ok(current_origin);
        };
        if current.lane != plan.lane {
            return Ok(current_origin);
        }
        if plan.front && current.prev == SlotId::NONE {
            if plan.endpoint != current.next {
                return Err(ResidentSeatError::StaleDirectory);
            }
            current.prev = self.address.slot;
        } else if !plan.front && current.next == SlotId::NONE {
            if plan.endpoint != current.prev {
                return Err(ResidentSeatError::StaleDirectory);
            }
            current.next = self.address.slot;
        }
        Ok(LeaseOrigin::Queued(current))
    }

    fn commit_current_origin(
        &mut self,
        current_address: ResidentAddress,
        current_lease: LeaseGeneration,
        current_origin: &mut LeaseOrigin,
        replacement: LeaseOrigin,
    ) {
        let slot = &mut self.store.arena[current_address.slot.index()];
        assert_eq!(
            slot.membership,
            Membership::Leased {
                lease: current_lease,
                origin: *current_origin,
            },
            "the current lease retains its saved queue gap"
        );
        assert!(slot.body.is_none());
        slot.membership = Membership::Leased {
            lease: current_lease,
            origin: replacement,
        };
        *current_origin = replacement;
    }

    fn prevalidate(&self) -> Result<(), ResidentSeatError> {
        let body = self
            .body
            .as_ref()
            .expect("an armed peer withdrawal owns its body");
        self.store.prevalidate_extracted(self.address, body)?;
        let slot = &self.store.arena[self.address.slot.index()];
        if slot.membership
            != (Membership::Leased {
                lease: self.lease_generation,
                origin: self.origin,
            })
            || slot.body.is_some()
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    fn restore(&mut self) {
        let Some(body) = self.body.take() else {
            return;
        };
        self.store
            .prevalidate_extracted(self.address, &body)
            .expect("a peer withdrawal retains exact lifecycle authority");
        let slot = &self.store.arena[self.address.slot.index()];
        assert_eq!(
            slot.membership,
            Membership::Leased {
                lease: self.lease_generation,
                origin: self.origin,
            }
        );
        assert!(slot.body.is_none());
        if let LeaseOrigin::Queued(gap) = self.origin {
            self.store
                .prevalidate_withdrawn_gap(self.address.slot, gap)
                .expect("peer queue adjacency cannot change during a body-only visit");
        }
        self.store.arena[self.address.slot.index()].body = Some(body);
        match self.origin {
            LeaseOrigin::Parked => {
                self.store.arena[self.address.slot.index()].membership = Membership::Parked;
            }
            LeaseOrigin::Queued(gap) => self.store.restore_gap(self.address.slot, gap),
        }
    }
}

impl Drop for PeerWithdrawal<'_> {
    fn drop(&mut self) {
        self.restore();
    }
}

/// Consuming terminal owner for one resident selected under its lease.
///
/// This is the two-phase terminal close: the lease claims `Closing`, the body
/// is destroyed field by field under containment, the directory publishes
/// `Dead`, and the `+P` seat is released exactly once. A close ends a
/// resident; it never hands one to another owner.
pub(crate) struct CloseTransaction<'store> {
    store: &'store mut ResidentStore,
    address: ResidentAddress,
    body: Option<Box<ResidentBody>>,
    directory_claim: Option<ResidentCloseClaim>,
    _thread_bound: PhantomData<Rc<()>>,
}

impl CloseTransaction<'_> {
    pub(crate) fn body(&self) -> &ResidentBody {
        self.body
            .as_deref()
            .expect("an armed close owns its resident body")
    }

    pub(crate) fn body_mut(&mut self) -> &mut ResidentBody {
        self.body
            .as_deref_mut()
            .expect("an armed close owns its resident body")
    }

    pub(crate) fn take_startup_cleanup(&mut self) -> Option<ExactChildCleanup> {
        self.body_mut().startup_cleanup.take()
    }

    pub(crate) fn finish(self) {
        let dropped = self.finish_contained();
        if let Err(payload) = dropped {
            std::panic::resume_unwind(payload);
        }
    }

    /// Finish resident destruction and directory retirement without resuming
    /// a contained destructor panic.
    ///
    /// Composite terminal ownership uses the result to preserve an earlier
    /// callback or detached-payload panic while still publishing `Dead` and
    /// releasing `+P`. The ordinary [`Self::finish`] surface retains its
    /// current resume-on-return behavior.
    pub(crate) fn finish_contained(mut self) -> std::thread::Result<()> {
        self.finish_inner()
    }

    fn finish_inner(&mut self) -> std::thread::Result<()> {
        let dropped = self.body.take().map_or(Ok(()), drop_terminal_resident_body);
        if self.directory_claim.is_some() {
            self.store.retire_closed_slot(self.address);
            let claim = self
                .directory_claim
                .take()
                .expect("an armed close transaction retains exact PID authority");
            assert!(
                claim.finish(),
                "an exact retired resident publishes Dead and releases +P"
            );
        }
        dropped
    }
}

fn drop_terminal_resident_body(body: Box<ResidentBody>) -> std::thread::Result<()> {
    let ResidentBody {
        #[cfg(test)]
        terminal_status_drop_probe,
        #[cfg(test)]
        drop_probe,
        execution,
        monitor_tags,
        startup_cleanup,
        startup_drive_gate,
        pending_self_gc: _,
        pending_self_system_task: _,
        pending_self_signal_drain: _,
        process,
    } = *body;
    let mut first = None;
    #[cfg(test)]
    if let Some(observed) = terminal_status_drop_probe.as_ref() {
        let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert_eq!(
                process.status,
                ProcessStatus::Exited,
                "terminal resident destruction starts only after Exited"
            );
            observed.store(true, std::sync::atomic::Ordering::Release);
        }));
        first = checked.err();
    }
    #[cfg(test)]
    catch_terminal_drop(terminal_status_drop_probe, &mut first);
    #[cfg(test)]
    catch_terminal_drop(drop_probe, &mut first);
    catch_terminal_drop(execution, &mut first);
    catch_terminal_drop(monitor_tags, &mut first);
    catch_terminal_drop(startup_cleanup, &mut first);
    catch_terminal_drop(startup_drive_gate, &mut first);
    catch_terminal_drop(process, &mut first);
    first.map_or(Ok(()), Err)
}

fn catch_terminal_drop<T>(value: T, first: &mut Option<Box<dyn std::any::Any + Send>>) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value)));
    if first.is_none() {
        *first = result.err();
    }
}

impl Drop for CloseTransaction<'_> {
    fn drop(&mut self) {
        if self.body.is_none() && self.directory_claim.is_none() {
            return;
        }
        let _ = self.finish_inner();
    }
}

// These ambiguity proofs fail to compile if any independently movable owner
// gains `Send`. Only the complete Scheduler or ProcessKernel ownership graph
// retains the audited one-time move certification.
const _: fn() = || {
    trait AmbiguousIfSend<A> {
        fn probe() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<u8> for T {}

    let _ = <ResidentStore as AmbiguousIfSend<_>>::probe;
    let _ = <RunLease<'static> as AmbiguousIfSend<_>>::probe;
    #[cfg(feature = "beam")]
    let _ = <ActiveBeamLeaseScope<'static> as AmbiguousIfSend<_>>::probe;
    #[cfg(feature = "beam")]
    let _ = <ActiveBeamResidentScope<'static> as AmbiguousIfSend<_>>::probe;
    let _ = <PeerWithdrawal<'static> as AmbiguousIfSend<_>>::probe;
    let _ = <CloseTransaction<'static> as AmbiguousIfSend<_>>::probe;
};

#[cfg(test)]
mod tests {
    #[cfg(feature = "beam")]
    use std::mem::size_of;
    use std::sync::Arc;

    use dreamvm_atom_table::AtomTable;
    #[cfg(feature = "beam")]
    use dreamvm_interp::ProcessImpl as InterpreterProcess;
    #[cfg(feature = "beam")]
    use dreamvm_ir::{DreamModule, Instruction, Label, LabelOffsets};
    use dreamvm_process::{
        PendingWorkDefaultsStore, ProcessLimit, ProcessState, ProcessTable, SpawnDefaultsStore,
        SpawnOpts,
    };

    use super::*;

    struct Fixture {
        table: ProcessTable,
        store: ResidentStore,
    }

    impl Fixture {
        fn new() -> Self {
            let table = ProcessTable::new(Arc::new(AtomTable::default()));
            let mut store = ResidentStore::new(
                table.identity_domain().clone(),
                table.pid_directory_handle(),
                0,
            );
            store
                .claim_current_thread()
                .expect("the fixture starts on its final thread");
            Self { table, store }
        }

        fn body(
            &mut self,
            priority: ProcessPriority,
        ) -> (Pid, DirectoryGeneration, Box<ResidentBody>) {
            let pid = self.table.spawn(SpawnOpts::default());
            let generation = self
                .table
                .pid_directory_handle()
                .directory_generation(&pid)
                .expect("the directory fixture owns the resident");
            // The retained table process keeps a real directory publication
            // alive. The store receives an independent constructed payload, so
            // this proof does not need a production extraction adapter.
            let mut process = Process::new_with_defaults(
                self.table.identity_domain().clone(),
                pid.clone(),
                SpawnOpts::default(),
                &self.table.spawn_defaults().get(),
            );
            process.flags.priority = priority;
            (
                pid,
                generation,
                ResidentBody::new(
                    process,
                    ResidentExecution::Active(ActiveExecution::Taskless),
                ),
            )
        }

        fn seat(
            &mut self,
            priority: ProcessPriority,
            membership: InitialMembership,
        ) -> (Pid, ResidentAddress) {
            let (pid, generation, body) = self.body(priority);
            let prepared = self
                .store
                .prepare_seat(&pid, generation, None, &body.process)
                .expect("the real directory observation is current");
            let address = match prepared.publish(body, membership) {
                Ok(address) => address,
                Err((_, _)) => panic!("the taskless body matches its process"),
            };
            (pid, address)
        }

        fn queue_state(&self) -> ([Lane; 3], Vec<Membership>) {
            (
                self.store.lanes,
                self.store
                    .arena
                    .iter()
                    .map(|slot| slot.membership)
                    .collect(),
            )
        }

        fn corrupt_normal_endpoint(&mut self, front: bool) {
            let lane = self.store.lanes[QueueLane::Normal.index()];
            let endpoint = if front { lane.head } else { lane.tail };
            let Membership::Queued(mut gap) = self.store.arena[endpoint.index()].membership else {
                panic!("the selected endpoint must be queued")
            };
            if front {
                gap.prev = lane.tail;
            } else {
                gap.next = lane.head;
            }
            self.store.arena[endpoint.index()].membership = Membership::Queued(gap);
        }

        #[cfg(feature = "test-observability")]
        fn seat_owned(
            &mut self,
            priority: ProcessPriority,
            membership: InitialMembership,
        ) -> (Pid, ResidentAddress) {
            let (pid, generation) = self
                .table
                .pid_directory_handle()
                .publish_observation_fixture()
                .expect("fixture directory admission");
            let mut process = Process::new_with_defaults(
                self.table.identity_domain().clone(),
                pid.clone(),
                SpawnOpts::default(),
                &self.table.spawn_defaults().get(),
            );
            process.flags.priority = priority;
            let body = ResidentBody::new(
                process,
                ResidentExecution::Active(ActiveExecution::Taskless),
            );
            let prepared = self
                .store
                .prepare_seat(&pid, generation, None, &body.process)
                .expect("the fixture owns the exact published row");
            let address = prepared
                .publish(body, membership)
                .unwrap_or_else(|_| panic!("the taskless body matches its process"));
            (pid, address)
        }
    }

    #[cfg(feature = "beam")]
    fn active_beam_task(pid: &Pid, atoms: &AtomTable) -> Task<crate::LatencyPolicy> {
        let module_name = atoms.intern("active_beam_lease").expect("atom capacity");
        let module = Arc::new(DreamModule::with_defaults(
            module_name,
            vec![],
            vec![Instruction::Return],
            LabelOffsets::from_iter([(Label(1), 0)]),
        ));
        Task::new(
            pid.clone(),
            InterpreterProcess::new(pid.clone()),
            module,
            crate::Priority::Normal,
        )
    }

    #[cfg(feature = "beam")]
    fn install_active_beam(lease: &mut RunLease<'_>, atoms: &AtomTable) {
        let task = active_beam_task(&lease.process().pid, atoms);
        lease.body_mut().execution = ResidentExecution::Active(ActiveExecution::Beam {
            execution: Box::new(task),
            parked_parent: None,
        });
    }

    fn runtime_state_and_store(home: usize) -> (ProcessState, ResidentStore) {
        runtime_state_and_store_with_limit(home, 1)
    }

    fn runtime_state_and_store_with_limit(
        home: usize,
        limit: u32,
    ) -> (ProcessState, ResidentStore) {
        let atoms = Arc::new(AtomTable::default());
        let state = ProcessState::new_with_runtime_limits(
            atoms,
            Arc::new(SpawnDefaultsStore::new()),
            Arc::new(PendingWorkDefaultsStore::new()),
            ProcessLimit::new(limit).expect("the fixture process limit is valid"),
        );
        let store = ResidentStore::new(
            state.identity_domain().clone(),
            state.pid_directory_handle(),
            home,
        );
        (state, store)
    }

    #[cfg(feature = "beam")]
    #[test]
    fn active_beam_scope_splits_task_current_process_and_peer_store() {
        let mut fixture = Fixture::new();
        let (current, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let (peer, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let mut lease = fixture.store.lease(address).expect("current resident");
        install_active_beam(&mut lease, fixture.table.atom_table());

        lease
            .with_active_beam(|scope| {
                let (task, mut residents) = scope.into_parts();
                assert_eq!(residents.address(), address);
                assert_eq!(residents.process().pid, current);
                assert_eq!(
                    residents.terminal_attachment(),
                    ResidentTerminalAttachment::None
                );
                task.priority = crate::Priority::High;
                residents.process_mut().flags.trap_exit = true;
                assert!(
                    residents
                        .with_peer_process_mut(&peer, |_, peer| {
                            peer.flags.trap_exit = true;
                            ((), PeerDisposition::Restore)
                        })
                        .expect("peer identity is coherent")
                        .is_some()
                );
            })
            .expect("the resident owns active BEAM execution");
        lease.finish_parked();

        let mut lease = fixture
            .store
            .lease_pid(&current)
            .expect("current identity")
            .expect("current resident restored");
        lease
            .with_active_beam(|scope| {
                let (task, residents) = scope.into_parts();
                assert_eq!(task.priority, crate::Priority::High);
                assert!(residents.process().flags.trap_exit);
            })
            .expect("the active task stays installed without a placeholder");
        lease.finish_parked();
        let peer = fixture
            .store
            .lease_pid(&peer)
            .expect("peer identity")
            .expect("peer resident restored");
        assert!(peer.process().flags.trap_exit);
        peer.finish_parked();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn active_beam_scope_rejects_every_other_execution_without_mutation() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let generation = address.directory_generation();
        let host = HostAttachmentKey::validated(fixture.table.identity_domain(), &pid, generation)
            .expect("fixture host key");
        let fiber = FiberAttachmentKey::validated(
            fixture.table.identity_domain(),
            &pid,
            generation,
            FiberAttachmentGeneration::INITIAL,
        )
        .expect("fixture fiber key");
        let cases = [
            (
                ResidentExecution::PendingSpawn(PendingPlan::Beam(test_spawn_intent())),
                ResidentExecutionKind::PendingSpawn,
            ),
            (
                ResidentExecution::Active(ActiveExecution::Taskless),
                ResidentExecutionKind::Taskless,
            ),
            (
                ResidentExecution::Active(ActiveExecution::RustHost(host)),
                ResidentExecutionKind::RustHost,
            ),
            (
                ResidentExecution::Active(ActiveExecution::Fiber(fiber)),
                ResidentExecutionKind::Fiber,
            ),
        ];

        for (execution, expected) in cases {
            let mut lease = fixture.store.lease(address).expect("current resident");
            lease.body_mut().execution = execution;
            let status = lease.process().status.clone();
            assert_eq!(
                lease.with_active_beam(|_| panic!("a non-BEAM variant cannot project")),
                Err(expected)
            );
            assert_eq!(lease.process().status, status);
            assert_eq!(lease.body().execution.kind(), expected);
            lease.finish_parked();
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn active_beam_scope_panic_recovers_the_exact_fifo_position() {
        let mut fixture = Fixture::new();
        let (first, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (current, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (third, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let mut lease = fixture.store.lease(address).expect("middle resident");
        install_active_beam(&mut lease, fixture.table.atom_table());

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = lease.with_active_beam(|scope| {
                let (task, _) = scope.into_parts();
                task.priority = crate::Priority::High;
                panic!("injected active BEAM callback panic");
            });
        }));
        assert!(result.is_err());
        drop(lease);
        assert!(
            fixture
                .store
                .restore_one_recovery()
                .expect("exact recovery")
        );

        for expected in [first, current, third] {
            let lease = fixture
                .store
                .dequeue()
                .expect("queue remains coherent")
                .expect("expected queued resident");
            assert_eq!(lease.process().pid, expected);
            lease.finish_parked();
        }
    }

    #[cfg(feature = "beam")]
    fn test_spawn_intent() -> SpawnIntent {
        SpawnIntent::BadFunTuple {
            tuple: OffHeapTerm::detach(&dreamvm_term::Term::atom(erly_symbols::Atom::known(
                "child",
            ))),
        }
    }

    fn publish_runtime_taskless(
        state: &mut ProcessState,
        store: &mut ResidentStore,
    ) -> (Pid, DirectoryGeneration) {
        let reserved = state
            .reserve_direct_process(SpawnOpts::default(), store.home())
            .expect("reserve private active process");
        let (candidate, mut publication) = reserved.into_runtime_admission().unwrap();
        let pid = candidate.pid().clone();
        let generation = candidate.directory_generation();
        let seat = store
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::Active(ActiveExecution::Taskless),
                InitialMembership::Parked,
            )
            .expect("the matching runtime seat preflights");
        let resident = seat.install();
        assert!(publication.try_publish());
        let _ = resident.commit();
        (pid, generation)
    }

    #[test]
    fn exit_effect_capacity_combines_gc_and_code_check_cohorts() {
        let (mut state, mut store) = runtime_state_and_store(0);
        let (pid, _) = publish_runtime_taskless(&mut state, &mut store);
        store.claim_current_thread().unwrap();
        let requester = pid.clone();
        let mut lease = store.lease_pid(&pid).unwrap().unwrap();
        lease
            .process_mut()
            .push_pending_system_gc(dreamvm_process::PendingSystemGc {
                requester: requester.clone(),
                request_id: OffHeapTerm::detach(&dreamvm_term::Term::int(1)),
            });
        lease.process_mut().push_pending_system_code_check(
            dreamvm_process::PendingSystemCodeCheck {
                requester,
                request_id: OffHeapTerm::detach(&dreamvm_term::Term::int(2)),
                module: dreamvm_term::AtomIndex::pack(erly_symbols::Atom::known("mod"), 0, 0),
            },
        );

        let prepared = lease.prepare_exit_effects().expect("combined capacity");
        let (staged, prepared_signals) = lease
            .process_mut()
            .prepare_exit_ingress()
            .expect("empty ingress preflights");
        assert!(staged.is_empty());
        let prepared_signals = lease.process().capture_exit_signals(prepared_signals);
        let effects = lease.capture_exit_effects(
            dreamvm_process::ExitStatusReason { is_normal: true },
            prepared,
            prepared_signals,
        );
        assert_eq!(effects.failed_system_tasks.len(), 2);
        lease.finish_parked();
    }

    #[test]
    fn initial_route_adoption_is_store_first_and_rollback_armed() {
        let (mut state, mut store) = runtime_state_and_store(2);
        let directory = state.pid_directory_handle();
        let (pid, generation) = publish_runtime_taskless(&mut state, &mut store);
        assert_eq!(store.observe(&pid).unwrap().unwrap().route, None);
        let _ = directory.enable_inbox_routes();
        let producer = store
            .arena
            .iter()
            .find_map(|slot| slot.body.as_ref())
            .expect("the resident body remains seated")
            .process
            .inbox
            .producer();

        let directory_route = directory
            .prepare_initial_route(&pid, generation, 2, producer)
            .expect("the exact directory row preflights");
        let resident_route = store
            .install_initial_route(&pid, generation, 2)
            .expect("the exact resident slot adopts the initial epoch");
        drop(directory_route);
        drop(resident_route);
        let slot = *store
            .index
            .get(&ResidentKey::from_pid(&store.identity_domain, &pid).unwrap())
            .unwrap();
        assert_eq!(store.arena[slot.index()].route_epoch, None);

        let producer = store
            .arena
            .iter()
            .find_map(|slot| slot.body.as_ref())
            .unwrap()
            .process
            .inbox
            .producer();
        let directory_route = directory
            .prepare_initial_route(&pid, generation, 2, producer)
            .unwrap();
        let resident_route = store.install_initial_route(&pid, generation, 2).unwrap();
        directory_route.publish();
        resident_route.commit();
        assert_eq!(
            store.observe(&pid).unwrap().unwrap().route,
            Some(RouteEpoch::INITIAL)
        );
        let route = directory
            .resolve_route(&pid)
            .expect("the route publishes last");
        assert!(matches!(
            route.state(),
            ResolvedPidRouteState::Active { home: 2 }
        ));
    }

    #[cfg(feature = "beam")]
    #[test]
    fn beam_child_admission_joins_parent_pending_index_and_directory() {
        let (mut state, mut store) = runtime_state_and_store_with_limit(0, 2);
        let (parent, parent_generation) = publish_runtime_taskless(&mut state, &mut store);
        // The child's directory row carries a route only when the VM enabled
        // inbox routes, and a route-enabled VM expects every resident row to
        // carry one, so the already-seated parent adopts its initial route
        // first.
        let directory = state.pid_directory_handle();
        state.install_inbox_directory(directory.enable_inbox_routes());
        let producer = store
            .arena
            .iter()
            .find_map(|slot| slot.body.as_ref())
            .expect("the parent body remains seated")
            .process
            .inbox
            .producer();
        let directory_route = directory
            .prepare_initial_route(&parent, parent_generation, 0, producer)
            .expect("the exact parent row preflights");
        let resident_route = store
            .install_initial_route(&parent, parent_generation, 0)
            .expect("the exact parent slot adopts the initial epoch");
        directory_route.publish();
        resident_route.commit();
        store.claim_current_thread().unwrap();
        let mut parent_lease = store
            .lease_pid(&parent)
            .unwrap()
            .expect("the parent is resident");
        parent_lease.process_mut().flags.seq_trace_token =
            Some(dreamvm_process::SeqTraceToken::default());
        let child = parent_lease
            .admit_beam_child(
                &mut state,
                &parent,
                SpawnOpts::default(),
                test_spawn_intent(),
                true,
            )
            .unwrap()
            .expect("the exact parent admits a child");
        assert!(
            parent_lease
                .process()
                .rare_opt()
                .is_some_and(|rare| rare.links.contains(&child))
        );
        assert!(parent_lease.has_pending(PendingResidentKind::Spawn));
        let parent_token = parent_lease.process().flags.seq_trace_token.clone();
        parent_lease.finish_parked();
        assert!(matches!(
            state
                .pid_directory_handle()
                .resolve_route(&child)
                .unwrap()
                .state(),
            ResolvedPidRouteState::PendingSpawn { home: 0 }
        ));
        let child_lease = store
            .lease_pid(&child)
            .unwrap()
            .expect("the pending child body is seated");
        assert!(matches!(
            child_lease.body().execution,
            ResidentExecution::PendingSpawn(PendingPlan::Beam(_))
        ));
        assert_eq!(child_lease.process().flags.seq_trace_token, parent_token);
        child_lease.finish_parked();
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[test]
    fn false_beam_child_publication_rolls_back_parent_pending_and_admission() {
        let (mut state, mut store) = runtime_state_and_store_with_limit(0, 2);
        let (parent, _) = publish_runtime_taskless(&mut state, &mut store);
        store.claim_current_thread().unwrap();
        store.fail_next_beam_child_publication = true;
        let mut parent_lease = store
            .lease_pid(&parent)
            .unwrap()
            .expect("the parent is resident");
        parent_lease.process_mut().flags.seq_trace_token =
            Some(dreamvm_process::SeqTraceToken::default());
        let prior_token = parent_lease.process().flags.seq_trace_token.clone();
        assert!(
            parent_lease
                .admit_beam_child(
                    &mut state,
                    &parent,
                    SpawnOpts::default(),
                    test_spawn_intent(),
                    true,
                )
                .is_err()
        );
        assert!(
            parent_lease
                .process()
                .rare_opt()
                .is_none_or(|rare| rare.links.is_empty())
        );
        assert_eq!(parent_lease.process().flags.seq_trace_token, prior_token);
        assert!(!parent_lease.has_pending(PendingResidentKind::Spawn));
        parent_lease.finish_parked();
        let retry = state
            .reserve_child_process(SpawnOpts::default(), 0)
            .expect("failed publication restores the +P claim");
        drop(retry);
        assert_eq!(store.index.len(), 1);
    }

    #[test]
    fn runtime_admission_rejects_foreign_directory_home_phase_and_pair() {
        let (mut state, mut store) = runtime_state_and_store(0);
        let directory = state.pid_directory_handle();
        let (_foreign_state, mut foreign_store) = runtime_state_and_store(0);
        let reserved = state
            .reserve_direct_process(SpawnOpts::default(), 0)
            .expect("reserve private active process");
        let (candidate, publication) = reserved
            .into_runtime_admission()
            .expect("unbound state reservation enters runtime admission");
        assert!(matches!(
            foreign_store.prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::Active(ActiveExecution::Taskless),
                InitialMembership::Parked,
            ),
            Err(ResidentSeatError::AdmissionMismatch)
        ));
        drop(publication);

        let reserved = state
            .reserve_direct_process(SpawnOpts::default(), 0)
            .expect("foreign-directory rejection restores admission");
        let (candidate, publication) = reserved.into_runtime_admission().unwrap();
        let mut wrong_home =
            ResidentStore::new(state.identity_domain().clone(), Arc::clone(&directory), 1);
        assert!(matches!(
            wrong_home.prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::Active(ActiveExecution::Taskless),
                InitialMembership::Parked,
            ),
            Err(ResidentSeatError::AdmissionMismatch)
        ));
        drop(publication);

        let reserved = state
            .reserve_child_process(SpawnOpts::default(), 0)
            .expect("wrong-home rejection restores admission");
        let (candidate, publication) = reserved.into_runtime_admission().unwrap();
        assert!(matches!(
            store.prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::Active(ActiveExecution::Taskless),
                InitialMembership::Parked,
            ),
            Err(ResidentSeatError::AdmissionMismatch)
        ));
        drop(publication);

        let first = state
            .reserve_direct_process(SpawnOpts::default(), 0)
            .expect("phase rejection restores admission");
        let (first_candidate, first_publication) = first.into_runtime_admission().unwrap();
        drop(first_publication);
        let second = state
            .reserve_direct_process(SpawnOpts::default(), 0)
            .expect("dropped publication restores admission");
        let (second_candidate, second_publication) = second.into_runtime_admission().unwrap();
        assert!(matches!(
            store.prepare_runtime_seat(
                first_candidate,
                &second_publication,
                ResidentExecution::Active(ActiveExecution::Taskless),
                InitialMembership::Parked,
            ),
            Err(ResidentSeatError::AdmissionMismatch)
        ));
        drop(second_candidate);
        drop(second_publication);
        // The fixture limit is one process, so a further reservation succeeds
        // only when every rejected admission released its `+P` seat.
        drop(
            state
                .reserve_direct_process(SpawnOpts::default(), 0)
                .expect("every rejected admission releases its +P seat"),
        );
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn false_private_publication_rolls_back_resident_before_admission() {
        let (mut state, mut store) = runtime_state_and_store(0);
        let directory = state.pid_directory_handle();
        let reserved = state
            .reserve_direct_process(SpawnOpts::default(), 0)
            .expect("reserve private active process");
        let (candidate, mut publication) = reserved.into_runtime_admission().unwrap();
        let pid = candidate.pid().clone();
        let seat = store
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::Active(ActiveExecution::Taskless),
                InitialMembership::Parked,
            )
            .expect("the matching private seat preflights");
        let resident = seat.install();
        publication.corrupt_private_publication_for_test();
        assert!(!publication.try_publish());
        drop(resident);
        assert_eq!(store.stopped_len(), 0);
        assert!(store.arena.is_empty());
        assert_eq!(
            directory.lifecycle_observation().admitted_processes(),
            1,
            "resident rollback precedes private admission rollback"
        );
        drop(publication);
        assert_eq!(directory.lifecycle_observation().admitted_processes(), 0);
        assert_eq!(directory.directory_generation(&pid), None);
        assert!(
            state
                .reserve_direct_process(SpawnOpts::default(), 0)
                .is_ok(),
            "false publication restores exact +P capacity"
        );
    }

    /// The recorded per-resident store cost, named by collector arm.
    ///
    /// `unsafe-arena` widens `Process` by eight bytes, and it is the arm the
    /// shipped binaries build, so a density figure without its arm named is
    /// ambiguous by exactly that much. Both arms are pinned rather than one,
    /// because the safe arm is what `cargo test -p dreamvm-sched` runs and the
    /// arena arm is what the VM actually costs.
    #[cfg(feature = "unsafe-arena")]
    const RECORDED_LIVE_RESIDENT_BYTES: usize = 1240;
    #[cfg(not(feature = "unsafe-arena"))]
    const RECORDED_LIVE_RESIDENT_BYTES: usize = 1232;

    /// D1's density reading, taken with the switch fresh rather than only at
    /// the density slice.
    ///
    /// A live resident is one arena slot plus one boxed body; a vacant slot
    /// costs only the slot, which is what makes geometric growth headroom
    /// cheap. The numbers are printed as well as asserted so a regression
    /// report carries the breakdown rather than only the total.
    #[test]
    fn one_live_resident_costs_one_slot_plus_one_boxed_body() {
        let slot = size_of::<ResidentSlot>();
        let body = size_of::<ResidentBody>();
        eprintln!(
            "density: Process={} ResidentBody={body} ResidentSlot={slot} \
             ResidentExecution={} live={} vacant={slot}",
            size_of::<Process>(),
            size_of::<ResidentExecution>(),
            slot + body,
        );
        assert!(
            slot + body <= RECORDED_LIVE_RESIDENT_BYTES,
            "a live resident costs {} bytes of store structure, over the \
             recorded {RECORDED_LIVE_RESIDENT_BYTES}-byte baseline for this \
             collector arm",
            slot + body
        );
        assert!(
            slot <= 80,
            "a vacant slot costs {slot} bytes, over the recorded 80-byte baseline"
        );
    }

    #[test]
    fn lazy_beam_execution_does_not_inline_a_task_in_every_body() {
        #[cfg(feature = "beam")]
        assert!(
            size_of::<ResidentBody>()
                < size_of::<Process>() + size_of::<Task<crate::LatencyPolicy>>(),
            "the Beam task must remain behind the selected lazy Box"
        );
    }

    #[test]
    fn keyed_seat_rejects_duplicate_without_disturbing_the_owner() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        assert_eq!(
            fixture.store.observe(&pid).expect("valid identity"),
            Some(address)
        );

        let original_generation = fixture
            .table
            .pid_directory_handle()
            .directory_generation(&pid)
            .expect("directory fixture owns pid");
        let duplicate = ResidentBody::new(
            Process::new_with_defaults(
                fixture.table.identity_domain().clone(),
                pid.clone(),
                SpawnOpts::default(),
                &fixture.table.spawn_defaults().get(),
            ),
            ResidentExecution::Active(ActiveExecution::Taskless),
        );
        assert!(matches!(
            fixture
                .store
                .prepare_seat(&pid, original_generation, None, &duplicate.process,),
            Err(ResidentSeatError::Duplicate)
        ));
        assert_eq!(fixture.store.stopped_len(), 1);
    }

    #[test]
    fn home_claim_precedes_first_live_lease_and_terminal_drop() {
        let table = ProcessTable::new(Arc::new(AtomTable::default()));
        let mut store = ResidentStore::new(
            table.identity_domain().clone(),
            table.pid_directory_handle(),
            0,
        );
        assert!(matches!(
            store.dequeue(),
            Err(ResidentSeatError::HomeUnclaimed)
        ));
        store
            .claim_current_thread()
            .expect("the final scheduler thread claims the store once");
        assert!(store.dequeue().expect("claimed home").is_none());
        drop(store);
    }

    #[test]
    fn queue_gap_and_low_rotation_survive_unwind_recovery() {
        let mut fixture = Fixture::new();
        let (low, _) = fixture.seat(ProcessPriority::Low, InitialMembership::Queued);
        let (normal, normal_address) =
            fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (last, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);

        let lease = fixture
            .store
            .dequeue()
            .expect("valid queue")
            .expect("normal work");
        assert_eq!(lease.body().process.pid, normal);
        drop(lease);
        assert!(
            fixture
                .store
                .restore_one_recovery()
                .expect("saved gap is exact")
        );

        let lease = fixture
            .store
            .lease(normal_address)
            .expect("restored exact address");
        lease.finish_parked();
        let lease = fixture
            .store
            .dequeue()
            .expect("valid queue")
            .expect("next normal");
        assert_eq!(lease.body().process.pid, last);
        lease.finish_parked();
        let lease = fixture
            .store
            .dequeue()
            .expect("valid queue")
            .expect("rotated low");
        assert_eq!(lease.body().process.pid, low);
        lease.finish_parked();
    }

    #[test]
    fn queued_lease_can_restore_its_exact_origin_without_recovery() {
        let mut fixture = Fixture::new();
        let (first, first_address) =
            fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (second, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);

        fixture
            .store
            .lease(first_address)
            .expect("queued resident")
            .restore_origin()
            .expect("withdrawn gap is validated separately from recovery");

        let lease = fixture
            .store
            .dequeue()
            .expect("valid queue")
            .expect("restored first resident");
        assert_eq!(lease.body().process.pid, first);
        lease.finish_parked();
        let lease = fixture
            .store
            .dequeue()
            .expect("valid queue")
            .expect("second resident");
        assert_eq!(lease.body().process.pid, second);
        lease.finish_parked();
    }

    /// Deterministic xorshift so a failing seed reproduces exactly.
    fn next_random(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    /// Random withdraw sequences must leave the lane exactly as the surviving
    /// FIFO order, including when the withdrawn peer was adjacent to the gap
    /// the current lease has to restore into.
    #[test]
    fn random_peer_withdrawals_preserve_the_surviving_lane_order() {
        const RESIDENTS: usize = 8;
        const OPERATIONS: usize = 16;

        for seed in 1..=64_u64 {
            let mut random = seed;
            let mut fixture = Fixture::new();
            let seated = (0..RESIDENTS)
                .map(|_| fixture.seat(ProcessPriority::Normal, InitialMembership::Queued))
                .collect::<Vec<_>>();

            let mut current = fixture
                .store
                .dequeue()
                .expect("valid queue")
                .expect("the lane holds every seated resident");
            assert_eq!(current.body().process.pid, seated[0].0);

            // Index 0 is the current lease, so peers are drawn from the rest.
            // Parking removes a peer from the lane, which is what forces the
            // current lease's saved gap to be repaired when the two were
            // adjacent.
            let mut queued = [true; RESIDENTS];
            for _ in 0..OPERATIONS {
                let first = 1 + (next_random(&mut random) as usize % (RESIDENTS - 1));
                let second = 1 + (next_random(&mut random) as usize % (RESIDENTS - 1));
                match next_random(&mut random) % 3 {
                    0 if queued[first] => {
                        current
                            .with_peer_mut(seated[first].1, |_, _| -> ((), PeerDisposition) {
                                ((), PeerDisposition::Parked)
                            })
                            .expect("the exact peer parks out of its lane");
                        queued[first] = false;
                    }
                    1 => {
                        current
                            .with_peer_mut(seated[first].1, |_, peer| -> ((), PeerDisposition) {
                                peer.process.flags.trap_exit = true;
                                ((), PeerDisposition::Restore)
                            })
                            .expect("the exact peer is withdrawn and restored");
                    }
                    _ if first != second => {
                        current
                            .with_two_peer_bodies_mut(
                                &seated[first].0,
                                &seated[second].0,
                                |_, first, second| {
                                    first.process.flags.trap_exit = true;
                                    second.process.flags.trap_exit = true;
                                },
                            )
                            .expect("both exact peers are withdrawn together")
                            .expect("both peers remain resident");
                    }
                    _ => {}
                }
            }

            current
                .restore_origin()
                .expect("the current lease restores its exact gap");

            let expected = seated
                .iter()
                .enumerate()
                .filter(|(index, _)| queued[*index])
                .map(|(_, (pid, _))| pid)
                .collect::<Vec<_>>();
            for (position, pid) in expected.iter().enumerate() {
                let lease = fixture
                    .store
                    .dequeue()
                    .expect("valid restored queue")
                    .expect("every unparked resident remains runnable");
                assert_eq!(
                    &&lease.body().process.pid,
                    pid,
                    "seed {seed} reordered lane position {position}"
                );
                lease.finish_parked();
            }
            assert!(
                fixture
                    .store
                    .dequeue()
                    .expect("valid drained queue")
                    .is_none(),
                "seed {seed} left a parked resident in the lane"
            );
        }
    }

    #[test]
    fn peer_withdrawal_and_current_unwind_restore_exact_fifo_order() {
        let mut fixture = Fixture::new();
        let (first, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (second, second_address) =
            fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (third, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut current = fixture
                .store
                .dequeue()
                .expect("valid queue")
                .expect("first resident");
            assert_eq!(current.body().process.pid, first);
            let _: () = current
                .with_peer_mut(second_address, |_, peer| -> ((), PeerDisposition) {
                    assert_eq!(peer.process.pid, second);
                    panic!("exercise both restoration guards")
                })
                .expect("exact peer");
        }));
        assert!(result.is_err());
        assert!(
            fixture
                .store
                .restore_one_recovery()
                .expect("current origin follows the restored peer")
        );

        for expected in [first, second, third] {
            let lease = fixture
                .store
                .dequeue()
                .expect("valid restored queue")
                .expect("all residents remain runnable");
            assert_eq!(lease.body().process.pid, expected);
            lease.finish_parked();
        }
    }

    #[test]
    fn a_membership_preserving_write_keeps_the_queued_resident_in_place() {
        let mut fixture = Fixture::new();
        let (first, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (second, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (third, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (parked, _) = fixture.seat(ProcessPriority::Low, InitialMembership::Parked);
        let before = fixture.queue_state();

        // The middle of a lane is the interesting case: withdrawing it opens a
        // gap that the restore has to close again in the same place.
        let charged = fixture
            .store
            .with_resident_mut(&second, |process| {
                process.reductions = process.reductions.saturating_add(7);
                process.reductions
            })
            .expect("the fixture resident is seated")
            .expect("the store owns the resident");
        assert_eq!(charged, 7);
        assert_eq!(
            fixture
                .store
                .with_resident_mut(&parked, |process| {
                    process.flags.trap_exit = true;
                    process.flags.trap_exit
                })
                .expect("the fixture resident is seated"),
            Some(true)
        );
        assert_eq!(
            fixture.queue_state(),
            before,
            "a membership-preserving write leaves every lane byte-identical"
        );

        assert_eq!(
            fixture
                .store
                .with_resident(&second, |process| process.reductions)
                .expect("the fixture resident is seated"),
            Some(7)
        );

        for expected in [first, second, third] {
            let lease = fixture
                .store
                .dequeue()
                .expect("valid queue")
                .expect("every queued resident survives in order");
            assert_eq!(lease.process().pid, expected);
            lease.finish_parked();
        }
    }

    #[test]
    #[should_panic(expected = "membership-preserving resident write")]
    fn a_membership_preserving_write_refuses_a_scheduling_change() {
        let mut fixture = Fixture::new();
        let (pid, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let _ = fixture.store.with_resident_mut(&pid, |process| {
            // A wake has to name its new membership through a disposition.
            process.status = ProcessStatus::Runnable;
        });
    }

    #[test]
    fn a_shared_peer_read_disturbs_neither_membership_nor_lane_order() {
        let mut fixture = Fixture::new();
        let (first, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (second, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (third, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let second_key =
            dreamvm_process::LocalPidKey::validated(&fixture.store.identity_domain, &second)
                .expect("the fixture pid belongs to the store domain");

        let lease = fixture
            .store
            .dequeue()
            .expect("valid queue")
            .expect("first resident");
        assert_eq!(lease.process().pid, first);
        let before = (lease.store().lanes, lease.store().arena[1].membership);

        let mut seen = None;
        lease.visit_any_process(&second, &mut |process| {
            seen = process.map(|process| process.pid.clone());
        });
        assert_eq!(seen.as_ref(), Some(&second));

        let mut seen_by_key = None;
        lease.visit_any_process_by_key(&second_key, &mut |process| {
            seen_by_key = process.map(|process| process.pid.clone());
        });
        assert_eq!(seen_by_key.as_ref(), Some(&second));

        let mut absent = Some(second.clone());
        lease.visit_any_process(&third, &mut |process| {
            absent = process.map(|process| process.pid.clone());
        });
        assert_eq!(absent.as_ref(), Some(&third));

        assert_eq!(
            (lease.store().lanes, lease.store().arena[1].membership),
            before,
            "a read borrows the peer in place instead of withdrawing it"
        );
        lease.finish_queued(false);

        for expected in [second, third, first] {
            let lease = fixture
                .store
                .dequeue()
                .expect("valid queue")
                .expect("every resident stays runnable");
            assert_eq!(lease.process().pid, expected);
            lease.finish_parked();
        }
    }

    #[test]
    fn peer_park_rewrites_the_current_saved_gap_before_unwind() {
        let mut fixture = Fixture::new();
        let (first, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (_, peer) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (third, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut current = fixture.store.dequeue().unwrap().unwrap();
            current
                .with_peer_mut(peer, |_, _| ((), PeerDisposition::Parked))
                .expect("peer parks");
            panic!("current unwinds after the peer disposition")
        }));
        assert!(result.is_err());
        assert!(fixture.store.restore_one_recovery().unwrap());
        for expected in [first, third] {
            let lease = fixture.store.dequeue().unwrap().unwrap();
            assert_eq!(lease.body().process.pid, expected);
            lease.finish_parked();
        }
    }

    #[test]
    fn two_peer_mutation_restores_both_gaps_before_current_unwind() {
        let mut fixture = Fixture::new();
        let (first, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (second, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (third, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut current = fixture.store.dequeue().unwrap().unwrap();
            current
                .with_two_peer_bodies_mut(&second, &third, |_, second, third| {
                    second.process.flags.trap_exit = true;
                    third.process.flags.trap_exit = true;
                    panic!("paired semantic mutation unwinds")
                })
                .expect("both exact peers are withdrawn together");
        }));
        assert!(result.is_err());
        assert!(fixture.store.restore_one_recovery().unwrap());
        for (expected, mutated) in [(first, false), (second, true), (third, true)] {
            let lease = fixture.store.dequeue().unwrap().unwrap();
            assert_eq!(lease.body().process.pid, expected);
            assert_eq!(lease.body().process.flags.trap_exit, mutated);
            lease.finish_parked();
        }
    }

    #[test]
    fn peer_requeue_rewrites_current_gap_for_other_front_and_tail_lanes() {
        for (priority, front, expected_order) in [
            (ProcessPriority::High, false, [1_u8, 0, 2]),
            (ProcessPriority::Normal, true, [1, 0, 2]),
            (ProcessPriority::Normal, false, [0, 2, 1]),
        ] {
            let mut fixture = Fixture::new();
            let (first, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            let (second, peer) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            let (third, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            let pids = [first, second, third];

            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut current = fixture.store.dequeue().unwrap().unwrap();
                current
                    .with_peer_mut(peer, |_, body| {
                        body.process.flags.priority = priority;
                        ((), PeerDisposition::Queued { front })
                    })
                    .expect("peer requeues");
                panic!("current unwinds after the peer disposition")
            }));
            assert!(result.is_err());
            assert!(fixture.store.restore_one_recovery().unwrap());
            for expected in expected_order {
                let lease = fixture.store.dequeue().unwrap().unwrap();
                assert_eq!(lease.body().process.pid, pids[usize::from(expected)]);
                lease.finish_parked();
            }
        }
    }

    #[test]
    fn recovery_blocks_dequeue_until_explicit_reclaim_or_restore() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        drop(
            fixture
                .store
                .dequeue()
                .expect("valid queue")
                .expect("resident"),
        );
        assert!(matches!(
            fixture.store.dequeue(),
            Err(ResidentSeatError::RecoveryPending)
        ));
        let lease = fixture
            .store
            .recover(address)
            .expect("the exact recovery can be reclaimed");
        assert_eq!(lease.body().process.pid, pid);
        lease.finish_parked();
        assert!(
            fixture
                .store
                .dequeue()
                .expect("recovery resolved")
                .is_none()
        );
    }

    #[test]
    fn exact_recovery_marker_blocks_direct_and_peer_leases() {
        let mut fixture = Fixture::new();
        let (_, recovering) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (_, peer) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);

        drop(
            fixture
                .store
                .lease(recovering)
                .expect("current resident can unwind"),
        );
        assert!(matches!(
            fixture.store.lease(peer),
            Err(ResidentSeatError::RecoveryPending)
        ));
        assert!(matches!(
            PeerWithdrawal::new(&mut fixture.store, peer),
            Err(ResidentSeatError::RecoveryPending)
        ));
        assert!(
            fixture
                .store
                .restore_one_recovery()
                .expect("the exact marker restores its saved origin")
        );
    }

    #[test]
    fn recovery_marker_blocks_a_queued_seat_from_invalidating_its_gap() {
        let mut fixture = Fixture::new();
        let (first, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        drop(fixture.store.dequeue().unwrap().unwrap());

        let (pid, generation, body) = fixture.body(ProcessPriority::Normal);
        assert!(matches!(
            fixture
                .store
                .prepare_seat(&pid, generation, None, &body.process),
            Err(ResidentSeatError::RecoveryPending)
        ));
        drop(body);
        assert!(fixture.store.restore_one_recovery().unwrap());
        let lease = fixture.store.dequeue().unwrap().unwrap();
        assert_eq!(lease.body().process.pid, first);
        lease.finish_parked();
    }

    #[test]
    fn ordinary_dequeue_validation_is_independent_of_lane_length() {
        fn validation_visits(residents: usize) -> usize {
            let mut fixture = Fixture::new();
            for _ in 0..residents {
                fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            }
            fixture.store.dequeue_validation_visits.set(0);
            fixture
                .store
                .dequeue()
                .expect("valid normal lane")
                .expect("normal resident")
                .finish_parked();
            fixture.store.dequeue_validation_visits.get()
        }

        assert_eq!(validation_visits(1), 1);
        assert_eq!(validation_visits(1_024), 1);
    }

    #[test]
    fn mixed_low_prefix_validates_only_legacy_examined_candidates() {
        let mut fixture = Fixture::new();
        fixture.seat(ProcessPriority::Low, InitialMembership::Queued);
        let (normal, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        for _ in 0..1_022 {
            fixture.seat(ProcessPriority::Low, InitialMembership::Queued);
        }
        fixture.store.dequeue_validation_visits.set(0);
        let lease = fixture.store.dequeue().unwrap().unwrap();
        assert_eq!(lease.body().process.pid, normal);
        lease.finish_parked();
        assert_eq!(fixture.store.dequeue_validation_visits.get(), 2);
    }

    #[test]
    fn peer_requeue_derives_lane_from_resident_process_flags() {
        let mut fixture = Fixture::new();
        let (_, current) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let (_, peer) = fixture.seat(ProcessPriority::Max, InitialMembership::Parked);

        let mut lease = fixture.store.lease(current).expect("current resident");
        lease
            .with_peer_mut(peer, |_, peer| {
                peer.process.flags.priority = ProcessPriority::Low;
                ((), PeerDisposition::Queued { front: false })
            })
            .expect("peer disposition is exact");
        lease.finish_parked();

        assert!(matches!(
            fixture.store.arena[peer.slot.index()].membership,
            Membership::Queued(QueueGap {
                lane: QueueLane::Normal,
                schedule_count: RESCHEDULE_LOW,
                ..
            })
        ));
    }

    #[test]
    fn resident_owned_self_effects_are_consumed_once_under_the_lease() {
        let mut fixture = Fixture::new();
        let (_, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let mut lease = fixture.store.lease(address).expect("live resident");
        lease.request_self_gc();
        lease.request_self_system_task();
        lease.request_self_signal_drain();
        assert!(lease.take_self_gc());
        assert!(lease.take_self_system_task());
        assert!(lease.take_self_signal_drain());
        assert!(!lease.take_self_gc());
        assert!(!lease.take_self_system_task());
        assert!(!lease.take_self_signal_drain());
        lease.finish_parked();
    }

    #[test]
    fn unclaimed_store_can_retire_pre_drive_after_thread_start_failure() {
        let mut fixture = Fixture::new();
        fixture.store.home_thread = None;
        fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        drop(fixture.store);
        // The retained compatibility table still owns the test directory row.
        drop(fixture.table);
    }

    #[test]
    fn stale_address_fails_before_body_extraction() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let mut stale = address;
        stale.slot_generation = SlotGeneration(address.slot_generation.0 + 1);
        assert!(matches!(
            fixture.store.lease(stale),
            Err(ResidentSeatError::StaleDirectory)
        ));
        let lease = fixture.store.lease(address).expect("body remained seated");
        assert_eq!(lease.body().process.pid, pid);
        lease.finish_parked();
    }

    #[test]
    fn invalid_later_low_candidate_cannot_rotate_the_lane_prefix() {
        let mut fixture = Fixture::new();
        let (_, first) = fixture.seat(ProcessPriority::Low, InitialMembership::Queued);
        let (_, stale) = fixture.seat(ProcessPriority::Low, InitialMembership::Queued);
        let before_first = fixture.store.arena[first.slot.index()].membership;
        let before_stale = fixture.store.arena[stale.slot.index()].membership;
        fixture.store.arena[stale.slot.index()].directory_generation = None;

        assert!(matches!(
            fixture.store.dequeue(),
            Err(ResidentSeatError::StaleDirectory)
        ));
        assert_eq!(
            fixture.store.arena[first.slot.index()].membership,
            before_first
        );
        assert_eq!(
            fixture.store.arena[stale.slot.index()].membership,
            before_stale
        );
        fixture.store.arena[stale.slot.index()].directory_generation = Some(stale.directory);
    }

    #[test]
    fn selected_gap_is_validated_before_low_rotation_mutates_the_lane() {
        let mut fixture = Fixture::new();
        fixture.seat(ProcessPriority::Low, InitialMembership::Queued);
        let (_, selected) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (_, successor) = fixture.seat(ProcessPriority::Low, InitialMembership::Queued);

        let Membership::Queued(mut successor_gap) =
            fixture.store.arena[successor.slot.index()].membership
        else {
            panic!("the successor must be queued")
        };
        assert_eq!(successor_gap.prev, selected.slot);
        successor_gap.prev = SlotId::NONE;
        fixture.store.arena[successor.slot.index()].membership = Membership::Queued(successor_gap);
        let before = fixture.queue_state();

        assert!(matches!(
            fixture.store.dequeue(),
            Err(ResidentSeatError::StaleDirectory)
        ));
        assert_eq!(fixture.queue_state(), before);
    }

    #[test]
    fn direct_requeue_prevalidates_front_and_tail_endpoints() {
        for front in [true, false] {
            let mut fixture = Fixture::new();
            let (_, current) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
            fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            fixture.corrupt_normal_endpoint(front);
            let before = fixture.queue_state();

            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                fixture
                    .store
                    .lease(current)
                    .expect("the parked resident is independently valid")
                    .finish_queued(front);
            }));
            assert!(result.is_err());
            assert!(fixture.store.restore_one_recovery().unwrap());
            assert_eq!(fixture.queue_state(), before);
        }
    }

    #[test]
    fn peer_requeue_prevalidates_front_and_tail_endpoints() {
        for front in [true, false] {
            let mut fixture = Fixture::new();
            let (_, current) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
            let (_, peer) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
            fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            fixture.corrupt_normal_endpoint(front);
            let before = fixture.queue_state();

            let mut lease = fixture
                .store
                .lease(current)
                .expect("the parked current resident is valid");
            assert!(matches!(
                lease.with_peer_mut(peer, |_, _| { ((), PeerDisposition::Queued { front }) }),
                Err(ResidentSeatError::StaleDirectory)
            ));
            lease.finish_parked();
            assert_eq!(fixture.queue_state(), before);
        }
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn close_reuses_slot_only_with_fresh_generations() {
        let mut fixture = Fixture::new();
        let (_, old) = fixture.seat_owned(ProcessPriority::Normal, InitialMembership::Parked);
        let lease = fixture.store.lease(old).expect("live resident");
        let close = match lease.begin_close() {
            Ok(close) => close,
            Err(_) => panic!("taskless resident has no external attachment"),
        };
        close.finish();
        let (_, new) = fixture.seat_owned(ProcessPriority::Normal, InitialMembership::Parked);
        assert_eq!(old.slot, new.slot);
        assert_ne!(old.slot_generation, new.slot_generation);
        assert_ne!(old.resident, new.resident);
        assert!(matches!(
            fixture.store.lease(old),
            Err(ResidentSeatError::StaleDirectory)
        ));
        fixture
            .store
            .lease(new)
            .expect("new resident")
            .finish_parked();
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn slot_reuse_cannot_rewrite_captured_name_monitor_identity() {
        let mut fixture = Fixture::new();
        let observer = fixture.table.spawn(SpawnOpts::default());
        let monitor_ref = fixture.table.mint_ref();
        let name = fixture
            .table
            .atom_table()
            .intern("slot_reuse_name")
            .expect("atom table capacity");
        let (_, old) = fixture.seat_owned(ProcessPriority::Normal, InitialMembership::Parked);
        let mut lease = fixture.store.lease(old).expect("live resident");
        lease.process_mut().record_incoming_monitor(
            monitor_ref.clone(),
            observer.clone(),
            Some(name.clone()),
        );
        let prepared = lease.prepare_exit_effects().expect("exit effects reserve");
        let (staged, prepared_signals) = lease
            .process_mut()
            .prepare_exit_ingress()
            .expect("empty ingress preflights");
        assert!(staged.is_empty());
        let prepared_signals = lease.process().capture_exit_signals(prepared_signals);
        let effects = lease.capture_exit_effects(
            dreamvm_process::ExitStatusReason { is_normal: true },
            prepared,
            prepared_signals,
        );
        let close = match lease.begin_close() {
            Ok(close) => close,
            Err(_) => panic!("taskless resident has no external attachment"),
        };
        close.finish();

        let (_, replacement) =
            fixture.seat_owned(ProcessPriority::Normal, InitialMembership::Parked);
        assert_eq!(old.slot, replacement.slot);
        assert_ne!(old.slot_generation, replacement.slot_generation);
        assert_eq!(
            effects.monitors_in,
            vec![(monitor_ref, observer, Some(name))],
            "detached exit traffic retains semantic name identity across slot reuse"
        );
        fixture
            .store
            .lease(replacement)
            .expect("replacement resident")
            .finish_parked();
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn recovery_can_select_exact_terminal_close() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat_owned(ProcessPriority::Normal, InitialMembership::Queued);
        drop(
            fixture
                .store
                .dequeue()
                .expect("valid queue")
                .expect("resident"),
        );
        let lease = fixture
            .store
            .recover(address)
            .expect("the exact recovery retains lifecycle authority");
        let close = match lease.begin_close() {
            Ok(close) => close,
            Err(_) => panic!("taskless recovery has no external attachment"),
        };
        close.finish();
        assert!(
            fixture
                .table
                .pid_directory_handle()
                .directory_generation(&pid)
                .is_none()
        );
        assert_eq!(fixture.store.stopped_len(), 0);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn peer_close_repairs_current_gap_before_success_and_destructor_panic() {
        for panic_on_drop in [false, true] {
            let mut fixture = Fixture::new();
            let (first, _) = fixture.seat_owned(ProcessPriority::Normal, InitialMembership::Queued);
            let (closed, peer) =
                fixture.seat_owned(ProcessPriority::Normal, InitialMembership::Queued);
            let (third, _) = fixture.seat_owned(ProcessPriority::Normal, InitialMembership::Queued);
            if panic_on_drop {
                fixture.store.arena[peer.slot.index()]
                    .body
                    .as_mut()
                    .expect("peer body")
                    .drop_probe = Some(ResidentDropProbe);
            }

            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut current = fixture.store.dequeue().unwrap().unwrap();
                current
                    .with_peer_mut(peer, |_, _| ((), PeerDisposition::Close))
                    .expect("peer close succeeds");
                panic!("current unwinds after peer close")
            }));
            assert!(result.is_err());
            assert!(fixture.store.restore_one_recovery().unwrap());
            assert!(
                fixture
                    .table
                    .pid_directory_handle()
                    .directory_generation(&closed)
                    .is_none()
            );
            for expected in [first, third] {
                let lease = fixture.store.dequeue().unwrap().unwrap();
                assert_eq!(lease.body().process.pid, expected);
                lease.finish_parked();
            }
        }
    }

    #[test]
    fn attachment_identity_is_checked_before_seating() {
        let mut fixture = Fixture::new();
        let (pid, generation, mut body) = fixture.body(ProcessPriority::Normal);
        body.execution = ResidentExecution::Active(ActiveExecution::Fiber(FiberAttachmentKey {
            resident: ResidentKey(u64::MAX),
            directory: generation,
            attachment: FiberAttachmentGeneration::INITIAL,
        }));
        let prepared = fixture
            .store
            .prepare_seat(&pid, generation, None, &body.process)
            .expect("identity preflight succeeds");
        assert!(matches!(
            prepared.publish(body, InitialMembership::Parked),
            Err((ResidentSeatError::ProcessIdentity, _))
        ));
        assert_eq!(fixture.store.stopped_len(), 0);
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn pending_indices_hold_exact_addresses_and_retire_on_close() {
        let mut fixture = Fixture::new();
        let (_, address) = fixture.seat_owned(ProcessPriority::Normal, InitialMembership::Parked);
        for kind in [
            PendingResidentKind::Spawn,
            PendingResidentKind::Introspect,
            PendingResidentKind::Trap,
        ] {
            assert!(
                fixture
                    .store
                    .mark_pending(address, kind)
                    .expect("current address")
            );
            assert!(
                !fixture
                    .store
                    .mark_pending(address, kind)
                    .expect("duplicates coalesce")
            );
        }
        let lease = fixture.store.lease(address).expect("live resident");
        let close = match lease.begin_close() {
            Ok(close) => close,
            Err(_) => panic!("taskless resident has no external attachment"),
        };
        close.finish();
        for kind in [
            PendingResidentKind::Spawn,
            PendingResidentKind::Introspect,
            PendingResidentKind::Trap,
        ] {
            assert!(fixture.store.take_pending(kind).is_empty());
        }
    }
}
