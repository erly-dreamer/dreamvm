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

use dreamvm_gc::{ProcessHeap, ProcessTermScope};
#[cfg(feature = "beam")]
use dreamvm_process::PendingSpawnActivation;

#[cfg(any(feature = "beam", test))]
use dreamvm_process::PidMigrationError;
use dreamvm_process::PreparedResidentPostleaseReconcile;
use dreamvm_process::{
    DirectoryGeneration, PidDirectory, PidRouteRelation, Process, ProcessPriority, ProcessStatus,
    ResidentCloseClaim, ResidentGenerationClaim, RouteEpoch, RuntimePidPublication,
    RuntimeResidentCandidate, RuntimeResidentPhase,
};
use dreamvm_process::{ProcessState, SpawnOpts};
#[cfg(any(feature = "beam", test))]
use dreamvm_process::{ResolvedPidRoute, ResolvedPidRouteState};
#[cfg(feature = "beam")]
use dreamvm_process::{SpawnIntent, SpawnLimitError};

use dreamvm_resources::{OwnedBatchQueue, PreparedOwnedBatch};
#[cfg(feature = "beam")]
use dreamvm_term::Ref as DreamRef;
use dreamvm_term::{Pid, VmIdentityDomain};

#[cfg(feature = "beam")]
use crate::Task;
use crate::host_attachment::HostAttachmentKey;
use crate::spawn_child::{
    ChildDriveGate, ChildExecutionKind, ExactChildCleanup, StartupCloseTicket,
    StartupTerminalSelection,
};
#[cfg(feature = "beam")]
use dreamvm_fiber::FiberFuture;

thread_local! {
    // ThreadId is an immutable, destructor-free observation. The store still
    // compares it with its separately bound home on every checked access.
    static CURRENT_THREAD_ID: std::cell::Cell<Option<ThreadId>> = const { std::cell::Cell::new(None) };
}

#[inline]
fn current_thread_id() -> ThreadId {
    CURRENT_THREAD_ID.with(|cell| match cell.get() {
        Some(id) => id,
        None => init_current_thread_id(cell),
    })
}

#[cold]
#[inline(never)]
fn init_current_thread_id(cell: &std::cell::Cell<Option<ThreadId>>) -> ThreadId {
    let id = std::thread::current().id();
    cell.set(Some(id));
    id
}

const RESCHEDULE_LOW: u8 = 8;

// Transient parts of the original closing transaction, never another holder.
#[cfg(feature = "beam")]
type ShutdownPreparedTerminalParts = (
    crate::process_kernel::PreparedSelectedResidentTerminal,
    Option<crate::process_kernel::DeferredOwnerExitOverride>,
    Option<crate::task::OnLoadCoordinatorTerminalEffect>,
);

/// Rootless result of canonical fold admission under the original owner.
pub(crate) enum SelectedSignalFoldPreparation {
    Absent,
    Retry,
    Suspension {
        request: dreamvm_process::ResidentSignalFoldRequest,
        requester: Pid,
        control: dreamvm_process::signal_queue::ProcessSuspensionControl,
    },
    Accepted {
        request: dreamvm_process::ResidentSignalFoldRequest,
        snapshot: dreamvm_process::ResidentSignalFoldSnapshot,
    },
}

/// Why an inbound selected spawn could not cross its private publication.
#[cfg(feature = "beam")]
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
    fn from_pid_with_runtime(
        domain: &VmIdentityDomain,
        pid: &Pid,
        owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
    ) -> Option<Self> {
        let (id, serial) = match owner {
            Some(owner) => pid.local_parts_in_runtime(domain, owner)?,
            None => pid.local_parts(domain)?,
        };
        Some(Self(u64::from(id) | (u64::from(serial) << 32)))
    }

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
    #[cfg(feature = "beam")]
    Migrating {
        transfer: LeaseGeneration,
        origin: LeaseOrigin,
    },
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
    fn linked_gap(self) -> Option<QueueGap> {
        match self {
            Self::Queued(gap) => Some(gap),
            #[cfg(feature = "beam")]
            Self::Migrating {
                origin: LeaseOrigin::Queued(gap),
                ..
            } => Some(gap),
            _ => None,
        }
    }

    fn replace_linked_gap(&mut self, gap: QueueGap) {
        match self {
            Self::Queued(current) => *current = gap,
            #[cfg(feature = "beam")]
            Self::Migrating {
                origin: LeaseOrigin::Queued(current),
                ..
            } => *current = gap,
            _ => panic!("only canonical linked membership carries a queue gap"),
        }
    }

    fn assert_gc_field_contract(&self) {
        match self {
            Self::Parked => {}
            Self::Queued(gap) => {
                let _: &QueueGap = gap;
            }
            #[cfg(feature = "beam")]
            Self::Migrating { transfer, origin } => {
                let _: &LeaseGeneration = transfer;
                let _: &LeaseOrigin = origin;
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

/// Which original spawn receive has already advanced the child's counters.
#[cfg(feature = "beam")]
#[derive(Clone, Copy)]
pub(crate) enum PendingBeamSeqTraceCounters {
    LocalSpawn,
    DistributedSpawn,
}

/// Exact detached label and reset-stamped metadata owned by one pending child.
#[cfg(feature = "beam")]
pub(crate) struct PendingBeamSeqTrace {
    pub(crate) label: dreamvm_term::OwnedTerm,
    pub(crate) metadata: dreamvm_process::inbox::ResidentSeqTraceMetadata,
    pub(crate) counters: PendingBeamSeqTraceCounters,
}

/// Post-seat construction authority before one execution owner activates.
pub(crate) enum PendingPlan {
    #[cfg(feature = "beam")]
    Beam(SpawnIntent, Option<PendingBeamSeqTrace>),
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

/// Source-free storage reserved before pending execution sources transfer.
pub(crate) struct PreparedPendingPlanStorage {
    storage: Vec<PendingPlan>,
}

impl PreparedPendingPlanStorage {
    pub(crate) fn try_new() -> Result<Self, ResidentSeatError> {
        let mut storage = Vec::new();
        storage
            .try_reserve_exact(1)
            .map_err(|_| ResidentSeatError::Allocation)?;
        Ok(Self { storage })
    }

    pub(crate) fn install(mut self, plan: PendingPlan) -> ColdPendingPlan {
        assert!(self.storage.is_empty());
        self.storage.push(plan);
        ColdPendingPlan {
            storage: self.storage,
        }
    }
}

pub(crate) struct ColdPendingPlan {
    storage: Vec<PendingPlan>,
}

impl ColdPendingPlan {
    fn plan(&self) -> &PendingPlan {
        &self.storage[0]
    }
    fn plan_mut(&mut self) -> &mut PendingPlan {
        &mut self.storage[0]
    }
    #[cfg(feature = "beam")]
    fn into_parts(mut self) -> (PendingPlan, PreparedPendingPlanStorage) {
        let plan = self
            .storage
            .pop()
            .expect("pending execution retains one admitted plan");
        (
            plan,
            PreparedPendingPlanStorage {
                storage: self.storage,
            },
        )
    }
}

pub(crate) enum ResidentExecutionView<'a> {
    PendingSpawn(&'a PendingPlan),
    Active(&'a ActiveExecution),
}

pub(crate) enum ResidentExecutionViewMut<'a> {
    PendingSpawn(&'a mut PendingPlan),
    Active,
}

/// Rootless scheduler view of the exact pending BEAM intent at the spawn FIFO
/// front.
#[cfg(feature = "beam")]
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
    Beam(BeamTaskOwner),
    RustHost(HostAttachmentKey),
    #[cfg_attr(feature = "beam", allow(dead_code))]
    Fiber(FiberAttachmentKey),
}

/// Original one-element Task allocation, reusable without allocation on rollback.
#[cfg(feature = "beam")]
pub(crate) struct BeamTaskOwner(Box<[Task; 1]>);

#[cfg(feature = "beam")]
impl BeamTaskOwner {
    pub(crate) fn new(task: Task) -> Self {
        Self(Box::new([task]))
    }

    fn as_ref(&self) -> &Task {
        &self.0[0]
    }
    fn as_mut(&mut self) -> &mut Task {
        &mut self.0[0]
    }

    fn into_original_storage(self) -> (Task, Vec<Task>) {
        let slice: Box<[Task]> = self.0;
        let mut storage = slice.into_vec();
        let task = storage
            .pop()
            .expect("one original Task allocation owns its payload");
        assert_eq!(storage.capacity(), 1);
        (task, storage)
    }

    pub(crate) fn refill(mut storage: Vec<Task>, task: Task) -> Self {
        assert!(storage.is_empty() && storage.capacity() == 1);
        storage.push(task);
        let boxed = storage.into_boxed_slice().try_into().unwrap_or_else(|_| {
            panic!("the original Task allocation contains exactly one restored payload")
        });
        Self(boxed)
    }
}

#[cfg(feature = "beam")]
impl core::ops::Deref for BeamTaskOwner {
    type Target = Task;
    fn deref(&self) -> &Self::Target {
        self.as_ref()
    }
}

#[cfg(feature = "beam")]
impl core::ops::DerefMut for BeamTaskOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.as_mut()
    }
}

/// Exhaustive pending or active execution association.
pub(crate) enum ResidentExecution {
    PendingSpawn(ColdPendingPlan),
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
pub(crate) enum ResidentRootAuthorityBlock {
    Execution(ResidentExecutionKind),
    #[cfg(feature = "beam")]
    LiteralRelease,
    #[cfg(not(feature = "beam"))]
    Collection,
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

#[cfg(feature = "beam")]
impl TasklessResidentStoreRootAuthority<'_> {
    /// Lend the exact taskless proof to one root inventory at a time.
    pub(crate) fn reborrow(&mut self) -> TasklessResidentStoreRootAuthority<'_> {
        TasklessResidentStoreRootAuthority {
            _scope: PhantomData,
        }
    }
}

// Preserve the scope lifetime when the same callback can enter either GC or
// literal-release custody. The bound gives closure inference the same loan
// contract as both entry points.
#[cfg(feature = "beam")]
pub(crate) fn taskless_gc_callback<R, F>(callback: F) -> F
where
    F: for<'scope> FnOnce(
        &'scope mut Process,
        ProcessTermScope<'scope>,
        TasklessResidentStoreRootAuthority<'scope>,
    ) -> R,
{
    callback
}

#[cfg(feature = "beam")]
pub(crate) fn rust_host_gc_callback<R, F>(callback: F) -> F
where
    F: for<'scope> FnOnce(
        &'scope mut Process,
        ProcessTermScope<'scope>,
        RustHostResidentStoreRootAuthority<'scope>,
    ) -> R,
{
    callback
}

/// Exact taskless capability for retiring the current Action while ingress is locked.
pub(crate) struct CurrentPendingResidentAction<'scope> {
    index: &'scope mut PendingResidentIndex,
    address: ResidentAddress,
}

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
#[cfg(feature = "beam")]
pub(crate) struct RustHostResidentStoreRootAuthority<'scope> {
    _scope: PhantomData<&'scope mut ()>,
}

#[cfg(feature = "beam")]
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
#[cfg(not(feature = "beam"))]
pub(crate) struct NativeSelectedResidentStoreRootAuthority<'scope> {
    _scope: PhantomData<&'scope mut ()>,
}

#[cfg(not(feature = "beam"))]
impl NativeSelectedResidentStoreRootAuthority<'_> {
    pub(crate) fn reborrow(&mut self) -> NativeSelectedResidentStoreRootAuthority<'_> {
        NativeSelectedResidentStoreRootAuthority {
            _scope: PhantomData,
        }
    }

    pub(crate) fn retain(&self) {}
}

impl ResidentExecution {
    #[cfg(feature = "beam")]
    fn matches_migration_route(&self, route: &ResolvedPidRoute, home: usize) -> bool {
        match (self, route.state()) {
            (
                Self::Active(ActiveExecution::Beam(task)),
                ResolvedPidRouteState::Active { home: actual },
            ) => actual == home && task.process_apply_parent.is_none(),
            (Self::PendingSpawn(plan), ResolvedPidRouteState::PendingSpawn { home: actual }) => {
                actual == home && matches!(plan.plan(), PendingPlan::Beam(..))
            }
            _ => false,
        }
    }

    #[cfg(feature = "beam")]
    fn is_migratable_beam(&self) -> bool {
        matches!(self, Self::Active(ActiveExecution::Beam(task)) if task.process_apply_parent.is_none())
            || matches!(self, Self::PendingSpawn(plan) if matches!(plan.plan(), PendingPlan::Beam(..)))
    }

    pub(crate) fn view(&self) -> ResidentExecutionView<'_> {
        match self {
            Self::PendingSpawn(plan) => ResidentExecutionView::PendingSpawn(plan.plan()),
            Self::Active(active) => ResidentExecutionView::Active(active),
        }
    }

    pub(crate) fn view_mut(&mut self) -> ResidentExecutionViewMut<'_> {
        match self {
            Self::PendingSpawn(plan) => ResidentExecutionViewMut::PendingSpawn(plan.plan_mut()),
            Self::Active(_) => ResidentExecutionViewMut::Active,
        }
    }

    fn assert_gc_field_contract(&self) {
        match self {
            Self::PendingSpawn(plan) => {
                let _: &ColdPendingPlan = plan;
                let _: &PendingPlan = plan.plan();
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
    fn assert_gc_field_contract(&self) {
        match self {
            #[cfg(feature = "beam")]
            Self::Beam(intent, seq_trace) => {
                let _: &SpawnIntent = intent;
                let _: &Option<PendingBeamSeqTrace> = seq_trace;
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
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Taskless => {}
            #[cfg(feature = "beam")]
            Self::Beam(execution) => {
                let _: &Task = execution;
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
        match self.view() {
            ResidentExecutionView::PendingSpawn(PendingPlan::RustHost { attachment, .. })
            | ResidentExecutionView::Active(ActiveExecution::RustHost(attachment)) => Some(
                crate::spawn_child::ChildExecutionKind::RustHost(*attachment),
            ),
            #[cfg(feature = "beam")]
            ResidentExecutionView::Active(ActiveExecution::Beam(task))
                if task.process_apply_parent.is_some() =>
            {
                match &task.process_apply_parent.as_ref().expect("original parent")[0].home {
                    crate::task::ProcessApplyHome::Rust { home, .. } => {
                        Some(crate::spawn_child::ChildExecutionKind::RustHost(home.key()))
                    }
                    crate::task::ProcessApplyHome::Fiber { .. } => {
                        Some(crate::spawn_child::ChildExecutionKind::BeamFiber)
                    }
                    crate::task::ProcessApplyHome::Callback { caller, .. } => {
                        let mut current = &**caller;
                        let mut kind = crate::spawn_child::ChildExecutionKind::BeamIntent;
                        loop {
                            match current
                                .process_apply_parent
                                .as_ref()
                                .map(|parent| &parent[0].home)
                            {
                                Some(crate::task::ProcessApplyHome::Rust { home, .. }) => {
                                    break Some(crate::spawn_child::ChildExecutionKind::RustHost(
                                        home.key(),
                                    ));
                                }
                                Some(crate::task::ProcessApplyHome::Fiber { boot, .. }) => {
                                    // A Rust home beyond the fiber still takes precedence.
                                    kind = crate::spawn_child::ChildExecutionKind::BeamFiber;
                                    current = boot;
                                }
                                Some(crate::task::ProcessApplyHome::Callback {
                                    caller, ..
                                }) => {
                                    current = caller;
                                }
                                None => break Some(kind),
                            }
                        }
                    }
                }
            }
            #[cfg(feature = "beam")]
            ResidentExecutionView::PendingSpawn(PendingPlan::Beam(_, _)) => {
                Some(crate::spawn_child::ChildExecutionKind::BeamIntent)
            }
            #[cfg(feature = "beam")]
            ResidentExecutionView::Active(ActiveExecution::Beam(_)) if !process.flags.is_fiber => {
                Some(crate::spawn_child::ChildExecutionKind::BeamIntent)
            }
            #[cfg(feature = "beam")]
            ResidentExecutionView::PendingSpawn(PendingPlan::BeamFiber { .. }) => {
                Some(crate::spawn_child::ChildExecutionKind::BeamFiber)
            }
            #[cfg(feature = "beam")]
            ResidentExecutionView::Active(ActiveExecution::Beam(_)) if process.flags.is_fiber => {
                Some(crate::spawn_child::ChildExecutionKind::BeamFiber)
            }
            #[cfg(not(feature = "beam"))]
            ResidentExecutionView::PendingSpawn(PendingPlan::Fiber { .. })
            | ResidentExecutionView::Active(ActiveExecution::Fiber(_)) => {
                Some(crate::spawn_child::ChildExecutionKind::NativeFiber)
            }
            _ => None,
        }
    }

    pub(crate) fn terminal_attachment(&self) -> ResidentTerminalAttachment {
        match self.view() {
            #[cfg(feature = "beam")]
            ResidentExecutionView::PendingSpawn(
                PendingPlan::Beam(_, _) | PendingPlan::BeamFiber { .. },
            ) => ResidentTerminalAttachment::None,
            ResidentExecutionView::PendingSpawn(PendingPlan::RustHost { attachment, .. })
            | ResidentExecutionView::Active(ActiveExecution::RustHost(attachment)) => {
                ResidentTerminalAttachment::RustHost(*attachment)
            }
            ResidentExecutionView::PendingSpawn(PendingPlan::Fiber { attachment, .. })
            | ResidentExecutionView::Active(ActiveExecution::Fiber(attachment)) => {
                ResidentTerminalAttachment::Fiber(*attachment)
            }
            ResidentExecutionView::Active(ActiveExecution::Taskless) => {
                ResidentTerminalAttachment::None
            }
            #[cfg(feature = "beam")]
            ResidentExecutionView::Active(ActiveExecution::Beam(_)) => {
                ResidentTerminalAttachment::None
            }
        }
    }

    /// Retire one selected terminal's execution holder into the taskless
    /// projection after terminal preflight.
    ///
    /// A deferred tombstone, pending startup host, or fiber may be withdrawn
    /// before this transition. An immediate host stays keyed until the composite
    /// physical close consumes it. This swap removes only the resident
    /// execution tag needed for taskless root work.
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
        match self.view() {
            #[cfg(feature = "beam")]
            ResidentExecutionView::PendingSpawn(
                PendingPlan::Beam(_, _) | PendingPlan::BeamFiber { .. },
            ) => true,
            ResidentExecutionView::PendingSpawn(PendingPlan::RustHost { attachment, .. })
            | ResidentExecutionView::Active(ActiveExecution::RustHost(attachment)) => {
                host(*attachment)
            }
            ResidentExecutionView::PendingSpawn(PendingPlan::Fiber { attachment, .. })
            | ResidentExecutionView::Active(ActiveExecution::Fiber(attachment)) => {
                fiber(*attachment)
            }
            ResidentExecutionView::Active(ActiveExecution::Taskless) => true,
            #[cfg(feature = "beam")]
            ResidentExecutionView::Active(ActiveExecution::Beam(task)) => task
                .original_rust_apply_parent()
                .is_none_or(|parent| parent.rust_home_key().is_none_or(host)),
        }
    }

    #[cfg(test)]
    #[cfg(all(test, feature = "test-observability"))]
    fn has_external_attachment(&self) -> bool {
        match self.view() {
            #[cfg(feature = "beam")]
            ResidentExecutionView::PendingSpawn(
                PendingPlan::Beam(_, _) | PendingPlan::BeamFiber { .. },
            ) => false,
            ResidentExecutionView::PendingSpawn(
                PendingPlan::RustHost { .. } | PendingPlan::Fiber { .. },
            ) => true,
            ResidentExecutionView::Active(ActiveExecution::Taskless) => false,
            #[cfg(feature = "beam")]
            ResidentExecutionView::Active(ActiveExecution::Beam(_)) => false,
            ResidentExecutionView::Active(
                ActiveExecution::RustHost(_) | ActiveExecution::Fiber(_),
            ) => true,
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

/// The one rootless progress owner for an exact resident's required prefix.
/// Its fixed count excludes later arrivals. A completed instruction fetch
/// retains its receipt until that same instruction acknowledges it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequiredInboxPrefix {
    Idle,
    Requested {
        staged_left: usize,
    },
    #[cfg(any(feature = "beam", test))]
    Draining {
        reason: RequiredInboxPrefixReason,
        staged_left: usize,
    },
    #[cfg(feature = "beam")]
    Ready(RequiredInboxPrefixReason),
}

#[cfg(any(feature = "beam", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequiredInboxPrefixReason {
    SelfSignals,
    #[cfg(feature = "beam")]
    SelfSnapshot,
    #[cfg(feature = "beam")]
    SelfSignalSnapshot,
    #[cfg(feature = "beam")]
    Fetch {
        kind: dreamvm_process::ResidentInboxFetchKind,
        bypass_middle: bool,
    },
    #[cfg(feature = "beam")]
    PrivateSignals,
    #[cfg(feature = "beam")]
    ControlSignals,
}

impl RequiredInboxPrefix {
    #[cfg(any(feature = "beam", test))]
    pub(crate) fn is_pending(self) -> bool {
        !matches!(self, Self::Idle)
    }

    pub(crate) fn needs_service(self) -> bool {
        match self {
            Self::Idle => false,
            #[cfg(feature = "beam")]
            Self::Ready(_) => false,
            _ => true,
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn is_ready(self) -> bool {
        #[cfg(any(feature = "beam", test))]
        if matches!(self, Self::Ready(_)) {
            return true;
        }
        false
    }

    #[cfg(feature = "beam")]
    pub(crate) fn folds_signals(self) -> bool {
        !matches!(
            self,
            Self::Draining {
                reason: RequiredInboxPrefixReason::Fetch { .. },
                ..
            } | Self::Ready(_)
        )
    }

    fn request(&mut self, process: &mut Process) {
        #[cfg(feature = "beam")]
        assert!(
            !matches!(self, Self::Draining { .. } | Self::Ready(_)),
            "a self-signal producer cannot execute inside its retained Service"
        );
        #[cfg(all(test, not(feature = "beam")))]
        assert!(
            !matches!(self, Self::Draining { .. }),
            "a self-signal producer cannot execute inside its retained Service"
        );
        let owner = process.take_arrival_owner_claim();
        let staged_left = owner.as_ref().map_or(0, |owner| owner.pending_len());
        if let Some(owner) = owner {
            process.restore_arrival_owner_claim(owner);
        }
        process.inbox.begin_normalized_receive_fetch();
        *self = Self::Requested { staged_left };
    }
}

/// Complete resident payload owned by one stable slot.
pub(crate) struct ResidentBody {
    contents: Option<ResidentBodyContents>,
}

/// Sole one-element resident allocation, retained empty for source rollback.
pub(crate) struct ResidentBodyOwner(Box<[ResidentBody; 1]>);

impl core::ops::Deref for ResidentBodyOwner {
    type Target = ResidentBody;
    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}

impl core::ops::DerefMut for ResidentBodyOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}

impl ResidentBodyOwner {
    fn into_body(self) -> ResidentBody {
        let slice: Box<[ResidentBody]> = self.0;
        slice
            .into_vec()
            .pop()
            .expect("one resident allocation owns its payload")
    }

    #[cfg(feature = "beam")]
    fn try_empty() -> Result<Self, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let mut storage = Vec::new();
        storage
            .try_reserve_exact(1)
            .map_err(|_| dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        if storage.capacity() != 1 {
            return Err(dreamvm_term::RegionSetSemanticWorkspaceTransferRejection::Allocation);
        }
        storage.push(ResidentBody { contents: None });
        Ok(Self(storage.into_boxed_slice().try_into().unwrap_or_else(
            |_| panic!("one prepared resident allocation owns one empty slot"),
        )))
    }
}

/// Complete payload of the sole body allocation, absent only in transfer custody.
pub(crate) struct ResidentBodyContents {
    #[cfg(test)]
    terminal_status_drop_probe: Option<Arc<std::sync::atomic::AtomicBool>>,
    #[cfg(test)]
    drop_probe: Option<ResidentDropProbe>,
    /// Execution and every detached root precede `process` so terminal drop
    /// retires tasks and attachment associations before their heap owner.
    execution: ResidentExecution,
    /// Exact startup terminal after PendingSpawn activation and before ready.
    pub(crate) startup_cleanup: Option<ExactChildCleanup>,
    slot_requests: dreamvm_process::ResidentSlotRequests,
    required_inbox_prefix: RequiredInboxPrefix,
    /// Move-only scheduler attachment half of one selected owner-exit retry.
    pub(crate) pending_owner_exit: Option<crate::process_kernel::PendingSelectedResidentTerminal>,
    /// Coalesced stable-ingress and selected system-task retry nomination.
    pending_service: Option<PendingResidentServiceRetry>,
    /// Original GC retry purpose retained by this resident across service turns.
    #[cfg(feature = "beam")]
    pub(crate) pending_gc: Option<crate::run_loop::GcRetrySeat>,
    #[cfg(not(feature = "beam"))]
    pub(crate) pending_gc: Option<Box<[Option<dreamvm_gc::ProcessRegionCollectionAdmission>; 1]>>,
    /// One accepted relationship event retained by the same Service membership.
    #[cfg(feature = "beam")]
    pending_relationship_trace: Option<crate::process_kernel::PreparedSelectedRelationshipTrace>,
    /// Fully prepared selected close retained while a Rust host finishes one
    /// deferred terminal callback. This heap-independent owner drops before
    /// the resident process and its heap.
    pub(crate) deferred_owner_exit: Option<crate::process_kernel::PreparedSelectedResidentTerminal>,
    /// The nonheap lifecycle record follows every execution-word holder.
    pub(crate) process: Process,
    /// The sole process heap is deliberately the final dropped field.
    heap: ProcessHeap,
}

const _: () = assert!(core::mem::size_of::<ResidentBodyContents>() <= 1024);
#[cfg(not(test))]
// Process includes the independent deferred-message scan floor.
const _: () = assert!(core::mem::size_of::<ResidentBodyContents>() <= 1000);

/// One discoverable resident-service retry retained beside its exact body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PendingResidentServiceRetry {
    pub(crate) kind: PendingResidentServiceKind,
    pub(crate) attempt: u8,
    pub(crate) retry_not_before_ms: u64,
}

/// Purpose of one coalesced resident Service nomination.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PendingResidentServiceKind {
    /// Selected arrival drain or parked system work.
    General,
    /// Same-IP operand-local semantic continuation.
    #[cfg(any(feature = "beam", test))]
    LexicalSemantic,
    /// Same-IP selected mailbox candidate/trace settlement.
    ReceiveRemoval,
}

/// Exact non-withdrawing observation of one resident-service FIFO front.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingResidentServiceObservation {
    address: ResidentAddress,
    pid: Pid,
    pub(crate) retry: PendingResidentServiceRetry,
}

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

#[cfg(all(feature = "beam", feature = "test-observability"))]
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

impl core::ops::Deref for ResidentBody {
    type Target = ResidentBodyContents;

    fn deref(&self) -> &Self::Target {
        self.contents
            .as_ref()
            .expect("a seated resident owns its complete body")
    }
}

impl core::ops::DerefMut for ResidentBody {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.contents
            .as_mut()
            .expect("a seated resident owns its complete body")
    }
}

impl ResidentBody {
    #[cfg(feature = "beam")]
    fn ordinary_beam_signal_wakeup(
        &self,
        service_authority: bool,
    ) -> Option<(ProcessStatus, bool)> {
        let ResidentExecution::Active(ActiveExecution::Beam(task)) = &self.execution else {
            return None;
        };
        let process = &self.process;
        if !matches!(
            process.status,
            ProcessStatus::Waiting | ProcessStatus::Runnable
        ) || self.required_inbox_prefix != RequiredInboxPrefix::Idle
            || self.pending_owner_exit.is_some()
            || self.deferred_owner_exit.is_some()
            || self.pending_relationship_trace.is_some()
            || self
                .pending_gc
                .as_ref()
                .is_some_and(|seat| seat[0].is_some())
            || self.heap.is_encode_fenced()
            || process.flags.is_fiber
            || process.pending_trap.is_some()
            || process.has_suspend_hold()
            || process.has_suspension_timer_custody()
            || process.has_selected_receive_trace_holder()
            || process.has_deferred_message_builders()
            || process.has_pending_selected_system_tasks()
            || process.has_pending_selected_introspect_signal()
            || process.has_pending_system_task_signal()
            || process.has_pending_owned_system_task_ids()
            || process.has_pending_message_queue_data_conversion()
            || process.has_pending_persistent_literal_release()
            || process
                .rare_opt()
                .is_some_and(|rare| rare.pending_purge_scan.is_some())
            || task.process_apply_parent.is_some()
            || task.interp.hibernate_park.is_some()
            || task.interp.has_active_resident_receive_candidate()
            || task.interp.has_retained_load_binary_signal_barrier()
            || task.has_active_lexical_semantic_workspace()
            || task.pending_resident_materialization.is_some()
        {
            return None;
        }
        Some((
            process.status.clone(),
            service_authority || self.pending_service.is_none(),
        ))
    }

    #[cfg(feature = "beam")]
    fn settle_signal_count_units(&mut self) -> u32 {
        let charge = self
            .process
            .take_signal_count_reductions()
            .map_or(0, |charge| charge.visible_reductions);
        if charge != 0 {
            self.process.reductions = self.process.reductions.saturating_add(u64::from(charge));
            if let ResidentExecution::Active(ActiveExecution::Beam(task)) = &mut self.execution
                && task.reduction_accounting.open
            {
                task.charge_published_reductions(charge);
            }
        }
        charge
    }

    /// Withdraw every original field while retaining this allocation locally.
    #[cfg(feature = "beam")]
    fn take_transfer_contents(&mut self) -> ResidentBodyContents {
        self.contents
            .take()
            .expect("one whole body withdrawal consumes its payload once")
    }

    /// Restore the original allocation without allocating or cloning a holder.
    #[cfg(feature = "beam")]
    fn restore_transfer_contents(&mut self, contents: ResidentBodyContents) {
        assert!(
            self.contents.is_none(),
            "whole body rollback fills only its original empty seat"
        );
        self.contents = Some(contents);
    }
    fn heap_observation(&self) -> dreamvm_process::ProcessHeapObservation {
        dreamvm_process::ProcessHeapObservation::from_gc(self.heap.observation())
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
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

        self.heap
            .set_max_minor_gcs(value.min(u16::MAX as u32) as u16);
        prior
    }

    fn set_min_bin_vheap_size(&mut self, value: usize, vm_floor: usize) -> usize {
        let rounded = dreamvm_gc::next_bin_vheap_size_with_floor(value, vm_floor);

        self.heap.set_min_bin_vheap_size(rounded)
    }

    fn assert_gc_field_contract(&self) {
        let ResidentBodyContents {
            #[cfg(test)]
            terminal_status_drop_probe,
            #[cfg(test)]
            drop_probe,
            execution,
            startup_cleanup,
            slot_requests,
            required_inbox_prefix,

            pending_owner_exit,

            pending_service,
            pending_gc,
            #[cfg(feature = "beam")]
            pending_relationship_trace,

            deferred_owner_exit,
            process,

            heap,
        } = &**self;
        #[cfg(test)]
        let _: &Option<Arc<std::sync::atomic::AtomicBool>> = terminal_status_drop_probe;
        #[cfg(test)]
        let _: &Option<ResidentDropProbe> = drop_probe;
        let _: &ResidentExecution = execution;
        let _: &Option<ExactChildCleanup> = startup_cleanup;
        let _: &dreamvm_process::ResidentSlotRequests = slot_requests;
        let _: &RequiredInboxPrefix = required_inbox_prefix;

        let _: &Option<crate::process_kernel::PendingSelectedResidentTerminal> = pending_owner_exit;

        let _: &Option<PendingResidentServiceRetry> = pending_service;
        #[cfg(feature = "beam")]
        let _: &Option<crate::run_loop::GcRetrySeat> = pending_gc;
        #[cfg(not(feature = "beam"))]
        let _: &Option<Box<[Option<dreamvm_gc::ProcessRegionCollectionAdmission>; 1]>> = pending_gc;
        #[cfg(feature = "beam")]
        let _: &Option<crate::process_kernel::PreparedSelectedRelationshipTrace> =
            pending_relationship_trace;

        let _: &Option<crate::process_kernel::PreparedSelectedResidentTerminal> =
            deferred_owner_exit;
        let _: &Process = process;

        let _: &ProcessHeap = heap;
        let _: fn(&ResidentExecution) = ResidentExecution::assert_gc_field_contract;
        let _: fn(&ExactChildCleanup) = ExactChildCleanup::assert_gc_field_contract;
        let _: fn(&ChildDriveGate) = ChildDriveGate::assert_gc_field_contract;
    }

    #[allow(
        clippy::new_ret_no_self,
        reason = "resident construction returns its sole allocated owner, not a movable unowned body"
    )]
    pub(crate) fn new(
        process: Process,
        heap: ProcessHeap,
        mut execution: ResidentExecution,
    ) -> ResidentBodyOwner {
        let (startup_cleanup, startup_drive_gate) = match execution.view_mut() {
            #[cfg(feature = "beam")]
            ResidentExecutionViewMut::PendingSpawn(PendingPlan::BeamFiber {
                cleanup,
                drive_gate,
                ..
            })
            | ResidentExecutionViewMut::PendingSpawn(PendingPlan::RustHost {
                cleanup,
                drive_gate,
                ..
            })
            | ResidentExecutionViewMut::PendingSpawn(PendingPlan::Fiber {
                cleanup,
                drive_gate,
                ..
            }) => (cleanup.take(), drive_gate.take()),
            #[cfg(not(feature = "beam"))]
            ResidentExecutionViewMut::PendingSpawn(PendingPlan::RustHost {
                cleanup,
                drive_gate,
                ..
            })
            | ResidentExecutionViewMut::PendingSpawn(PendingPlan::Fiber {
                cleanup,
                drive_gate,
                ..
            }) => (cleanup.take(), drive_gate.take()),
            _ => (None, None),
        };
        if startup_cleanup.is_some() {
            debug_assert_eq!(process.status, ProcessStatus::Created);
        }
        if let Some(gate) = startup_drive_gate {
            startup_cleanup
                .as_ref()
                .expect("a pending startup gate retains its exact cleanup ticket")
                .bind_drive_gate(gate);
        }
        dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Processes, || {
            ResidentBodyOwner(Box::new([Self {
                contents: Some(ResidentBodyContents {
                    #[cfg(test)]
                    terminal_status_drop_probe: None,
                    #[cfg(test)]
                    drop_probe: None,
                    execution,
                    startup_cleanup,
                    slot_requests: dreamvm_process::ResidentSlotRequests::new(),
                    required_inbox_prefix: RequiredInboxPrefix::Idle,

                    pending_owner_exit: None,

                    pending_service: None,
                    pending_gc: None,
                    #[cfg(feature = "beam")]
                    pending_relationship_trace: None,

                    deferred_owner_exit: None,
                    process,

                    heap,
                }),
            }]))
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
    body: Option<ResidentBodyOwner>,
    membership: Membership,
    slot_generation: SlotGeneration,
    migration_arrival_pending: bool,
    closing_parked: bool,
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
            migration_arrival_pending: false,
            closing_parked: false,
        }
    }

    fn assert_gc_field_contract(&self) {
        let Self {
            key,
            directory_generation,
            route_epoch,
            resident_generation,
            body,
            membership,
            slot_generation,
            migration_arrival_pending,
            closing_parked,
        } = self;
        let _: &ResidentKey = key;
        let _: &Option<DirectoryGeneration> = directory_generation;
        let _: &Option<RouteEpoch> = route_epoch;
        let _: &ResidentGeneration = resident_generation;
        let _: &Option<ResidentBodyOwner> = body;
        let _: &Membership = membership;
        let _: &SlotGeneration = slot_generation;
        let _: &bool = migration_arrival_pending;
        let _: &bool = closing_parked;
        let _: fn(&ResidentBody) = ResidentBody::assert_gc_field_contract;
        let _: fn(&Membership) = Membership::assert_gc_field_contract;
    }
}

#[derive(Debug)]
pub(crate) enum ResidentSeatError {
    ForeignPid,
    ProcessIdentity,
    StaleDirectory,
    #[cfg(any(feature = "beam", test))]
    Route(
        #[allow(dead_code, reason = "retain the route rejection in diagnostics")] PidMigrationError,
    ),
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
    #[cfg(all(test, feature = "beam", feature = "test-observability"))]
    Close,
}

#[cfg(feature = "beam")]
pub(crate) struct ResidentBodyTransferRootParts<'roots> {
    pub(crate) task: Option<&'roots mut Task>,
    pub(crate) process: &'roots mut Process,
    pub(crate) pending_gc: &'roots mut Option<crate::run_loop::GcRetrySeat>,
    pub(crate) pending_owner_exit:
        &'roots mut Option<crate::process_kernel::PendingSelectedResidentTerminal>,
    pub(crate) deferred_owner_exit:
        &'roots mut Option<crate::process_kernel::PreparedSelectedResidentTerminal>,
    pub(crate) pending_relationship_trace:
        &'roots mut Option<crate::process_kernel::PreparedSelectedRelationshipTrace>,
    pub(crate) store: ResidentBodyTransferStoreRootAuthority<'roots>,
}

#[cfg(feature = "beam")]
pub(crate) enum ResidentBodyTransferStoreRootAuthority<'roots> {
    Running(BeamResidentStoreRootAuthority<'roots>),
    Pending(TasklessResidentStoreRootAuthority<'roots>),
}

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "cold forward preparation retains original Task storage inline before withdrawal"
)]
pub(crate) enum ResidentBodyExecutionForward {
    ActiveTask(crate::task::TaskOwnerTransferStorage),
    PendingBeam,
}

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "source rollback retains preadmitted original Task storage inline for allocation-free restoration"
)]
pub(crate) enum ResidentBodyExecutionInverse {
    ActiveTask {
        outer: Vec<Task>,
        task: crate::task::TaskOwnerRollbackStorage,
    },
    PendingBeam(PreparedPendingPlanStorage),
}

#[cfg(feature = "beam")]
enum ResidentBodyExecutionSeatStorage {
    ActiveTask(Vec<Task>),
    PendingBeam(PreparedPendingPlanStorage),
}

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "cold flight retains the complete original Task inline without allocating after withdrawal"
)]
pub(crate) enum ResidentBodyExecutionTransfer {
    ActiveTask(crate::task::TaskOwnerTransfer),
    PendingBeam(SpawnIntent, Option<PendingBeamSeqTrace>),
}

#[cfg(feature = "beam")]
pub(crate) struct ResidentBodyOwnerTransferStorage {
    address: ResidentAddress,
    task: ResidentBodyExecutionForward,
    gc: Option<crate::run_loop::GcRetrySeatForward>,
    process: dreamvm_process::ProcessOwnerTransferStorage,
    terminals: crate::process_kernel::ResidentBodyTerminalsForward,
}

#[cfg(feature = "beam")]
pub(crate) struct ResidentBodyOwnerRollbackStorage {
    body: ResidentBodyOwner,
    task: ResidentBodyExecutionInverse,
    gc: Option<crate::run_loop::GcRetrySeatInverse>,
    process: dreamvm_process::ProcessOwnerRollbackStorage,
    terminals: crate::process_kernel::ResidentBodyTerminalsInverse,
}

#[cfg(feature = "beam")]
pub(crate) struct ResidentBodyOwnerOriginalMetadata {
    #[cfg(test)]
    terminal_status_drop_probe: Option<Arc<std::sync::atomic::AtomicBool>>,
    #[cfg(test)]
    drop_probe: Option<ResidentDropProbe>,
    startup_cleanup: Option<ExactChildCleanup>,
    slot_requests: dreamvm_process::ResidentSlotRequests,
    required_inbox_prefix: RequiredInboxPrefix,
    pending_owner_exit: Option<crate::process_kernel::PendingSelectedResidentTerminal>,
    pending_service: Option<PendingResidentServiceRetry>,
    pending_gc: Option<crate::run_loop::GcRetrySeat>,
    pending_relationship_trace: Option<crate::process_kernel::PreparedSelectedRelationshipTrace>,
    deferred_owner_exit: Option<crate::process_kernel::PreparedSelectedResidentTerminal>,
    process: Process,
}

#[cfg(feature = "beam")]
pub(crate) struct ResidentBodyOwnerMetadata {
    #[cfg(test)]
    terminal_status_drop_probe: Option<Arc<std::sync::atomic::AtomicBool>>,
    #[cfg(test)]
    drop_probe: Option<ResidentDropProbe>,
    startup_cleanup: Option<ExactChildCleanup>,
    slot_requests: dreamvm_process::ResidentSlotRequests,
    required_inbox_prefix: RequiredInboxPrefix,
    pending_service: Option<PendingResidentServiceRetry>,
    pending_gc: Option<crate::run_loop::GcRetrySeatFlight>,
    pending_relationship_trace: Option<crate::process_kernel::PreparedSelectedRelationshipTrace>,
    terminals: crate::process_kernel::ResidentBodyTerminalsFlight,
    process: dreamvm_process::ProcessOwnerTransfer,
}

#[cfg(feature = "beam")]
const _: () = assert!(
    std::mem::size_of::<ResidentBodyOwnerMetadata>()
        <= 512 + std::mem::size_of::<dreamvm_process::ProcessOwnerTransfer>()
);

#[cfg(feature = "beam")]
impl ResidentBodyOwnerOriginalMetadata {
    fn into_contents(
        self,
        execution: ResidentExecution,
        heap: ProcessHeap,
    ) -> ResidentBodyContents {
        let Self {
            #[cfg(test)]
            terminal_status_drop_probe,
            #[cfg(test)]
            drop_probe,
            startup_cleanup,
            slot_requests,
            required_inbox_prefix,
            pending_owner_exit,
            pending_service,
            pending_gc,
            pending_relationship_trace,
            deferred_owner_exit,
            process,
        } = self;
        ResidentBodyContents {
            #[cfg(test)]
            terminal_status_drop_probe,
            #[cfg(test)]
            drop_probe,
            execution,
            startup_cleanup,
            slot_requests,
            required_inbox_prefix,
            pending_owner_exit,
            pending_service,
            pending_gc,
            pending_relationship_trace,
            deferred_owner_exit,
            process,
            heap,
        }
    }
}

#[cfg(feature = "beam")]
impl ResidentBodyOwnerOriginalMetadata {
    fn into_owner_transfer(
        self,
        storage: crate::process_kernel::ResidentBodyTerminalsForward,
        gc_storage: Option<crate::run_loop::GcRetrySeatForward>,
        process_storage: dreamvm_process::ProcessOwnerTransferStorage,
    ) -> (
        ResidentBodyOwnerMetadata,
        crate::process_kernel::ResidentBodyTerminalsInverse,
        Option<crate::run_loop::GcRetrySeatInverse>,
        dreamvm_process::ProcessOwnerRollbackStorage,
    ) {
        let Self {
            #[cfg(test)]
            terminal_status_drop_probe,
            #[cfg(test)]
            drop_probe,
            startup_cleanup,
            slot_requests,
            required_inbox_prefix,
            pending_owner_exit,
            pending_service,
            pending_gc,
            pending_relationship_trace,
            deferred_owner_exit,
            process,
        } = self;
        let (terminals, inverse) = crate::process_kernel::into_resident_body_terminal_transfer(
            pending_owner_exit,
            deferred_owner_exit,
            storage,
        );
        let (pending_gc, gc_inverse) = match (pending_gc, gc_storage) {
            (Some(original), Some(forward)) => {
                let (flight, inverse) = forward.withdraw(original);
                (Some(flight), Some(inverse))
            }
            (None, None) => (None, None),
            _ => panic!("resident GC purpose and transfer storage must match"),
        };
        let (process, process_inverse) = process.into_prepared_owner_transfer(process_storage);
        (
            ResidentBodyOwnerMetadata {
                #[cfg(test)]
                terminal_status_drop_probe,
                #[cfg(test)]
                drop_probe,
                startup_cleanup,
                slot_requests,
                required_inbox_prefix,
                pending_service,
                pending_gc,
                pending_relationship_trace,
                process,
                terminals,
            },
            inverse,
            gc_inverse,
            process_inverse,
        )
    }
}
#[cfg(feature = "beam")]
impl ResidentBodyOwnerMetadata {
    fn into_original(
        self,
        storage: crate::process_kernel::ResidentBodyTerminalsInverse,
        gc_storage: Option<crate::run_loop::GcRetrySeatInverse>,
        process_storage: dreamvm_process::ProcessOwnerRollbackStorage,
    ) -> ResidentBodyOwnerOriginalMetadata {
        let Self {
            #[cfg(test)]
            terminal_status_drop_probe,
            #[cfg(test)]
            drop_probe,
            startup_cleanup,
            slot_requests,
            required_inbox_prefix,
            pending_service,
            pending_gc,
            pending_relationship_trace,
            process,
            terminals,
        } = self;
        let (pending_owner_exit, deferred_owner_exit) =
            terminals.into_prepared_owner_restore(storage);
        let pending_gc = match (pending_gc, gc_storage) {
            (Some(flight), Some(inverse)) => Some(flight.restore(inverse)),
            (None, None) => None,
            _ => panic!("resident GC purpose and restore storage must match"),
        };
        let process = process.into_prepared_owner_restore(process_storage);
        ResidentBodyOwnerOriginalMetadata {
            #[cfg(test)]
            terminal_status_drop_probe,
            #[cfg(test)]
            drop_probe,
            startup_cleanup,
            slot_requests,
            required_inbox_prefix,
            pending_owner_exit,
            pending_service,
            pending_gc,
            pending_relationship_trace,
            deferred_owner_exit,
            process,
        }
    }
}

#[cfg(feature = "beam")]
pub(crate) struct ResidentBodyOwnerTransfer {
    task: ResidentBodyExecutionTransfer,
    metadata: ResidentBodyOwnerMetadata,
    heap: dreamvm_gc::ProcessHeapOwnerTransfer,
}

#[cfg(feature = "beam")]
pub(crate) enum ResidentBodyOwnerPreparationRefusal<InventoryError> {
    Seat(ResidentSeatError),
    Task(dreamvm_term::RegionSetSemanticWorkspaceTransferRejection),
    Heap(dreamvm_gc::ProcessHeapOwnerTransferFailure<InventoryError>),
}

#[cfg(feature = "beam")]
pub(crate) enum ResidentBodyOwnerRestoreError {
    Allocation,
    Seat(ResidentSeatError),
    Heap(dreamvm_gc::ProcessHeapOwnerTransferFailure<core::convert::Infallible>),
    Task(dreamvm_interp::ProcessImplOwnerRestoreRejection),
    Holder(dreamvm_term::RegionSetSemanticWorkspaceTransferRejection),
}

#[cfg(feature = "beam")]
impl<InventoryError: core::fmt::Debug> core::fmt::Debug
    for ResidentBodyOwnerPreparationRefusal<InventoryError>
{
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Seat(reason) => formatter.debug_tuple("Seat").field(reason).finish(),
            Self::Task(reason) => formatter.debug_tuple("Task").field(reason).finish(),
            Self::Heap(reason) => formatter.debug_tuple("Heap").field(reason).finish(),
        }
    }
}

#[cfg(feature = "beam")]
impl core::fmt::Debug for ResidentBodyOwnerRestoreError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Allocation => formatter.write_str("Allocation"),
            Self::Seat(reason) => formatter.debug_tuple("Seat").field(reason).finish(),
            Self::Heap(reason) => formatter.debug_tuple("Heap").field(reason).finish(),
            Self::Task(reason) => formatter.debug_tuple("Task").field(reason).finish(),
            Self::Holder(reason) => formatter.debug_tuple("Holder").field(reason).finish(),
        }
    }
}

// Even an unexpected exact-join undo refusal retains the original receipt,
// heap and all holders. It offers no execution or collection projection.
#[cfg(feature = "beam")]
pub(crate) struct ResidentBodyOwnerInstallationRefusal {
    task: ResidentBodyExecutionTransfer,
    metadata: ResidentBodyOwnerMetadata,
    heap: ProcessHeap,
    receipt: dreamvm_gc::ProcessHeapOwnerInstallReceipt,
}

#[cfg(feature = "beam")]
pub(crate) enum ResidentBodyOwnerRefusedCustody {
    Transfer(ResidentBodyOwnerTransfer),
    Installed {
        undo_error: dreamvm_gc::ProcessHeapOwnerTransferFailure<core::convert::Infallible>,
        original: ResidentBodyOwnerInstallationRefusal,
    },
}

#[cfg(feature = "beam")]
impl ResidentBodyOwnerInstallationRefusal {
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete move-only owner and original allocation-free inverse"
    )]
    fn undo(
        self,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<ResidentBodyOwnerTransfer, (ResidentBodyOwnerRestoreError, Self)> {
        let Self {
            task,
            metadata,
            heap,
            receipt,
        } = self;
        match receipt.undo_install(heap, lease) {
            Ok(heap) => Ok(ResidentBodyOwnerTransfer {
                task,
                metadata,
                heap,
            }),
            Err((error, heap, receipt)) => Err((
                ResidentBodyOwnerRestoreError::Heap(error),
                Self {
                    task,
                    metadata,
                    heap,
                    receipt,
                },
            )),
        }
    }
}

#[cfg(feature = "beam")]
impl ResidentBodyOwnerRefusedCustody {
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete move-only owner and original allocation-free inverse"
    )]
    pub(crate) fn into_original_transfer(
        self,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<ResidentBodyOwnerTransfer, (ResidentBodyOwnerRestoreError, Self)> {
        match self {
            Self::Transfer(transfer) => Ok(transfer),
            Self::Installed {
                original,
                undo_error,
            } => original.undo(lease).map_err(|(error, original)| {
                // The repeated refusal returns the exact installation join.
                (
                    error,
                    Self::Installed {
                        undo_error,
                        original,
                    },
                )
            }),
        }
    }
}

#[cfg(feature = "beam")]
impl ResidentBodyOwnerTransfer {
    pub(crate) fn generation_claim_mut(&mut self) -> &mut ResidentGenerationClaim {
        self.metadata
            .process
            .generation_claim_mut()
            .expect("a published owner flight carries its generation")
    }

    fn retained_task_refusal(
        task: ResidentBodyExecutionTransfer,
        metadata: ResidentBodyOwnerMetadata,
        heap: ProcessHeap,
        receipt: dreamvm_gc::ProcessHeapOwnerInstallReceipt,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> ResidentBodyOwnerRefusedCustody {
        match (ResidentBodyOwnerInstallationRefusal {
            task,
            metadata,
            heap,
            receipt,
        })
        .undo(lease)
        {
            Ok(transfer) => ResidentBodyOwnerRefusedCustody::Transfer(transfer),
            Err((ResidentBodyOwnerRestoreError::Heap(undo_error), original)) => {
                ResidentBodyOwnerRefusedCustody::Installed {
                    undo_error,
                    original,
                }
            }
            Err(_) => unreachable!("exact heap undo reports only a heap refusal"),
        }
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete move-only owner and original allocation-free inverse"
    )]
    pub(crate) fn restore_owner_transfer(
        self,
        lease: &dreamvm_term::SchedulerTermLease,
        target: &mut PreparedMigrationResidentSeat<'_>,
        origin: &ResidentMigrationPendingOrigin,
    ) -> Result<
        ResidentBodyOwner,
        (
            ResidentBodyOwnerRestoreError,
            ResidentBodyOwnerRefusedCustody,
        ),
    > {
        let replacements = match self.prepare_pending_rebindings(target, origin) {
            Ok(replacements) => replacements,
            Err(error) => {
                return Err((
                    ResidentBodyOwnerRestoreError::Seat(error),
                    ResidentBodyOwnerRefusedCustody::Transfer(self),
                ));
            }
        };
        let mut body = match ResidentBodyOwner::try_empty() {
            Ok(body) => body,
            Err(_) => {
                return Err((
                    ResidentBodyOwnerRestoreError::Allocation,
                    ResidentBodyOwnerRefusedCustody::Transfer(self),
                ));
            }
        };
        // Reserve the exact destination execution seat before installing the heap.
        let execution_storage = match &self.task {
            ResidentBodyExecutionTransfer::ActiveTask(_) => {
                let mut outer = Vec::new();
                if outer.try_reserve_exact(1).is_err() || outer.capacity() != 1 {
                    return Err((
                        ResidentBodyOwnerRestoreError::Allocation,
                        ResidentBodyOwnerRefusedCustody::Transfer(self),
                    ));
                }
                ResidentBodyExecutionSeatStorage::ActiveTask(outer)
            }
            ResidentBodyExecutionTransfer::PendingBeam(..) => {
                let pending = match PreparedPendingPlanStorage::try_new() {
                    Ok(pending) => pending,
                    Err(_) => {
                        return Err((
                            ResidentBodyOwnerRestoreError::Allocation,
                            ResidentBodyOwnerRefusedCustody::Transfer(self),
                        ));
                    }
                };
                ResidentBodyExecutionSeatStorage::PendingBeam(pending)
            }
        };
        let Self {
            task,
            metadata,
            heap,
        } = self;
        let (mut heap, receipt) = match heap.install(lease) {
            Ok(installed) => installed,
            Err((error, heap)) => {
                return Err((
                    ResidentBodyOwnerRestoreError::Heap(error),
                    ResidentBodyOwnerRefusedCustody::Transfer(Self {
                        task,
                        metadata,
                        heap,
                    }),
                ));
            }
        };
        let terminal_storage = match heap.with_term_scope(|mut scope| {
            metadata
                .terminals
                .prepare_owner_restore_storage(&mut scope, lease)
        }) {
            Ok(storage) => storage,
            Err(error) => {
                return Err((
                    ResidentBodyOwnerRestoreError::Holder(error),
                    Self::retained_task_refusal(task, metadata, heap, receipt, lease),
                ));
            }
        };
        let process_storage = match heap.with_term_scope(|mut scope| {
            metadata
                .process
                .prepare_owner_restore_storage(&mut scope, lease)
        }) {
            Ok(storage) => storage,
            Err(error) => {
                return Err((
                    ResidentBodyOwnerRestoreError::Holder(error),
                    Self::retained_task_refusal(task, metadata, heap, receipt, lease),
                ));
            }
        };
        let gc_storage = match heap.with_term_scope(|mut scope| {
            metadata
                .pending_gc
                .as_ref()
                .map(|flight| flight.prepare_restore(&mut scope, lease))
                .transpose()
        }) {
            Ok(storage) => storage,
            Err(error) => {
                return Err((
                    ResidentBodyOwnerRestoreError::Holder(error),
                    Self::retained_task_refusal(task, metadata, heap, receipt, lease),
                ));
            }
        };
        let mut execution = match (task, execution_storage) {
            (
                ResidentBodyExecutionTransfer::ActiveTask(task),
                ResidentBodyExecutionSeatStorage::ActiveTask(outer),
            ) => {
                let task = match heap.with_term_scope(|mut scope| {
                    task.restore_owner_transfer(&mut scope, lease, receipt)
                }) {
                    Ok(task) => task,
                    Err((error, task, receipt)) => {
                        return Err((
                            ResidentBodyOwnerRestoreError::Task(error),
                            Self::retained_task_refusal(
                                ResidentBodyExecutionTransfer::ActiveTask(task),
                                metadata,
                                heap,
                                receipt,
                                lease,
                            ),
                        ));
                    }
                };
                ResidentExecution::Active(ActiveExecution::Beam(BeamTaskOwner::refill(outer, task)))
            }
            (
                ResidentBodyExecutionTransfer::PendingBeam(intent, trace),
                ResidentBodyExecutionSeatStorage::PendingBeam(pending),
            ) => {
                if let Err(error) = heap.with_term_scope(|scope| receipt.validate(&scope, lease)) {
                    return Err((
                        ResidentBodyOwnerRestoreError::Heap(error),
                        Self::retained_task_refusal(
                            ResidentBodyExecutionTransfer::PendingBeam(intent, trace),
                            metadata,
                            heap,
                            receipt,
                            lease,
                        ),
                    ));
                }
                // All Process and terminal holders are prequalified above. The
                // pending plan has no interpreter state to rebind or activate.
                drop(receipt);
                ResidentExecution::PendingSpawn(pending.install(PendingPlan::Beam(intent, trace)))
            }
            _ => unreachable!("destination storage matches the inert execution kind"),
        };
        let mut metadata = metadata.into_original(terminal_storage, gc_storage, process_storage);
        let mut replacements = replacements.into_iter();
        let mut apply = |ticket: &mut PreparedPendingResident| {
            let (original, replacement) = replacements
                .next()
                .expect("every original pending reservation was preadmitted");
            assert_eq!(ticket.address, original.address);
            assert!(ticket.kind == original.kind && ticket.insert == original.insert);
            if let Some(replacement) = replacement {
                *ticket = replacement;
            }
        };
        if let ResidentExecution::Active(ActiveExecution::Beam(task)) = &mut execution {
            task.apply_pending_reservations(&mut apply);
            task.apply_nested_terminal_reservations(&mut apply);
        }
        crate::process_kernel::apply_body_terminal_pending_reservations(
            &mut metadata.pending_owner_exit,
            &mut metadata.deferred_owner_exit,
            &mut apply,
        );
        assert!(
            replacements.next().is_none(),
            "pending reservation shape survives whole restore"
        );
        body.restore_transfer_contents(metadata.into_contents(execution, heap));
        Ok(body)
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete move-only owner and original allocation-free inverse"
    )]
    pub(crate) fn restore_owner_transfer_to_source(
        self,
        lease: &dreamvm_term::SchedulerTermLease,
        storage: ResidentBodyOwnerRollbackStorage,
    ) -> Result<
        ResidentBodyOwner,
        (
            ResidentBodyOwnerRestoreError,
            ResidentBodyOwnerRefusedCustody,
            ResidentBodyOwnerRollbackStorage,
        ),
    > {
        let Self {
            task,
            metadata,
            heap,
        } = self;
        let (mut heap, receipt) = match heap.install(lease) {
            Ok(installed) => installed,
            Err((error, heap)) => {
                return Err((
                    ResidentBodyOwnerRestoreError::Heap(error),
                    ResidentBodyOwnerRefusedCustody::Transfer(Self {
                        task,
                        metadata,
                        heap,
                    }),
                    storage,
                ));
            }
        };
        if let Err(error) = heap.with_term_scope(|mut scope| {
            metadata
                .terminals
                .validate_owner_restore(&mut scope, lease)?;
            metadata.process.validate_owner_restore(&mut scope, lease)?;
            if let Some(gc) = metadata.pending_gc.as_ref() {
                gc.validate_restore(&mut scope, lease)?;
            }
            Ok(())
        }) {
            return Err((
                ResidentBodyOwnerRestoreError::Holder(error),
                Self::retained_task_refusal(task, metadata, heap, receipt, lease),
                storage,
            ));
        }
        let ResidentBodyOwnerRollbackStorage {
            mut body,
            task: inverse,
            gc: gc_storage,
            process: process_storage,
            terminals: terminal_storage,
        } = storage;
        let execution = match (task, inverse) {
            (
                ResidentBodyExecutionTransfer::ActiveTask(task),
                ResidentBodyExecutionInverse::ActiveTask {
                    outer,
                    task: inverse,
                },
            ) => {
                let task = match heap.with_term_scope(|mut scope| {
                    task.restore_owner_transfer_to_source(&mut scope, lease, receipt, inverse)
                }) {
                    Ok(task) => task,
                    Err((error, task, receipt, inverse)) => {
                        return Err((
                            ResidentBodyOwnerRestoreError::Task(error),
                            Self::retained_task_refusal(
                                ResidentBodyExecutionTransfer::ActiveTask(task),
                                metadata,
                                heap,
                                receipt,
                                lease,
                            ),
                            ResidentBodyOwnerRollbackStorage {
                                body,
                                task: ResidentBodyExecutionInverse::ActiveTask {
                                    outer,
                                    task: inverse,
                                },
                                gc: gc_storage,
                                process: process_storage,
                                terminals: terminal_storage,
                            },
                        ));
                    }
                };
                ResidentExecution::Active(ActiveExecution::Beam(BeamTaskOwner::refill(outer, task)))
            }
            (
                ResidentBodyExecutionTransfer::PendingBeam(intent, trace),
                ResidentBodyExecutionInverse::PendingBeam(pending),
            ) => {
                if let Err(error) = heap.with_term_scope(|scope| receipt.validate(&scope, lease)) {
                    return Err((
                        ResidentBodyOwnerRestoreError::Heap(error),
                        Self::retained_task_refusal(
                            ResidentBodyExecutionTransfer::PendingBeam(intent, trace),
                            metadata,
                            heap,
                            receipt,
                            lease,
                        ),
                        ResidentBodyOwnerRollbackStorage {
                            body,
                            task: ResidentBodyExecutionInverse::PendingBeam(pending),
                            gc: gc_storage,
                            process: process_storage,
                            terminals: terminal_storage,
                        },
                    ));
                }
                drop(receipt);
                ResidentExecution::PendingSpawn(pending.install(PendingPlan::Beam(intent, trace)))
            }
            _ => unreachable!("source inverse retains the original execution kind"),
        };
        body.restore_transfer_contents(
            metadata
                .into_original(terminal_storage, gc_storage, process_storage)
                .into_contents(execution, heap),
        );
        Ok(body)
    }
}

impl ResidentStore {
    /// Exhaustive classification shared by ordinary GC and owner transfer.
    /// This borrows metadata only; it neither visits roots nor scans residents.
    fn assert_detached_gc_field_contract(&self) {
        let ResidentStore {
            accounting,
            runtime_owner,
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

            pending_fiber_apply_cancels,
            limited_residents,
            pending_spawn,
            pending_introspect,
            pending_trap,

            pending_owner_exit,

            pending_service,

            pending_action,
            #[cfg(all(feature = "beam", feature = "test-observability"))]
            wake_observation,
            #[cfg(feature = "test-observability")]
            resident_observation,
            #[cfg(test)]
            dequeue_validation_visits,
            #[cfg(test)]
            fail_next_exit_ingress_prepare,
            #[cfg(all(test, feature = "test-observability"))]
            fail_next_beam_child_publication,
        } = self;
        let _: &Option<dreamvm_alloc::VmAccounting> = accounting;
        let _: &Option<dreamvm_term::VmIdentityRuntimeOwner> = runtime_owner;
        let _: &VmIdentityDomain = identity_domain;
        let _: &Arc<PidDirectory> = directory;
        let _: &usize = home;
        let _: &Option<ThreadId> = home_thread;
        let _: &ResidentIndex = index;
        let _: &Vec<ResidentSlot> = arena;
        let _: &SlotId = free_head;
        let _: &[Lane; 3] = lanes;
        let _: &Arc<CacheAligned<AtomicUsize>> = queued_depth;
        let _: &LeaseGeneration = next_lease_generation;
        let _: &ResidentGeneration = next_resident_generation;
        let _: &Option<RecoveryMarker> = recovery;

        let _: &OwnedBatchQueue<Pid> = pending_fiber_apply_cancels;
        let _: &HashSet<SlotId> = limited_residents;
        let _: &PendingResidentIndex = pending_spawn;
        let _: &PendingResidentIndex = pending_introspect;
        let _: &PendingResidentIndex = pending_trap;

        let _: &PendingResidentIndex = pending_owner_exit;

        let _: &PendingResidentIndex = pending_service;

        let _: &PendingResidentIndex = pending_action;
        #[cfg(all(feature = "beam", feature = "test-observability"))]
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
    }
}

#[cfg(feature = "beam")]
impl ResidentStore {
    /// Preadmit whole Task conversion while the original body remains seated.
    /// The source producer also preadmits every armed timer cancellation before
    /// withdrawing the body; that custody travels in the original Process.
    pub(crate) fn prepare_migration_body_owner_storage(
        &mut self,
        pid: &Pid,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ResidentBodyOwnerTransferStorage,
        ResidentBodyOwnerPreparationRefusal<core::convert::Infallible>,
    > {
        self.require_home()
            .map_err(ResidentBodyOwnerPreparationRefusal::Seat)?;
        let address = self
            .observe(pid)
            .map_err(ResidentBodyOwnerPreparationRefusal::Seat)?
            .ok_or(ResidentBodyOwnerPreparationRefusal::Seat(
                ResidentSeatError::StaleDirectory,
            ))?;
        let body = self.arena[address.slot.index()]
            .body
            .as_mut()
            .expect("a seated migration candidate owns its body");
        let contents = body
            .contents
            .as_mut()
            .expect("a seated migration candidate owns its complete payload");
        if contents.process.scheduler_binding() == Some(self.home + 1) {
            return Err(ResidentBodyOwnerPreparationRefusal::Seat(
                ResidentSeatError::AdmissionMismatch,
            ));
        }
        if !contents.execution.is_migratable_beam() {
            return Err(ResidentBodyOwnerPreparationRefusal::Seat(
                ResidentSeatError::AdmissionMismatch,
            ));
        }
        let (task, terminals, gc, process) = contents
            .heap
            .with_term_scope(|mut scope| {
                let task = match &contents.execution {
                    ResidentExecution::Active(ActiveExecution::Beam(task)) => {
                        ResidentBodyExecutionForward::ActiveTask(
                            task.prepare_owner_transfer_storage(&mut scope, lease)?,
                        )
                    }
                    ResidentExecution::PendingSpawn(plan)
                        if matches!(plan.plan(), PendingPlan::Beam(..)) =>
                    {
                        ResidentBodyExecutionForward::PendingBeam
                    }
                    _ => unreachable!("the original execution was classified before preadmission"),
                };
                let terminals = crate::process_kernel::prepare_resident_body_terminal_transfer(
                    &contents.pending_owner_exit,
                    &contents.deferred_owner_exit,
                    &mut scope,
                    lease,
                )?;
                Ok::<_, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection>((
                    task,
                    terminals,
                    contents
                        .pending_gc
                        .as_ref()
                        .map(|seat| {
                            crate::run_loop::GcRetrySeatForward::prepare(seat, &mut scope, lease)
                        })
                        .transpose()?,
                    contents
                        .process
                        .prepare_owner_transfer_storage(&mut scope, lease)?,
                ))
            })
            .map_err(ResidentBodyOwnerPreparationRefusal::Task)?;
        Ok(ResidentBodyOwnerTransferStorage {
            address,
            task,
            gc,
            process,
            terminals,
        })
    }

    /// Seal the original complete inventory and consume its unique body.
    /// The callback uses actual State/native/terminal authorities and the
    /// existing inventory admission. It may not publish, execute or collect.
    /// Inventory refusal returns the intact original payload and forward storage.
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete move-only owner and original allocation-free inverse"
    )]
    pub(crate) fn prepare_migration_body_owner_transfer<InventoryError>(
        &self,
        source: &ResidentMigrationSource,
        mut body: ResidentBodyOwner,
        storage: ResidentBodyOwnerTransferStorage,
        lease: &dreamvm_term::SchedulerTermLease,
        admit: impl for<'roots, 'scan> FnOnce(
            ResidentBodyTransferRootParts<'roots>,
            &mut dreamvm_gc::ProcessRegionRootAdmission<'scan>,
        ) -> Result<(), InventoryError>,
    ) -> Result<
        (ResidentBodyOwnerTransfer, ResidentBodyOwnerRollbackStorage),
        (
            ResidentBodyOwnerPreparationRefusal<InventoryError>,
            ResidentBodyOwner,
            ResidentBodyOwnerTransferStorage,
        ),
    > {
        let validate = || {
            self.migration_origin(source)?;
            if !body.execution.is_migratable_beam()
                || source.address != storage.address
                || body.process.pid != source.pid
                || body.process.scheduler_binding() != source.binding
                || !matches!(
                    (&body.execution, &storage.task),
                    (
                        ResidentExecution::Active(ActiveExecution::Beam(_)),
                        ResidentBodyExecutionForward::ActiveTask(_)
                    )
                ) && !matches!((&body.execution, &storage.task),
                    (ResidentExecution::PendingSpawn(plan), ResidentBodyExecutionForward::PendingBeam)
                    if matches!(plan.plan(), PendingPlan::Beam(..))
                )
            {
                return Err(ResidentSeatError::AdmissionMismatch);
            }
            Ok(())
        };
        if let Err(error) = validate() {
            return Err((
                ResidentBodyOwnerPreparationRefusal::Seat(error),
                body,
                storage,
            ));
        }
        self.assert_detached_gc_field_contract();
        body.assert_gc_field_contract();
        let ResidentBodyContents {
            #[cfg(test)]
            terminal_status_drop_probe,
            #[cfg(test)]
            drop_probe,
            execution,
            startup_cleanup,
            slot_requests,
            required_inbox_prefix,
            pending_owner_exit,
            pending_service,
            pending_gc,
            pending_relationship_trace,
            deferred_owner_exit,
            process,
            heap,
        } = body.take_transfer_contents();
        let mut execution = execution;
        let mut metadata = ResidentBodyOwnerOriginalMetadata {
            #[cfg(test)]
            terminal_status_drop_probe,
            #[cfg(test)]
            drop_probe,
            startup_cleanup,
            slot_requests,
            required_inbox_prefix,
            pending_owner_exit,
            pending_service,
            pending_gc,
            pending_relationship_trace,
            deferred_owner_exit,
            process,
        };
        let heap = match heap.prepare_owner_transfer(lease, |admission| {
            let store = match &execution {
                ResidentExecution::Active(ActiveExecution::Beam(_)) => {
                    ResidentBodyTransferStoreRootAuthority::Running(
                        BeamResidentStoreRootAuthority {
                            _scope: PhantomData,
                        },
                    )
                }
                ResidentExecution::PendingSpawn(_) => {
                    ResidentBodyTransferStoreRootAuthority::Pending(
                        TasklessResidentStoreRootAuthority {
                            _scope: PhantomData,
                        },
                    )
                }
                _ => unreachable!("only original BEAM executions can transfer"),
            };
            admit(
                ResidentBodyTransferRootParts {
                    task: match &mut execution {
                        ResidentExecution::Active(ActiveExecution::Beam(task)) => {
                            Some(task.as_mut())
                        }
                        ResidentExecution::PendingSpawn(_) => None,
                        _ => unreachable!("only original BEAM executions can transfer"),
                    },
                    process: &mut metadata.process,
                    pending_gc: &mut metadata.pending_gc,
                    pending_owner_exit: &mut metadata.pending_owner_exit,
                    deferred_owner_exit: &mut metadata.deferred_owner_exit,
                    pending_relationship_trace: &mut metadata.pending_relationship_trace,
                    store,
                },
                admission,
            )
        }) {
            Ok(heap) => heap,
            Err((error, heap)) => {
                body.restore_transfer_contents(metadata.into_contents(execution, heap));
                return Err((
                    ResidentBodyOwnerPreparationRefusal::Heap(error),
                    body,
                    storage,
                ));
            }
        };
        let (task, inverse) = match (execution, storage.task) {
            (
                ResidentExecution::Active(ActiveExecution::Beam(task)),
                ResidentBodyExecutionForward::ActiveTask(forward),
            ) => {
                let (task, outer) = task.into_original_storage();
                let (task, inverse) = task.into_prepared_owner_transfer(forward);
                (
                    ResidentBodyExecutionTransfer::ActiveTask(task),
                    ResidentBodyExecutionInverse::ActiveTask {
                        outer,
                        task: inverse,
                    },
                )
            }
            (ResidentExecution::PendingSpawn(plan), ResidentBodyExecutionForward::PendingBeam) => {
                let (plan, inverse) = plan.into_parts();
                let PendingPlan::Beam(intent, trace) = plan else {
                    unreachable!("only original pending BEAM plans can transfer")
                };
                (
                    ResidentBodyExecutionTransfer::PendingBeam(intent, trace),
                    ResidentBodyExecutionInverse::PendingBeam(inverse),
                )
            }
            _ => unreachable!("source preadmission retains its exact execution kind"),
        };
        let (metadata, terminals, gc, process) =
            metadata.into_owner_transfer(storage.terminals, storage.gc, storage.process);
        let transfer = ResidentBodyOwnerTransfer {
            task,
            metadata,
            heap,
        };
        Ok((
            transfer,
            ResidentBodyOwnerRollbackStorage {
                body,
                task: inverse,
                gc,
                process,
                terminals,
            },
        ))
    }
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

/// Original source seat retained while its unique body travels separately.
/// This token owns no heap, roots, execution state or destination authority.
#[cfg(feature = "beam")]
#[must_use = "the original migration seat must restore or commit"]
pub(crate) struct ResidentMigrationSource {
    directory: Arc<PidDirectory>,
    pid: Pid,
    home: usize,
    address: ResidentAddress,
    transfer: LeaseGeneration,
    binding: Option<usize>,
    membership: ResidentMigrationMembership,
    _thread_bound: PhantomData<Rc<()>>,
}

/// Inert provenance for rebinding original pending reservations at a target.
/// Only the actual source Store can mint this after validating its withdrawn
/// seat. It grants no route publication, execution or closing permission.
#[cfg(feature = "beam")]
pub(crate) struct ResidentMigrationPendingOrigin {
    directory: Arc<PidDirectory>,
    pid: Pid,
    address: ResidentAddress,
}

#[cfg(feature = "beam")]
#[derive(Clone, Copy)]
pub(crate) struct ResidentMigrationMembership {
    queued: bool,
    pending: [bool; 6],
}

#[cfg(feature = "beam")]
impl ResidentMigrationMembership {
    const KINDS: [PendingResidentKind; 6] = [
        PendingResidentKind::Spawn,
        PendingResidentKind::Introspect,
        PendingResidentKind::Trap,
        PendingResidentKind::OwnerExit,
        PendingResidentKind::Service,
        PendingResidentKind::Action,
    ];
}

#[cfg(feature = "beam")]
impl ResidentMigrationSource {
    pub(crate) fn membership(&self) -> ResidentMigrationMembership {
        self.membership
    }
}

/// Acknowledgement minted only by installation in the actual destination Store.
#[cfg(feature = "beam")]
pub(crate) struct ResidentMigrationDestinationAck {
    directory: Arc<PidDirectory>,
    pid: Pid,
    home: usize,
    address: ResidentAddress,
}

#[cfg(all(test, feature = "beam"))]
impl ResidentMigrationDestinationAck {
    pub(crate) fn address(&self) -> ResidentAddress {
        self.address
    }
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedMigrationResidentSeat<'store> {
    seat: PreparedResidentSeat<'store>,
    enqueue: Option<EnqueuePlan>,
    membership: ResidentMigrationMembership,
    pid: Pid,
}

#[cfg(feature = "beam")]
impl PreparedMigrationResidentSeat<'_> {
    /// Reserve an original pending ticket against this actual target seat.
    /// The caller retains the unchanged source ticket until installation
    /// succeeds, so refusal and source rollback preserve its original address.
    pub(crate) fn prepare_pending_rebind(
        &mut self,
        origin: &ResidentMigrationPendingOrigin,
        original: PreparedPendingResident,
    ) -> Result<PreparedPendingResident, ResidentSeatError> {
        if !Arc::ptr_eq(&origin.directory, &self.seat.store.directory)
            || origin.pid != self.pid
            || origin.address.directory != self.seat.address.directory
            || origin.address.key != self.seat.address.key
            || original.address != origin.address
        {
            return Err(ResidentSeatError::AdmissionMismatch);
        }
        let already_pending = ResidentMigrationMembership::KINDS
            .into_iter()
            .zip(self.membership.pending)
            .any(|(kind, present)| kind == original.kind && present);
        let insert = !already_pending
            && self
                .seat
                .store
                .pending_index_mut(original.kind)
                .prepare_insert(self.seat.address.slot)?;
        Ok(PreparedPendingResident {
            address: self.seat.address,
            kind: original.kind,
            insert,
        })
    }

    /// Restore and install through the same original target seat and route guard.
    ///
    /// All refusals precede successful whole restoration. Rebound tickets never
    /// escape beside a borrowed seat which a later retry could replace.
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete inert flight and original uncommitted route guard"
    )]
    pub(crate) fn restore_and_install<'route>(
        mut self,
        flight: ResidentBodyOwnerTransfer,
        lease: &dreamvm_term::SchedulerTermLease,
        origin: &ResidentMigrationPendingOrigin,
        activation: dreamvm_process::PreparedPidMigrationActivation<'route>,
    ) -> Result<
        ResidentMigrationArrivalInstallation,
        (
            ResidentBodyOwnerRestoreError,
            ResidentBodyOwnerRefusedCustody,
            dreamvm_process::PreparedPidMigrationActivation<'route>,
        ),
    > {
        let task_matches = match &flight.task {
            ResidentBodyExecutionTransfer::ActiveTask(task) => {
                task.matches_resident_pid(flight.metadata.process.pid())
            }
            ResidentBodyExecutionTransfer::PendingBeam(..) => true,
        };
        if self.pid != *flight.metadata.process.pid()
            || !activation.matches_destination_seat(
                &self.seat.store.directory,
                flight.metadata.process.pid(),
                self.seat.address.directory,
                self.seat.address.route.expect("movement has a route epoch"),
                self.seat.store.home,
            )
            || flight
                .metadata
                .process
                .scheduler_binding()
                .is_some_and(|binding| binding != self.seat.store.home + 1)
            || !task_matches
        {
            return Err((
                ResidentBodyOwnerRestoreError::Seat(ResidentSeatError::AdmissionMismatch),
                ResidentBodyOwnerRefusedCustody::Transfer(flight),
                activation,
            ));
        }
        let body = match flight.restore_owner_transfer(lease, &mut self, origin) {
            Ok(body) => body,
            Err((error, original)) => return Err((error, original, activation)),
        };
        // The complete restore preserves Process identity and binding, and its
        // execution enum restores only the original active Task or pending
        // BEAM plan. Both variants have no external attachment. This same
        // activation remains pinned until the original seat installs below.
        Ok(self.install_restored(body, activation))
    }

    fn install_restored(
        self,
        body: ResidentBodyOwner,
        activation: dreamvm_process::PreparedPidMigrationActivation<'_>,
    ) -> ResidentMigrationArrivalInstallation {
        let directory = Arc::clone(&self.seat.store.directory);
        let home = self.seat.store.home;
        let address = self.seat.address;
        let membership = self.membership;
        let pid = self.pid;
        // This initial enqueue proof admits storage before installation. Its
        // lane position cannot survive an arrival-fence wait; release uses a
        // fresh proof against the then-current queue instead.
        let _initial_enqueue = self.enqueue;
        let binding = body.process.scheduler_binding();
        self.seat.publish_migration_gated(body);
        activation.publish();
        ResidentMigrationArrivalInstallation {
            directory,
            pid,
            home,
            address,
            binding,
            membership,
            _thread_bound: PhantomData,
        }
    }

    #[cfg(test)]
    #[allow(
        clippy::result_large_err,
        reason = "unit-law refusal preserves the original body and route guard"
    )]
    pub(crate) fn publish<'route>(
        self,
        body: ResidentBodyOwner,
        activation: dreamvm_process::PreparedPidMigrationActivation<'route>,
    ) -> Result<
        ResidentMigrationDestinationAck,
        (
            ResidentSeatError,
            Self,
            ResidentBodyOwner,
            dreamvm_process::PreparedPidMigrationActivation<'route>,
        ),
    > {
        if !activation.matches_destination_seat(
            &self.seat.store.directory,
            &body.process.pid,
            self.seat.address.directory,
            self.seat.address.route.expect("movement has a route epoch"),
            self.seat.store.home,
        ) || !body.execution.attachments_match(
            &self.seat.store.identity_domain,
            &self.pid,
            self.seat.address.directory,
        ) || body
            .process
            .scheduler_binding()
            .is_some_and(|binding| binding != self.seat.store.home + 1)
            || !body.execution.is_migratable_beam()
        {
            return Err((ResidentSeatError::AdmissionMismatch, self, body, activation));
        }
        let directory = Arc::clone(&self.seat.store.directory);
        let home = self.seat.store.home;
        let address = self.seat.address;
        for (kind, present) in ResidentMigrationMembership::KINDS
            .into_iter()
            .zip(self.membership.pending)
        {
            if present {
                self.seat
                    .store
                    .pending_index_mut(kind)
                    .insert_prepared(address);
            }
        }
        self.seat.publish_validated(body, self.enqueue);
        activation.publish();
        Ok(ResidentMigrationDestinationAck {
            directory,
            pid: self.pid,
            home,
            address,
        })
    }
}

/// Exact target seat waiting for its original arrival claim to restamp.
/// The complete body stays in the Store and cannot run or service Actions.
#[cfg(feature = "beam")]
#[must_use = "arrival custody must complete before destination acknowledgement"]
pub(crate) struct ResidentMigrationArrivalInstallation {
    directory: Arc<PidDirectory>,
    pid: Pid,
    home: usize,
    address: ResidentAddress,
    binding: Option<usize>,
    membership: ResidentMigrationMembership,
    _thread_bound: PhantomData<Rc<()>>,
}

/// Original source placeholder retained through route restoration and restamp.
#[cfg(feature = "beam")]
#[must_use = "source arrival custody must complete before original membership resumes"]
pub(crate) struct ResidentMigrationArrivalRestoration {
    source: ResidentMigrationSource,
    address: ResidentAddress,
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
/// the matching [`ResidentCloseClaim`]. Ordinary [`RunLease`] acquisition uses
/// the unique generation claim held by the resident body.
pub(crate) struct PreparedClosingResident {
    address: ResidentAddress,
}

/// Prevalidated closing-lease disposition after its claim proof was checked.
pub(crate) struct PreparedClosingLeaseDisposition {
    address: ResidentAddress,
}

#[cfg(any(test, feature = "beam"))]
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

    OwnerExit,

    Service,

    Action,
}

#[derive(Clone, Copy)]
pub(crate) struct PreparedPendingResident {
    address: ResidentAddress,
    kind: PendingResidentKind,
    insert: bool,
}

impl PreparedPendingResident {
    pub(crate) fn address(&self) -> ResidentAddress {
        self.address
    }
}

/// Allocation-complete owner-private preparation for one selected resident
/// transaction.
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
        if self.members.insert(address.slot) {
            self.order.push(address);
        }
    }

    #[cfg(feature = "beam")]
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

    /// Return original drain storage, retaining only canonical migration seats.
    /// Their pending memberships remain discoverable for source rollback.
    fn restore_drained_storage(&mut self, drained: Vec<ResidentAddress>) {
        assert!(
            self.order.is_empty() && self.members.is_empty(),
            "a pending drain restores its allocation before another publication"
        );
        for address in &drained {
            assert!(self.members.insert(address.slot));
        }
        self.order = drained;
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
    pub(crate) fn generation_claim_mut(&mut self) -> &mut ResidentGenerationClaim {
        self.store
            .as_deref_mut()
            .expect("an uncommitted route retains its resident store")
            .resident_body_mut(self.address)
            .process
            .generation_claim_mut()
            .expect("a published resident owns its generation")
    }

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
        // Active native roots may be installed before the Store home thread
        // is claimed. Seat their initial service with the private admission,
        // using the capacity already reserved for every live resident.
        let initial_host_service = matches!(
            execution,
            ResidentExecution::Active(ActiveExecution::RustHost(_))
        );
        let body = {
            let _scope = seat
                .store
                .accounting_scope(dreamvm_alloc::AllocationCategory::Processes);
            ResidentBody::new(process, heap, execution)
        };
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
        if initial_host_service {
            store.resident_body_mut(address).pending_service = Some(PendingResidentServiceRetry {
                kind: PendingResidentServiceKind::General,
                attempt: 0,
                retry_not_before_ms: 0,
            });
            store.pending_service.insert_prepared(address);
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
    /// Publish the PID and attach its unique generation to this private seat
    /// in the same lifecycle admission closure. A refusal rolls the seat back.
    pub(crate) fn try_publish(self, publication: &mut RuntimePidPublication) -> bool {
        let mut resident = Some(self);
        publication.try_publish_with_claim(&mut |claim| {
            let _ = resident
                .take()
                .expect("one private resident commits once")
                .commit(claim);
        }) == Some(true)
    }

    /// Recheck the initial arguments while this exact seat is still private.
    /// No process-owned word exists outside its fresh interpreter at this edge.
    #[cfg(feature = "beam")]
    pub(crate) fn with_private_beam_arguments<R>(
        &mut self,
        run: impl for<'scope> FnOnce(ProcessTermScope<'scope>, &'scope mut Task) -> R,
    ) -> R {
        let body = self
            .store
            .as_deref_mut()
            .expect("a private seat retains its store")
            .resident_body_mut(self.address);
        assert_eq!(body.process.execution_root_counts().total(), 0);
        let ResidentBodyContents {
            heap, execution, ..
        } = body
            .contents
            .as_mut()
            .expect("a private seat owns its body");
        let ResidentExecution::Active(ActiveExecution::Beam(task)) = execution else {
            panic!("private BEAM arguments require the original BEAM task")
        };
        heap.with_term_scope(|scope| run(scope, task))
    }

    /// Bind the existing startup ticket before the private seat becomes public.
    #[cfg(feature = "beam")]
    fn bind_beam_birth_cleanup(&mut self, cleanup: crate::spawn_child::ExactChildCleanup) {
        let store = self
            .store
            .as_deref_mut()
            .expect("private seat retains its store");
        let body = store.resident_body_mut(self.address);
        assert!(matches!(
            body.execution.view(),
            ResidentExecutionView::PendingSpawn(PendingPlan::Beam(_, _))
        ));
        assert!(body.startup_cleanup.is_none());
        body.startup_cleanup = Some(cleanup);
        // The existing FIFO is discovery, not the startup gate. A gated
        // birth must not obstruct unrelated pending BEAM children.
        store.pending_spawn.remove(self.address.slot);
    }

    /// Disarm private rollback after the directory publication succeeds.
    pub(crate) fn commit(mut self, claim: ResidentGenerationClaim) -> ResidentAddress {
        assert_eq!(claim.generation(), self.address.directory);
        assert_eq!(
            claim.route_epoch(),
            self.address.route.unwrap_or(RouteEpoch::INITIAL)
        );
        let store = self
            .store
            .as_deref_mut()
            .expect("a private seat retains its store");
        assert!(claim.matches_resident(
            &store.directory,
            &store.resident_body(self.address).process.pid
        ));
        let body = store.resident_body_mut(self.address);
        body.process.install_generation_claim(claim);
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
        body: ResidentBodyOwner,
        membership: InitialMembership,
    ) -> Result<ResidentAddress, (ResidentSeatError, ResidentBodyOwner)> {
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

    #[cfg(feature = "beam")]
    fn publish_migration_gated(self, body: ResidentBodyOwner) -> ResidentAddress {
        self.publish_with_arrival_gate(body, None, true)
    }

    #[cfg(test)]
    fn publish_validated(
        self,
        body: ResidentBodyOwner,
        enqueue: Option<EnqueuePlan>,
    ) -> ResidentAddress {
        self.publish_with_arrival_gate(body, enqueue, false)
    }

    #[cfg(any(test, feature = "beam"))]
    fn publish_with_arrival_gate(
        self,
        body: ResidentBodyOwner,
        enqueue: Option<EnqueuePlan>,
        migration_arrival_pending: bool,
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
        slot.migration_arrival_pending = migration_arrival_pending;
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
#[repr(align(64))]
pub(crate) struct CacheAligned<T>(pub(crate) T);

impl<T> std::ops::Deref for CacheAligned<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Sibling schedulers may sample this count for VM statistics, but only the
/// Store home mutates lane links or the corresponding counter.
#[derive(Clone)]
#[cfg(any(test, feature = "beam"))]
pub(crate) struct ResidentRunQueueObserver {
    depth: Arc<CacheAligned<AtomicUsize>>,
}

#[cfg(any(test, feature = "beam"))]
impl ResidentRunQueueObserver {
    pub(crate) fn len(&self) -> usize {
        self.depth.load(Ordering::Acquire)
    }
}

/// One scheduler's stable-slot resident and run-membership authority.
pub(crate) struct ResidentStore {
    accounting: Option<dreamvm_alloc::VmAccounting>,
    identity_domain: VmIdentityDomain,
    directory: Arc<PidDirectory>,
    home: usize,
    home_thread: Option<ThreadId>,
    index: ResidentIndex,
    arena: Vec<ResidentSlot>,
    free_head: SlotId,
    lanes: [Lane; 3],
    queued_depth: Arc<CacheAligned<AtomicUsize>>,
    next_lease_generation: LeaseGeneration,
    next_resident_generation: ResidentGeneration,
    recovery: Option<RecoveryMarker>,

    pending_fiber_apply_cancels: OwnedBatchQueue<Pid>,
    limited_residents: HashSet<SlotId>,
    pending_spawn: PendingResidentIndex,
    pending_introspect: PendingResidentIndex,
    pending_trap: PendingResidentIndex,

    pending_owner_exit: PendingResidentIndex,

    pending_service: PendingResidentIndex,

    pending_action: PendingResidentIndex,
    #[cfg(all(feature = "beam", feature = "test-observability"))]
    wake_observation: crate::authority_observation::WakeMembershipCounters,
    #[cfg(feature = "test-observability")]
    resident_observation: dreamvm_process::authority_observation::ResidentLookupCounters,
    #[cfg(test)]
    dequeue_validation_visits: Cell<usize>,
    #[cfg(test)]
    fail_next_exit_ingress_prepare: bool,
    #[cfg(all(test, feature = "test-observability"))]
    fail_next_beam_child_publication: bool,
    // Keep the original VM runtime group alive until this store drops its
    // resident backing. This is ownership, not a cached liveness decision.
    runtime_owner: Option<dreamvm_term::VmIdentityRuntimeOwner>,
}

impl ResidentStore {
    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn prepare_migration_seat(
        &mut self,
        activation: &dreamvm_process::PreparedPidMigrationActivation<'_>,
        body: &ResidentBody,
        membership: ResidentMigrationMembership,
    ) -> Result<PreparedMigrationResidentSeat<'_>, ResidentSeatError> {
        let matches = match &body.execution {
            ResidentExecution::Active(ActiveExecution::Beam(task)) => task.pid == body.process.pid,
            ResidentExecution::PendingSpawn(plan)
                if matches!(plan.plan(), PendingPlan::Beam(..)) =>
            {
                true
            }
            _ => return Err(ResidentSeatError::AdmissionMismatch),
        };
        self.prepare_beam_migration_seat(
            activation,
            &body.process.pid,
            body.process.scheduler_binding(),
            body.process.flags.priority,
            !body.process.pending_work_limits().is_empty(),
            matches,
            membership,
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_migration_flight_seat(
        &mut self,
        activation: &dreamvm_process::PreparedPidMigrationActivation<'_>,
        flight: &ResidentBodyOwnerTransfer,
        membership: ResidentMigrationMembership,
    ) -> Result<PreparedMigrationResidentSeat<'_>, ResidentSeatError> {
        self.prepare_beam_migration_seat(
            activation,
            flight.metadata.process.pid(),
            flight.metadata.process.scheduler_binding(),
            flight.metadata.process.priority(),
            !flight.metadata.process.pending_work_limits().is_empty(),
            match &flight.task {
                ResidentBodyExecutionTransfer::ActiveTask(task) => {
                    task.matches_resident_pid(flight.metadata.process.pid())
                }
                ResidentBodyExecutionTransfer::PendingBeam(..) => true,
            },
            membership,
        )
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "the canonical seat decision validates each original membership and binding fact"
    )]
    fn prepare_beam_migration_seat(
        &mut self,
        activation: &dreamvm_process::PreparedPidMigrationActivation<'_>,
        process_pid: &Pid,
        scheduler_binding: Option<usize>,
        priority: dreamvm_process::ProcessPriority,
        limited: bool,
        original_task_matches: bool,
        membership: ResidentMigrationMembership,
    ) -> Result<PreparedMigrationResidentSeat<'_>, ResidentSeatError> {
        self.require_home()?;
        if !activation.matches_destination_seat(
            &self.directory,
            process_pid,
            activation.generation(),
            activation.epoch(),
            self.home,
        ) || !original_task_matches
            || scheduler_binding.is_some_and(|binding| binding != self.home + 1)
        {
            return Err(ResidentSeatError::AdmissionMismatch);
        }
        let enqueue = if membership.queued {
            Some(self.prevalidate_enqueue(ResidentExecution::priority_value(priority), false)?)
        } else {
            None
        };
        let live_bound = self.index.len().saturating_add(1);
        for (kind, present) in ResidentMigrationMembership::KINDS
            .into_iter()
            .zip(membership.pending)
        {
            if present {
                self.pending_index_mut(kind)
                    .prepare_live_resident_bound(live_bound)?;
            }
        }
        let pid = activation.pid().clone();
        let seat = self.prepare_seat_inner(
            &pid,
            activation.generation(),
            Some(activation.epoch()),
            process_pid,
            limited,
        )?;
        Ok(PreparedMigrationResidentSeat {
            seat,
            enqueue,
            membership,
            pid,
        })
    }

    fn is_migration_address(&self, address: ResidentAddress) -> bool {
        self.arena.get(address.slot.index()).is_some_and(|slot| {
            slot.key == address.key
                && slot.directory_generation == Some(address.directory)
                && slot.resident_generation == address.resident
                && slot.slot_generation == address.slot_generation
                && (slot.migration_arrival_pending || {
                    #[cfg(feature = "beam")]
                    {
                        matches!(slot.membership, Membership::Migrating { .. })
                    }
                    #[cfg(not(feature = "beam"))]
                    {
                        false
                    }
                })
        })
    }

    fn first_local_pending(&self, pending: &PendingResidentIndex) -> Option<ResidentAddress> {
        pending
            .order
            .iter()
            .copied()
            .find(|address| !self.is_migration_address(*address))
    }

    fn rotate_local_pending(&mut self, kind: PendingResidentKind) {
        let index = {
            let pending = match kind {
                PendingResidentKind::Spawn => &self.pending_spawn,
                PendingResidentKind::Introspect => &self.pending_introspect,
                PendingResidentKind::Trap => &self.pending_trap,
                PendingResidentKind::OwnerExit => &self.pending_owner_exit,
                PendingResidentKind::Service => &self.pending_service,
                PendingResidentKind::Action => &self.pending_action,
            };
            pending
                .order
                .iter()
                .position(|address| !self.is_migration_address(*address))
        };
        if let Some(index) = index {
            let pending = self.pending_index_mut(kind);
            pending.order[index..].rotate_left(1);
        }
    }

    /// Observe one original unbound BEAM body in the canonical Store index.
    /// The caller must acquire the original current PID route before withdrawal.
    #[cfg(feature = "beam")]
    pub(crate) fn migration_candidate(&self) -> Result<Option<Pid>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let mut receive_trace_pending = false;
        for slot_id in self.index.values() {
            let slot = &self.arena[slot_id.index()];
            // In-flight bodies are owned by the source migration token, not
            // available for a second withdrawal from the retained index row.
            if slot.migration_arrival_pending {
                return Err(ResidentSeatError::RecoveryPending);
            }
            if matches!(slot.membership, Membership::Migrating { .. }) {
                continue;
            }
            let Some(body) = slot.body.as_ref() else {
                return Err(ResidentSeatError::RecoveryPending);
            };
            if body.process.scheduler_binding().is_some() || !body.execution.is_migratable_beam() {
                continue;
            }
            if body.process.has_selected_receive_trace_holder() {
                // Its original prepared batch belongs to this kernel until
                // receive service commits the event and clears the holder.
                receive_trace_pending = true;
                continue;
            }
            match slot.membership {
                Membership::Parked | Membership::Queued(_) => {
                    return Ok(Some(body.process.pid.clone()));
                }
                _ => return Err(ResidentSeatError::RecoveryPending),
            }
        }
        if receive_trace_pending {
            // An offline home cannot acknowledge evacuation with this original
            // transaction still resident, even when no other body can move.
            Err(ResidentSeatError::RecoveryPending)
        } else {
            Ok(None)
        }
    }

    /// Qualify an original nomination against its exact canonical binding.
    /// Ordinary evacuation continues to discover only unbound residents.
    #[cfg(feature = "beam")]
    pub(crate) fn binding_migration_destination(
        &self,
        pid: &Pid,
    ) -> Result<Option<usize>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let Some(address) = self.live_observation_address(pid)? else {
            return Ok(None);
        };
        let slot = &self.arena[address.slot.index()];
        if slot.migration_arrival_pending || matches!(slot.membership, Membership::Migrating { .. })
        {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::RecoveryPending)?;
        if let Some(binding) = body.process.scheduler_binding()
            && binding != self.home + 1
            && body.execution.is_migratable_beam()
            && matches!(slot.membership, Membership::Parked | Membership::Queued(_))
        {
            if body.process.has_selected_receive_trace_holder() {
                // Refusal retains the original binding nomination for retry.
                return Err(ResidentSeatError::RecoveryPending);
            }
            return Ok(Some(binding - 1));
        }
        Ok(None)
    }

    /// Withdraw one unbound or explicitly rebinding body while retaining its canonical linked seat.
    /// Arrival fencing and whole-body transfer qualification precede transport.
    #[cfg(feature = "beam")]
    pub(crate) fn withdraw_migration(
        &mut self,
        pid: &Pid,
    ) -> Result<(ResidentMigrationSource, ResidentBodyOwner), ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let address = self
            .observe(pid)?
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let slot = &self.arena[address.slot.index()];
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if body.process.scheduler_binding() == Some(self.home + 1)
            || !body.execution.is_migratable_beam()
        {
            return Err(ResidentSeatError::AdmissionMismatch);
        }
        if body.process.has_selected_receive_trace_holder() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let origin = match slot.membership {
            Membership::Parked => LeaseOrigin::Parked,
            Membership::Queued(gap) => {
                self.prevalidate_gap(address.slot, gap)?;
                LeaseOrigin::Queued(gap)
            }
            _ => return Err(ResidentSeatError::StaleDirectory),
        };
        let transfer = self.next_lease_generation;
        let next = LeaseGeneration(
            transfer
                .0
                .checked_add(1)
                .ok_or(ResidentSeatError::LeaseGenerationExhausted)?,
        );
        let source = ResidentMigrationSource {
            directory: Arc::clone(&self.directory),
            pid: pid.clone(),
            home: self.home,
            address,
            transfer,
            binding: body.process.scheduler_binding(),
            membership: ResidentMigrationMembership {
                queued: matches!(origin, LeaseOrigin::Queued(_)),
                pending: ResidentMigrationMembership::KINDS
                    .map(|kind| self.pending_index(kind).members.contains(&address.slot)),
            },
            _thread_bound: PhantomData,
        };
        let body = self.arena[address.slot.index()]
            .body
            .take()
            .expect("the original migration seat owns its unique body");
        self.arena[address.slot.index()].membership = Membership::Migrating { transfer, origin };
        if matches!(origin, LeaseOrigin::Queued(_)) {
            let previous = self.queued_depth.fetch_sub(1, Ordering::Release);
            assert!(previous > 0, "a migration withdraws one runnable owner");
        }
        self.next_lease_generation = next;
        Ok((source, body))
    }

    #[cfg(feature = "beam")]
    fn migration_origin(
        &self,
        source: &ResidentMigrationSource,
    ) -> Result<LeaseOrigin, ResidentSeatError> {
        self.require_home()?;
        if source.home != self.home || !Arc::ptr_eq(&source.directory, &self.directory) {
            return Err(ResidentSeatError::WrongHome);
        }
        let slot = self
            .arena
            .get(source.address.slot.index())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if self.index.get(&source.address.key) != Some(&source.address.slot)
            || slot.key != source.address.key
            || slot.directory_generation != Some(source.address.directory)
            || slot.route_epoch != source.address.route
            || slot.resident_generation != source.address.resident
            || slot.slot_generation != source.address.slot_generation
            || slot.body.is_some()
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let Membership::Migrating { transfer, origin } = slot.membership else {
            return Err(ResidentSeatError::StaleDirectory);
        };
        if transfer != source.transfer {
            return Err(ResidentSeatError::StaleDirectory);
        }
        if let LeaseOrigin::Queued(gap) = origin {
            self.prevalidate_gap(source.address.slot, gap)?;
        }
        Ok(origin)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_migration_pending_origin(
        &self,
        source: &ResidentMigrationSource,
    ) -> Result<ResidentMigrationPendingOrigin, ResidentSeatError> {
        self.migration_origin(source)?;
        Ok(ResidentMigrationPendingOrigin {
            directory: Arc::clone(&self.directory),
            pid: source.pid.clone(),
            address: source.address,
        })
    }

    /// Reseat the original complete body at its evolving source queue position.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains original seat and unique body"
    )]
    pub(crate) fn restore_migration_gated(
        &mut self,
        source: ResidentMigrationSource,
        body: ResidentBodyOwner,
        restoration: &dreamvm_process::PreparedPidMigrationRestoration<'_>,
    ) -> Result<
        ResidentMigrationArrivalRestoration,
        (
            ResidentSeatError,
            ResidentMigrationSource,
            ResidentBodyOwner,
        ),
    > {
        let validate = || {
            let origin = self.migration_origin(&source)?;
            if body.process.pid != source.pid || body.process.scheduler_binding() != source.binding
            {
                return Err(ResidentSeatError::ProcessIdentity);
            }
            let epoch = Some(restoration.epoch());
            if !restoration.matches_source_seat(
                &self.directory,
                &source.pid,
                source.address.directory,
                restoration.epoch(),
                self.home,
            ) || !body.execution.attachments_match(
                &self.identity_domain,
                &source.pid,
                source.address.directory,
            ) {
                return Err(ResidentSeatError::StaleDirectory);
            }
            Ok((origin, epoch))
        };
        let (origin, epoch) = match validate() {
            Ok(validated) => validated,
            Err(error) => return Err((error, source, body)),
        };
        // Preserve the original Migrating membership until the original
        // arrival fence is consumed. Linked neighbors may still evolve its gap.
        let mut address = source.address;
        address.route = epoch;
        let slot = &mut self.arena[address.slot.index()];
        slot.body = Some(body);
        slot.route_epoch = epoch;
        slot.migration_arrival_pending = true;
        let _ = origin;
        Ok(ResidentMigrationArrivalRestoration { source, address })
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains original seat and unique body"
    )]
    #[cfg(test)]
    pub(crate) fn restore_migration(
        &mut self,
        source: ResidentMigrationSource,
        body: ResidentBodyOwner,
        restoration: &dreamvm_process::PreparedPidMigrationRestoration<'_>,
    ) -> Result<
        ResidentAddress,
        (
            ResidentSeatError,
            ResidentMigrationSource,
            ResidentBodyOwner,
        ),
    > {
        let validate = || {
            let origin = self.migration_origin(&source)?;
            if body.process.pid != source.pid || body.process.scheduler_binding() != source.binding
            {
                return Err(ResidentSeatError::ProcessIdentity);
            }
            let epoch = Some(restoration.epoch());
            if !restoration.matches_source_seat(
                &self.directory,
                &source.pid,
                source.address.directory,
                restoration.epoch(),
                self.home,
            ) || !body.execution.attachments_match(
                &self.identity_domain,
                &source.pid,
                source.address.directory,
            ) {
                return Err(ResidentSeatError::StaleDirectory);
            }
            Ok((origin, epoch))
        };
        let (origin, epoch) = match validate() {
            Ok(validated) => validated,
            Err(error) => return Err((error, source, body)),
        };
        let address = ResidentAddress {
            route: epoch,
            ..source.address
        };
        self.reseat_migration_body(source, body, origin, epoch);
        Ok(address)
    }

    /// Restore source custody when the directory refused before entering Moving.
    /// This publishes no route and accepts only the unchanged original observation.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original seat and complete body"
    )]
    pub(crate) fn abort_prepared_migration(
        &mut self,
        source: ResidentMigrationSource,
        body: ResidentBodyOwner,
    ) -> Result<
        (),
        (
            ResidentSeatError,
            ResidentMigrationSource,
            ResidentBodyOwner,
        ),
    > {
        let validate = || {
            let origin = self.migration_origin(&source)?;
            if body.process.pid != source.pid || body.process.scheduler_binding() != source.binding
            {
                return Err(ResidentSeatError::ProcessIdentity);
            }
            let claim = body
                .process
                .generation_claim()
                .ok_or(ResidentSeatError::StaleDirectory)?;
            if !claim.matches_resident(&self.directory, &source.pid)
                || claim.generation() != source.address.directory
                || Some(claim.route_epoch()) != source.address.route
                || claim.home() != Some(self.home)
                || !body.execution.attachments_match(
                    &self.identity_domain,
                    &source.pid,
                    source.address.directory,
                )
            {
                return Err(ResidentSeatError::StaleDirectory);
            }
            Ok(origin)
        };
        let origin = match validate() {
            Ok(origin) => origin,
            Err(error) => return Err((error, source, body)),
        };
        let epoch = source.address.route;
        self.reseat_migration_body(source, body, origin, epoch);
        Ok(())
    }

    #[cfg(feature = "beam")]
    fn reseat_migration_body(
        &mut self,
        source: ResidentMigrationSource,
        body: ResidentBodyOwner,
        origin: LeaseOrigin,
        epoch: Option<RouteEpoch>,
    ) {
        let slot = &mut self.arena[source.address.slot.index()];
        slot.body = Some(body);
        slot.migration_arrival_pending = false;
        slot.route_epoch = epoch;
        slot.membership = match origin {
            LeaseOrigin::Parked => Membership::Parked,
            LeaseOrigin::Queued(gap) => Membership::Queued(gap),
        };
        if matches!(origin, LeaseOrigin::Queued(_)) {
            self.queued_depth.fetch_add(1, Ordering::Release);
        }
        for pending in [
            &mut self.pending_spawn,
            &mut self.pending_introspect,
            &mut self.pending_trap,
            &mut self.pending_owner_exit,
            &mut self.pending_service,
            &mut self.pending_action,
        ] {
            if let Some(address) = pending
                .order
                .iter_mut()
                .find(|a| a.slot == source.address.slot)
            {
                address.route = epoch;
            }
        }
    }

    #[cfg(feature = "beam")]
    fn validate_migration_arrival_installation(
        &self,
        directory: &Arc<PidDirectory>,
        pid: &Pid,
        address: ResidentAddress,
        binding: Option<usize>,
    ) -> Result<(), ResidentSeatError> {
        self.require_home()?;
        let slot = self
            .arena
            .get(address.slot.index())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if !Arc::ptr_eq(directory, &self.directory)
            || self.index.get(&address.key) != Some(&address.slot)
            || slot.key != address.key
            || slot.directory_generation != Some(address.directory)
            || slot.route_epoch != address.route
            || slot.resident_generation != address.resident
            || slot.slot_generation != address.slot_generation
            || !slot.migration_arrival_pending
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if &body.process.pid != pid
            || body.process.scheduler_binding() != binding
            || !body
                .execution
                .attachments_match(&self.identity_domain, pid, address.directory)
        {
            return Err(ResidentSeatError::ProcessIdentity);
        }
        let route = self
            .directory
            .resolve_route(pid)
            .map_err(ResidentSeatError::Route)?;
        if !body.execution.matches_migration_route(&route, self.home)
            || self.validate_route(pid, address.directory, Some(&route))? != address.route
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn finish_installed_arrival_claim(
        &mut self,
        address: ResidentAddress,
        migration: &mut dreamvm_process::PidMigration,
    ) -> Result<(), ResidentSeatError> {
        let body = self.arena[address.slot.index()]
            .body
            .as_mut()
            .expect("qualified arrival installation retains its original body");
        let mut claim = body.process.take_arrival_owner_claim();
        let result = migration.finish_arrival_transfer(
            claim.as_mut(),
            body.process
                .generation_claim_mut()
                .expect("a moved body retains its original generation claim"),
        );
        if let Some(claim) = claim {
            body.process.restore_arrival_owner_claim(claim);
        }
        result.map_err(ResidentSeatError::Route)
    }

    /// Release destination discovery only after the original arrival restamp.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact original installation gate"
    )]
    pub(crate) fn finish_migration_installation(
        &mut self,
        installation: ResidentMigrationArrivalInstallation,
        migration: &mut dreamvm_process::PidMigration,
    ) -> Result<
        ResidentMigrationDestinationAck,
        (ResidentSeatError, ResidentMigrationArrivalInstallation),
    > {
        let prepare = || {
            self.validate_migration_arrival_installation(
                &installation.directory,
                &installation.pid,
                installation.address,
                installation.binding,
            )?;
            if !migration.belongs_to_directory(&self.directory)
                || installation.home != self.home
                || migration.pid() != &installation.pid
                || migration.generation() != installation.address.directory
                || Some(migration.epoch()) != installation.address.route
                || migration.destination() != self.home
                || !matches!(
                    self.arena[installation.address.slot.index()].membership,
                    Membership::Parked
                )
            {
                return Err(ResidentSeatError::StaleDirectory);
            }
            if installation.membership.queued {
                let body = self.arena[installation.address.slot.index()]
                    .body
                    .as_ref()
                    .expect("qualified installation has its body");
                Ok(Some(self.prevalidate_enqueue(
                    body.execution.priority(&body.process),
                    false,
                )?))
            } else {
                Ok(None)
            }
        };
        let enqueue = match prepare() {
            Ok(plan) => plan,
            Err(error) => return Err((error, installation)),
        };
        if let Err(error) = self.finish_installed_arrival_claim(installation.address, migration) {
            return Err((error, installation));
        }
        for (kind, present) in ResidentMigrationMembership::KINDS
            .into_iter()
            .zip(installation.membership.pending)
        {
            if present {
                self.pending_index_mut(kind)
                    .insert_prepared(installation.address);
            }
        }
        self.arena[installation.address.slot.index()].migration_arrival_pending = false;
        if let Some(enqueue) = enqueue {
            self.enqueue_prevalidated(installation.address.slot, enqueue);
        }
        Ok(ResidentMigrationDestinationAck {
            directory: installation.directory,
            pid: installation.pid,
            home: installation.home,
            address: installation.address,
        })
    }

    /// Release the original source membership after phase restoration and restamp.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact original source gate"
    )]
    pub(crate) fn finish_migration_restoration(
        &mut self,
        restoration: ResidentMigrationArrivalRestoration,
        migration: &mut dreamvm_process::PidMigration,
    ) -> Result<(), (ResidentSeatError, ResidentMigrationArrivalRestoration)> {
        let prepare = || {
            self.validate_migration_arrival_installation(
                &restoration.source.directory,
                &restoration.source.pid,
                restoration.address,
                restoration.source.binding,
            )?;
            if !migration.belongs_to_directory(&self.directory)
                || migration.pid() != &restoration.source.pid
                || migration.source() != self.home
                || migration.generation() != restoration.address.directory
                || Some(migration.epoch()) != restoration.address.route
            {
                return Err(ResidentSeatError::StaleDirectory);
            }
            let Membership::Migrating { transfer, origin } =
                self.arena[restoration.address.slot.index()].membership
            else {
                return Err(ResidentSeatError::StaleDirectory);
            };
            if transfer != restoration.source.transfer {
                return Err(ResidentSeatError::StaleDirectory);
            }
            if let LeaseOrigin::Queued(gap) = origin {
                self.prevalidate_gap(restoration.address.slot, gap)?;
            }
            Ok(origin)
        };
        let origin = match prepare() {
            Ok(origin) => origin,
            Err(error) => return Err((error, restoration)),
        };
        if let Err(error) = self.finish_installed_arrival_claim(restoration.address, migration) {
            return Err((error, restoration));
        }
        let body = self.arena[restoration.address.slot.index()]
            .body
            .take()
            .expect("qualified restoration retains its original body");
        self.reseat_migration_body(restoration.source, body, origin, restoration.address.route);
        Ok(())
    }

    /// Release the source placeholder after the actual destination seats the body.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete move-only owner and original allocation-free inverse"
    )]
    pub(crate) fn commit_migration(
        &mut self,
        source: ResidentMigrationSource,
        ack: ResidentMigrationDestinationAck,
    ) -> Result<
        (),
        (
            ResidentSeatError,
            ResidentMigrationSource,
            ResidentMigrationDestinationAck,
        ),
    > {
        let validate = || {
            let origin = self.migration_origin(&source)?;
            if !Arc::ptr_eq(&ack.directory, &self.directory)
                || ack.pid != source.pid
                || ack.address.directory != source.address.directory
                || ack.home == self.home
                || ack.address.route.is_none_or(|epoch| {
                    source
                        .address
                        .route
                        .is_none_or(|old| epoch.get() <= old.get())
                })
            {
                return Err(ResidentSeatError::StaleDirectory);
            }
            Ok(origin)
        };
        let origin = match validate() {
            Ok(origin) => origin,
            Err(error) => return Err((error, source, ack)),
        };
        if matches!(origin, LeaseOrigin::Queued(_)) {
            self.unlink_queued_prevalidated(source.address.slot);
        }
        self.index.remove(&source.address.key);
        self.limited_residents.remove(&source.address.slot);
        self.remove_pending_slot(source.address.slot);
        let slot = &mut self.arena[source.address.slot.index()];
        slot.directory_generation = None;
        slot.route_epoch = None;
        slot.closing_parked = false;
        slot.membership = Membership::Vacant {
            free_next: self.free_head,
        };
        self.free_head = source.address.slot;
        self.maybe_trim_vacant_tail();
        Ok(())
    }

    #[cfg(feature = "beam")]
    fn binding_requires_transfer(&self, slot: SlotId) -> bool {
        self.arena[slot.index()].body.as_ref().is_some_and(|body| {
            body.process
                .scheduler_binding()
                .is_some_and(|binding| binding != self.home + 1)
        })
    }

    #[cfg(any(test, feature = "beam"))]
    fn first_queued_in_lane(&self, lane: QueueLane) -> Option<SlotId> {
        let mut slot = self.lanes[lane.index()].head;
        while slot != SlotId::NONE {
            let membership = self.arena[slot.index()].membership;
            let eligible = matches!(membership, Membership::Queued(_));
            #[cfg(feature = "beam")]
            let eligible = eligible && !self.binding_requires_transfer(slot);
            if eligible {
                return Some(slot);
            }
            slot = membership
                .linked_gap()
                .expect("a linked migration placeholder retains its gap")
                .next;
        }
        None
    }

    pub(crate) fn new(
        identity_domain: VmIdentityDomain,
        directory: Arc<PidDirectory>,
        home: usize,
    ) -> Self {
        assert!(directory.belongs_to_vm(&identity_domain));
        Self {
            accounting: None,
            runtime_owner: None,
            identity_domain,
            directory,
            home,
            home_thread: None,
            index: ResidentIndex::default(),
            arena: Vec::new(),
            free_head: SlotId::NONE,
            lanes: [Lane::EMPTY; 3],
            queued_depth: Arc::new(CacheAligned(AtomicUsize::new(0))),
            next_lease_generation: LeaseGeneration(1),
            next_resident_generation: ResidentGeneration::INITIAL,
            recovery: None,

            pending_fiber_apply_cancels: OwnedBatchQueue::new(),
            limited_residents: HashSet::new(),
            pending_spawn: PendingResidentIndex::default(),
            pending_introspect: PendingResidentIndex::default(),
            pending_trap: PendingResidentIndex::default(),

            pending_owner_exit: PendingResidentIndex::default(),

            pending_service: PendingResidentIndex::default(),

            pending_action: PendingResidentIndex::default(),
            #[cfg(all(feature = "beam", feature = "test-observability"))]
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

    #[cfg(feature = "beam")]
    pub(crate) fn set_accounting(&mut self, accounting: dreamvm_alloc::VmAccounting) {
        self.accounting = Some(accounting);
    }

    #[cfg(any(feature = "beam", all(test, feature = "test-observability")))]
    pub(crate) fn retain_identity_runtime_owner(
        &mut self,
        owner: &dreamvm_term::VmIdentityRuntimeOwner,
    ) {
        assert!(owner.belongs_to_vm(&self.identity_domain));
        assert!(self.runtime_owner.is_none());
        self.runtime_owner = Some(owner.clone());
    }

    fn pid_key(&self, pid: &Pid) -> Option<ResidentKey> {
        ResidentKey::from_pid_with_runtime(&self.identity_domain, pid, self.runtime_owner.as_ref())
    }

    fn accounting_scope(
        &self,
        category: dreamvm_alloc::AllocationCategory,
    ) -> Option<dreamvm_alloc::AccountingScopeGuard> {
        self.accounting
            .as_ref()
            .map(|owner| owner.context(category).enter())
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
    pub(crate) fn has_online_queued(&self, online_count: usize) -> bool {
        // Physical queue depth includes bodies waiting for a binding handoff.
        // Availability must agree with the actual dequeue predicate.
        self.home < online_count
            && self.has_queued()
            && [QueueLane::Max, QueueLane::High, QueueLane::Normal]
                .into_iter()
                .any(|lane| self.first_queued_in_lane(lane).is_some())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn queued_count(&self) -> usize {
        self.queued_depth.load(Ordering::Acquire)
    }

    #[cfg(any(test, feature = "beam"))]
    pub(crate) fn run_queue_observer(&self) -> ResidentRunQueueObserver {
        ResidentRunQueueObserver {
            depth: Arc::clone(&self.queued_depth),
        }
    }

    /// Bind live execution and terminal destruction to the final scheduler
    /// thread after the aggregate scheduler ownership graph has moved there.
    pub(crate) fn claim_current_thread(&mut self) -> Result<(), ResidentSeatError> {
        let current = current_thread_id();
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
            #[cfg(feature = "beam")]
            Membership::Migrating { .. } => Err(ResidentSeatError::StaleDirectory),
            Membership::Leased { .. }
            | Membership::Closing { .. }
            | Membership::Vacant { .. }
            | Membership::RecoveryPending { .. } => Err(ResidentSeatError::StaleDirectory),
        }
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) const fn wake_observation(
        &self,
    ) -> crate::authority_observation::WakeMembershipSnapshot {
        self.wake_observation.snapshot()
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn take_wake_observation(
        &mut self,
    ) -> crate::authority_observation::WakeMembershipSnapshot {
        self.wake_observation.take()
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn resident_authority_observation(
        &self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        self.resident_observation.snapshot()
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    pub(crate) fn take_resident_authority_observation(
        &self,
    ) -> dreamvm_process::authority_observation::ProcessAuthoritySnapshot {
        self.resident_observation.take()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn take_pending_fiber_apply_cancels(&mut self) -> Vec<Pid> {
        self.pending_fiber_apply_cancels.drain().collect()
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

    pub(crate) fn commit_prepared_fiber_apply_cancels(&mut self, runners: PreparedOwnedBatch<Pid>) {
        self.pending_fiber_apply_cancels.commit_prepared(runners);
    }

    fn require_home(&self) -> Result<(), ResidentSeatError> {
        match self.home_thread {
            None => Err(ResidentSeatError::HomeUnclaimed),
            Some(home) if home == current_thread_id() => Ok(()),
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
        let pending_storage = match PreparedPendingPlanStorage::try_new() {
            Ok(storage) => storage,
            Err(_) => return Err(SpawnLimitError),
        };

        let reserved = state.reserve_child_process(opts, self.home())?;
        let (candidate, mut publication) = reserved
            .into_runtime_admission()
            .map_err(|_| SpawnLimitError)?;
        let child = candidate.pid().clone();
        let seat = self
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::PendingSpawn(
                    pending_storage.install(PendingPlan::Beam(intent, None)),
                ),
                InitialMembership::Parked,
            )
            .map_err(|_| SpawnLimitError)?;
        if !seat.install().try_publish(&mut publication) {
            return Err(SpawnLimitError);
        }
        Ok(child)
    }

    /// Reserve and seat a BEAM child on this physical owner, without borrowing
    /// the requester process or moving a process reserved on another home.
    /// All fallible preparation precedes PID publication. Original detached
    /// sources remain in the reply receipt throughout private candidate rollback.
    #[cfg(feature = "beam")]
    pub(crate) fn admit_selected_beam_birth(
        &mut self,
        state: &mut ProcessState,
        mut source: crate::spawn_child::SelectedBeamBirthSource,
        sender: crate::spawn_child::ChildRequestSender,
    ) -> crate::spawn_child::SelectedBeamBirthReply {
        use crate::spawn_child::{SelectedBeamBirthReceipt, SelectedBeamBirthReply};
        if !Arc::ptr_eq(&source.requester_directory, &state.pid_directory_handle())
            || !matches!(
                state.re_resolve_pid_route(&source.requester),
                dreamvm_process::PidRouteRelation::Current
            )
        {
            return SelectedBeamBirthReply::RequesterGone(source);
        }
        // These copies retain canonical immutable roots while the original
        // cohort protects rollback from final resource destruction.
        let arguments = match &source.arguments {
            dreamvm_process::SpawnIntentArgs::Owned(owned) => {
                let mut arguments = Vec::new();
                if arguments.try_reserve_exact(owned.len()).is_err() {
                    return SelectedBeamBirthReply::Refused(source);
                }
                arguments.extend(owned.iter().cloned());
                dreamvm_process::SpawnIntentArgs::Owned(arguments)
            }
            dreamvm_process::SpawnIntentArgs::Fast(fast) => {
                let cloned = match fast {
                    dreamvm_process::FastSpawnArgs::Inline2 { buf, len } => {
                        dreamvm_process::FastSpawnArgs::Inline2 {
                            buf: buf.clone(),
                            len: *len,
                        }
                    }
                    dreamvm_process::FastSpawnArgs::Boxed(slice) => {
                        let mut arguments = Vec::new();
                        if arguments.try_reserve_exact(slice.len()).is_err() {
                            return SelectedBeamBirthReply::Refused(source);
                        }
                        arguments.extend(slice.iter().cloned());
                        dreamvm_process::FastSpawnArgs::Boxed(arguments.into_boxed_slice())
                    }
                };
                dreamvm_process::SpawnIntentArgs::Fast(cloned)
            }
        };
        let table = state.atom_table();
        let Ok(module) = table.intern(source.request.module.as_str()) else {
            return SelectedBeamBirthReply::Refused(source);
        };
        let Ok(function) = table.intern(source.request.function.as_str()) else {
            return SelectedBeamBirthReply::Refused(source);
        };
        let Ok(pending) = PreparedPendingPlanStorage::try_new() else {
            return SelectedBeamBirthReply::Refused(source);
        };
        let reserved = match source.lifecycle.take() {
            Some(permit) => match state.reserve_child_process_with_lifecycle(
                source.request.opts.clone(),
                self.home(),
                permit,
            ) {
                Ok(reserved) => reserved,
                Err(refusal) => {
                    source.lifecycle = Some(refusal.permit);
                    return SelectedBeamBirthReply::Refused(source);
                }
            },
            None => match state.reserve_child_process(source.request.opts.clone(), self.home()) {
                Ok(reserved) => reserved,
                Err(_) => return SelectedBeamBirthReply::Refused(source),
            },
        };
        let (mut candidate, mut publication) = reserved
            .into_runtime_admission()
            .expect("a fresh selected birth has no standalone table binding");
        let parent = source.requester.key().pid().clone();
        let monitor_ref = source
            .request
            .monitor
            .and_then(|_| source.request_ref.clone());
        if candidate
            .prepare_selected_local_spawn_child(
                parent,
                source.group_leader.clone(),
                source.request.system_process,
                source.trace_flags,
                source.request.link.is_some(),
                source.request.link.is_some_and(|link| link.priority),
                monitor_ref,
            )
            .is_err()
        {
            drop(candidate);
            source.lifecycle = publication.rollback_with_lifecycle();
            return SelectedBeamBirthReply::Refused(source);
        }
        let pid = candidate.pid().clone();
        let generation = candidate.directory_generation();
        let trace = source.seq_trace.as_ref().map(|trace| PendingBeamSeqTrace {
            label: trace.label.clone(),
            metadata: trace.metadata.clone(),
            counters: trace.counters,
        });
        let intent = SpawnIntent::resident_mfa_args(module, function, arguments);
        let Ok(seat) = self.prepare_runtime_seat(
            candidate,
            &publication,
            ResidentExecution::PendingSpawn(pending.install(PendingPlan::Beam(intent, trace))),
            InitialMembership::Parked,
        ) else {
            source.lifecycle = publication.rollback_with_lifecycle();
            return SelectedBeamBirthReply::Refused(source);
        };
        let (mut receipt, cleanup) =
            SelectedBeamBirthReceipt::prepare(pid, generation, source, sender);
        let mut resident = seat.install();
        resident.bind_beam_birth_cleanup(cleanup);
        let mut resident = Some(resident);
        if publication.try_publish_with_claim(&mut |claim| {
            let _ = resident
                .take()
                .expect("one selected child seat")
                .commit(claim);
        }) != Some(true)
        {
            // The seat is still private. Disarm its external close baton;
            // rollback owns removal, then return the exact original sources.
            receipt.disarm_private_rollback();
            drop(resident);
            let mut source = receipt.into_source();
            source.lifecycle = publication.rollback_with_lifecycle();
            return SelectedBeamBirthReply::Refused(source);
        }
        receipt
            .source
            .as_mut()
            .expect("published birth retains its source")
            .lifecycle = publication.take_published_lifecycle_permit();
        SelectedBeamBirthReply::Accepted(receipt)
    }

    /// Restore the existing spawn discovery seat after parent publication.
    /// Publication releases the exact shared gate retained by the receipt;
    /// no new gate or process identity is admitted here.
    #[cfg(feature = "beam")]
    pub(crate) fn release_selected_beam_birth(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        gate: &ChildDriveGate,
        acknowledgement: &mut Option<crate::spawn_child::SelectedBeamBirthAcknowledgement>,
    ) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(false);
        };
        if address.directory != generation {
            return Ok(false);
        }
        let body = self.resident_body(address);
        if gate.is_released()
            || !body.startup_cleanup.as_ref().is_some_and(|cleanup| {
                cleanup.matches(pid, generation, ChildExecutionKind::BeamIntent)
                    && cleanup.drive_gate_matches(gate)
            })
        {
            return Ok(false);
        }
        let terminal_pending = body.pending_owner_exit.is_some();
        if !matches!(
            body.execution.view(),
            ResidentExecutionView::PendingSpawn(PendingPlan::Beam(_, _))
        ) {
            return Ok(false);
        }
        let pending = if terminal_pending {
            None
        } else {
            Some(self.prepare_pending_pid(pid, PendingResidentKind::Spawn)?)
        };
        let mut accepted = acknowledgement
            .take()
            .expect("one complete birth acknowledgement");
        let crate::spawn_child::SelectedBeamBirthAcknowledgement {
            lifecycle,
            seq_trace,
            trace_flags,
        } = &mut accepted;
        let mut publish = || {
            let body = self.resident_body_mut(address);
            let ResidentExecution::PendingSpawn(plan) = &mut body.execution else {
                unreachable!("the exact private birth retains its pending plan")
            };
            let PendingPlan::Beam(_, token) = plan.plan_mut() else {
                unreachable!("the checked pending plan retains its BEAM purpose")
            };
            assert!(token.is_none(), "one birth installs its final token once");
            *token = seq_trace.take();
            if let Some(flags) = trace_flags.take() {
                body.process.flags.trace_flags = flags;
            }
            gate.release();
            assert!(
                body.startup_cleanup
                    .as_ref()
                    .expect("the qualified birth retains its cleanup ticket")
                    .release_drive_gate(gate),
                "birth publication releases its exact admitted drive gate"
            );
            if let Some(pending) = pending {
                self.commit_prepared_pending(pending);
            }
        };
        let committed = match lifecycle.as_ref() {
            Some(permit) => permit.with_publication(publish).is_some(),
            None => {
                publish();
                true
            }
        };
        if !committed {
            // Immediate takeover leaves the complete acknowledgement untouched
            // for the existing sealed-owner compensation/retirement path.
            *acknowledgement = Some(accepted);
            return Ok(false);
        }
        drop(accepted.lifecycle);
        Ok(true)
    }

    /// Admit one inbound distributed-spawn child and publish its reply seat
    /// through the same allocation-complete terminal.
    #[cfg(feature = "beam")]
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
        trace: Option<(
            &crate::process_kernel::SelectedInboundDistSpawnTraceRoles,
            &dreamvm_term::OwnedTerm,
        )>,
        vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    ) -> Result<
        (
            Pid,
            Option<crate::process_kernel::PreparedSelectedRelationshipTrace>,
        ),
        SelectedDistSpawnAdmissionFailure,
    > {
        let pending_storage = match PreparedPendingPlanStorage::try_new() {
            Ok(storage) => storage,
            Err(_) => return Err(SelectedDistSpawnAdmissionFailure::SystemLimit(reply)),
        };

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
        let prepared_trace = if let Some((roles, arguments)) = trace {
            let Some(vm) = vm else {
                return Err(SelectedDistSpawnAdmissionFailure::Fatal);
            };
            match crate::process_kernel::prepare_selected_inbound_dist_spawn_trace(
                state,
                vm,
                roles,
                child.clone().into(),
                &remote_parent,
                &request_ref,
                Ok(&child),
                Some(arguments),
            ) {
                Ok(prepared) => Some(prepared),
                Err(dreamvm_interp::ResidentStatelessBifFailure::HolderAllocation) => {
                    return Err(SelectedDistSpawnAdmissionFailure::SystemLimit(reply));
                }
                Err(_) => return Err(SelectedDistSpawnAdmissionFailure::Fatal),
            }
        } else {
            None
        };
        let pending_token = trace.map(|(roles, _)| PendingBeamSeqTrace {
            label: roles.label.clone(),
            metadata: roles.metadata.clone(),
            counters: PendingBeamSeqTraceCounters::DistributedSpawn,
        });
        let seat = match self.prepare_runtime_seat(
            candidate,
            &publication,
            ResidentExecution::PendingSpawn(
                pending_storage.install(PendingPlan::Beam(intent, pending_token)),
            ),
            InitialMembership::Parked,
        ) {
            Ok(seat) => seat,
            Err(_) => return Err(SelectedDistSpawnAdmissionFailure::SystemLimit(reply)),
        };
        if !seat.install().try_publish(&mut publication) {
            return Err(SelectedDistSpawnAdmissionFailure::Fatal);
        }
        let (events, trace_token) = match prepared_trace {
            Some(prepared) => (Some(prepared.events), Some(prepared.reply_token)),
            None => (None, None),
        };
        let reply = reply.fill(dreamvm_process::PendingDistSpawnReply {
            peer_node,
            to: remote_parent,
            request_id: request_ref,
            result: Some(child.clone()),
            error_reason: erly_symbols::Atom::known("undefined"),
            link_setup: link,
            monitor_setup: monitor,
            trace_token,
        });
        state.commit_selected_dist_spawn_reply(reply);
        Ok((child, events))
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
        let generation = candidate.directory_generation();
        let route_epoch = candidate.route_epoch();
        let seat = self.prepare_seat_inner(
            candidate.pid(),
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

        let process_scope = self.accounting_scope(dreamvm_alloc::AllocationCategory::Processes);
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
        drop(process_scope);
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
        if !seat.install().try_publish(&mut publication) {
            return false;
        }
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
        let _scope = self.accounting_scope(dreamvm_alloc::AllocationCategory::Other);
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let key = self.pid_key(pid).ok_or(ResidentSeatError::ForeignPid)?;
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

        // Birth acknowledgement may restore a parked intent after arbitrary
        // intervening admissions. Reserve against the same live-seat bound,
        // so that restoring discovery cannot allocate after parent publication.
        self.pending_spawn
            .prepare_live_resident_bound(self.index.len().saturating_add(1))?;

        self.pending_owner_exit
            .prepare_live_resident_bound(self.index.len().saturating_add(1))?;

        self.pending_service
            .prepare_live_resident_bound(self.index.len().saturating_add(1))?;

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

        if !self.pending_owner_exit.prepare_insert(slot)? {
            return Err(ResidentSeatError::StaleDirectory);
        }

        if !self.pending_service.prepare_insert(slot)? {
            return Err(ResidentSeatError::StaleDirectory);
        }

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

    #[cfg(any(feature = "beam", test))]
    fn resolve_route_with_runtime(
        &self,
        pid: &Pid,
        owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
    ) -> Result<ResolvedPidRoute, PidMigrationError> {
        let owner = owner.or(self.runtime_owner.as_ref());
        match owner {
            Some(owner) => self.directory.resolve_route_in_runtime(pid, owner),
            None => self.directory.resolve_route(pid),
        }
    }

    #[cfg(any(feature = "beam", test))]
    fn validate_route(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        observed: Option<&ResolvedPidRoute>,
    ) -> Result<Option<RouteEpoch>, ResidentSeatError> {
        self.validate_route_with_runtime(pid, directory, observed, None)
    }

    #[cfg(any(feature = "beam", test))]
    fn validate_route_with_runtime(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        observed: Option<&ResolvedPidRoute>,
        runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
    ) -> Result<Option<RouteEpoch>, ResidentSeatError> {
        match (
            self.resolve_route_with_runtime(pid, runtime_owner),
            observed,
        ) {
            (Err(PidMigrationError::RoutesDisabled), None) => Ok(None),
            (Err(error), _) => Err(ResidentSeatError::Route(error)),
            (Ok(_), None) => Err(ResidentSeatError::Route(PidMigrationError::MissingRoute)),
            (Ok(current), Some(route)) => {
                if route.key().pid() != pid || route.key().directory_generation() != directory {
                    return Err(ResidentSeatError::Route(PidMigrationError::StaleGeneration));
                }
                // Consume this same fresh observation, including its exact
                // generation, epoch, phase, home, and arrival-cell identity.
                if &current != route
                    || matches!(current.state(), ResolvedPidRouteState::Moving { .. })
                    || matches!(route.state(), ResolvedPidRouteState::Moving { .. })
                {
                    return Err(ResidentSeatError::Route(PidMigrationError::StaleEpoch));
                }
                self.validate_fresh_route(pid, directory, route).map(Some)
            }
        }
    }

    // This observation is obtained in the current call. It is not a retained
    // address or evidence for a later withdrawal, mutation or restoration.
    #[cfg(any(feature = "beam", test))]
    fn validate_fresh_route(
        &self,
        pid: &Pid,
        directory: DirectoryGeneration,
        route: &ResolvedPidRoute,
    ) -> Result<RouteEpoch, ResidentSeatError> {
        if route.key().pid() != pid || route.key().directory_generation() != directory {
            return Err(ResidentSeatError::Route(PidMigrationError::StaleGeneration));
        }
        match route.state() {
            ResolvedPidRouteState::PendingSpawn { home }
            | ResolvedPidRouteState::Active { home }
                if home == self.home => {}
            ResolvedPidRouteState::PendingSpawn { .. } | ResolvedPidRouteState::Active { .. } => {
                return Err(ResidentSeatError::Route(PidMigrationError::StaleSource));
            }
            ResolvedPidRouteState::Moving { .. } => {
                return Err(ResidentSeatError::Route(PidMigrationError::StaleEpoch));
            }
        }
        Ok(route.key().route_epoch())
    }

    #[cfg(test)]
    fn audit_body_directory_mirror(&self, address: ResidentAddress, body: &ResidentBody) {
        let pid = &body.process.pid;
        if let Some(claim) = body.process.generation_claim() {
            assert!(claim.matches_resident(&self.directory, pid));
            assert_eq!(
                self.directory.directory_generation(pid),
                Some(address.directory)
            );
            assert_eq!(claim.generation(), address.directory);
            assert_eq!(claim.home().map(|_| claim.route_epoch()), address.route);
            match self.directory.resolve_route(pid) {
                Ok(route) => {
                    assert_eq!(Some(route.key().route_epoch()), address.route);
                    assert_eq!(route.key().directory_generation(), address.directory);
                    assert!(matches!(route.state(),
                        ResolvedPidRouteState::Active { home }
                        | ResolvedPidRouteState::PendingSpawn { home }
                        if Some(home) == claim.home() && home == self.home));
                }
                Err(PidMigrationError::RoutesDisabled) => assert!(address.route.is_none()),
                Err(error) => panic!("a seated generation retains its directory route: {error:?}"),
            }
        } else if self.arena[address.slot.index()].closing_parked
            && body.pending_owner_exit.is_none()
            && body.deferred_owner_exit.is_none()
        {
            assert!(self.directory.directory_generation(pid).is_none());
        } else {
            let prepared = body
                .pending_owner_exit
                .as_ref()
                .and_then(crate::process_kernel::PendingSelectedResidentTerminal::prepared_closing)
                .or(body.deferred_owner_exit.as_ref())
                .expect("a seated body without a live claim retains its selected close");
            assert_eq!(prepared.closing_resident().address, address);
            assert!(prepared.closing_owner_exit().matches_resident_close(
                &self.directory,
                pid,
                address.directory,
            ));
            assert!(self.directory.directory_generation(pid).is_none());
        }
    }

    #[cfg(test)]
    fn audit_directory_mirror(&self) {
        for (index, slot) in self.arena.iter().enumerate() {
            let Some(body) = slot.body.as_ref() else {
                continue;
            };
            self.audit_body_directory_mirror(
                ResidentAddress {
                    key: slot.key,
                    directory: slot
                        .directory_generation
                        .expect("a seated slot has a generation"),
                    route: slot.route_epoch,
                    resident: slot.resident_generation,
                    slot: SlotId(u32::try_from(index).expect("an existing arena index fits")),
                    slot_generation: slot.slot_generation,
                },
                body,
            );
        }
    }

    #[cfg(all(test, feature = "beam", feature = "test-observability"))]
    pub(crate) fn exhaust_route_epoch_for_test(&mut self, pid: &Pid) {
        let address = self
            .observe(pid)
            .expect("the paused fixture has local resident authority")
            .expect("the paused fixture retains its exact resident");
        let slot = &mut self.arena[address.slot.index()];
        let process = &mut slot.body.as_mut().expect("the seat owns its body").process;
        assert_eq!(&process.pid, pid);
        let claim = process
            .generation_claim_mut()
            .expect("the seated process owns its live generation");
        assert_eq!(claim.generation(), address.directory);
        assert_eq!(Some(claim.route_epoch()), address.route);
        claim.exhaust_route_epoch_for_test();
        slot.route_epoch = Some(claim.route_epoch());
    }

    fn current_address(&self, slot_id: SlotId) -> Result<ResidentAddress, ResidentSeatError> {
        #[cfg(test)]
        self.dequeue_validation_visits
            .set(self.dequeue_validation_visits.get().saturating_add(1));
        let slot = self
            .arena
            .get(slot_id.index())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if slot.migration_arrival_pending {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let claim = body
            .process
            .generation_claim()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let directory = claim.generation();
        let route = claim.home().map(|_| claim.route_epoch());
        if slot.directory_generation != Some(directory) || slot.route_epoch != route {
            return Err(ResidentSeatError::StaleDirectory);
        }
        debug_assert!(claim.matches_resident(&self.directory, &body.process.pid));
        debug_assert!(claim.home().is_none_or(|home| home == self.home));
        debug_assert_eq!(self.pid_key(&body.process.pid), Some(slot.key));
        debug_assert!(body.execution.attachments_match(
            &self.identity_domain,
            &body.process.pid,
            directory,
        ));
        Ok(ResidentAddress {
            key: slot.key,
            directory,
            route,
            resident: slot.resident_generation,
            slot: slot_id,
            slot_generation: slot.slot_generation,
        })
    }

    pub(crate) fn observe(&self, pid: &Pid) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        let Some(key) = self.pid_key(pid) else {
            return Err(ResidentSeatError::ForeignPid);
        };
        let Some(slot) = self.index.get(&key).copied() else {
            return Ok(None);
        };
        #[cfg(feature = "beam")]
        if matches!(
            self.arena[slot.index()].membership,
            Membership::Migrating { .. }
        ) {
            return Ok(None);
        }
        self.current_address(slot).map(Some)
    }

    /// Resolve one resident that may still be withdrawn for an owner write.
    ///
    /// A fully validated resident in `Closing` membership has already moved
    /// its body under the exact close authority. Reciprocal relationship
    /// cleanup therefore observes it as no longer writable, while every other
    /// address or membership inconsistency remains a structural error.
    fn writable_address(&self, pid: &Pid) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        self.writable_address_with_runtime(pid, None)
    }

    fn writable_address_with_runtime(
        &self,
        pid: &Pid,
        runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
    ) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        let runtime_owner = runtime_owner.or(self.runtime_owner.as_ref());
        let Some(key) =
            ResidentKey::from_pid_with_runtime(&self.identity_domain, pid, runtime_owner)
        else {
            return Ok(None);
        };
        self.writable_address_by_resident_key(key)
    }

    fn writable_address_by_resident_key(
        &self,
        key: ResidentKey,
    ) -> Result<Option<ResidentAddress>, ResidentSeatError> {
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
        #[cfg(feature = "beam")]
        if matches!(slot.membership, Membership::Migrating { .. }) {
            return Ok(None);
        }

        {
            if let Some(body) = slot.body.as_ref() {
                if let Some(prepared) = body
                    .pending_owner_exit
                    .as_ref()
                    .and_then(
                        crate::process_kernel::PendingSelectedResidentTerminal::prepared_closing,
                    )
                    .or(body.deferred_owner_exit.as_ref())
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
                if slot.closing_parked {
                    let directory = slot
                        .directory_generation
                        .ok_or(ResidentSeatError::StaleDirectory)?;
                    if body.process.generation_claim().is_some()
                        || self.pid_key(&body.process.pid) != Some(key)
                        || self
                            .directory
                            .directory_generation(&body.process.pid)
                            .is_some()
                        || !body.execution.attachments_match(
                            &self.identity_domain,
                            &body.process.pid,
                            directory,
                        )
                    {
                        return Err(ResidentSeatError::StaleDirectory);
                    }
                    return Ok(None);
                }
            }
        }
        self.current_address(slot_id).map(Some)
    }

    /// Validate one indexed owner-exit address through its current authority.
    ///
    /// Before the directory close claim this is an ordinary live resident.
    /// After the claim, live PID lookup is deliberately unavailable and the
    /// retained prepared close is the sole exact validation authority.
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
            && self.pid_key(&body.process.pid) == Some(exact_key)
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
        // This exclusive borrow has not changed the slot since observe minted
        // its exact address. Reuse that proof and qualify only lease ownership.
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        self.prevalidate_lease_membership(address)?;
        Ok(Some(self.lease_prevalidated(address)))
    }

    /// Lease the resident only if it is still exactly `expected` and no
    /// stronger terminal purpose owns it.
    ///
    /// The local body claim proves its directory generation and owner.
    /// `None` is a refusal to lease.
    #[cfg(feature = "beam")]
    pub(crate) fn lease_exact(
        &mut self,
        pid: &Pid,
        expected: ResidentAddress,
    ) -> Result<Option<RunLease<'_>>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        if address != expected
            || self.resident_has_pending_owner_exit_observed(pid, Some(address))?
        {
            return Ok(None);
        }
        self.lease(address).map(Some)
    }

    /// Lease the exact child already pinned by its directory activation.
    ///
    /// The activation owns the publication shard write guard. Qualify local
    /// slot coordinates with that token instead of reacquiring the route lock.
    #[cfg(feature = "beam")]
    pub(crate) fn lease_pending_activation(
        &mut self,
        pid: &Pid,
        activation: &PendingSpawnActivation<'_>,
    ) -> Result<Option<RunLease<'_>>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let key = self.pid_key(pid).ok_or(ResidentSeatError::ForeignPid)?;
        let Some(slot_id) = self.index.get(&key).copied() else {
            return Ok(None);
        };
        let slot = self
            .arena
            .get(slot_id.index())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let directory = slot
            .directory_generation
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if slot.key != key
            || &body.process.pid != pid
            || !body
                .execution
                .attachments_match(&self.identity_domain, pid, directory)
            || !activation.validates_pending_route(pid, directory, slot.route_epoch, self.home)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let address = ResidentAddress {
            key,
            directory,
            route: slot.route_epoch,
            resident: slot.resident_generation,
            slot: slot_id,
            slot_generation: slot.slot_generation,
        };
        match slot.membership {
            Membership::Parked => {}
            Membership::Queued(gap) => self.prevalidate_gap(slot_id, gap)?,
            _ => return Err(ResidentSeatError::StaleDirectory),
        }
        self.next_lease_generation
            .0
            .checked_add(1)
            .ok_or(ResidentSeatError::LeaseGenerationExhausted)?;
        Ok(Some(self.lease_prevalidated(address)))
    }

    /// Snapshot live observable PID addresses without granting body authority.
    /// Exact retained closing owners remain available only to their original
    /// terminal purpose, not to idle process callbacks.
    pub(crate) fn resident_pids(&self) -> Result<Vec<Pid>, ResidentSeatError> {
        self.index
            .iter()
            .filter_map(|(key, slot_id)| {
                let observe = || -> Result<Option<Pid>, ResidentSeatError> {
                    let slot = self
                        .arena
                        .get(slot_id.index())
                        .ok_or(ResidentSeatError::StaleDirectory)?;
                    #[cfg(feature = "beam")]
                    if matches!(slot.membership, Membership::Migrating { .. }) {
                        return Ok(None);
                    }
                    let body = slot
                        .body
                        .as_ref()
                        .ok_or(ResidentSeatError::StaleDirectory)?;
                    if slot.key != *key || self.pid_key(&body.process.pid) != Some(*key) {
                        return Err(ResidentSeatError::StaleDirectory);
                    }
                    let Some(address) = self.live_observation_address(&body.process.pid)? else {
                        return Ok(None);
                    };
                    if address.slot != *slot_id {
                        return Err(ResidentSeatError::StaleDirectory);
                    }
                    Ok(Some(body.process.pid.clone()))
                };
                match observe() {
                    Ok(Some(pid)) => Some(Ok(pid)),
                    Ok(None) => None,
                    Err(error) => Some(Err(error)),
                }
            })
            .collect()
    }

    /// Check owned trap waits without allocating a PID snapshot or resolving
    /// residents whose state cannot satisfy the query.
    #[cfg(feature = "beam")]
    pub(crate) fn has_trap_waiting_resident(&self) -> Result<bool, ResidentSeatError> {
        for (key, slot_id) in &self.index {
            let slot = self
                .arena
                .get(slot_id.index())
                .ok_or(ResidentSeatError::StaleDirectory)?;
            if matches!(slot.membership, Membership::Migrating { .. }) {
                continue;
            }
            let body = slot
                .body
                .as_ref()
                .ok_or(ResidentSeatError::StaleDirectory)?;
            if slot.key != *key {
                return Err(ResidentSeatError::StaleDirectory);
            }
            if body.process.status != dreamvm_process::ProcessStatus::TrapWaiting {
                continue;
            }
            if self.pid_key(&body.process.pid) != Some(*key) {
                return Err(ResidentSeatError::StaleDirectory);
            }
            if let Some(address) = self.live_observation_address(&body.process.pid)? {
                if address.slot != *slot_id {
                    return Err(ResidentSeatError::StaleDirectory);
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Observe the sole live read authority or validate and exclude an exact
    /// retained closing owner. Foreign or inconsistent routes remain errors.
    fn live_observation_address(
        &self,
        pid: &Pid,
    ) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        let key = self.pid_key(pid).ok_or(ResidentSeatError::ForeignPid)?;
        self.writable_address_by_resident_key(key)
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

    pub(crate) fn pending_work_limited_pids(&self) -> Result<Vec<Pid>, ResidentSeatError> {
        self.limited_residents
            .iter()
            .copied()
            .filter_map(|slot_id| {
                let observe = || -> Result<Option<Pid>, ResidentSeatError> {
                    let slot = self
                        .arena
                        .get(slot_id.index())
                        .ok_or(ResidentSeatError::StaleDirectory)?;
                    if self.index.get(&slot.key) != Some(&slot_id) {
                        return Err(ResidentSeatError::StaleDirectory);
                    }
                    let Some(address) = self.writable_address_by_resident_key(slot.key)? else {
                        return Ok(None);
                    };
                    if address.slot != slot_id {
                        return Err(ResidentSeatError::StaleDirectory);
                    }
                    let body = self.arena[slot_id.index()]
                        .body
                        .as_ref()
                        .ok_or(ResidentSeatError::StaleDirectory)?;
                    Ok(Some(body.process.pid.clone()))
                };
                match observe() {
                    Ok(Some(pid)) => Some(Ok(pid)),
                    Ok(None) => None,
                    Err(error) => Some(Err(error)),
                }
            })
            .collect()
    }

    pub(crate) fn resident_pid_if_alive(
        &self,
        pid: &Pid,
        observe_pending_fatal_exit: bool,
    ) -> Result<Option<&Pid>, ResidentSeatError> {
        let Some(address) = self.live_observation_address(pid)? else {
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
        Ok(
            (alive && (!observe_pending_fatal_exit || !process.has_pending_fatal_exit()))
                .then_some(&process.pid),
        )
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
        let Some(address) = self.live_observation_address(pid)? else {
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

    #[cfg(feature = "beam")]
    pub(crate) fn resident_required_inbox_prefix(
        &self,
        pid: &Pid,
    ) -> Result<Option<RequiredInboxPrefix>, ResidentSeatError> {
        let Some(address) = self.live_observation_address(pid)? else {
            return Ok(None);
        };
        let state = self.resident_body(address).required_inbox_prefix;
        Ok(Some(state))
    }

    #[cfg(feature = "beam")]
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

    /// Observe the rootless identity and arity of the selected spawn FIFO
    /// front without moving its retained owned roles.
    #[cfg(feature = "beam")]
    pub(crate) fn pending_beam_intent_front(&self) -> Option<(Pid, PendingBeamIntentHeader)> {
        let address = self.first_local_pending(&self.pending_spawn)?;
        self.prevalidate_address(address).ok()?;
        let body = self.resident_body(address);
        let ResidentExecutionView::PendingSpawn(PendingPlan::Beam(intent, _)) =
            body.execution.view()
        else {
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
            SpawnIntent::FastMfa {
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
    #[cfg(feature = "beam")]
    pub(crate) fn defer_pending_beam_intent_front(
        &mut self,
        pid: &Pid,
    ) -> Result<bool, ResidentSeatError> {
        let Some(mut lease) = self.lease_pid(pid)? else {
            return Ok(false);
        };
        if !matches!(
            lease.body().execution.view(),
            ResidentExecutionView::PendingSpawn(PendingPlan::Beam(_, _))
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
        read: impl FnOnce(&Task) -> R,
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

    /// Settle the original signal receipt into its co-owned Process and Task.
    #[cfg(feature = "beam")]
    pub(crate) fn settle_signal_count_units(
        &mut self,
        pid: &Pid,
    ) -> Result<Option<u32>, ResidentSeatError> {
        let Some(mut lease) = self.lease_pid(pid)? else {
            return Ok(None);
        };
        let charge = lease.body_mut().settle_signal_count_units();
        lease.restore_origin()?;
        Ok(Some(charge))
    }

    /// Qualify and admit one canonical signal fold without withdrawing the
    /// same body separately for each Process, Task and prefix observation.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_beam_signal_fold(
        &mut self,
        pid: &Pid,
    ) -> Result<Option<SelectedSignalFoldPreparation>, ResidentSeatError> {
        let Some(mut lease) = self.lease_pid(pid)? else {
            return Ok(None);
        };
        let prepared = lease
            .with_active_beam_state(|scope| {
                use SelectedSignalFoldPreparation as Outcome;
                let (task, encode_fenced, mut resident) = scope.into_parts();
                if resident
                    .process()
                    .inbox
                    .front_has_high_priority_signal(encode_fenced)
                {
                    return Outcome::Absent;
                }
                if resident.process().has_selected_receive_trace_holder() {
                    return Outcome::Retry;
                }
                let required = matches!(
                    *resident.required_inbox_prefix,
                    RequiredInboxPrefix::Draining {
                        reason: RequiredInboxPrefixReason::SelfSignals
                            | RequiredInboxPrefixReason::SelfSignalSnapshot
                            | RequiredInboxPrefixReason::PrivateSignals
                            | RequiredInboxPrefixReason::ControlSignals,
                        ..
                    }
                );
                if task.interp.has_active_resident_receive_candidate() && !required {
                    return Outcome::Retry;
                }
                let process = resident.process_mut();
                let request = match process.admit_next_resident_signal_fold(encode_fenced) {
                    dreamvm_process::ResidentSignalFoldAdmission::NotFront => {
                        return Outcome::Absent;
                    }
                    dreamvm_process::ResidentSignalFoldAdmission::Retry => return Outcome::Retry,
                    dreamvm_process::ResidentSignalFoldAdmission::Accepted(request) => request,
                };
                if let Ok(Some((requester, control))) =
                    process.with_resident_signal_fold(request, |signal| match signal {
                        dreamvm_process::Signal::ProcessSuspensionRequest {
                            requester,
                            control,
                            ..
                        } => Some((requester.clone(), *control)),
                        _ => None,
                    })
                {
                    return Outcome::Suspension {
                        request,
                        requester,
                        control,
                    };
                }
                match process.resident_signal_fold_snapshot(request) {
                    Ok(snapshot) => Outcome::Accepted { request, snapshot },
                    Err(_) => Outcome::Retry,
                }
            })
            .ok();
        lease.restore_origin()?;
        Ok(prepared)
    }

    /// Qualify the ordinary signal/wake continuation through one unchanged
    /// resident body. Special service purposes retain their existing consumers.
    #[cfg(feature = "beam")]
    pub(crate) fn ordinary_beam_signal_wakeup(
        &self,
        pid: &Pid,
        service_authority: bool,
    ) -> Result<Option<(ProcessStatus, bool)>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        Ok(self
            .resident_body(address)
            .ordinary_beam_signal_wakeup(service_authority))
    }

    /// Complete an ordinary General Service under its original owner. The
    /// existing caller still retires its exact observed Service nomination.
    #[cfg(all(feature = "beam", not(feature = "fault-inject")))]
    pub(crate) fn finish_ordinary_beam_signal_service(
        &mut self,
        state: &ProcessState,
        pid: &Pid,
        progress: &mut bool,
    ) -> Result<Option<u32>, ResidentSeatError> {
        let Some(mut lease) = self.lease_pid(pid)? else {
            return Ok(None);
        };
        let Some((charge, runnable)) =
            lease.try_complete_ordinary_beam_signal_service(state, pid, progress)
        else {
            lease.restore_origin()?;
            return Ok(None);
        };
        lease.finish_ordinary_signal_service_membership(runnable)?;
        Ok(Some(charge))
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
        write: impl FnOnce(&mut Task) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        if self.resident_execution_kind(pid)? != Some(ResidentExecutionKind::Beam) {
            return Ok(None);
        }
        let Some(mut lease) = self.lease_pid(pid)? else {
            return Ok(None);
        };
        let value = lease
            .with_active_beam_state(|scope| {
                let (task, _encode_fenced, _resident) = scope.into_parts();

                write(task)
            })
            .expect("an execution-kind-checked resident projects its BEAM task");
        lease.restore_origin()?;
        Ok(Some(value))
    }

    /// Observe the original resident GC continuation between leases.
    #[cfg(feature = "beam")]
    pub(crate) fn with_gc_seat<R>(
        &self,
        pid: &Pid,
        read: impl FnOnce(&Option<crate::run_loop::GcRetrySeat>) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        let body = self.arena[address.slot.index()]
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        Ok(Some(read(&body.pending_gc)))
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn with_native_gc_seat<R>(
        &self,
        pid: &Pid,
        read: impl FnOnce(&Option<Box<[Option<dreamvm_gc::ProcessRegionCollectionAdmission>; 1]>>) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        let body = self.arena[address.slot.index()]
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        Ok(Some(read(&body.pending_gc)))
    }

    /// Lend the original resident GC continuation under its exact lease.
    #[cfg(feature = "beam")]
    pub(crate) fn with_gc_seat_mut<R>(
        &mut self,
        pid: &Pid,
        write: impl FnOnce(&mut Option<crate::run_loop::GcRetrySeat>) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        let Some(mut lease) = self.lease_pid(pid)? else {
            return Ok(None);
        };
        let result = write(&mut lease.body_mut().pending_gc);
        lease.restore_origin()?;
        Ok(Some(result))
    }

    /// Withdraw the original installed Closing transaction for final shutdown.
    /// This validates its exact owner-exit authority without a live-directory loan.
    #[cfg(feature = "beam")]
    pub(crate) fn take_shutdown_prepared_terminal(
        &mut self,
        pid: &Pid,
    ) -> Result<Option<ShutdownPreparedTerminalParts>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let key = self.pid_key(pid).ok_or(ResidentSeatError::ForeignPid)?;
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
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let prepared = body
            .pending_owner_exit
            .as_ref()
            .and_then(crate::process_kernel::PendingSelectedResidentTerminal::prepared_closing)
            .or(body.deferred_owner_exit.as_ref());
        let Some(prepared) = prepared else {
            return Ok(None);
        };
        let closing = prepared.closing_resident();
        if closing.address.slot != slot_id || closing.address.key != key {
            return Err(ResidentSeatError::StaleDirectory);
        }
        self.prevalidate_closing_installed(
            closing.address,
            closing,
            prepared.closing_owner_exit(),
        )?;
        let body = self.arena[slot_id.index()]
            .body
            .as_mut()
            .expect("the exact qualified closing body remains installed");
        let body = body
            .contents
            .as_mut()
            .expect("a borrowed resident owns its complete payload");
        let on_load = match &mut body.execution {
            ResidentExecution::Active(ActiveExecution::Beam(task)) => task
                .take_on_load_terminal_effect(
                    crate::task::OnLoadCoordinatorTerminalOutcome::Terminated,
                ),
            _ => None,
        };
        let (prepared, displaced) =
            if body
                .pending_owner_exit
                .as_ref()
                .and_then(crate::process_kernel::PendingSelectedResidentTerminal::prepared_closing)
                .is_some()
            {
                match body.pending_owner_exit.take().expect("qualified pending close") {
                crate::process_kernel::PendingSelectedResidentTerminal::DeferredOverride {
                    prepared, payload, ..
                } => (prepared, Some(payload)),
                crate::process_kernel::PendingSelectedResidentTerminal::PreparedContainment {
                    prepared, ..
                } => (prepared, None),
                _ => unreachable!("the qualified pending transaction owns its closing claim"),
            }
            } else {
                (
                    body.deferred_owner_exit
                        .take()
                        .expect("qualified deferred close"),
                    None,
                )
            };
        Ok(Some((prepared, displaced, on_load)))
    }

    /// Withdraw only the source-free on-load completion during final shutdown.
    ///
    /// A retained prepared close qualifies its installed body through the exact
    /// owner-exit claim. It cannot mint an ordinary live-directory lease. The
    /// task remains inventoried, and this operation moves no execution words.
    #[cfg(feature = "beam")]
    pub(crate) fn take_shutdown_on_load_terminal_effect(
        &mut self,
        pid: &Pid,
    ) -> Result<Option<crate::task::OnLoadCoordinatorTerminalEffect>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let key = self.pid_key(pid).ok_or(ResidentSeatError::ForeignPid)?;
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
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let prepared = body
            .pending_owner_exit
            .as_ref()
            .and_then(crate::process_kernel::PendingSelectedResidentTerminal::prepared_closing)
            .or(body.deferred_owner_exit.as_ref());
        if let Some(prepared) = prepared {
            let closing = prepared.closing_resident();
            if closing.address.slot != slot_id || closing.address.key != key {
                return Err(ResidentSeatError::StaleDirectory);
            }
            self.prevalidate_closing_installed(
                closing.address,
                closing,
                prepared.closing_owner_exit(),
            )?;
            let body = self.arena[slot_id.index()]
                .body
                .as_mut()
                .expect("the exact qualified closing body remains installed");
            let body = body
                .contents
                .as_mut()
                .expect("a borrowed resident owns its complete payload");
            let ResidentExecution::Active(ActiveExecution::Beam(task)) = &mut body.execution else {
                return Ok(None);
            };
            return Ok(task.take_on_load_terminal_effect(
                crate::task::OnLoadCoordinatorTerminalOutcome::Terminated,
            ));
        }
        self.with_beam_task_mut(pid, |task| {
            task.take_on_load_terminal_effect(
                crate::task::OnLoadCoordinatorTerminalOutcome::Terminated,
            )
        })
        .map(Option::flatten)
    }

    /// Withdraw root-free classic birth sources before final shutdown.
    /// Reuse the exact live or installed closing proof used for on-load effects;
    /// this does not reopen a closing directory or remove execution roots.
    #[cfg(feature = "beam")]
    pub(crate) fn take_shutdown_classic_port_sources(
        &mut self,
        pid: &Pid,
    ) -> Result<Option<crate::task::PendingResidentMaterialization>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let key = self.pid_key(pid).ok_or(ResidentSeatError::ForeignPid)?;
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
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if &body.process.pid != pid {
            return Err(ResidentSeatError::ProcessIdentity);
        }
        let prepared = body
            .pending_owner_exit
            .as_ref()
            .and_then(crate::process_kernel::PendingSelectedResidentTerminal::prepared_closing)
            .or(body.deferred_owner_exit.as_ref());
        if let Some(prepared) = prepared {
            let closing = prepared.closing_resident();
            if closing.address.slot != slot_id || closing.address.key != key {
                return Err(ResidentSeatError::StaleDirectory);
            }
            self.prevalidate_closing_installed(
                closing.address,
                closing,
                prepared.closing_owner_exit(),
            )?;
        } else {
            self.current_address(slot_id)?;
        }
        let body = self.arena[slot_id.index()]
            .body
            .as_mut()
            .expect("the exact qualified classic body remains installed");
        let body = body
            .contents
            .as_mut()
            .expect("a borrowed resident owns its complete payload");
        if let Some(pending) = body.pending_owner_exit.as_mut().and_then(
            crate::process_kernel::PendingSelectedResidentTerminal::take_classic_port_retirement,
        ) {
            return Ok(Some(pending));
        }
        if let Some(pending) = body.deferred_owner_exit.as_mut().and_then(
            crate::process_kernel::PreparedSelectedResidentTerminal::take_classic_port_retirement,
        ) {
            return Ok(Some(pending));
        }
        let ResidentExecution::Active(ActiveExecution::Beam(task)) = &mut body.execution else {
            return Ok(None);
        };
        if !matches!(
            task.pending_resident_materialization.as_ref(),
            Some(
                crate::task::PendingResidentMaterialization::ClassicBirth(_)
                    | crate::task::PendingResidentMaterialization::PrimitivePortConnect(_)
                    | crate::task::PendingResidentMaterialization::ClassicDatagram(_)
                    | crate::task::PendingResidentMaterialization::Send(
                        crate::task::PendingResidentSend::ClassicDatagram(_)
                    )
            )
        ) {
            return Ok(None);
        }
        Ok(task.pending_resident_materialization.take())
    }

    /// Test for an active BEAM task while the owner is between slots.
    #[cfg(feature = "beam")]
    pub(crate) fn has_beam_tasks(&self) -> bool {
        self.arena
            .iter()
            .filter_map(|slot| slot.body.as_deref())
            .any(|body| {
                matches!(
                    body.execution,
                    ResidentExecution::Active(ActiveExecution::Beam(_))
                )
            })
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
                .startup_cleanup
                .as_ref()
                .is_none_or(ExactChildCleanup::drive_allowed),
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
    /// Borrow one validated resident body for the duration of a shared read.
    fn resident_body(&self, address: ResidentAddress) -> &ResidentBody {
        self.arena[address.slot.index()]
            .body
            .as_deref()
            .expect("an observed resident slot retains its body")
    }

    /// Mutably borrow one already validated resident body while no lease is
    /// active for its slot.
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
        let Some(address) = self.live_observation_address(pid).unwrap_or(None) else {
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
        self.resident_observation
            .record_writes(usize::from(self.observe(pid).unwrap_or(None).is_some()), 1);
        let Some(address) = self.writable_address(pid).unwrap_or(None) else {
            visit(None);
            return;
        };
        let mut lease = self
            .lease(address)
            .expect("an idle resident callback leases its writable resident");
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
            #[cfg(all(test, feature = "beam", feature = "test-observability"))]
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
            #[cfg(all(test, feature = "beam", feature = "test-observability"))]
            PeerDisposition::Close => return Err(ResidentSeatError::StaleDirectory),
        }
        Ok(value)
    }

    /// Observe movement exclusion on the original seated heap. An absent or
    /// withdrawn body is unavailable; active callers use their actual term scope.
    pub(crate) fn process_heap_is_encode_fenced(
        &self,
        pid: &Pid,
    ) -> Result<Option<bool>, ResidentSeatError> {
        let Some(address) = self.live_observation_address(pid)? else {
            return Ok(None);
        };
        Ok(Some(self.resident_body(address).heap.is_encode_fenced()))
    }

    /// Observe heap scalars for one parked resident without exposing its heap.
    pub(crate) fn process_heap_observation(
        &self,
        pid: &Pid,
    ) -> Result<Option<dreamvm_process::ProcessHeapObservation>, ResidentSeatError> {
        let Some(address) = self.live_observation_address(pid)? else {
            return Ok(None);
        };
        Ok(Some(self.resident_body(address).heap_observation()))
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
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

    /// The physical arena extent for an owner-local teardown walk.
    ///
    /// The caller captures this bound before closing residents. It carries no
    /// borrowed process or staged PID collection across cleanup.
    #[cfg(feature = "beam")]
    pub(crate) fn shutdown_resident_seat_count(&self) -> usize {
        self.arena.len()
    }

    /// Observe one canonical arena seat before owner-local teardown.
    ///
    /// Vacant seats return `None`. Live and retained closing seats validate
    /// their exact directory and attachment or prepared-close authority, then
    /// return an owned PID for required cleanup outside the process borrow.
    /// The caller must settle abandoned leases before starting this walk.
    #[cfg(feature = "beam")]
    pub(crate) fn shutdown_resident_pid_at_seat(
        &self,
        seat: usize,
    ) -> Result<Option<Pid>, ResidentSeatError> {
        self.resident_pid_at_seat_for_cleanup(seat, true)
    }

    /// Trace visits exclude seats whose exact prepared close owns the body.
    #[cfg(feature = "beam")]
    pub(crate) fn live_resident_pid_at_seat(
        &self,
        seat: usize,
    ) -> Result<Option<Pid>, ResidentSeatError> {
        self.resident_pid_at_seat_for_cleanup(seat, false)
    }

    #[cfg(feature = "beam")]
    fn resident_pid_at_seat_for_cleanup(
        &self,
        seat: usize,
        include_prepared_closing: bool,
    ) -> Result<Option<Pid>, ResidentSeatError> {
        let slot = self
            .arena
            .get(seat)
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if matches!(slot.membership, Membership::Vacant { .. }) {
            return Ok(None);
        }
        let indexed = self
            .index
            .get(&slot.key)
            .copied()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if indexed.index() != seat {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let pid = &slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?
            .process
            .pid;
        if self.pid_key(pid) != Some(slot.key) {
            return Err(ResidentSeatError::ProcessIdentity);
        }
        // The existing writable observation validates a retained prepared close
        // through its exact closing authority, without an ordinary heap loan.
        let live = self.writable_address(pid)?.is_some();
        if !live && !include_prepared_closing {
            return Ok(None);
        }
        Ok(Some(
            slot.body
                .as_ref()
                .ok_or(ResidentSeatError::StaleDirectory)?
                .process
                .pid
                .clone(),
        ))
    }

    /// The number of residents this owner holds.
    pub(crate) fn resident_count(&self) -> usize {
        self.index.len()
    }

    /// Visit every resident without allocating a PID staging vector.
    #[cfg(feature = "beam")]
    pub(crate) fn visit_residents(&self, mut visit: impl for<'resident> FnMut(&'resident Process)) {
        for slot in &self.arena {
            if let Some(body) = slot.body.as_deref() {
                visit(&body.process);
            }
        }
    }

    /// Visit every parked nonheap record beside its owned heap census.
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

    #[cfg(feature = "beam")]
    pub(crate) fn has_pending_process_trace_prefix(&self) -> bool {
        self.pending_action
            .order
            .iter()
            .chain(&self.pending_owner_exit.order)
            .any(|address| {
                if self.is_migration_address(*address) {
                    return true;
                }
                if self.prevalidate_address(*address).is_err()
                    && self.prevalidate_pending_owner_exit_address(*address).is_err()
                {
                    return false;
                }
                let body = self.resident_body(*address);
                let task_pending = match &body.execution {
                    ResidentExecution::Active(ActiveExecution::Beam(task)) => task
                        .pending_resident_materialization
                        .as_ref()
                        .is_some_and(
                            crate::task::PendingResidentMaterialization::has_pending_process_trace_prefix,
                        ),
                    _ => false,
                };
                task_pending
                    || body.pending_owner_exit.as_ref().is_some_and(
                        crate::process_kernel::PendingSelectedResidentTerminal::has_pending_trace_prefix,
                    )
            })
    }

    /// Whether any resident is indexed under `kind`.
    pub(crate) fn has_pending(&self, kind: PendingResidentKind) -> bool {
        self.first_local_pending(self.pending_index(kind)).is_some()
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
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact move-only retry owner without allocating on failure"
    )]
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
        if matches!(
            request.cause(),
            dreamvm_process::ResidentPostleaseReconcileCause::ReleaseSuspend { .. }
        ) && self.resident_body(address).process.pending_trap.is_some()
        {
            let trap = match self.prepare_pending_pid(route_key.pid(), PendingResidentKind::Trap) {
                Ok(trap) => trap,
                Err(_) => return Err(request),
            };
            // Publish before hold withdrawal. The drain revalidates remaining
            // holds, and commit cannot allocate after the semantic mutation.
            self.commit_prepared_pending(trap);
        }
        let (_, cause) = request.into_parts();
        Ok(PreparedResidentReconcile::Semantic { address, cause })
    }

    #[cfg(test)]
    pub(crate) fn stopped_len(&self) -> usize {
        self.index.len()
    }

    #[cfg(feature = "beam")]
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
        let key = self.pid_key(pid).ok_or(ResidentSeatError::ForeignPid)?;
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

        if self.pending_owner_exit.members.contains(&slot_id)
            && !self
                .pending_owner_exit
                .order
                .iter()
                .any(|pending| pending.slot == slot_id && pending.route.is_none())
        {
            return Err(ResidentSeatError::StaleDirectory);
        }

        if self.pending_service.members.contains(&slot_id)
            && !self
                .pending_service
                .order
                .iter()
                .any(|pending| pending.slot == slot_id && pending.route.is_none())
        {
            return Err(ResidentSeatError::StaleDirectory);
        }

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
        published.retain(|address| self.is_migration_address(*address));
        self.pending_index_mut(kind)
            .restore_drained_storage(published);
        pids
    }

    /// Count one purpose-bound pending index without disturbing its storage.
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
    pub(crate) fn pending_action_front_pid(&self) -> Option<Pid> {
        let address = self.first_local_pending(&self.pending_action)?;
        self.prevalidate_address(address)
            .expect("an indexed resident Action retains its exact generation");
        Some(self.resident_body(address).process.pid.clone())
    }

    /// Observe the FIFO front of the owner-exit retry index without claiming
    /// either resident half.
    pub(crate) fn pending_owner_exit_front(&self) -> Option<(&Pid, u64)> {
        let address = self.first_local_pending(&self.pending_owner_exit)?;
        self.prevalidate_pending_owner_exit_address(address)
            .expect("an indexed owner-exit retry retains its exact authority");
        let body = self.resident_body(address);
        let pending = body
            .pending_owner_exit
            .as_ref()
            .expect("an indexed owner-exit retry retains its attachment");
        Some((&body.process.pid, pending.retry_not_before_ms()))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn pending_owner_exit_schedule_state(
        &self,
        pid: &Pid,
    ) -> Option<(DirectoryGeneration, bool, bool)> {
        let address = self
            .pending_owner_exit
            .order
            .iter()
            .copied()
            .find(|address| {
                self.prevalidate_pending_owner_exit_address(*address)
                    .is_ok()
                    && self.resident_body(*address).process.pid == *pid
            })?;
        self.resident_body(address)
            .pending_owner_exit
            .as_ref()
            .map(crate::process_kernel::PendingSelectedResidentTerminal::schedule_exit_state)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn set_pending_owner_exit_schedule_entry(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        published: bool,
    ) {
        let address = self
            .pending_owner_exit
            .order
            .iter()
            .copied()
            .find(|address| {
                address.directory == generation
                    && self
                        .prevalidate_pending_owner_exit_address(*address)
                        .is_ok()
                    && self.resident_body(*address).process.pid == *pid
            });
        let Some(address) = address else {
            return;
        };
        if let Some(pending) = self.resident_body_mut(address).pending_owner_exit.as_mut() {
            pending.set_schedule_exit_entry(published);
        }
    }

    /// Observe the phase of the exact canonical owner-exit holder.
    pub(crate) fn pending_owner_exit_is_admission(&self, pid: &Pid) -> bool {
        self.pending_owner_exit.order.iter().any(|address| {
            self.prevalidate_pending_owner_exit_address(*address)
                .is_ok()
                && self.resident_body(*address).process.pid == *pid
                && matches!(
                    self.resident_body(*address).pending_owner_exit,
                    Some(crate::process_kernel::PendingSelectedResidentTerminal::Admission(_))
                )
        })
    }

    /// Whether the indexed owner-exit front already owns its directory close.
    pub(crate) fn pending_owner_exit_front_is_closing(&self) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.first_local_pending(&self.pending_owner_exit) else {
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
    pub(crate) fn pending_owner_exit_earliest_deadline(&self) -> Option<u64> {
        self.pending_owner_exit
            .order
            .iter()
            .filter(|address| !self.is_migration_address(**address))
            .map(|address| {
                self.prevalidate_pending_owner_exit_address(*address)
                    .expect("an indexed owner-exit retry retains its exact authority");

                self.resident_body(*address)
                    .pending_owner_exit
                    .as_ref()
                    .expect("an indexed owner-exit retry retains its attachment")
                    .retry_not_before_ms()
            })
            .min()
    }

    /// Make one inventoried owner exit immediately eligible after its
    /// pre-callback receive event becomes durable.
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
    #[cfg(any(feature = "beam", test))]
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

    #[cfg(feature = "beam")]
    pub(crate) fn take_pending_relationship_trace(
        &mut self,
        pid: &Pid,
    ) -> Result<
        Option<crate::process_kernel::PreparedSelectedRelationshipTrace>,
        (
            ResidentSeatError,
            Option<crate::process_kernel::PreparedSelectedRelationshipTrace>,
        ),
    > {
        self.claim_current_thread().map_err(|error| (error, None))?;
        let Some(mut lease) = self.lease_pid(pid).map_err(|error| (error, None))? else {
            return Ok(None);
        };
        let trace = lease.body_mut().pending_relationship_trace.take();
        match lease.restore_origin() {
            Ok(()) => Ok(trace),
            Err(error) => Err((error, trace)),
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn retain_pending_relationship_trace(
        &mut self,
        pid: &Pid,
        source: &mut Option<crate::process_kernel::PreparedSelectedRelationshipTrace>,
    ) -> Result<(), ResidentSeatError> {
        self.claim_current_thread()?;
        let Some(mut lease) = self.lease_pid(pid)? else {
            return Err(ResidentSeatError::StaleDirectory);
        };
        assert!(
            lease.body().pending_relationship_trace.is_none(),
            "one Service owns one relationship trace front"
        );
        // Validate the only fallible restoration edge before transferring the
        // resource-bearing source into the exact resident body.
        if let LeaseOrigin::Queued(gap) = lease.origin {
            let slot = lease.address.slot;
            lease.store_mut().prevalidate_withdrawn_gap(slot, gap)?;
        }
        lease.body_mut().pending_relationship_trace = source.take();
        lease
            .restore_origin()
            .expect("the validated origin remains unchanged during source attachment");
        Ok(())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn resident_has_pending_relationship_trace(
        &mut self,
        pid: &Pid,
    ) -> Result<bool, ResidentSeatError> {
        self.claim_current_thread()?;
        let Some(address) = self.observe(pid)? else {
            return Ok(false);
        };
        // Retain the lease's complete admission and error order without
        // withdrawing the body or changing its run-lane membership.
        self.prevalidate_lease(address)?;
        Ok(self
            .resident_body(address)
            .pending_relationship_trace
            .is_some())
    }

    /// Whether one exact live resident already has a service retry authority.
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
    #[cfg(feature = "beam")]
    pub(crate) fn resident_has_pending_action(&self, pid: &Pid) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.observe(pid)? else {
            return Ok(false);
        };
        self.prevalidate_address(address)?;
        Ok(self.pending_action.members.contains(&address.slot))
    }

    /// Whether one exact live resident owns a receive-removal cutoff.
    #[cfg(feature = "beam")]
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
    pub(crate) fn resident_has_pending_owner_exit(
        &self,
        pid: &Pid,
    ) -> Result<bool, ResidentSeatError> {
        self.resident_has_pending_owner_exit_observed(pid, None)
    }

    /// [`Self::resident_has_pending_owner_exit`] for a caller that observed
    /// `address` in this same call and needs no second observation.
    pub(crate) fn resident_has_pending_owner_exit_observed(
        &self,
        pid: &Pid,
        observed: Option<ResidentAddress>,
    ) -> Result<bool, ResidentSeatError> {
        let key = self.pid_key(pid).ok_or(ResidentSeatError::ForeignPid)?;
        let Some(slot_id) = self.index.get(&key).copied() else {
            return Ok(false);
        };
        let slot = self
            .arena
            .get(slot_id.index())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if slot.key != key {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let body = slot
            .body
            .as_ref()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if body.process.pid != *pid {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let closing = body
            .pending_owner_exit
            .as_ref()
            .and_then(crate::process_kernel::PendingSelectedResidentTerminal::prepared_closing)
            .or(body.deferred_owner_exit.as_ref());
        if let Some(prepared) = closing {
            let closing = prepared.closing_resident();
            if closing.address.slot != slot_id || closing.address.key != key {
                return Err(ResidentSeatError::StaleDirectory);
            }
            self.prevalidate_closing_installed(
                closing.address,
                closing,
                prepared.closing_owner_exit(),
            )?;
            return Ok(true);
        }
        if slot.closing_parked {
            let directory = slot
                .directory_generation
                .ok_or(ResidentSeatError::StaleDirectory)?;
            if body.process.generation_claim().is_some()
                || self
                    .directory
                    .directory_generation(&body.process.pid)
                    .is_some()
                || !body.execution.attachments_match(
                    &self.identity_domain,
                    &body.process.pid,
                    directory,
                )
            {
                return Err(ResidentSeatError::StaleDirectory);
            }
            return Ok(true);
        }
        let address = match observed {
            Some(address) => address,
            None => {
                let Some(address) = self.observe(pid)? else {
                    return Ok(false);
                };
                self.prevalidate_address(address)?;
                address
            }
        };
        let body = self.resident_body(address);
        Ok(self.pending_owner_exit.members.contains(&address.slot)
            || body.pending_owner_exit.is_some()
            || body.deferred_owner_exit.is_some()
            || matches!(body.process.status, ProcessStatus::Exiting(_)))
    }

    /// Observe the exact FIFO front without withdrawing its retry authority.
    pub(crate) fn pending_service_front(&self) -> Option<PendingResidentServiceObservation> {
        let address = self.first_local_pending(&self.pending_service)?;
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
    pub(crate) fn pending_service_earliest_deadline(&self) -> Option<u64> {
        self.pending_service
            .order
            .iter()
            .filter(|address| !self.is_migration_address(**address))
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
    #[cfg(any(feature = "beam", test))]
    pub(crate) fn rotate_pending_service_front(&mut self) {
        self.rotate_local_pending(PendingResidentKind::Service);
    }

    /// Re-arm and rotate the still-indexed resident-service front.
    pub(crate) fn renew_pending_service_front(
        &mut self,
        observed: &PendingResidentServiceObservation,
        attempt: u8,
        retry_not_before_ms: u64,
    ) -> Result<(), ResidentSeatError> {
        let address = self
            .first_local_pending(&self.pending_service)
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
        self.rotate_local_pending(PendingResidentKind::Service);
        Ok(())
    }

    /// Retire one successfully completed resident-service front.
    pub(crate) fn complete_pending_service_front(
        &mut self,
        observed: &PendingResidentServiceObservation,
    ) -> Result<bool, ResidentSeatError> {
        let Some(address) = self.first_local_pending(&self.pending_service) else {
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
    pub(crate) fn rotate_pending_owner_exit_front(&mut self) {
        self.rotate_local_pending(PendingResidentKind::OwnerExit);
    }

    /// Claim one pending owner-exit resident and its retained reinsert capacity.
    ///
    /// The address is validated before it leaves the index. If lease
    /// acquisition rejects, the exact address is restored through the capacity
    /// reserved by its original insertion.
    pub(crate) fn claim_pending_owner_exit_front(
        &mut self,
    ) -> Result<Option<(RunLease<'_>, PreparedPendingResident)>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let Some(address) = self.first_local_pending(&self.pending_owner_exit) else {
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

    /// Withdraw one exact due owner-exit purpose without rotating other retries.
    #[cfg(feature = "beam")]
    pub(crate) fn claim_pending_owner_exit_pid(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        now_ms: u64,
    ) -> Result<Option<(RunLease<'_>, PreparedPendingResident)>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let Some(address) = self.observe(pid)? else {
            return Ok(None);
        };
        if address.directory != generation {
            return Err(ResidentSeatError::StaleDirectory);
        }
        if !self.pending_owner_exit.members.contains(&address.slot) {
            return Ok(None);
        }
        self.prevalidate_pending_owner_exit_address(address)?;
        let pending = self
            .resident_body(address)
            .pending_owner_exit
            .as_ref()
            .expect("an indexed owner exit retains its purpose");
        if pending.retry_not_before_ms() > now_ms {
            return Ok(None);
        }
        self.next_lease_generation
            .0
            .checked_add(1)
            .ok_or(ResidentSeatError::LeaseGenerationExhausted)?;
        let mut lease = self.lease_prevalidated(address);
        lease.store_mut().pending_owner_exit.remove(address.slot);
        let retry = PreparedPendingResident {
            address,
            kind: PendingResidentKind::OwnerExit,
            insert: true,
        };
        Ok(Some((lease, retry)))
    }

    fn pending_index(&self, kind: PendingResidentKind) -> &PendingResidentIndex {
        match kind {
            PendingResidentKind::Spawn => &self.pending_spawn,
            PendingResidentKind::Introspect => &self.pending_introspect,
            PendingResidentKind::Trap => &self.pending_trap,
            PendingResidentKind::OwnerExit => &self.pending_owner_exit,
            PendingResidentKind::Service => &self.pending_service,
            PendingResidentKind::Action => &self.pending_action,
        }
    }

    fn pending_index_mut(&mut self, kind: PendingResidentKind) -> &mut PendingResidentIndex {
        match kind {
            PendingResidentKind::Spawn => &mut self.pending_spawn,
            PendingResidentKind::Introspect => &mut self.pending_introspect,
            PendingResidentKind::Trap => &mut self.pending_trap,

            PendingResidentKind::OwnerExit => &mut self.pending_owner_exit,

            PendingResidentKind::Service => &mut self.pending_service,

            PendingResidentKind::Action => &mut self.pending_action,
        }
    }

    fn remove_pending_slot(&mut self, slot: SlotId) {
        self.pending_spawn.remove(slot);
        self.pending_introspect.remove(slot);
        self.pending_trap.remove(slot);

        self.pending_owner_exit.remove(slot);

        self.pending_service.remove(slot);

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
        slot.closing_parked = false;
        slot.membership = Membership::Vacant {
            free_next: self.free_head,
        };
        self.free_head = address.slot;
        self.maybe_trim_vacant_tail();
    }

    /// Reclaim trailing vacant arena slots after burst retirements while
    /// keeping small steady-state free-list churn allocation-free.
    fn maybe_trim_vacant_tail(&mut self) {
        const MIN_RETAINED_SLOTS: usize = 64;
        if self.arena.len() <= MIN_RETAINED_SLOTS {
            return;
        }
        let occupied = self.index.len();
        if self.arena.len() <= occupied.saturating_mul(2).max(MIN_RETAINED_SLOTS) {
            return;
        }
        let mut new_len = self.arena.len();
        while new_len > 0
            && matches!(
                self.arena[new_len - 1].membership,
                Membership::Vacant { .. }
            )
        {
            new_len -= 1;
        }
        let popped = self.arena.len() - new_len;
        if popped == 0 {
            return;
        }
        if new_len > 0
            && popped < MIN_RETAINED_SLOTS
            && self.arena.len() < occupied.saturating_mul(4).max(MIN_RETAINED_SLOTS * 2)
        {
            return;
        }
        self.arena.truncate(new_len);
        self.free_head = SlotId::NONE;
        for index in (0..new_len).rev() {
            if matches!(self.arena[index].membership, Membership::Vacant { .. }) {
                let slot_id =
                    SlotId(u32::try_from(index).expect("surviving arena slot index fits"));
                self.arena[index].membership = Membership::Vacant {
                    free_next: self.free_head,
                };
                self.free_head = slot_id;
            }
        }
        let target_capacity = new_len.saturating_mul(2).max(MIN_RETAINED_SLOTS);
        if new_len == 0 {
            self.arena.shrink_to_fit();
        } else if self.arena.capacity() > target_capacity.saturating_mul(2) {
            self.arena.shrink_to(target_capacity);
        }
    }

    #[cfg(any(test, feature = "beam"))]
    pub(crate) fn dequeue(&mut self) -> Result<Option<RunLease<'_>>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let Some((lane, head)) = [QueueLane::Max, QueueLane::High, QueueLane::Normal]
            .into_iter()
            .find_map(|lane| self.first_queued_in_lane(lane).map(|head| (lane, head)))
        else {
            return Ok(None);
        };
        self.next_lease_generation
            .0
            .checked_add(1)
            .ok_or(ResidentSeatError::LeaseGenerationExhausted)?;
        let plan = self.prevalidate_dequeue(lane, head)?;
        self.apply_rotations(plan.rotations);
        debug_assert_eq!(self.first_queued_in_lane(lane), Some(plan.address.slot));
        Ok(Some(self.lease_prevalidated(plan.address)))
    }

    /// Keep explicitly bound processes queued while their scheduler is offline.
    /// Unbound residents remain eligible until complete physical handoff exists.
    #[cfg(feature = "beam")]
    pub(crate) fn dequeue_online(
        &mut self,
        online_count: usize,
    ) -> Result<Option<RunLease<'_>>, ResidentSeatError> {
        if self.home < online_count {
            return self.dequeue();
        }
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        // Original queue membership remains untouched until evacuation or
        // explicit binding restoration. An offline home admits no new slot.
        Ok(None)
    }

    /// Select original admitted work without rotating or removing paused entries.
    /// Every coordinate is requalified by the ordinary queued lease transaction.
    #[cfg(feature = "beam")]
    pub(crate) fn dequeue_trace_lifecycle_progress(
        &mut self,
    ) -> Result<Option<RunLease<'_>>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        for lane in [QueueLane::Max, QueueLane::High, QueueLane::Normal] {
            let mut next = self.lanes[lane.index()].head;
            while next != SlotId::NONE {
                let membership = self.arena[next.index()].membership;
                let Some(gap) = membership.linked_gap() else {
                    return Err(ResidentSeatError::StaleDirectory);
                };
                if gap.lane != lane {
                    return Err(ResidentSeatError::StaleDirectory);
                }
                self.prevalidate_gap(next, gap)?;
                if matches!(membership, Membership::Migrating { .. }) {
                    next = gap.next;
                    continue;
                }
                let address = self.current_address(next)?;
                let body = self.arena[next.index()]
                    .body
                    .as_ref()
                    .ok_or(ResidentSeatError::StaleDirectory)?;
                let accepted = match &body.execution {
                    ResidentExecution::Active(ActiveExecution::Beam(task)) => task
                        .pending_resident_materialization.as_ref()
                        .is_some_and(crate::task::PendingResidentMaterialization::needs_trace_lifecycle_progress),
                    _ => false,
                };
                if accepted {
                    return self.lease(address).map(Some);
                }
                next = gap.next;
            }
        }
        Ok(None)
    }

    pub(crate) fn lease(
        &mut self,
        address: ResidentAddress,
    ) -> Result<RunLease<'_>, ResidentSeatError> {
        self.prevalidate_lease(address)?;
        Ok(self.lease_prevalidated(address))
    }

    /// Qualify an ordinary lease without withdrawing its resident body.
    fn prevalidate_lease(&self, address: ResidentAddress) -> Result<(), ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        self.prevalidate_address(address)?;
        self.prevalidate_lease_membership(address)
    }

    fn prevalidate_lease_membership(
        &self,
        address: ResidentAddress,
    ) -> Result<(), ResidentSeatError> {
        let origin = match self.arena[address.slot.index()].membership {
            Membership::Parked => LeaseOrigin::Parked,
            Membership::Queued(gap) => LeaseOrigin::Queued(gap),
            _ => return Err(ResidentSeatError::StaleDirectory),
        };
        self.next_lease_generation
            .0
            .checked_add(1)
            .ok_or(ResidentSeatError::LeaseGenerationExhausted)?;
        if let LeaseOrigin::Queued(gap) = origin {
            self.prevalidate_gap(address.slot, gap)?;
        }
        Ok(())
    }

    /// Validate a Closing claim retained by the completed slot outside the Store.
    #[cfg(feature = "beam")]
    pub(crate) fn validate_completed_slot_closing(
        &self,
        pid: &Pid,
        prepared: &crate::process_kernel::PreparedSelectedResidentTerminal,
    ) -> Result<(), ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        if prepared.pid() != pid {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let closing = prepared.closing_resident();
        self.prevalidate_closing_installed(closing.address, closing, prepared.closing_owner_exit())
    }

    /// Lease one parked selected resident whose directory is already closing.
    ///
    /// Ordinary PID lookup is intentionally unavailable after the close claim.
    /// This path therefore accepts only the pre-claim Store address joined to
    /// the lower owner-exit's exact `ResidentCloseClaim`.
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
    pub(crate) fn lease_deferred_selected_closing(
        &mut self,
        pid: &Pid,
    ) -> Result<Option<RunLease<'_>>, ResidentSeatError> {
        self.require_home()?;
        if self.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        let Some(key) = self.pid_key(pid) else {
            return Ok(None);
        };
        if !self.index.contains_key(&key) {
            return Ok(None);
        }
        let address = self.deferred_selected_closing_address(pid)?;
        let prepared = self.arena[address.slot.index()]
            .body
            .as_ref()
            .expect("the deferred address retains its body")
            .deferred_owner_exit
            .as_ref()
            .expect("the deferred address retains its close");
        self.prevalidate_closing_installed(
            address,
            prepared.closing_resident(),
            prepared.closing_owner_exit(),
        )?;
        Ok(Some(self.lease_prevalidated(address)))
    }

    /// Whether this exact indexed PID still owns a deferred close.
    ///
    /// This observation mints no lease or close authority. Admission still
    /// validates the complete retained claim before withdrawing its body.
    pub(crate) fn has_deferred_selected_close(&self, pid: &Pid) -> bool {
        let Some(key) = self.pid_key(pid) else {
            return false;
        };
        self.index
            .get(&key)
            .and_then(|slot| self.arena[slot.index()].body.as_ref())
            .is_some_and(|body| body.process.pid == *pid && body.deferred_owner_exit.is_some())
    }

    fn deferred_selected_closing_address(
        &self,
        pid: &Pid,
    ) -> Result<ResidentAddress, ResidentSeatError> {
        let key = self.pid_key(pid).ok_or(ResidentSeatError::StaleDirectory)?;
        let slot = self
            .index
            .get(&key)
            .copied()
            .ok_or(ResidentSeatError::StaleDirectory)?;
        let body = self
            .arena
            .get(slot.index())
            .ok_or(ResidentSeatError::StaleDirectory)?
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
        // The retained close withdrew Live routing. Its original claim, not
        // current_address's ordinary route lookup, qualifies this completion.
        let address = prepared.closing_resident().address;
        if address.slot != slot || address.key != key {
            return Err(ResidentSeatError::StaleDirectory);
        }
        self.prevalidate_closing_installed(
            address,
            prepared.closing_resident(),
            prepared.closing_owner_exit(),
        )?;
        Ok(address)
    }

    /// Reclaim one exact unwind-restored body for an explicit disposition.
    ///
    /// Ordinary dequeue remains blocked while any recovery is pending. The
    /// scheduler must either restore the saved membership or reclaim the exact
    /// address and select a fresh parked, queued, or terminal disposition.
    #[cfg(all(test, any(feature = "beam", feature = "test-observability")))]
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
        self.arena[address.slot.index()].closing_parked = false;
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

    #[cfg(any(test, feature = "beam"))]
    fn prevalidate_dequeue(
        &self,
        lane: QueueLane,
        head: SlotId,
    ) -> Result<DequeuePlan, ResidentSeatError> {
        let Membership::Queued(head_gap) = self.arena[head.index()].membership else {
            return Err(ResidentSeatError::StaleDirectory);
        };
        if head_gap.lane != lane {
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
            let mut previous = head_gap.prev;
            loop {
                let membership = self.arena[slot.index()].membership;
                let Some(gap) = membership.linked_gap() else {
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
                #[cfg(feature = "beam")]
                if matches!(membership, Membership::Migrating { .. })
                    || self.binding_requires_transfer(slot)
                {
                    if gap.next == SlotId::NONE {
                        break;
                    }
                    previous = slot;
                    slot = gap.next;
                    continue;
                }
                let address = if selected_count == 1 && slot == head {
                    head_address
                } else {
                    self.current_address(slot)?
                };
                if gap.schedule_count == selected_count {
                    if rotations > 0 {
                        let tail = self.lanes[lane.index()].tail;
                        let Some(tail_gap) = self.arena[tail.index()].membership.linked_gap()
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
        self.prevalidate_address_with_runtime(address, None)
    }

    /// Requalify the slot-local coordinates of `address`, without the route.
    fn prevalidate_address_local(&self, address: ResidentAddress) -> Result<(), ResidentSeatError> {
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
        Ok(())
    }

    fn prevalidate_address_with_runtime(
        &self,
        address: ResidentAddress,
        _runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
    ) -> Result<(), ResidentSeatError> {
        self.prevalidate_address_local(address)?;
        (self.current_address(address.slot)? == address)
            .then_some(())
            .ok_or(ResidentSeatError::StaleDirectory)
    }

    fn prevalidate_extracted(
        &self,
        address: ResidentAddress,
        body: &ResidentBody,
    ) -> Result<(), ResidentSeatError> {
        self.prevalidate_extracted_with_runtime(address, body, None)
    }

    fn prevalidate_extracted_with_runtime(
        &self,
        address: ResidentAddress,
        body: &ResidentBody,
        runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
    ) -> Result<(), ResidentSeatError> {
        self.prevalidate_extracted_local_with_runtime(address, body, runtime_owner)?;
        if let Some(claim) = body.process.generation_claim() {
            if claim.generation() != address.directory
                || claim.home().map(|_| claim.route_epoch()) != address.route
                || claim.home().is_some_and(|home| home != self.home)
            {
                return Err(ResidentSeatError::StaleDirectory);
            }
            return Ok(());
        }
        // A terminal may have consumed the live claim before parking its
        // body. Only its retained selected close can replace that authority.
        let prepared = body
            .pending_owner_exit
            .as_ref()
            .and_then(crate::process_kernel::PendingSelectedResidentTerminal::prepared_closing)
            .or(body.deferred_owner_exit.as_ref())
            .ok_or(ResidentSeatError::StaleDirectory)?;
        if prepared.closing_resident().address != address
            || !prepared.closing_owner_exit().matches_resident_close(
                &self.directory,
                &body.process.pid,
                address.directory,
            )
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    #[cfg(feature = "beam")]
    fn prevalidate_extracted_local(
        &self,
        address: ResidentAddress,
        body: &ResidentBody,
    ) -> Result<(), ResidentSeatError> {
        self.prevalidate_extracted_local_with_runtime(address, body, None)
    }

    fn prevalidate_extracted_local_with_runtime(
        &self,
        address: ResidentAddress,
        body: &ResidentBody,
        runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
    ) -> Result<(), ResidentSeatError> {
        #[cfg(debug_assertions)]
        let runtime_owner = runtime_owner.or(self.runtime_owner.as_ref());
        #[cfg(not(debug_assertions))]
        let _ = (body, runtime_owner);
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
        #[cfg(debug_assertions)]
        {
            let pid = &body.process.pid;
            debug_assert_eq!(
                ResidentKey::from_pid_with_runtime(&self.identity_domain, pid, runtime_owner,),
                Some(address.key)
            );
        }
        Ok(())
    }

    #[cfg(feature = "beam")]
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
            #[cfg(feature = "beam")]
            Membership::Migrating { .. } => {
                return Err(ResidentSeatError::StaleDirectory);
            }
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
        if self.pid_key(pid) != Some(address.key)
            || !owner_exit.matches_resident_close(&self.directory, pid, address.directory)
            || !body
                .execution
                .attachments_match(&self.identity_domain, pid, address.directory)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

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
        if self.pid_key(pid) != Some(address.key)
            || !owner_exit.matches_resident_close(&self.directory, pid, address.directory)
            || !body
                .execution
                .attachments_match(&self.identity_domain, pid, address.directory)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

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
        if self.pid_key(pid) != Some(address.key)
            || !claim.matches(&self.directory, pid, address.directory)
            || !body
                .execution
                .attachments_match(&self.identity_domain, pid, address.directory)
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        Ok(())
    }

    #[cfg(any(test, feature = "beam"))]
    fn apply_rotations(&mut self, rotations: usize) {
        for _ in 0..rotations {
            let slot_id = self
                .first_queued_in_lane(QueueLane::Normal)
                .expect("a dry-validated rotation retains eligible work");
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
            let Some(gap) = self.arena[endpoint.index()].membership.linked_gap() else {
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
            let Some(mut gap) = self.arena[tail.index()].membership.linked_gap() else {
                panic!("a run lane tail must be queued")
            };
            gap.next = slot_id;
            self.arena[tail.index()].membership.replace_linked_gap(gap);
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
            let Some(mut gap) = self.arena[head.index()].membership.linked_gap() else {
                panic!("a run lane head must be queued")
            };
            gap.prev = slot_id;
            self.arena[head.index()].membership.replace_linked_gap(gap);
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
        if self.arena[slot_id.index()].membership.linked_gap() != Some(gap) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let lane = &self.lanes[gap.lane.index()];
        if gap.prev == SlotId::NONE {
            if lane.head != slot_id {
                return Err(ResidentSeatError::StaleDirectory);
            }
        } else {
            let Some(previous) = self.arena[gap.prev.index()].membership.linked_gap() else {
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
            let Some(next) = self.arena[gap.next.index()].membership.linked_gap() else {
                return Err(ResidentSeatError::StaleDirectory);
            };
            if next.lane != gap.lane || next.prev != slot_id {
                return Err(ResidentSeatError::StaleDirectory);
            }
        }
        Ok(())
    }

    fn unlink_queued_prevalidated(&mut self, slot_id: SlotId) {
        let counted = matches!(
            self.arena[slot_id.index()].membership,
            Membership::Queued(_)
        );
        let Some(gap) = self.arena[slot_id.index()].membership.linked_gap() else {
            panic!("only prevalidated queued membership can be unlinked")
        };
        let lane = gap.lane.index();
        if gap.prev == SlotId::NONE {
            self.lanes[lane].head = gap.next;
        } else if let Some(mut previous) = self.arena[gap.prev.index()].membership.linked_gap() {
            previous.next = gap.next;
            self.arena[gap.prev.index()]
                .membership
                .replace_linked_gap(previous);
        }
        if gap.next == SlotId::NONE {
            self.lanes[lane].tail = gap.prev;
        } else if let Some(mut next) = self.arena[gap.next.index()].membership.linked_gap() {
            next.prev = gap.prev;
            self.arena[gap.next.index()]
                .membership
                .replace_linked_gap(next);
        }
        self.arena[slot_id.index()].membership = Membership::Parked;
        if counted {
            let previous = self.queued_depth.fetch_sub(1, Ordering::Release);
            assert!(previous > 0, "queued depth cannot underflow");
        }
    }

    fn restore_recovery_body(
        &mut self,
        address: ResidentAddress,
        lease_generation: LeaseGeneration,
        origin: LeaseOrigin,
        body: ResidentBodyOwner,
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
            let Some(previous) = self.arena[gap.prev.index()].membership.linked_gap() else {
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
            let Some(next) = self.arena[gap.next.index()].membership.linked_gap() else {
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
            let Some(previous) = self.arena[gap.prev.index()].membership.linked_gap() else {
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
            let Some(next) = self.arena[gap.next.index()].membership.linked_gap() else {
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
        } else if let Some(mut previous) = self.arena[gap.prev.index()].membership.linked_gap() {
            previous.next = slot_id;
            self.arena[gap.prev.index()]
                .membership
                .replace_linked_gap(previous);
        }
        if gap.next == SlotId::NONE {
            self.lanes[gap.lane.index()].tail = slot_id;
        } else if let Some(mut next) = self.arena[gap.next.index()].membership.linked_gap() {
            next.prev = slot_id;
            self.arena[gap.next.index()]
                .membership
                .replace_linked_gap(next);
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
                current_thread_id(),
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
    body: Option<ResidentBodyOwner>,
    _thread_bound: PhantomData<Rc<()>>,
}

/// Rollback-armed claim of one selected pending BEAM intent.
///
/// The resident remains withdrawn and temporarily carries the zero-task
/// execution shape while the child heap imports the intent's immutable roles.
/// Dropping an uncommitted claim restores both the exact move-only intent and
/// its original FIFO-front membership without allocation.
#[cfg(feature = "beam")]
pub(crate) struct PendingBeamIntentClaim<'claim, 'store> {
    lease: &'claim mut RunLease<'store>,
    intent: Option<SpawnIntent>,
    storage: Option<PreparedPendingPlanStorage>,
    seq_trace: Option<PendingBeamSeqTrace>,
    pending: Option<PreparedPendingResident>,
}

#[cfg(feature = "beam")]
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

    pub(crate) fn take_seq_trace(&mut self) -> Option<PendingBeamSeqTrace> {
        self.seq_trace.take()
    }

    pub(crate) fn restore_seq_trace(&mut self, token: Option<PendingBeamSeqTrace>) {
        assert!(
            self.seq_trace.is_none(),
            "one pending child retains its inherited token once"
        );
        self.seq_trace = token;
    }

    pub(crate) fn seq_trace(&self) -> Option<&PendingBeamSeqTrace> {
        self.seq_trace.as_ref()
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

    pub(crate) fn commit(mut self, task: BeamTaskOwner) {
        assert!(
            self.intent.is_none(),
            "a committed pending-spawn claim consumed its move-only intent"
        );
        let prior = std::mem::replace(
            &mut self.lease.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::Beam(task)),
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
        let mut incident = None;
        catch_terminal_drop(self.seq_trace.take(), &mut incident);
        if let Some(incident) = incident {
            crate::host_attachment::retire_panic_contained(incident);
            tracing::warn!("contained pending child token retirement panic");
        }
        self.pending.take();
    }
}

#[cfg(feature = "beam")]
impl Drop for PendingBeamIntentClaim<'_, '_> {
    fn drop(&mut self) {
        let pending = self.pending.take();
        let Some(intent) = self.intent.take() else {
            return;
        };
        let prior = std::mem::replace(
            &mut self.lease.body_mut().execution,
            ResidentExecution::PendingSpawn(
                self.storage
                    .take()
                    .expect("rollback retains admitted storage")
                    .install(PendingPlan::Beam(intent, self.seq_trace.take())),
            ),
        );
        assert!(
            matches!(prior, ResidentExecution::Active(ActiveExecution::Taskless)),
            "pending-spawn rollback restores only its private zero-task shape"
        );
        if let Some(pending) = pending {
            self.lease.restore_pending_front(pending);
        }
    }
}

impl<'store> RunLease<'store> {
    /// Complete the original ordinary fold without restoring and reacquiring
    /// its resident between Action intake and Service settlement.
    #[cfg(all(feature = "beam", not(feature = "fault-inject")))]
    pub(crate) fn try_complete_ordinary_beam_signal_service(
        &mut self,
        state: &ProcessState,
        pid: &Pid,
        progress: &mut bool,
    ) -> Option<(u32, bool)> {
        let body = self.body();
        let scalar = body.process.inbox.has_single_selected_scalar_relationship();
        let alias = !scalar
            && body.process.resident_signal_fold_request().is_none()
            && body
                .process
                .inbox
                .single_selected_alias_reference()
                .is_some_and(|alias| {
                    body.process.flags.effective_trace_flags() & dreamvm_trace::flags::TRACE_RECEIVE
                        == 0
                        && !body.process.rare_opt().is_some_and(|rare| {
                            rare.alias_monitors_out.get(alias)
                                == Some(&dreamvm_process::AliasMonitorMode::ReplyDemonitor)
                        })
                        && state.resolve_alias(alias).as_ref() == Some(pid)
                });
        if body.ordinary_beam_signal_wakeup(true).is_none()
            || !body
                .pending_service
                .is_some_and(|service| service.kind == PendingResidentServiceKind::General)
            || body.process.receive_timed_out.is_some()
            || (body.process.has_pending_signals() && !(scalar || alias))
        {
            return None;
        }
        let mut folded = false;
        let mut control_fetch = false;
        let completed = self
            .with_active_beam_state(|scope| {
                let (task, _encode_fenced, mut resident) = scope.into_parts();
                // Use the same guarded empty probe as intake. A later source
                // keeps its new arrival notice rather than joining this prefix.
                if let Some(owner) = resident.process_mut().take_arrival_owner_claim() {
                    let mut drain =
                        dreamvm_process::ArrivalIngress::begin_guarded_resident_drain(owner);
                    if let Some(front) = drain.claim_front() {
                        resident
                            .process_mut()
                            .restore_arrival_owner_claim(front.restore_and_take_owner_claim());
                        return None;
                    }
                    if resident.has_current_pending_action() {
                        resident.complete_current_pending_action();
                    }
                }
                if resident.process().has_pending_signals() {
                    let limit = task.reduction_accounting.open.then(|| {
                        let remaining = task.interp.fcalls.max(0) as u32;
                        dreamvm_process::SignalInvocationLimit {
                            preferred_reductions: remaining,
                            absolute_reductions: remaining,
                            receive_fetch: false,
                        }
                    });
                    let process = resident.process_mut();
                    process.begin_signal_invocation(limit);
                    if process.signal_invocation_yield(
                        true,
                        process.inbox.has_private_receive_candidate(),
                    ) {
                        return None;
                    }
                    if process.inbox.next_signal_fetches_outer_prefix(false) {
                        resident.begin_control_signal_fetch();
                        control_fetch = true;
                    }
                    if scalar {
                        if resident
                            .process_mut()
                            .try_fold_selected_scalar_relationship(false)
                            != Ok(true)
                        {
                            return None;
                        }
                    } else {
                        let process = resident.process_mut();
                        let dreamvm_process::ResidentSignalFoldAdmission::Accepted(request) =
                            process.admit_next_resident_signal_fold(false)
                        else {
                            return None;
                        };
                        let Ok(dreamvm_process::ResidentSignalFoldSnapshot::AliasMessage {
                            alias,
                            ..
                        }) = process.resident_signal_fold_snapshot(request)
                        else {
                            return None;
                        };
                        // Recheck at the canonical fold decision point. A stale
                        // source remains in its holder for off-loan retirement.
                        if state.resolve_alias(&alias).as_ref() != Some(pid) {
                            return None;
                        }
                        let Ok(message) = process.resident_signal_fold_alias_message_word(request)
                        else {
                            return None;
                        };
                        let Ok(publication) = process
                            .reserve_resident_signal_fold_message_publication(request, false, None)
                        else {
                            return None;
                        };
                        // Share the live receiver transaction, including its
                        // token, Fragment span, placement and publication epoch.
                        let units =
                            process.publish_resident_signal_fold(request, publication, message);
                        process.add_signal_count_units(2 + units);
                        state.consume_selected_reply_alias(&alias, pid);
                    }
                    folded = true;
                    resident
                        .process_mut()
                        .inbox
                        .promote_handled_receive_prefix();
                    if control_fetch {
                        if !resident.required_inbox_prefix_work_complete(false) {
                            return None;
                        }
                        task.interp
                            .refresh_receive_candidate_after_self_signal_drain(
                                &mut resident.process_mut().inbox,
                            )
                            .expect("ordinary signal service preserves its original receive seat");
                        resident.complete_required_inbox_prefix();
                    }
                }
                if resident.process().has_pending_signals()
                    || resident.process().has_staged_arrival()
                {
                    return None;
                }
                let process = resident.process_mut();
                if process.status == ProcessStatus::Waiting
                    && (process.synchronous_port_call || process.inbox.has_unscanned_message())
                {
                    process.status = ProcessStatus::Runnable;
                }
                Some(process.status == ProcessStatus::Runnable)
            })
            .ok()
            .flatten();
        *progress |= folded;
        let runnable = completed?;
        // A direct publication may already have converted the last signal
        // before an incident retained this Action. Its raw receipt still ends
        // at this drained invocation, even when this attempt folds nothing.
        let charge = self.body_mut().settle_signal_count_units();
        Some((charge, runnable))
    }

    #[cfg(all(feature = "beam", not(feature = "fault-inject")))]
    pub(crate) fn finish_ordinary_signal_service_membership(
        self,
        runnable: bool,
    ) -> Result<(), ResidentSeatError> {
        if self.origin_is_queued() || !runnable {
            self.restore_origin()
        } else {
            self.finish_queued(false);
            Ok(())
        }
    }

    #[cfg(all(feature = "beam", not(feature = "fault-inject")))]
    pub(crate) fn can_start_action_signal_service(&self) -> bool {
        self.body().pending_service.is_none() && self.store().pending_service.order.is_empty()
    }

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
    pub(crate) fn commit_selected_terminal_holder_reprojection(
        &mut self,
        expected: ResidentTerminalAttachment,
    ) -> Option<ResidentExecution> {
        self.body_mut()
            .execution
            .commit_selected_terminal_holder_reprojection(expected)
    }

    /// Park the actual fiber task and future before running its BEAM child.
    #[cfg(feature = "beam")]
    pub(crate) fn enter_fiber_apply(
        &mut self,
        task: Task,
        storage: Vec<Task>,
        mut parent_storage: Vec<crate::task::ProcessApplyParent>,
        caught: bool,
    ) {
        assert!(self.process().flags.is_fiber);
        assert_eq!(task.pid, self.process().pid);
        assert!(parent_storage.is_empty() && parent_storage.capacity() == 1);
        let future = self
            .process_mut()
            .pending_trap
            .take()
            .expect("the original fiber retains its suspended future");
        let child = BeamTaskOwner::refill(storage, task);
        let prior = std::mem::replace(
            &mut self.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::Beam(child)),
        );
        let ResidentExecution::Active(ActiveExecution::Beam(mut boot)) = prior else {
            unreachable!("only an actual boot task enters a fiber application")
        };
        assert!(boot.process_apply_parent.is_none());
        let dictionary = boot.interp.take_process_dictionary_for_home();
        parent_storage.push(crate::task::ProcessApplyParent {
            home: crate::task::ProcessApplyHome::Fiber { boot, future },
            caught,
            result: None,
        });
        let parent = parent_storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| panic!("one preadmitted original fiber parent"));
        let ResidentExecution::Active(ActiveExecution::Beam(child)) =
            &mut self.body_mut().execution
        else {
            unreachable!("the complete child retains the selected execution slot")
        };
        child.interp.install_process_dictionary_for_home(dictionary);
        child.process_apply_parent = Some(parent);
        // This flag denotes which future is currently in pending_trap. The
        // original coroutine is parked; child traps use ordinary BEAM routing.
        self.process_mut().flags.is_fiber = false;
        self.process_mut().status = ProcessStatus::Runnable;
    }

    /// Restore the exact original task and future without allocating a bank.
    #[cfg(feature = "beam")]
    pub(crate) fn leave_fiber_apply(&mut self) -> (Task, dreamvm_messaging::ProcessApplyResult) {
        assert!(self.process().pending_trap.is_none());
        let ResidentExecution::Active(ActiveExecution::Beam(child)) =
            &mut self.body_mut().execution
        else {
            unreachable!("a completed child retains its original parent")
        };
        let [mut parent] = *child
            .process_apply_parent
            .take()
            .expect("one original fiber parent");
        let crate::task::ProcessApplyHome::Fiber { mut boot, future } = parent.home else {
            unreachable!("the fiber return restores only its original coroutine")
        };
        boot.interp
            .install_process_dictionary_for_home(child.interp.take_process_dictionary_for_home());
        let prior = std::mem::replace(
            &mut self.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::Beam(boot)),
        );
        let ResidentExecution::Active(ActiveExecution::Beam(child)) = prior else {
            unreachable!()
        };
        let (task, _storage) = child.into_original_storage();
        self.process_mut().pending_trap = Some(future);
        self.process_mut().flags.is_fiber = true;
        self.process_mut().status = ProcessStatus::TrapWaiting;
        let crate::task::ProcessApplySettlement::Returned(result) = parent
            .result
            .take()
            .expect("one detached application terminal")
        else {
            unreachable!("an uncaught Fiber exception follows ordinary BEAM retirement")
        };
        (task, result)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn enter_callback_apply(
        &mut self,
        task: Task,
        storage: Vec<Task>,
        mut parent_storage: Vec<crate::task::ProcessApplyParent>,
        resume: crate::task::ProcessApplyResume,
    ) {
        assert!(!self.process().flags.is_fiber && self.process().pending_trap.is_none());
        assert_eq!(task.pid, self.process().pid);
        let child = BeamTaskOwner::refill(storage, task);
        let prior = std::mem::replace(
            &mut self.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::Beam(child)),
        );
        let ResidentExecution::Active(ActiveExecution::Beam(mut caller)) = prior else {
            unreachable!("a callback application retains its actual BEAM caller")
        };
        assert!(match &resume {
            crate::task::ProcessApplyResume::Native(_) =>
                caller.interp.has_parked_direct_process_bif_trap(),
            crate::task::ProcessApplyResume::DiagnosticQuery =>
                caller.has_pending_native_crash_report(),
        });
        let dictionary = caller.interp.take_process_dictionary_for_home();
        parent_storage.push(crate::task::ProcessApplyParent {
            home: crate::task::ProcessApplyHome::Callback {
                caller,
                resume: Some(resume),
            },
            caught: true,
            result: None,
        });
        let mut parent: Box<[crate::task::ProcessApplyParent; 1]> = parent_storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| panic!("one preadmitted callback parent"));
        let ResidentExecution::Active(ActiveExecution::Beam(child)) =
            &mut self.body_mut().execution
        else {
            unreachable!()
        };
        child.interp.install_process_dictionary_for_home(dictionary);
        let crate::task::ProcessApplyHome::Callback { caller, .. } = &mut parent[0].home else {
            unreachable!("one original callback caller")
        };
        child.swap_reduction_turn(caller);
        child.process_apply_parent = Some(parent);
        self.process_mut().status = ProcessStatus::Runnable;
    }

    #[cfg(feature = "beam")]
    pub(crate) fn leave_callback_apply(
        &mut self,
    ) -> (
        Task,
        dreamvm_messaging::ProcessApplyResult,
        crate::task::ProcessApplyResume,
    ) {
        assert!(self.process().pending_trap.is_none());
        let ResidentExecution::Active(ActiveExecution::Beam(child)) =
            &mut self.body_mut().execution
        else {
            unreachable!()
        };
        let [mut parent] = *child
            .process_apply_parent
            .take()
            .expect("one original callback parent");
        let crate::task::ProcessApplyHome::Callback {
            mut caller,
            mut resume,
        } = parent.home
        else {
            unreachable!()
        };
        caller
            .interp
            .install_process_dictionary_for_home(child.interp.take_process_dictionary_for_home());
        caller.swap_reduction_turn(child);
        let prior = std::mem::replace(
            &mut self.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::Beam(caller)),
        );
        let ResidentExecution::Active(ActiveExecution::Beam(child)) = prior else {
            unreachable!()
        };
        let (task, _storage) = child.into_original_storage();
        self.process_mut().status = ProcessStatus::Waiting;
        let crate::task::ProcessApplySettlement::Returned(result) = parent
            .result
            .take()
            .expect("one callback application terminal")
        else {
            unreachable!("a fatal callback child selects the original process terminal")
        };
        (
            task,
            result,
            resume.take().expect("one original callback continuation"),
        )
    }

    /// Attach the ordinary interpreter after withdrawing the exact native host.
    #[cfg(feature = "beam")]
    pub(crate) fn enter_rust_apply(
        &mut self,
        key: HostAttachmentKey,
        task: Task,
        storage: Vec<Task>,
    ) {
        assert!(
            matches!(self.body().execution, ResidentExecution::Active(ActiveExecution::RustHost(current)) if current == key)
        );
        assert_eq!(task.pid, self.process().pid);
        assert_eq!(
            task.process_apply_parent
                .as_ref()
                .map(|parent| &parent[0])
                .expect("same-pid child retains its parent")
                .rust_home_key()
                .expect("a Rust application retains its original host key"),
            key
        );
        self.body_mut().execution =
            ResidentExecution::Active(ActiveExecution::Beam(BeamTaskOwner::refill(storage, task)));
        self.process_mut().status = ProcessStatus::Runnable;
    }

    #[cfg(feature = "beam")]
    pub(crate) fn requires_rust_apply_terminal_restore(&self) -> bool {
        matches!(&self.body().execution, ResidentExecution::Active(ActiveExecution::Beam(task))
            if task.original_rust_apply_parent().is_some())
    }

    /// Restore the original native execution association after child loans end.
    #[cfg(feature = "beam")]
    pub(crate) fn leave_rust_apply(&mut self) -> (Task, crate::task::ProcessApplyParent) {
        let key = match &self.body().execution {
            ResidentExecution::Active(ActiveExecution::Beam(task)) => task
                .original_rust_apply_parent()
                .expect("same-pid child retains its parent")
                .rust_home_key()
                .expect("a Rust application retains its original host key"),
            _ => panic!("only an interpreted child can restore its native parent"),
        };
        let prior = std::mem::replace(
            &mut self.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::RustHost(key)),
        );
        let ResidentExecution::Active(ActiveExecution::Beam(task)) = prior else {
            unreachable!()
        };
        let (mut task, _storage) = task.into_original_storage();
        // A diagnostic child parks a terminal already selected by the original
        // Rust caller. Closing that child must not overwrite the caller's
        // completion or extract the inner result under this resident lease.
        // Any inner result remains in the retiring Task ancestry.
        let mut current = Some(&task);
        let mut diagnostic_terminal = false;
        while let Some(caller) = current {
            if caller.process_apply_parent.as_ref().is_some_and(|parent| {
                matches!(
                    &parent[0].home,
                    crate::task::ProcessApplyHome::Callback {
                        resume: Some(crate::task::ProcessApplyResume::DiagnosticQuery),
                        ..
                    }
                )
            }) {
                diagnostic_terminal = true;
                break;
            }
            current = caller.parked_apply_task();
        }
        if diagnostic_terminal {
            assert!(task.original_rust_apply_parent().is_some_and(|parent| {
                matches!(parent.result.as_ref(), Some(crate::task::ProcessApplySettlement::Terminal { completion, .. }) if completion.native_crash_report.is_some())
            }), "a diagnostic child retains its original selected report terminal");
        }
        let result = if diagnostic_terminal {
            None
        } else {
            task.process_apply_parent
                .as_mut()
                .expect("one applied child")[0]
                .result
                .take()
        };
        let mut parent = task.take_original_rust_apply_parent();
        if !diagnostic_terminal {
            assert!(
                parent.result.is_none(),
                "only the innermost child selects a terminal"
            );
            parent.result = result;
        }
        self.process_mut().status = ProcessStatus::Runnable;
        (task, parent)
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
    pub(crate) fn prepare_closing_resident(&self) -> PreparedClosingResident {
        self.prevalidate();
        PreparedClosingResident {
            address: self.address,
        }
    }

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

    /// Withdraw a root-free original birth source under this terminal's exact
    /// closing claim. Accepted-start result words remain interpreter roots.
    #[cfg(feature = "beam")]
    pub(crate) fn take_port_birth_retirement(
        &mut self,
        closing: &PreparedClosingResident,
        owner_exit: &dreamvm_process::PreparedSelectedOwnerExit,
    ) -> Option<crate::task::ResidentMaterializationSeat> {
        self.prevalidate_closing(closing, owner_exit)
            .expect("accepted start withdrawal retains the original close claim");
        let ResidentExecution::Active(ActiveExecution::Beam(task)) = &mut self.body_mut().execution
        else {
            return None;
        };
        let accepted = match task.pending_resident_materialization.as_ref() {
            Some(crate::task::PendingResidentMaterialization::ClassicBirth(_)) => true,
            Some(crate::task::PendingResidentMaterialization::RootlessTrace(source)) => {
                source.has_accepted_port_start_endpoint()
            }
            _ => false,
        };
        accepted.then(|| task.pending_resident_materialization.withdraw())
    }

    /// Withdraw only an accepted name mutation's remaining original trace cohort.
    #[cfg(feature = "beam")]
    pub(crate) fn take_committed_name_trace_retirement(
        &mut self,
        closing: &PreparedClosingResident,
        owner_exit: &dreamvm_process::PreparedSelectedOwnerExit,
    ) -> Option<crate::task::ResidentMaterializationSeat> {
        self.prevalidate_closing(closing, owner_exit)
            .expect("original name terminal claim");
        let ResidentExecution::Active(ActiveExecution::Beam(task)) = &mut self.body_mut().execution
        else {
            return None;
        };
        let committed = matches!(task.pending_resident_materialization.as_ref(),
            Some(crate::task::PendingResidentMaterialization::NameRegistry(pending))
                if pending.operation.is_none() && pending.port_home.is_none()
                    && pending.failure.is_none() && pending.next < pending.events.len());
        committed.then(|| task.pending_resident_materialization.withdraw())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn accepted_port_trace_receipts_pending(&mut self) -> bool {
        match &mut self.body_mut().execution {
            ResidentExecution::Active(ActiveExecution::Beam(task)) => task
                .pending_resident_materialization
                .as_mut()
                .is_some_and(
                    crate::task::PendingResidentMaterialization::accepted_port_trace_receipts_pending,
                ),
            _ => false,
        }
    }

    /// Prevalidate parking after the directory generation entered `Closing`.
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

    pub(crate) fn execution_kind(&self) -> ResidentExecutionKind {
        self.body().execution.kind()
    }

    /// Lend the same immutable pending birth plan during its terminal's
    /// taskless heap build, without inserting it into spawn discovery.
    #[cfg(feature = "beam")]
    pub(crate) fn claim_selected_birth_terminal_intent(
        &mut self,
    ) -> Result<PendingBeamIntentClaim<'_, 'store>, ResidentSeatError> {
        if !self.body().startup_cleanup.as_ref().is_some_and(|cleanup| {
            cleanup.matches(
                &self.process().pid,
                self.address.directory,
                ChildExecutionKind::BeamIntent,
            )
        }) || !matches!(
            self.body().execution.view(),
            ResidentExecutionView::PendingSpawn(PendingPlan::Beam(_, _))
        ) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let prior = std::mem::replace(
            &mut self.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::Taskless),
        );
        let ResidentExecution::PendingSpawn(plan) = prior else {
            unreachable!()
        };
        let (PendingPlan::Beam(intent, seq_trace), storage) = plan.into_parts() else {
            unreachable!()
        };
        Ok(PendingBeamIntentClaim {
            lease: self,
            intent: Some(intent),
            storage: Some(storage),
            seq_trace,
            pending: None,
        })
    }

    /// Claim the exact selected spawn FIFO front after all lease checks.
    #[cfg(feature = "beam")]
    pub(crate) fn claim_pending_beam_intent(
        &mut self,
    ) -> Result<PendingBeamIntentClaim<'_, 'store>, ResidentSeatError> {
        if !matches!(
            self.body().execution.view(),
            ResidentExecutionView::PendingSpawn(PendingPlan::Beam(_, _))
        ) {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let pending = self.take_pending_current(PendingResidentKind::Spawn);
        let prior = std::mem::replace(
            &mut self.body_mut().execution,
            ResidentExecution::Active(ActiveExecution::Taskless),
        );
        let ResidentExecution::PendingSpawn(plan) = prior else {
            unreachable!("the pending-spawn variant was checked before withdrawal")
        };
        let (PendingPlan::Beam(intent, seq_trace), storage) = plan.into_parts() else {
            unreachable!("the qualified pending plan remains a BEAM intent")
        };
        Ok(PendingBeamIntentClaim {
            lease: self,
            intent: Some(intent),
            storage: Some(storage),
            seq_trace,
            pending: Some(pending),
        })
    }

    /// Withdraw the current resident's exact pending-index entry after its
    /// lease has made every fallible ownership check.
    fn take_pending_current(&mut self, kind: PendingResidentKind) -> PreparedPendingResident {
        let address = self.address;
        assert_eq!(
            self.store()
                .first_local_pending(self.store().pending_index(kind)),
            Some(address),
            "a current pending claim retains the observed eligible FIFO front"
        );
        let pending = self.store_mut().pending_index_mut(kind);
        pending.remove(address.slot);
        PreparedPendingResident {
            address,
            kind,
            insert: true,
        }
    }

    fn remove_pending(&mut self, kind: PendingResidentKind) {
        let slot = self.address.slot;
        self.store_mut().pending_index_mut(kind).remove(slot);
    }

    /// Publish one pre-reserved pending membership while this resident stays
    /// withdrawn.
    pub(crate) fn commit_pending(&mut self, prepared: PreparedPendingResident) {
        if prepared.kind == PendingResidentKind::OwnerExit {
            self.remove_pending(PendingResidentKind::Service);
            self.body_mut().pending_service = None;
        }
        self.store_mut().commit_prepared_pending(prepared);
    }

    #[cfg(feature = "beam")]
    fn restore_pending_front(&mut self, prepared: PreparedPendingResident) {
        assert!(
            prepared.insert,
            "a withdrawn pending front must be restored"
        );
        self.store_mut()
            .pending_index_mut(prepared.kind)
            .restore_prepared_front(prepared.address);
    }

    /// Retire the exact coalesced service nomination after completion or
    /// before a stronger terminal purpose restores this lease.
    pub(crate) fn clear_pending_service(&mut self) {
        self.remove_pending(PendingResidentKind::Service);
        self.body_mut().pending_service = None;
    }

    /// Retire retry membership after halt moves its exact pending terminal.
    pub(crate) fn clear_taken_owner_exit_pending(&mut self) {
        assert!(self.body().pending_owner_exit.is_none());
        assert!(!self.process().has_pending_owner_exit_reason());
        self.remove_pending(PendingResidentKind::OwnerExit);
    }

    /// Retain one immediate General Service disposition under this exact
    /// withdrawn lease. Every index allocation was reserved when the resident
    /// was seated, so this tail is infallible.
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
    #[cfg(feature = "beam")]
    pub(crate) fn retain_immediate_receive_removal_service(&mut self) -> bool {
        self.retain_immediate_service(PendingResidentServiceKind::ReceiveRemoval)
    }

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

    #[cfg(feature = "beam")]
    pub(crate) fn origin_is_queued(&self) -> bool {
        matches!(self.origin, LeaseOrigin::Queued(_))
    }

    fn validate_gc_root_authority(&self) -> Result<(), ResidentRootAuthorityBlock> {
        self.validate_gc_root_authority_with(Self::prevalidate)
    }

    fn validate_gc_root_authority_with(
        &self,
        prevalidate: impl FnOnce(&Self),
    ) -> Result<(), ResidentRootAuthorityBlock> {
        prevalidate(self);
        self.validate_gc_root_authority_after_prevalidation()
    }

    // Only the immediately preceding validation in this same borrower may
    // qualify these detached-field checks. No proof is retained between calls.
    fn validate_gc_root_authority_after_prevalidation(
        &self,
    ) -> Result<(), ResidentRootAuthorityBlock> {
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
        self.store().assert_detached_gc_field_contract();
        let ResidentBodyContents {
            #[cfg(test)]
            terminal_status_drop_probe,
            #[cfg(test)]
            drop_probe,
            execution: _,
            startup_cleanup,
            slot_requests,
            required_inbox_prefix,

            pending_owner_exit: _,

            pending_service,
            pending_gc,
            #[cfg(feature = "beam")]
            pending_relationship_trace,

            deferred_owner_exit: _,
            process: _,

            heap: _,
        } = &**self.body();
        #[cfg(test)]
        let _: &Option<Arc<std::sync::atomic::AtomicBool>> = terminal_status_drop_probe;
        #[cfg(test)]
        let _: &Option<ResidentDropProbe> = drop_probe;
        let _: &Option<ExactChildCleanup> = startup_cleanup;
        let _: &dreamvm_process::ResidentSlotRequests = slot_requests;
        let _: &RequiredInboxPrefix = required_inbox_prefix;

        let _: &Option<PendingResidentServiceRetry> = pending_service;
        #[cfg(feature = "beam")]
        let _: &Option<crate::run_loop::GcRetrySeat> = pending_gc;
        #[cfg(not(feature = "beam"))]
        let _: &Option<Box<[Option<dreamvm_gc::ProcessRegionCollectionAdmission>; 1]>> = pending_gc;
        #[cfg(feature = "beam")]
        let _: &Option<crate::process_kernel::PreparedSelectedRelationshipTrace> =
            pending_relationship_trace;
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
        self.with_active_beam_owner(None, run)
    }

    /// Project the active BEAM body under its existing lease custody.
    #[cfg(feature = "beam")]
    pub(crate) fn with_active_beam_owner<R>(
        &mut self,
        runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
        run: impl for<'scope> FnOnce(ActiveBeamLeaseScope<'scope>) -> R,
    ) -> Result<R, ResidentExecutionKind> {
        self.with_active_beam_storage(runtime_owner, |task, heap, store_roots, resident| {
            heap.with_term_scope(|heap_scope| {
                #[cfg(feature = "test-observability")]
                crate::effect_counters::record_active_beam_projection(true);
                run(ActiveBeamLeaseScope {
                    task,
                    heap_scope,
                    store_roots,
                    resident,
                })
            })
        })
    }

    /// Lend Task and resident metadata without opening a process term scope.
    /// The same lease, execution-kind and complete-root guards apply.
    #[cfg(feature = "beam")]
    pub(crate) fn with_active_beam_state<R>(
        &mut self,
        run: impl for<'scope> FnOnce(ActiveBeamStateScope<'scope>) -> R,
    ) -> Result<R, ResidentExecutionKind> {
        self.with_active_beam_storage(None, |task, heap, _roots, resident| {
            #[cfg(feature = "test-observability")]
            crate::effect_counters::record_active_beam_projection(false);
            run(ActiveBeamStateScope {
                task,
                encode_fenced: heap.is_encode_fenced(),
                resident,
            })
        })
    }

    /// Qualify and split the original body once for either borrow capability.
    #[cfg(feature = "beam")]
    fn with_active_beam_storage<R>(
        &mut self,
        runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
        run: impl for<'scope> FnOnce(
            &'scope mut Task,
            &'scope mut dreamvm_gc::ProcessHeap,
            BeamResidentStoreRootAuthority<'scope>,
            ActiveBeamResidentScope<'scope>,
        ) -> R,
    ) -> Result<R, ResidentExecutionKind> {
        self.prevalidate();
        // Membership is still checked by the original local lease geometry.
        #[cfg(debug_assertions)]
        {
            let slot = &self.store().arena[self.address.slot.index()];
            debug_assert_eq!(
                slot.membership,
                Membership::Leased {
                    lease: self.lease_generation,
                    origin: self.origin
                }
            );
        }
        let kind = self.body().execution.kind();
        if kind != ResidentExecutionKind::Beam {
            return Err(kind);
        }
        self.validate_gc_root_authority_after_prevalidation()
            .expect("an unparked active BEAM lease has enumerable Store roots");

        let address = self.address;
        let lease_generation = self.lease_generation;
        let origin = &mut self.origin;
        let store = self
            .store
            .as_deref_mut()
            .expect("an armed lease retains its resident store");
        let ResidentBodyContents {
            #[cfg(test)]
                terminal_status_drop_probe: _,
            #[cfg(test)]
                drop_probe: _,
            execution,
            startup_cleanup,
            slot_requests,
            required_inbox_prefix,

            pending_owner_exit: _,

            pending_service,
            #[cfg(feature = "beam")]
            pending_gc,

            deferred_owner_exit: _,
            process,

            heap,
            #[cfg(feature = "beam")]
                pending_relationship_trace: _,
        } = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its resident body")
            .contents
            .as_mut()
            .expect("a leased resident owns its payload");
        let startup_child_kind = execution.startup_child_kind(process);
        let ResidentExecution::Active(ActiveExecution::Beam(execution)) = execution else {
            unreachable!("the execution kind was classified before projection")
        };

        Ok(run(
            execution.as_mut(),
            heap,
            BeamResidentStoreRootAuthority {
                _scope: PhantomData,
            },
            ActiveBeamResidentScope {
                runtime_owner,
                startup_child_kind,
                terminal_attachment: ResidentTerminalAttachment::None,
                startup_cleanup,
                slot_requests,
                required_inbox_prefix,
                pending_service,
                pending_gc,
                process,
                store,
                address,
                lease_generation,
                origin,
                closing: None,
                _thread_bound: PhantomData,
            },
        ))
    }

    /// Consume one native selected GC scope beside its pending Action token.
    /// The exact withdrawn body retains the ProcessHeap while the caller
    /// admits every process word and holds the Store proof through publication.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn with_native_selected_action_gc_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            NativeSelectedResidentStoreRootAuthority<'scope>,
            Option<CurrentPendingResidentAction<'scope>>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        if matches!(
            self.body()
                .pending_gc
                .as_ref()
                .and_then(|seat| seat[0].as_ref()),
            Some(dreamvm_gc::ProcessRegionCollectionAdmission::Resume(_))
        ) {
            return Err(ResidentRootAuthorityBlock::Collection);
        }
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
            .then_some(CurrentPendingResidentAction {
                index: &mut store.pending_action,
                address,
            });
        let body = self
            .body
            .as_deref_mut()
            .expect("an armed native lease owns its body");
        let body = body
            .contents
            .as_mut()
            .expect("a borrowed resident owns its complete payload");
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
    #[cfg(feature = "beam")]
    pub(crate) fn with_taskless_gc_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.with_taskless_gc_scope_inner(false, run)
    }

    /// Advance only the same accepted release while its Copy phase freezes
    /// ordinary Taskless heap mutation.
    #[cfg(feature = "beam")]
    pub(crate) fn with_taskless_literal_release_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        if self.process().ready_persistent_literal_release().is_none() {
            return Err(ResidentRootAuthorityBlock::LiteralRelease);
        }
        self.with_taskless_gc_scope_inner(true, run)
    }

    /// Finish an already selected owner exit through the same complete
    /// taskless root projection while literal copying freezes ordinary work.
    #[cfg(feature = "beam")]
    pub(crate) fn with_taskless_owner_exit_gc_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.with_taskless_gc_scope_inner(true, run)
    }

    #[cfg(feature = "beam")]
    fn validate_taskless_literal_release_access(&self) -> Result<(), ResidentRootAuthorityBlock> {
        if self.process().persistent_literal_release_freezes_source()
            && !matches!(
                self.process().status,
                dreamvm_process::ProcessStatus::Exiting(_) | dreamvm_process::ProcessStatus::Exited
            )
        {
            return Err(ResidentRootAuthorityBlock::LiteralRelease);
        }
        Ok(())
    }

    #[cfg(feature = "beam")]
    fn with_taskless_gc_scope_inner<R>(
        &mut self,
        skip_literal_release_guard: bool,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        if !skip_literal_release_guard {
            self.validate_taskless_literal_release_access()?;
        }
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
        let body = body
            .contents
            .as_mut()
            .expect("a borrowed resident owns its complete payload");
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
    #[cfg(feature = "beam")]
    fn with_taskless_gc_scope_pinned_activation<R>(
        &mut self,
        activation: &PendingSpawnActivation<'_>,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.validate_taskless_literal_release_access()?;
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
        let body = body
            .contents
            .as_mut()
            .expect("a borrowed resident owns its complete payload");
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
    #[cfg(feature = "beam")]
    pub(crate) fn with_taskless_action_gc_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
            Option<CurrentPendingResidentAction<'scope>>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.with_taskless_action_gc_scope_inner(false, run)
    }

    /// Fold a prefix only after exact owner-exit selection has made further
    /// source mutation irreversible. Ordinary Action scopes stay frozen.
    #[cfg(feature = "beam")]
    pub(crate) fn with_taskless_owner_exit_action_gc_scope<R>(
        &mut self,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
            Option<CurrentPendingResidentAction<'scope>>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.with_taskless_action_gc_scope_inner(true, run)
    }

    #[cfg(feature = "beam")]
    fn with_taskless_action_gc_scope_inner<R>(
        &mut self,
        skip_literal_release_guard: bool,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            TasklessResidentStoreRootAuthority<'scope>,
            Option<CurrentPendingResidentAction<'scope>>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        if !skip_literal_release_guard {
            self.validate_taskless_literal_release_access()?;
        }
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
            .then_some(CurrentPendingResidentAction {
                index: &mut store.pending_action,
                address,
            });
        let body = self
            .body
            .as_deref_mut()
            .expect("an armed taskless lease owns its body");
        let body = body
            .contents
            .as_mut()
            .expect("a borrowed resident owns its complete payload");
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
    #[cfg(feature = "beam")]
    pub(crate) fn with_rust_host_gc_scope<R>(
        &mut self,
        expected: HostAttachmentKey,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            RustHostResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.with_rust_host_gc_scope_inner(expected, false, run)
    }

    /// Advance only the same ready release while its completed Major freezes
    /// ordinary native heap access. Terminal scopes keep their original owner.
    #[cfg(feature = "beam")]
    pub(crate) fn with_rust_host_literal_release_scope<R>(
        &mut self,
        expected: HostAttachmentKey,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            RustHostResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        if self.process().ready_persistent_literal_release().is_none() {
            return Err(ResidentRootAuthorityBlock::LiteralRelease);
        }
        self.with_rust_host_gc_scope_inner(expected, true, run)
    }

    /// Finish a selected owner exit under its exact attachment while literal
    /// copying freezes ordinary Rust-host heap mutation.
    #[cfg(feature = "beam")]
    pub(crate) fn with_rust_host_owner_exit_gc_scope<R>(
        &mut self,
        expected: HostAttachmentKey,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            RustHostResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.with_rust_host_gc_scope_inner(expected, true, run)
    }

    #[cfg(feature = "beam")]
    fn with_rust_host_gc_scope_inner<R>(
        &mut self,
        expected: HostAttachmentKey,
        skip_literal_release_guard: bool,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            RustHostResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        if !skip_literal_release_guard
            && self.process().persistent_literal_release_freezes_source()
            && !matches!(
                self.process().status,
                dreamvm_process::ProcessStatus::Exiting(_) | dreamvm_process::ProcessStatus::Exited
            )
        {
            return Err(ResidentRootAuthorityBlock::LiteralRelease);
        }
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
        let body = body
            .contents
            .as_mut()
            .expect("a borrowed resident owns its complete payload");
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

    /// Consume a callback heap scope beside its exact retained close.
    #[cfg(feature = "beam")]
    pub(crate) fn with_closing_rust_host_gc_scope<R>(
        &mut self,
        expected: HostAttachmentKey,
        closing: &PreparedClosingResident,
        owner_exit: &dreamvm_process::PreparedSelectedOwnerExit,
        run: impl for<'scope> FnOnce(
            &'scope mut Process,
            ProcessTermScope<'scope>,
            RustHostResidentStoreRootAuthority<'scope>,
        ) -> R,
    ) -> Result<R, ResidentRootAuthorityBlock> {
        self.prevalidate_closing(closing, owner_exit)
            .map_err(|_| ResidentRootAuthorityBlock::Execution(ResidentExecutionKind::RustHost))?;
        self.validate_gc_root_authority_with(|_| {})?;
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
        let body = body
            .contents
            .as_mut()
            .expect("a borrowed resident owns its complete payload");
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
    #[cfg(feature = "beam")]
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
            .then_some(CurrentPendingResidentAction {
                index: &mut store.pending_action,
                address,
            });
        let body = self
            .body
            .as_deref_mut()
            .expect("an armed RustHost lease owns its body");
        let body = body
            .contents
            .as_mut()
            .expect("a borrowed resident owns its complete payload");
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

    /// Project exact resident semantics beside its sole process heap scope.
    ///
    /// The two borrows come from one withdrawn resident body. The higher-ranked
    /// continuation cannot retain either half or recover the body after the
    /// lease returns to its Store membership.
    pub(crate) fn with_exact_resident<R>(
        &mut self,
        run: impl for<'scope> FnOnce(ActiveBeamResidentScope<'scope>, ProcessTermScope<'scope>) -> R,
    ) -> R {
        self.prevalidate();
        let closing = self
            .body()
            .pending_owner_exit
            .as_ref()
            .and_then(crate::process_kernel::PendingSelectedResidentTerminal::prepared_closing)
            .or(self.body().deferred_owner_exit.as_ref())
            .map(|prepared| {
                self.prepare_closing_disposition(
                    prepared.closing_resident(),
                    prepared.closing_owner_exit(),
                )
            });
        self.with_resident_projection(closing.as_ref(), run)
    }

    /// Project one closing resident after its exact claim join was validated.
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

    fn with_resident_projection<R>(
        &mut self,
        closing: Option<&PreparedClosingLeaseDisposition>,
        run: impl for<'scope> FnOnce(ActiveBeamResidentScope<'scope>, ProcessTermScope<'scope>) -> R,
    ) -> R {
        #[cfg(feature = "beam")]
        let terminal_attachment = self.body().execution.terminal_attachment();
        let address = self.address;
        let lease_generation = self.lease_generation;
        let origin = &mut self.origin;
        let store = self
            .store
            .as_deref_mut()
            .expect("an armed lease retains its resident store");
        let ResidentBodyContents {
            #[cfg(test)]
                terminal_status_drop_probe: _,
            #[cfg(test)]
                drop_probe: _,
            #[cfg(feature = "beam")]
            execution,
            #[cfg(not(feature = "beam"))]
                execution: _,
            #[cfg(feature = "beam")]
            startup_cleanup,
            #[cfg(not(feature = "beam"))]
                startup_cleanup: _,
            slot_requests,
            required_inbox_prefix,
            pending_owner_exit: _,
            pending_service,
            #[cfg(feature = "beam")]
            pending_gc,
            #[cfg(not(feature = "beam"))]
                pending_gc: _,
            deferred_owner_exit: _,
            process,
            heap,
            #[cfg(feature = "beam")]
                pending_relationship_trace: _,
        } = self
            .body
            .as_deref_mut()
            .expect("an armed lease owns its resident body")
            .contents
            .as_mut()
            .expect("a leased resident owns its payload");
        #[cfg(feature = "beam")]
        let startup_child_kind = execution.startup_child_kind(process);
        heap.with_term_scope(|heap_scope| {
            run(
                ActiveBeamResidentScope {
                    runtime_owner: None,
                    #[cfg(feature = "beam")]
                    startup_child_kind,
                    #[cfg(feature = "beam")]
                    terminal_attachment,
                    #[cfg(feature = "beam")]
                    startup_cleanup,
                    slot_requests,
                    required_inbox_prefix,
                    pending_service,
                    #[cfg(feature = "beam")]
                    pending_gc,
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

    /// Fence ordinary child fanout until the parent's birth reply is committed.
    /// Exact startup cancellation bypasses this fence in the terminal driver.
    #[cfg(feature = "beam")]
    pub(crate) fn beam_birth_reply_pending(&self) -> bool {
        self.body().startup_cleanup.as_ref().is_some_and(|cleanup| {
            cleanup.matches(
                &self.process().pid,
                self.address.directory,
                ChildExecutionKind::BeamIntent,
            ) && cleanup.beam_birth_reply_pending()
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

    /// Commit one prepared move-only startup reason after owner-exit fanout.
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

    /// Select the fanout role or retire it behind the exact existing winner.
    pub(crate) fn select_owned_startup_fanout_terminal(
        &mut self,
        reason: dreamvm_process::SelectedStartupCloseReason,
    ) -> (bool, Option<crate::host_attachment::HostPanic>) {
        let Some(cleanup) = self.body_mut().startup_cleanup.as_mut() else {
            return (false, None);
        };
        match cleanup.select_fanout_runtime_terminal(reason) {
            Ok((StartupTerminalSelection::CloseSelected, incident)) => (true, incident),
            Ok((StartupTerminalSelection::ReadyWon, incident)) => {
                self.body_mut().startup_cleanup.take();
                (true, incident)
            }
            Err(()) => (false, None),
        }
    }

    /// Keep an exact selected startup close armed for physical halt cleanup.
    pub(crate) fn startup_terminal_is_selected(&self) -> bool {
        self.body()
            .startup_cleanup
            .as_ref()
            .is_some_and(ExactChildCleanup::terminal_is_selected)
    }

    /// Retire a startup owner which has already lost to runtime readiness.
    ///
    /// No exit reason is consumed because the ready runtime has no pending
    /// close terminal. A non-ready owner remains installed for the selected
    /// supplemental owned-reason fanout.
    #[cfg(test)]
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
            .startup_cleanup
            .as_ref()
            .is_none_or(ExactChildCleanup::drive_allowed)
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
        let matches = match (self.body().execution.view(), kind) {
            (
                ResidentExecutionView::PendingSpawn(PendingPlan::RustHost {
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
                        .startup_cleanup
                        .as_ref()
                        .is_some_and(|cleanup| cleanup.drive_gate_matches(gate))
            }
            #[cfg(feature = "beam")]
            (
                ResidentExecutionView::PendingSpawn(PendingPlan::BeamFiber { cleanup, .. }),
                crate::spawn_child::ChildExecutionKind::BeamFiber,
            ) => {
                cleanup.is_none()
                    && self.body().startup_cleanup.is_some()
                    && self
                        .body()
                        .startup_cleanup
                        .as_ref()
                        .is_some_and(|cleanup| cleanup.drive_gate_matches(gate))
            }
            #[cfg(not(feature = "beam"))]
            (
                ResidentExecutionView::PendingSpawn(PendingPlan::Fiber { cleanup, .. }),
                crate::spawn_child::ChildExecutionKind::NativeFiber,
            ) => {
                cleanup.is_none()
                    && self.body().startup_cleanup.is_some()
                    && self
                        .body()
                        .startup_cleanup
                        .as_ref()
                        .is_some_and(|cleanup| cleanup.drive_gate_matches(gate))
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
            crate::spawn_child::ChildExecutionKind::BeamIntent => return false,
            #[cfg(feature = "beam")]
            crate::spawn_child::ChildExecutionKind::BeamFiber => {
                self.process_mut().status = ProcessStatus::TrapWaiting;
            }
            #[cfg(not(feature = "beam"))]
            crate::spawn_child::ChildExecutionKind::NativeFiber => {
                let attachment = match self.body().execution.view() {
                    ResidentExecutionView::PendingSpawn(PendingPlan::Fiber {
                        attachment, ..
                    }) => *attachment,
                    _ => unreachable!("a matched native child retains its fiber attachment"),
                };
                self.body_mut().execution =
                    ResidentExecution::Active(ActiveExecution::Fiber(attachment));
                self.process_mut().status = ProcessStatus::TrapWaiting;
            }
        }
        // Activation consumes the spawn purpose. The independent startup
        // gate and cleanup ticket still govern readiness and terminal races.
        self.remove_pending(PendingResidentKind::Spawn);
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
                .startup_cleanup
                .as_ref()
                .is_none_or(|cleanup| !cleanup.drive_gate_matches(expected_gate))
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let ResidentExecutionViewMut::PendingSpawn(PendingPlan::BeamFiber { fiber, .. }) =
            self.body_mut().execution.view_mut()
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
    #[cfg(feature = "beam")]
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
                .startup_cleanup
                .as_ref()
                .is_none_or(|cleanup| !cleanup.drive_gate_matches(expected_gate))
        {
            return Err(ResidentSeatError::StaleDirectory);
        }
        let ResidentExecutionView::PendingSpawn(PendingPlan::BeamFiber { fiber, cleanup, .. }) =
            self.body().execution.view()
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
        let body = body
            .contents
            .as_mut()
            .expect("a borrowed resident owns its complete payload");
        Ok(body.heap.with_term_scope(run))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn commit_pending_beam_fiber_activation(
        &mut self,
        pid: &Pid,
        generation: DirectoryGeneration,
        gate: &ChildDriveGate,
        task: Task,
    ) -> bool {
        if !self.addresses_pid(pid)
            || self.address.directory != generation
            || self.process().status != ProcessStatus::Created
        {
            return false;
        }
        let ResidentExecutionView::PendingSpawn(PendingPlan::BeamFiber { fiber, cleanup, .. }) =
            self.body().execution.view()
        else {
            return false;
        };
        if fiber.is_some()
            || cleanup.is_some()
            || self.body().startup_cleanup.is_none()
            || self
                .body()
                .startup_cleanup
                .as_ref()
                .is_none_or(|cleanup| !cleanup.drive_gate_matches(gate))
        {
            return false;
        }
        self.body_mut().execution =
            ResidentExecution::Active(ActiveExecution::Beam(BeamTaskOwner::new(task)));
        self.process_mut().flags.is_fiber = true;
        self.process_mut().status = ProcessStatus::TrapWaiting;
        // Do not leave an active fiber at the shared spawn FIFO front, where
        // it would hide later BEAM intents until that fiber retires.
        self.remove_pending(PendingResidentKind::Spawn);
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
            .startup_cleanup
            .as_ref()
            .is_some_and(|cleanup| cleanup.drive_gate_matches(gate));
        // An applied child retains the original startup witness even while
        // its current interpreter uses ordinary BEAM trap routing.
        gate_matches && self.body().execution.startup_child_kind(self.process()) == Some(kind)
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
        self.body()
            .startup_cleanup
            .as_ref()
            .is_some_and(|cleanup| cleanup.release_drive_gate(gate))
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
    #[cfg(all(test, feature = "beam", feature = "test-observability"))]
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
        let pending_storage = PreparedPendingPlanStorage::try_new().map_err(|_| SpawnLimitError)?;
        let reserved = state.reserve_child_process(opts, self.store().home())?;
        self.with_active_beam(|scope| {
            let (_, _, _, mut resident) = scope.into_parts();
            resident.admit_selected_local_beam_child(
                state,
                reserved,
                intent,
                pending_storage,
                None,
                None,
                false,
                linked.then_some(dreamvm_process::SelectedLocalSpawnLink { priority: false }),
                None,
                None,
                &mut None,
                &mut None,
                &mut false,
                &mut |_| {},
            )
        })
        .map_err(|_| SpawnLimitError)?
        .map(Some)
    }

    fn addresses_pid(&self, pid: &Pid) -> bool {
        // Use the Store's retained runtime owner when present, just as arena
        // lookup does. Unbound stores retain full lifecycle qualification.
        self.store().pid_key(pid) == Some(self.address.key)
    }

    #[cfg(all(test, feature = "beam"))]
    fn addresses_key(&self, key: &dreamvm_process::LocalPidKey) -> bool {
        ResidentKey::from_local_key(&self.store().identity_domain, key) == Some(self.address.key)
    }

    fn address_by_pid(&self, pid: &Pid) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        self.store().writable_address(pid)
    }

    #[cfg(all(test, feature = "beam"))]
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
        #[cfg(feature = "beam")]
        if matches!(
            self.store().arena[slot.index()].membership,
            Membership::Migrating { .. }
        ) {
            return Ok(None);
        }
        self.store().current_address(slot).map(Some)
    }

    /// Read any resident of this owner without withdrawing its body.
    ///
    /// A lease holds the current body out of the arena, so every other slot is
    /// reachable through the shared store borrow. Reads therefore need neither
    /// the withdrawal ledger nor a mutable lease, which is what lets shared
    /// `ResidentOps` callbacks observe a peer under `&self`.
    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn visit_any_process(
        &self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        if self.addresses_pid(pid) {
            visit(Some(self.process()));
            return;
        }
        let Some(peer) = self.address_by_pid(pid).unwrap_or(None) else {
            visit(None);
            return;
        };
        visit(Some(&self.read_peer_body(peer).process));
    }

    /// Read any resident of this owner by packed local key, without a
    /// withdrawal. See [`RunLease::visit_any_process`].
    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn visit_any_process_by_key(
        &self,
        key: &dreamvm_process::LocalPidKey,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        if self.addresses_key(key) {
            visit(Some(self.process()));
            return;
        }
        let Some(peer) = self.address_by_key(key).unwrap_or(None) else {
            visit(None);
            return;
        };
        visit(Some(&self.read_peer_body(peer).process));
    }

    /// Borrow one noncurrent resident body for the duration of a shared read.
    ///
    /// The address is revalidated first, so a stale coordinate cannot alias a
    /// recycled slot.
    #[cfg(all(test, feature = "beam"))]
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

    #[cfg(all(test, feature = "beam", feature = "test-observability"))]
    pub(crate) fn has_pending(&self, kind: PendingResidentKind) -> bool {
        self.store().has_pending(kind)
    }

    #[cfg(test)]
    pub(crate) fn request_self_gc(&mut self) {
        self.body_mut().slot_requests.request_self_gc();
    }

    #[cfg(test)]
    pub(crate) fn take_self_gc(&mut self) -> bool {
        self.body_mut().slot_requests.take_self_gc()
    }

    #[cfg(test)]
    pub(crate) fn request_self_system_task(&mut self) {
        self.body_mut().slot_requests.request_self_system_task();
    }

    #[cfg(test)]
    pub(crate) fn take_self_system_task(&mut self) -> bool {
        self.body_mut().slot_requests.take_self_system_task()
    }

    #[cfg(test)]
    pub(crate) fn request_self_signal_drain(&mut self) {
        let body: &mut ResidentBodyContents = self.body_mut();
        body.required_inbox_prefix.request(&mut body.process);
    }

    #[cfg(any(feature = "beam", test))]
    pub(crate) fn has_required_inbox_prefix(&self) -> bool {
        self.body().required_inbox_prefix.is_pending()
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
    #[cfg(all(test, feature = "beam"))]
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

    /// Restore a terminal child while its unpublished activation still pins
    /// the exact directory route.
    #[cfg(feature = "beam")]
    pub(crate) fn finish_parked_pinned_activation(
        mut self,
        activation: &PendingSpawnActivation<'_>,
    ) {
        self.prevalidate_pinned_activation(activation);
        self.finish_parked_unchecked();
    }

    /// Restore one claim-validated closing resident to parked membership.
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
        let slot_index = self.address.slot.index();
        self.finish_parked_unchecked();
        self.store_mut().arena[slot_index].closing_parked = true;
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

    pub(crate) fn restore_origin(self) -> Result<(), ResidentSeatError> {
        self.prevalidate();
        self.restore_origin_prevalidated()
    }

    /// Roll back membership before releasing the pinned activation guard.
    #[cfg(feature = "beam")]
    pub(crate) fn restore_origin_pinned_activation(
        self,
        activation: &PendingSpawnActivation<'_>,
    ) -> Result<(), ResidentSeatError> {
        self.prevalidate_pinned_activation(activation);
        self.restore_origin_prevalidated()
    }

    fn restore_origin_prevalidated(mut self) -> Result<(), ResidentSeatError> {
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
    pub(crate) fn begin_close_with_selected_claim(
        self,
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
        if !self.body().execution.attachments_match(
            &self.store().identity_domain,
            &self.body().process.pid,
            self.address.directory,
        ) {
            return Err(ResidentSeatError::StaleDirectory);
        }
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
    fn begin_close(mut self) -> Result<CloseTransaction<'store>, Self> {
        self.prevalidate();
        if self.body().execution.has_external_attachment() {
            return Err(self);
        }
        let generation = self
            .body_mut()
            .process
            .take_generation_claim()
            .expect("a leased live resident owns its generation claim");
        let directory_claim = match self
            .store()
            .directory
            .claim_resident_close(generation, &self.body().process.pid)
        {
            Ok(claim) => claim,
            Err((_reason, generation)) => {
                self.body_mut().process.install_generation_claim(generation);
                return Err(self);
            }
        };
        Ok(self.begin_close_with_claim(directory_claim))
    }

    fn prevalidate(&self) {
        debug_assert!(
            self.store()
                .prevalidate_extracted(self.address, self.body())
                .is_ok(),
            "an armed lease retains its local geometry and live or closing claim"
        );
        #[cfg(debug_assertions)]
        {
            let slot = &self.store().arena[self.address.slot.index()];
            debug_assert_eq!(slot.slot_generation, self.address.slot_generation);
            debug_assert_eq!(slot.resident_generation, self.address.resident);
            debug_assert_eq!(
                slot.membership,
                Membership::Leased {
                    lease: self.lease_generation,
                    origin: self.origin,
                }
            );
            debug_assert!(slot.body.is_none());
        }
    }

    #[cfg(feature = "beam")]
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
    // Retain the current resident's exclusive borrow while peer bodies are
    // withdrawn; callbacks cannot reacquire the current process through Store.
    _current_process_borrow: &'scope mut Process,
}

/// Fresh-scope projection of one active BEAM [`RunLease`].
///
/// The scope must be consumed to split the task from resident semantics. That
/// one-way split lets a run slice hold both disjoint borrows at once without a
/// placeholder, pointer projection, or borrow from the wrapper itself.
#[cfg(feature = "beam")]
pub(crate) struct ActiveBeamLeaseScope<'scope> {
    task: &'scope mut Task,

    heap_scope: ProcessTermScope<'scope>,
    store_roots: BeamResidentStoreRootAuthority<'scope>,
    resident: ActiveBeamResidentScope<'scope>,
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamLeaseScope<'scope> {
    pub(crate) fn into_parts(
        self,
    ) -> (
        &'scope mut Task,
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
}

/// Metadata-only projection of one active BEAM lease. It exposes no term
/// view or collector authority and cannot recover its resident's heap.
#[cfg(feature = "beam")]
pub(crate) struct ActiveBeamStateScope<'scope> {
    task: &'scope mut Task,
    encode_fenced: bool,
    resident: ActiveBeamResidentScope<'scope>,
}

#[cfg(feature = "beam")]
impl<'scope> ActiveBeamStateScope<'scope> {
    pub(crate) fn into_parts(self) -> (&'scope mut Task, bool, ActiveBeamResidentScope<'scope>) {
        (self.task, self.encode_fenced, self.resident)
    }
}

/// Resident semantics split from one active BEAM lease.
///
/// This half carries the current process, resident-local state, guarded peer
/// store, and saved queue origin. It deliberately cannot recover or replace
/// the task lent beside it by [`ActiveBeamLeaseScope::into_parts`].
pub(crate) struct ActiveBeamResidentScope<'scope> {
    runtime_owner: Option<&'scope dreamvm_term::VmIdentityRuntimeOwner>,
    #[cfg(feature = "beam")]
    startup_child_kind: Option<crate::spawn_child::ChildExecutionKind>,
    #[cfg(feature = "beam")]
    terminal_attachment: ResidentTerminalAttachment,
    #[cfg(feature = "beam")]
    startup_cleanup: &'scope mut Option<ExactChildCleanup>,
    slot_requests: &'scope dreamvm_process::ResidentSlotRequests,
    required_inbox_prefix: &'scope mut RequiredInboxPrefix,

    pending_service: &'scope mut Option<PendingResidentServiceRetry>,
    #[cfg(feature = "beam")]
    pub(crate) pending_gc: &'scope mut Option<crate::run_loop::GcRetrySeat>,
    process: &'scope mut Process,
    store: &'scope mut ResidentStore,
    address: ResidentAddress,
    lease_generation: LeaseGeneration,
    origin: &'scope mut LeaseOrigin,

    closing: Option<&'scope PreparedClosingLeaseDisposition>,
    _thread_bound: PhantomData<Rc<()>>,
}

/// The non-process half of an active resident lease. It can be rejoined with
/// the original process for an operation that also needs the store.
pub(crate) struct ActiveBeamResidentMetadata<'scope> {
    current_process: *const Process,
    _thread_bound: PhantomData<Rc<()>>,
    runtime_owner: Option<&'scope dreamvm_term::VmIdentityRuntimeOwner>,
    #[cfg(feature = "beam")]
    startup_child_kind: Option<crate::spawn_child::ChildExecutionKind>,
    #[cfg(feature = "beam")]
    terminal_attachment: ResidentTerminalAttachment,
    #[cfg(feature = "beam")]
    startup_cleanup: &'scope mut Option<ExactChildCleanup>,
    slot_requests: &'scope dreamvm_process::ResidentSlotRequests,
    required_inbox_prefix: &'scope mut RequiredInboxPrefix,
    pending_service: &'scope mut Option<PendingResidentServiceRetry>,
    #[cfg(feature = "beam")]
    pending_gc: &'scope mut Option<crate::run_loop::GcRetrySeat>,
    store: &'scope mut ResidentStore,
    address: ResidentAddress,
    lease_generation: LeaseGeneration,
    origin: &'scope mut LeaseOrigin,
    closing: Option<&'scope PreparedClosingLeaseDisposition>,
}

/// Shared view of the same lease, used while a callback only observes it.
pub(crate) struct ActiveBeamResidentReadScope<'scope> {
    runtime_owner: Option<&'scope dreamvm_term::VmIdentityRuntimeOwner>,
    #[cfg(feature = "beam")]
    slot_requests: &'scope dreamvm_process::ResidentSlotRequests,
    required_inbox_prefix: &'scope RequiredInboxPrefix,
    #[cfg(feature = "beam")]
    pending_service: &'scope Option<PendingResidentServiceRetry>,
    process: &'scope Process,
    store: &'scope ResidentStore,
    address: ResidentAddress,
}

fn read_active_peer_body<'store>(
    store: &'store ResidentStore,
    current: ResidentAddress,
    runtime_owner: Option<&dreamvm_term::VmIdentityRuntimeOwner>,
    peer: ResidentAddress,
) -> &'store ResidentBody {
    assert_ne!(peer.slot, current.slot);
    store
        .prevalidate_address_with_runtime(peer, runtime_owner)
        .expect("an active BEAM scope observes a live peer");
    store.arena[peer.slot.index()]
        .body
        .as_deref()
        .expect("a nonleased resident slot retains its body")
}

impl<'scope> ActiveBeamResidentScope<'scope> {
    /// Split a short loan without moving the outer active lease.
    #[cfg(feature = "beam")]
    pub(crate) fn split_borrow(&mut self) -> (&mut Process, ActiveBeamResidentMetadata<'_>) {
        ActiveBeamResidentScope {
            runtime_owner: self.runtime_owner,
            #[cfg(feature = "beam")]
            startup_child_kind: self.startup_child_kind,
            #[cfg(feature = "beam")]
            terminal_attachment: self.terminal_attachment,
            #[cfg(feature = "beam")]
            startup_cleanup: self.startup_cleanup,
            slot_requests: self.slot_requests,
            required_inbox_prefix: self.required_inbox_prefix,
            pending_service: self.pending_service,
            #[cfg(feature = "beam")]
            pending_gc: self.pending_gc,
            process: self.process,
            store: self.store,
            address: self.address,
            lease_generation: self.lease_generation,
            origin: self.origin,
            closing: self.closing,
            _thread_bound: PhantomData,
        }
        .split()
    }

    pub(crate) fn split(self) -> (&'scope mut Process, ActiveBeamResidentMetadata<'scope>) {
        let Self {
            runtime_owner,
            #[cfg(feature = "beam")]
            startup_child_kind,
            #[cfg(feature = "beam")]
            terminal_attachment,
            #[cfg(feature = "beam")]
            startup_cleanup,
            slot_requests,
            required_inbox_prefix,
            pending_service,
            #[cfg(feature = "beam")]
            pending_gc,
            process,
            store,
            address,
            lease_generation,
            origin,
            closing,
            _thread_bound: _,
        } = self;
        let current_process = std::ptr::from_ref(&*process);
        (
            process,
            ActiveBeamResidentMetadata {
                current_process,
                _thread_bound: PhantomData,
                runtime_owner,
                #[cfg(feature = "beam")]
                startup_child_kind,
                #[cfg(feature = "beam")]
                terminal_attachment,
                #[cfg(feature = "beam")]
                startup_cleanup,
                slot_requests,
                required_inbox_prefix,
                pending_service,
                #[cfg(feature = "beam")]
                pending_gc,
                store,
                address,
                lease_generation,
                origin,
                closing,
            },
        )
    }
}

impl ActiveBeamResidentMetadata<'_> {
    pub(crate) fn matches_process(&self, process: &Process) -> bool {
        std::ptr::addr_eq(self.current_process, std::ptr::from_ref(process))
    }

    pub(crate) fn read<'short>(
        &'short self,
        process: &'short Process,
    ) -> ActiveBeamResidentReadScope<'short> {
        ActiveBeamResidentReadScope {
            runtime_owner: self.runtime_owner,
            #[cfg(feature = "beam")]
            slot_requests: self.slot_requests,
            required_inbox_prefix: self.required_inbox_prefix,
            #[cfg(feature = "beam")]
            pending_service: self.pending_service,
            process,
            store: self.store,
            address: self.address,
        }
    }

    pub(crate) fn rejoin<'short>(
        &'short mut self,
        process: &'short mut Process,
    ) -> ActiveBeamResidentScope<'short> {
        ActiveBeamResidentScope {
            runtime_owner: self.runtime_owner,
            #[cfg(feature = "beam")]
            startup_child_kind: self.startup_child_kind,
            #[cfg(feature = "beam")]
            terminal_attachment: self.terminal_attachment,
            #[cfg(feature = "beam")]
            startup_cleanup: self.startup_cleanup,
            slot_requests: self.slot_requests,
            required_inbox_prefix: self.required_inbox_prefix,
            pending_service: self.pending_service,
            #[cfg(feature = "beam")]
            pending_gc: self.pending_gc,
            process,
            store: self.store,
            address: self.address,
            lease_generation: self.lease_generation,
            origin: self.origin,
            closing: self.closing,
            _thread_bound: PhantomData,
        }
    }
}

impl ActiveBeamResidentReadScope<'_> {
    #[cfg(feature = "beam")]
    pub(crate) fn process(&self) -> &Process {
        self.process
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_current_pending_action(&self) -> bool {
        self.store
            .pending_action
            .members
            .contains(&self.address.slot)
            && self.store.pending_action.order.contains(&self.address)
    }

    pub(crate) fn process_heap_observation(
        &self,
        pid: &Pid,
    ) -> Result<Option<dreamvm_process::ProcessHeapObservation>, ResidentSeatError> {
        if self.is_current_pid(pid) {
            return Ok(None);
        }
        let Some(address) = self
            .store
            .writable_address_with_runtime(pid, self.runtime_owner)?
        else {
            return Ok(None);
        };
        Ok(Some(
            read_active_peer_body(self.store, self.address, self.runtime_owner, address)
                .heap_observation(),
        ))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn native_quiet_ready(&self, key: &dreamvm_process::LocalPidKey) -> bool {
        if ResidentKey::from_local_key(&self.store.identity_domain, key) != Some(self.address.key)
            || self.store.queued_count() != 0
            || self.slot_requests.has_pending_yield_requests()
            || self.required_inbox_prefix.is_pending()
            || self.pending_service.is_some()
            || self.has_current_pending_action()
        {
            return false;
        }
        if [
            PendingResidentKind::Spawn,
            PendingResidentKind::Introspect,
            PendingResidentKind::Trap,
            PendingResidentKind::OwnerExit,
            PendingResidentKind::Service,
            PendingResidentKind::Action,
        ]
        .into_iter()
        .any(|kind| self.store.has_pending(kind))
        {
            return false;
        }
        let process = self.process;
        !process.has_staged_arrival()
            && !process
                .generation_claim()
                .is_some_and(|claim| claim.has_staged_arrival())
            && !process.has_pending_signals()
            && !process.has_pending_owner_exit_reason()
            && !process.has_pending_selected_system_tasks()
            && !process.has_pending_system_code_checks()
            && !process.has_pending_persistent_literal_release()
            && !process.has_pending_suspension_timer_pause()
            && process.pending_introspect_is_empty()
            && process.flags.gc_request.is_none()
    }

    pub(crate) fn is_current_pid(&self, pid: &Pid) -> bool {
        ResidentKey::from_pid_with_runtime(&self.store.identity_domain, pid, self.runtime_owner)
            == Some(self.address.key)
    }

    pub(crate) fn visit_any_process(
        &self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        if self.is_current_pid(pid) {
            visit(Some(self.process));
            return;
        }
        let Some(peer) = self
            .store
            .writable_address_with_runtime(pid, self.runtime_owner)
            .unwrap_or(None)
        else {
            visit(None);
            return;
        };
        let body = read_active_peer_body(self.store, self.address, self.runtime_owner, peer);
        visit(Some(&body.process));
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

    #[cfg(feature = "beam")]
    pub(crate) fn has_required_inbox_prefix(&self) -> bool {
        self.required_inbox_prefix.is_pending()
    }

    pub(crate) fn required_inbox_prefix_needs_service(&self) -> bool {
        self.required_inbox_prefix.needs_service()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn required_inbox_prefix_ready(&self) -> bool {
        self.required_inbox_prefix.is_ready()
    }
}

impl<'scope> ActiveBeamResidentScope<'scope> {
    pub(crate) fn read(&self) -> ActiveBeamResidentReadScope<'_> {
        ActiveBeamResidentReadScope {
            runtime_owner: self.runtime_owner,
            #[cfg(feature = "beam")]
            slot_requests: self.slot_requests,
            required_inbox_prefix: self.required_inbox_prefix,
            #[cfg(feature = "beam")]
            pending_service: self.pending_service,
            process: self.process,
            store: self.store,
            address: self.address,
        }
    }

    /// Observe the live generation's ingress before its notice is folded.
    #[cfg(feature = "beam")]
    pub(crate) fn generation_has_staged_arrival(&self) -> bool {
        self.process
            .generation_claim()
            .is_some_and(|claim| claim.has_staged_arrival())
    }

    /// Admit the original General Service for the current or peer resident.
    pub(crate) fn prepare_general_service(&mut self, pid: &Pid) -> Result<(), ResidentSeatError> {
        let prepared = self.prepare_pending_pid(pid, PendingResidentKind::Service)?;
        let attach = |slot: &mut Option<PendingResidentServiceRetry>| match slot.as_mut() {
            Some(pending) => {
                assert!(
                    !prepared.insert,
                    "original attached Service retains its index"
                );
                pending.kind = PendingResidentServiceKind::General;
                pending.retry_not_before_ms = 0;
            }
            None => {
                assert!(
                    prepared.insert,
                    "original new Service owns admitted index storage"
                );
                *slot = Some(PendingResidentServiceRetry {
                    kind: PendingResidentServiceKind::General,
                    attempt: 0,
                    retry_not_before_ms: 0,
                });
            }
        };
        if self.addresses_pid(pid) {
            attach(self.pending_service);
        } else {
            self.with_peer_body_mut(pid, |_, peer| {
                attach(&mut peer.pending_service);
                ((), PeerDisposition::Restore)
            })?
            .ok_or(ResidentSeatError::StaleDirectory)?;
        }
        self.commit_pending(prepared);
        Ok(())
    }

    /// Whether the withdrawn current resident retains a service retry marker.
    #[cfg(feature = "beam")]
    pub(crate) fn has_pending_service(&self) -> bool {
        self.store
            .pending_service
            .members
            .contains(&self.address.slot)
    }

    /// Current allocation-retry attempt for a semantic Service barrier.
    #[cfg(feature = "beam")]
    pub(crate) fn lexical_semantic_service_attempt(&self) -> Option<u8> {
        self.pending_service.as_ref().and_then(|pending| {
            (pending.kind == PendingResidentServiceKind::LexicalSemantic).then_some(pending.attempt)
        })
    }

    /// Current allocation retry attempt for a selected receive removal.
    #[cfg(feature = "beam")]
    pub(crate) fn receive_removal_service_attempt(&self) -> Option<u8> {
        self.pending_service.as_ref().and_then(|pending| {
            (pending.kind == PendingResidentServiceKind::ReceiveRemoval).then_some(pending.attempt)
        })
    }

    /// Retire the semantic Service marker after its instruction settles.
    #[cfg(feature = "beam")]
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
    #[cfg(feature = "beam")]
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
        self.read().process_heap_observation(pid)
    }

    pub(crate) fn set_process_fullsweep_after(
        &mut self,
        pid: &Pid,
        value: u32,
    ) -> Result<Option<u32>, ResidentSeatError> {
        if self.addresses_pid(pid) {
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
            return Ok(None);
        }
        self.with_peer_body_mut(pid, |_, peer| {
            (
                peer.set_min_bin_vheap_size(value, vm_floor),
                PeerDisposition::Restore,
            )
        })
    }

    #[cfg(any(feature = "beam", test))]
    pub(crate) fn process(&self) -> &Process {
        self.process
    }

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

    #[cfg(feature = "beam")]
    pub(crate) fn address(&self) -> ResidentAddress {
        self.address
    }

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

    #[cfg(feature = "beam")]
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

    /// Interrupt an unfinished initializer while retaining its physical-close
    /// baton. A runtime which already won readiness needs no startup cleanup.
    #[cfg(feature = "beam")]
    pub(crate) fn select_halted_startup_terminal(&mut self) {
        if !self.select_ready_startup_terminal() {
            self.startup_cleanup
                .as_ref()
                .expect("an unfinished initializer retains its physical-close baton")
                .interrupt_selected_reason();
        }
    }

    fn addresses_pid(&self, pid: &Pid) -> bool {
        ResidentKey::from_pid_with_runtime(&self.store.identity_domain, pid, self.runtime_owner)
            == Some(self.address.key)
    }

    pub(crate) fn is_current_pid(&self, pid: &Pid) -> bool {
        self.read().is_current_pid(pid)
    }

    fn address_by_pid(&self, pid: &Pid) -> Result<Option<ResidentAddress>, ResidentSeatError> {
        // A prepared terminal still occupies its indexed seat after live route
        // withdrawal. Qualify its original close authority before observing
        // that peer as absent, just as reciprocal writes do.
        self.store
            .writable_address_with_runtime(pid, self.runtime_owner)
    }

    fn prevalidate(&self) -> Result<(), ResidentSeatError> {
        debug_assert_eq!(
            self.store.index.get(&self.address.key),
            Some(&self.address.slot)
        );
        debug_assert!(
            self.closing
                .is_none_or(|closing| closing.address == self.address)
        );
        #[cfg(debug_assertions)]
        {
            let slot = &self.store.arena[self.address.slot.index()];
            debug_assert!(
                slot.key == self.address.key
                    && slot.directory_generation == Some(self.address.directory)
                    && slot.route_epoch == self.address.route
                    && slot.resident_generation == self.address.resident
                    && slot.slot_generation == self.address.slot_generation
                    && slot.body.is_none()
                    && slot.membership
                        == (Membership::Leased {
                            lease: self.lease_generation,
                            origin: *self.origin,
                        })
            );
        }
        match (self.process.generation_claim(), self.closing) {
            (Some(claim), None) => {
                debug_assert_eq!(claim.generation(), self.address.directory);
                debug_assert_eq!(
                    claim.home().map(|_| claim.route_epoch()),
                    self.address.route
                );
            }
            (None, Some(closing)) if closing.address == self.address => {}
            _ => return Err(ResidentSeatError::StaleDirectory),
        }
        Ok(())
    }

    fn read_peer_body(&self, peer: ResidentAddress) -> &ResidentBody {
        read_active_peer_body(self.store, self.address, self.runtime_owner, peer)
    }

    pub(crate) fn visit_any_process(
        &self,
        pid: &Pid,
        visit: &mut dyn for<'resident> FnMut(Option<&'resident Process>),
    ) {
        self.read().visit_any_process(pid, visit)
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
        let Some(peer) = self.address_by_pid(pid).unwrap_or(None) else {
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
        self.read().resident_pids()
    }

    pub(crate) fn resident_count(&self) -> usize {
        self.read().resident_count()
    }

    /// Visit every resident beside heap scalars available in this scope.
    pub(crate) fn visit_residents_with_heap_observation(
        &self,
        visit: impl for<'resident> FnMut(
            &'resident Process,
            Option<dreamvm_process::ProcessHeapObservation>,
        ),
    ) {
        self.read().visit_residents_with_heap_observation(visit)
    }

    pub(crate) fn has_pending(&self, kind: PendingResidentKind) -> bool {
        self.read().has_pending(kind)
    }

    /// Whether the active resident owns this exact pending action.
    #[cfg(feature = "beam")]
    pub(crate) fn has_current_pending_action(&self) -> bool {
        self.read().has_current_pending_action()
    }

    /// Retire the active resident's exact action after its transaction settles.
    #[cfg(feature = "beam")]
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
            self.store
                .prevalidate_address_with_runtime(address, self.runtime_owner)?;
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

    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the exact move-only retry owner without allocating on failure"
    )]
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
        if matches!(
            request.cause(),
            dreamvm_process::ResidentPostleaseReconcileCause::ReleaseSuspend { .. }
        ) && (if address == self.address {
            self.process.pending_trap.is_some()
        } else {
            self.read_peer_body(address).process.pending_trap.is_some()
        }) {
            let trap = match self.prepare_pending_pid(route_key.pid(), PendingResidentKind::Trap) {
                Ok(trap) => trap,
                Err(_) => return Err(request),
            };
            // Publish before hold withdrawal. The drain revalidates remaining
            // holds, and commit cannot allocate after the semantic mutation.
            self.commit_pending(trap);
        }
        let (_, cause) = request.into_parts();
        Ok(PreparedResidentReconcile::Semantic { address, cause })
    }

    pub(crate) fn commit_pending(&mut self, prepared: PreparedPendingResident) {
        if prepared.kind == PendingResidentKind::OwnerExit {
            let slot = self.address.slot;
            self.store
                .pending_index_mut(PendingResidentKind::Service)
                .remove(slot);
            *self.pending_service = None;
        }
        self.store.commit_prepared_pending(prepared);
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
        published.retain(|address| self.store.is_migration_address(*address));
        self.store
            .pending_index_mut(kind)
            .restore_drained_storage(published);
        pids
    }

    pub(crate) fn queue_fiber_apply_cancel(&mut self, runner: Pid) {
        self.store.queue_fiber_apply_cancel(runner);
    }

    pub(crate) fn commit_prepared_fiber_apply_cancels(&mut self, runners: PreparedOwnedBatch<Pid>) {
        self.store.commit_prepared_fiber_apply_cancels(runners);
    }

    pub(crate) fn request_self_signal_drain(&mut self) {
        self.required_inbox_prefix.request(self.process);
        self.slot_requests.request_self_signal_drain();
    }

    #[cfg(feature = "beam")]
    pub(crate) fn slot_requests(&self) -> &'scope dreamvm_process::ResidentSlotRequests {
        self.slot_requests
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_required_inbox_prefix(&self) -> bool {
        self.read().has_required_inbox_prefix()
    }

    pub(crate) fn required_inbox_prefix_needs_service(&self) -> bool {
        self.read().required_inbox_prefix_needs_service()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn acknowledge_current_inbox_fetch(
        &mut self,
        kind: dreamvm_process::ResidentInboxFetchKind,
    ) -> bool {
        if let RequiredInboxPrefix::Ready(RequiredInboxPrefixReason::Fetch {
            kind: ready, ..
        }) = *self.required_inbox_prefix
        {
            assert_eq!(
                ready, kind,
                "only the original opcode acknowledges its fetch"
            );
            *self.required_inbox_prefix = RequiredInboxPrefix::Idle;
            true
        } else {
            false
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn begin_current_inbox_fetch(
        &mut self,
        key: &dreamvm_process::LocalPidKey,
        kind: dreamvm_process::ResidentInboxFetchKind,
    ) -> dreamvm_process::ResidentInboxFetchStep {
        assert_eq!(
            ResidentKey::from_local_key(&self.store.identity_domain, key),
            Some(self.address.key),
            "an inbox fetch names its exact current resident"
        );
        self.begin_inbox_fetch(kind)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn begin_inbox_fetch(
        &mut self,
        kind: dreamvm_process::ResidentInboxFetchKind,
    ) -> dreamvm_process::ResidentInboxFetchStep {
        use dreamvm_process::{ResidentInboxFetchKind, ResidentInboxFetchStep};
        match *self.required_inbox_prefix {
            RequiredInboxPrefix::Ready(RequiredInboxPrefixReason::Fetch {
                kind: ready, ..
            }) => {
                assert_eq!(
                    ready, kind,
                    "only the original opcode acknowledges its fetch"
                );
                *self.required_inbox_prefix = RequiredInboxPrefix::Idle;
                ResidentInboxFetchStep::Complete { charge: false }
            }
            RequiredInboxPrefix::Idle => {
                let owner = self.process.take_arrival_owner_claim();
                let staged_left = owner.as_ref().map_or(0, |owner| owner.pending_len());
                if let Some(owner) = owner {
                    self.process.restore_arrival_owner_claim(owner);
                }
                let bypass_middle = self.process.inbox.begin_normalized_receive_fetch()
                    && self.process.flags.effective_trace_flags()
                        & dreamvm_trace::flags::TRACE_RECEIVE
                        == 0;
                let charge = kind == ResidentInboxFetchKind::Receive;
                if staged_left == 0 {
                    self.process
                        .inbox
                        .finish_normalized_receive_fetch(bypass_middle);
                    ResidentInboxFetchStep::Complete { charge }
                } else {
                    *self.required_inbox_prefix = RequiredInboxPrefix::Draining {
                        reason: RequiredInboxPrefixReason::Fetch {
                            kind,
                            bypass_middle,
                        },
                        staged_left,
                    };
                    ResidentInboxFetchStep::Service { charge }
                }
            }
            _ => ResidentInboxFetchStep::Service { charge: false },
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn begin_current_private_signal_drain(
        &mut self,
        key: &dreamvm_process::LocalPidKey,
        pending: bool,
    ) -> bool {
        assert_eq!(
            ResidentKey::from_local_key(&self.store.identity_domain, key),
            Some(self.address.key),
            "private signal service names its exact current resident"
        );
        if matches!(
            self.required_inbox_prefix,
            RequiredInboxPrefix::Ready(RequiredInboxPrefixReason::PrivateSignals)
        ) {
            *self.required_inbox_prefix = RequiredInboxPrefix::Idle;
        }
        assert!(
            matches!(self.required_inbox_prefix, RequiredInboxPrefix::Idle),
            "local signal service cannot replace retained prefix work"
        );
        if pending {
            *self.required_inbox_prefix = RequiredInboxPrefix::Draining {
                reason: RequiredInboxPrefixReason::PrivateSignals,
                staged_left: 0,
            };
        }
        pending
    }

    #[cfg(feature = "beam")]
    pub(crate) fn begin_control_signal_fetch(&mut self) {
        assert!(matches!(
            self.required_inbox_prefix,
            RequiredInboxPrefix::Idle
        ));
        let owner = self.process.take_arrival_owner_claim();
        let staged_left = owner.as_ref().map_or(0, |owner| owner.pending_len());
        if let Some(owner) = owner {
            self.process.restore_arrival_owner_claim(owner);
        }
        self.process.inbox.begin_normalized_receive_fetch();
        *self.required_inbox_prefix = RequiredInboxPrefix::Draining {
            reason: RequiredInboxPrefixReason::ControlSignals,
            staged_left,
        };
    }

    #[cfg(feature = "beam")]
    pub(crate) fn begin_requested_self_signal_prefix(&mut self) {
        if let RequiredInboxPrefix::Requested { staged_left } = *self.required_inbox_prefix {
            *self.required_inbox_prefix = RequiredInboxPrefix::Draining {
                reason: RequiredInboxPrefixReason::SelfSignals,
                staged_left,
            };
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_self_snapshot(&mut self) -> bool {
        use dreamvm_process::{ResidentInboxFetchKind, ResidentInboxFetchStep};
        if !matches!(
            self.required_inbox_prefix,
            RequiredInboxPrefix::Ready(RequiredInboxPrefixReason::Fetch {
                kind: ResidentInboxFetchKind::Free,
                ..
            })
        ) {
            match self.begin_inbox_fetch(ResidentInboxFetchKind::Free) {
                ResidentInboxFetchStep::Complete { charge: false } => {
                    *self.required_inbox_prefix =
                        RequiredInboxPrefix::Ready(RequiredInboxPrefixReason::Fetch {
                            kind: ResidentInboxFetchKind::Free,
                            bypass_middle: false,
                        });
                }
                ResidentInboxFetchStep::Service { charge: false } => return false,
                _ => unreachable!("self snapshot fetch has no receive debit"),
            }
        }
        // OTP pi_maybe_flush_signals uses a FROM_ID flush for self signals.
        // Select it from the completed fixed fetch, never from a send effect.
        if self.process.has_private_self_alias_signal() {
            *self.required_inbox_prefix = RequiredInboxPrefix::Draining {
                reason: RequiredInboxPrefixReason::SelfSignalSnapshot,
                staged_left: 0,
            };
            return false;
        }
        if self.process.inbox.has_inner_deferred_message() {
            *self.required_inbox_prefix = RequiredInboxPrefix::Draining {
                reason: RequiredInboxPrefixReason::SelfSnapshot,
                staged_left: 0,
            };
            return false;
        }
        true
    }

    #[cfg(feature = "beam")]
    pub(crate) fn required_inbox_prefix_work_complete(&self, encode_fenced: bool) -> bool {
        match *self.required_inbox_prefix {
            RequiredInboxPrefix::Ready(_) => true,
            RequiredInboxPrefix::Draining {
                staged_left: 0,
                reason: RequiredInboxPrefixReason::Fetch { .. },
            } => true,
            RequiredInboxPrefix::Draining {
                staged_left: 0,
                reason: RequiredInboxPrefixReason::SelfSnapshot,
            } => !self.process.inbox.has_inner_deferred_message(),
            RequiredInboxPrefix::Draining {
                staged_left: 0,
                reason: RequiredInboxPrefixReason::PrivateSignals,
            } => {
                !self.process.inbox.has_middle_receive_entries()
                    && !self.process.inbox.has_inner_deferred_message()
                    && !self.process.inbox.has_private_receive_signal()
            }
            RequiredInboxPrefix::Draining {
                staged_left: 0,
                reason: RequiredInboxPrefixReason::ControlSignals,
            } if encode_fenced => {
                // Deferred payloads retain their original seats and owners while
                // encoding is fenced. Only eligible controls keep this service
                // prefix open; waiting for payload installation would block resume.
                !self.process.inbox.next_signal_is_private(true)
                    && !self.process.inbox.has_middle_receive_entries()
            }
            RequiredInboxPrefix::Draining { staged_left: 0, .. } => {
                !self.process.inbox.has_private_receive_signal()
                    && !self.process.inbox.has_middle_receive_entries()
            }
            _ => false,
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn required_inbox_prefix_folds_signals(&self) -> bool {
        self.required_inbox_prefix.folds_signals()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn self_snapshot_prefix(&self) -> bool {
        matches!(
            self.required_inbox_prefix,
            RequiredInboxPrefix::Draining {
                reason: RequiredInboxPrefixReason::SelfSnapshot,
                ..
            }
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn required_inbox_prefix_ready(&self) -> bool {
        self.read().required_inbox_prefix_ready()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn self_signal_prefix_requested(&self) -> bool {
        matches!(
            self.required_inbox_prefix,
            RequiredInboxPrefix::Requested { .. }
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn required_inbox_prefix_frontier_reached(&self) -> bool {
        matches!(
            self.required_inbox_prefix,
            RequiredInboxPrefix::Draining { staged_left: 0, .. } | RequiredInboxPrefix::Ready(_)
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn commit_required_inbox_prefix_front(&mut self, append: (usize, usize)) {
        if let RequiredInboxPrefix::Draining { staged_left, .. } = self.required_inbox_prefix {
            *staged_left = staged_left
                .checked_sub(1)
                .expect("one required arrival front belongs to the captured prefix");
            self.process.inbox.fetch_published_receive_front(append);
        }
    }

    /// The original task cannot resume after a certified direct kill.
    /// Only its scalar prefix progress retires; accepted sources keep their FIFO.
    #[cfg(feature = "beam")]
    pub(crate) fn cancel_required_inbox_prefix_for_terminal(&mut self) {
        *self.required_inbox_prefix = RequiredInboxPrefix::Idle;
    }

    #[cfg(feature = "beam")]
    pub(crate) fn complete_required_inbox_prefix(&mut self) {
        assert!(self.required_inbox_prefix_frontier_reached());
        if let RequiredInboxPrefix::Draining {
            reason: RequiredInboxPrefixReason::Fetch { bypass_middle, .. },
            ..
        } = *self.required_inbox_prefix
        {
            self.process
                .inbox
                .finish_normalized_receive_fetch(bypass_middle);
        }
        *self.required_inbox_prefix = match *self.required_inbox_prefix {
            RequiredInboxPrefix::Draining {
                reason:
                    RequiredInboxPrefixReason::SelfSnapshot
                    | RequiredInboxPrefixReason::SelfSignalSnapshot,
                ..
            } => RequiredInboxPrefix::Ready(RequiredInboxPrefixReason::Fetch {
                kind: dreamvm_process::ResidentInboxFetchKind::Free,
                bypass_middle: false,
            }),
            RequiredInboxPrefix::Draining {
                reason: RequiredInboxPrefixReason::PrivateSignals,
                staged_left: 0,
            } if self.process.status == ProcessStatus::Suspended
                && self.process.has_suspend_hold() =>
            {
                // This complete receive-local fold owns no fetch debit or
                // selected candidate. A hold prevents its ordinary reentry;
                // release the finished barrier so the same owner can admit
                // Resume without consuming any instruction's fetch receipt.
                RequiredInboxPrefix::Idle
            }
            RequiredInboxPrefix::Draining {
                reason:
                    reason @ (RequiredInboxPrefixReason::Fetch { .. }
                    | RequiredInboxPrefixReason::PrivateSignals),
                ..
            }
            | RequiredInboxPrefix::Ready(reason) => RequiredInboxPrefix::Ready(reason),
            _ => RequiredInboxPrefix::Idle,
        };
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
        let mut peer = PeerWithdrawal::new_with_runtime(self.store, peer, self.runtime_owner)?;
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
        let Some(peer) = self
            .store
            .writable_address_with_runtime(pid, self.runtime_owner)?
        else {
            return Ok(None);
        };
        self.with_peer_process_address_mut(peer, visit).map(Some)
    }

    /// Borrow the stopped peer's original process and heap as one lexical owner.
    /// No collection or execution is performed by this boundary. The callback
    /// observes whether the original BEAM Task has no active receive candidate
    /// or terminal attachment before attempting front publication.
    #[cfg(feature = "beam")]
    pub(crate) fn with_stopped_peer_terms<R>(
        &mut self,
        pid: &Pid,
        visit: impl for<'heap> FnOnce(
            &mut Process,
            dreamvm_gc::ProcessTermScope<'heap>,
            Option<usize>,
            bool,
        ) -> R,
    ) -> Result<Option<R>, ResidentSeatError> {
        self.with_peer_body_mut(pid, |_, peer| {
            if peer.process.persistent_literal_release_freezes_source()
                || peer
                    .pending_gc
                    .as_ref()
                    .and_then(|seat| seat[0].as_ref())
                    .is_some_and(crate::run_loop::PendingGc::freezes_source)
            {
                return (None, PeerDisposition::Restore);
            }
            let stopped_stack_words = match &peer.execution {
                ResidentExecution::Active(ActiveExecution::Beam(task)) => {
                    Some(task.interp.stack_words)
                }
                _ => None,
            };
            let front_publication_ready = !peer.required_inbox_prefix.is_pending()
                && matches!(
                    &peer.execution,
                    ResidentExecution::Active(ActiveExecution::Beam(task))
                        if !task.as_ref().interp.has_active_resident_receive_candidate()
                )
                && peer.pending_owner_exit.is_none()
                && peer.deferred_owner_exit.is_none();
            let ResidentBodyContents { process, heap, .. } = peer
                .contents
                .as_mut()
                .expect("a withdrawn peer retains its original body");
            let value = heap.with_term_scope(|scope| {
                visit(process, scope, stopped_stack_words, front_publication_ready)
            });
            (Some(value), PeerDisposition::Restore)
        })
        .map(Option::flatten)
    }

    /// Complete only this send's newly nominated Action under the original peer.
    /// A failed queue finish restores the peer and leaves its Action necessary.
    #[cfg(feature = "beam")]
    pub(crate) fn with_stopped_send_peer_terms<R>(
        &mut self,
        pid: &Pid,
        action: PreparedPendingResident,
        publish_charge: impl FnOnce(u32),
        visit: impl for<'heap> FnOnce(
            &mut Process,
            dreamvm_gc::ProcessTermScope<'heap>,
            Option<usize>,
            bool,
        ) -> (R, bool),
    ) -> Result<Option<(R, bool)>, ResidentSeatError> {
        if self.addresses_pid(pid) {
            return Err(ResidentSeatError::Duplicate);
        }
        let Some(address) = self.address_by_pid(pid)? else {
            return Ok(None);
        };
        self.prevalidate()?;
        let mut peer = PeerWithdrawal::new_with_runtime(self.store, address, self.runtime_owner)?;
        let queued = matches!(peer.origin, LeaseOrigin::Queued(_));
        let pending_special = peer.store.pending_trap.members.contains(&address.slot)
            || peer.store.pending_service.members.contains(&address.slot)
            || peer
                .store
                .pending_owner_exit
                .members
                .contains(&address.slot);
        let body = peer.body_mut();
        if body.process.persistent_literal_release_freezes_source()
            || body
                .pending_gc
                .as_ref()
                .and_then(|seat| seat[0].as_ref())
                .is_some_and(crate::run_loop::PendingGc::freezes_source)
        {
            // Drop restores the untouched peer and leaves the original Action
            // for owned Inbox publication after the collection phase.
            return Ok(None);
        }
        let stopped_stack_words = match &body.execution {
            ResidentExecution::Active(ActiveExecution::Beam(task)) => Some(task.interp.stack_words),
            _ => None,
        };
        let ready = !body.required_inbox_prefix.is_pending()
            && !pending_special
            && action.insert
            && action.address == address
            && action.kind == PendingResidentKind::Action
            && matches!(
                &body.execution,
                ResidentExecution::Active(ActiveExecution::Beam(task))
                    if !task.as_ref().interp.has_active_resident_receive_candidate()
                        && task.as_ref().pending_resident_materialization.is_none()
            )
            && body.pending_owner_exit.is_none()
            && body.deferred_owner_exit.is_none()
            && body.pending_service.is_none()
            && body.process.pending_trap.is_none();
        let ResidentBodyContents { process, heap, .. } = body
            .contents
            .as_mut()
            .expect("a withdrawn peer retains its body");
        let (value, completed) =
            heap.with_term_scope(|scope| visit(process, scope, stopped_stack_words, ready));
        if completed && ready {
            let charge = body.settle_signal_count_units();
            if charge != 0 {
                // Settlement is irreversible even if the following queue
                // finish refuses and leaves the original Action for retry.
                publish_charge(charge);
            }
        }
        let disposition = if completed && ready && !queued {
            PeerDisposition::Queued { front: false }
        } else {
            PeerDisposition::Restore
        };
        let finished = peer
            .finish(
                disposition,
                self.address,
                self.lease_generation,
                self.origin,
            )
            .is_ok();
        // On finish refusal Drop restores the exact original gap. The caller
        // must publish its prepared Action rather than replay the accepted send.
        Ok(Some((value, completed && ready && finished)))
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
        let mut peer =
            PeerWithdrawal::new_with_runtime(self.store, peer_address, self.runtime_owner)?;
        let current = CurrentResidentProjection {
            _current_process_borrow: self.process,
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
            _current_process_borrow: self.process,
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

    /// Join one already-reserved local BEAM child to its exact parent lease.
    ///
    /// The caller prepares its return value before entering this publication
    /// tail. Every relationship and resident seat is reserved while the PID is
    /// still private. A failed directory publication restores the parent
    /// backlink and drops the installed private seat.
    #[cfg(feature = "beam")]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn admit_selected_local_beam_child(
        &mut self,
        state: &mut ProcessState,
        reserved: dreamvm_process::ReservedProcess,
        intent: SpawnIntent,
        pending_storage: PreparedPendingPlanStorage,
        seq_trace: Option<PendingBeamSeqTrace>,
        trace_flags: Option<u32>,
        system_process: bool,
        link: Option<dreamvm_process::SelectedLocalSpawnLink>,
        monitor: Option<dreamvm_process::SelectedLocalSpawnMonitor>,
        mut monitor_ref: Option<DreamRef>,
        monitor_tag: &mut Option<dreamvm_term::OwnedTerm>,
        lifecycle: &mut Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
        revoked: &mut bool,
        commit_parent_result: &mut impl FnMut(&mut dreamvm_process::Process),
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
            system_process,
            trace_flags,
            linked,
            priority_link,
            monitor_ref.clone(),
        )?;
        #[cfg(all(test, feature = "test-observability"))]
        let fail_publication = std::mem::take(&mut self.store.fail_next_beam_child_publication);
        let seat = self
            .store
            .prepare_runtime_seat(
                candidate,
                &publication,
                ResidentExecution::PendingSpawn(
                    pending_storage.install(PendingPlan::Beam(intent, seq_trace)),
                ),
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
        #[cfg(all(test, feature = "test-observability"))]
        if fail_publication {
            publication.corrupt_private_publication_for_test();
        }
        // Each move stays outside the coordinator until exact PID publication
        // succeeds. A revoked publication invokes no prepared parent effect.
        let mut resident = Some(resident);
        let mut alias_reservation = alias_reservation;
        let mut commit_parent = |claim| {
            let _ = resident.take().expect("one private resident").commit(claim);
            self.process.commit_selected_local_spawn_parent(
                child.clone(),
                linked,
                priority_link,
                monitor_ref.take(),
                priority_monitor,
                monitor_tag.take(),
                alias_mode,
            );
            commit_parent_result(self.process);
            if let Some(alias) = alias_reservation.take() {
                assert!(
                    alias.commit(),
                    "a leased local spawn retains its alias reservation"
                );
            }
        };
        match publication.try_publish_with_claim(&mut commit_parent) {
            Some(true) => {}
            Some(false) => return Err(SpawnLimitError),
            None => {
                *revoked = true;
                return Err(SpawnLimitError);
            }
        }
        *lifecycle = publication.take_published_lifecycle_permit();
        Ok(child)
    }

    #[cfg(feature = "beam")]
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
        trace: Option<(
            &crate::process_kernel::SelectedInboundDistSpawnTraceRoles,
            &dreamvm_term::OwnedTerm,
        )>,
        vm: Option<&dreamvm_bif_erlang::VmRegistries>,
    ) -> Result<
        (
            Pid,
            Option<crate::process_kernel::PreparedSelectedRelationshipTrace>,
        ),
        SelectedDistSpawnAdmissionFailure,
    > {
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
            trace,
            vm,
        )
    }
}

/// Allocation-free temporary owner of one peer withdrawn under a run lease.
///
/// Withdrawal is same-owner body access: the peer stays resident on this
/// scheduler and its exact queue position is restored on drop. It is not
/// movement, and nothing here transfers residency to another owner.
struct PeerWithdrawal<'store> {
    runtime_owner: Option<&'store dreamvm_term::VmIdentityRuntimeOwner>,
    store: &'store mut ResidentStore,
    address: ResidentAddress,
    lease_generation: LeaseGeneration,
    origin: LeaseOrigin,
    body: Option<ResidentBodyOwner>,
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
    body: Option<ResidentBodyOwner>,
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
            #[cfg(feature = "beam")]
            Membership::Migrating { .. } => Err(ResidentSeatError::StaleDirectory),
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
        Self::new_with_runtime(store, address, None)
    }

    fn new_with_runtime(
        store: &'store mut ResidentStore,
        address: ResidentAddress,
        runtime_owner: Option<&'store dreamvm_term::VmIdentityRuntimeOwner>,
    ) -> Result<Self, ResidentSeatError> {
        if store.recovery.is_some() {
            return Err(ResidentSeatError::RecoveryPending);
        }
        store.prevalidate_address_with_runtime(address, runtime_owner)?;
        let origin = match store.arena[address.slot.index()].membership {
            Membership::Parked => LeaseOrigin::Parked,
            Membership::Queued(gap) => {
                store.prevalidate_gap(address.slot, gap)?;
                LeaseOrigin::Queued(gap)
            }
            #[cfg(feature = "beam")]
            Membership::Migrating { .. } => {
                return Err(ResidentSeatError::StaleDirectory);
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
            runtime_owner,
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
            #[cfg(all(test, feature = "beam", feature = "test-observability"))]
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
                let process = &mut self
                    .body
                    .as_mut()
                    .expect("an armed peer withdrawal owns its body")
                    .process;
                let generation = process
                    .take_generation_claim()
                    .expect("a withdrawn live peer owns its generation claim");
                let claim = match self
                    .store
                    .directory
                    .claim_resident_close(generation, &process.pid)
                {
                    Ok(claim) => claim,
                    Err((_reason, generation)) => {
                        process.install_generation_claim(generation);
                        return Err(ResidentSeatError::StaleDirectory);
                    }
                };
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
        self.store
            .prevalidate_extracted_with_runtime(self.address, body, self.runtime_owner)?;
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
            .prevalidate_extracted_with_runtime(self.address, &body, self.runtime_owner)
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
    body: Option<ResidentBodyOwner>,
    directory_claim: Option<ResidentCloseClaim>,
    _thread_bound: PhantomData<Rc<()>>,
}

impl CloseTransaction<'_> {
    pub(crate) fn body_mut(&mut self) -> &mut ResidentBody {
        self.body
            .as_deref_mut()
            .expect("an armed close owns its resident body")
    }

    /// Withdraw pre-effect terminal inputs for retirement after physical close.
    pub(crate) fn take_terminal_cleanup_admission(
        &mut self,
    ) -> Option<crate::process_kernel::TerminalCleanupAdmission> {
        if !matches!(
            self.body_mut().pending_owner_exit,
            Some(crate::process_kernel::PendingSelectedResidentTerminal::Admission(_))
        ) {
            return None;
        }
        match self.body_mut().pending_owner_exit.take() {
            Some(crate::process_kernel::PendingSelectedResidentTerminal::Admission(admission)) => {
                Some(admission)
            }
            _ => unreachable!("the close retains its exact admission purpose"),
        }
    }

    /// Withdraw accepted trace sources from the exact closing Task.
    #[cfg(feature = "beam")]
    pub(crate) fn take_trace_callback_retirement(
        &mut self,
    ) -> Option<crate::task::ResidentMaterializationSeat> {
        let ResidentExecution::Active(ActiveExecution::Beam(task)) = &mut self.body_mut().execution
        else {
            return None;
        };
        if matches!(
            task.pending_resident_materialization.as_ref(),
            Some(
                crate::task::PendingResidentMaterialization::CallTrace(_)
                    | crate::task::PendingResidentMaterialization::ExceptionFrom(_)
                    | crate::task::PendingResidentMaterialization::Send(_)
                    | crate::task::PendingResidentMaterialization::NameRegistry(_)
                    | crate::task::PendingResidentMaterialization::RootlessTrace(_)
                    | crate::task::PendingResidentMaterialization::LocalSpawn(_)
                    | crate::task::PendingResidentMaterialization::FailedNativeBuild(_)
            )
        ) {
            Some(task.pending_resident_materialization.withdraw())
        } else {
            None
        }
    }

    /// Withdraw NIF cancellation through the exact close-owned execution body.
    /// The returned owner retires after resident and directory destruction.
    #[cfg(feature = "beam")]
    pub(crate) fn take_nif_init_retirement(
        &mut self,
    ) -> Option<dreamvm_interp::ResidentCodeMutationRetirement> {
        match &mut self.body_mut().execution {
            ResidentExecution::Active(ActiveExecution::Beam(task)) => {
                task.interp.take_resident_nif_init_cancellation()
            }
            _ => None,
        }
    }

    /// Withdraw atomic-clear storage through the exact close-owned Task.
    /// Both snapshots and displaced versions retire after physical close.
    #[cfg(feature = "beam")]
    pub(crate) fn take_ets_clear_retirement(
        &mut self,
    ) -> Option<dreamvm_interp::ResidentEtsClearRetirementOwner> {
        match &mut self.body_mut().execution {
            ResidentExecution::Active(ActiveExecution::Beam(task)) => {
                task.interp.take_ets_clear_cancellation()
            }
            _ => None,
        }
    }

    /// Withdraw only the retained trace from the exact precollection task.
    /// Original GC results and heap geometry remain in the close-owned body;
    /// callback sources retire after resident and directory destruction.
    #[cfg(feature = "beam")]
    pub(crate) fn take_gc_trace_retirement(
        &mut self,
    ) -> Option<crate::process_kernel::PendingSelectedGcTrace> {
        let pending = self.body_mut().pending_gc.as_mut()?[0].as_mut()?;
        pending.trace_mut()?.take()
    }

    /// Withdraw an accepted relationship event from the close-owned body.
    /// Its callback sources retire after resident and directory destruction.
    #[cfg(feature = "beam")]
    pub(crate) fn take_relationship_trace_retirement(
        &mut self,
    ) -> Option<crate::process_kernel::PreparedSelectedRelationshipTrace> {
        self.body_mut().pending_relationship_trace.take()
    }

    pub(crate) fn take_startup_cleanup(&mut self) -> Option<ExactChildCleanup> {
        self.body_mut().startup_cleanup.take()
    }

    #[cfg(all(test, feature = "test-observability"))]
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

fn drop_terminal_resident_body(body: ResidentBodyOwner) -> std::thread::Result<()> {
    let ResidentBodyContents {
        #[cfg(test)]
        terminal_status_drop_probe,
        #[cfg(test)]
        drop_probe,
        execution,
        startup_cleanup,
        slot_requests: _,
        required_inbox_prefix: _,

        pending_owner_exit,

        pending_service,
        pending_gc,
        #[cfg(feature = "beam")]
        pending_relationship_trace,

        deferred_owner_exit,
        process,

        heap,
    } = body
        .into_body()
        .contents
        .expect("terminal destruction owns its complete body");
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
    #[cfg(feature = "beam")]
    let mut execution = execution;
    #[cfg(feature = "beam")]
    if let ResidentExecution::Active(ActiveExecution::Beam(task)) = &mut execution
        && let Some(incident) = task.retire_apply_continuations()
    {
        if first.is_none() {
            first = Some(incident);
        } else {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
    #[cfg(feature = "beam")]
    let mut pending_gc = pending_gc;
    #[cfg(feature = "beam")]
    if let Some(pending) = pending_gc.as_mut().and_then(|seat| seat[0].as_mut())
        && let Err(incident) = pending.retire_literal_source()
    {
        if first.is_none() {
            first = Some(incident);
        } else {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
    catch_terminal_drop(pending_gc, &mut first);
    catch_terminal_drop(execution, &mut first);
    catch_terminal_drop(startup_cleanup, &mut first);

    catch_terminal_drop(pending_owner_exit, &mut first);

    catch_terminal_drop(pending_service, &mut first);
    #[cfg(feature = "beam")]
    if let Some(trace) = pending_relationship_trace {
        let retired = trace.retire();
        if let Err(incident) = retired {
            if first.is_none() {
                first = Some(incident);
            } else {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
    }

    catch_terminal_drop(deferred_owner_exit, &mut first);
    catch_terminal_drop(process, &mut first);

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

// The owner flight crosses scheduler threads in migration, so it must be
// `Send` by construction. Thread-bound custody (for example a restored
// `YieldingBifStart`) must stay in its transfer form while it rests here.
#[cfg(feature = "beam")]
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<ResidentBodyOwnerTransfer>();
};

#[cfg(feature = "beam")]
impl ResidentBodyOwnerTransfer {
    fn prepare_pending_rebindings(
        &self,
        target: &mut PreparedMigrationResidentSeat<'_>,
        origin: &ResidentMigrationPendingOrigin,
    ) -> Result<Vec<(PreparedPendingResident, Option<PreparedPendingResident>)>, ResidentSeatError>
    {
        let mut replacements = Vec::new();
        let mut visit =
            |original: PreparedPendingResident,
             provenance: crate::process_kernel::PendingReservationProvenance<'_>| {
                replacements
                    .try_reserve(1)
                    .map_err(|_| ResidentSeatError::Allocation)?;
                let replacement = match provenance {
                    crate::process_kernel::PendingReservationProvenance::Active => {
                        Some(target.prepare_pending_rebind(origin, original)?)
                    }
                    crate::process_kernel::PendingReservationProvenance::Closing(
                        closing,
                        owner_exit,
                    ) => {
                        if original.address != origin.address
                            || closing.address != origin.address
                            || !owner_exit.matches_resident_close(
                                &origin.directory,
                                &origin.pid,
                                origin.address.directory,
                            )
                            || !Arc::ptr_eq(&origin.directory, &target.seat.store.directory)
                            || origin.pid != target.pid
                        {
                            return Err(ResidentSeatError::AdmissionMismatch);
                        }
                        // This cancellation-only cohort retains its original close
                        // reservation and cannot nominate an Active target seat.
                        None
                    }
                };
                replacements.push((original, replacement));
                Ok(())
            };
        if let ResidentBodyExecutionTransfer::ActiveTask(task) = &self.task {
            task.visit_pending_reservations(&mut |ticket| {
                visit(
                    ticket,
                    crate::process_kernel::PendingReservationProvenance::Active,
                )
            })?;
            task.visit_nested_terminal_reservations(&mut visit)?;
        }
        self.metadata
            .terminals
            .visit_pending_reservations(&mut visit)?;
        Ok(replacements)
    }
}

#[cfg(all(
    feature = "relationship-trace-bench",
    target_os = "linux",
    not(loom),
    not(any(test, feature = "test-observability"))
))]
pub(crate) mod relationship_trace_perf;

#[cfg(all(
    feature = "beam",
    any(
        test,
        all(feature = "callback-ancestry-bench", target_os = "linux", not(loom))
    )
))]
pub(crate) mod callback_ancestry_perf;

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

    #[test]
    fn overlapping_prepared_actions_coalesce_at_publication() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let first = fixture
            .store
            .prepare_pending_pid(&pid, PendingResidentKind::Action)
            .expect("first action is admitted");
        let second = fixture
            .store
            .prepare_pending_pid(&pid, PendingResidentKind::Action)
            .expect("another monitor admits the same resident before publication");
        fixture.store.commit_prepared_pending(first);
        fixture.store.commit_prepared_pending(second);
        assert_eq!(
            fixture.store.take_pending(PendingResidentKind::Action),
            vec![address]
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn relationship_trace_query_preserves_every_lane_position_and_parked_body() {
        let mut fixture = Fixture::new();
        let mut residents = Vec::new();
        for priority in [
            ProcessPriority::Max,
            ProcessPriority::High,
            ProcessPriority::Normal,
            ProcessPriority::Low,
        ] {
            for _ in 0..3 {
                residents.push(fixture.seat(priority, InitialMembership::Queued));
            }
        }
        residents.push(fixture.seat(ProcessPriority::Normal, InitialMembership::Parked));
        let before = fixture.queue_state();
        let depth = fixture.store.queued_depth.load(Ordering::Acquire);
        let generation = fixture.store.next_lease_generation;
        for (pid, address) in &residents {
            assert!(
                !fixture
                    .store
                    .resident_has_pending_relationship_trace(pid)
                    .unwrap()
            );
            assert_eq!(fixture.store.observe(pid).unwrap(), Some(*address));
            assert_eq!(fixture.queue_state(), before);
            assert_eq!(fixture.store.queued_depth.load(Ordering::Acquire), depth);
        }
        assert_eq!(fixture.store.next_lease_generation, generation);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn relationship_trace_query_qualifies_enabled_exact_routes() {
        let mut fixture = Fixture::new();
        let (pid, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let _directory = route_fixture_residents(&mut fixture);
        let before = fixture.queue_state();
        assert!(
            !fixture
                .store
                .resident_has_pending_relationship_trace(&pid)
                .unwrap()
        );
        assert_eq!(fixture.queue_state(), before);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn relationship_trace_query_keeps_the_original_retained_source() {
        let mut fixture = Fixture::new();
        let (pid, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let mut source =
            Some(crate::process_kernel::PreparedSelectedRelationshipTrace::qualification_empty());
        fixture
            .store
            .retain_pending_relationship_trace(&pid, &mut source)
            .unwrap();
        assert!(source.is_none());
        let before = fixture.queue_state();
        for _ in 0..8 {
            assert!(
                fixture
                    .store
                    .resident_has_pending_relationship_trace(&pid)
                    .unwrap()
            );
            assert_eq!(fixture.queue_state(), before);
        }
        let trace = fixture
            .store
            .take_pending_relationship_trace(&pid)
            .unwrap_or_else(|_| panic!("the original source remains withdrawable"))
            .unwrap();
        assert!(trace.retire().is_ok());
        assert!(
            !fixture
                .store
                .resident_has_pending_relationship_trace(&pid)
                .unwrap()
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn relationship_trace_query_retains_lease_error_order_without_mutation() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let original_gap = fixture.store.arena[address.slot.index()].membership;
        let original_generation = fixture.store.next_lease_generation;
        fixture.corrupt_normal_endpoint(true);
        let corrupt_queue = fixture.queue_state();
        fixture.store.next_lease_generation = LeaseGeneration(u64::MAX);
        assert!(matches!(
            fixture.store.resident_has_pending_relationship_trace(&pid),
            Err(ResidentSeatError::LeaseGenerationExhausted)
        ));
        fixture.store.next_lease_generation = original_generation;
        assert!(matches!(
            fixture.store.resident_has_pending_relationship_trace(&pid),
            Err(ResidentSeatError::StaleDirectory)
        ));
        assert_eq!(fixture.queue_state(), corrupt_queue);
        fixture.store.arena[address.slot.index()].membership = original_gap;
        let lease = fixture.store.lease(address).unwrap();
        drop(lease);
        let recovery_queue = fixture.queue_state();
        assert!(matches!(
            fixture.store.resident_has_pending_relationship_trace(&pid),
            Err(ResidentSeatError::RecoveryPending)
        ));
        assert_eq!(fixture.queue_state(), recovery_queue);
        assert!(fixture.store.restore_one_recovery().unwrap());
        let foreign_home = std::thread::spawn(|| std::thread::current().id())
            .join()
            .unwrap();
        let original_home = fixture.store.home_thread.replace(foreign_home);
        assert!(matches!(
            fixture.store.resident_has_pending_relationship_trace(&pid),
            Err(ResidentSeatError::WrongHome)
        ));
        fixture.store.home_thread = original_home;
        assert!(
            !fixture
                .store
                .resident_has_pending_relationship_trace(&pid)
                .unwrap()
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn relationship_trace_query_distinguishes_absent_foreign_and_invalid_seats() {
        let mut fixture = Fixture::new();
        let (absent, _, unused_body) = fixture.body(ProcessPriority::Normal);
        assert!(
            !fixture
                .store
                .resident_has_pending_relationship_trace(&absent)
                .unwrap()
        );
        drop(unused_body);
        let mut foreign = Fixture::new();
        let (foreign_pid, _) = foreign.seat(ProcessPriority::Normal, InitialMembership::Parked);
        assert!(matches!(
            fixture
                .store
                .resident_has_pending_relationship_trace(&foreign_pid),
            Err(ResidentSeatError::ForeignPid)
        ));
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let original = fixture.store.arena[address.slot.index()].membership;
        for invalid in [
            Membership::Vacant {
                free_next: SlotId::NONE,
            },
            Membership::Closing {
                lease: LeaseGeneration(1),
                origin: LeaseOrigin::Parked,
            },
        ] {
            fixture.store.arena[address.slot.index()].membership = invalid;
            assert!(matches!(
                fixture.store.resident_has_pending_relationship_trace(&pid),
                Err(ResidentSeatError::StaleDirectory)
            ));
            assert!(matches!(
                fixture.store.prevalidate_lease(address),
                Err(ResidentSeatError::StaleDirectory)
            ));
        }
        fixture.store.arena[address.slot.index()].membership = Membership::Migrating {
            transfer: LeaseGeneration(1),
            origin: LeaseOrigin::Parked,
        };
        assert!(
            !fixture
                .store
                .resident_has_pending_relationship_trace(&pid)
                .unwrap()
        );
        assert!(matches!(
            fixture.store.prevalidate_lease(address),
            Err(ResidentSeatError::StaleDirectory)
        ));
        fixture.store.arena[address.slot.index()].membership = original;
        let original_route = fixture.store.arena[address.slot.index()].route_epoch;
        fixture.store.arena[address.slot.index()].directory_generation = None;
        assert!(matches!(
            fixture.store.resident_has_pending_relationship_trace(&pid),
            Err(ResidentSeatError::StaleDirectory)
        ));
        fixture.store.arena[address.slot.index()].directory_generation = Some(address.directory);
        fixture.store.arena[address.slot.index()].route_epoch = original_route;
    }

    #[cfg(feature = "beam")]
    #[test]
    fn migrating_process_observation_does_not_panic() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        fixture.store.arena[address.slot.index()].membership = Membership::Migrating {
            transfer: LeaseGeneration(1),
            origin: LeaseOrigin::Parked,
        };
        let mut observed = false;
        fixture.store.visit_any_process(&pid, &mut |proc| {
            if proc.is_some() {
                observed = true;
            }
        });
        assert!(
            !observed,
            "migrating process must be observed as None without panicking"
        );
        let mut observed_mut = false;
        fixture.store.visit_any_process_mut(&pid, &mut |proc| {
            if proc.is_some() {
                observed_mut = true;
            }
        });
        assert!(
            !observed_mut,
            "migrating process mut must be observed as None without panicking"
        );
    }

    struct Fixture {
        table: ProcessTable,
        store: ResidentStore,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_limit(ProcessLimit::DEFAULT.get())
        }

        fn with_limit(limit: u32) -> Self {
            let table = ProcessTable::new_with_runtime_limits(
                Arc::new(AtomTable::default()),
                Arc::new(SpawnDefaultsStore::new()),
                Arc::new(PendingWorkDefaultsStore::new()),
                ProcessLimit::new(limit).expect("the fixture process limit is valid"),
            );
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
        ) -> (Pid, DirectoryGeneration, ResidentBodyOwner) {
            self.body_with_opts(priority, SpawnOpts::default())
        }

        fn body_with_opts(
            &mut self,
            priority: ProcessPriority,
            opts: SpawnOpts,
        ) -> (Pid, DirectoryGeneration, ResidentBodyOwner) {
            let reserved =
                ProcessState::reserve_direct_process(&mut self.table, opts, self.store.home())
                    .expect("the fixture reserves one exact process owner");
            let (candidate, mut publication) = reserved
                .into_runtime_admission()
                .expect("the fixture reservation belongs to the Store");
            let pid = candidate.pid().clone();
            let generation = candidate.directory_generation();
            let (mut process, heap) = candidate
                .into_process_parts(&publication)
                .expect("the fixture retains its exact directory token");
            #[cfg(feature = "beam")]
            let mut heap = heap;
            process.flags.priority = priority;
            #[cfg(feature = "beam")]
            let execution = ResidentExecution::Active(ActiveExecution::Beam(BeamTaskOwner::new(
                active_beam_task(&pid, &self.table, &mut heap),
            )));
            #[cfg(not(feature = "beam"))]
            let execution = ResidentExecution::Active(ActiveExecution::Taskless);
            let mut body = ResidentBody::new(process, heap, execution);
            assert_eq!(
                publication.try_publish_with_claim(&mut |claim| {
                    body.process.install_generation_claim(claim);
                }),
                Some(true)
            );
            (pid, generation, body)
        }

        fn seat(
            &mut self,
            priority: ProcessPriority,
            membership: InitialMembership,
        ) -> (Pid, ResidentAddress) {
            let (pid, generation, body) = self.body(priority);
            let route = self.table.pid_directory_handle().resolve_route(&pid).ok();
            let prepared = self
                .store
                .prepare_seat(&pid, generation, route.as_ref(), &body.process)
                .expect("the real directory observation is current");
            let address = match prepared.publish(body, membership) {
                Ok(address) => address,
                Err((_, _)) => panic!("the execution and membership match the process"),
            };
            (pid, address)
        }

        #[cfg(feature = "beam")]
        fn seat_bound(&mut self, priority: ProcessPriority, binding: usize) -> Pid {
            let (pid, generation, body) = self.body_with_opts(
                priority,
                SpawnOpts {
                    scheduler_binding: core::num::NonZeroUsize::new(binding),
                    ..SpawnOpts::default()
                },
            );
            let route = self.table.pid_directory_handle().resolve_route(&pid).ok();
            let prepared = self
                .store
                .prepare_seat(&pid, generation, route.as_ref(), &body.process)
                .unwrap();
            assert!(prepared.publish(body, InitialMembership::Queued).is_ok());
            pid
        }

        #[cfg(feature = "beam")]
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

        #[cfg(feature = "beam")]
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
            let (pid, generation, body) = self.body(priority);
            let route = self.table.pid_directory_handle().resolve_route(&pid).ok();
            let prepared = self
                .store
                .prepare_seat(&pid, generation, route.as_ref(), &body.process)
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
        heap: &mut ProcessHeap,
    ) -> Task {
        let module = crate::portable_return_test_module("active_beam_lease");
        let activated = crate::activate_test_module_for_table(table, module);
        let interp =
            heap.with_term_scope(|scope| InterpreterProcess::new_in_term_scope(pid.clone(), scope));
        Task::new(pid.clone(), interp, activated)
    }

    #[cfg(feature = "beam")]
    fn install_active_beam(lease: &mut RunLease<'_>, table: &dreamvm_process::ProcessTable) {
        let body = lease.body_mut().contents.as_mut().unwrap();
        let task = active_beam_task(&body.process.pid, table, &mut body.heap);
        lease.body_mut().execution =
            ResidentExecution::Active(ActiveExecution::Beam(BeamTaskOwner::new(task)));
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
    fn route_fixture_residents(fixture: &mut Fixture) -> Arc<PidDirectory> {
        let directory = fixture.table.pid_directory_handle();
        fixture
            .table
            .install_inbox_directory(directory.enable_inbox_routes());
        let home = fixture.store.home();
        for (pid, generation) in fixture.store.stopped_resident_routes() {
            let mut seat = fixture
                .store
                .install_initial_route(&pid, generation, home)
                .unwrap();
            directory
                .prepare_initial_route(seat.generation_claim_mut(), home)
                .unwrap()
                .publish();
            seat.commit();
        }
        directory
    }

    #[cfg(feature = "beam")]
    #[test]
    fn original_body_allocation_refills_without_replacing_its_seat() {
        let mut fixture = Fixture::new();
        let (pid, _, mut body) = fixture.body(ProcessPriority::Normal);
        let original = &*body as *const ResidentBody;
        let contents = body.take_transfer_contents();
        assert!(body.contents.is_none());
        assert_eq!(contents.process.pid, pid);
        body.restore_transfer_contents(contents);
        assert_eq!(&*body as *const ResidentBody, original);
        assert_eq!(body.process.pid, pid);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn original_task_allocation_refills_without_replacing_its_seat() {
        let mut fixture = Fixture::new();
        let (pid, _, mut body) = fixture.body(ProcessPriority::Normal);
        let original = &*body as *const ResidentBody;
        let mut contents = body.take_transfer_contents();
        let ResidentExecution::Active(ActiveExecution::Beam(task)) = contents.execution else {
            panic!("the actual fixture owns one complete interpreter task")
        };
        let task_seat = task.as_ref() as *const Task;
        let (task, storage) = task.into_original_storage();
        assert!(storage.is_empty());
        assert_eq!(storage.capacity(), 1);
        let task = BeamTaskOwner::refill(storage, task);
        assert_eq!(task.as_ref() as *const Task, task_seat);
        assert_eq!(task.pid, pid);
        contents.execution = ResidentExecution::Active(ActiveExecution::Beam(task));
        body.restore_transfer_contents(contents);
        assert_eq!(&*body as *const ResidentBody, original);
    }

    #[cfg(feature = "beam")]
    #[test]
    fn refused_binding_handoff_retains_original_binding_and_queue() {
        let mut fixture = Fixture::new();
        let moving = fixture.seat_bound(ProcessPriority::Low, 1);
        fixture
            .store
            .with_resident_mut(&moving, |process| process.set_scheduler_binding(2))
            .unwrap();
        let (neighbor, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        route_fixture_residents(&mut fixture);
        assert_eq!(
            fixture.store.migration_candidate().unwrap(),
            Some(neighbor.clone())
        );
        assert_eq!(
            fixture
                .store
                .binding_migration_destination(&moving)
                .unwrap(),
            Some(1)
        );
        let original = fixture.store.observe(&moving).unwrap().unwrap();
        let (source, body) = fixture.store.withdraw_migration(&moving).unwrap();
        fixture
            .store
            .abort_prepared_migration(source, body)
            .unwrap_or_else(|_| panic!("unpublished movement retains its exact source"));
        fixture.store.audit_directory_mirror();
        assert_eq!(fixture.store.observe(&moving).unwrap(), Some(original));
        assert_eq!(
            fixture
                .store
                .binding_migration_destination(&moving)
                .unwrap(),
            Some(1)
        );
        let lease = fixture.store.dequeue().unwrap().unwrap();
        assert_eq!(lease.process().pid, neighbor);
        lease.finish_parked();
        assert!(fixture.store.dequeue().unwrap().is_none());
    }

    #[cfg(feature = "beam")]
    #[test]
    fn binding_handoff_preserves_low_priority_rotation_past_paused_neighbors() {
        for position in 0..3 {
            let mut fixture = Fixture::new();
            let mut eligible = Vec::new();
            for index in 0..3 {
                let priority = if index == 2 {
                    ProcessPriority::Normal
                } else {
                    ProcessPriority::Low
                };
                if index == position {
                    let moving = fixture.seat_bound(priority, 1);
                    fixture
                        .store
                        .with_resident_mut(&moving, |process| process.set_scheduler_binding(2))
                        .unwrap();
                } else {
                    eligible.push((
                        fixture.seat(priority, InitialMembership::Queued).0,
                        priority,
                    ));
                }
            }
            eligible.sort_by_key(|(_, priority)| {
                if *priority == ProcessPriority::Normal {
                    0
                } else {
                    1
                }
            });
            for (expected, _) in eligible {
                let lease = fixture.store.dequeue().unwrap().unwrap();
                assert_eq!(lease.process().pid, expected);
                lease.finish_parked();
            }
            assert!(fixture.store.dequeue().unwrap().is_none());
            assert!(!fixture.store.has_online_queued(1));
        }
    }

    #[test]
    fn a_seated_body_without_live_or_closing_claim_cannot_be_leased() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let claim = fixture.store.arena[address.slot.index()]
            .body
            .as_mut()
            .unwrap()
            .process
            .take_generation_claim()
            .expect("one live generation claim");
        assert!(matches!(
            fixture.store.observe(&pid),
            Err(ResidentSeatError::StaleDirectory)
        ));
        assert!(matches!(
            fixture.store.lease(address),
            Err(ResidentSeatError::StaleDirectory)
        ));
        fixture.store.arena[address.slot.index()]
            .body
            .as_mut()
            .unwrap()
            .process
            .install_generation_claim(claim);
        let mut lease = fixture
            .store
            .lease(address)
            .expect("the restored live claim qualifies");
        lease.with_exact_resident(|mut resident, _heap| {
            let claim = resident
                .process_mut()
                .take_generation_claim()
                .expect("the live projection holds its claim");
            assert!(matches!(
                resident.prevalidate_close(),
                Err(ResidentSeatError::StaleDirectory)
            ));
            resident.process_mut().install_generation_claim(claim);
        });
        lease.finish_parked();
        fixture.store.audit_directory_mirror();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn migration_placeholder_restores_original_slot_after_neighbors_run() {
        let mut fixture = Fixture::new();
        let (first, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (moving, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (last, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let directory = route_fixture_residents(&mut fixture);
        let address = fixture.store.observe(&moving).unwrap().unwrap();
        let pending = fixture
            .store
            .prepare_pending_pid(&moving, PendingResidentKind::Action)
            .unwrap();
        fixture.store.commit_prepared_pending(pending);
        let route = directory.resolve_route(&moving).unwrap();
        let ingress = route.open_arrival_ingress().unwrap();
        let fence = ingress.prepare_owner_transfer(None).unwrap();
        let (source, mut body) = fixture.store.withdraw_migration(&moving).unwrap();
        let original_body = &*body as *const ResidentBody;
        let mut migration = directory
            .begin_owner_migration(
                body.process.generation_claim_mut().unwrap(),
                &moving,
                1,
                fence,
            )
            .unwrap_or_else(|_| panic!("the exact owner fence permits movement"));
        assert!(fixture.store.observe(&moving).unwrap().is_none());
        assert!(
            fixture
                .store
                .pending_pids(PendingResidentKind::Action)
                .is_empty()
        );
        assert!(fixture.store.pending_action.members.contains(&address.slot));
        for expected in [first, last] {
            let lease = fixture.store.dequeue().unwrap().unwrap();
            assert_eq!(lease.process().pid, expected);
            lease.finish_parked();
        }
        assert!(fixture.store.dequeue().unwrap().is_none());
        let restoration = migration.prepare_source_restoration().unwrap();
        let restored = fixture
            .store
            .restore_migration(source, body, &restoration)
            .unwrap_or_else(|_| panic!("the original placeholder accepts its body"));
        restoration.publish();
        fixture
            .store
            .finish_installed_arrival_claim(restored, &mut migration)
            .unwrap();
        fixture.store.audit_directory_mirror();
        assert_eq!(restored.slot, address.slot);
        assert_eq!(
            &**fixture.store.arena[restored.slot.index()]
                .body
                .as_ref()
                .unwrap() as *const ResidentBody,
            original_body
        );
        assert_eq!(
            fixture.store.pending_pids(PendingResidentKind::Action),
            vec![moving.clone()]
        );
        let lease = fixture.store.dequeue().unwrap().unwrap();
        assert_eq!(lease.process().pid, moving);
        lease.finish_parked();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn unpaired_movement_guard_keeps_surviving_flight_claim_fail_closed() {
        let mut fixture = Fixture::new();
        let (pid, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let directory = route_fixture_residents(&mut fixture);
        let ingress = directory
            .resolve_route(&pid)
            .unwrap()
            .open_arrival_ingress()
            .unwrap();
        let fence = ingress.prepare_owner_transfer(None).unwrap();
        let (source, mut body) = fixture.store.withdraw_migration(&pid).unwrap();
        let original = body.process.generation_claim().unwrap().route_epoch();
        let migration = directory
            .begin_owner_migration(body.process.generation_claim_mut().unwrap(), &pid, 1, fence)
            .unwrap_or_else(|_| panic!("the exact flight begins movement"));
        let advanced = body.process.generation_claim().unwrap().route_epoch();
        assert_ne!(advanced, original);
        drop(migration);

        assert_eq!(
            body.process.generation_claim().unwrap().route_epoch(),
            advanced,
            "dropping a separate guard cannot take the body's unique claim"
        );
        assert_eq!(body.process.generation_claim().unwrap().home(), Some(0));
        assert!(fixture.store.observe(&pid).unwrap().is_none());
        assert_eq!(
            directory.resolve_route(&pid).unwrap_err(),
            PidMigrationError::NotActive,
            "an ownerless Active route would admit cross-owner effects"
        );
        assert!(fixture.store.migration_origin(&source).is_ok());
        fixture.store.audit_directory_mirror();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn migration_ack_retires_source_only_after_actual_target_seating() {
        let mut fixture = Fixture::new();
        let (moving, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let directory = route_fixture_residents(&mut fixture);
        let original_retry = fixture
            .store
            .prepare_pending_pid(&moving, PendingResidentKind::OwnerExit)
            .unwrap();
        let pending_trap = fixture
            .store
            .prepare_pending_pid(&moving, PendingResidentKind::Trap)
            .unwrap();
        fixture.store.commit_prepared_pending(pending_trap);
        let route = directory.resolve_route(&moving).unwrap();
        let ingress = route.open_arrival_ingress().unwrap();
        let fence = ingress.prepare_owner_transfer(None).unwrap();
        let (source, mut body) = fixture.store.withdraw_migration(&moving).unwrap();
        let pending_origin = fixture
            .store
            .prepare_migration_pending_origin(&source)
            .unwrap();
        let original_body = &*body as *const ResidentBody;
        let membership = source.membership();
        let mut migration = directory
            .begin_owner_migration(
                body.process.generation_claim_mut().unwrap(),
                &moving,
                1,
                fence,
            )
            .unwrap_or_else(|_| panic!("the exact owner fence permits movement"));
        let mut target = ResidentStore::new(
            fixture.table.identity_domain().clone(),
            directory.clone(),
            1,
        );
        target.claim_current_thread().unwrap();
        let activation = migration.prepare_activation().unwrap();
        let mut seat = target
            .prepare_migration_seat(&activation, &body, membership)
            .unwrap();
        assert!(matches!(
            seat.prepare_pending_rebind(
                &pending_origin,
                PreparedPendingResident {
                    address: seat.seat.address,
                    ..original_retry
                }
            ),
            Err(ResidentSeatError::AdmissionMismatch)
        ));
        let target_retry = seat
            .prepare_pending_rebind(&pending_origin, original_retry)
            .unwrap();
        let target_trap = seat
            .prepare_pending_rebind(&pending_origin, pending_trap)
            .unwrap();
        assert!(target_retry.insert);
        assert!(!target_trap.insert);
        assert_eq!(original_retry.address, source.address);
        assert_ne!(target_retry.address, original_retry.address);
        let ack = seat
            .publish(body, activation)
            .unwrap_or_else(|_| panic!("the exact target seat publishes the original body"));
        let address = ack.address();
        target
            .finish_installed_arrival_claim(address, &mut migration)
            .unwrap();
        target.audit_directory_mirror();
        target.commit_prepared_pending(target_retry);
        target.commit_prepared_pending(target_trap);
        assert_eq!(
            target.pending_pids(PendingResidentKind::OwnerExit),
            vec![moving.clone()]
        );
        assert_eq!(
            target.pending_pids(PendingResidentKind::Trap),
            vec![moving.clone()]
        );
        fixture
            .store
            .commit_migration(source, ack)
            .unwrap_or_else(|_| panic!("actual target installation retires the placeholder"));
        fixture.store.audit_directory_mirror();
        target.audit_directory_mirror();
        assert!(fixture.store.observe(&moving).unwrap().is_none());
        assert!(fixture.store.dequeue().unwrap().is_none());
        let address = target.observe(&moving).unwrap().unwrap();
        assert_eq!(
            &**target.arena[address.slot.index()].body.as_ref().unwrap() as *const ResidentBody,
            original_body
        );
        let lease = target.dequeue().unwrap().unwrap();
        assert_eq!(lease.process().pid, moving);
        lease.finish_parked();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn online_dequeue_preserves_bound_membership_until_scheduler_returns() {
        let mut fixture = Fixture::new();
        fixture.store.home = 1;
        let bound = fixture.seat_bound(ProcessPriority::Max, 2);
        let (unbound, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let bound_address = fixture.store.observe(&bound).unwrap().unwrap();
        let bound_membership = fixture.store.arena[bound_address.slot.index()].membership;
        assert!(!fixture.store.has_online_queued(1));
        assert!(fixture.store.dequeue_online(1).unwrap().is_none());
        assert_eq!(
            fixture.store.arena[bound_address.slot.index()].membership,
            bound_membership
        );
        let lease = fixture.store.dequeue_online(2).unwrap().unwrap();
        assert_eq!(lease.process().pid, bound);
        lease.finish_parked();
        let lease = fixture.store.dequeue_online(2).unwrap().unwrap();
        assert_eq!(lease.process().pid, unbound);
        lease.finish_parked();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn offline_dequeue_preserves_original_priority_rotation() {
        let mut fixture = Fixture::new();
        fixture.store.home = 1;
        let bound = fixture.seat_bound(ProcessPriority::Normal, 2);
        let (low, _) = fixture.seat(ProcessPriority::Low, InitialMembership::Queued);
        let (normal, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        assert!(!fixture.store.has_online_queued(1));
        assert!(fixture.store.dequeue_online(1).unwrap().is_none());
        let lease = fixture.store.dequeue_online(2).unwrap().unwrap();
        assert_eq!(lease.process().pid, bound);
        lease.finish_parked();
        let lease = fixture.store.dequeue_online(2).unwrap().unwrap();
        assert_eq!(lease.process().pid, normal);
        lease.finish_parked();
        let lease = fixture.store.dequeue_online(2).unwrap().unwrap();
        assert_eq!(lease.process().pid, low);
        lease.finish_parked();
    }

    #[cfg(feature = "beam")]
    #[test]
    fn current_self_send_target_requires_internal_pid_provenance() {
        let mut fixture = Fixture::new();
        let (current, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let external_same_wire = Pid::external(current.to_erly());
        assert_eq!(external_same_wire, current, "PID equality is wire based");
        let runtime_owner =
            dreamvm_term::VmIdentityRuntimeOwner::new(fixture.table.identity_domain().clone());
        let mut lease = fixture.store.lease(address).expect("current resident");
        install_active_beam(&mut lease, &fixture.table);

        lease
            .with_active_beam_owner(Some(&runtime_owner), |scope| {
                let (_, _, _, resident) = scope.into_parts();
                assert!(resident.is_current_pid(&current));
                assert!(
                    !resident.is_current_pid(&external_same_wire),
                    "an external same-wire target cannot publish into the current Inbox"
                );
            })
            .expect("the resident owns active BEAM execution");
        lease.finish_parked();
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
                let (task, _heap, _roots, mut residents) = scope.into_parts();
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
                let (task, _heap, _roots, residents) = scope.into_parts();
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
                let (_, _, _, resident) = scope.into_parts();
                assert!(resident.startup_cleanup_matches());
            })
            .expect("ordinary BEAM projects without startup cleanup");

        lease.body_mut().startup_cleanup = Some(ExactChildCleanup::new(
            pid.clone(),
            address.directory_generation(),
            crate::spawn_child::ChildExecutionKind::BeamIntent,
        ));
        lease
            .with_active_beam(|scope| {
                let (_, _, _, resident) = scope.into_parts();
                assert!(
                    resident.startup_cleanup_matches(),
                    "an activated ordinary BEAM retains its exact birth cleanup"
                );
            })
            .expect("the activated birth retains its current resident authority");

        lease.body_mut().startup_cleanup = Some(ExactChildCleanup::new(
            pid.clone(),
            address.directory_generation(),
            crate::spawn_child::ChildExecutionKind::BeamFiber,
        ));
        lease
            .with_active_beam(|scope| {
                let (_, _, _, resident) = scope.into_parts();
                assert!(
                    !resident.startup_cleanup_matches(),
                    "ordinary BEAM cannot satisfy a BEAM-fiber cleanup"
                );
            })
            .expect("the active BEAM execution remains exact");

        lease.body_mut().process.flags.is_fiber = true;
        lease
            .with_active_beam(|scope| {
                let (_, _, _, resident) = scope.into_parts();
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
                let (_, _, _, resident) = scope.into_parts();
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
                ResidentExecution::PendingSpawn(
                    PreparedPendingPlanStorage::try_new()
                        .unwrap()
                        .install(PendingPlan::Beam(test_spawn_intent(), None)),
                ),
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

        #[cfg(feature = "beam")]
        {
            assert!(!fixture.store.ensure_beam_queued(&host_pid, false).unwrap());
            assert!(!fixture.store.ensure_beam_queued(&fiber_pid, false).unwrap());
        }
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
        for metadata_only in [false, true] {
            let mut fixture = Fixture::new();
            let (first, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            let (current, address) =
                fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            let (third, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            let mut lease = fixture.store.lease(address).expect("middle resident");
            install_active_beam(&mut lease, &fixture.table);

            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let run = |task: &mut Task| {
                    task.interp.stack_words = 23;
                    panic!("injected active BEAM callback panic");
                };
                if metadata_only {
                    let _ = lease.with_active_beam_state(|scope| {
                        let (task, _fenced, _resident) = scope.into_parts();
                        run(task);
                    });
                } else {
                    let _ = lease.with_active_beam(|scope| {
                        let (task, _heap, _roots, _resident) = scope.into_parts();
                        run(task);
                    });
                }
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
    }

    #[cfg(feature = "beam")]
    fn test_spawn_intent() -> SpawnIntent {
        SpawnIntent::BadFunTuple {
            tuple: dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("child")),
        }
    }

    #[cfg(feature = "beam")]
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
            lease.body_mut().execution = ResidentExecution::PendingSpawn(
                PreparedPendingPlanStorage::try_new()
                    .unwrap()
                    .install(PendingPlan::Beam(test_spawn_intent(), None)),
            );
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

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[test]
    fn false_beam_child_publication_rolls_back_parent_pending_and_admission() {
        use core::convert::Infallible;
        use dreamvm_term::{AtomIndex, PreparedTermBuildPlan};

        let mut fixture = Fixture::with_limit(2);
        let (parent, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        fixture.store.fail_next_beam_child_publication = true;
        let mut parent_lease = fixture
            .store
            .lease_pid(&parent)
            .unwrap()
            .expect("the parent is resident");
        parent_lease
            .with_active_beam(|scope| {
                let (_, mut heap, _, mut resident) = scope.into_parts();
                let mut metadata = resident
                    .process_mut()
                    .prepare_selected_seq_trace_default()
                    .unwrap();
                metadata.selected_replace_flag(dreamvm_process::SeqTraceFlag::Send, true);
                metadata.selected_replace_serial(3, 7);
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let label = builder.small(41)?;
                    builder.select_result(label)
                })
                .unwrap();
                let label = match heap
                    .try_term_tail_build(
                        fixture.table.term_domain_lease(),
                        plan,
                        Vec::new(),
                        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    )
                    .unwrap_or_else(|_| panic!("the immediate token label is valid"))
                {
                    dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(label) => label,
                    dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(_) => {
                        panic!("an immediate token label needs no heap growth")
                    }
                };
                resident.process_mut().commit_selected_seq_trace_token(
                    label,
                    metadata,
                    heap.nil(),
                    true,
                );
            })
            .unwrap();
        let observe_token = |scope: ActiveBeamLeaseScope<'_>| {
            let (_, mut heap, _, resident) = scope.into_parts();
            let (label, metadata) = resident
                .process()
                .selected_seq_trace_snapshot(&mut heap)
                .unwrap()
                .unwrap()
                .expect("the parent retains a nonempty selected token");
            let nil = heap.nil();
            let label = heap
                .with_pinned_term_ref_pair(&label, nil, |label, _| label.as_small())
                .unwrap();
            (
                label,
                metadata.selected_flag_bits(),
                metadata.selected_serial_pair(),
                metadata.selected_sender(&parent),
            )
        };
        let prior_token = parent_lease.with_active_beam(observe_token).unwrap();
        assert_eq!(prior_token, (Some(41), 1, (3, 7), parent.clone().into()));
        assert!(
            parent_lease
                .admit_beam_child(
                    &mut fixture.table,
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
        assert_eq!(
            parent_lease.with_active_beam(observe_token).unwrap(),
            prior_token
        );
        assert!(!parent_lease.has_pending(PendingResidentKind::Spawn));
        parent_lease.finish_parked();
        let retry =
            ProcessState::reserve_child_process(&mut fixture.table, SpawnOpts::default(), 0)
                .expect("failed publication restores the +P claim");
        drop(retry);
        assert_eq!(fixture.store.index.len(), 1);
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
        assert_eq!(
            publication.try_publish_with_claim(&mut |_| {
                panic!("a refused publication cannot transfer a generation claim");
            }),
            Some(false)
        );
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

    /// Maximum structural cost of the sole safe resident authority.
    ///
    /// The guard covers one directory slot and its boxed body, including the
    /// process and heap headers. Lifecycle storage is admitted only when its
    /// producer needs it; retained allocation and population density remain
    /// separate resource obligations.
    // One heap baseline word ensures new cold allocations request reclamation.
    //
    // 1272 = 1248 + 16 + 8, all from `Process` fields (792 -> 816 bytes): the
    // explicit `scheduler_binding` that survives offline suspension (added
    // 2026-10-10, e60b260db), the unsent `busy_port_send` resume request
    // (2026-10-17, d345e3b77), and `mbuf_size`, the original process's
    // heap-fragment word count that message placement reads on every arrival
    // (2026-10-19). All are read on hot wake, arrival and TrapWaiting paths, so
    // they stay inline; moving them behind the rare box would add an
    // allocation to those paths to save 24 bytes per process.
    //
    // 1280 = 1272 + 8 (`Process` 816 -> 824): `pending_process_bif_completion`,
    // which a process-BIF settlement parks on the process instead of carrying
    // in `InterpError` (2026-10-19). That shrank every interpreter error from
    // 728 to 576 bytes.
    //
    // 1288 = 1280 + 8 (one `Inbox` word): `received_fragment_words`, the
    // fragment words of the messages the process has taken since its last
    // collection (OTP `mbuf_sz`), which `total_heap_size` reports and the
    // collection trigger compares with the free block (2026-10-19). The
    // receive commit adds to it, so it lives beside the entries it counts.
    //
    // 1296 = 1288 + 8 (one `Inbox` pointer word): `recv_markers`, the lazily
    // boxed selective-receive marker table (`Option<Box<RecvMarkerTable>>`,
    // OTP's `ErtsMsgQMarkers *`), which stays `None` until `recv_marker_reserve`
    // runs on a non-empty mailbox.
    //
    // The BEAM test-observability composition measures Process=896,
    // ResidentBody=1320 and ResidentSlot=80. Retaining panic containment with
    // its exact retry payload grows that payload from 40 to 48 bytes and the
    // pending terminal from 80 to 88 bytes. The previous body was 1312 bytes.
    // This records slot plus body cost, not whole-process PSS or a memory saving.
    const RECORDED_LIVE_RESIDENT_BYTES: usize = 1400;

    /// Structural density of one current resident.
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
        eprintln!(
            "density components: heap={} startup={} pending_terminal={} deferred_terminal={} cleanup_owner={} origin_allocator={}",
            size_of::<ProcessHeap>(),
            size_of::<Option<ExactChildCleanup>>(),
            size_of::<Option<crate::process_kernel::PendingSelectedResidentTerminal>>(),
            size_of::<Option<crate::process_kernel::PreparedSelectedResidentTerminal>>(),
            size_of::<crate::process_kernel::PreparedResidentTerminalCleanupOwner>(),
            size_of::<dreamvm_alloc::OriginAllocator>()
        );
        assert!(
            size_of::<crate::process_kernel::LivePanicOwnerExitPayload>() <= 48,
            "the retained live panic payload exceeds its recorded 48-byte cost"
        );
        assert!(
            size_of::<Option<crate::process_kernel::PendingSelectedResidentTerminal>>() <= 88,
            "the pending terminal exceeds its recorded 88-byte cost"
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
        eprintln!(
            "semantic layout: InterpreterProcess={} Task={} Process={} ResidentBody={}",
            size_of::<InterpreterProcess>(),
            size_of::<Task>(),
            size_of::<Process>(),
            size_of::<ResidentBody>()
        );

        #[cfg(feature = "beam")]
        assert!(
            size_of::<ResidentBody>() < size_of::<Process>() + size_of::<Task>(),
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
        assert!(matches!(
            fixture
                .store
                .prepare_seat_inner(&pid, original_generation, None, &pid, false),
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

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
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

    #[test]
    fn a_fresh_pid_lease_validates_its_current_address_once() {
        let mut fixture = Fixture::new();
        let (pid, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        fixture.store.dequeue_validation_visits.set(0);
        let lease = fixture.store.lease_pid(&pid).unwrap().unwrap();
        assert_eq!(
            lease
                .store
                .as_ref()
                .unwrap()
                .dequeue_validation_visits
                .get(),
            1
        );
        lease.restore_origin().unwrap();
    }

    /// Deterministic xorshift so a failing seed reproduces exactly.
    #[cfg(feature = "beam")]
    fn next_random(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    /// Random withdraw sequences must leave the lane exactly as the surviving
    /// FIFO order, including when the withdrawn peer was adjacent to the gap
    /// the current lease has to restore into.
    #[cfg(feature = "beam")]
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
            #[cfg(feature = "beam")]
            let seated = {
                let mut seated = seated;
                route_fixture_residents(&mut fixture);
                for (pid, address) in &mut seated {
                    *address = fixture.store.observe(pid).unwrap().unwrap();
                }
                seated
            };
            fixture.store.audit_directory_mirror();

            #[cfg(feature = "test-observability")]
            let before_dequeue = fixture
                .store
                .directory
                .lifecycle_observation()
                .lookup_pin_acquisitions();
            let mut current = fixture
                .store
                .dequeue()
                .expect("valid queue")
                .expect("the lane holds every seated resident");
            assert_eq!(current.body().process.pid, seated[0].0);
            #[cfg(feature = "test-observability")]
            assert_eq!(
                current
                    .store()
                    .directory
                    .lifecycle_observation()
                    .lookup_pin_acquisitions(),
                before_dequeue,
                "local dequeue consults no shared route"
            );

            // Index 0 is the current lease, so peers are drawn from the rest.
            // Parking removes a peer from the lane, which is what forces the
            // current lease's saved gap to be repaired when the two were
            // adjacent.
            let mut queued = [true; RESIDENTS];
            for _ in 0..OPERATIONS {
                #[cfg(feature = "test-observability")]
                let before_peer = current
                    .store()
                    .directory
                    .lifecycle_observation()
                    .lookup_pin_acquisitions();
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
                #[cfg(feature = "test-observability")]
                assert_eq!(
                    current
                        .store()
                        .directory
                        .lifecycle_observation()
                        .lookup_pin_acquisitions(),
                    before_peer,
                    "local peer access and restoration consult no shared route"
                );
                current.store().audit_directory_mirror();
                current
                    .store()
                    .audit_body_directory_mirror(current.address, current.body());
            }

            current
                .restore_origin()
                .expect("the current lease restores its exact gap");
            fixture.store.audit_directory_mirror();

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
                fixture.store.audit_directory_mirror();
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

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
    #[test]
    fn stopped_send_preserves_queued_peer_and_repairs_parked_wake_gap() {
        for parked in [false, true] {
            let mut fixture = Fixture::new();
            let (current_pid, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            let queued_pid = (!parked).then(|| {
                fixture
                    .seat(ProcessPriority::Normal, InitialMembership::Queued)
                    .0
            });
            let (target_pid, target) = fixture.seat(
                ProcessPriority::Normal,
                if parked {
                    InitialMembership::Parked
                } else {
                    InitialMembership::Queued
                },
            );
            let mut lease = fixture.store.dequeue().unwrap().unwrap();
            assert_eq!(lease.process().pid, current_pid);
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    let action = resident
                        .prepare_pending_pid(&target_pid, PendingResidentKind::Action)
                        .unwrap();
                    let before = resident.store.arena[target.slot.index()].membership;
                    let generation = resident.store.next_lease_generation;
                    let result = resident
                        .with_stopped_send_peer_terms(
                            &target_pid,
                            action,
                            |_| {},
                            |process, _, _, ready| {
                                assert_eq!(process.pid, target_pid);
                                assert!(ready);
                                process.flags.trap_exit = true;
                                ((), true)
                            },
                        )
                        .unwrap();
                    assert_eq!(result, Some(((), true)));
                    assert_eq!(
                        resident.store.next_lease_generation,
                        LeaseGeneration(generation.0 + 1)
                    );
                    if !parked {
                        assert_eq!(resident.store.arena[target.slot.index()].membership, before);
                    }
                })
                .unwrap();
            lease.restore_origin().unwrap();
            let expected = [Some(current_pid), queued_pid, Some(target_pid)];
            for expected in expected.into_iter().flatten() {
                let next = fixture.store.dequeue().unwrap().unwrap();
                assert_eq!(next.process().pid, expected);
                next.finish_parked();
            }
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn stopped_send_panic_restores_receiver_in_place() {
        let mut fixture = Fixture::new();
        let (current_pid, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let (peer_pid, peer) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
        let mut lease = fixture.store.dequeue().unwrap().unwrap();
        let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            lease
                .with_active_beam(|scope| {
                    let (_, _, _, mut resident) = scope.into_parts();
                    let action = resident
                        .prepare_pending_pid(&peer_pid, PendingResidentKind::Action)
                        .unwrap();
                    let _: Result<Option<((), bool)>, _> = resident.with_stopped_send_peer_terms(
                        &peer_pid,
                        action,
                        |_| {},
                        |process, _, _, _| {
                            process.flags.trap_exit = true;
                            panic!("send publication incident")
                        },
                    );
                })
                .unwrap();
        }));
        assert!(incident.is_err());
        assert!(matches!(
            lease.store().arena[peer.slot.index()].membership,
            Membership::Queued(_)
        ));
        lease.restore_origin().unwrap();
        for expected in [current_pid, peer_pid.clone()] {
            let next = fixture.store.dequeue().unwrap().unwrap();
            assert_eq!(next.process().pid, expected);
            if expected == peer_pid {
                assert!(next.process().flags.trap_exit);
            }
            next.finish_parked();
        }
    }

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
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
        let (_, recovering) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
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

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "test-observability")]
    #[test]
    fn run_lease_pid_matching_reuses_bound_owner_and_rejects_foreign_domain() {
        use dreamvm_term::storage_access_observation::snapshot;

        for bound in [false, true] {
            let mut fixture = Fixture::new();
            let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
            if bound {
                let owner = dreamvm_term::VmIdentityRuntimeOwner::new(
                    fixture.store.identity_domain.clone(),
                );
                fixture.store.retain_identity_runtime_owner(&owner);
            }
            let foreign = VmIdentityDomain::new()
                .mint_pid(pid.id(), pid.serial())
                .unwrap();
            let lease = fixture.store.lease(address).unwrap();
            let before = snapshot().pid_local_parts_calls;
            assert!(lease.addresses_pid(&pid));
            assert!(!lease.addresses_pid(&foreign));
            assert_eq!(
                snapshot().pid_local_parts_calls - before,
                if bound { 0 } else { 2 }
            );
            lease.finish_parked();
        }
    }

    #[cfg(feature = "beam")]
    #[test]
    fn signal_receipt_charges_its_original_process_and_open_task_once() {
        for open in [false, true] {
            let mut fixture = Fixture::new();
            let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            let mut lease = fixture.store.lease(address).unwrap();
            install_active_beam(&mut lease, &fixture.table);
            lease
                .with_active_beam(|scope| {
                    let (task, _heap, _roots, mut resident) = scope.into_parts();
                    resident
                        .process_mut()
                        .try_prepare_signal_count_units()
                        .unwrap();
                    resident.process_mut().add_signal_count_units(20);
                    resident.process_mut().reductions = 42;
                    task.reduction_accounting.open = open;
                    task.interp.fcalls = 1000;
                })
                .unwrap();
            lease.restore_origin().unwrap();
            assert_eq!(
                fixture.store.settle_signal_count_units(&pid).unwrap(),
                Some(6)
            );
            assert_eq!(
                fixture.store.settle_signal_count_units(&pid).unwrap(),
                Some(0)
            );
            assert_eq!(
                fixture
                    .store
                    .with_resident(&pid, |process| process.reductions)
                    .unwrap(),
                Some(48)
            );
            assert_eq!(
                fixture
                    .store
                    .with_beam_task(&pid, |task| task.interp.fcalls)
                    .unwrap(),
                Some(if open { 994 } else { 1000 })
            );
            assert_eq!(fixture.store.queued_count(), 1);
            let lease = fixture.store.dequeue().unwrap().unwrap();
            assert_eq!(lease.body().process.pid, pid);
            lease.finish_parked();
        }
    }

    #[cfg(all(feature = "beam", not(feature = "fault-inject")))]
    #[test]
    fn ordinary_signal_service_keeps_receipts_and_queued_position() {
        for open in [false, true] {
            let mut fixture = Fixture::new();
            let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            let (tail, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Queued);
            let reference = fixture
                .table
                .identity_domain()
                .mint_ref([37, 0, 0])
                .unwrap();
            let signal = dreamvm_process::Signal::Demonitor { ref_id: reference };
            let raw = 20 + signal.otp_selected_outer_count_units() + 1;
            let expected = (raw / 4 + 1) as u32;
            let mut lease = fixture.store.lease(address).unwrap();
            lease.retain_immediate_general_service();
            lease.body_mut().process.status = ProcessStatus::Runnable;
            lease.body_mut().pending_gc = Some(Box::new([None]));
            let retry = PendingResidentServiceRetry {
                kind: PendingResidentServiceKind::General,
                attempt: 3,
                retry_not_before_ms: 17,
            };
            lease.body_mut().pending_service = Some(retry);
            lease
                .with_active_beam(|scope| {
                    let (task, _heap, _roots, mut resident) = scope.into_parts();
                    resident
                        .process_mut()
                        .try_prepare_signal_count_units()
                        .unwrap();
                    resident.process_mut().add_signal_count_units(20);
                    resident.process_mut().inbox.push_signal(signal);
                    resident.process_mut().reductions = 42;
                    task.reduction_accounting.open = open;
                    task.interp.fcalls = 1000;
                })
                .unwrap();
            lease.restore_origin().unwrap();
            #[cfg(feature = "test-observability")]
            let _ = crate::effect_counters::take();
            let mut progress = false;
            assert_eq!(
                fixture
                    .store
                    .finish_ordinary_beam_signal_service(&fixture.table, &pid, &mut progress)
                    .unwrap(),
                Some(expected)
            );
            assert!(progress);
            #[cfg(feature = "test-observability")]
            {
                let counts = crate::effect_counters::take();
                assert_eq!(counts.active_beam_term_scopes, 0);
                assert_eq!(counts.active_beam_state_projections, 1);
            }
            assert_eq!(
                fixture.store.with_resident(&pid, |p| p.reductions).unwrap(),
                Some(42 + u64::from(expected))
            );
            assert_eq!(
                fixture
                    .store
                    .with_beam_task(&pid, |task| task.interp.fcalls)
                    .unwrap(),
                Some(if open { 1000 - expected as i32 } else { 1000 })
            );
            assert_eq!(
                fixture.store.resident_required_inbox_prefix(&pid).unwrap(),
                Some(RequiredInboxPrefix::Idle)
            );
            // The original caller owns Service completion, and a second visit
            // cannot publish the scalar receipt a second time.
            let mut progress = false;
            assert_eq!(
                fixture
                    .store
                    .finish_ordinary_beam_signal_service(&fixture.table, &pid, &mut progress)
                    .unwrap(),
                Some(0)
            );
            assert!(!progress);
            assert!(fixture.store.resident_has_pending_service(&pid).unwrap());
            assert_eq!(
                fixture.store.resident_body(address).pending_service,
                Some(retry)
            );
            let first = fixture.store.dequeue().unwrap().unwrap();
            assert_eq!(first.process().pid, pid);
            first.finish_parked();
            let next = fixture.store.dequeue().unwrap().unwrap();
            assert_eq!(next.process().pid, tail);
            next.finish_parked();
        }
    }

    #[cfg(all(feature = "beam", not(feature = "fault-inject")))]
    #[test]
    fn ordinary_signal_service_leaves_budget_refusal_with_its_source() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let reference = fixture
            .table
            .identity_domain()
            .mint_ref([38, 0, 0])
            .unwrap();
        let mut lease = fixture.store.lease(address).unwrap();
        lease.body_mut().process.status = ProcessStatus::Waiting;
        lease.retain_immediate_general_service();
        lease
            .with_active_beam(|scope| {
                let (task, _heap, _roots, mut resident) = scope.into_parts();
                resident
                    .process_mut()
                    .try_prepare_signal_count_units()
                    .unwrap();
                resident.process_mut().add_signal_count_units(20);
                resident
                    .process_mut()
                    .inbox
                    .push_signal(dreamvm_process::Signal::Demonitor { ref_id: reference });
                task.reduction_accounting.open = true;
                task.interp.fcalls = 0;
            })
            .unwrap();
        lease.finish_parked();
        let mut progress = false;
        assert_eq!(
            fixture
                .store
                .finish_ordinary_beam_signal_service(&fixture.table, &pid, &mut progress)
                .unwrap(),
            None
        );
        assert!(!progress);
        assert_eq!(
            fixture
                .store
                .with_resident(&pid, |p| p.has_pending_signals())
                .unwrap(),
            Some(true)
        );
        assert_eq!(fixture.store.queued_count(), 0);
        assert_eq!(
            fixture.store.resident_required_inbox_prefix(&pid).unwrap(),
            Some(RequiredInboxPrefix::Idle)
        );
        assert_eq!(
            fixture.store.settle_signal_count_units(&pid).unwrap(),
            Some(6)
        );
        assert_eq!(
            fixture.store.settle_signal_count_units(&pid).unwrap(),
            Some(0)
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn ordinary_beam_wakeup_retains_special_service_purposes() {
        let mut fixture = Fixture::new();
        let (pid, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let mut lease = fixture.store.lease(address).unwrap();
        install_active_beam(&mut lease, &fixture.table);
        lease.body_mut().process.status = ProcessStatus::Waiting;
        // Ordinary relationship state must not disable the common consumer.
        lease.body_mut().process.rare_mut();
        // Completed collections retain preadmitted retry capacity. An empty
        // seat carries no collection or source-freeze obligation.
        lease.body_mut().pending_gc = Some(Box::new([None]));
        lease.finish_parked();
        assert_eq!(
            fixture
                .store
                .ordinary_beam_signal_wakeup(&pid, false)
                .unwrap(),
            Some((ProcessStatus::Waiting, true))
        );

        let mut lease = fixture.store.lease(address).unwrap();
        lease.body_mut().required_inbox_prefix =
            RequiredInboxPrefix::Ready(RequiredInboxPrefixReason::SelfSignals);
        lease.finish_parked();
        assert_eq!(
            fixture
                .store
                .ordinary_beam_signal_wakeup(&pid, true)
                .unwrap(),
            None
        );

        let mut lease = fixture.store.lease(address).unwrap();
        lease.body_mut().required_inbox_prefix = RequiredInboxPrefix::Idle;
        lease.body_mut().process.status = ProcessStatus::TrapWaiting;
        lease.finish_parked();
        assert_eq!(
            fixture
                .store
                .ordinary_beam_signal_wakeup(&pid, true)
                .unwrap(),
            None
        );
    }

    #[cfg(feature = "beam")]
    #[test]
    fn idle_trap_query_qualifies_only_matching_residents() {
        let mut fixture = Fixture::new();
        for _ in 0..128 {
            fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        }
        fixture.store.dequeue_validation_visits.set(0);
        assert!(!fixture.store.has_trap_waiting_resident().unwrap());
        assert_eq!(fixture.store.dequeue_validation_visits.get(), 0);

        let (_, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let mut lease = fixture.store.lease(address).unwrap();
        lease.body_mut().process.status = dreamvm_process::ProcessStatus::TrapWaiting;
        lease.finish_parked();
        fixture.store.dequeue_validation_visits.set(0);
        assert!(fixture.store.has_trap_waiting_resident().unwrap());
        assert_eq!(fixture.store.dequeue_validation_visits.get(), 1);
    }

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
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
    fn resident_owned_self_effects_keep_required_signal_work_through_reentry() {
        let mut fixture = Fixture::new();
        let (_, address) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        let mut lease = fixture.store.lease(address).expect("live resident");
        lease.request_self_gc();
        lease.request_self_system_task();
        lease.request_self_signal_drain();
        assert!(lease.take_self_gc());
        assert!(lease.take_self_system_task());
        assert!(lease.has_required_inbox_prefix());
        assert!(!lease.take_self_gc());
        assert!(!lease.take_self_system_task());
        lease
            .restore_origin()
            .expect("retain the original resident");
        let mut lease = fixture
            .store
            .lease(address)
            .expect("the same resident reenters");
        assert!(lease.has_required_inbox_prefix());
        lease.body_mut().required_inbox_prefix = RequiredInboxPrefix::Draining {
            reason: RequiredInboxPrefixReason::SelfSignals,
            staged_left: 0,
        };
        lease
            .restore_origin()
            .expect("retain the original completion purpose");
        let mut lease = fixture
            .store
            .lease(address)
            .expect("the same Service resumes");
        assert!(lease.has_required_inbox_prefix());
        lease.body_mut().required_inbox_prefix = RequiredInboxPrefix::Idle;
        assert!(!lease.has_required_inbox_prefix());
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

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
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

    #[cfg(feature = "beam")]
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

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[test]
    fn generation_claim_model_conserves_birth_activation_recovery_and_close() {
        for seed in 1..=16_u64 {
            let mut random = seed;
            let mut fixture = Fixture::with_limit(1);
            let directory = fixture.table.pid_directory_handle();
            let control =
                Arc::new(dreamvm_resources::trace_lifecycle::TraceLifecycleControl::new(1));
            let _owners = control.try_set_owners(1).expect("one physical model owner");
            directory.bind_trace_lifecycle(&control);
            let mut prior: Option<ResidentAddress> = None;
            for _step in 0..16 {
                let reserved = ProcessState::reserve_child_process(
                    &mut fixture.table,
                    SpawnOpts::default(),
                    fixture.store.home(),
                )
                .expect("birth reuses the released process admission");
                let (candidate, mut publication) = reserved.into_runtime_admission().unwrap();
                let pid = candidate.pid().clone();
                let seat = fixture
                    .store
                    .prepare_runtime_seat(
                        candidate,
                        &publication,
                        ResidentExecution::PendingSpawn(
                            PreparedPendingPlanStorage::try_new()
                                .unwrap()
                                .install(PendingPlan::Beam(test_spawn_intent(), None)),
                        ),
                        InitialMembership::Parked,
                    )
                    .expect("one private pending body is admitted");
                let resident = seat.install();
                assert!(
                    !publication.try_publish_if_with_claim(&mut || false, &mut |_| panic!(
                        "a refused birth transfers no generation claim"
                    ),)
                );
                assert!(directory.directory_generation(&pid).is_none());
                assert!(resident.try_publish(&mut publication));
                drop(publication);
                fixture.store.audit_directory_mirror();
                let address = fixture.store.observe(&pid).unwrap().unwrap();
                if let Some(old) = prior {
                    assert_eq!(address.slot, old.slot);
                    assert_ne!(address.slot_generation, old.slot_generation);
                    assert_ne!(address.resident, old.resident);
                    assert!(matches!(
                        fixture.store.lease(old),
                        Err(ResidentSeatError::StaleDirectory)
                    ));
                }
                let mut lease = fixture.store.lease(address).unwrap();
                let activation = directory
                    .prepare_pending_spawn_activation(
                        lease
                            .process_mut()
                            .generation_claim_mut()
                            .expect("the pending body owns its claim"),
                        &pid,
                        address.directory,
                    )
                    .expect("the original generation activates once");
                activation.publish();
                // This model exercises custody, not bytecode. Complete the same
                // pending-to-active body transition with a taskless execution owner.
                lease.body_mut().execution = ResidentExecution::Active(ActiveExecution::Taskless);
                lease.process_mut().status = ProcessStatus::Runnable;
                lease.finish_parked();
                fixture.store.audit_directory_mirror();
                assert!(
                    directory
                        .prepare_pending_spawn_activation(
                            fixture.store.arena[address.slot.index()]
                                .body
                                .as_mut()
                                .unwrap()
                                .process
                                .generation_claim_mut()
                                .unwrap(),
                            &pid,
                            address.directory,
                        )
                        .is_err(),
                    "activation cannot be repeated"
                );
                fixture.store.audit_directory_mirror();

                if next_random(&mut random).is_multiple_of(2) {
                    let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let mut lease = fixture.store.lease(address).unwrap();
                        lease.with_exact_resident(|_, _| panic!("model projection unwind"));
                    }));
                    assert!(unwind.is_err());
                    fixture.store.audit_directory_mirror();
                    fixture.store.recover(address).unwrap().finish_parked();
                } else {
                    let mut lease = fixture.store.lease(address).unwrap();
                    lease
                        .with_exact_resident(|resident, _| assert_eq!(resident.process().pid, pid));
                    lease.finish_parked();
                }
                fixture.store.audit_directory_mirror();

                let blocked = control
                    .try_reserve()
                    .unwrap_or_else(|_| panic!("close exclusion"));
                let lease = fixture.store.lease(address).unwrap();
                let lease = match lease.begin_close() {
                    Ok(_) => panic!("the excluded close cannot consume its claim"),
                    Err(lease) => lease,
                };
                lease.finish_parked();
                fixture.store.audit_directory_mirror();
                drop(blocked);
                let mut lease = fixture.store.lease(address).unwrap();
                if next_random(&mut random).is_multiple_of(2) {
                    let close = match lease.begin_close() {
                        Ok(close) => close,
                        Err(_) => panic!("an admitted close consumes the surviving claim"),
                    };
                    close.finish();
                } else {
                    let claim = lease.process_mut().take_generation_claim().unwrap();
                    let closing = directory.claim_resident_close_for_vm_halt(claim, &pid);
                    lease.begin_close_with_claim(closing).finish();
                }
                fixture.store.audit_directory_mirror();
                assert!(directory.directory_generation(&pid).is_none());
                assert_eq!(fixture.store.stopped_len(), 0);
                prior = Some(address);
            }
        }
    }

    #[cfg(all(feature = "beam", feature = "test-observability"))]
    #[test]
    fn random_resident_close_and_reuse_conserves_other_live_claims() {
        const RESIDENTS: usize = 8;
        for seed in 1..=16_u64 {
            let mut random = seed;
            let mut fixture = Fixture::with_limit(RESIDENTS as u32);
            let mut live = (0..RESIDENTS)
                .map(|_| fixture.seat(ProcessPriority::Normal, InitialMembership::Parked))
                .collect::<Vec<_>>();
            route_fixture_residents(&mut fixture);
            for (pid, address) in &mut live {
                *address = fixture.store.observe(pid).unwrap().unwrap();
            }
            fixture.store.audit_directory_mirror();
            for _ in 0..64 {
                let victim = next_random(&mut random) as usize % RESIDENTS;
                let (old_pid, old_address) = &live[victim];
                let old_address = *old_address;
                let close = match fixture.store.lease(old_address).unwrap().begin_close() {
                    Ok(close) => close,
                    Err(_) => panic!("the selected live generation admits close"),
                };
                close.finish();
                fixture.store.audit_directory_mirror();
                assert!(
                    fixture
                        .store
                        .directory
                        .directory_generation(old_pid)
                        .is_none()
                );
                for (index, (pid, address)) in live.iter().enumerate() {
                    if index != victim {
                        let mut lease = fixture.store.lease(*address).unwrap();
                        lease.with_exact_resident(|resident, _| {
                            assert_eq!(&resident.process().pid, pid);
                        });
                        lease.finish_parked();
                        fixture.store.audit_directory_mirror();
                    }
                }
                live[victim] = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
                fixture.store.audit_directory_mirror();
                assert!(fixture.store.lease(old_address).is_err());
                assert_ne!(live[victim].1.resident, old_address.resident);
                assert_eq!(fixture.store.stopped_len(), RESIDENTS);
            }
        }
    }

    #[cfg(feature = "test-observability")]
    #[test]
    fn refused_close_restores_the_generation_claim_for_exact_retry() {
        let mut fixture = Fixture::new();
        let directory = fixture.table.pid_directory_handle();
        let control = Arc::new(dreamvm_resources::trace_lifecycle::TraceLifecycleControl::new(1));
        let _owners = control.try_set_owners(1).expect("one actual owner");
        directory.bind_trace_lifecycle(&control);
        let (pid, address) = fixture.seat_owned(ProcessPriority::Normal, InitialMembership::Parked);
        let blocked = control
            .try_reserve()
            .unwrap_or_else(|_| panic!("close lifecycle exclusion"));
        let lease = fixture.store.lease(address).expect("live resident");
        let lease = match lease.begin_close() {
            Ok(_) => panic!("a lifecycle exclusion refuses the close"),
            Err(lease) => lease,
        };
        assert_eq!(lease.process().pid, pid);
        assert_eq!(
            directory.directory_generation(&pid),
            Some(address.directory)
        );
        // Restoring the seat and leasing it again must preserve the sole
        // claim, so an admitted retry closes the original generation.
        lease.finish_parked();
        drop(blocked);
        let lease = fixture
            .store
            .lease(address)
            .expect("original live resident");
        let close = match lease.begin_close() {
            Ok(close) => close,
            Err(_) => panic!("the original generation claim survives refusal"),
        };
        close.finish();
        assert!(directory.directory_generation(&pid).is_none());
        assert_eq!(fixture.store.stopped_len(), 0);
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
        let (pid, address) = fixture.seat_owned(ProcessPriority::Normal, InitialMembership::Parked);
        drop(fixture.store.lease(address).expect("parked resident"));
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
    #[cfg(feature = "beam")]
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

    #[test]
    fn owner_exit_cancels_service_without_scheduling_suspended_work() {
        let mut fixture = Fixture::new();
        let (pid, _) = fixture.seat(ProcessPriority::Normal, InitialMembership::Parked);
        fixture
            .store
            .nominate_pending_service(&pid, 3, 30)
            .expect("taskless Service nomination");
        let owner_exit = fixture
            .store
            .prepare_pending_pid(&pid, PendingResidentKind::OwnerExit)
            .expect("owner-exit capacity was reserved at admission");
        let mut lease = fixture
            .store
            .lease_pid(&pid)
            .expect("coherent suspended resident")
            .expect("suspended resident remains live");
        lease.process_mut().status = ProcessStatus::Suspended;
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
            PendingResidentKind::Action,
        ] {
            assert!(fixture.store.take_pending(kind).is_empty());
        }
    }
}
