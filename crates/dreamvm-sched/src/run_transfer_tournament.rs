//! Shadow-only owner/run-transfer lease tournament.
//!
//! This kernel joins the selected RA-3 `Offered -> Accepted -> InFlight`
//! owner-grant handoff to the selected RA-4 boxed resident layout. Grant-cell
//! availability, resident execution state, exact box location, stable ingress,
//! and endpoint availability remain separate authorities. The kernel changes no
//! production process storage, migration, routing, delivery, native execution,
//! or garbage collection.

#![allow(missing_docs)]

use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Mutex;

use dreamvm_process::Process;
use dreamvm_resources::cross_sched::{Channel, Receiver, Sender};

use crate::{LatencyPolicy, Task};

const VM_DOMAIN: u64 = 0x4452_4541_4d00_0001;
const PID_ID: u32 = 17;
const PID_SERIAL: u32 = 4;
const DIRECTORY_GENERATION: u64 = 9;
const INITIAL_ROUTE_GENERATION: u64 = 12;
const INITIAL_DEMAND_GENERATION: u64 = 21;
const GRANT_GENERATION: u64 = 7;
const SOURCE_HOME: u16 = 1;
const DESTINATION_HOME: u16 = 2;
const RECOVERY_HOME: u16 = 3;
const INITIAL_INGRESS_PUBLISHED: u64 = 5;
const INITIAL_INGRESS_OBSERVED: u64 = 3;

#[repr(C)]
struct ResidentBodyLayout {
    process: Process,
    task: Task<LatencyPolicy>,
}

const RESIDENT_BODY_BYTES: usize = size_of::<ResidentBodyLayout>();

#[repr(C)]
struct CurrentByValueEnvelopeLayout {
    capability: TransferCapability,
    ingress: IngressFrontier,
    resident: ResidentBodyLayout,
}

#[repr(C)]
struct BoxedPointerEnvelopeLayout {
    capability: TransferCapability,
    ingress: IngressFrontier,
    resident: Box<ResidentBodyLayout>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferCandidate {
    CurrentByValue,
    BoxedPointerLease,
}

impl TransferCandidate {
    pub const ALL: [Self; 2] = [Self::CurrentByValue, Self::BoxedPointerLease];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::CurrentByValue => "current_by_value",
            Self::BoxedPointerLease => "boxed_pointer_lease",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferScenario {
    LocalRun,
    SuccessfulTransfer,
    RejectedGrant,
    ExpiredGrant,
    AcceptedDestinationClose,
    RootsUnpublished,
    EffectNotResumable,
    NativeActivationBusy,
    GcBorrowBusy,
    RecordBorrowBusy,
    PreSendRefusal,
    PostInFlightUnwind,
    DroppedChannelPayload,
    InstallRollback,
    InstallFailure,
    ProtocolFailure,
    SourceEndpointClose,
    DestinationEndpointClose,
    BothEndpointsClose,
    ProcessClose,
    VmTeardown,
    DemandGenerationExhaustion,
    RouteGenerationExhaustion,
}

impl TransferScenario {
    pub const ALL: [Self; 23] = [
        Self::LocalRun,
        Self::SuccessfulTransfer,
        Self::RejectedGrant,
        Self::ExpiredGrant,
        Self::AcceptedDestinationClose,
        Self::RootsUnpublished,
        Self::EffectNotResumable,
        Self::NativeActivationBusy,
        Self::GcBorrowBusy,
        Self::RecordBorrowBusy,
        Self::PreSendRefusal,
        Self::PostInFlightUnwind,
        Self::DroppedChannelPayload,
        Self::InstallRollback,
        Self::InstallFailure,
        Self::ProtocolFailure,
        Self::SourceEndpointClose,
        Self::DestinationEndpointClose,
        Self::BothEndpointsClose,
        Self::ProcessClose,
        Self::VmTeardown,
        Self::DemandGenerationExhaustion,
        Self::RouteGenerationExhaustion,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::LocalRun => "local_run",
            Self::SuccessfulTransfer => "successful_transfer",
            Self::RejectedGrant => "rejected_grant",
            Self::ExpiredGrant => "expired_grant",
            Self::AcceptedDestinationClose => "accepted_destination_close",
            Self::RootsUnpublished => "roots_unpublished",
            Self::EffectNotResumable => "effect_not_resumable",
            Self::NativeActivationBusy => "native_activation_busy",
            Self::GcBorrowBusy => "gc_borrow_busy",
            Self::RecordBorrowBusy => "record_borrow_busy",
            Self::PreSendRefusal => "pre_send_refusal",
            Self::PostInFlightUnwind => "post_in_flight_unwind",
            Self::DroppedChannelPayload => "dropped_channel_payload",
            Self::InstallRollback => "install_rollback",
            Self::InstallFailure => "install_failure",
            Self::ProtocolFailure => "protocol_failure",
            Self::SourceEndpointClose => "source_endpoint_close",
            Self::DestinationEndpointClose => "destination_endpoint_close",
            Self::BothEndpointsClose => "both_endpoints_close",
            Self::ProcessClose => "process_close",
            Self::VmTeardown => "vm_teardown",
            Self::DemandGenerationExhaustion => "demand_generation_exhaustion",
            Self::RouteGenerationExhaustion => "route_generation_exhaustion",
        }
    }

    #[must_use]
    pub const fn logical_units(self) -> u64 {
        match self {
            Self::LocalRun => 64,
            Self::SuccessfulTransfer => 8,
            _ => 1,
        }
    }

    const fn resident_cases(self) -> usize {
        match self {
            Self::SuccessfulTransfer => 8,
            _ => 1,
        }
    }
}

/// Exact RA-3 demand/grant-cell control phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantPhase {
    Idle,
    Demand,
    Offered,
    Accepted,
    InFlight,
    ClosingInFlight,
    Closed,
    Exhausted,
    Failed,
}

/// Scheduler-local execution and transfer state of the resident.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResidentPhase {
    SeatedIdle,
    Running,
    Reserved,
    InFlight,
    Installing,
    SeatedDestination,
    Recovering,
    ClosingProcess,
    Dead,
}

/// Exact owner of the single resident box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResidentLocation {
    SourceSlot,
    SourceTransferGuard,
    OutboundEnvelope,
    Channel,
    Installer,
    DestinationSlot,
    RecoverySchedulerSlot,
    RecoveryQueue,
    TerminalCleanup,
    Dropped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateSnapshot {
    pub grant_phase: GrantPhase,
    pub resident_phase: ResidentPhase,
    pub location: ResidentLocation,
}

