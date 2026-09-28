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
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::ThreadId;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_gc::{ProcessHeap, ProcessTermScope};
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
use dreamvm_process::PendingSpawnActivation;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::PreparedResidentPostleaseReconcile;
use dreamvm_process::{
    DirectoryGeneration, PidDirectory, PidMigrationError, PidRouteRelation, Process,
    ProcessPriority, ProcessStatus, ResidentCloseClaim, ResolvedPidRoute, ResolvedPidRouteState,
    RouteEpoch, RuntimePidPublication, RuntimeResidentCandidate, RuntimeResidentPhase,
};
use dreamvm_process::{ProcessState, SpawnOpts};
#[cfg(feature = "beam")]
use dreamvm_process::{SpawnIntent, SpawnLimitError};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::{OwnedBatchQueue, PreparedOwnedBatch};
use dreamvm_term::{OffHeapTerm, Pid, Ref as DreamRef, VmIdentityDomain};

#[cfg(feature = "beam")]
use crate::Task;
use crate::host_attachment::HostAttachmentKey;
use crate::spawn_child::{
    ChildDriveGate, ChildExecutionKind, ExactChildCleanup, StartupCloseTicket,
    StartupTerminalSelection,
};
#[cfg(feature = "beam")]
use dreamvm_fiber::FiberFuture;

const RESCHEDULE_LOW: u8 = 8;

/// Why an inbound selected spawn could not cross its private publication.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
pub(crate) enum SelectedDistSpawnAdmissionFailure {
    /// Child admission or private configuration hit the process resource
    /// limit. The caller receives its unchanged reply seat and answers
    /// `system_limit` without rebuilding the source event.
    SystemLimit(dreamvm_process::SelectedDistSpawnReplyAdmission),
    /// A fully seated private candidate failed its directory publication.
    Fatal,
}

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

impl Membership {
    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Parked => {}
            Self::Queued(gap) => {
                let _: &QueueGap = gap;
            }
            Self::Leased { lease, origin }
            | Self::Closing { lease, origin }
            | Self::RecoveryPending { lease, origin } => {
                let _: &LeaseGeneration = lease;
                let _: &LeaseOrigin = origin;
            }
            Self::Vacant { free_next } => {
                let _: &SlotId = free_next;
            }
        }
    }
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

    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn assert_gc_field_contract(&self) {
        let Self { head, tail } = self;
        let _: &SlotId = head;
        let _: &SlotId = tail;
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct FiberAttachmentGeneration(u64);

impl FiberAttachmentGeneration {
    pub(crate) const INITIAL: Self = Self(1);

    pub(crate) const fn get(self) -> u64 {
        self.0
    }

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
    #[cfg_attr(feature = "beam", allow(dead_code))]
    Fiber {
        attachment: FiberAttachmentKey,
        drive_gate: Option<ChildDriveGate>,
        cleanup: Option<ExactChildCleanup>,
    },
}

/// Rootless scheduler view of the exact pending BEAM intent at the spawn FIFO
/// front.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PendingBeamIntentHeader {
    Mfa {
        module: dreamvm_term::AtomIndex,
        function: dreamvm_term::AtomIndex,
        arity: usize,
    },
    BadArityFun,
    BadFunTuple,
}

/// One active execution owner for a resident.
pub(crate) enum ActiveExecution {
    Taskless,
    #[cfg(feature = "beam")]
    Beam(Box<Task<crate::LatencyPolicy>>),
    RustHost(HostAttachmentKey),
    #[cfg_attr(feature = "beam", allow(dead_code))]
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
    #[cfg(feature = "beam")]
    Beam,
    RustHost,
    Fiber,
}

/// Typed reason a leased resident cannot mint Store GC-root authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
pub(crate) enum ResidentRootAuthorityBlock {
    Execution(ResidentExecutionKind),
}

/// Owner-minted proof for detached resident-store state.
///
/// The proof can be minted only while the exact collecting resident is leased
/// out of the arena. The mint exhaustively classifies the Store and withdrawn
/// body so adding another detached field forces the root contract to be
/// revisited before collection compiles.
#[cfg(feature = "beam")]
pub(crate) struct BeamResidentStoreRootAuthority<'scope> {
    _scope: PhantomData<&'scope mut ()>,
}

#[cfg(feature = "beam")]
impl BeamResidentStoreRootAuthority<'_> {
    pub(crate) fn retain(&self) {}

    /// Mint one exclusive child proof for a single root inventory.
    ///
    /// The parent remains bound to the withdrawn body for the whole run lease,
    /// while this borrow prevents two inventories from claiming that body at
    /// once. Sequential running and hibernate inventories can therefore each
    /// obtain a fresh proof without making the authority cloneable or letting
    /// it escape the lease projection.
    pub(crate) fn reborrow(&mut self) -> BeamResidentStoreRootAuthority<'_> {
        BeamResidentStoreRootAuthority {
            _scope: PhantomData,
        }
    }
}

/// Exact Store-side zero-root proof for one taskless resident projection.
///
/// This is deliberately a different type from the BEAM proof. A taskless
/// inventory cannot accidentally omit a live interpreter task merely because
/// some other leased resident happened to be enumerable.
#[cfg(feature = "beam")]
pub(crate) struct TasklessResidentStoreRootAuthority<'scope> {
    _scope: PhantomData<&'scope mut ()>,
}

/// Exact taskless capability for retiring the current Action while ingress is locked.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct CurrentPendingResidentAction<'scope> {
    index: &'scope mut PendingResidentIndex,
    address: ResidentAddress,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl CurrentPendingResidentAction<'_> {
    pub(crate) fn complete(self) {
        assert!(
            self.index.members.contains(&self.address.slot),
            "one taskless action completion retains its exact membership"
        );
        self.index.remove(self.address.slot);
    }
}

/// Exact Store-side zero-root proof for one Rust-host resident projection.
///
/// The sibling attachment authority proves the opaque host separately. This
/// proof retains only the withdrawn Store body while the process heap and
/// mailbox participate in the complete inventory.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
pub(crate) struct RustHostResidentStoreRootAuthority<'scope> {
    _scope: PhantomData<&'scope mut ()>,
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl RustHostResidentStoreRootAuthority<'_> {
    pub(crate) fn retain(&self) {}

    /// Mint one sequential child proof for an exact Rust-host transaction.
    pub(crate) fn reborrow(&mut self) -> RustHostResidentStoreRootAuthority<'_> {
        RustHostResidentStoreRootAuthority {
            _scope: PhantomData,
        }
    }
}

#[cfg(feature = "beam")]
impl TasklessResidentStoreRootAuthority<'_> {
    pub(crate) fn retain(&self) {}
}

/// Exact Store-side zero-root proof for a native-only selected resident.
/// The withdrawn body owns its sole ProcessHeap; native attachment payloads
/// retain destination-independent owners outside that heap.
#[cfg(all(not(feature = "beam"), feature = "term-heap-kernel-migration"))]
pub(crate) struct NativeSelectedResidentStoreRootAuthority<'scope> {
    _scope: PhantomData<&'scope mut ()>,
}

#[cfg(all(not(feature = "beam"), feature = "term-heap-kernel-migration"))]
impl NativeSelectedResidentStoreRootAuthority<'_> {
    pub(crate) fn retain(&self) {}
}

impl ResidentExecution {
    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn assert_gc_field_contract(&self) {
        match self {
            Self::PendingSpawn(plan) => {
                let _: &PendingPlan = plan;
                let _: fn(&PendingPlan) = PendingPlan::assert_gc_field_contract;
            }
            Self::Active(execution) => {
                let _: &ActiveExecution = execution;
                let _: fn(&ActiveExecution) = ActiveExecution::assert_gc_field_contract;
            }
        }
    }

    fn kind(&self) -> ResidentExecutionKind {
        match self {
            Self::PendingSpawn(_) => ResidentExecutionKind::PendingSpawn,
            Self::Active(ActiveExecution::Taskless) => ResidentExecutionKind::Taskless,
            #[cfg(feature = "beam")]
            Self::Active(ActiveExecution::Beam(_)) => ResidentExecutionKind::Beam,
            Self::Active(ActiveExecution::RustHost(_)) => ResidentExecutionKind::RustHost,
            Self::Active(ActiveExecution::Fiber(_)) => ResidentExecutionKind::Fiber,
        }
    }
}

impl PendingPlan {
    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn assert_gc_field_contract(&self) {
        match self {
            #[cfg(feature = "beam")]
            Self::Beam(intent) => {
                let _: &SpawnIntent = intent;
            }
            #[cfg(feature = "beam")]
            Self::BeamFiber {
                fiber,
                drive_gate,
                cleanup,
            } => {
                let _: &Option<FiberFuture> = fiber;
                let _: &Option<ChildDriveGate> = drive_gate;
                let _: &Option<ExactChildCleanup> = cleanup;
            }
            Self::RustHost {
                attachment,
                drive_gate,
                cleanup,
            } => {
                let _: &HostAttachmentKey = attachment;
                let _: &Option<ChildDriveGate> = drive_gate;
                let _: &Option<ExactChildCleanup> = cleanup;
            }
            Self::Fiber {
                attachment,
                drive_gate,
                cleanup,
            } => {
                let _: &FiberAttachmentKey = attachment;
                let _: &Option<ChildDriveGate> = drive_gate;
                let _: &Option<ExactChildCleanup> = cleanup;
            }
        }
        let _: fn(&ExactChildCleanup) = ExactChildCleanup::assert_gc_field_contract;
        let _: fn(&ChildDriveGate) = ChildDriveGate::assert_gc_field_contract;
    }
}

impl ActiveExecution {
    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Taskless => {}
            #[cfg(feature = "beam")]
            Self::Beam(execution) => {
                let _: &Task<crate::LatencyPolicy> = execution;
            }
            Self::RustHost(key) => {
                let _: &HostAttachmentKey = key;
            }
            Self::Fiber(key) => {
                let _: &FiberAttachmentKey = key;
            }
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
            Self::Active(ActiveExecution::Beam(_)) if process.flags.is_fiber => {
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
            Self::Active(ActiveExecution::Beam(_)) => ResidentTerminalAttachment::None,
        }
    }

    /// Retire one selected terminal's execution holder into the taskless
    /// projection after its separately prepared attachment is consumed.
    ///
    /// Terminal selection has already made the process non-runnable and has
    /// moved a Rust host into a terminal phase. The caller first removes that
    /// exact host or fiber from its registry, then this infallible transition
    /// removes the execution union which otherwise prevents a complete
    /// taskless root inventory from preparing the owner-exit fanout.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn prevalidate_selected_terminal_holder(
        &self,
        expected: ResidentTerminalAttachment,
    ) -> Result<(), ResidentSeatError> {
        if self.terminal_attachment() != expected {
            return Err(ResidentSeatError::AdmissionMismatch);
        }
        #[cfg(feature = "beam")]
        if matches!(self, Self::Active(ActiveExecution::Beam(_))) {
            return Err(ResidentSeatError::AdmissionMismatch);
        }
        Ok(())
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn commit_selected_terminal_holder_reprojection(
        &mut self,
        expected: ResidentTerminalAttachment,
    ) -> Option<ResidentExecution> {
        self.prevalidate_selected_terminal_holder(expected)
            .expect("a prepared holder remains exact until infallible reprojection");
        (!matches!(self, Self::Active(ActiveExecution::Taskless)))
            .then(|| std::mem::replace(self, Self::Active(ActiveExecution::Taskless)))
    }

    fn priority(&self, process: &Process) -> QueuePriority {
        Self::priority_value(process.flags.priority)
    }

    /// Whether this execution owner may hold authoritative run-lane
    /// membership.
    ///
    /// Native hosts and fibers are driven in their own stable registry order
    /// while their resident bodies remain parked. Taskless and pending bodies
    /// have no interpreter execution to dispatch and cannot enter a lane.
    fn may_enter_run_lane(&self) -> bool {
        #[cfg(feature = "beam")]
        if matches!(self, Self::Active(ActiveExecution::Beam(_))) {
            return true;
        }
        false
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
            Self::Active(ActiveExecution::Beam(_)) => true,
        }
    }

    #[cfg(test)]
    #[cfg(all(test, feature = "test-observability"))]
    fn has_external_attachment(&self) -> bool {
        match self {
            #[cfg(feature = "beam")]
            Self::PendingSpawn(PendingPlan::Beam(_) | PendingPlan::BeamFiber { .. }) => false,
            Self::PendingSpawn(PendingPlan::RustHost { .. } | PendingPlan::Fiber { .. }) => true,
            Self::Active(ActiveExecution::Taskless) => false,
            #[cfg(feature = "beam")]
            Self::Active(ActiveExecution::Beam(_)) => false,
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
                Self::Active(ActiveExecution::Beam(_)),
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
    execution: ResidentExecution,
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
    /// Move-only scheduler attachment half of one selected owner-exit retry.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_owner_exit: Option<crate::process_kernel::PendingSelectedResidentTerminal>,
    /// Coalesced stable-ingress and selected system-task retry nomination.
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_service: Option<PendingResidentServiceRetry>,
    /// Fully prepared selected close retained while a Rust host finishes one
    /// deferred terminal callback. This heap-independent owner drops before
    /// the resident process and its heap.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) deferred_owner_exit: Option<crate::process_kernel::PreparedSelectedResidentTerminal>,
    /// The nonheap lifecycle record follows every execution-word holder.
    pub(crate) process: Process,
    /// The sole process heap is deliberately the final dropped field.
    #[cfg(feature = "term-heap-kernel-migration")]
    heap: ProcessHeap,
}

/// One discoverable resident-service retry retained beside its exact body.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingResidentServiceRetry {
    pub(crate) kind: PendingResidentServiceKind,
    pub(crate) attempt: u8,
    pub(crate) retry_not_before_ms: u64,
}

/// Purpose of one coalesced resident Service nomination.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingResidentServiceKind {
    /// Selected arrival drain or parked system work.
    General,
    /// Same-IP operand-local semantic continuation.
    LexicalSemantic,
    /// Same-IP selected mailbox candidate/trace settlement.
    ReceiveRemoval,
}

/// Exact non-withdrawing observation of one resident-service FIFO front.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingResidentServiceObservation {
    address: ResidentAddress,
    pid: Pid,
    pub(crate) retry: PendingResidentServiceRetry,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PendingResidentServiceObservation {
    pub(crate) fn pid(&self) -> &Pid {
        &self.pid
    }
}

#[cfg(test)]
struct ResidentDropProbe;

#[cfg(test)]
impl Drop for ResidentDropProbe {
    fn drop(&mut self) {
        panic!("injected resident-body destructor panic");
    }
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn selected_exit_trace_observation(
    event: dreamvm_term::RegionSetTermRef<'_>,
) -> Option<crate::SelectedExitTraceObservation> {
    let arity = event.tuple_arity().ok().flatten()?;
    if arity != 4 && arity != 5 {
        return None;
    }
    let tag = event
        .with_tuple_element(0, |tag| tag.as_atom().ok().flatten())
        .ok()
        .flatten()
        .flatten()?;
    if tag.as_str() != if arity == 5 { "trace_ts" } else { "trace" } {
        return None;
    }
    let kind = event
        .with_tuple_element(2, |kind| kind.as_atom().ok().flatten())
        .ok()
        .flatten()
        .flatten()?;
    if kind.as_str() != "exit" {
        return None;
    }
    let tracee = event
        .with_tuple_element(1, |tracee| tracee.with_pid(Clone::clone).ok().flatten())
        .ok()
        .flatten()
        .flatten()?;
    let reason_atom = event
        .with_tuple_element(3, |reason| {
            reason
                .as_atom()
                .ok()
                .flatten()
                .map(|atom| atom.as_str().to_owned())
        })
        .ok()
        .flatten()
        .flatten();
    let timestamp = (arity == 5)
        .then(|| {
            event
                .with_tuple_element(4, |timestamp| {
                    if timestamp.tuple_arity().ok().flatten() != Some(3) {
                        return None;
                    }
                    let mut parts = [0_i64; 3];
                    for (index, part) in parts.iter_mut().enumerate() {
                        *part = timestamp
                            .with_tuple_element(index, |value| value.as_small())
                            .ok()
                            .flatten()
                            .flatten()?;
                    }
                    Some(parts)
                })
                .ok()
                .flatten()
                .flatten()
        })
        .flatten();
    Some(crate::SelectedExitTraceObservation {
        tracee,
        reason_atom,
        timestamp,
    })
}

impl ResidentBody {
    fn heap_observation(&self) -> dreamvm_process::ProcessHeapObservation {
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            dreamvm_process::ProcessHeapObservation::from_gc(self.heap.observation())
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            dreamvm_process::ProcessHeapObservation::from_heap(&self.process.heap)
        }
    }

    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    fn selected_exit_trace_observations(&mut self) -> Vec<crate::SelectedExitTraceObservation> {
        let mut message_words = Vec::new();
        let roots = self.process.inbox.visit_roots_mut(|role, word| {
            if role == dreamvm_process::InboxRootKind::Message {
                message_words.push(*word);
            }
        });
        roots.retain();

        self.heap.with_term_scope(|mut scope| {
            message_words
                .into_iter()
                .filter_map(|word| {
                    scope
                        .with_term_ref(word, selected_exit_trace_observation)
                        .ok()
                        .flatten()
                })
                .collect()
        })
    }

    fn set_fullsweep_after(&mut self, value: u32) -> u32 {
        let prior = self
            .process
            .flags
            .fullsweep_after
            .replace(value)
            .unwrap_or(u16::MAX as u32);
        #[cfg(feature = "term-heap-kernel-migration")]
        self.heap
            .set_max_minor_gcs(value.min(u16::MAX as u32) as u16);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        self.process
            .heap
            .set_max_minor_gcs(value.min(u16::MAX as u32) as u16);
        prior
    }

    fn set_min_bin_vheap_size(&mut self, value: usize, vm_floor: usize) -> usize {
        let rounded = dreamvm_gc::next_bin_vheap_size_with_floor(value, vm_floor);
        #[cfg(feature = "term-heap-kernel-migration")]
        let prior = self.heap.set_min_bin_vheap_size(rounded);
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let prior = self.process.heap.set_min_bin_vheap_size(rounded);
        prior
    }

    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn assert_gc_field_contract(&self) {
        let Self {
            #[cfg(test)]
            terminal_status_drop_probe,
            #[cfg(test)]
            drop_probe,
            execution,
            monitor_tags,
            startup_cleanup,
            startup_drive_gate,
            pending_self_gc,
            pending_self_system_task,
            pending_self_signal_drain,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_owner_exit,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_service,
            #[cfg(feature = "term-heap-kernel-migration")]
            deferred_owner_exit,
            process,
            #[cfg(feature = "term-heap-kernel-migration")]
            heap,
        } = self;
        #[cfg(test)]
        let _: &Option<Arc<std::sync::atomic::AtomicBool>> = terminal_status_drop_probe;
        #[cfg(test)]
        let _: &Option<ResidentDropProbe> = drop_probe;
        let _: &ResidentExecution = execution;
        let _: &HashMap<DreamRef, OffHeapTerm> = monitor_tags;
        let _: &Option<ExactChildCleanup> = startup_cleanup;
        let _: &Option<ChildDriveGate> = startup_drive_gate;
        let _: &bool = pending_self_gc;
        let _: &bool = pending_self_system_task;
        let _: &bool = pending_self_signal_drain;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<crate::process_kernel::PendingSelectedResidentTerminal> = pending_owner_exit;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<PendingResidentServiceRetry> = pending_service;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<crate::process_kernel::PreparedSelectedResidentTerminal> =
            deferred_owner_exit;
        let _: &Process = process;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &ProcessHeap = heap;
        let _: fn(&ResidentExecution) = ResidentExecution::assert_gc_field_contract;
        let _: fn(&ExactChildCleanup) = ExactChildCleanup::assert_gc_field_contract;
        let _: fn(&ChildDriveGate) = ChildDriveGate::assert_gc_field_contract;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: for<'a> fn(&'a mut Process) -> dreamvm_process::ProcessGcRootParts<'a> =
            Process::split_gc_roots;
    }

    pub(crate) fn new(
        process: Process,
        #[cfg(feature = "term-heap-kernel-migration")] heap: ProcessHeap,
        mut execution: ResidentExecution,
    ) -> Box<Self> {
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
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_owner_exit: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_service: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            deferred_owner_exit: None,
            process,
            #[cfg(feature = "term-heap-kernel-migration")]
            heap,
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

    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn assert_gc_field_contract(&self) {
        let Self {
            key,
            directory_generation,
            route_epoch,
            resident_generation,
            body,
            membership,
            slot_generation,
        } = self;
        let _: &ResidentKey = key;
        let _: &Option<DirectoryGeneration> = directory_generation;
        let _: &Option<RouteEpoch> = route_epoch;
        let _: &ResidentGeneration = resident_generation;
        let _: &Option<Box<ResidentBody>> = body;
        let _: &Membership = membership;
        let _: &SlotGeneration = slot_generation;
        let _: fn(&ResidentBody) = ResidentBody::assert_gc_field_contract;
        let _: fn(&Membership) = Membership::assert_gc_field_contract;
    }
}