impl StateSnapshot {
    #[must_use]
    pub const fn is_reachable(self) -> bool {
        use GrantPhase as G;
        use ResidentLocation as L;
        use ResidentPhase as R;
        matches!(
            (self.grant_phase, self.resident_phase, self.location),
            (
                G::Idle | G::Exhausted | G::Failed,
                R::SeatedIdle,
                L::SourceSlot
            ) | (
                G::Idle | G::Exhausted | G::Failed,
                R::Running,
                L::SourceSlot
            ) | (
                G::Idle | G::Exhausted | G::Failed,
                R::SeatedDestination,
                L::DestinationSlot | L::RecoverySchedulerSlot
            ) | (
                G::Idle | G::Exhausted | G::Failed,
                R::Running,
                L::DestinationSlot | L::RecoverySchedulerSlot
            ) | (
                G::Demand | G::Offered | G::Accepted,
                R::SeatedIdle,
                L::SourceSlot
            ) | (G::Accepted, R::Reserved, L::SourceTransferGuard)
                | (G::Accepted, R::Recovering, L::RecoveryQueue)
                | (
                    G::InFlight,
                    R::InFlight,
                    L::SourceTransferGuard | L::OutboundEnvelope | L::Channel
                )
                | (G::InFlight, R::Installing, L::Installer)
                | (
                    G::InFlight | G::ClosingInFlight,
                    R::Recovering,
                    L::RecoveryQueue
                )
                | (
                    G::ClosingInFlight,
                    R::ClosingProcess,
                    L::SourceTransferGuard
                        | L::OutboundEnvelope
                        | L::Channel
                        | L::Installer
                        | L::RecoveryQueue
                        | L::TerminalCleanup
                )
                | (G::Closed, R::ClosingProcess, L::TerminalCleanup)
                | (G::Closed, R::Dead, L::Dropped)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct ResidentIdentity {
    pub vm_domain: u64,
    pub pid_id: u32,
    pub pid_serial: u32,
    pub directory_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct GrantCapability {
    pub resident: ResidentIdentity,
    pub source: u16,
    pub destination: u16,
    pub route_generation: u64,
    pub demand_generation: u64,
    pub grant_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct TransferCapability {
    pub grant: GrantCapability,
    pub flight_route_generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct IngressFrontier {
    pub published: u64,
    pub observed: u64,
    pub owner_epoch: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActivationQuiescence {
    pub roots_published: bool,
    pub effect_phase_resumable: bool,
    pub native_activation_live: bool,
    pub gc_borrow_live: bool,
    pub record_borrows: u8,
}

impl ActivationQuiescence {
    const QUIESCENT: Self = Self {
        roots_published: true,
        effect_phase_resumable: true,
        native_activation_live: false,
        gc_borrow_live: false,
        record_borrows: 0,
    };

    #[must_use]
    pub const fn permits_transfer(self) -> bool {
        self.roots_published
            && self.effect_phase_resumable
            && !self.native_activation_live
            && !self.gc_borrow_live
            && self.record_borrows == 0
    }
}

/// Non-cloneable scheduler-local run authority.
///
/// The mutable borrow prevents a second lease, extraction, or another mutation
/// of the local owner until this lease drops. The `Rc` marker additionally
/// makes the token neither `Send` nor `Sync`.
///
/// ```compile_fail
/// # use dreamvm_sched::run_transfer_tournament::RunLease;
/// fn assert_send<T: Send>() {}
/// assert_send::<RunLease<'static>>();
/// ```
pub struct RunLease<'a> {
    local: &'a mut LocalOwner,
    seated_phase: ResidentPhase,
    seated_location: ResidentLocation,
    _scheduler_thread: PhantomData<Rc<()>>,
}

impl RunLease<'_> {
    fn touch(&self) -> u64 {
        self.local
            .resident
            .as_ref()
            .expect("run lease retains seated resident")
            .id()
    }
}

impl Drop for RunLease<'_> {
    fn drop(&mut self) {
        self.local.resident_phase = self.seated_phase;
        self.local.location = self.seated_location;
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransferWork {
    pub local_run_turns: u64,
    pub run_lease_acquires: u64,
    pub run_lease_releases: u64,
    pub transfer_lease_acquires: u64,
    pub transfer_lease_releases: u64,
    pub quiescence_checks: u64,
    pub identity_checks: u64,
    pub generation_checks: u64,
    pub resident_lookups: u64,
    pub shared_atomics: u64,
    pub shared_locks: u64,
    pub recovery_coordinator_locks: u64,
    pub queue_operations: u64,
    pub control_handoffs: u64,
    pub ownership_handoffs: u64,
    pub pointer_handoffs: u64,
    pub pointer_dereferences: u64,
    pub resident_pointer_moves: u64,
    pub declared_resident_extent_bytes_moved: u64,
    pub notifications: u64,
    pub empty_in_flight_drains: u64,
    pub ingress_entries_classified: u64,
    pub ingress_drains: u64,
    pub route_reconciliations: u64,
    pub runnable_publications: u64,
    pub first_destination_body_touches: u64,
    pub first_destination_queue_touches: u64,
    pub first_destination_heap_touches: u64,
    pub rejected_grants: u64,
    pub expired_grants: u64,
    pub quiescence_rejections: u64,
    pub pre_send_refusals: u64,
    pub unwind_recoveries: u64,
    pub channel_payload_drops: u64,
    pub rollbacks: u64,
    pub recovery_rehomes: u64,
    pub terminal_cleanups: u64,
}

impl TransferWork {
    pub fn merge_from(&mut self, other: Self) {
        macro_rules! merge {
            ($($field:ident),+ $(,)?) => {
                $(self.$field = self.$field.saturating_add(other.$field);)+
            };
        }
        merge! {
            local_run_turns,
            run_lease_acquires,
            run_lease_releases,
            transfer_lease_acquires,
            transfer_lease_releases,
            quiescence_checks,
            identity_checks,
            generation_checks,
            resident_lookups,
            shared_atomics,
            shared_locks,
            recovery_coordinator_locks,
            queue_operations,
            control_handoffs,
            ownership_handoffs,
            pointer_handoffs,
            pointer_dereferences,
            resident_pointer_moves,
            declared_resident_extent_bytes_moved,
            notifications,
            empty_in_flight_drains,
            ingress_entries_classified,
            ingress_drains,
            route_reconciliations,
            runnable_publications,
            first_destination_body_touches,
            first_destination_queue_touches,
            first_destination_heap_touches,
            rejected_grants,
            expired_grants,
            quiescence_rejections,
            pre_send_refusals,
            unwind_recoveries,
            channel_payload_drops,
            rollbacks,
            recovery_rehomes,
            terminal_cleanups,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferOutcome {
    LocalRun,
    Installed,
    GrantRejected,
    GrantExpired,
    AcceptedDestinationClosed,
    QuiescenceRejected,
    PreSendRefused,
    UnwindRecovered,
    ChannelPayloadRecovered,
    InstallRolledBack,
    InstallFailureRecovered,
    ProtocolFailedResidentRecovered,
    SourceEndpointClosedInstalled,
    DestinationEndpointClosedRolledBack,
    EndpointsClosedRehomed,
    ProcessClosed,
    VmTornDown,
    DemandGenerationExhausted,
    RouteGenerationExhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferSizes {
    pub process: usize,
    pub task: usize,
    pub resident_body: usize,
    pub resident_body_alignment: usize,
    pub box_pointer: usize,
    pub resident_identity: usize,
    pub grant_capability: usize,
    pub transfer_capability: usize,
    pub ingress_frontier: usize,
    pub run_lease: usize,
    pub activation_quiescence: usize,
    pub current_by_value_envelope: usize,
    pub boxed_pointer_envelope: usize,
    pub persistent_per_process_bridge_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferPacket {
    pub candidate: TransferCandidate,
    pub scenario: TransferScenario,
    pub outcome: TransferOutcome,
    pub logical_units: u64,
    pub completed_units: u64,
    pub initial_residents: u64,
    pub final_resident_owners: u64,
    pub resident_drops: u64,
    pub duplicate_drops: u64,
    pub final_state: StateSnapshot,
    pub trace: Vec<StateSnapshot>,
    pub final_ingress: IngressFrontier,
    pub ingress_reconciled_before_runnable: bool,
    pub work: TransferWork,
}

impl TransferPacket {
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.logical_units == self.completed_units
            && self.initial_residents
                == self
                    .final_resident_owners
                    .saturating_add(self.resident_drops)
            && self.duplicate_drops == 0
            && self.final_state.is_reachable()
            && self.trace.iter().copied().all(StateSnapshot::is_reachable)
            && self.work.run_lease_acquires == self.work.run_lease_releases
            && self.work.transfer_lease_acquires == self.work.transfer_lease_releases
            && self.final_ingress.observed <= self.final_ingress.published
            && (self.work.runnable_publications == 0
                || (self.ingress_reconciled_before_runnable
                    && self.final_ingress.observed == self.final_ingress.published))
    }
}

#[derive(Debug)]
struct ShadowResidentBody {
    id: u64,
    padding: [u8; RESIDENT_BODY_BYTES - size_of::<u64>()],
}

struct ResidentOwner {
    body: Box<ShadowResidentBody>,
    drops: Rc<DropProbe>,
}

impl ResidentOwner {
    fn new(id: u64, drops: Rc<DropProbe>) -> Self {
        Self {
            body: Box::new(ShadowResidentBody {
                id,
                padding: [0; RESIDENT_BODY_BYTES - size_of::<u64>()],
            }),
            drops,
        }
    }

    fn id(&self) -> u64 {
        let _ = self.body.padding[0];
        self.body.id
    }
}

impl Drop for ResidentOwner {
    fn drop(&mut self) {
        let previous = self.drops.drops.get();
        self.drops.drops.set(previous + 1);
        if previous > 0 {
            self.drops.duplicates.set(self.drops.duplicates.get() + 1);
        }
    }
}

#[derive(Debug, Default)]
struct DropProbe {
    drops: Cell<usize>,
    duplicates: Cell<usize>,
}

struct LocalOwner {
    identity: ResidentIdentity,
    home: u16,
    route_generation: u64,
    resident_phase: ResidentPhase,
    location: ResidentLocation,
    resident: Option<ResidentOwner>,
    ingress: IngressFrontier,
    trace: Vec<StateSnapshot>,
    ingress_reconciled_before_runnable: bool,
}

impl LocalOwner {
    fn new(drops: Rc<DropProbe>) -> Self {
        let initial = StateSnapshot {
            grant_phase: GrantPhase::Idle,
            resident_phase: ResidentPhase::SeatedIdle,
            location: ResidentLocation::SourceSlot,
        };
        Self {
            identity: ResidentIdentity {
                vm_domain: VM_DOMAIN,
                pid_id: PID_ID,
                pid_serial: PID_SERIAL,
                directory_generation: DIRECTORY_GENERATION,
            },
            home: SOURCE_HOME,
            route_generation: INITIAL_ROUTE_GENERATION,
            resident_phase: initial.resident_phase,
            location: initial.location,
            resident: Some(ResidentOwner::new(1, drops)),
            ingress: IngressFrontier {
                published: INITIAL_INGRESS_PUBLISHED,
                observed: INITIAL_INGRESS_OBSERVED,
                owner_epoch: INITIAL_ROUTE_GENERATION,
            },
            trace: vec![initial],
            ingress_reconciled_before_runnable: true,
        }
    }

    fn record(&mut self, grant_phase: GrantPhase) {
        let snapshot = StateSnapshot {
            grant_phase,
            resident_phase: self.resident_phase,
            location: self.location,
        };
        assert!(snapshot.is_reachable(), "unreachable state: {snapshot:?}");
        self.trace.push(snapshot);
    }

    fn acquire_run(&mut self, grant_phase: GrantPhase) -> RunLease<'_> {
        assert!(matches!(
            self.resident_phase,
            ResidentPhase::SeatedIdle | ResidentPhase::SeatedDestination
        ));
        assert!(self.resident.is_some());
        assert!(matches!(
            grant_phase,
            GrantPhase::Idle | GrantPhase::Exhausted | GrantPhase::Failed
        ));
        let seated_phase = self.resident_phase;
        let seated_location = self.location;
        self.resident_phase = ResidentPhase::Running;
        RunLease {
            local: self,
            seated_phase,
            seated_location,
            _scheduler_thread: PhantomData,
        }
    }

    fn seat(
        &mut self,
        resident: ResidentOwner,
        home: u16,
        route_generation: u64,
        grant_phase: GrantPhase,
        work: &mut TransferWork,
    ) {
        assert!(self.resident.is_none());
        self.drain_ingress(route_generation, work);
        self.home = home;
        self.route_generation = route_generation;
        self.resident = Some(resident);
        self.resident_phase = if home == SOURCE_HOME {
            ResidentPhase::SeatedIdle
        } else {
            ResidentPhase::SeatedDestination
        };
        self.location = match home {
            SOURCE_HOME => ResidentLocation::SourceSlot,
            DESTINATION_HOME => ResidentLocation::DestinationSlot,
            RECOVERY_HOME => ResidentLocation::RecoverySchedulerSlot,
            _ => unreachable!("bounded topology has three homes"),
        };
        self.record(grant_phase);
        assert!(
            self.ingress_reconciled_before_runnable,
            "ingress must reconcile before runnable publication"
        );
        work.route_reconciliations += 1;
        work.shared_atomics += 1;
        work.queue_operations += 1;
        work.runnable_publications += 1;
        work.notifications += 1;
    }

    fn drain_ingress(&mut self, owner_epoch: u64, work: &mut TransferWork) {
        let pending = self.ingress.published.saturating_sub(self.ingress.observed);
        self.ingress.observed = self.ingress.published;
        self.ingress.owner_epoch = owner_epoch;
        self.ingress_reconciled_before_runnable = true;
        work.ingress_drains += 1;
        work.ingress_entries_classified += pending;
        work.queue_operations = work.queue_operations.saturating_add(pending);
    }

    fn owner_count(&self) -> usize {
        usize::from(self.resident.is_some())
    }
}

struct GrantCell {
    phase: GrantPhase,
    generation: u64,
}

impl GrantCell {
    fn new() -> Self {
        Self {
            phase: GrantPhase::Idle,
            generation: INITIAL_DEMAND_GENERATION,
        }
    }

    fn offer_and_accept(
        &mut self,
        local: &mut LocalOwner,
        work: &mut TransferWork,
    ) -> GrantCapability {
        assert_eq!(self.phase, GrantPhase::Idle);
        self.phase = GrantPhase::Demand;
        work.shared_atomics += 1;
        local.record(self.phase);
        self.phase = GrantPhase::Offered;
        work.shared_atomics += 1;
        work.control_handoffs += 1;
        work.notifications += 1;
        local.record(self.phase);
        self.phase = GrantPhase::Accepted;
        work.shared_atomics += 2;
        work.control_handoffs += 1;
        work.notifications += 1;
        local.record(self.phase);
        GrantCapability {
            resident: local.identity,
            source: SOURCE_HOME,
            destination: DESTINATION_HOME,
            route_generation: local.route_generation,
            demand_generation: self.generation,
            grant_generation: GRANT_GENERATION,
        }
    }

    fn matches(&self, local: &LocalOwner, capability: GrantCapability) -> bool {
        self.phase == GrantPhase::Accepted
            && capability.resident == local.identity
            && capability.source == SOURCE_HOME
            && capability.destination == DESTINATION_HOME
            && capability.route_generation == local.route_generation
            && capability.demand_generation == self.generation
            && capability.grant_generation == GRANT_GENERATION
    }

    fn advance(&mut self) {
        if self.generation == u64::MAX {
            self.phase = GrantPhase::Exhausted;
        } else {
            self.generation += 1;
            self.phase = GrantPhase::Idle;
        }
    }

    fn fail(&mut self) {
        self.phase = GrantPhase::Failed;
    }

    fn close(&mut self) {
        self.phase = GrantPhase::Closed;
    }
}

#[derive(Debug, Clone, Copy)]
struct EndpointState {
    source_online: bool,
    destination_online: bool,
    recovery_online: bool,
    process_open: bool,
    vm_live: bool,
}

impl Default for EndpointState {
    fn default() -> Self {
        Self {
            source_online: true,
            destination_online: true,
            recovery_online: true,
            process_open: true,
            vm_live: true,
        }
    }
}

struct RecoveryPayload {
    resident: ResidentOwner,
    identity: ResidentIdentity,
    flight_route_generation: Option<u64>,
    protocol_failed: bool,
}

enum RecoveryOwner {
    Recoverable(RecoveryPayload),
    Terminal(ResidentOwner),
}

struct RecoveryState {
    endpoints: EndpointState,
    owner: Option<RecoveryOwner>,
    deposits_since_poll: u64,
}

struct RecoveryCoordinator {
    state: Mutex<RecoveryState>,
}

impl RecoveryCoordinator {
    fn new() -> Self {
        Self {
            state: Mutex::new(RecoveryState {
                endpoints: EndpointState::default(),
                owner: None,
                deposits_since_poll: 0,
            }),
        }
    }

    fn set_endpoints(&self, endpoints: EndpointState) {
        let mut state = lock(&self.state);
        state.endpoints = endpoints;
    }

    fn deposit(&self, payload: RecoveryPayload) {
        let mut state = lock(&self.state);
        assert!(state.owner.is_none(), "one recovery owner at a time");
        state.deposits_since_poll += 1;
        state.owner = Some(if state.endpoints.vm_live && state.endpoints.process_open {
            RecoveryOwner::Recoverable(payload)
        } else {
            RecoveryOwner::Terminal(payload.resident)
        });
    }

    fn poll(&self) -> RecoveryPoll {
        let mut state = lock(&self.state);
        let locks = state.deposits_since_poll.saturating_add(1);
        state.deposits_since_poll = 0;
        RecoveryPoll {
            owner: state.owner.take(),
            endpoints: state.endpoints,
            protocol_locks: locks,
        }
    }
}

struct RecoveryPoll {
    owner: Option<RecoveryOwner>,
    endpoints: EndpointState,
    protocol_locks: u64,
}

struct SourceTransferGuard<'a> {
    resident: Option<ResidentOwner>,
    recovery: &'a RecoveryCoordinator,
    capability: GrantCapability,
    flight_route_generation: Option<u64>,
    protocol_failed: bool,
    candidate: TransferCandidate,
}

impl<'a> SourceTransferGuard<'a> {
    fn publish_in_flight(
        &mut self,
        grant: &mut GrantCell,
        local: &mut LocalOwner,
        work: &mut TransferWork,
    ) -> bool {
        if grant.phase != GrantPhase::Accepted
            || self.capability.resident != local.identity
            || self.capability.route_generation != local.route_generation
        {
            return false;
        }
        let Some(next_route) = local.route_generation.checked_add(1) else {
            grant.phase = GrantPhase::Exhausted;
            return false;
        };
        grant.phase = GrantPhase::InFlight;
        local.route_generation = next_route;
        local.resident_phase = ResidentPhase::InFlight;
        local.location = ResidentLocation::SourceTransferGuard;
        local.record(grant.phase);
        self.flight_route_generation = Some(next_route);
        work.shared_atomics += 2;
        work.generation_checks += 2;
        charge_route_payload(self.candidate, work);
        true
    }

    fn into_envelope(
        mut self,
        local: &mut LocalOwner,
        work: &mut TransferWork,
    ) -> TransferEnvelope<'a> {
        let flight_route_generation = self
            .flight_route_generation
            .expect("InFlight must precede envelope construction");
        let resident = self.resident.take().expect("source guard owns resident");
        local.location = ResidentLocation::OutboundEnvelope;
        local.record(GrantPhase::InFlight);
        charge_ownership_handoff(self.candidate, work);
        work.transfer_lease_releases += 1;
        TransferEnvelope {
            resident: Some(resident),
            recovery: self.recovery,
            capability: TransferCapability {
                grant: self.capability,
                flight_route_generation,
            },
            protocol_failed: self.protocol_failed,
            candidate: self.candidate,
        }
    }
}

impl Drop for SourceTransferGuard<'_> {
    fn drop(&mut self) {
        if let Some(resident) = self.resident.take() {
            self.recovery.deposit(RecoveryPayload {
                resident,
                identity: self.capability.resident,
                flight_route_generation: self.flight_route_generation,
                protocol_failed: self.protocol_failed,
            });
        }
    }
}

struct TransferEnvelope<'a> {
    resident: Option<ResidentOwner>,
    recovery: &'a RecoveryCoordinator,
    capability: TransferCapability,
    protocol_failed: bool,
    candidate: TransferCandidate,
}

impl<'a> TransferEnvelope<'a> {
    fn into_installer(
        mut self,
        local: &mut LocalOwner,
        work: &mut TransferWork,
    ) -> InstallGuard<'a> {
        let resident = self
            .resident
            .take()
            .expect("channel envelope owns resident");
        local.resident_phase = ResidentPhase::Installing;
        local.location = ResidentLocation::Installer;
        local.record(GrantPhase::InFlight);
        charge_ownership_handoff(self.candidate, work);
        InstallGuard {
            resident: Some(resident),
            recovery: self.recovery,
            capability: self.capability,
            protocol_failed: self.protocol_failed,
            candidate: self.candidate,
        }
    }
}

impl Drop for TransferEnvelope<'_> {
    fn drop(&mut self) {
        if let Some(resident) = self.resident.take() {
            self.recovery.deposit(RecoveryPayload {
                resident,
                identity: self.capability.grant.resident,
                flight_route_generation: Some(self.capability.flight_route_generation),
                protocol_failed: self.protocol_failed,
            });
        }
    }
}

struct InstallGuard<'a> {
    resident: Option<ResidentOwner>,
    recovery: &'a RecoveryCoordinator,
    capability: TransferCapability,
    protocol_failed: bool,
    candidate: TransferCandidate,
}

impl<'a> InstallGuard<'a> {
    fn install(
        mut self,
        endpoints: EndpointState,
        grant: &mut GrantCell,
        local: &mut LocalOwner,
        work: &mut TransferWork,
    ) -> bool {
        work.identity_checks += 1;
        work.generation_checks += 2;
        if !endpoints.vm_live
            || !endpoints.process_open
            || !endpoints.destination_online
            || self.capability.grant.resident != local.identity
            || self.capability.flight_route_generation != local.route_generation
        {
            return false;
        }
        let resident = self.resident.take().expect("installer owns resident");
        grant.advance();
        local.seat(
            resident,
            DESTINATION_HOME,
            self.capability.flight_route_generation,
            grant.phase,
            work,
        );
        charge_ownership_handoff(self.candidate, work);
        if self.candidate == TransferCandidate::BoxedPointerLease {
            work.pointer_dereferences += 1;
        }
        work.first_destination_body_touches += 1;
        work.first_destination_queue_touches += 1;
        work.first_destination_heap_touches += 1;
        true
    }

    fn reject_for_recovery(mut self, protocol_failed: bool) {
        self.protocol_failed = protocol_failed;
    }
}

impl Drop for InstallGuard<'_> {
    fn drop(&mut self) {
        if let Some(resident) = self.resident.take() {
            self.recovery.deposit(RecoveryPayload {
                resident,
                identity: self.capability.grant.resident,
                flight_route_generation: Some(self.capability.flight_route_generation),
                protocol_failed: self.protocol_failed,
            });
        }
    }
}

struct OneRun<'a> {
    candidate: TransferCandidate,
    local: LocalOwner,
    grant: GrantCell,
    endpoints: EndpointState,
    recovery: &'a RecoveryCoordinator,
    sender: Option<Sender<TransferEnvelope<'a>>>,
    receiver: Option<Receiver<TransferEnvelope<'a>>>,
    drops: Rc<DropProbe>,
    work: TransferWork,
}

impl<'a> OneRun<'a> {
    fn new(candidate: TransferCandidate, recovery: &'a RecoveryCoordinator) -> Self {
        let drops = Rc::new(DropProbe::default());
        let (sender, receiver) = Channel::new();
        Self {
            candidate,
            local: LocalOwner::new(Rc::clone(&drops)),
            grant: GrantCell::new(),
            endpoints: EndpointState::default(),
            recovery,
            sender: Some(sender),
            receiver: Some(receiver),
            drops,
            work: TransferWork::default(),
        }
    }

    fn run_local_turns(&mut self, turns: u64) {
        for _ in 0..turns {
            self.work.run_lease_acquires += 1;
            self.work.resident_lookups += match self.candidate {
                TransferCandidate::CurrentByValue => 2,
                TransferCandidate::BoxedPointerLease => 1,
            };
            self.work.identity_checks += 1;
            self.work.generation_checks += 1;
            if self.candidate == TransferCandidate::BoxedPointerLease {
                self.work.pointer_dereferences += 1;
            }
            let grant_phase = self.grant.phase;
            {
                let lease = self.local.acquire_run(grant_phase);
                assert_eq!(lease.touch(), 1);
                self.work.local_run_turns += 1;
            }
            self.work.run_lease_releases += 1;
            self.local.record(self.grant.phase);
        }
    }