#[derive(Debug)]
pub(crate) enum ResidentSeatError {
    ForeignPid,
    ProcessIdentity,
    StaleDirectory,
    Route(#[allow(dead_code)] PidMigrationError),
    Duplicate,
    Allocation,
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
    #[cfg(all(test, feature = "test-observability"))]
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

/// Move-only exact Store address prepared before one selected directory close.
///
/// This token is not close authority by itself. Closing-only Store operations
/// also require the [`dreamvm_process::PreparedSelectedOwnerExit`] which owns
/// the matching [`ResidentCloseClaim`]. Ordinary [`RunLease`] validation keeps
/// requiring a current PID-directory route.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PreparedClosingResident {
    address: ResidentAddress,
}

/// Prevalidated closing-lease disposition after its claim proof was checked.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PreparedClosingLeaseDisposition {
    address: ResidentAddress,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg(feature = "beam")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
    OwnerExit,
    #[cfg(feature = "term-heap-kernel-migration")]
    Service,
    #[cfg(feature = "term-heap-kernel-migration")]
    Action,
}

#[derive(Clone, Copy)]
pub(crate) struct PreparedPendingResident {
    address: ResidentAddress,
    kind: PendingResidentKind,
    insert: bool,
}

impl PreparedPendingResident {
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn address(&self) -> ResidentAddress {
        self.address
    }
}

/// Allocation-complete owner-private preparation for one selected resident
/// transaction.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum PreparedResidentReconcile {
    Semantic {
        address: ResidentAddress,
        cause: dreamvm_process::ResidentPostleaseReconcileCause,
    },
}

#[derive(Default)]
struct PendingResidentIndex {
    order: Vec<ResidentAddress>,
    members: HashSet<SlotId>,
}

impl PendingResidentIndex {
    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn assert_gc_field_contract(&self) {
        let Self { order, members } = self;
        let _: &Vec<ResidentAddress> = order;
        let _: &HashSet<SlotId> = members;
    }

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

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_live_resident_bound(
        &mut self,
        live_residents: usize,
    ) -> Result<(), ResidentSeatError> {
        let additional = live_residents.saturating_sub(self.order.len());
        self.order
            .try_reserve(additional)
            .map_err(|_| ResidentSeatError::Allocation)?;
        self.members
            .try_reserve(additional)
            .map_err(|_| ResidentSeatError::Allocation)
    }

    fn insert_prepared(&mut self, address: ResidentAddress) {
        let _ = self.members.insert(address.slot);
        self.order.push(address);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn restore_prepared_front(&mut self, address: ResidentAddress) {
        debug_assert!(
            self.order.len() < self.order.capacity(),
            "a withdrawn pending front retains its vector capacity"
        );
        let inserted = self.members.insert(address.slot);
        assert!(
            inserted,
            "a withdrawn pending front is absent from membership"
        );
        self.order.push(address);
        self.order.rotate_right(1);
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

    /// Return an emptied drain buffer as allocation-complete publication
    /// storage before any drained candidate can request reinsertion.
    fn restore_drained_storage(&mut self, drained: Vec<ResidentAddress>) {
        assert!(
            drained.is_empty(),
            "only an empty drained pending buffer can return as insertion capacity"
        );
        assert!(
            self.order.is_empty() && self.members.is_empty(),
            "a pending drain restores its allocation before another publication"
        );
        self.order = drained;
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn take_front(&mut self) -> Option<ResidentAddress> {
        if self.order.is_empty() {
            return None;
        }
        self.order.rotate_left(1);
        let address = self
            .order
            .pop()
            .expect("a nonempty pending order retains its front address");
        assert!(
            self.members.remove(&address.slot),
            "a pending-order address retains set membership"
        );
        Some(address)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn rotate_front_to_back(&mut self) {
        if self.order.len() > 1 {
            self.order.rotate_left(1);
        }
    }
}

/// Capacity-complete, generation-validated insertion borrow for one resident.
pub(crate) struct PreparedResidentSeat<'store> {
    store: &'store mut ResidentStore,
    #[cfg(test)]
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
#[cfg(feature = "beam")]
pub(crate) struct CommittedResidentInitialRoute<'store> {
    store: Option<&'store mut ResidentStore>,
    address: ResidentAddress,
}

#[cfg(feature = "beam")]
impl CommittedResidentInitialRoute<'_> {
    pub(crate) fn commit(mut self) {
        self.store = None;
    }
}

#[cfg(feature = "beam")]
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
        #[cfg(feature = "term-heap-kernel-migration")]
        if store
            .pending_owner_exit
            .members
            .contains(&self.address.slot)
            && let Some(address) = store
                .pending_owner_exit
                .order
                .iter_mut()
                .find(|pending| pending.slot == self.address.slot)
            && address.route == Some(RouteEpoch::INITIAL)
        {
            address.route = None;
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if store.pending_service.members.contains(&self.address.slot)
            && let Some(address) = store
                .pending_service
                .order
                .iter_mut()
                .find(|pending| pending.slot == self.address.slot)
            && address.route == Some(RouteEpoch::INITIAL)
        {
            address.route = None;
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if store.pending_action.members.contains(&self.address.slot)
            && let Some(address) = store
                .pending_action
                .order
                .iter_mut()
                .find(|pending| pending.slot == self.address.slot)
            && address.route == Some(RouteEpoch::INITIAL)
        {
            address.route = None;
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
            enqueue,
            pending_spawn,
        } = self;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let mut process = candidate
            .into_process(publication)
            .expect("a prepared runtime seat retains its exact candidate");
        #[cfg(feature = "term-heap-kernel-migration")]
        let (mut process, heap) = candidate
            .into_process_parts(publication)
            .expect("a prepared runtime seat retains its exact candidate");
        process.status = match (&execution, publication.phase()) {
            (
                ResidentExecution::Active(ActiveExecution::Fiber(_)),
                RuntimeResidentPhase::Active,
            ) => {
                process.flags.is_fiber = true;
                dreamvm_process::ProcessStatus::TrapWaiting
            }
            (ResidentExecution::Active(_), RuntimeResidentPhase::Active) => {
                dreamvm_process::ProcessStatus::Runnable
            }
            (ResidentExecution::PendingSpawn(_), RuntimeResidentPhase::PendingSpawn) => {
                dreamvm_process::ProcessStatus::Created
            }
            _ => unreachable!("a prepared runtime seat validated its phase"),
        };
        let body = ResidentBody::new(
            process,
            #[cfg(feature = "term-heap-kernel-migration")]
            heap,
            execution,
        );
        let PreparedResidentSeat {
            store,
            #[cfg(test)]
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
    #[cfg(test)]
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
        if membership == InitialMembership::Queued && !body.execution.may_enter_run_lane() {
            return Err((ResidentSeatError::AdmissionMismatch, body));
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

    #[cfg(test)]
    fn publish_validated(
        self,
        body: Box<ResidentBody>,
        enqueue: Option<EnqueuePlan>,
    ) -> ResidentAddress {
        let Self {
            store,
            #[cfg(test)]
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

/// Synchronized read-only projection of one Store's queued membership.
///
/// Sibling schedulers may sample this count for VM statistics, but only the
/// Store home mutates lane links or the corresponding counter.
#[derive(Clone)]
#[cfg(feature = "beam")]
pub(crate) struct ResidentRunQueueObserver {
    depth: Arc<AtomicUsize>,
}

#[cfg(feature = "beam")]
impl ResidentRunQueueObserver {
    pub(crate) fn len(&self) -> usize {
        self.depth.load(Ordering::Acquire)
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
    queued_depth: Arc<AtomicUsize>,
    next_lease_generation: LeaseGeneration,
    next_resident_generation: ResidentGeneration,
    recovery: Option<RecoveryMarker>,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pending_wakeups: Vec<Pid>,
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pending_fiber_apply_cancels: Vec<Pid>,
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_fiber_apply_cancels: OwnedBatchQueue<Pid>,
    limited_residents: HashSet<SlotId>,
    pending_spawn: PendingResidentIndex,
    pending_introspect: PendingResidentIndex,
    pending_trap: PendingResidentIndex,
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_owner_exit: PendingResidentIndex,
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_service: PendingResidentIndex,
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_action: PendingResidentIndex,
    #[cfg(feature = "test-observability")]
    wake_observation: crate::authority_observation::WakeMembershipCounters,
    #[cfg(feature = "test-observability")]
    resident_observation: dreamvm_process::authority_observation::ResidentLookupCounters,
    #[cfg(test)]
    dequeue_validation_visits: Cell<usize>,
    #[cfg(test)]
    fail_next_exit_ingress_prepare: bool,
    #[cfg(all(test, feature = "test-observability"))]
    fail_next_beam_child_publication: bool,
}

impl ResidentStore {
    /// Test the raw membership half of staged wake consumption.
    ///
    /// Duplicate or already-queued residents retain their existing queue
    /// position. The reusable buffer is restored after the pass, so a busy
    /// scheduler does not allocate a new wake vector per slot.
    ///
    /// This is the MEMBERSHIP half only. It attempts to queue every parked
    /// nominee without applying BEAM status eligibility. The central
    /// `finish_queued` guard still rejects taskless and native execution, so
    /// only an active BEAM resident can enter a lane. Production's wake drain
    /// owns the status translation (`run_loop::drain` classifies each nominee
    /// before linking it). Calling this test helper in its place could schedule
    /// an active BEAM resident whose status says it is not runnable.
    #[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
    pub(crate) fn drain_pending_wakeups(&mut self) -> Result<usize, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let mut wakes = std::mem::take(&mut self.pending_wakeups);
        #[cfg(feature = "term-heap-kernel-migration")]
        let wakes = self.pending_wakeups.drain();
        let mut queued = 0usize;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let wake_iter = wakes.drain(..);
        #[cfg(feature = "term-heap-kernel-migration")]
        let wake_iter = wakes;
        for pid in wake_iter {
            let Some(lease) = self.lease_pid(&pid)? else {
                continue;
            };
            if matches!(lease.origin, LeaseOrigin::Parked) {
                if lease.finish_queued(false) {
                    queued = queued.saturating_add(1);
                }
            } else {
                lease.restore_origin()?;
            }
        }
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        {
            debug_assert!(self.pending_wakeups.is_empty());
            self.pending_wakeups = wakes;
        }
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
            queued_depth: Arc::new(AtomicUsize::new(0)),
            next_lease_generation: LeaseGeneration(1),
            next_resident_generation: ResidentGeneration::INITIAL,
            recovery: None,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            pending_wakeups: Vec::new(),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            pending_fiber_apply_cancels: Vec::new(),
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_fiber_apply_cancels: OwnedBatchQueue::new(),
            limited_residents: HashSet::new(),
            pending_spawn: PendingResidentIndex::default(),
            pending_introspect: PendingResidentIndex::default(),
            pending_trap: PendingResidentIndex::default(),
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_owner_exit: PendingResidentIndex::default(),
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_service: PendingResidentIndex::default(),
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_action: PendingResidentIndex::default(),
            #[cfg(feature = "test-observability")]
            wake_observation: crate::authority_observation::WakeMembershipCounters::default(),
            #[cfg(feature = "test-observability")]
            resident_observation:
                dreamvm_process::authority_observation::ResidentLookupCounters::default(),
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

    #[cfg(feature = "beam")]
    pub(crate) fn has_queued(&self) -> bool {
        self.queued_depth.load(Ordering::Acquire) != 0
    }

    #[cfg(feature = "beam")]
    pub(crate) fn queued_count(&self) -> usize {
        self.queued_depth.load(Ordering::Acquire)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn run_queue_observer(&self) -> ResidentRunQueueObserver {
        ResidentRunQueueObserver {
            depth: Arc::clone(&self.queued_depth),
        }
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

    /// Ensure one active BEAM resident owns a runnable lane token.
    ///
    /// Existing queued membership is coalesced without moving the resident.
    /// Only a parked active BEAM body can acquire a new token; native,
    /// taskless, pending, leased, closing, and recovery residents fail closed.
    #[cfg(feature = "beam")]
    pub(crate) fn ensure_beam_queued(
        &mut self,
        pid: &Pid,
        front: bool,
    ) -> Result<bool, ResidentSeatError> {
        self.require_home()?;
        let Some(address) = self.observe(pid)? else {
            #[cfg(feature = "test-observability")]
            self.wake_observation.record_missing_task();
            return Ok(false);
        };
        let slot = &self.arena[address.slot.index()];
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if !matches!(
            &body.execution,
            ResidentExecution::Active(ActiveExecution::Beam(_))
        ) {
            #[cfg(feature = "test-observability")]
            self.wake_observation.record_missing_task();
            return Ok(false);
        }
        match slot.membership {
            Membership::Queued(_) => {
                #[cfg(feature = "test-observability")]
                self.wake_observation.record_coalesce();
                Ok(true)
            }
            Membership::Parked => {
                let lease = self.lease(address)?;
                assert!(lease.finish_queued(front));
                #[cfg(feature = "test-observability")]
                self.wake_observation.record_enqueue();
                Ok(true)
            }
            Membership::Leased { .. }
            | Membership::Closing { .. }
            | Membership::Vacant { .. }
            | Membership::RecoveryPending { .. } => Err(ResidentSeatError::StaleDirectory),
        }
    }

    #[cfg(feature = "test-observability")]
    pub(crate) const fn wake_observation(
        &self,
    ) -> crate::authority_observation::WakeMembershipSnapshot {
        self.wake_observation.snapshot()
    }

    #[cfg(feature = "test-observability")]
    pub(crate) fn take_wake_observation(
        &mut self,
    ) -> crate::authority_observation::WakeMembershipSnapshot {
        self.wake_observation.take()
    }

    #[cfg(feature = "test-observability")]
    pub(crate) fn resident_authority_observation(
        &self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        self.resident_observation.snapshot()
    }

    #[cfg(feature = "test-observability")]
    pub(crate) fn take_resident_authority_observation(
        &self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        self.resident_observation.take()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn take_pending_fiber_apply_cancels(&mut self) -> Vec<Pid> {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let pending = std::mem::take(&mut self.pending_fiber_apply_cancels);
        #[cfg(feature = "term-heap-kernel-migration")]
        let pending = self.pending_fiber_apply_cancels.drain().collect();
        pending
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

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_prepared_fiber_apply_cancels(&mut self, runners: PreparedOwnedBatch<Pid>) {
        self.pending_fiber_apply_cancels.commit_prepared(runners);
    }

    fn require_home(&self) -> Result<(), ResidentSeatError> {
        match self.home_thread {
            None => Err(ResidentSeatError::HomeUnclaimed),
            Some(home) if home == std::thread::current().id() => Ok(()),
            Some(_) => Err(ResidentSeatError::WrongHome),
        }
    }

    #[cfg(test)]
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
    /// of [`ActiveBeamResidentScope::admit_beam_child`]. That one requires the parent's own
    /// lease and is right to refuse without it -- a LOCAL spawn genuinely does
    /// run in the parent's slice, and a caller reaching it unleased genuinely
    /// is a scheduler bug. Widening it would delete a real check to serve a
    /// case that is not the same case.
    ///
    /// The child is seated `PendingSpawn` and parked. The caller owes it the
    /// wake nomination that activates the intent, and the Store translates
    /// that nomination into exact run-lane membership.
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

    /// Admit one inbound distributed-spawn child and publish its reply seat
    /// through the same allocation-complete terminal.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn admit_selected_dist_spawn_child(
        &mut self,
        state: &mut ProcessState,
        opts: SpawnOpts,
        intent: SpawnIntent,
        peer_node: erly_symbols::NodeName,
        remote_parent: Pid,
        group_leader: Pid,
        request_ref: DreamRef,
        link: bool,
        monitor: bool,
        reply: dreamvm_process::SelectedDistSpawnReplyAdmission,
    ) -> Result<Pid, SelectedDistSpawnAdmissionFailure> {
        let reserved = match state.reserve_child_process(opts, self.home()) {
            Ok(reserved) => reserved,
            Err(_) => return Err(SelectedDistSpawnAdmissionFailure::SystemLimit(reply)),
        };
        let (mut candidate, mut publication) = match reserved.into_runtime_admission() {
            Ok(admission) => admission,
            Err(_) => return Err(SelectedDistSpawnAdmissionFailure::SystemLimit(reply)),
        };
        if candidate
            .prepare_selected_dist_spawn_child(
                group_leader,
                remote_parent.clone(),
                request_ref.clone(),
                link,
                monitor,
            )
            .is_err()
        {
            return Err(SelectedDistSpawnAdmissionFailure::SystemLimit(reply));
        }
        let child = candidate.pid().clone();
        let seat = match self.prepare_runtime_seat(
            candidate,
            &publication,
            ResidentExecution::PendingSpawn(PendingPlan::Beam(intent)),
            InitialMembership::Parked,
        ) {
            Ok(seat) => seat,
            Err(_) => return Err(SelectedDistSpawnAdmissionFailure::SystemLimit(reply)),
        };
        let resident = seat.install();
        if !publication.try_publish() {
            return Err(SelectedDistSpawnAdmissionFailure::Fatal);
        }
        let reply = reply.fill(dreamvm_process::PendingDistSpawnReply {
            peer_node,
            to: remote_parent,
            request_id: request_ref,
            result: Some(child.clone()),
            error_reason: erly_symbols::Atom::known("undefined"),
            link_setup: link,
            monitor_setup: monitor,
        });
        state.commit_selected_dist_spawn_reply(reply);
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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let process = Process::new_with_defaults(
            state.identity_domain().clone(),
            pid.clone(),
            SpawnOpts::default(),
            &defaults,
        );
        #[cfg(feature = "term-heap-kernel-migration")]
        let process = match Process::new_with_defaults_in_term_domain(
            state.identity_domain().clone(),
            pid.clone(),
            SpawnOpts::default(),
            &defaults,
            state.term_domain_lease(),
        ) {
            Ok(process) => process,
            Err(_) => {
                drop(reservation);
                return false;
            }
        };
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
        #[cfg(feature = "term-heap-kernel-migration")]
        self.pending_owner_exit
            .prepare_live_resident_bound(self.index.len().saturating_add(1))?;
        #[cfg(feature = "term-heap-kernel-migration")]
        self.pending_service
            .prepare_live_resident_bound(self.index.len().saturating_add(1))?;
        #[cfg(feature = "term-heap-kernel-migration")]
        self.pending_action
            .prepare_live_resident_bound(self.index.len().saturating_add(1))?;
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
        #[cfg(feature = "term-heap-kernel-migration")]
        if !self.pending_owner_exit.prepare_insert(slot)? {
            return Err(ResidentSeatError::StaleDirectory);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if !self.pending_service.prepare_insert(slot)? {
            return Err(ResidentSeatError::StaleDirectory);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if !self.pending_action.prepare_insert(slot)? {
            return Err(ResidentSeatError::StaleDirectory);
        }
        self.next_resident_generation = resident;
        Ok(PreparedResidentSeat {
            store: self,
            #[cfg(test)]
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

    /// Resolve one resident that may still be withdrawn for an owner write.
    ///
    /// A fully validated resident in `Closing` membership has already moved
    /// its body under the exact close authority. Reciprocal relationship
    /// cleanup therefore observes it as no longer writable, while every other
    /// address or membership inconsistency remains a structural error.
    fn writable_address(&self, pid: &Pid) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        let Some(key) = ResidentKey::from_pid(&self.identity_domain, pid) else {
            return Ok(None);
        };
        let Some(slot_id) = self.index.get(&key).copied() else {
            return Ok(None);
        };
        let slot = self
            .arena
            .get(slot_id.index())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if slot.key != key {
            return Err(ResidentSeatError::StaleDirectory);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        {
            if let Some(body) = slot.body.as_ref()
                && let Some(prepared) = body.pending_owner_exit.as_ref().and_then(
                    crate::process_kernel::PendingSelectedResidentTerminal::prepared_closing,
                )
            {
                let closing = prepared.closing_resident();
                if closing.address.slot != slot_id || closing.address.key != key {
                    return Err(ResidentSeatError::StaleDirectory);
                }
                self.prevalidate_closing_installed(
                    closing.address,
                    closing,
                    prepared.closing_owner_exit(),
                )?;
                return Ok(None);
            }
        }
        self.current_address(slot_id).map(Some)
    }

    /// Validate one indexed owner-exit address through its current authority.
    ///
    /// Before the directory close claim this is an ordinary live resident.
    /// After the claim, live PID lookup is deliberately unavailable and the
    /// retained prepared close is the sole exact validation authority.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn prevalidate_pending_owner_exit_address(
        &self,
        address: ResidentAddress,
    ) -> Result<bool, ResidentSeatError> {
        if !self.pending_owner_exit.members.contains(&address.slot) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let slot = self
            .arena
            .get(address.slot.index())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let pending = body
            .pending_owner_exit
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if let Some(prepared) = pending.prepared_closing() {
            self.prevalidate_closing_installed(
                address,
                prepared.closing_resident(),
                prepared.closing_owner_exit(),
            )?;
            return Ok(true);
        }
        self.prevalidate_address(address)?;
        Ok(false)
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

    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub(crate) fn pending_wakeup_nominations(&self) -> &[Pid] {
        &self.pending_wakeups
    }

    /// Hand a drained wake buffer back so the steady state reuses one
    /// allocation.
    ///
    /// [`Self::drain_pending_wakeups`] restores its own buffer, but that drain
    /// is the membership half only and the run loop owns the eligibility
    /// translation, so the run loop drains through
    /// [`Self::take_pending_wakeups`] and returns the buffer here.
    #[cfg(feature = "beam")]
    pub(crate) fn restore_wakeups_buffer(&mut self, buffer: Vec<Pid>) {
        debug_assert!(
            buffer.is_empty(),
            "a restored wake buffer is already drained"
        );
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        if self.pending_wakeups.is_empty() {
            self.pending_wakeups = buffer;
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        drop(buffer);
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
            #[cfg(feature = "test-observability")]
            self.resident_observation.record_read(false);
            return Ok(None);
        };
        #[cfg(feature = "test-observability")]
        self.resident_observation.record_read(true);
        let body = self.arena[address.slot.index()]
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        Ok(Some(read(&body.process)))
    }

    pub(crate) fn resident_execution_kind(
        &self,
        pid: &Pid,
    ) -> Result<Option<ResidentExecutionKind>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        Ok(Some(self.resident_body(address).execution.kind()))
    }

    /// Read the exact fiber attachment retained by one idle resident.
    ///
    /// This is an internal half-proof for scalar test observation. It returns
    /// no mutable authority and fails closed while the body is leased out.
    pub(crate) fn resident_fiber_attachment(
        &self,
        pid: &Pid,
    ) -> Result<Option<FiberAttachmentKey>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        let Some(body) = self.arena[address.slot.index()].body.as_ref() else {
            return Ok(None);
        };
        Ok(match body.execution.terminal_attachment() {
            ResidentTerminalAttachment::Fiber(key) => Some(key),
            ResidentTerminalAttachment::None | ResidentTerminalAttachment::RustHost(_) => None,
        })
    }

    /// Clone the entry intent from one exact pending BEAM resident.
    ///
    /// The Store retains the authoritative plan until task installation
    /// commits. Scheduler preparation may therefore resolve modules and build
    /// the task without taking the execution payload or exposing a general
    /// execution projection. Exact activation consumes the retained plan and
    /// rejects a resident which changed identity or execution class meanwhile.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub(crate) fn pending_beam_intent(
        &self,
        pid: &Pid,
    ) -> Result<Option<SpawnIntent>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        let body = self.resident_body(address);
        let ResidentExecution::PendingSpawn(PendingPlan::Beam(intent)) = &body.execution else {
            return Ok(None);
        };
        Ok(Some(intent.clone()))
    }

    /// Observe the rootless identity and arity of the selected spawn FIFO
    /// front without moving its retained owned roles.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn pending_beam_intent_front(&self) -> Option<(Pid, PendingBeamIntentHeader)> {
        let address = *self.pending_spawn.order.first()?;
        self.prevalidate_address(address).ok()?;
        let body = self.resident_body(address);
        let ResidentExecution::PendingSpawn(PendingPlan::Beam(intent)) = &body.execution else {
            return None;
        };
        let header = match intent {
            SpawnIntent::Mfa {
                module,
                function,
                args,
            } => PendingBeamIntentHeader::Mfa {
                module: module.clone(),
                function: function.clone(),
                arity: args.len(),
            },
            SpawnIntent::BadArityFun { .. } => PendingBeamIntentHeader::BadArityFun,
            SpawnIntent::BadFunTuple { .. } => PendingBeamIntentHeader::BadFunTuple,
        };
        Some((body.process.pid.clone(), header))
    }

    /// Withdraw the exact selected spawn FIFO front while an asynchronous
    /// module load owns its wakeup.
    ///
    /// The resident keeps the move-only intent. Module-load completion later
    /// republishes the same resident through the ordinary reserved insertion.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn defer_pending_beam_intent_front(
        &mut self,
        pid: &Pid,
    ) -> Result<bool, ResidentSeatError> {
        let Some(mut lease) = self.lease_pid(pid)? else {
            return Ok(false);
        };
        if !matches!(
            lease.body().execution,
            ResidentExecution::PendingSpawn(PendingPlan::Beam(_))
        ) {
            lease.restore_origin()?;
            return Ok(false);
        }
        let _ = lease.take_pending_current(PendingResidentKind::Spawn);
        lease.restore_origin()?;
        Ok(true)
    }

    /// Read the BEAM task co-owned by one idle resident.
    ///
    /// This is an owner-thread observation between interpreter slots. A leased
    /// resident has no body in the arena and therefore fails closed instead of
    /// exposing the task while a run scope is active.
    #[cfg(feature = "beam")]
    pub(crate) fn with_beam_task<R>(
        &self,
        pid: &Pid,
        read: impl FnOnce(&Task<crate::LatencyPolicy>) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        let body = self.arena[address.slot.index()]
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let ResidentExecution::Active(ActiveExecution::Beam(execution)) = &body.execution else {
            return Ok(None);
        };
        Ok(Some(read(execution)))
    }

    /// Mutate the BEAM task co-owned by one idle resident and restore its exact
    /// prior membership.
    ///
    /// The task is projected only from a real lease. The callback cannot
    /// escape its higher-ranked scope, and an unwind leaves the ordinary
    /// recovery marker armed rather than silently republishing stale queue
    /// adjacency.
    #[cfg(feature = "beam")]
    pub(crate) fn with_beam_task_mut<R>(
        &mut self,
        pid: &Pid,
        write: impl FnOnce(&mut Task<crate::LatencyPolicy>) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        if self.resident_execution_kind(pid)? != Some(ResidentExecutionKind::Beam) {
            return Ok(None);
        }
        let Some(mut lease) = self.lease_pid(pid)? else {
            return Ok(None);
        };
        let value = lease
            .with_active_beam(|scope| {
                #[cfg(feature = "term-heap-kernel-migration")]
                let (task, _heap_scope, _roots, _resident) = scope.into_parts();
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                let (task, _roots, _resident) = scope.into_parts();
                write(task)
            })
            .expect("an execution-kind-checked resident projects its BEAM task");
        lease.restore_origin()?;
        Ok(Some(value))
    }

    /// Count active BEAM task residents while the owner is between slots.
    #[cfg(feature = "beam")]
    pub(crate) fn beam_task_count(&self) -> usize {
        self.arena
            .iter()
            .filter_map(|slot| slot.body.as_deref())
            .filter(|body| {
                matches!(
                    body.execution,
                    ResidentExecution::Active(ActiveExecution::Beam(_))
                )
            })
            .count()
    }

    /// Activate one exact pending BEAM resident and publish its first lane
    /// token only after the caller publishes external directory state.
    ///
    /// The resident is genuinely leased during the transition. The pending
    /// plan and prior process status are restored before unwinding if external
    /// publication panics, so no half-seated task or run membership survives.
    #[cfg(feature = "beam")]
    pub(crate) fn activate_pending_beam(
        &mut self,
        pid: &Pid,
        task: Task<crate::LatencyPolicy>,
        publish_external: impl FnOnce(&ProcessStatus),
    ) -> Result<bool, ResidentSeatError> {
        self.require_home()?;
        let Some(address) = self.observe(pid)? else {
            return Ok(false);
        };
        let body = self.arena[address.slot.index()]
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if !matches!(
            &body.execution,
            ResidentExecution::PendingSpawn(PendingPlan::Beam(_))
        ) || !matches!(
            body.process.status,
            ProcessStatus::Created | ProcessStatus::Runnable | ProcessStatus::Suspended
        ) || body.process.spawn_intent.is_some()
            || task.pid != body.process.pid
        {
            return Ok(false);
        }

        let mut lease = self.lease(address)?;
        let restored_status = lease.process().status.clone();
        let active_status = if restored_status == ProcessStatus::Suspended {
            ProcessStatus::Suspended
        } else {
            ProcessStatus::Runnable
        };
        let prior = std::mem::replace(
            &mut lease.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::Beam(Box::new(task))),
        );
        let ResidentExecution::PendingSpawn(PendingPlan::Beam(intent)) = prior else {
            unreachable!("pending BEAM activation was prevalidated before leasing")
        };
        lease.process_mut().status = active_status;

        let published = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            publish_external(&lease.process().status);
        }));
        if let Err(payload) = published {
            let active = std::mem::replace(
                &mut lease.body_mut().execution,
                ResidentExecution::PendingSpawn(PendingPlan::Beam(intent)),
            );
            let ResidentExecution::Active(ActiveExecution::Beam(execution)) = active else {
                unreachable!("the private activation retains its exact BEAM task")
            };
            drop(execution);
            lease.process_mut().status = restored_status;
            lease.restore_origin()?;
            std::panic::resume_unwind(payload);
        }

        if lease.process().status == ProcessStatus::Suspended {
            lease.finish_parked();
        } else {
            lease.finish_queued(true);
        }
        Ok(true)
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn resident_startup_drive_allowed(
        &self,
        pid: &Pid,
    ) -> Result<Option<bool>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        Ok(Some(
            self.resident_body(address)
                .startup_drive_gate
                .as_ref()
                .is_none_or(ChildDriveGate::is_released),
        ))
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
        #[cfg(feature = "test-observability")]
        self.resident_observation
            .record_writes(usize::from(self.observe(pid)?.is_some()), 1);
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

    /// Mutably borrow one already validated resident body while no lease is
    /// active for its slot.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn resident_body_mut(&mut self, address: ResidentAddress) -> &mut ResidentBody {
        self.arena[address.slot.index()]
            .body
            .as_deref_mut()
            .expect("an observed resident slot retains its body")
    }

    /// Read any resident while no resident is leased.
    ///
    /// This is the lease-less counterpart to
    /// [`ActiveBeamResidentScope::visit_any_process`].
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
            #[cfg(feature = "test-observability")]
            self.resident_observation.record_read(false);
            visit(None);
            return;
        };
        #[cfg(feature = "test-observability")]
        self.resident_observation.record_read(true);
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
            #[cfg(feature = "test-observability")]
            self.resident_observation.record_read(false);
            visit(None);
            return;
        };
        #[cfg(feature = "test-observability")]
        self.resident_observation.record_read(true);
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
        #[cfg(feature = "test-observability")]
        self.resident_observation.record_writes(
            usize::from(
                self.observe(pid)
                    .expect("an idle resident callback observes a coherent store")
                    .is_some(),
            ),
            1,
        );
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
    /// This is the lease-less counterpart to
    /// [`ActiveBeamResidentScope::with_peer_body_mut`].
    /// A caller which changes runnable, parked, or terminal state must use
    /// this surface rather than [`Self::with_resident_mut`], because under the
    /// store the run lanes *are* the membership.
    pub(crate) fn with_resident_body_disposed<R>(
        &mut self,
        pid: &Pid,
        visit: impl FnOnce(&mut ResidentBody) -> (R, PeerDisposition),
    ) -> Result<Option<R>, ResidentSeatError> {
        let Some(address) = self.writable_address(pid)? else {
            return Ok(None);
        };
        let mut lease = self.lease(address)?;
        let (value, disposition) = visit(lease.body_mut());
        match disposition {
            PeerDisposition::Restore => lease.restore_origin()?,
            PeerDisposition::Parked => lease.finish_parked(),
            PeerDisposition::Queued { front } => {
                let _queued = lease.finish_queued(front);
            }
            #[cfg(all(test, feature = "test-observability"))]
            PeerDisposition::Close => {
                return Err(ResidentSeatError::StaleDirectory);
            }
        }
        Ok(Some(value))
    }

    /// Mutate one already prepared exact resident and select its membership.
    ///
    /// Unlike the PID-shaped convenience surface, this consumes the retained
    /// address directly. No directory observation or route re-resolution can
    /// intervene between preparation and lease acquisition.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn with_resident_address_disposed<R>(
        &mut self,
        address: ResidentAddress,
        visit: impl FnOnce(&mut ResidentBody) -> (R, PeerDisposition),
    ) -> Result<R, ResidentSeatError> {
        let mut lease = self.lease(address)?;
        let (value, disposition) = visit(lease.body_mut());
        match disposition {
            PeerDisposition::Restore => lease.restore_origin()?,
            PeerDisposition::Parked => lease.finish_parked(),
            PeerDisposition::Queued { front } => {
                let _queued = lease.finish_queued(front);
            }
            #[cfg(all(test, feature = "test-observability"))]
            PeerDisposition::Close => return Err(ResidentSeatError::StaleDirectory),
        }
        Ok(value)
    }

    /// Observe heap scalars for one parked resident without exposing its heap.
    pub(crate) fn process_heap_observation(
        &self,
        pid: &Pid,
    ) -> Result<Option<dreamvm_process::ProcessHeapObservation>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        Ok(Some(self.resident_body(address).heap_observation()))
    }

    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    pub(crate) fn selected_exit_trace_observations(
        &mut self,
        pid: &Pid,
    ) -> Result<Vec<crate::SelectedExitTraceObservation>, ResidentSeatError> {
        self.with_resident_body_disposed(pid, |body| {
            (
                body.selected_exit_trace_observations(),
                PeerDisposition::Restore,
            )
        })
        .map(Option::unwrap_or_default)
    }

    /// Update one parked resident's full-sweep policy and exact heap together.
    pub(crate) fn set_process_fullsweep_after(
        &mut self,
        pid: &Pid,
        value: u32,
    ) -> Result<Option<u32>, ResidentSeatError> {
        self.with_resident_body_disposed(pid, |body| {
            (body.set_fullsweep_after(value), PeerDisposition::Restore)
        })
    }

    /// Update one parked resident's binary-vheap floor and exact heap together.
    pub(crate) fn set_process_min_bin_vheap_size(
        &mut self,
        pid: &Pid,
        value: usize,
        vm_floor: usize,
    ) -> Result<Option<usize>, ResidentSeatError> {
        self.with_resident_body_disposed(pid, |body| {
            (
                body.set_min_bin_vheap_size(value, vm_floor),
                PeerDisposition::Restore,
            )
        })
    }

    /// Mutate two residents as one operation, with no lease held.
    ///
    /// The first resident is leased and the second withdrawn beneath it, so
    /// the unwind ordering matches
    /// [`ActiveBeamResidentScope::with_two_peer_bodies_mut`]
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

    /// Visit every parked nonheap record beside its owned heap census.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn visit_residents_with_heap_observation(
        &self,
        mut visit: impl for<'resident> FnMut(
            &'resident Process,
            Option<dreamvm_process::ProcessHeapObservation>,
        ),
    ) {
        for slot in &self.arena {
            if let Some(body) = slot.body.as_deref() {
                visit(&body.process, Some(body.heap_observation()));
            }
        }
    }

    /// Whether any resident is indexed under `kind`.
    pub(crate) fn has_pending(&self, kind: PendingResidentKind) -> bool {
        match kind {
            PendingResidentKind::Spawn => !self.pending_spawn.order.is_empty(),
            PendingResidentKind::Introspect => !self.pending_introspect.order.is_empty(),
            PendingResidentKind::Trap => !self.pending_trap.order.is_empty(),
            #[cfg(feature = "term-heap-kernel-migration")]
            PendingResidentKind::OwnerExit => !self.pending_owner_exit.order.is_empty(),
            #[cfg(feature = "term-heap-kernel-migration")]
            PendingResidentKind::Service => !self.pending_service.order.is_empty(),
            #[cfg(feature = "term-heap-kernel-migration")]
            PendingResidentKind::Action => !self.pending_action.order.is_empty(),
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

    /// Reserve pending work for an exact deferred selected close.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_pending_deferred_selected_closing(
        &mut self,
        pid: &Pid,
        kind: PendingResidentKind,
    ) -> Result<PreparedPendingResident, ResidentSeatError> {
        let address = self.deferred_selected_closing_address(pid)?;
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

    /// Reserve the pre-sized scheduler action index for one exact route.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_postlease_reconcile(
        &mut self,
        request: PreparedResidentPostleaseReconcile,
    ) -> Result<PreparedResidentReconcile, PreparedResidentPostleaseReconcile> {
        if !matches!(
            self.directory.re_resolve_route(request.route()),
            PidRouteRelation::Current
        ) {
            return Err(request);
        }
        let route_key = request.route().key();
        let Ok(Some(address)) = self.observe(route_key.pid()) else {
            return Err(request);
        };
        if address.directory != route_key.directory_generation()
            || address.route != Some(route_key.route_epoch())
        {
            return Err(request);
        }
        let (_, cause) = request.into_parts();
        Ok(PreparedResidentReconcile::Semantic { address, cause })
    }

    /// Nominate a resident for a slot-boundary wake.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn queue_wakeup(&mut self, pid: Pid) {
        self.pending_wakeups.push(pid);
    }

    /// Whether any resident has been nominated for a wake.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn has_pending_wakeups(&self) -> bool {
        !self.pending_wakeups.is_empty()
    }