    fn offer_and_accept(&mut self) -> GrantCapability {
        self.grant.offer_and_accept(&mut self.local, &mut self.work)
    }

    fn reserve(
        &mut self,
        capability: GrantCapability,
        quiescence: ActivationQuiescence,
    ) -> Option<SourceTransferGuard<'a>> {
        self.work.quiescence_checks += 1;
        self.work.identity_checks += 1;
        self.work.generation_checks += 4;
        self.work.resident_lookups += match self.candidate {
            TransferCandidate::CurrentByValue => 2,
            TransferCandidate::BoxedPointerLease => 1,
        };
        if !quiescence.permits_transfer()
            || !self.grant.matches(&self.local, capability)
            || self.local.route_generation == u64::MAX
        {
            self.work.quiescence_rejections += u64::from(!quiescence.permits_transfer());
            return None;
        }
        let resident = self
            .local
            .resident
            .take()
            .expect("source slot owns resident");
        self.work.transfer_lease_acquires += 1;
        self.local.ingress_reconciled_before_runnable = false;
        self.local.resident_phase = ResidentPhase::Reserved;
        self.local.location = ResidentLocation::SourceTransferGuard;
        self.local.record(self.grant.phase);
        charge_ownership_handoff(self.candidate, &mut self.work);
        if self.candidate == TransferCandidate::BoxedPointerLease {
            self.work.pointer_dereferences += 1;
        }
        Some(SourceTransferGuard {
            resident: Some(resident),
            recovery: self.recovery,
            capability,
            flight_route_generation: None,
            protocol_failed: false,
            candidate: self.candidate,
        })
    }

    fn cancel_before_extraction(&mut self, rejected: bool, expired: bool) {
        self.grant.advance();
        self.local.resident_phase = ResidentPhase::SeatedIdle;
        self.local.location = ResidentLocation::SourceSlot;
        self.local.record(self.grant.phase);
        self.work.shared_atomics += 1;
        self.work.control_handoffs += 1;
        self.work.notifications += 1;
        self.work.rejected_grants += u64::from(rejected);
        self.work.expired_grants += u64::from(expired);
    }

    fn publish_in_flight(&mut self, guard: &mut SourceTransferGuard<'a>) -> bool {
        guard.publish_in_flight(&mut self.grant, &mut self.local, &mut self.work)
    }

    fn pack_envelope(&mut self, guard: SourceTransferGuard<'a>) -> TransferEnvelope<'a> {
        guard.into_envelope(&mut self.local, &mut self.work)
    }

    fn empty_in_flight_drain(&mut self) {
        assert!(
            self.receiver
                .as_ref()
                .expect("receiver remains live")
                .drain()
                .is_empty()
        );
        self.work.shared_atomics += 1;
        self.work.empty_in_flight_drains += 1;
    }

    fn enqueue(&mut self, envelope: TransferEnvelope<'a>) {
        self.local.location = ResidentLocation::Channel;
        self.local.record(self.grant.phase);
        charge_ownership_handoff(self.candidate, &mut self.work);
        self.work.shared_locks += 1;
        self.work.shared_atomics += 2;
        self.work.queue_operations += 1;
        self.work.notifications += 1;
        self.sender
            .as_ref()
            .expect("sender remains live")
            .send(envelope);
    }

    fn drain_one(&mut self) -> TransferEnvelope<'a> {
        self.work.shared_atomics += 2;
        self.work.shared_locks += 1;
        self.work.queue_operations += 1;
        let mut drained = self
            .receiver
            .as_ref()
            .expect("receiver remains live")
            .drain();
        assert_eq!(drained.len(), 1);
        drained.pop().expect("one envelope")
    }

    fn begin_install(&mut self, envelope: TransferEnvelope<'a>) -> InstallGuard<'a> {
        envelope.into_installer(&mut self.local, &mut self.work)
    }

    fn install(&mut self, installer: InstallGuard<'a>) -> bool {
        installer.install(
            self.endpoints,
            &mut self.grant,
            &mut self.local,
            &mut self.work,
        )
    }

    fn change_endpoints(&mut self, update: impl FnOnce(&mut EndpointState)) {
        update(&mut self.endpoints);
        self.recovery.set_endpoints(self.endpoints);
        self.work.shared_locks += 1;
        self.work.recovery_coordinator_locks += 1;
    }

    fn begin_process_close(&mut self, vm_teardown: bool) {
        self.change_endpoints(|endpoints| {
            endpoints.process_open = false;
            if vm_teardown {
                endpoints.vm_live = false;
                endpoints.source_online = false;
                endpoints.destination_online = false;
                endpoints.recovery_online = false;
            }
        });
        self.grant.phase = GrantPhase::ClosingInFlight;
        self.local.resident_phase = ResidentPhase::ClosingProcess;
        self.local.record(self.grant.phase);
    }

    fn drop_channel_payload(&mut self) {
        self.sender.take();
        self.receiver.take();
        self.work.channel_payload_drops += 1;
        self.work.queue_operations += 1;
    }

    fn poll_recovery(&mut self, outcome: TransferOutcome) -> TransferOutcome {
        let poll = self.recovery.poll();
        self.work.shared_locks = self.work.shared_locks.saturating_add(poll.protocol_locks);
        self.work.recovery_coordinator_locks = self
            .work
            .recovery_coordinator_locks
            .saturating_add(poll.protocol_locks);
        let owner = poll.owner.expect("failure path deposits one resident");
        match owner {
            RecoveryOwner::Terminal(resident) => {
                self.local.resident_phase = ResidentPhase::ClosingProcess;
                self.local.location = ResidentLocation::TerminalCleanup;
                self.local.record(GrantPhase::Closed);
                self.local
                    .drain_ingress(self.local.route_generation, &mut self.work);
                drop(resident);
                self.grant.close();
                self.local.resident_phase = ResidentPhase::Dead;
                self.local.location = ResidentLocation::Dropped;
                self.local.record(self.grant.phase);
                self.work.terminal_cleanups += 1;
                outcome
            }
            RecoveryOwner::Recoverable(payload) => {
                assert_eq!(payload.identity, self.local.identity);
                self.local.resident_phase = ResidentPhase::Recovering;
                self.local.location = ResidentLocation::RecoveryQueue;
                let recovery_grant_phase = match self.grant.phase {
                    GrantPhase::Accepted => GrantPhase::Accepted,
                    GrantPhase::InFlight => GrantPhase::InFlight,
                    GrantPhase::ClosingInFlight => GrantPhase::ClosingInFlight,
                    phase => panic!("recovery cannot start from {phase:?}"),
                };
                self.local.record(recovery_grant_phase);

                let home = if poll.endpoints.source_online {
                    SOURCE_HOME
                } else if poll.endpoints.destination_online {
                    DESTINATION_HOME
                } else if poll.endpoints.recovery_online {
                    RECOVERY_HOME
                } else {
                    panic!("live process needs one recovery scheduler")
                };
                let route_generation = payload
                    .flight_route_generation
                    .unwrap_or(self.local.route_generation);
                if payload.protocol_failed {
                    self.grant.fail();
                } else {
                    self.grant.advance();
                }
                self.local.seat(
                    payload.resident,
                    home,
                    route_generation,
                    self.grant.phase,
                    &mut self.work,
                );
                charge_ownership_handoff(self.candidate, &mut self.work);
                if payload.flight_route_generation.is_some() {
                    charge_route_payload(self.candidate, &mut self.work);
                    self.work.rollbacks += u64::from(home == SOURCE_HOME);
                    self.work.recovery_rehomes += u64::from(home != SOURCE_HOME);
                }
                outcome
            }
        }
    }

    fn prove_terminal_grant_still_runs(&mut self) {
        if matches!(self.grant.phase, GrantPhase::Exhausted | GrantPhase::Failed) {
            self.run_local_turns(1);
        }
    }

    fn into_result(mut self, outcome: TransferOutcome) -> OneResult {
        self.sender.take();
        self.receiver.take();
        let owner_count = self.local.owner_count();
        OneResult {
            outcome,
            final_state: StateSnapshot {
                grant_phase: self.grant.phase,
                resident_phase: self.local.resident_phase,
                location: self.local.location,
            },
            trace: self.local.trace,
            final_ingress: self.local.ingress,
            ingress_reconciled_before_runnable: self.local.ingress_reconciled_before_runnable,
            owner_count: u64::try_from(owner_count).expect("bounded owner count"),
            drops: u64::try_from(self.drops.drops.get()).expect("drop count fits u64"),
            duplicate_drops: u64::try_from(self.drops.duplicates.get())
                .expect("duplicate drop count fits u64"),
            work: self.work,
        }
    }
}