    /// Take every nomination staged since the last drain.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn take_pending_wakeups(&mut self) -> Vec<Pid> {
        std::mem::take(&mut self.pending_wakeups)
    }

    #[cfg(test)]
    pub(crate) fn stopped_len(&self) -> usize {
        self.index.len()
    }

    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn stopped_resident_routes(&self) -> Vec<(Pid, DirectoryGeneration)> {
        self.arena
            .iter()
            .filter_map(|slot| {
                let body = slot.body.as_ref()?;
                let generation = slot.directory_generation?;
                slot.route_epoch
                    .is_none()
                    .then(|| (body.process.pid.clone(), generation))
            })
            .collect()
    }

    /// Adopt the initial route in the concrete slot before directory publish.
    #[cfg(feature = "beam")]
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
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.pending_owner_exit.members.contains(&slot_id)
            && !self
                .pending_owner_exit
                .order
                .iter()
                .any(|pending| pending.slot == slot_id && pending.route.is_none())
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.pending_service.members.contains(&slot_id)
            && !self
                .pending_service
                .order
                .iter()
                .any(|pending| pending.slot == slot_id && pending.route.is_none())
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.pending_action.members.contains(&slot_id)
            && !self
                .pending_action
                .order
                .iter()
                .any(|pending| pending.slot == slot_id && pending.route.is_none())
        {
            return Err(ResidentSeatError::StaleDirectory);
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
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.pending_owner_exit.members.contains(&slot_id) {
            let pending_address = self
                .pending_owner_exit
                .order
                .iter_mut()
                .find(|pending| pending.slot == slot_id)
                .ok_or(ResidentSeatError::StaleDirectory)?;
            if pending_address.route.is_some() {
                return Err(ResidentSeatError::StaleDirectory);
            }
            pending_address.route = Some(RouteEpoch::INITIAL);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.pending_service.members.contains(&slot_id) {
            let pending_address = self
                .pending_service
                .order
                .iter_mut()
                .find(|pending| pending.slot == slot_id)
                .ok_or(ResidentSeatError::StaleDirectory)?;
            if pending_address.route.is_some() {
                return Err(ResidentSeatError::StaleDirectory);
            }
            pending_address.route = Some(RouteEpoch::INITIAL);
        }
        #[cfg(feature = "term-heap-kernel-migration")]
        if self.pending_action.members.contains(&slot_id) {
            let pending_address = self
                .pending_action
                .order
                .iter_mut()
                .find(|pending| pending.slot == slot_id)
                .ok_or(ResidentSeatError::StaleDirectory)?;
            if pending_address.route.is_some() {
                return Err(ResidentSeatError::StaleDirectory);
            }
            pending_address.route = Some(RouteEpoch::INITIAL);
        }
        Ok(CommittedResidentInitialRoute {
            store: Some(self),
            address,
        })
    }

    #[cfg(all(test, feature = "test-observability"))]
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
        let mut published = self.take_pending(kind);
        let mut pids = Vec::with_capacity(published.len());
        for address in published.iter().copied() {
            if self.prevalidate_address(address).is_ok() {
                pids.push(self.resident_body(address).process.pid.clone());
            }
        }
        published.clear();
        self.pending_index_mut(kind)
            .restore_drained_storage(published);
        pids
    }

    /// Count one purpose-bound pending index without disturbing its storage.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn pending_len(&self, kind: PendingResidentKind) -> usize {
        match kind {
            PendingResidentKind::Spawn => self.pending_spawn.order.len(),
            PendingResidentKind::Introspect => self.pending_introspect.order.len(),
            PendingResidentKind::Trap => self.pending_trap.order.len(),
            PendingResidentKind::OwnerExit => self.pending_owner_exit.order.len(),
            PendingResidentKind::Service => self.pending_service.order.len(),
            PendingResidentKind::Action => self.pending_action.order.len(),
        }
    }

    /// Observe the exact-generation resident at the owner-action FIFO front.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn pending_action_front_pid(&self) -> Option<Pid> {
        let address = *self.pending_action.order.first()?;
        self.prevalidate_address(address)
            .expect("an indexed resident Action retains its exact generation");
        Some(self.resident_body(address).process.pid.clone())
    }

    /// Observe the FIFO front of the owner-exit retry index without claiming
    /// either resident half.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn pending_owner_exit_front(&self) -> Option<(Pid, u64)> {
        let address = *self.pending_owner_exit.order.first()?;
        self.prevalidate_pending_owner_exit_address(address)
            .expect("an indexed owner-exit retry retains its exact authority");
        let body = self.resident_body(address);
        let pending = body
            .pending_owner_exit
            .as_ref()
            .expect("an indexed owner-exit retry retains its attachment");
        Some((body.process.pid.clone(), pending.retry_not_before_ms()))
    }

    /// Whether the indexed owner-exit front already owns its directory close.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn pending_owner_exit_front_is_closing(&self) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.pending_owner_exit.order.first().copied() else {
            return Ok(false);
        };
        let closing = self.prevalidate_pending_owner_exit_address(address)?;
        let body = self.resident_body(address);
        let Some(prepared) = body
            .pending_owner_exit
            .as_ref()
            .and_then(crate::process_kernel::PendingSelectedResidentTerminal::prepared_closing)
        else {
            return Ok(false);
        };
        if prepared.closing_resident().address != address
            || !prepared.closing_owner_exit().matches_resident_close(
                &self.directory,
                &body.process.pid,
                address.directory,
            )
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(closing)
    }

    /// Earliest absolute retry deadline retained by the owner-exit index.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn pending_owner_exit_earliest_deadline(&self) -> Option<u64> {
        self.pending_owner_exit
            .order
            .iter()
            .map(|address| {
                self.prevalidate_pending_owner_exit_address(*address)
                    .expect("an indexed owner-exit retry retains its exact authority");
                let deadline = self
                    .resident_body(*address)
                    .pending_owner_exit
                    .as_ref()
                    .expect("an indexed owner-exit retry retains its attachment")
                    .retry_not_before_ms();
                deadline
            })
            .min()
    }

    /// Make one inventoried owner exit immediately eligible after its
    /// pre-callback receive event becomes durable.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn release_trace_blocked_owner_exit(
        &mut self,
        pid: &Pid,
        now_ms: u64,
    ) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(false);
        };
        self.prevalidate_address(address)?;
        if !self.pending_owner_exit.members.contains(&address.slot) {
            return Ok(false);
        }
        let Some(pending) = self.resident_body_mut(address).pending_owner_exit.as_mut() else {
            return Ok(false);
        };
        pending.set_retry_not_before_ms(now_ms);
        Ok(true)
    }

    /// Coalesce one allocation-complete resident-service retry nomination.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn nominate_pending_service(
        &mut self,
        pid: &Pid,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> Result<(), ResidentSeatError> {
        self.nominate_pending_service_kind(
            pid,
            PendingResidentServiceKind::General,
            attempt,
            retry_not_before_ms,
        )
    }

    /// Coalesce one same-IP lexical semantic Service nomination.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn nominate_pending_lexical_semantic_service(
        &mut self,
        pid: &Pid,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> Result<(), ResidentSeatError> {
        self.nominate_pending_service_kind(
            pid,
            PendingResidentServiceKind::LexicalSemantic,
            attempt,
            retry_not_before_ms,
        )
    }

    /// Coalesce one same-IP selected receive-removal Service nomination.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn nominate_pending_receive_removal_service(
        &mut self,
        pid: &Pid,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> Result<(), ResidentSeatError> {
        self.nominate_pending_service_kind(
            pid,
            PendingResidentServiceKind::ReceiveRemoval,
            attempt,
            retry_not_before_ms,
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn nominate_pending_service_kind(
        &mut self,
        pid: &Pid,
        kind: PendingResidentServiceKind,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> Result<(), ResidentSeatError> {
        let prepared = self.prepare_pending_pid(pid, PendingResidentKind::Service)?;
        let mut lease = self.lease(prepared.address)?;
        if lease.body().pending_owner_exit.is_some()
            || lease.body().deferred_owner_exit.is_some()
            || matches!(
                lease.process().status,
                ProcessStatus::Exiting(_) | ProcessStatus::Exited
            )
        {
            lease.restore_origin()?;
            return Ok(());
        }
        match lease.body_mut().pending_service.as_mut() {
            Some(pending) => {
                if prepared.insert {
                    lease.restore_origin()?;
                    return Err(ResidentSeatError::StaleDirectory);
                }
                if pending.kind == PendingResidentServiceKind::General
                    || kind == PendingResidentServiceKind::General
                {
                    pending.kind = PendingResidentServiceKind::General;
                    pending.attempt = pending.attempt.max(attempt);
                    pending.retry_not_before_ms =
                        pending.retry_not_before_ms.min(retry_not_before_ms);
                } else {
                    pending.kind = kind;
                    pending.attempt = attempt;
                    pending.retry_not_before_ms = retry_not_before_ms;
                }
            }
            None => {
                if !prepared.insert {
                    lease.restore_origin()?;
                    return Err(ResidentSeatError::StaleDirectory);
                }
                lease.body_mut().pending_service = Some(PendingResidentServiceRetry {
                    kind,
                    attempt,
                    retry_not_before_ms,
                });
                lease.commit_pending(prepared);
            }
        }
        lease.restore_origin()
    }

    /// Whether one exact live resident already has a service retry authority.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resident_has_pending_service(
        &self,
        pid: &Pid,
    ) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(false);
        };
        self.prevalidate_address(address)?;
        Ok(self.resident_body(address).pending_service.is_some())
    }

    /// Whether one exact live resident retains the stable-ingress Action.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resident_has_pending_action(&self, pid: &Pid) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(false);
        };
        self.prevalidate_address(address)?;
        Ok(self.pending_action.members.contains(&address.slot))
    }

    /// Whether one exact live resident owns a semantic Service barrier.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resident_has_pending_lexical_semantic_service(
        &self,
        pid: &Pid,
    ) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(false);
        };
        self.prevalidate_address(address)?;
        Ok(self
            .resident_body(address)
            .pending_service
            .is_some_and(|pending| pending.kind == PendingResidentServiceKind::LexicalSemantic))
    }

    /// Whether one exact live resident owns a receive-removal cutoff.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resident_has_pending_receive_removal_service(
        &self,
        pid: &Pid,
    ) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(false);
        };
        self.prevalidate_address(address)?;
        Ok(self
            .resident_body(address)
            .pending_service
            .is_some_and(|pending| pending.kind == PendingResidentServiceKind::ReceiveRemoval))
    }

    /// Whether one stronger selected terminal purpose owns this resident.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn resident_has_pending_owner_exit(
        &self,
        pid: &Pid,
    ) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(false);
        };
        self.prevalidate_address(address)?;
        let body = self.resident_body(address);
        Ok(self.pending_owner_exit.members.contains(&address.slot)
            || body.pending_owner_exit.is_some()
            || body.deferred_owner_exit.is_some()
            || matches!(body.process.status, ProcessStatus::Exiting(_)))
    }

    /// Observe the exact FIFO front without withdrawing its retry authority.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn pending_service_front(&self) -> Option<PendingResidentServiceObservation> {
        let address = *self.pending_service.order.first()?;
        self.prevalidate_address(address)
            .expect("an indexed service retry retains a live address");
        let body = self.resident_body(address);
        let pending = body
            .pending_service
            .expect("an indexed service retry retains its body attachment");
        Some(PendingResidentServiceObservation {
            address,
            pid: body.process.pid.clone(),
            retry: pending,
        })
    }

    /// Earliest absolute resident-service retry deadline.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn pending_service_earliest_deadline(&self) -> Option<u64> {
        self.pending_service
            .order
            .iter()
            .map(|address| {
                self.prevalidate_address(*address)
                    .expect("an indexed service retry retains a live address");
                self.resident_body(*address)
                    .pending_service
                    .expect("an indexed service retry retains its body attachment")
                    .retry_not_before_ms
            })
            .min()
    }

    /// Rotate one not-yet-due resident-service retry behind its FIFO peers.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn rotate_pending_service_front(&mut self) {
        self.pending_service.rotate_front_to_back();
    }

    /// Re-arm and rotate the still-indexed resident-service front.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn renew_pending_service_front(
        &mut self,
        observed: &PendingResidentServiceObservation,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> Result<(), ResidentSeatError> {
        let address = *self
            .pending_service
            .order
            .first()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if address != observed.address {
            return Err(ResidentSeatError::StaleDirectory);
        }
        self.prevalidate_address(address)?;
        let mut lease = self.lease(address)?;
        if lease.process().pid != observed.pid
            || lease.body().pending_service != Some(observed.retry)
        {
            lease.restore_origin()?;
            return Err(ResidentSeatError::StaleDirectory);
        }
        lease.body_mut().pending_service = Some(PendingResidentServiceRetry {
            kind: observed.retry.kind,
            attempt,
            retry_not_before_ms,
        });
        lease.restore_origin()?;
        self.pending_service.rotate_front_to_back();
        Ok(())
    }

    /// Retire one successfully completed resident-service front.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn complete_pending_service_front(
        &mut self,
        observed: &PendingResidentServiceObservation,
    ) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.pending_service.order.first().copied() else {
            return Ok(false);
        };
        if address != observed.address {
            return Err(ResidentSeatError::StaleDirectory);
        }
        self.prevalidate_address(address)?;
        let mut lease = self.lease(address)?;
        if lease.process().pid != observed.pid
            || lease.body().pending_service != Some(observed.retry)
        {
            lease.restore_origin()?;
            return Err(ResidentSeatError::StaleDirectory);
        }
        lease.remove_pending(PendingResidentKind::Service);
        lease.body_mut().pending_service = None;
        lease.restore_origin()?;
        Ok(true)
    }

    /// Rotate one not-yet-due owner-exit retry behind its FIFO peers.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn rotate_pending_owner_exit_front(&mut self) {
        self.pending_owner_exit.rotate_front_to_back();
    }

    /// Claim one pending owner-exit resident and its retained reinsert capacity.
    ///
    /// The address is validated before it leaves the index. If lease
    /// acquisition rejects, the exact address is restored through the capacity
    /// reserved by its original insertion.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn claim_pending_owner_exit_front(
        &mut self,
    ) -> Result<Option<(RunLease<'_>, PreparedPendingResident)>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let Some(address) = self.pending_owner_exit.order.first().copied() else {
            return Ok(None);
        };
        self.prevalidate_pending_owner_exit_address(address)?;
        self.next_lease_generation
            .0
            .checked_add(1)
            .ok_or(ResidentSeatError::LeaseGenerationExhausted)?;
        let mut lease = self.lease_prevalidated(address);
        let prepared = lease.take_pending_current(PendingResidentKind::OwnerExit);
        Ok(Some((lease, prepared)))
    }

    fn pending_index_mut(&mut self, kind: PendingResidentKind) -> &mut PendingResidentIndex {
        match kind {
            PendingResidentKind::Spawn => &mut self.pending_spawn,
            PendingResidentKind::Introspect => &mut self.pending_introspect,
            PendingResidentKind::Trap => &mut self.pending_trap,
            #[cfg(feature = "term-heap-kernel-migration")]
            PendingResidentKind::OwnerExit => &mut self.pending_owner_exit,
            #[cfg(feature = "term-heap-kernel-migration")]
            PendingResidentKind::Service => &mut self.pending_service,
            #[cfg(feature = "term-heap-kernel-migration")]
            PendingResidentKind::Action => &mut self.pending_action,
        }
    }

    fn remove_pending_slot(&mut self, slot: SlotId) {
        self.pending_spawn.remove(slot);
        self.pending_introspect.remove(slot);
        self.pending_trap.remove(slot);
        #[cfg(feature = "term-heap-kernel-migration")]
        self.pending_owner_exit.remove(slot);
        #[cfg(feature = "term-heap-kernel-migration")]
        self.pending_service.remove(slot);
        #[cfg(feature = "term-heap-kernel-migration")]
        self.pending_action.remove(slot);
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

    #[cfg(feature = "beam")]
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

    /// Lease one parked selected resident whose directory is already closing.
    ///
    /// Ordinary PID lookup is intentionally unavailable after the close claim.
    /// This path therefore accepts only the pre-claim Store address joined to
    /// the lower owner-exit's exact `ResidentCloseClaim`.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn lease_selected_closing(
        &mut self,
        closing: &PreparedClosingResident,
        owner_exit: &dreamvm_process::PreparedSelectedOwnerExit,
    ) -> RunLease<'_> {
        let address = closing.address;
        self.require_home()
            .expect("a selected closing resident is leased on its Store home");
        assert!(
            self.recovery.is_none(),
            "a closing lease cannot bypass recovery"
        );
        self.prevalidate_closing_installed(address, closing, owner_exit)
            .expect("a selected closing address retains its exact Store slot and claim");
        let lease = self.lease_prevalidated(address);
        lease
            .prevalidate_closing(closing, owner_exit)
            .expect("a leased selected closing resident retains its exact claim");
        lease
    }

    /// Lease the exact prepared close retained by one deferred host terminal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn lease_deferred_selected_closing(
        &mut self,
        pid: &Pid,
    ) -> Result<Option<RunLease<'_>>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let Some(key) = ResidentKey::from_pid(&self.identity_domain, pid) else {
            return Ok(None);
        };
        if !self.index.contains_key(&key) {
            return Ok(None);
        }
        let address = self.deferred_selected_closing_address(pid)?;
        self.lease(address).map(Some)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn deferred_selected_closing_address(
        &self,
        pid: &Pid,
    ) -> Result<ResidentAddress, ResidentSeatError> {
        let key = ResidentKey::from_pid(&self.identity_domain, pid)
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let slot = self
            .index
            .get(&key)
            .copied()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let address = self.current_address(slot)?;
        let body = self.arena[slot.index()]
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if &body.process.pid != pid {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let prepared = body
            .deferred_owner_exit
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if prepared.closing_resident().address != address
            || !prepared.closing_owner_exit().matches_resident_close(
                &self.directory,
                pid,
                address.directory,
            )
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(address)
    }

    /// Reclaim one exact unwind-restored body for an explicit disposition.
    ///
    /// Ordinary dequeue remains blocked while any recovery is pending. The
    /// scheduler must either restore the saved membership or reclaim the exact
    /// address and select a fresh parked, queued, or terminal disposition.
    #[cfg(test)]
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

    #[cfg(feature = "beam")]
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
        self.prevalidate_extracted_local(address, body)?;
        let pid = &body.process.pid;
        if self.directory.directory_generation(pid) != Some(address.directory) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let route = match self.directory.resolve_route(pid) {
            Ok(route) => Some(route),
            Err(PidMigrationError::RoutesDisabled) => None,
            Err(error) => return Err(ResidentSeatError::Route(error)),
        };
        if self.validate_route(pid, address.directory, route.as_ref())? != address.route {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    fn prevalidate_extracted_local(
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
            || !body
                .execution
                .attachments_match(&self.identity_domain, pid, address.directory)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn prevalidate_extracted_pinned_activation(
        &self,
        address: ResidentAddress,
        body: &ResidentBody,
        activation: &PendingSpawnActivation<'_>,
    ) -> Result<(), ResidentSeatError> {
        self.prevalidate_extracted_local(address, body)?;
        if !activation.validates_pending_route(
            &body.process.pid,
            address.directory,
            address.route,
            self.home,
        ) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prevalidate_closing_installed(
        &self,
        address: ResidentAddress,
        closing: &PreparedClosingResident,
        owner_exit: &dreamvm_process::PreparedSelectedOwnerExit,
    ) -> Result<(), ResidentSeatError> {
        if closing.address != address || self.index.get(&address.key) != Some(&address.slot) {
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
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let origin = match slot.membership {
            Membership::Parked => LeaseOrigin::Parked,
            Membership::Queued(gap) => LeaseOrigin::Queued(gap),
            Membership::Leased { .. }
            | Membership::Closing { .. }
            | Membership::Vacant { .. }
            | Membership::RecoveryPending { .. } => {
                return Err(ResidentSeatError::StaleDirectory);
            }
        };
        if let LeaseOrigin::Queued(gap) = origin {
            self.prevalidate_gap(address.slot, gap)?;
        }
        self.next_lease_generation
            .0
            .checked_add(1)
            .ok_or(ResidentSeatError::LeaseGenerationExhausted)?;
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let pid = &body.process.pid;
        if ResidentKey::from_pid(&self.identity_domain, pid) != Some(address.key)
            || !owner_exit.matches_resident_close(&self.directory, pid, address.directory)
            || !body
                .execution
                .attachments_match(&self.identity_domain, pid, address.directory)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prevalidate_closing_extracted(
        &self,
        address: ResidentAddress,
        body: &ResidentBody,
        closing: &PreparedClosingResident,
        owner_exit: &dreamvm_process::PreparedSelectedOwnerExit,
    ) -> Result<(), ResidentSeatError> {
        if closing.address != address || self.index.get(&address.key) != Some(&address.slot) {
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
            || !owner_exit.matches_resident_close(&self.directory, pid, address.directory)
            || !body
                .execution
                .attachments_match(&self.identity_domain, pid, address.directory)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prevalidate_closing_claim(
        &self,
        address: ResidentAddress,
        body: &ResidentBody,
        closing: &PreparedClosingResident,
        claim: &ResidentCloseClaim,
    ) -> Result<(), ResidentSeatError> {
        if closing.address != address || self.index.get(&address.key) != Some(&address.slot) {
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
            || !claim.matches(&self.directory, pid, address.directory)
            || !body
                .execution
                .attachments_match(&self.identity_domain, pid, address.directory)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    #[cfg(feature = "beam")]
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
        self.queued_depth.fetch_add(1, Ordering::Release);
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
        self.queued_depth.fetch_add(1, Ordering::Release);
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
        let previous = self.queued_depth.fetch_sub(1, Ordering::Release);
        assert!(previous > 0, "queued depth cannot underflow");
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
        self.queued_depth.fetch_add(1, Ordering::Release);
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

/// Rollback-armed claim of one selected pending BEAM intent.
///
/// The resident remains withdrawn and temporarily carries the zero-task
/// execution shape while the child heap imports the intent's immutable roles.
/// Dropping an uncommitted claim restores both the exact move-only intent and
/// its original FIFO-front membership without allocation.
#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
pub(crate) struct PendingBeamIntentClaim<'claim, 'store> {
    lease: &'claim mut RunLease<'store>,
    intent: Option<SpawnIntent>,
    pending: Option<PreparedPendingResident>,
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl PendingBeamIntentClaim<'_, '_> {
    pub(crate) fn take_intent(&mut self) -> SpawnIntent {
        self.intent
            .take()
            .expect("an armed pending-spawn claim retains its exact intent")
    }

    pub(crate) fn restore_intent(&mut self, intent: SpawnIntent) {
        assert!(
            self.intent.replace(intent).is_none(),
            "one pending-spawn claim restores its intent once"
        );
    }

    pub(crate) fn process(&self) -> &Process {
        self.lease.process()
    }

    pub(crate) fn process_mut(&mut self) -> &mut Process {
        self.lease.process_mut()
    }

    pub(crate) fn with_heap_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> R {
        if std::env::var_os("DREAM_LOCAL_SPAWN_TRACE").is_some() {
            eprintln!(
                "pending-spawn claim heap scope enter pid={:?}",
                self.lease.process().pid
            );
        }
        self.lease
            .with_taskless_gc_scope(run)
            .expect("a pending-spawn claim installs the exact zero-task shape")
    }

    pub(crate) fn with_heap_scope_pinned_activation<R>(
        &mut self,
        activation: &PendingSpawnActivation<'_>,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> R {
        self.lease
            .with_taskless_gc_scope_pinned_activation(activation, run)
            .expect("a pinned pending-spawn claim installs the exact zero-task shape")
    }

    pub(crate) fn commit(mut self, task: Task<crate::LatencyPolicy>) {
        assert!(
            self.intent.is_none(),
            "a committed pending-spawn claim consumed its move-only intent"
        );
        let prior = std::mem::replace(
            &mut self.lease.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::Beam(Box::new(task))),
        );
        assert!(
            matches!(prior, ResidentExecution::Active(ActiveExecution::Taskless)),
            "a pending-spawn commit replaces only its private zero-task shape"
        );
        self.pending.take();
    }

    pub(crate) fn commit_taskless(mut self) {
        assert!(
            self.intent.is_none(),
            "a terminal pending-spawn claim consumed its move-only intent"
        );
        assert!(
            matches!(
                self.lease.body().execution,
                ResidentExecution::Active(ActiveExecution::Taskless)
            ),
            "a terminal pending-spawn claim retains its private zero-task shape"
        );
        self.pending.take();
    }
}

#[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
impl Drop for PendingBeamIntentClaim<'_, '_> {
    fn drop(&mut self) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        let intent = self
            .intent
            .take()
            .expect("an uncommitted pending-spawn claim retains its intent");
        let prior = std::mem::replace(
            &mut self.lease.body_mut().execution,
            ResidentExecution::PendingSpawn(PendingPlan::Beam(intent)),
        );
        assert!(
            matches!(prior, ResidentExecution::Active(ActiveExecution::Taskless)),
            "pending-spawn rollback restores only its private zero-task shape"
        );
        self.lease.restore_pending_front(pending);
    }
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

    /// Move one already-selected non-BEAM execution holder out of the
    /// resident union while leaving its prepared external attachment exact.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prevalidate_selected_terminal_holder(
        &self,
        expected: ResidentTerminalAttachment,
    ) -> Result<(), ResidentSeatError> {
        self.body()
            .execution
            .prevalidate_selected_terminal_holder(expected)
    }

    /// Commit a prevalidated holder reprojection after its external payload
    /// has been detached. No fallible work remains in this tail.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_selected_terminal_holder_reprojection(
        &mut self,
        expected: ResidentTerminalAttachment,
    ) -> Option<ResidentExecution> {
        self.body_mut()
            .execution
            .commit_selected_terminal_holder_reprojection(expected)
    }

    /// Replace the execution variant in an invariant-fault unit fixture.
    ///
    /// Production code has no execution replacement capability. Tests that
    /// exercise typed attachment and variant mismatch failures need to build
    /// deliberately inconsistent residents before invoking the fail-closed
    /// preflight.
    #[cfg(test)]
    pub(crate) fn replace_execution_for_test(&mut self, execution: ResidentExecution) {
        self.body_mut().execution = execution;
    }

    /// Observe the exact terminal attachment in an invariant-fault fixture.
    #[cfg(test)]
    pub(crate) fn terminal_attachment_for_test(&self) -> ResidentTerminalAttachment {
        self.body().execution.terminal_attachment()
    }

    pub(crate) fn address(&self) -> ResidentAddress {
        self.address
    }

    /// Capture this exact current address before a selected close claim.
    ///
    /// The returned token has no closing authority until a later Store
    /// operation joins it to the matching prepared owner-exit claim.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_closing_resident(&self) -> PreparedClosingResident {
        self.prevalidate();
        PreparedClosingResident {
            address: self.address,
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn prevalidate_closing(
        &self,
        closing: &PreparedClosingResident,
        owner_exit: &dreamvm_process::PreparedSelectedOwnerExit,
    ) -> Result<(), ResidentSeatError> {
        self.store().prevalidate_closing_extracted(
            self.address,
            self.body(),
            closing,
            owner_exit,
        )?;
        let slot = &self.store().arena[self.address.slot.index()];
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

    /// Prevalidate parking after the directory generation entered `Closing`.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_closing_disposition(
        &self,
        closing: &PreparedClosingResident,
        owner_exit: &dreamvm_process::PreparedSelectedOwnerExit,
    ) -> PreparedClosingLeaseDisposition {
        self.prevalidate_closing(closing, owner_exit)
            .expect("a selected closing lease retains its exact close claim");
        PreparedClosingLeaseDisposition {
            address: self.address,
        }
    }

    pub(crate) fn process(&self) -> &Process {
        &self.body().process
    }

    pub(crate) fn process_mut(&mut self) -> &mut Process {
        &mut self.body_mut().process
    }

    pub(crate) fn terminal_attachment(&self) -> ResidentTerminalAttachment {
        self.body().execution.terminal_attachment()
    }

    #[cfg(any(not(feature = "beam"), feature = "term-heap-kernel-migration"))]
    pub(crate) fn execution_kind(&self) -> ResidentExecutionKind {
        self.body().execution.kind()
    }

    /// Claim the exact selected spawn FIFO front after all lease checks.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn claim_pending_beam_intent(
        &mut self,
    ) -> Result<PendingBeamIntentClaim<'_, 'store>, ResidentSeatError> {
        if !matches!(
            self.body().execution,
            ResidentExecution::PendingSpawn(PendingPlan::Beam(_))
        ) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let pending = self.take_pending_current(PendingResidentKind::Spawn);
        let prior = std::mem::replace(
            &mut self.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::Taskless),
        );
        let ResidentExecution::PendingSpawn(PendingPlan::Beam(intent)) = prior else {
            unreachable!("the pending-spawn variant was checked before withdrawal")
        };
        Ok(PendingBeamIntentClaim {
            lease: self,
            intent: Some(intent),
            pending: Some(pending),
        })
    }

    /// Withdraw the current resident's exact pending-index entry after its
    /// lease has made every fallible ownership check.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn take_pending_current(&mut self, kind: PendingResidentKind) -> PreparedPendingResident {
        let address = self.address;
        let pending = self.store_mut().pending_index_mut(kind);
        assert_eq!(
            pending.order.first(),
            Some(&address),
            "a current pending claim retains the observed FIFO front"
        );
        assert_eq!(
            pending.take_front(),
            Some(address),
            "a current pending claim withdraws its exact address"
        );
        PreparedPendingResident {
            address,
            kind,
            insert: true,
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn remove_pending(&mut self, kind: PendingResidentKind) {
        let slot = self.address.slot;
        self.store_mut().pending_index_mut(kind).remove(slot);
    }

    /// Publish one pre-reserved pending membership while this resident stays
    /// withdrawn.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_pending(&mut self, prepared: PreparedPendingResident) {
        #[cfg(feature = "term-heap-kernel-migration")]
        if prepared.kind == PendingResidentKind::OwnerExit {
            self.remove_pending(PendingResidentKind::Service);
            self.body_mut().pending_service = None;
        }
        self.store_mut().commit_prepared_pending(prepared);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn restore_pending_front(&mut self, prepared: PreparedPendingResident) {
        assert!(
            prepared.insert,
            "a withdrawn pending front must be restored"
        );
        self.store_mut()
            .pending_index_mut(prepared.kind)
            .restore_prepared_front(prepared.address);
    }

    /// Cancel the exact coalesced service nomination before a stronger
    /// terminal purpose restores this lease.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn clear_pending_service(&mut self) {
        self.remove_pending(PendingResidentKind::Service);
        self.body_mut().pending_service = None;
    }

    /// Retain one immediate General Service disposition under this exact
    /// withdrawn lease. Every index allocation was reserved when the resident
    /// was seated, so this tail is infallible.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn retain_immediate_general_service(&mut self) {
        let _ = self.retain_immediate_service(PendingResidentServiceKind::General);
    }

    /// Retain one immediate selected mailbox-settlement Service disposition
    /// under this exact withdrawn lease.
    ///
    /// A staged reply may have already made a mailbox-aware trap look
    /// runnable. The holder remains the execution authority, so the Action
    /// consumer restores `TrapWaiting` and uses this allocation-complete
    /// purpose instead of publishing the saved bytecode continuation.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn retain_immediate_receive_removal_service(&mut self) -> bool {
        self.retain_immediate_service(PendingResidentServiceKind::ReceiveRemoval)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn retain_immediate_service(&mut self, kind: PendingResidentServiceKind) -> bool {
        if self.body().pending_owner_exit.is_some()
            || self.body().deferred_owner_exit.is_some()
            || matches!(
                self.process().status,
                ProcessStatus::Exiting(_) | ProcessStatus::Exited
            )
        {
            return false;
        }
        let address = self.address;
        let insert = self
            .store_mut()
            .pending_service
            .prepare_insert(address.slot)
            .expect("resident seating reserves one Service index entry");
        match self.body_mut().pending_service.as_mut() {
            Some(pending) => {
                assert!(!insert, "an attached Service retains index membership");
                if pending.kind == PendingResidentServiceKind::General
                    || kind == PendingResidentServiceKind::General
                {
                    pending.kind = PendingResidentServiceKind::General;
                } else {
                    pending.kind = kind;
                }
                pending.attempt = 0;
                pending.retry_not_before_ms = 0;
            }
            None => {
                assert!(insert, "a new Service attachment owns a new index entry");
                self.body_mut().pending_service = Some(PendingResidentServiceRetry {
                    kind,
                    attempt: 0,
                    retry_not_before_ms: 0,
                });
                self.commit_pending(PreparedPendingResident {
                    address,
                    kind: PendingResidentKind::Service,
                    insert,
                });
            }
        }
        true
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn origin_is_queued(&self) -> bool {
        matches!(self.origin, LeaseOrigin::Queued(_))
    }

    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn validate_gc_root_authority(&self) -> Result<(), ResidentRootAuthorityBlock> {
        self.validate_gc_root_authority_with(Self::prevalidate)
    }

    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn validate_gc_root_authority_with(
        &self,
        prevalidate: impl FnOnce(&Self),
    ) -> Result<(), ResidentRootAuthorityBlock> {
        prevalidate(self);
        match &self.body().execution {
            ResidentExecution::Active(ActiveExecution::Taskless)
            | ResidentExecution::Active(ActiveExecution::RustHost(_)) => {}
            #[cfg(feature = "beam")]
            ResidentExecution::Active(ActiveExecution::Beam(_)) => {}
            #[cfg(not(feature = "beam"))]
            ResidentExecution::Active(ActiveExecution::Fiber(_)) => {}
            execution => {
                return Err(ResidentRootAuthorityBlock::Execution(execution.kind()));
            }
        }
        let ResidentStore {
            identity_domain,
            directory,
            home,
            home_thread,
            index,
            arena,
            free_head,
            lanes,
            queued_depth,
            next_lease_generation,
            next_resident_generation,
            recovery,
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            pending_wakeups,
            pending_fiber_apply_cancels,
            limited_residents,
            pending_spawn,
            pending_introspect,
            pending_trap,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_owner_exit,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_service,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_action,
            #[cfg(feature = "test-observability")]
            wake_observation,
            #[cfg(feature = "test-observability")]
            resident_observation,
            #[cfg(test)]
            dequeue_validation_visits,
            #[cfg(test)]
            fail_next_exit_ingress_prepare,
            #[cfg(all(test, feature = "test-observability"))]
            fail_next_beam_child_publication,
        } = self.store();
        let _: &VmIdentityDomain = identity_domain;
        let _: &Arc<PidDirectory> = directory;
        let _: &usize = home;
        let _: &Option<ThreadId> = home_thread;
        let _: &ResidentIndex = index;
        let _: &Vec<ResidentSlot> = arena;
        let _: &SlotId = free_head;
        let _: &[Lane; 3] = lanes;
        let _: &Arc<AtomicUsize> = queued_depth;
        let _: &LeaseGeneration = next_lease_generation;
        let _: &ResidentGeneration = next_resident_generation;
        let _: &Option<RecoveryMarker> = recovery;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &Vec<Pid> = pending_wakeups;
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let _: &Vec<Pid> = pending_fiber_apply_cancels;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &OwnedBatchQueue<Pid> = pending_fiber_apply_cancels;
        let _: &HashSet<SlotId> = limited_residents;
        let _: &PendingResidentIndex = pending_spawn;
        let _: &PendingResidentIndex = pending_introspect;
        let _: &PendingResidentIndex = pending_trap;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &PendingResidentIndex = pending_owner_exit;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &PendingResidentIndex = pending_service;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &PendingResidentIndex = pending_action;
        #[cfg(feature = "test-observability")]
        let _: &crate::authority_observation::WakeMembershipCounters = wake_observation;
        #[cfg(feature = "test-observability")]
        let _: &dreamvm_process::authority_observation::ResidentLookupCounters =
            resident_observation;
        let _: fn(&ResidentSlot) = ResidentSlot::assert_gc_field_contract;
        let _: fn(&Lane) = Lane::assert_gc_field_contract;
        let _: fn(&PendingResidentIndex) = PendingResidentIndex::assert_gc_field_contract;
        #[cfg(test)]
        let _: &Cell<usize> = dequeue_validation_visits;
        #[cfg(test)]
        let _: &bool = fail_next_exit_ingress_prepare;
        #[cfg(all(test, feature = "test-observability"))]
        let _: &bool = fail_next_beam_child_publication;
        let ResidentBody {
            #[cfg(test)]
            terminal_status_drop_probe,
            #[cfg(test)]
            drop_probe,
            execution: _,
            monitor_tags,
            startup_cleanup,
            startup_drive_gate,
            pending_self_gc,
            pending_self_system_task,
            pending_self_signal_drain,
            #[cfg(feature = "term-heap-kernel-migration")]
                pending_owner_exit: _,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_service,
            #[cfg(feature = "term-heap-kernel-migration")]
                deferred_owner_exit: _,
            process: _,
            #[cfg(feature = "term-heap-kernel-migration")]
                heap: _,
        } = self.body();
        #[cfg(test)]
        let _: &Option<Arc<std::sync::atomic::AtomicBool>> = terminal_status_drop_probe;
        #[cfg(test)]
        let _: &Option<ResidentDropProbe> = drop_probe;
        let _: &HashMap<DreamRef, OffHeapTerm> = monitor_tags;
        let _: &Option<ExactChildCleanup> = startup_cleanup;
        let _: &Option<ChildDriveGate> = startup_drive_gate;
        let _: &bool = pending_self_gc;
        let _: &bool = pending_self_system_task;
        let _: &bool = pending_self_signal_drain;
        #[cfg(feature = "term-heap-kernel-migration")]
        let _: &Option<PendingResidentServiceRetry> = pending_service;
        let _: fn(&ResidentBody) = ResidentBody::assert_gc_field_contract;
        Ok(())
    }

    /// Validate that this exact withdrawn body may mint a Store root scope.
    ///
    /// The result carries no authority. Root authority is still minted only
    /// inside the higher-ranked Beam or taskless projection which immediately
    /// consumes it with the same resident body.
    #[cfg(feature = "beam")]
    pub(crate) fn prevalidate_gc_root_scope(&self) -> Result<(), ResidentRootAuthorityBlock> {
        self.validate_gc_root_authority()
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
        self.validate_gc_root_authority()
            .expect("an unparked active BEAM lease has enumerable Store roots");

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
            startup_cleanup,
            startup_drive_gate: _,
            pending_self_gc,
            pending_self_system_task,
            pending_self_signal_drain,
            #[cfg(feature = "term-heap-kernel-migration")]
                pending_owner_exit: _,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_service,
            #[cfg(feature = "term-heap-kernel-migration")]
                deferred_owner_exit: _,
            process,
            #[cfg(feature = "term-heap-kernel-migration")]
            heap,
        } = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its resident body");
        let ResidentExecution::Active(ActiveExecution::Beam(execution)) = execution else {
            unreachable!("the execution kind was classified before projection")
        };
        let startup_child_kind = process
            .flags
            .is_fiber
            .then_some(crate::spawn_child::ChildExecutionKind::BeamFiber);

        #[cfg(feature = "term-heap-kernel-migration")]
        return Ok(heap.with_term_scope(|heap_scope| {
            run(ActiveBeamLeaseScope {
                task: execution.as_mut(),
                heap_scope,
                store_roots: BeamResidentStoreRootAuthority {
                    _scope: PhantomData,
                },
                resident: ActiveBeamResidentScope {
                    execution_kind: ResidentExecutionKind::Beam,
                    startup_child_kind,
                    terminal_attachment: ResidentTerminalAttachment::None,
                    monitor_tags,
                    startup_cleanup,
                    pending_self_gc,
                    pending_self_system_task,
                    pending_self_signal_drain,
                    pending_service,
                    process,
                    store,
                    address,
                    lease_generation,
                    origin,
                    closing: None,
                    _thread_bound: PhantomData,
                },
            })
        }));
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        Ok(run(ActiveBeamLeaseScope {
            task: execution.as_mut(),
            store_roots: BeamResidentStoreRootAuthority {
                _scope: PhantomData,
            },
            resident: ActiveBeamResidentScope {
                execution_kind: ResidentExecutionKind::Beam,
                startup_child_kind,
                terminal_attachment: ResidentTerminalAttachment::None,
                monitor_tags,
                startup_cleanup,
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

    /// Consume one native selected GC scope beside its pending Action token.
    /// The exact withdrawn body retains the ProcessHeap while the caller
    /// admits every process word and holds the Store proof through publication.
    #[cfg(all(not(feature = "beam"), feature = "term-heap-kernel-migration"))]
    pub(crate) fn with_native_selected_action_gc_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            NativeSelectedResidentStoreRootAuthority<'scope>,
            Option<CurrentPendingResidentAction<'scope>>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.validate_gc_root_authority()?;
        let address = self.address;
        let store = self
            .store
            .as_deref_mut()
            .expect("an armed native lease retains its Store");
        let action = store
            .pending_action
            .members
            .contains(&address.slot)
            .then(|| CurrentPendingResidentAction {
                index: &mut store.pending_action,
                address,
            });
        let body = self
            .body
            .as_deref_mut()
            .expect("an armed native lease owns its body");
        Ok(body.heap.with_term_scope(|heap_scope| {
            run(
                &mut body.process,
                heap_scope,
                NativeSelectedResidentStoreRootAuthority {
                    _scope: PhantomData,
                },
                action,
            )
        }))
    }

    /// Consume one exact taskless GC scope without letting its Store proof
    /// outlive the withdrawn resident body.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn with_taskless_gc_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        if std::env::var_os("DREAM_LOCAL_SPAWN_TRACE").is_some() {
            eprintln!("taskless GC scope validate pid={:?}", self.process().pid);
        }
        self.validate_gc_root_authority()?;
        if std::env::var_os("DREAM_LOCAL_SPAWN_TRACE").is_some() {
            eprintln!("taskless GC scope validated pid={:?}", self.process().pid);
        }
        if self.body().execution.kind() != ResidentExecutionKind::Taskless {
            return Err(ResidentRootAuthorityBlock::Execution(
                self.body().execution.kind(),
            ));
        }
        let body = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its body");
        if std::env::var_os("DREAM_LOCAL_SPAWN_TRACE").is_some() {
            eprintln!("taskless GC scope entering heap pid={:?}", body.process.pid);
        }
        Ok(body.heap.with_term_scope(|heap_scope| {
            run(
                &mut body.process,
                heap_scope,
                TasklessResidentStoreRootAuthority {
                    _scope: PhantomData,
                },
            )
        }))
    }

    /// Mint the same complete taskless root scope while a move-only directory
    /// activation already pins this exact child shard for publication.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn with_taskless_gc_scope_pinned_activation<R>(
        &mut self,
        activation: &PendingSpawnActivation<'_>,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.validate_gc_root_authority_with(|lease| {
            lease.prevalidate_pinned_activation(activation)
        })?;
        if self.body().execution.kind() != ResidentExecutionKind::Taskless {
            return Err(ResidentRootAuthorityBlock::Execution(
                self.body().execution.kind(),
            ));
        }
        let body = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its body");
        Ok(body.heap.with_term_scope(|heap_scope| {
            run(
                &mut body.process,
                heap_scope,
                TasklessResidentStoreRootAuthority {
                    _scope: PhantomData,
                },
            )
        }))
    }

    /// Consume one taskless GC scope beside its pending Action token, when the
    /// caller entered through the Action index.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn with_taskless_action_gc_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
            Option<CurrentPendingResidentAction<'scope>>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.validate_gc_root_authority()?;
        if self.body().execution.kind() != ResidentExecutionKind::Taskless {
            return Err(ResidentRootAuthorityBlock::Execution(
                self.body().execution.kind(),
            ));
        }
        let address = self.address;
        let store = self
            .store
            .as_deref_mut()
            .expect("an armed taskless lease retains its resident store");
        let action = store
            .pending_action
            .members
            .contains(&address.slot)
            .then(|| CurrentPendingResidentAction {
                index: &mut store.pending_action,
                address,
            });
        let body = self
            .body
            .as_deref_mut()
            .expect("an armed taskless lease owns its body");
        Ok(body.heap.with_term_scope(|heap_scope| {
            run(
                &mut body.process,
                heap_scope,
                TasklessResidentStoreRootAuthority {
                    _scope: PhantomData,
                },
                action,
            )
        }))
    }

    /// Consume one exact Rust-host heap scope under its attachment key.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn with_rust_host_gc_scope<R>(
        &mut self,
        expected: HostAttachmentKey,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            RustHostResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.validate_gc_root_authority()?;
        let ResidentExecution::Active(ActiveExecution::RustHost(installed)) =
            &self.body().execution
        else {
            return Err(ResidentRootAuthorityBlock::Execution(
                self.body().execution.kind(),
            ));
        };
        if *installed != expected {
            return Err(ResidentRootAuthorityBlock::Execution(
                ResidentExecutionKind::RustHost,
            ));
        }
        let body = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its body");
        Ok(body.heap.with_term_scope(|heap_scope| {
            run(
                &mut body.process,
                heap_scope,
                RustHostResidentStoreRootAuthority {
                    _scope: PhantomData,
                },
            )
        }))
    }

    /// Consume one Rust-host GC scope beside its pending Action token, when
    /// the caller entered through the Action index.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn with_rust_host_action_gc_scope<R>(
        &mut self,
        expected: HostAttachmentKey,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            RustHostResidentStoreRootAuthority<'scope>,
            Option<CurrentPendingResidentAction<'scope>>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.validate_gc_root_authority()?;
        let ResidentExecution::Active(ActiveExecution::RustHost(installed)) =
            &self.body().execution
        else {
            return Err(ResidentRootAuthorityBlock::Execution(
                self.body().execution.kind(),
            ));
        };
        if *installed != expected {
            return Err(ResidentRootAuthorityBlock::Execution(
                ResidentExecutionKind::RustHost,
            ));
        }
        let address = self.address;
        let store = self
            .store
            .as_deref_mut()
            .expect("an armed RustHost lease retains its resident store");
        let action = store
            .pending_action
            .members
            .contains(&address.slot)
            .then(|| CurrentPendingResidentAction {
                index: &mut store.pending_action,
                address,
            });
        let body = self
            .body
            .as_deref_mut()
            .expect("an armed RustHost lease owns its body");
        Ok(body.heap.with_term_scope(|heap_scope| {
            run(
                &mut body.process,
                heap_scope,
                RustHostResidentStoreRootAuthority {
                    _scope: PhantomData,
                },
                action,
            )
        }))
    }

    /// Consume one exact legacy taskless GC scope.
    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub(crate) fn with_taskless_gc_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            TasklessResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.validate_gc_root_authority()?;
        if self.body().execution.kind() != ResidentExecutionKind::Taskless {
            return Err(ResidentRootAuthorityBlock::Execution(
                self.body().execution.kind(),
            ));
        }
        let body = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its body");
        Ok(run(
            &mut body.process,
            TasklessResidentStoreRootAuthority {
                _scope: PhantomData,
            },
        ))
    }

    /// Project resident semantics from any exact active lease.
    ///
    /// Native hosts, native fibers, and taskless runtime residents never enter
    /// a BEAM run lane, but their signal and terminal paths still need the
    /// same current-resident callback binding as an interpreter slice. This
    /// consuming fresh scope lends no execution payload and therefore cannot
    /// drive or replace the resident's concrete execution owner.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn with_exact_resident<R>(
        &mut self,
        run: impl for<'scope> FnOnce(ActiveBeamResidentScope<'scope>) -> R,
    ) -> R {
        self.prevalidate();
        let execution_kind = self.body().execution.kind();
        let terminal_attachment = self.body().execution.terminal_attachment();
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
            #[cfg(feature = "beam")]
            execution,
            #[cfg(not(feature = "beam"))]
                execution: _,
            monitor_tags,
            #[cfg(feature = "beam")]
            startup_cleanup,
            #[cfg(not(feature = "beam"))]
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
        #[cfg(feature = "beam")]
        let startup_child_kind = execution.startup_child_kind(process);
        run(ActiveBeamResidentScope {
            execution_kind,
            #[cfg(feature = "beam")]
            startup_child_kind,
            terminal_attachment,
            monitor_tags,
            #[cfg(feature = "beam")]
            startup_cleanup,
            pending_self_gc,
            pending_self_system_task,
            pending_self_signal_drain,
            process,
            store,
            address,
            lease_generation,
            origin,
            _thread_bound: PhantomData,
        })
    }

    /// Project exact resident semantics beside its sole process heap scope.
    ///
    /// The two borrows come from one withdrawn resident body. The higher-ranked
    /// continuation cannot retain either half or recover the body after the
    /// lease returns to its Store membership.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn with_exact_resident<R>(
        &mut self,
        run: impl for<'scope> FnOnce(ActiveBeamResidentScope<'scope>, ProcessTermScope<'scope>) -> R,
    ) -> R {
        self.prevalidate();
        self.with_resident_projection(None, run)
    }

    /// Project one closing resident after its exact claim join was validated.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn with_prepared_closing_resident<R>(
        &mut self,
        prepared: &PreparedClosingLeaseDisposition,
        run: impl for<'scope> FnOnce(ActiveBeamResidentScope<'scope>, ProcessTermScope<'scope>) -> R,
    ) -> R {
        assert_eq!(
            prepared.address, self.address,
            "a prepared closing projection retains its exact resident"
        );
        let slot = &self.store().arena[self.address.slot.index()];
        assert_eq!(
            slot.membership,
            Membership::Leased {
                lease: self.lease_generation,
                origin: self.origin,
            },
            "a prepared closing projection retains its withdrawn body"
        );
        assert!(slot.body.is_none());
        self.with_resident_projection(Some(prepared), run)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn with_resident_projection<R>(
        &mut self,
        closing: Option<&PreparedClosingLeaseDisposition>,
        run: impl for<'scope> FnOnce(ActiveBeamResidentScope<'scope>, ProcessTermScope<'scope>) -> R,
    ) -> R {
        let execution_kind = self.body().execution.kind();
        let terminal_attachment = self.body().execution.terminal_attachment();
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
            #[cfg(feature = "beam")]
            execution,
            #[cfg(not(feature = "beam"))]
                execution: _,
            monitor_tags,
            #[cfg(feature = "beam")]
            startup_cleanup,
            #[cfg(not(feature = "beam"))]
                startup_cleanup: _,
            startup_drive_gate: _,
            pending_self_gc,
            pending_self_system_task,
            pending_self_signal_drain,
            pending_owner_exit: _,
            pending_service,
            deferred_owner_exit: _,
            process,
            heap,
        } = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its resident body");
        #[cfg(feature = "beam")]
        let startup_child_kind = execution.startup_child_kind(process);
        heap.with_term_scope(|heap_scope| {
            run(
                ActiveBeamResidentScope {
                    execution_kind,
                    #[cfg(feature = "beam")]
                    startup_child_kind,
                    terminal_attachment,
                    monitor_tags,
                    #[cfg(feature = "beam")]
                    startup_cleanup,
                    pending_self_gc,
                    pending_self_system_task,
                    pending_self_signal_drain,
                    pending_service,
                    process,
                    store,
                    address,
                    lease_generation,
                    origin,
                    closing,
                    _thread_bound: PhantomData,
                },
                heap_scope,
            )
        })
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

    /// Match one receipt-side close to this resident's exact startup owner.
    pub(crate) fn startup_cleanup_matches_close(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        kind: ChildExecutionKind,
        ticket: &Arc<StartupCloseTicket>,
    ) -> bool {
        self.body()
            .startup_cleanup
            .as_ref()
            .is_some_and(|cleanup| cleanup.matches_close(pid, generation, kind, ticket))
    }

    /// Match an already-claimed runtime close to its resident startup owner.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn startup_cleanup_matches_claimed_close(
        &self,
        pid: &Pid,
        generation: DirectoryGeneration,
        ticket: &Arc<StartupCloseTicket>,
    ) -> bool {
        self.body()
            .startup_cleanup
            .as_ref()
            .is_some_and(|cleanup| cleanup.matches_claimed_close(pid, generation, ticket))
    }

    /// Select the exact startup terminal before the one-way PID close claim.
    ///
    /// A runtime which already published `Ready` won the startup race. Its
    /// slot no longer owns a cleanup request, so this disarms the resident
    /// startup terminal and lets ordinary process exit continue without
    /// publishing a second startup completion.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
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

    /// Commit one prepared move-only startup reason after owner-exit fanout.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn select_owned_startup_terminal(
        &mut self,
        reason: dreamvm_process::SelectedStartupCloseReason,
    ) -> bool {
        let selection = {
            let Some(cleanup) = self.body_mut().startup_cleanup.as_mut() else {
                return false;
            };
            cleanup.select_selected_runtime_terminal(reason)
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

    /// Retire startup cleanup whose exact terminal already completed.
    ///
    /// Selected shutdown drains child ingress before halting residents. A
    /// rejected preclose request can therefore complete the startup ticket
    /// while its resident cleanup baton remains installed. This removes only
    /// that completed baton, preserving its already published reason. An
    /// absent cleanup is already disarmed; an armed or closing cleanup remains
    /// installed for its purpose-specific terminal selection.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn retire_completed_startup_terminal(&mut self) -> bool {
        let Some(cleanup) = self.body_mut().startup_cleanup.as_ref() else {
            return true;
        };
        if !cleanup.terminal_is_completed() {
            return false;
        }
        self.body_mut().startup_cleanup.take();
        true
    }

    /// Retire a startup owner which has already lost to runtime readiness.
    ///
    /// No exit reason is consumed because the ready runtime has no pending
    /// close terminal. A non-ready owner remains installed for the selected
    /// supplemental owned-reason fanout.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn select_ready_startup_terminal(&mut self) -> bool {
        let selected = {
            let Some(cleanup) = self.body_mut().startup_cleanup.as_mut() else {
                return true;
            };
            cleanup.select_ready_runtime_terminal()
        };
        if !selected {
            return false;
        }
        self.body_mut().startup_cleanup.take();
        true
    }

    /// Whether this exact resident's sealed child runtime may be driven.
    ///
    /// Activation installs the runtime before the caller consumes the owner's
    /// activation claim. The retained drive gate keeps that installed runtime
    /// inert until claim consumption publishes it.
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
        expected_gate: &ChildDriveGate,
    ) -> Result<FiberFuture, ResidentSeatError> {
        if !self.addresses_pid(pid)
            || self.address.directory != generation
            || self.process().status != ProcessStatus::Created
            || self
                .body()
                .startup_drive_gate
                .as_ref()
                .is_none_or(|current| !current.same_gate(expected_gate))
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let ResidentExecution::PendingSpawn(PendingPlan::BeamFiber { fiber, .. }) =
            &mut self.body_mut().execution
        else {
            return Err(ResidentSeatError::AdmissionMismatch);
        };
        let fiber = fiber.take().ok_or(ResidentSeatError::AdmissionMismatch)?;
        Ok(fiber)
    }

    /// Build the selected synthetic bootstrap task under its exact pending
    /// BEAM-fiber resident heap.
    ///
    /// The future must already have moved out through
    /// [`Self::prepare_pending_beam_fiber_activation`]. The exact directory
    /// generation and startup gate remain armed while the higher-ranked scope
    /// initializes the task's nil bank and one immediate token argument.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn with_pending_beam_fiber_bootstrap_term_scope<R>(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        expected_gate: &ChildDriveGate,
        run: impl for<'scope> FnOnce(ProcessTermScope<'scope>) -> R,
    ) -> Result<R, ResidentSeatError> {
        if !self.addresses_pid(pid)
            || self.address.directory != generation
            || self.process().status != ProcessStatus::Created
            || self
                .body()
                .startup_drive_gate
                .as_ref()
                .is_none_or(|current| !current.same_gate(expected_gate))
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let ResidentExecution::PendingSpawn(PendingPlan::BeamFiber { fiber, cleanup, .. }) =
            &self.body().execution
        else {
            return Err(ResidentSeatError::AdmissionMismatch);
        };
        if fiber.is_some() || cleanup.is_some() || self.body().startup_cleanup.is_none() {
            return Err(ResidentSeatError::AdmissionMismatch);
        }
        let body = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its pending fiber body");
        Ok(body.heap.with_term_scope(run))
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
        self.body_mut().execution =
            ResidentExecution::Active(ActiveExecution::Beam(Box::new(task)));
        self.process_mut().flags.is_fiber = true;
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
                    ResidentExecution::Active(ActiveExecution::Beam(_)),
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

    /// Admit one BEAM child through the exact current-parent lease.
    ///
    /// Every allocation and relationship capacity check precedes the private
    /// resident install. The parent mutation and resident seat stay armed for
    /// rollback until directory publication makes the child live.
    #[cfg(all(test, feature = "beam"))]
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

    fn addresses_pid(&self, pid: &Pid) -> bool {
        ResidentKey::from_pid(&self.store().identity_domain, pid) == Some(self.address.key)
    }

    #[cfg(test)]
    pub(crate) fn is_current_pid(&self, pid: &Pid) -> bool {
        self.addresses_pid(pid)
    }

    #[cfg(test)]
    fn addresses_key(&self, key: &dreamvm_process::LocalPidKey) -> bool {
        ResidentKey::from_local_key(&self.store().identity_domain, key) == Some(self.address.key)
    }

    fn address_by_pid(&self, pid: &Pid) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        match self.store().observe(pid) {
            Err(ResidentSeatError::ForeignPid) => Ok(None),
            result => result,
        }
    }

    #[cfg(test)]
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

    /// Read any resident of this owner without withdrawing its body.
    ///
    /// A lease holds the current body out of the arena, so every other slot is
    /// reachable through the shared store borrow. Reads therefore need neither
    /// the withdrawal ledger nor a mutable lease, which is what lets shared
    /// `ResidentOps` callbacks observe a peer under `&self`.
    #[cfg(test)]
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

    /// Read any resident of this owner by packed local key, without a
    /// withdrawal. See [`RunLease::visit_any_process`].
    #[cfg(test)]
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
    #[cfg(test)]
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

    #[cfg(test)]
    pub(crate) fn has_pending(&self, kind: PendingResidentKind) -> bool {
        self.store().has_pending(kind)
    }

    #[cfg(test)]
    pub(crate) fn insert_monitor_tag(&mut self, monitor_ref: DreamRef, tag: OffHeapTerm) {
        self.body_mut().monitor_tags.insert(monitor_ref, tag);
    }

    #[cfg(test)]
    pub(crate) fn request_self_gc(&mut self) {
        self.body_mut().pending_self_gc = true;
    }

    #[cfg(test)]
    pub(crate) fn take_self_gc(&mut self) -> bool {
        std::mem::take(&mut self.body_mut().pending_self_gc)
    }

    #[cfg(test)]
    pub(crate) fn request_self_system_task(&mut self) {
        self.body_mut().pending_self_system_task = true;
    }

    #[cfg(test)]
    pub(crate) fn take_self_system_task(&mut self) -> bool {
        std::mem::take(&mut self.body_mut().pending_self_system_task)
    }

    #[cfg(test)]
    pub(crate) fn request_self_signal_drain(&mut self) {
        self.body_mut().pending_self_signal_drain = true;
    }

    #[cfg(test)]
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
    #[cfg(test)]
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
        self.finish_parked_unchecked();
    }

    /// Restore one claim-validated closing resident to parked membership.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn finish_parked_closing(mut self, prepared: PreparedClosingLeaseDisposition) {
        assert_eq!(
            prepared.address, self.address,
            "a prepared closing disposition retains its exact resident"
        );
        let slot = &self.store().arena[self.address.slot.index()];
        assert_eq!(
            slot.membership,
            Membership::Leased {
                lease: self.lease_generation,
                origin: self.origin,
            },
            "a prepared closing disposition retains its withdrawn body"
        );
        assert!(slot.body.is_none());
        self.finish_parked_unchecked();
    }

    fn finish_parked_unchecked(&mut self) {
        let body = self.body.take().expect("an armed lease owns its body");
        let address = self.address;
        let slot = &mut self.store_mut().arena[address.slot.index()];
        slot.body = Some(body);
        slot.membership = Membership::Parked;
    }

    pub(crate) fn finish_queued(mut self, front: bool) -> bool {
        self.prevalidate();
        if !self.body().execution.may_enter_run_lane() {
            self.finish_parked();
            return false;
        }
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
        true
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

    /// Consume one exact selected closing address with its original claim.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn begin_close_with_selected_claim(
        mut self,
        closing: PreparedClosingResident,
        directory_claim: ResidentCloseClaim,
    ) -> CloseTransaction<'store> {
        self.store()
            .prevalidate_closing_claim(self.address, self.body(), &closing, &directory_claim)
            .expect("a selected close consumes its exact resident claim");
        let slot = &self.store().arena[self.address.slot.index()];
        assert_eq!(
            slot.membership,
            Membership::Leased {
                lease: self.lease_generation,
                origin: self.origin,
            },
            "a selected close retains its withdrawn resident"
        );
        self.begin_close_with_claim(directory_claim)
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

    #[cfg(all(test, feature = "test-observability"))]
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

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    fn prevalidate_pinned_activation(&self, activation: &PendingSpawnActivation<'_>) {
        self.store()
            .prevalidate_extracted_pinned_activation(self.address, self.body(), activation)
            .expect("a pinned pending-spawn lease retains exact lifecycle authority");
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
}

/// Fresh-scope projection of one active BEAM [`RunLease`].
///
/// The scope must be consumed to split the task from resident semantics. That
/// one-way split lets a run slice hold both disjoint borrows at once without a
/// placeholder, pointer projection, or borrow from the wrapper itself.
#[cfg(feature = "beam")]
pub(crate) struct ActiveBeamLeaseScope<'scope> {
    task: &'scope mut Task<crate::LatencyPolicy>,
    #[cfg(feature = "term-heap-kernel-migration")]
    heap_scope: ProcessTermScope<'scope>,
    store_roots: BeamResidentStoreRootAuthority<'scope>,
    resident: ActiveBeamResidentScope<'scope>,
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamLeaseScope<'scope> {
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn into_parts(
        self,
    ) -> (
        &'scope mut Task<crate::LatencyPolicy>,
        ProcessTermScope<'scope>,
        BeamResidentStoreRootAuthority<'scope>,
        ActiveBeamResidentScope<'scope>,
    ) {
        let Self {
            task,
            heap_scope,
            store_roots,
            resident,
        } = self;
        (task, heap_scope, store_roots, resident)
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn into_parts(
        self,
    ) -> (
        &'scope mut Task<crate::LatencyPolicy>,
        BeamResidentStoreRootAuthority<'scope>,
        ActiveBeamResidentScope<'scope>,
    ) {
        let Self {
            task,
            store_roots,
            resident,
        } = self;
        (task, store_roots, resident)
    }
}