struct OneResult {
    outcome: TransferOutcome,
    final_state: StateSnapshot,
    trace: Vec<StateSnapshot>,
    final_ingress: IngressFrontier,
    ingress_reconciled_before_runnable: bool,
    owner_count: u64,
    drops: u64,
    duplicate_drops: u64,
    work: TransferWork,
}

fn charge_ownership_handoff(candidate: TransferCandidate, work: &mut TransferWork) {
    work.ownership_handoffs += 1;
    if candidate == TransferCandidate::BoxedPointerLease {
        work.pointer_handoffs += 1;
    }
}

fn charge_route_payload(candidate: TransferCandidate, work: &mut TransferWork) {
    match candidate {
        TransferCandidate::CurrentByValue => {
            work.declared_resident_extent_bytes_moved = work
                .declared_resident_extent_bytes_moved
                .saturating_add(u64::try_from(RESIDENT_BODY_BYTES).expect("layout fits u64"));
        }
        TransferCandidate::BoxedPointerLease => work.resident_pointer_moves += 1,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn quiescence_for(scenario: TransferScenario) -> ActivationQuiescence {
    match scenario {
        TransferScenario::RootsUnpublished => ActivationQuiescence {
            roots_published: false,
            ..ActivationQuiescence::QUIESCENT
        },
        TransferScenario::EffectNotResumable => ActivationQuiescence {
            effect_phase_resumable: false,
            ..ActivationQuiescence::QUIESCENT
        },
        TransferScenario::NativeActivationBusy => ActivationQuiescence {
            native_activation_live: true,
            ..ActivationQuiescence::QUIESCENT
        },
        TransferScenario::GcBorrowBusy => ActivationQuiescence {
            gc_borrow_live: true,
            ..ActivationQuiescence::QUIESCENT
        },
        TransferScenario::RecordBorrowBusy => ActivationQuiescence {
            record_borrows: 1,
            ..ActivationQuiescence::QUIESCENT
        },
        _ => ActivationQuiescence::QUIESCENT,
    }
}

fn run_one(candidate: TransferCandidate, scenario: TransferScenario) -> OneResult {
    let recovery = RecoveryCoordinator::new();
    let mut run = OneRun::new(candidate, &recovery);
    if scenario == TransferScenario::LocalRun {
        run.run_local_turns(scenario.logical_units());
        return run.into_result(TransferOutcome::LocalRun);
    }

    if scenario == TransferScenario::DemandGenerationExhaustion {
        run.grant.generation = u64::MAX;
    }
    if scenario == TransferScenario::RouteGenerationExhaustion {
        run.local.route_generation = u64::MAX;
        run.local.ingress.owner_epoch = u64::MAX;
    }

    let mut capability = run.offer_and_accept();
    if scenario == TransferScenario::RejectedGrant {
        run.cancel_before_extraction(true, false);
        return run.into_result(TransferOutcome::GrantRejected);
    }
    if scenario == TransferScenario::ExpiredGrant {
        capability.resident.vm_domain = capability.resident.vm_domain.saturating_add(1);
        assert!(
            run.reserve(capability, ActivationQuiescence::QUIESCENT)
                .is_none()
        );
        run.cancel_before_extraction(false, true);
        return run.into_result(TransferOutcome::GrantExpired);
    }
    if scenario == TransferScenario::AcceptedDestinationClose {
        run.change_endpoints(|endpoints| endpoints.destination_online = false);
        run.cancel_before_extraction(false, true);
        return run.into_result(TransferOutcome::AcceptedDestinationClosed);
    }
    if scenario == TransferScenario::DemandGenerationExhaustion {
        run.cancel_before_extraction(false, false);
        run.prove_terminal_grant_still_runs();
        return run.into_result(TransferOutcome::DemandGenerationExhausted);
    }

    let Some(mut guard) = run.reserve(capability, quiescence_for(scenario)) else {
        if scenario == TransferScenario::RouteGenerationExhaustion {
            run.grant.phase = GrantPhase::Exhausted;
            run.local.resident_phase = ResidentPhase::SeatedIdle;
            run.local.location = ResidentLocation::SourceSlot;
            run.local.record(run.grant.phase);
            run.prove_terminal_grant_still_runs();
            return run.into_result(TransferOutcome::RouteGenerationExhausted);
        }
        run.cancel_before_extraction(false, false);
        return run.into_result(TransferOutcome::QuiescenceRejected);
    };

    if scenario == TransferScenario::PreSendRefusal {
        run.work.pre_send_refusals += 1;
        drop(guard);
        run.work.transfer_lease_releases += 1;
        let outcome = run.poll_recovery(TransferOutcome::PreSendRefused);
        return run.into_result(outcome);
    }

    assert!(run.publish_in_flight(&mut guard));
    if scenario == TransferScenario::PostInFlightUnwind {
        drop(guard);
        run.work.transfer_lease_releases += 1;
        run.work.unwind_recoveries += 1;
        let outcome = run.poll_recovery(TransferOutcome::UnwindRecovered);
        return run.into_result(outcome);
    }

    let envelope = run.pack_envelope(guard);
    run.empty_in_flight_drain();

    match scenario {
        TransferScenario::SourceEndpointClose => {
            run.change_endpoints(|endpoints| endpoints.source_online = false);
        }
        TransferScenario::DestinationEndpointClose => {
            run.change_endpoints(|endpoints| endpoints.destination_online = false);
        }
        TransferScenario::BothEndpointsClose => {
            run.change_endpoints(|endpoints| {
                endpoints.source_online = false;
                endpoints.destination_online = false;
            });
        }
        TransferScenario::ProcessClose => run.begin_process_close(false),
        TransferScenario::VmTeardown => run.begin_process_close(true),
        _ => {}
    }

    run.enqueue(envelope);
    if matches!(
        scenario,
        TransferScenario::DroppedChannelPayload
            | TransferScenario::ProcessClose
            | TransferScenario::VmTeardown
    ) {
        run.drop_channel_payload();
        let outcome = match scenario {
            TransferScenario::DroppedChannelPayload => TransferOutcome::ChannelPayloadRecovered,
            TransferScenario::ProcessClose => TransferOutcome::ProcessClosed,
            TransferScenario::VmTeardown => TransferOutcome::VmTornDown,
            _ => unreachable!(),
        };
        let outcome = run.poll_recovery(outcome);
        return run.into_result(outcome);
    }

    let envelope = run.drain_one();
    let installer = run.begin_install(envelope);
    match scenario {
        TransferScenario::SuccessfulTransfer => {
            assert!(run.install(installer));
            run.into_result(TransferOutcome::Installed)
        }
        TransferScenario::SourceEndpointClose => {
            assert!(run.install(installer));
            run.into_result(TransferOutcome::SourceEndpointClosedInstalled)
        }
        TransferScenario::DestinationEndpointClose => {
            assert!(!run.install(installer));
            let outcome = run.poll_recovery(TransferOutcome::DestinationEndpointClosedRolledBack);
            run.into_result(outcome)
        }
        TransferScenario::BothEndpointsClose => {
            assert!(!run.install(installer));
            let outcome = run.poll_recovery(TransferOutcome::EndpointsClosedRehomed);
            run.into_result(outcome)
        }
        TransferScenario::InstallRollback => {
            installer.reject_for_recovery(false);
            let outcome = run.poll_recovery(TransferOutcome::InstallRolledBack);
            run.into_result(outcome)
        }
        TransferScenario::InstallFailure => {
            installer.reject_for_recovery(false);
            let outcome = run.poll_recovery(TransferOutcome::InstallFailureRecovered);
            run.into_result(outcome)
        }
        TransferScenario::ProtocolFailure => {
            installer.reject_for_recovery(true);
            let outcome = run.poll_recovery(TransferOutcome::ProtocolFailedResidentRecovered);
            run.prove_terminal_grant_still_runs();
            run.into_result(outcome)
        }
        _ => unreachable!("scenario handled before install decision"),
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RunTransferTournament;

impl RunTransferTournament {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Runs one fixed shadow scenario.
    ///
    /// # Panics
    ///
    /// Panics if a modeled protocol, ownership, layout, or counter invariant is
    /// violated. Such a panic is a failed tournament proof, not a recoverable
    /// runtime condition.
    #[must_use]
    pub fn run(self, candidate: TransferCandidate, scenario: TransferScenario) -> TransferPacket {
        let resident_cases = scenario.resident_cases();
        let mut work = TransferWork::default();
        let mut owners = 0;
        let mut drops = 0;
        let mut duplicates = 0;
        let mut outcome = TransferOutcome::LocalRun;
        let mut final_state = StateSnapshot {
            grant_phase: GrantPhase::Idle,
            resident_phase: ResidentPhase::SeatedIdle,
            location: ResidentLocation::SourceSlot,
        };
        let mut trace = Vec::new();
        let mut ingress = IngressFrontier {
            published: INITIAL_INGRESS_PUBLISHED,
            observed: INITIAL_INGRESS_OBSERVED,
            owner_epoch: INITIAL_ROUTE_GENERATION,
        };
        let mut ingress_reconciled_before_runnable = true;

        for _ in 0..resident_cases {
            let result = run_one(candidate, scenario);
            work.merge_from(result.work);
            owners += result.owner_count;
            drops += result.drops;
            duplicates += result.duplicate_drops;
            outcome = result.outcome;
            final_state = result.final_state;
            trace = result.trace;
            ingress = result.final_ingress;
            ingress_reconciled_before_runnable = result.ingress_reconciled_before_runnable;
        }

        TransferPacket {
            candidate,
            scenario,
            outcome,
            logical_units: scenario.logical_units(),
            completed_units: scenario.logical_units(),
            initial_residents: u64::try_from(resident_cases).expect("bounded cases"),
            final_resident_owners: owners,
            resident_drops: drops,
            duplicate_drops: duplicates,
            final_state,
            trace,
            final_ingress: ingress,
            ingress_reconciled_before_runnable,
            work,
        }
    }

    #[must_use]
    pub const fn sizes(self) -> TransferSizes {
        TransferSizes {
            process: size_of::<Process>(),
            task: size_of::<Task<LatencyPolicy>>(),
            resident_body: size_of::<ResidentBodyLayout>(),
            resident_body_alignment: align_of::<ResidentBodyLayout>(),
            box_pointer: size_of::<Box<ResidentBodyLayout>>(),
            resident_identity: size_of::<ResidentIdentity>(),
            grant_capability: size_of::<GrantCapability>(),
            transfer_capability: size_of::<TransferCapability>(),
            ingress_frontier: size_of::<IngressFrontier>(),
            run_lease: size_of::<RunLease<'static>>(),
            activation_quiescence: size_of::<ActivationQuiescence>(),
            current_by_value_envelope: size_of::<CurrentByValueEnvelopeLayout>(),
            boxed_pointer_envelope: size_of::<BoxedPointerEnvelopeLayout>(),
            persistent_per_process_bridge_bytes: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fixed_packet_conserves_one_resident_owner() {
        let tournament = RunTransferTournament::new();
        for candidate in TransferCandidate::ALL {
            for scenario in TransferScenario::ALL {
                let packet = tournament.run(candidate, scenario);
                assert!(
                    packet.conserves(),
                    "{candidate:?} {scenario:?}: {packet:#?}"
                );
            }
        }
    }

    #[test]
    fn local_and_successful_paths_do_not_lock_recovery_coordinator() {
        let tournament = RunTransferTournament::new();
        for candidate in TransferCandidate::ALL {
            for scenario in [
                TransferScenario::LocalRun,
                TransferScenario::SuccessfulTransfer,
            ] {
                let packet = tournament.run(candidate, scenario);
                assert_eq!(
                    packet.work.recovery_coordinator_locks, 0,
                    "{candidate:?} {scenario:?}"
                );
            }
        }
    }

    #[test]
    fn local_run_is_scheduler_local_and_terminal_grant_cells_do_not_brick_it() {
        let tournament = RunTransferTournament::new();
        for candidate in TransferCandidate::ALL {
            let local = tournament.run(candidate, TransferScenario::LocalRun);
            assert_eq!(local.work.local_run_turns, 64);
            assert_eq!(local.work.shared_atomics, 0);
            assert_eq!(local.work.shared_locks, 0);
            assert_eq!(local.work.recovery_coordinator_locks, 0);
            assert_eq!(local.work.run_lease_acquires, local.work.run_lease_releases);

            for scenario in [
                TransferScenario::ProtocolFailure,
                TransferScenario::DemandGenerationExhaustion,
                TransferScenario::RouteGenerationExhaustion,
            ] {
                let packet = tournament.run(candidate, scenario);
                assert_eq!(packet.work.local_run_turns, 1, "{scenario:?}");
                assert_eq!(packet.final_resident_owners, 1);
                assert!(matches!(
                    packet.final_state.grant_phase,
                    GrantPhase::Exhausted | GrantPhase::Failed
                ));
                assert_eq!(
                    packet.work.transfer_lease_acquires,
                    packet.work.transfer_lease_releases
                );
            }
        }
    }

    #[test]
    fn pointer_transfer_moves_no_declared_resident_extent() {
        let packet = RunTransferTournament::new().run(
            TransferCandidate::BoxedPointerLease,
            TransferScenario::SuccessfulTransfer,
        );
        assert_eq!(packet.work.declared_resident_extent_bytes_moved, 0);
        assert_eq!(packet.work.resident_pointer_moves, 8);
        assert!(packet.work.pointer_handoffs > 0);
        assert_eq!(packet.work.first_destination_body_touches, 8);
        assert_eq!(packet.work.first_destination_queue_touches, 8);
        assert_eq!(packet.work.first_destination_heap_touches, 8);
        assert_eq!(packet.work.recovery_coordinator_locks, 0);
    }

    #[test]
    fn current_transfer_charges_the_exact_declared_resident_extent() {
        let packet = RunTransferTournament::new().run(
            TransferCandidate::CurrentByValue,
            TransferScenario::SuccessfulTransfer,
        );
        assert_eq!(
            packet.work.declared_resident_extent_bytes_moved,
            8 * u64::try_from(RESIDENT_BODY_BYTES).expect("layout fits u64")
        );
        assert_eq!(packet.work.resident_pointer_moves, 0);
        assert_eq!(packet.work.pointer_handoffs, 0);
    }

    #[test]
    fn every_ra6_quiescence_failure_rejects_before_extraction() {
        let tournament = RunTransferTournament::new();
        for scenario in [
            TransferScenario::RootsUnpublished,
            TransferScenario::EffectNotResumable,
            TransferScenario::NativeActivationBusy,
            TransferScenario::GcBorrowBusy,
            TransferScenario::RecordBorrowBusy,
        ] {
            let packet = tournament.run(TransferCandidate::BoxedPointerLease, scenario);
            assert_eq!(packet.final_state.location, ResidentLocation::SourceSlot);
            assert_eq!(packet.work.resident_pointer_moves, 0);
            assert_eq!(packet.work.recovery_coordinator_locks, 0);
        }
    }

    #[test]
    fn endpoint_closure_never_kills_an_open_process() {
        let tournament = RunTransferTournament::new();
        let source = tournament.run(
            TransferCandidate::BoxedPointerLease,
            TransferScenario::SourceEndpointClose,
        );
        assert_eq!(
            source.final_state.location,
            ResidentLocation::DestinationSlot
        );
        assert_eq!(source.resident_drops, 0);

        let destination = tournament.run(
            TransferCandidate::BoxedPointerLease,
            TransferScenario::DestinationEndpointClose,
        );
        assert_eq!(
            destination.final_state.location,
            ResidentLocation::SourceSlot
        );
        assert_eq!(destination.resident_drops, 0);

        let both = tournament.run(
            TransferCandidate::BoxedPointerLease,
            TransferScenario::BothEndpointsClose,
        );
        assert_eq!(
            both.final_state.location,
            ResidentLocation::RecoverySchedulerSlot
        );
        assert_eq!(both.resident_drops, 0);
    }

    #[test]
    fn only_process_close_and_vm_teardown_dispose_the_resident() {
        let tournament = RunTransferTournament::new();
        for scenario in [TransferScenario::ProcessClose, TransferScenario::VmTeardown] {
            let packet = tournament.run(TransferCandidate::BoxedPointerLease, scenario);
            assert_eq!(packet.final_resident_owners, 0);
            assert_eq!(packet.resident_drops, 1);
            assert_eq!(packet.duplicate_drops, 0);
            assert_eq!(packet.final_state.grant_phase, GrantPhase::Closed);
            assert_eq!(packet.final_state.resident_phase, ResidentPhase::Dead);
            assert_eq!(packet.final_state.location, ResidentLocation::Dropped);
        }
    }

    #[test]
    fn failures_restore_or_rehome_one_live_resident() {
        let tournament = RunTransferTournament::new();
        for scenario in [
            TransferScenario::PreSendRefusal,
            TransferScenario::PostInFlightUnwind,
            TransferScenario::DroppedChannelPayload,
            TransferScenario::InstallRollback,
            TransferScenario::InstallFailure,
            TransferScenario::ProtocolFailure,
        ] {
            let packet = tournament.run(TransferCandidate::BoxedPointerLease, scenario);
            assert_eq!(packet.final_resident_owners, 1, "{scenario:?}");
            assert_eq!(packet.resident_drops, 0, "{scenario:?}");
            assert_eq!(packet.duplicate_drops, 0, "{scenario:?}");
            assert!(matches!(
                packet.final_state.location,
                ResidentLocation::SourceSlot
                    | ResidentLocation::DestinationSlot
                    | ResidentLocation::RecoverySchedulerSlot
            ));
            assert_eq!(
                packet.final_ingress.observed,
                packet.final_ingress.published
            );
        }
    }

    #[test]
    fn in_flight_visibility_does_not_imply_channel_ownership() {
        let packet = RunTransferTournament::new().run(
            TransferCandidate::BoxedPointerLease,
            TransferScenario::SuccessfulTransfer,
        );
        assert_eq!(packet.work.empty_in_flight_drains, 8);
        assert!(packet.trace.contains(&StateSnapshot {
            grant_phase: GrantPhase::InFlight,
            resident_phase: ResidentPhase::InFlight,
            location: ResidentLocation::OutboundEnvelope,
        }));
        assert!(packet.trace.contains(&StateSnapshot {
            grant_phase: GrantPhase::InFlight,
            resident_phase: ResidentPhase::InFlight,
            location: ResidentLocation::Channel,
        }));
    }

    #[test]
    fn pre_send_refusal_recovers_without_publishing_in_flight() {
        let packet = RunTransferTournament::new().run(
            TransferCandidate::BoxedPointerLease,
            TransferScenario::PreSendRefusal,
        );
        assert!(packet.trace.contains(&StateSnapshot {
            grant_phase: GrantPhase::Accepted,
            resident_phase: ResidentPhase::Recovering,
            location: ResidentLocation::RecoveryQueue,
        }));
        assert!(
            packet
                .trace
                .iter()
                .all(|state| state.grant_phase != GrantPhase::InFlight)
        );
        assert_eq!(packet.work.resident_pointer_moves, 0);
    }

    #[test]
    fn exact_layout_packet_stays_tied_to_selected_ra4_body() {
        let sizes = RunTransferTournament::new().sizes();
        assert_eq!(sizes.process, 824);
        assert_eq!(sizes.task, 568);
        assert_eq!(sizes.resident_body, 1_392);
        assert_eq!(sizes.resident_body_alignment, 8);
        assert_eq!(sizes.box_pointer, 8);
        assert_eq!(sizes.persistent_per_process_bridge_bytes, 0);
        assert!(sizes.current_by_value_envelope > sizes.boxed_pointer_envelope);
    }
}