/// Resident semantics split from one active BEAM lease.
///
/// This half carries the current process, resident-local state, guarded peer
/// store, and saved queue origin. It deliberately cannot recover or replace
/// the task lent beside it by [`ActiveBeamLeaseScope::into_parts`].
pub(crate) struct ActiveBeamResidentScope<'scope> {
    execution_kind: ResidentExecutionKind,
    #[cfg(feature = "beam")]
    startup_child_kind: Option<crate::spawn_child::ChildExecutionKind>,
    terminal_attachment: ResidentTerminalAttachment,
    monitor_tags: &'scope mut HashMap<DreamRef, OffHeapTerm>,
    #[cfg(feature = "beam")]
    startup_cleanup: &'scope mut Option<ExactChildCleanup>,
    pending_self_gc: &'scope mut bool,
    pending_self_system_task: &'scope mut bool,
    pending_self_signal_drain: &'scope mut bool,
    #[cfg(feature = "term-heap-kernel-migration")]
    pending_service: &'scope mut Option<PendingResidentServiceRetry>,
    process: &'scope mut Process,
    store: &'scope mut ResidentStore,
    address: ResidentAddress,
    lease_generation: LeaseGeneration,
    origin: &'scope mut LeaseOrigin,
    #[cfg(feature = "term-heap-kernel-migration")]
    closing: Option<&'scope PreparedClosingLeaseDisposition>,
    _thread_bound: PhantomData<Rc<()>>,
}

impl ActiveBeamResidentScope<'_> {
    /// Whether the withdrawn current resident retains a service retry marker.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn has_pending_service(&self) -> bool {
        self.store
            .pending_service
            .members
            .contains(&self.address.slot)
    }

    /// Mint the zero-root Store proof for this exact taskless projection.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn taskless_store_root_authority(
        &mut self,
    ) -> TasklessResidentStoreRootAuthority<'_> {
        assert_eq!(
            self.execution_kind,
            ResidentExecutionKind::Taskless,
            "only a taskless resident mints the taskless Store proof"
        );
        TasklessResidentStoreRootAuthority {
            _scope: PhantomData,
        }
    }

    /// Current allocation-retry attempt for a semantic Service barrier.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn lexical_semantic_service_attempt(&self) -> Option<u8> {
        self.pending_service.as_ref().and_then(|pending| {
            (pending.kind == PendingResidentServiceKind::LexicalSemantic).then_some(pending.attempt)
        })
    }

    /// Current allocation retry attempt for a selected receive removal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn receive_removal_service_attempt(&self) -> Option<u8> {
        self.pending_service.as_ref().and_then(|pending| {
            (pending.kind == PendingResidentServiceKind::ReceiveRemoval).then_some(pending.attempt)
        })
    }

    /// Retire the semantic Service marker after its instruction settles.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn complete_lexical_semantic_service(&mut self) -> bool {
        if !self
            .pending_service
            .is_some_and(|pending| pending.kind == PendingResidentServiceKind::LexicalSemantic)
        {
            return false;
        }
        self.store.pending_service.remove(self.address.slot);
        *self.pending_service = None;
        true
    }

    /// Retire the selected receive Service marker after removal or abort.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn complete_receive_removal_service(&mut self) -> bool {
        if !self
            .pending_service
            .is_some_and(|pending| pending.kind == PendingResidentServiceKind::ReceiveRemoval)
        {
            return false;
        }
        self.store.pending_service.remove(self.address.slot);
        *self.pending_service = None;
        true
    }

    pub(crate) fn process_heap_observation(
        &self,
        pid: &Pid,
    ) -> Result<Option<dreamvm_process::ProcessHeapObservation>, ResidentSeatError> {
        if self.addresses_pid(pid) {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            return Ok(Some(dreamvm_process::ProcessHeapObservation::from_heap(
                &self.process.heap,
            )));
            #[cfg(feature = "term-heap-kernel-migration")]
            return Ok(None);
        }
        let Some(address) = self.address_by_pid(pid)? else {
            return Ok(None);
        };
        Ok(Some(self.read_peer_body(address).heap_observation()))
    }

    pub(crate) fn set_process_fullsweep_after(
        &mut self,
        pid: &Pid,
        value: u32,
    ) -> Result<Option<u32>, ResidentSeatError> {
        if self.addresses_pid(pid) {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let prior = self
                    .process
                    .flags
                    .fullsweep_after
                    .replace(value)
                    .unwrap_or(u16::MAX as u32);
                self.process
                    .heap
                    .set_max_minor_gcs(value.min(u16::MAX as u32) as u16);
                return Ok(Some(prior));
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            return Ok(None);
        }
        self.with_peer_body_mut(pid, |_, peer| {
            (peer.set_fullsweep_after(value), PeerDisposition::Restore)
        })
    }

    pub(crate) fn set_process_min_bin_vheap_size(
        &mut self,
        pid: &Pid,
        value: usize,
        vm_floor: usize,
    ) -> Result<Option<usize>, ResidentSeatError> {
        if self.addresses_pid(pid) {
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            {
                let rounded = dreamvm_gc::next_bin_vheap_size_with_floor(value, vm_floor);
                let prior = self.process.heap.set_min_bin_vheap_size(rounded);
                return Ok(Some(prior));
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            return Ok(None);
        }
        self.with_peer_body_mut(pid, |_, peer| {
            (
                peer.set_min_bin_vheap_size(value, vm_floor),
                PeerDisposition::Restore,
            )
        })
    }

    pub(crate) fn resident_execution_kind(
        &self,
        pid: &Pid,
    ) -> Result<Option<ResidentExecutionKind>, ResidentSeatError> {
        if self.process().pid == *pid {
            return Ok(Some(self.execution_kind));
        }
        self.store.resident_execution_kind(pid)
    }

    pub(crate) fn process(&self) -> &Process {
        self.process
    }

    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn process_mut(&mut self) -> &mut Process {
        self.process
    }

    #[cfg(feature = "beam")]
    pub(crate) fn terminal_attachment(&self) -> ResidentTerminalAttachment {
        self.terminal_attachment
    }

    #[cfg(feature = "beam")]
    pub(crate) fn directory_generation(&self) -> DirectoryGeneration {
        self.address.directory
    }

    #[cfg(test)]
    pub(crate) fn address(&self) -> ResidentAddress {
        self.address
    }

    #[cfg(any(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn prevalidate_close(&self) -> Result<(), ResidentSeatError> {
        self.prevalidate()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn startup_cleanup_matches(&self) -> bool {
        let Some(cleanup) = self.startup_cleanup.as_ref() else {
            return true;
        };
        let Some(kind) = self.startup_child_kind else {
            return false;
        };
        cleanup.matches(&self.process.pid, self.address.directory, kind)
    }

    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
    pub(crate) fn select_startup_terminal(&mut self, reason: dreamvm_process::ExitReason) -> bool {
        let Some(cleanup) = self.startup_cleanup.as_mut() else {
            return true;
        };
        match cleanup.select_runtime_terminal(reason) {
            Ok(StartupTerminalSelection::CloseSelected) => true,
            Ok(StartupTerminalSelection::ReadyWon) => {
                self.startup_cleanup.take();
                true
            }
            Err(()) => false,
        }
    }

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn select_owned_startup_terminal(
        &mut self,
        reason: dreamvm_process::SelectedStartupCloseReason,
    ) -> bool {
        let Some(cleanup) = self.startup_cleanup.as_mut() else {
            return false;
        };
        match cleanup.select_selected_runtime_terminal(reason) {
            Ok(StartupTerminalSelection::CloseSelected) => true,
            Ok(StartupTerminalSelection::ReadyWon) => {
                self.startup_cleanup.take();
                true
            }
            Err(()) => false,
        }
    }

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    pub(crate) fn select_ready_startup_terminal(&mut self) -> bool {
        let Some(cleanup) = self.startup_cleanup.as_mut() else {
            return true;
        };
        if !cleanup.select_ready_runtime_terminal() {
            return false;
        }
        self.startup_cleanup.take();
        true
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
        #[cfg(feature = "term-heap-kernel-migration")]
        let directory_matches = match self.closing {
            Some(closing) => {
                closing.address == self.address
                    && self
                        .store
                        .directory
                        .directory_generation(&self.process.pid)
                        .is_none()
            }
            None => {
                self.store.directory.directory_generation(&self.process.pid)
                    == Some(self.address.directory)
            }
        };
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        let directory_matches = self.store.directory.directory_generation(&self.process.pid)
            == Some(self.address.directory);
        if self.store.index.get(&self.address.key) != Some(&self.address.slot)
            || ResidentKey::from_pid(&self.store.identity_domain, &self.process.pid)
                != Some(self.address.key)
            || !directory_matches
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
        let attachment_matches = match self.terminal_attachment {
            ResidentTerminalAttachment::None => true,
            ResidentTerminalAttachment::RustHost(key) => key.matches(
                &self.store.identity_domain,
                &self.process.pid,
                self.address.directory,
            ),
            ResidentTerminalAttachment::Fiber(key) => key.matches(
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

    /// Visit every resident beside heap scalars available in this scope.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn visit_residents_with_heap_observation(
        &self,
        mut visit: impl for<'resident> FnMut(
            &'resident Process,
            Option<dreamvm_process::ProcessHeapObservation>,
        ),
    ) {
        visit(self.process, None);
        for (index, slot) in self.store.arena.iter().enumerate() {
            if index != self.address.slot.index()
                && let Some(body) = slot.body.as_deref()
            {
                visit(&body.process, Some(body.heap_observation()));
            }
        }
    }

    pub(crate) fn has_pending(&self, kind: PendingResidentKind) -> bool {
        self.store.has_pending(kind)
    }

    /// Whether the active resident owns this exact pending action.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn has_current_pending_action(&self) -> bool {
        self.store
            .pending_action
            .members
            .contains(&self.address.slot)
            && self
                .store
                .pending_action
                .order
                .iter()
                .any(|address| *address == self.address)
    }

    /// Retire the active resident's exact action after its transaction settles.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn complete_current_pending_action(&mut self) {
        assert!(
            self.has_current_pending_action(),
            "one current action completion retains its exact generation"
        );
        self.store.pending_action.remove(self.address.slot);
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

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn prepare_postlease_reconcile(
        &mut self,
        request: PreparedResidentPostleaseReconcile,
    ) -> Result<PreparedResidentReconcile, PreparedResidentPostleaseReconcile> {
        if !matches!(
            self.store.directory.re_resolve_route(request.route()),
            PidRouteRelation::Current
        ) {
            return Err(request);
        }
        let route_key = request.route().key();
        let address = if self.addresses_pid(route_key.pid()) {
            if self.prevalidate().is_err() {
                return Err(request);
            }
            self.address
        } else {
            let Ok(Some(address)) = self.address_by_pid(route_key.pid()) else {
                return Err(request);
            };
            if self.store.prevalidate_address(address).is_err() {
                return Err(request);
            }
            address
        };
        if address.directory != route_key.directory_generation()
            || address.route != Some(route_key.route_epoch())
        {
            return Err(request);
        }
        let (_, cause) = request.into_parts();
        Ok(PreparedResidentReconcile::Semantic { address, cause })
    }

    pub(crate) fn commit_pending(&mut self, prepared: PreparedPendingResident) {
        #[cfg(feature = "term-heap-kernel-migration")]
        if prepared.kind == PendingResidentKind::OwnerExit {
            let slot = self.address.slot;
            self.store
                .pending_index_mut(PendingResidentKind::Service)
                .remove(slot);
            *self.pending_service = None;
        }
        self.store.commit_prepared_pending(prepared);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn remove_pending(&mut self, kind: PendingResidentKind) {
        self.store.pending_index_mut(kind).remove(self.address.slot);
    }

    /// Cancel the exact coalesced service nomination while this resident is
    /// withdrawn for a stronger terminal purpose.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn clear_pending_service(&mut self) {
        self.remove_pending(PendingResidentKind::Service);
        *self.pending_service = None;
    }

    pub(crate) fn pending_pids(&mut self, kind: PendingResidentKind) -> Vec<Pid> {
        let current = self.address;
        let mut published = self.store.take_pending(kind);
        let mut pids = Vec::with_capacity(published.len());
        for address in published.iter().copied() {
            if address.slot == current.slot {
                if address == current {
                    pids.push(self.process.pid.clone());
                }
            } else if self.store.prevalidate_address(address).is_ok() {
                pids.push(self.read_peer_body(address).process.pid.clone());
            }
        }
        published.clear();
        self.store
            .pending_index_mut(kind)
            .restore_drained_storage(published);
        pids
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn take_pending_wakeups(&mut self) -> Vec<Pid> {
        self.store.take_pending_wakeups()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn has_pending_wakeups(&self) -> bool {
        self.store.has_pending_wakeups()
    }

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub(crate) fn queue_wakeup(&mut self, pid: Pid) {
        self.store.queue_wakeup(pid);
    }

    pub(crate) fn queue_fiber_apply_cancel(&mut self, runner: Pid) {
        self.store.queue_fiber_apply_cancel(runner);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_prepared_fiber_apply_cancels(&mut self, runners: PreparedOwnedBatch<Pid>) {
        self.store.commit_prepared_fiber_apply_cancels(runners);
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

    pub(crate) fn with_peer_process_address_mut<R>(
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

    /// Whether one prepared exact address names the active resident.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn is_current_address(&self, address: ResidentAddress) -> bool {
        address == self.address
    }

    pub(crate) fn with_peer_process_mut<R>(
        &mut self,
        pid: &Pid,
        visit: impl FnOnce(&mut Process, &mut Process) -> (R, PeerDisposition),
    ) -> Result<Option<R>, ResidentSeatError> {
        if self.addresses_pid(pid) {
            return Err(ResidentSeatError::Duplicate);
        }
        let Some(peer) = self.store.writable_address(pid)? else {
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

    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

    /// Join one already-reserved local BEAM child to its exact parent lease.
    ///
    /// The caller prepares its return value before entering this publication
    /// tail. Every relationship and resident seat is reserved while the PID is
    /// still private. A failed directory publication restores the parent
    /// backlink and drops the installed private seat.
    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn admit_selected_local_beam_child(
        &mut self,
        state: &mut ProcessState,
        reserved: dreamvm_process::ReservedProcess,
        intent: SpawnIntent,
        link: Option<dreamvm_process::SelectedLocalSpawnLink>,
        monitor: Option<dreamvm_process::SelectedLocalSpawnMonitor>,
        monitor_ref: Option<DreamRef>,
        monitor_tag: Option<dreamvm_term::OwnedTerm>,
    ) -> Result<Pid, SpawnLimitError> {
        self.prevalidate().map_err(|_| SpawnLimitError)?;
        let parent = self.process.pid.clone();
        let group_leader = self
            .process
            .group_leader
            .clone()
            .unwrap_or_else(|| parent.clone());
        let child = reserved.pid().clone();
        let linked = link.is_some();
        let priority_link = link.is_some_and(|link| link.priority);
        let priority_monitor = monitor.is_some_and(|monitor| monitor.priority);
        let alias = monitor.and_then(|monitor| monitor.alias);
        self.process
            .try_reserve_selected_local_spawn_parent(
                linked,
                priority_link,
                monitor_ref.is_some(),
                priority_monitor,
                monitor_tag.is_some(),
                alias.is_some(),
            )
            .map_err(|_| SpawnLimitError)?;
        let alias_reservation = match (alias, monitor_ref.as_ref()) {
            (Some(_), Some(reference)) => Some(
                state
                    .reserve_selected_process_alias(reference.clone(), parent.clone())
                    .map_err(|_| SpawnLimitError)?,
            ),
            (None, _) => None,
            (Some(_), None) => return Err(SpawnLimitError),
        };
        let (mut candidate, mut publication) = reserved
            .into_runtime_admission()
            .map_err(|_| SpawnLimitError)?;
        candidate.prepare_selected_local_spawn_child(
            parent,
            group_leader,
            linked,
            priority_link,
            monitor_ref.clone(),
        )?;
        let seat = self
            .store
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::PendingSpawn(PendingPlan::Beam(intent)),
                InitialMembership::Parked,
            )
            .map_err(|_| SpawnLimitError)?;
        let resident = seat.install();
        let alias_mode = match alias {
            Some(dreamvm_process::SelectedLocalSpawnAliasMode::Demonitor) => {
                Some(dreamvm_process::AliasMonitorMode::Demonitor)
            }
            Some(dreamvm_process::SelectedLocalSpawnAliasMode::ReplyDemonitor) => {
                Some(dreamvm_process::AliasMonitorMode::ReplyDemonitor)
            }
            Some(dreamvm_process::SelectedLocalSpawnAliasMode::ExplicitUnalias) | None => None,
        };
        self.process.commit_selected_local_spawn_parent(
            child.clone(),
            linked,
            priority_link,
            monitor_ref.clone(),
            priority_monitor,
            monitor_tag,
            alias_mode,
        );
        if !publication.try_publish() {
            self.process
                .rollback_selected_local_spawn_parent(&child, linked, monitor_ref.as_ref());
            return Err(SpawnLimitError);
        }
        let _ = resident.commit();
        if let Some(alias) = alias_reservation {
            assert!(
                alias.commit(),
                "a leased local spawn retains its alias reservation"
            );
        }
        Ok(child)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn admit_boundary_beam_child(
        &mut self,
        state: &mut ProcessState,
        opts: SpawnOpts,
        intent: SpawnIntent,
    ) -> Result<Pid, SpawnLimitError> {
        self.prevalidate().map_err(|_| SpawnLimitError)?;
        self.store.admit_boundary_beam_child(state, opts, intent)
    }

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn admit_selected_dist_spawn_child(
        &mut self,
        state: &mut ProcessState,
        opts: SpawnOpts,
        intent: SpawnIntent,
        peer_node: erly_symbols::NodeName,
        remote_parent: Pid,
        group_leader: Pid,
        request_ref: DreamRef,
        link: bool,
        monitor: bool,
        reply: dreamvm_process::SelectedDistSpawnReplyAdmission,
    ) -> Result<Pid, SelectedDistSpawnAdmissionFailure> {
        if self.prevalidate().is_err() {
            return Err(SelectedDistSpawnAdmissionFailure::SystemLimit(reply));
        }
        self.store.admit_selected_dist_spawn_child(
            state,
            opts,
            intent,
            peer_node,
            remote_parent,
            group_leader,
            request_ref,
            link,
            monitor,
            reply,
        )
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
                if !self
                    .body
                    .as_ref()
                    .expect("an armed peer withdrawal owns its body")
                    .execution
                    .may_enter_run_lane()
                {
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
                    return Ok(());
                }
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
            #[cfg(all(test, feature = "test-observability"))]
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
    pub(crate) fn body_mut(&mut self) -> &mut ResidentBody {
        self.body
            .as_deref_mut()
            .expect("an armed close owns its resident body")
    }

    pub(crate) fn take_startup_cleanup(&mut self) -> Option<ExactChildCleanup> {
        self.body_mut().startup_cleanup.take()
    }

    #[cfg(test)]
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
    /// releasing `+P`.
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
        #[cfg(feature = "term-heap-kernel-migration")]
        pending_owner_exit,
        #[cfg(feature = "term-heap-kernel-migration")]
        pending_service,
        #[cfg(feature = "term-heap-kernel-migration")]
        deferred_owner_exit,
        process,
        #[cfg(feature = "term-heap-kernel-migration")]
        heap,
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
    #[cfg(feature = "term-heap-kernel-migration")]
    catch_terminal_drop(pending_owner_exit, &mut first);
    #[cfg(feature = "term-heap-kernel-migration")]
    catch_terminal_drop(pending_service, &mut first);
    #[cfg(feature = "term-heap-kernel-migration")]
    catch_terminal_drop(deferred_owner_exit, &mut first);
    catch_terminal_drop(process, &mut first);
    #[cfg(feature = "term-heap-kernel-migration")]
    catch_terminal_drop(heap, &mut first);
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
            #[cfg(feature = "beam")]
            let execution = ResidentExecution::Active(ActiveExecution::Beam(Box::new(
                active_beam_task(&pid, &self.table),
            )));
            #[cfg(not(feature = "beam"))]
            let execution = ResidentExecution::Active(ActiveExecution::Taskless);
            (pid, generation, ResidentBody::new(process, execution))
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
            #[cfg(feature = "beam")]
            let execution = ResidentExecution::Active(ActiveExecution::Beam(Box::new(
                active_beam_task(&pid, &self.table),
            )));
            #[cfg(not(feature = "beam"))]
            let execution = ResidentExecution::Active(ActiveExecution::Taskless);
            let body = ResidentBody::new(process, execution);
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
    fn active_beam_task(
        pid: &Pid,
        table: &dreamvm_process::ProcessTable,
    ) -> Task<crate::LatencyPolicy> {
        let module = crate::portable_return_test_module("active_beam_lease");
        let activated = crate::activate_test_module_for_table(table, module);
        Task::new(pid.clone(), InterpreterProcess::new(pid.clone()), activated)
    }

    #[cfg(feature = "beam")]
    fn install_active_beam(lease: &mut RunLease<'_>, table: &dreamvm_process::ProcessTable) {
        let task = active_beam_task(&lease.process().pid, table);
        lease.body_mut().execution =
            ResidentExecution::Active(ActiveExecution::Beam(Box::new(task)));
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
        install_active_beam(&mut lease, &fixture.table);

        lease
            .with_active_beam(|scope| {
                let (task, _roots, mut residents) = scope.into_parts();
                assert_eq!(residents.address(), address);
                assert_eq!(residents.process().pid, current);
                assert_eq!(
                    residents.terminal_attachment(),
                    ResidentTerminalAttachment::None
                );
                task.interp.stack_words = 17;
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
                let (task, _roots, residents) = scope.into_parts();
                assert_eq!(task.interp.stack_words, 17);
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
    fn active_beam_scope_projects_the_exact_startup_child_kind() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let (_, sibling_address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let mut lease = fixture.store.lease(address).expect("current resident");
        install_active_beam(&mut lease, &fixture.table);

        lease
            .with_active_beam(|scope| {
                let (_, _, resident) = scope.into_parts();
                assert!(resident.startup_cleanup_matches());
            })
            .expect("ordinary BEAM projects without startup cleanup");

        lease.body_mut().startup_cleanup = Some(ExactChildCleanup::new(
            pid.clone(),
            address.directory_generation(),
            crate::spawn_child::ChildExecutionKind::BeamFiber,
        ));
        lease
            .with_active_beam(|scope| {
                let (_, _, resident) = scope.into_parts();
                assert!(
                    !resident.startup_cleanup_matches(),
                    "ordinary BEAM cannot satisfy a BEAM-fiber cleanup"
                );
            })
            .expect("the active BEAM execution remains exact");

        lease.body_mut().process.flags.is_fiber = true;
        lease
            .with_active_beam(|scope| {
                let (_, _, resident) = scope.into_parts();
                assert!(
                    resident.startup_cleanup_matches(),
                    "the Process fiber flag and active BEAM execution project BeamFiber"
                );
            })
            .expect("the active BEAM fiber remains exact");

        lease.body_mut().startup_cleanup = Some(ExactChildCleanup::new(
            pid,
            sibling_address.directory_generation(),
            crate::spawn_child::ChildExecutionKind::BeamFiber,
        ));
        lease
            .with_active_beam(|scope| {
                let (_, _, resident) = scope.into_parts();
                assert!(
                    !resident.startup_cleanup_matches(),
                    "a foreign directory generation must fail closed"
                );
            })
            .expect("the active BEAM fiber remains exact");
        lease.finish_parked();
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

    #[test]
    fn native_execution_dispositions_never_enter_run_lanes() {
        let mut fixture = Fixture::new();
        let (rejected_pid, rejected_generation, mut rejected_body) =
            fixture.body(ProcessPriority::Normal);
        let rejected_key = HostAttachmentKey::validated(
            fixture.table.identity_domain(),
            &rejected_pid,
            rejected_generation,
        )
        .expect("the rejected host fixture belongs to this VM");
        rejected_body.execution =
            ResidentExecution::Active(ActiveExecution::RustHost(rejected_key));
        let prepared = fixture
            .store
            .prepare_seat(
                &rejected_pid,
                rejected_generation,
                None,
                &rejected_body.process,
            )
            .expect("the exact native admission preflights its seat");
        let (error, rejected_body) = prepared
            .publish(rejected_body, InitialMembership::Queued)
            .expect_err("a native admission cannot publish directly into a run lane");
        assert!(matches!(error, ResidentSeatError::AdmissionMismatch));
        assert!(matches!(
            rejected_body.execution,
            ResidentExecution::Active(ActiveExecution::RustHost(key)) if key == rejected_key
        ));
        assert!(
            !fixture
                .store
                .resident_pids()
                .expect("a rejected admission leaves the Store coherent")
                .contains(&rejected_pid)
        );
        assert_eq!(fixture.store.run_queue_observer().len(), 0);

        let (current_pid, current_address) =
            fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let (host_pid, host_address) =
            fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let host_key = HostAttachmentKey::validated(
            fixture.table.identity_domain(),
            &host_pid,
            host_address.directory_generation(),
        )
        .expect("the host fixture belongs to this VM");
        let mut host = fixture.store.lease(host_address).expect("host resident");
        host.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::RustHost(
            host_key,
        )));
        assert!(!host.finish_queued(false));
        assert_eq!(fixture.store.run_queue_observer().len(), 0);

        let (fiber_pid, fiber_address) =
            fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let fiber_key = FiberAttachmentKey::validated(
            fixture.table.identity_domain(),
            &fiber_pid,
            fiber_address.directory_generation(),
            FiberAttachmentGeneration::INITIAL,
        )
        .expect("the fiber fixture belongs to this VM");
        let mut fiber = fixture.store.lease(fiber_address).expect("fiber resident");
        fiber.replace_execution_for_test(ResidentExecution::Active(ActiveExecution::Fiber(
            fiber_key,
        )));
        assert!(!fiber.finish_queued(true));
        assert_eq!(fixture.store.run_queue_observer().len(), 0);

        fixture.store.queue_wakeup(host_pid.clone());
        fixture.store.queue_wakeup(fiber_pid.clone());
        assert_eq!(fixture.store.drain_pending_wakeups().unwrap(), 0);
        assert_eq!(fixture.store.run_queue_observer().len(), 0);

        let mut current = fixture
            .store
            .lease(current_address)
            .expect("current resident");
        assert!(
            current
                .with_peer_body_mut(&host_pid, |_, _| {
                    ((), PeerDisposition::Queued { front: false })
                })
                .expect("the native peer remains coherent")
                .is_some()
        );
        current.finish_parked();
        assert_eq!(fixture.store.run_queue_observer().len(), 0);

        for pid in [current_pid, host_pid, fiber_pid] {
            let lease = fixture
                .store
                .lease_pid(&pid)
                .expect("the native-lane fixture stays coherent")
                .expect("every fixture resident remains parked");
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
        install_active_beam(&mut lease, &fixture.table);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = lease.with_active_beam(|scope| {
                let (task, _roots, _residents) = scope.into_parts();
                task.interp.stack_words = 23;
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
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            tuple: OffHeapTerm::detach(&dreamvm_term::Term::atom(erly_symbols::Atom::known(
                "child",
            ))),
            #[cfg(feature = "term-heap-kernel-migration")]
            tuple: dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("child")),
        }
    }

    #[cfg(all(feature = "beam", feature = "term-heap-kernel-migration"))]
    #[test]
    fn selected_spawn_claim_restores_exact_fifo_front_without_allocation() {
        let mut fixture = Fixture::new();
        let (first, first_address) =
            fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let (second, second_address) =
            fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        for (pid, address) in [(&first, first_address), (&second, second_address)] {
            let mut lease = fixture
                .store
                .lease(address)
                .expect("pending child resident");
            lease.body_mut().execution =
                ResidentExecution::PendingSpawn(PendingPlan::Beam(test_spawn_intent()));
            lease.finish_parked();
            let pending = fixture
                .store
                .prepare_pending_pid(pid, PendingResidentKind::Spawn)
                .expect("pending child publication was pre-reserved");
            fixture.store.commit_prepared_pending(pending);
        }

        let original_capacity = fixture.store.pending_spawn.order.capacity();
        let mut lease = fixture
            .store
            .lease_pid(&first)
            .expect("first child lookup")
            .expect("first child resident");
        {
            let mut claim = lease
                .claim_pending_beam_intent()
                .expect("the exact FIFO front is claimable");
            let intent = claim.take_intent();
            claim.restore_intent(intent);
        }
        lease
            .restore_origin()
            .expect("claim rollback restores resident");
        assert_eq!(
            fixture.store.pending_spawn.order.capacity(),
            original_capacity
        );
        assert_eq!(
            fixture
                .store
                .pending_beam_intent_front()
                .map(|(pid, _)| pid),
            Some(first.clone())
        );

        assert!(
            fixture
                .store
                .defer_pending_beam_intent_front(&first)
                .expect("autoload defer preserves the resident")
        );
        assert_eq!(
            fixture
                .store
                .pending_beam_intent_front()
                .map(|(pid, _)| pid),
            Some(second)
        );
        let pending = fixture
            .store
            .prepare_pending_pid(&first, PendingResidentKind::Spawn)
            .expect("autoload completion reuses retained capacity");
        fixture.store.commit_prepared_pending(pending);
        assert_eq!(
            fixture.store.pending_spawn.order.capacity(),
            original_capacity
        );
        assert_eq!(fixture.store.pending_spawn.order.len(), 2);
        assert_eq!(
            fixture.store.pending_spawn.order[1].slot,
            first_address.slot
        );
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

    #[cfg(not(feature = "term-heap-kernel-migration"))]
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

    #[cfg(all(feature = "beam", not(feature = "term-heap-kernel-migration")))]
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

    /// The recorded per-resident store cost for the selected collector arm.
    ///
    /// The C3 switch does not change source layout. The pre-cut terminal
    /// preparation tree already measured 1,240 bytes in the safe arm, so its
    /// 1,232-byte guard was stale. The unsafe arm is 1,248 bytes because its
    /// `Process` is eight bytes larger and that delta is not absorbed by
    /// `ResidentBody` padding. `Process` retains its independent exact
    /// 808/816-byte guards.
    #[cfg(not(feature = "unsafe-arena"))]
    const RECORDED_LIVE_RESIDENT_BYTES: usize = 1240;
    #[cfg(feature = "unsafe-arena")]
    const RECORDED_LIVE_RESIDENT_BYTES: usize = 1248;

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
             recorded {RECORDED_LIVE_RESIDENT_BYTES}-byte baseline",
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

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn resident_admission_reserves_every_future_terminal_and_service_nomination() {
        let mut fixture = Fixture::new();
        let mut pids = Vec::new();
        for _ in 0..128 {
            let (pid, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
            pids.push(pid);
        }

        let owner_order_capacity = fixture.store.pending_owner_exit.order.capacity();
        let owner_member_capacity = fixture.store.pending_owner_exit.members.capacity();
        let service_order_capacity = fixture.store.pending_service.order.capacity();
        let service_member_capacity = fixture.store.pending_service.members.capacity();
        assert!(owner_order_capacity >= pids.len());
        assert!(owner_member_capacity >= pids.len());
        assert!(service_order_capacity >= pids.len());
        assert!(service_member_capacity >= pids.len());

        for pid in &pids {
            let prepared = fixture
                .store
                .prepare_pending_pid(pid, PendingResidentKind::OwnerExit)
                .expect("admission reserved one owner-exit slot per resident");
            fixture.store.commit_prepared_pending(prepared);
        }
        assert_eq!(
            fixture.store.pending_owner_exit.order.capacity(),
            owner_order_capacity
        );
        assert_eq!(
            fixture.store.pending_owner_exit.members.capacity(),
            owner_member_capacity
        );
        assert_eq!(fixture.store.pending_owner_exit.order.len(), pids.len());
        assert_eq!(fixture.store.pending_owner_exit.members.len(), pids.len());
        let _ = fixture.store.take_pending(PendingResidentKind::OwnerExit);

        for (index, pid) in pids.iter().enumerate() {
            fixture
                .store
                .nominate_pending_service(pid, index as u8, index as u64)
                .expect("admission reserved one service slot per resident");
        }

        assert_eq!(
            fixture.store.pending_service.order.capacity(),
            service_order_capacity
        );
        assert_eq!(
            fixture.store.pending_service.members.capacity(),
            service_member_capacity
        );
        assert_eq!(fixture.store.pending_service.order.len(), pids.len());
        assert_eq!(fixture.store.pending_service.members.len(), pids.len());
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn stale_service_observation_cannot_renew_or_complete_another_front() {
        let mut fixture = Fixture::new();
        let (first, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let (second, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        fixture
            .store
            .nominate_pending_service(&first, 1, 10)
            .expect("first nomination");
        fixture
            .store
            .nominate_pending_service(&second, 2, 20)
            .expect("second nomination");

        let observed_first = fixture
            .store
            .pending_service_front()
            .expect("first observation");
        assert_eq!(observed_first.pid(), &first);
        fixture.store.rotate_pending_service_front();
        assert_eq!(
            fixture
                .store
                .pending_service_front()
                .expect("rotated observation")
                .pid(),
            &second
        );

        assert!(matches!(
            fixture
                .store
                .renew_pending_service_front(&observed_first, 3, 30),
            Err(ResidentSeatError::StaleDirectory)
        ));
        assert!(matches!(
            fixture
                .store
                .complete_pending_service_front(&observed_first),
            Err(ResidentSeatError::StaleDirectory)
        ));
        assert_eq!(
            fixture
                .store
                .pending_service_front()
                .expect("stale operations preserve current front")
                .pid(),
            &second
        );

        let observed_second = fixture
            .store
            .pending_service_front()
            .expect("second observation");
        fixture
            .store
            .nominate_pending_service(&second, 7, 5)
            .expect("coalesced nomination");
        assert!(matches!(
            fixture
                .store
                .complete_pending_service_front(&observed_second),
            Err(ResidentSeatError::StaleDirectory)
        ));
        let current_second = fixture
            .store
            .pending_service_front()
            .expect("coalescing preserves the indexed resident");
        assert_eq!(current_second.pid(), &second);
        assert_eq!(current_second.retry.attempt, 7);
        assert_eq!(current_second.retry.retry_not_before_ms, 5);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn general_service_dominates_specialized_work_and_immediate_resets_backoff() {
        let mut fixture = Fixture::new();
        let (pid, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        fixture
            .store
            .nominate_pending_lexical_semantic_service(&pid, 3, 30)
            .expect("lexical service nomination");
        fixture
            .store
            .nominate_pending_service(&pid, 7, 5)
            .expect("general service nomination");
        fixture
            .store
            .nominate_pending_receive_removal_service(&pid, 9, 40)
            .expect("later receive-removal nomination");

        let general = fixture
            .store
            .pending_service_front()
            .expect("the coalesced service remains indexed");
        assert_eq!(general.pid(), &pid);
        assert_eq!(general.retry.kind, PendingResidentServiceKind::General);
        assert_eq!(general.retry.attempt, 9);
        assert_eq!(general.retry.retry_not_before_ms, 5);

        let mut lease = fixture
            .store
            .lease_pid(&pid)
            .expect("coherent resident")
            .expect("resident remains live");
        lease.retain_immediate_general_service();
        lease.restore_origin().expect("restore parked origin");
        let immediate = fixture
            .store
            .pending_service_front()
            .expect("the immediate service remains indexed");
        assert_eq!(immediate.retry.kind, PendingResidentServiceKind::General);
        assert_eq!(immediate.retry.attempt, 0);
        assert_eq!(immediate.retry.retry_not_before_ms, 0);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn owner_exit_cancels_service_without_scheduling_suspended_work() {
        let mut fixture = Fixture::new();
        let (pid, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        fixture
            .store
            .nominate_pending_service(&pid, 3, 30)
            .expect("taskless Service nomination");
        let mut lease = fixture
            .store
            .lease_pid(&pid)
            .expect("coherent suspended resident")
            .expect("suspended resident remains live");
        lease.process_mut().status = ProcessStatus::Suspended;
        let owner_exit = lease
            .prepare_pending_pid(&pid, PendingResidentKind::OwnerExit)
            .expect("owner-exit capacity was reserved at admission");
        lease.commit_pending(owner_exit);
        lease.finish_parked();

        assert_eq!(fixture.store.pending_service.order.len(), 0);
        assert_eq!(fixture.store.pending_service.members.len(), 0);
        assert!(
            fixture
                .store
                .resident_has_pending_owner_exit(&pid)
                .expect("the exact terminal purpose remains visible")
        );
        assert!(fixture.store.dequeue().unwrap().is_none());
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
            #[cfg(feature = "term-heap-kernel-migration")]
            PendingResidentKind::Action,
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
            #[cfg(feature = "term-heap-kernel-migration")]
            PendingResidentKind::Action,
        ] {
            assert!(fixture.store.take_pending(kind).is_empty());
        }
    }
}
