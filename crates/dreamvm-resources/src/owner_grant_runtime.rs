//! Move-only production authority for owner-granted balancing.
//!
//! This module wraps the private packed demand cell with capabilities that bind
//! one VM, one table, one source, one destination, and one non-wrapping demand
//! generation. It does not select work, scan peers, route a resident, or wire a
//! scheduler policy. Those layers must present their existing owner as `T` only
//! after their own run, root, native, and lifecycle checks succeed.
//!
//! Every destination has one fixed recovery slot. The only operation that
//! accepts a physical owner first wins exact `Accepted -> InFlight`, so
//! `Accepted` never contains or guards `T`. `InFlight` keeps the destination
//! closed to another grant while its owner can reach the slot. Successful
//! transfer does not touch the slot or its mutex. Exceptional drop moves the
//! owner into the fixed slot without allocation or a fallible send; the slot
//! mutex is the payload's happens-before boundary. The packed cell itself uses
//! relaxed atomics because it publishes no payload.
//!
//! This is a trusted-internal RAII boundary, not a hostile-code containment
//! API. `mem::forget`, process abort, or host termination can leak a capability
//! and leave its generation open; Rust destructors cannot recover from those
//! events. Generic `T` proves only that this protocol never clones the value it
//! receives. The later resident layer must supply a sealed exclusive payload
//! that callers cannot independently manufacture for one logical resident.

use core::{cell::Cell, fmt, marker::PhantomData};

use dreamvm_term::VmIdentityDomain;

pub use crate::owner_grant::DemandTopologyError;
use crate::owner_grant::{
    DemandAdvance, DemandCell, DemandPermanentClose, DemandPhase, DemandPublish, DemandTable,
    DemandTicket,
};

#[cfg(loom)]
use loom::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicUsize, Ordering},
};
#[cfg(all(not(loom), test))]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(not(loom))]
use std::sync::{Arc, Mutex, MutexGuard};

/// A VM-local owner-grant table before its unique authorities are distributed.
///
/// A one-scheduler VM receives `None` and allocates no demand or recovery
/// state. Multi-scheduler construction creates one home authority, one
/// topology-aligned lifecycle authority, one packed cell, and one exceptional
/// recovery slot per scheduler.
pub struct OwnerGrantSet<T> {
    vm: VmGrantAuthority<T>,
    homes: Box<[HomeGrantAuthority<T>]>,
    lifecycle: Box<[DestinationLifecycleAuthority<T>]>,
}

impl<T> OwnerGrantSet<T> {
    /// Construct one authority set in an exact VM identity domain.
    ///
    /// # Errors
    ///
    /// Returns the packed-cell topology error for an empty or unrepresentable
    /// scheduler set.
    pub fn new(
        domain: VmIdentityDomain,
        scheduler_count: usize,
    ) -> Result<Option<Self>, DemandTopologyError> {
        Self::from_table(domain, DemandTable::new(scheduler_count)?)
    }

    /// Construct a set whose cells start at `generation` for bounded proofs.
    #[cfg(any(test, loom))]
    #[doc(hidden)]
    pub fn for_proof(
        domain: VmIdentityDomain,
        scheduler_count: usize,
        generation: u64,
    ) -> Result<Option<Self>, DemandTopologyError> {
        Self::from_table(domain, DemandTable::for_proof(scheduler_count, generation)?)
    }

    fn from_table(
        domain: VmIdentityDomain,
        table: Option<DemandTable>,
    ) -> Result<Option<Self>, DemandTopologyError> {
        let Some(table) = table else {
            return Ok(None);
        };
        let cells = table.into_cells();
        let scheduler_count = cells.len();
        let shared = Arc::new(Shared {
            domain,
            cells,
            recovery: (0..scheduler_count)
                .map(|_| RecoverySlot::new())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            #[cfg(any(test, loom))]
            recovery_locks: AtomicUsize::new(0),
        });
        let homes = (0..scheduler_count)
            .map(|home| HomeGrantAuthority {
                shared: Arc::clone(&shared),
                home: home as u16,
                not_sync: PhantomData,
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let lifecycle = (0..scheduler_count)
            .map(|destination| DestinationLifecycleAuthority {
                shared: Arc::clone(&shared),
                destination: destination as u16,
                not_sync: PhantomData,
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Ok(Some(Self {
            vm: VmGrantAuthority {
                shared,
                not_sync: PhantomData,
            },
            homes,
            lifecycle,
        }))
    }

    /// Split the set into its VM, home, and destination lifecycle authorities.
    #[must_use]
    #[allow(clippy::type_complexity)] // Parallel boxed slices preserve topology alignment.
    pub fn into_parts(
        self,
    ) -> (
        VmGrantAuthority<T>,
        Box<[HomeGrantAuthority<T>]>,
        Box<[DestinationLifecycleAuthority<T>]>,
    ) {
        (self.vm, self.homes, self.lifecycle)
    }
}

struct Shared<T> {
    domain: VmIdentityDomain,
    cells: Box<[DemandCell]>,
    recovery: Box<[RecoverySlot<T>]>,
    #[cfg(any(test, loom))]
    recovery_locks: AtomicUsize,
}

impl<T> Shared<T> {
    fn same_table(left: &Arc<Self>, right: &Arc<Self>) -> bool {
        Arc::ptr_eq(left, right)
    }

    fn cell(&self, destination: u16) -> &DemandCell {
        &self.cells[usize::from(destination)]
    }

    fn recovery_slot(&self, destination: u16) -> &RecoverySlot<T> {
        &self.recovery[usize::from(destination)]
    }

    fn lock_recovery(&self, destination: u16) -> MutexGuard<'_, Option<RecoveryRecord<T>>> {
        #[cfg(any(test, loom))]
        self.recovery_locks.fetch_add(1, Ordering::Relaxed);
        lock(&self.recovery_slot(destination).owner)
    }

    fn deposit(&self, destination: u16, record: RecoveryRecord<T>) {
        let mut slot = self.lock_recovery(destination);
        if slot.is_some() {
            // The packed phase and move-only token make this unreachable from
            // safe code. Continuing would have to lose one physical owner.
            std::process::abort();
        }
        *slot = Some(record);
    }

    fn take_recovery(&self, destination: u16) -> Option<RecoveryRecord<T>> {
        let mut slot = self.lock_recovery(destination);
        slot.take()
    }

    #[cfg(any(test, loom))]
    fn recovery_lock_count(&self) -> usize {
        self.recovery_locks.load(Ordering::Relaxed)
    }
}

struct RecoverySlot<T> {
    owner: Mutex<Option<RecoveryRecord<T>>>,
}

impl<T> RecoverySlot<T> {
    fn new() -> Self {
        Self {
            owner: Mutex::new(None),
        }
    }
}

struct DemandKey<T> {
    shared: Arc<Shared<T>>,
    destination: u16,
    ticket: DemandTicket,
}

struct GrantKey<T> {
    shared: Arc<Shared<T>>,
    source: u16,
    destination: u16,
    ticket: DemandTicket,
}

struct RecoveryRecord<T> {
    owner: T,
    source: u16,
    ticket: DemandTicket,
}

/// Why a move-only capability could not make its requested transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantRefusalReason {
    /// The authority belongs to another VM-local table.
    ForeignTable,
    /// The source and destination are the same home.
    SameHome,
    /// This home does not own the requested source or destination role.
    WrongHome,
    /// A close, cancellation, completion, or stale generation won first.
    StateChanged,
}

/// A refused operation that returns its still-live move-only capability.
pub struct GrantRefusal<C> {
    reason: GrantRefusalReason,
    capability: C,
}

impl<C> GrantRefusal<C> {
    /// Return the exact refusal reason.
    #[must_use]
    pub const fn reason(&self) -> GrantRefusalReason {
        self.reason
    }

    /// Recover the capability so the correct authority may retry or drop it.
    #[must_use]
    pub fn into_capability(self) -> C {
        self.capability
    }
}

impl<C> fmt::Debug for GrantRefusal<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GrantRefusal")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// Why a destination cannot publish a fresh demand capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DemandUnavailable {
    /// The exact generation is already open.
    Open,
    /// A published owner is undergoing terminal cleanup.
    Closing,
    /// This destination has closed permanently.
    Closed,
    /// The non-wrapping generation space is exhausted.
    Exhausted,
    /// The cell failed closed after protocol recovery.
    Failed,
}

/// Result of completing or recovering one exact grant generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantCompletion {
    /// The destination advanced to a fresh idle generation.
    Idle,
    /// The final representable generation completed without wrapping.
    Exhausted,
}

/// Result of terminalizing one exact destination through VM authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalClose {
    /// No in-flight owner remains in the grant protocol.
    ///
    /// A source that lost `Accepted -> InFlight` still owns its unchanged `T`.
    /// A destination that completed first already received its `T`.
    NoFlightOutstanding,
    /// An exact published flight must enter recovery before terminal cleanup.
    FlightRecoveryPending,
}

/// One successfully completed physical owner plus its grant result.
pub struct CompletedOwner<T> {
    owner: T,
    completion: GrantCompletion,
}

impl<T> CompletedOwner<T> {
    /// Return whether the grant advanced normally or terminally exhausted.
    #[must_use]
    pub const fn completion(&self) -> GrantCompletion {
        self.completion
    }

    /// Consume the completion and recover the physical owner.
    #[must_use]
    pub fn into_owner(self) -> T {
        self.owner
    }
}

impl<T> fmt::Debug for CompletedOwner<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompletedOwner")
            .field("completion", &self.completion)
            .finish_non_exhaustive()
    }
}

/// The one VM lifecycle authority for an owner-grant table.
///
/// This value is move-only and not `Sync`. It can cross a thread boundary when
/// `T: Send`, but safe code cannot share it for concurrent lifecycle mutation.
pub struct VmGrantAuthority<T> {
    shared: Arc<Shared<T>>,
    not_sync: PhantomData<Cell<()>>,
}

impl<T> VmGrantAuthority<T> {
    /// Return whether this table belongs to `domain`.
    #[must_use]
    pub fn belongs_to_vm(&self, domain: &VmIdentityDomain) -> bool {
        self.shared.domain.same_vm(domain)
    }

    /// Terminalize the destination named by an exact lifecycle authority.
    ///
    /// `NoFlightOutstanding` is grant-flight quiescence only. Stale demand or
    /// accepted tokens may remain, and a candidate may still be source-local or
    /// already returned through [`CompletedOwner`]. An in-flight owner enters
    /// `ClosingInFlight` and is classified as terminal only after its move-only
    /// token reaches the fixed slot.
    ///
    /// # Errors
    ///
    /// Returns [`GrantRefusalReason::ForeignTable`] when `destination` belongs
    /// to another authority set.
    pub fn close_destination(
        &mut self,
        destination: &mut DestinationLifecycleAuthority<T>,
    ) -> Result<TerminalClose, GrantRefusalReason> {
        if !Shared::same_table(&self.shared, &destination.shared) {
            return Err(GrantRefusalReason::ForeignTable);
        }
        Ok(
            match self
                .shared
                .cell(destination.destination)
                .close_permanently()
            {
                DemandPermanentClose::Closed => TerminalClose::NoFlightOutstanding,
                DemandPermanentClose::ClosingFlight { .. } => TerminalClose::FlightRecoveryPending,
            },
        )
    }

    /// Take the exceptional owner for one exact destination, if present.
    ///
    /// The destination slot lock is released before the returned token exists.
    /// Dropping that token re-deposits the owner into the same slot.
    ///
    /// # Errors
    ///
    /// Returns [`GrantRefusalReason::ForeignTable`] when `destination` belongs
    /// to another authority set. Returns [`GrantRefusalReason::StateChanged`]
    /// after re-depositing if an internal phase-location invariant is broken.
    pub fn take_recovery(
        &mut self,
        destination: &mut DestinationLifecycleAuthority<T>,
    ) -> Result<Option<RecoveryOwner<T>>, GrantRefusalReason> {
        if !Shared::same_table(&self.shared, &destination.shared) {
            return Err(GrantRefusalReason::ForeignTable);
        }
        let Some(record) = self.shared.take_recovery(destination.destination) else {
            return Ok(None);
        };
        let phase = self.shared.cell(destination.destination).snapshot().phase();
        let key = GrantKey {
            shared: Arc::clone(&self.shared),
            source: record.source,
            destination: destination.destination,
            ticket: record.ticket,
        };
        let guarded = GuardedOwner {
            key,
            owner: record.owner,
        };
        match phase {
            DemandPhase::InFlight => Ok(Some(RecoveryOwner::Source(SourceRecovery {
                owner: Some(guarded),
                not_sync: PhantomData,
            }))),
            DemandPhase::ClosingInFlight => Ok(Some(RecoveryOwner::Terminal(TerminalCleanup {
                owner: Some(guarded),
                not_sync: PhantomData,
            }))),
            _ => {
                let mut owner = Some(guarded);
                deposit_guarded(&mut owner);
                Err(GrantRefusalReason::StateChanged)
            }
        }
    }

    /// Exact destination-slot lock acquisitions for bounded tests.
    #[cfg(any(test, loom))]
    #[doc(hidden)]
    #[must_use]
    pub fn proof_recovery_lock_count(&self) -> usize {
        self.shared.recovery_lock_count()
    }
}

impl<T> fmt::Debug for VmGrantAuthority<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VmGrantAuthority(..)")
    }
}

/// One opaque destination selector held by VM lifecycle coordination.
///
/// The topology-aligned handle is move-only and `!Sync`. It exposes no numeric
/// destination projection. Together with [`VmGrantAuthority`], it permits an
/// exact close or recovery-slot drain while the independent scheduler home
/// authority races a source or destination transition.
///
/// ```compile_fail
/// use dreamvm_resources::owner_grant_runtime::DestinationLifecycleAuthority;
/// fn require_clone<T: Clone>() {}
/// require_clone::<DestinationLifecycleAuthority<usize>>();
/// ```
pub struct DestinationLifecycleAuthority<T> {
    shared: Arc<Shared<T>>,
    destination: u16,
    not_sync: PhantomData<Cell<()>>,
}

impl<T> fmt::Debug for DestinationLifecycleAuthority<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DestinationLifecycleAuthority(..)")
    }
}

/// One unique scheduler-home authority within an owner-grant table.
///
/// The value is move-only and deliberately `!Sync`; all transitions require
/// `&mut self`. It is `Send` when the eventual physical owner `T` is `Send`, so
/// VM bootstrap may move the unique handle onto its scheduler thread.
///
/// ```compile_fail
/// use dreamvm_resources::owner_grant_runtime::HomeGrantAuthority;
/// fn require_clone<T: Clone>() {}
/// require_clone::<HomeGrantAuthority<usize>>();
/// ```
///
/// ```compile_fail
/// use dreamvm_resources::owner_grant_runtime::HomeGrantAuthority;
/// fn require_sync<T: Sync>() {}
/// require_sync::<HomeGrantAuthority<usize>>();
/// ```
pub struct HomeGrantAuthority<T> {
    shared: Arc<Shared<T>>,
    home: u16,
    not_sync: PhantomData<Cell<()>>,
}

impl<T> HomeGrantAuthority<T> {
    /// Publish one fresh demand generation for this exact destination.
    ///
    /// # Errors
    ///
    /// Returns the exact open, closing, closed, exhausted, or failed state that
    /// prevents a fresh generation.
    pub fn publish_demand(&mut self) -> Result<DemandPermit<T>, DemandUnavailable> {
        match self.shared.cell(self.home).publish() {
            DemandPublish::Published(ticket) => Ok(DemandPermit {
                key: Some(DemandKey {
                    shared: Arc::clone(&self.shared),
                    destination: self.home,
                    ticket,
                }),
                not_sync: PhantomData,
            }),
            DemandPublish::Coalesced(_) => Err(DemandUnavailable::Open),
            DemandPublish::Closing => Err(DemandUnavailable::Closing),
            DemandPublish::Closed => Err(DemandUnavailable::Closed),
            DemandPublish::Exhausted => Err(DemandUnavailable::Exhausted),
            DemandPublish::Failed => Err(DemandUnavailable::Failed),
        }
    }

    /// Offer this exact source for a move-only demand permit.
    ///
    /// # Errors
    ///
    /// Returns the live permit when the table is foreign, both homes are the
    /// same, or the exact demand transition has already changed.
    pub fn offer(
        &mut self,
        mut demand: DemandPermit<T>,
    ) -> Result<OfferedGrant<T>, GrantRefusal<DemandPermit<T>>> {
        let key = live(&demand.key, "live demand owns its key");
        let reason = if !Shared::same_table(&self.shared, &key.shared) {
            Some(GrantRefusalReason::ForeignTable)
        } else if self.home == key.destination {
            Some(GrantRefusalReason::SameHome)
        } else if !key
            .shared
            .cell(key.destination)
            .offer(usize::from(self.home), key.ticket)
        {
            Some(GrantRefusalReason::StateChanged)
        } else {
            None
        };
        if let Some(reason) = reason {
            return Err(GrantRefusal {
                reason,
                capability: demand,
            });
        }
        let key = take_live(&mut demand.key, "successful offer moves its key");
        Ok(OfferedGrant {
            key: Some(GrantKey {
                shared: key.shared,
                source: self.home,
                destination: key.destination,
                ticket: key.ticket,
            }),
            not_sync: PhantomData,
        })
    }

    /// Accept one exact offer at its destination after the final owner drain.
    ///
    /// # Errors
    ///
    /// Returns the live offer when the table or destination authority is wrong
    /// or the exact offer transition has already changed.
    pub fn accept(
        &mut self,
        mut offered: OfferedGrant<T>,
    ) -> Result<AcceptedGrant<T>, GrantRefusal<OfferedGrant<T>>> {
        let key = live(&offered.key, "live offer owns its key");
        let reason =
            authority_reason(&self.shared, self.home, key, Role::Destination).or_else(|| {
                (!key
                    .shared
                    .cell(key.destination)
                    .accept(usize::from(key.source), key.ticket))
                .then_some(GrantRefusalReason::StateChanged)
            });
        if let Some(reason) = reason {
            return Err(GrantRefusal {
                reason,
                capability: offered,
            });
        }
        Ok(AcceptedGrant {
            key: Some(take_live(
                &mut offered.key,
                "successful acceptance moves its key",
            )),
            not_sync: PhantomData,
        })
    }

    /// Publish one physical owner under one exact accepted grant.
    ///
    /// The exact `Accepted -> InFlight` transition wins before this method
    /// constructs or exposes [`FlightOwner`]. The successful path performs no
    /// recovery synchronization. If close or another exact transition wins,
    /// the source receives both inputs unchanged and no owner reaches recovery.
    ///
    /// # Errors
    ///
    /// Returns both inputs when this is not the exact table and source home
    /// bound into `accepted`, or when the exact packed transition loses.
    pub fn begin_transfer(
        &mut self,
        accepted: AcceptedGrant<T>,
        owner: T,
    ) -> Result<FlightOwner<T>, TransferRefusal<T>> {
        begin_transfer_for_home(self.home, &self.shared, accepted, owner)
    }

    /// Complete one exact flight at its destination.
    ///
    /// # Errors
    ///
    /// Returns the live flight when the table or destination authority is
    /// wrong or close or another exact transition has already changed it.
    pub fn complete_flight(
        &mut self,
        mut flight: FlightOwner<T>,
    ) -> Result<CompletedOwner<T>, GrantRefusal<FlightOwner<T>>> {
        let guarded = live(&flight.owner, "live flight owns its owner");
        let key = &guarded.key;
        if let Some(reason) = authority_reason(&self.shared, self.home, key, Role::Destination) {
            return Err(GrantRefusal {
                reason,
                capability: flight,
            });
        }
        let advance = key
            .shared
            .cell(key.destination)
            .complete_flight(usize::from(key.source), key.ticket);
        let Some(completion) = completion(advance) else {
            return Err(GrantRefusal {
                reason: GrantRefusalReason::StateChanged,
                capability: flight,
            });
        };
        let guarded = take_live(&mut flight.owner, "completed flight owns resident");
        Ok(CompletedOwner {
            owner: guarded.owner,
            completion,
        })
    }

    /// Restore an exceptional owner through its exact source authority.
    ///
    /// # Errors
    ///
    /// Returns the live recovery token when the table or source authority is
    /// wrong or lifecycle close or another exact transition has already won.
    pub fn restore(
        &mut self,
        mut recovery: SourceRecovery<T>,
    ) -> Result<CompletedOwner<T>, GrantRefusal<SourceRecovery<T>>> {
        let guarded = live(&recovery.owner, "live recovery owns its owner");
        let key = &guarded.key;
        if let Some(reason) = authority_reason(&self.shared, self.home, key, Role::Source) {
            return Err(GrantRefusal {
                reason,
                capability: recovery,
            });
        }
        let advance = key
            .shared
            .cell(key.destination)
            .complete_flight(usize::from(key.source), key.ticket);
        let Some(completion) = completion(advance) else {
            return Err(GrantRefusal {
                reason: GrantRefusalReason::StateChanged,
                capability: recovery,
            });
        };
        let guarded = take_live(&mut recovery.owner, "completed recovery owns resident");
        Ok(CompletedOwner {
            owner: guarded.owner,
            completion,
        })
    }
}

impl<T> fmt::Debug for HomeGrantAuthority<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HomeGrantAuthority(..)")
    }
}

/// One move-only published demand generation.
///
/// Dropping an unoffered permit cancels only its exact generation.
///
/// ```compile_fail
/// use dreamvm_resources::owner_grant_runtime::DemandPermit;
/// fn require_clone<T: Clone>() {}
/// require_clone::<DemandPermit<usize>>();
/// ```
#[must_use = "dropping the permit cancels its exact demand generation"]
pub struct DemandPermit<T> {
    key: Option<DemandKey<T>>,
    not_sync: PhantomData<Cell<()>>,
}

impl<T> Drop for DemandPermit<T> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let _ = key.shared.cell(key.destination).cancel_open(key.ticket);
        }
    }
}

impl<T> fmt::Debug for DemandPermit<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DemandPermit(..)")
    }
}

/// One move-only offer bound to its exact source and destination.
///
/// Dropping an unaccepted offer cancels only its exact generation.
#[must_use = "dropping the offer cancels its exact demand generation"]
pub struct OfferedGrant<T> {
    key: Option<GrantKey<T>>,
    not_sync: PhantomData<Cell<()>>,
}

impl<T> Drop for OfferedGrant<T> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let _ = key.shared.cell(key.destination).cancel_open(key.ticket);
        }
    }
}

impl<T> fmt::Debug for OfferedGrant<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OfferedGrant(..)")
    }
}

/// One accepted source and generation before a physical owner is published.
///
/// Dropping this token advances only its exact accepted source and generation.
#[must_use = "dropping the acceptance cancels its exact grant"]
pub struct AcceptedGrant<T> {
    key: Option<GrantKey<T>>,
    not_sync: PhantomData<Cell<()>>,
}

impl<T> Drop for AcceptedGrant<T> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let _ = key
                .shared
                .cell(key.destination)
                .cancel_accepted(usize::from(key.source), key.ticket);
        }
    }
}

impl<T> fmt::Debug for AcceptedGrant<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AcceptedGrant(..)")
    }
}

/// A refused transfer that returns both move-only inputs unchanged.
#[must_use = "recover or deliberately drop both unchanged source inputs"]
pub struct TransferRefusal<T> {
    reason: GrantRefusalReason,
    accepted: AcceptedGrant<T>,
    owner: T,
}

impl<T> TransferRefusal<T> {
    /// Return the exact refusal reason.
    #[must_use]
    pub const fn reason(&self) -> GrantRefusalReason {
        self.reason
    }

    /// Recover the accepted grant and the physical owner.
    pub fn into_parts(self) -> (AcceptedGrant<T>, T) {
        (self.accepted, self.owner)
    }
}

impl<T> fmt::Debug for TransferRefusal<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TransferRefusal")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

struct GuardedOwner<T> {
    key: GrantKey<T>,
    owner: T,
}

/// One physical owner whose transfer is published as in flight.
///
/// Dropping it moves the owner into the exact destination recovery slot while
/// the packed cell remains `InFlight` or `ClosingInFlight`.
#[must_use = "dropping the flight moves its owner into bounded recovery"]
pub struct FlightOwner<T> {
    owner: Option<GuardedOwner<T>>,
    not_sync: PhantomData<Cell<()>>,
}

impl<T> Drop for FlightOwner<T> {
    fn drop(&mut self) {
        deposit_guarded(&mut self.owner);
    }
}

impl<T> fmt::Debug for FlightOwner<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FlightOwner(..)")
    }
}

/// The exact authority selected after taking a destination recovery slot.
#[must_use = "dropping either token re-deposits the physical owner"]
pub enum RecoveryOwner<T> {
    /// The source may restore this owner if lifecycle closure has not won.
    Source(SourceRecovery<T>),
    /// VM lifecycle authority must complete terminal cleanup.
    Terminal(TerminalCleanup<T>),
}

impl<T> fmt::Debug for RecoveryOwner<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Source(_) => f.write_str("RecoveryOwner::Source(..)"),
            Self::Terminal(_) => f.write_str("RecoveryOwner::Terminal(..)"),
        }
    }
}

/// One exceptional owner that only its exact source authority may restore.
///
/// ```compile_fail
/// use dreamvm_resources::owner_grant_runtime::SourceRecovery;
/// fn require_clone<T: Clone>() {}
/// require_clone::<SourceRecovery<usize>>();
/// ```
#[must_use = "dropping the token re-deposits the physical owner"]
pub struct SourceRecovery<T> {
    owner: Option<GuardedOwner<T>>,
    not_sync: PhantomData<Cell<()>>,
}

impl<T> Drop for SourceRecovery<T> {
    fn drop(&mut self) {
        deposit_guarded(&mut self.owner);
    }
}

impl<T> fmt::Debug for SourceRecovery<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SourceRecovery(..)")
    }
}

/// One exceptional owner that only VM lifecycle authority may terminalize.
///
/// Dropping this token re-deposits it. Finishing consumes the owner only after
/// the exact closing flight is proven terminal.
#[must_use = "dropping the token re-deposits the physical owner"]
pub struct TerminalCleanup<T> {
    owner: Option<GuardedOwner<T>>,
    not_sync: PhantomData<Cell<()>>,
}

impl<T> TerminalCleanup<T> {
    /// Finish exact terminal cleanup and recover the physical owner for drop.
    ///
    /// # Errors
    ///
    /// Returns the live cleanup token when `authority` belongs to another
    /// table or the exact close transition is not terminal.
    pub fn finish(mut self, authority: &mut VmGrantAuthority<T>) -> Result<T, GrantRefusal<Self>> {
        let guarded = live(&self.owner, "live terminal cleanup owns its owner");
        if !Shared::same_table(&authority.shared, &guarded.key.shared) {
            return Err(GrantRefusal {
                reason: GrantRefusalReason::ForeignTable,
                capability: self,
            });
        }
        let key = &guarded.key;
        let cell = key.shared.cell(key.destination);
        let finished = cell.complete_closing_terminal(usize::from(key.source), key.ticket);
        if !finished {
            return Err(GrantRefusal {
                reason: GrantRefusalReason::StateChanged,
                capability: self,
            });
        }
        Ok(take_live(&mut self.owner, "finished terminal cleanup owns its owner").owner)
    }
}

impl<T> Drop for TerminalCleanup<T> {
    fn drop(&mut self) {
        deposit_guarded(&mut self.owner);
    }
}

impl<T> fmt::Debug for TerminalCleanup<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TerminalCleanup(..)")
    }
}

#[derive(Clone, Copy)]
enum Role {
    Source,
    Destination,
}

fn authority_reason<T>(
    shared: &Arc<Shared<T>>,
    home: u16,
    key: &GrantKey<T>,
    role: Role,
) -> Option<GrantRefusalReason> {
    if !Shared::same_table(shared, &key.shared) {
        return Some(GrantRefusalReason::ForeignTable);
    }
    let expected = match role {
        Role::Source => key.source,
        Role::Destination => key.destination,
    };
    (home != expected).then_some(GrantRefusalReason::WrongHome)
}

fn begin_transfer_for_home<T>(
    home: u16,
    shared: &Arc<Shared<T>>,
    mut accepted: AcceptedGrant<T>,
    owner: T,
) -> Result<FlightOwner<T>, TransferRefusal<T>> {
    let key = live(&accepted.key, "live acceptance owns its key");
    let reason = authority_reason(shared, home, key, Role::Source).or_else(|| {
        (!key
            .shared
            .cell(key.destination)
            .begin_flight(usize::from(key.source), key.ticket))
        .then_some(GrantRefusalReason::StateChanged)
    });
    if let Some(reason) = reason {
        return Err(TransferRefusal {
            reason,
            accepted,
            owner,
        });
    }
    Ok(FlightOwner {
        owner: Some(GuardedOwner {
            key: take_live(&mut accepted.key, "successful transfer moves its key"),
            owner,
        }),
        not_sync: PhantomData,
    })
}

fn deposit_guarded<T>(guarded: &mut Option<GuardedOwner<T>>) {
    let Some(guarded) = guarded.take() else {
        return;
    };
    let GuardedOwner { key, owner } = guarded;
    key.shared.deposit(
        key.destination,
        RecoveryRecord {
            owner,
            source: key.source,
            ticket: key.ticket,
        },
    );
}

fn completion(advance: DemandAdvance) -> Option<GrantCompletion> {
    match advance {
        DemandAdvance::Idle(_) => Some(GrantCompletion::Idle),
        DemandAdvance::Exhausted => Some(GrantCompletion::Exhausted),
        DemandAdvance::Lost => None,
    }
}

fn live<'a, T>(slot: &'a Option<T>, invariant: &str) -> &'a T {
    slot.as_ref().expect(invariant)
}

fn take_live<T>(slot: &mut Option<T>, invariant: &str) -> T {
    slot.take().expect(invariant)
}

#[cfg(loom)]
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("owner recovery slot lock")
}

#[cfg(not(loom))]
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell as SendNotSync, thread};

    use crate::owner_grant::{DEMAND_MAX_GENERATION, DEMAND_MAX_SCHEDULERS};

    use super::*;

    macro_rules! require_not_impl {
        ($type:ty, $bound:path) => {{
            struct Check<T: ?Sized>(PhantomData<T>);
            trait AmbiguousIfImpl<A> {
                fn check() {}
            }
            impl<T: ?Sized> AmbiguousIfImpl<()> for Check<T> {}
            impl<T: ?Sized + $bound> AmbiguousIfImpl<u8> for Check<T> {}
            let _ = <Check<$type> as AmbiguousIfImpl<_>>::check;
        }};
    }

    fn authorities<T>(
        scheduler_count: usize,
    ) -> (
        VmGrantAuthority<T>,
        Vec<HomeGrantAuthority<T>>,
        Vec<DestinationLifecycleAuthority<T>>,
    ) {
        let (vm, homes, lifecycle) = OwnerGrantSet::new(VmIdentityDomain::new(), scheduler_count)
            .expect("test topology is valid")
            .expect("multi-scheduler topology installs authority")
            .into_parts();
        (vm, homes.into_vec(), lifecycle.into_vec())
    }

    fn make_accepted<T>(
        source: &mut HomeGrantAuthority<T>,
        destination: &mut HomeGrantAuthority<T>,
    ) -> AcceptedGrant<T> {
        let demand = destination
            .publish_demand()
            .expect("destination publishes demand");
        let offered = source.offer(demand).expect("source offers demand");
        destination
            .accept(offered)
            .expect("destination accepts source")
    }

    fn source_recovery<T>(owner: RecoveryOwner<T>) -> SourceRecovery<T> {
        match owner {
            RecoveryOwner::Source(recovery) => recovery,
            RecoveryOwner::Terminal(_) => panic!("expected source recovery"),
        }
    }

    fn terminal_recovery<T>(owner: RecoveryOwner<T>) -> TerminalCleanup<T> {
        match owner {
            RecoveryOwner::Terminal(cleanup) => cleanup,
            RecoveryOwner::Source(_) => panic!("expected terminal cleanup"),
        }
    }

    #[test]
    fn successful_transfer_never_touches_recovery_synchronization() {
        let (vm, mut homes, _lifecycle) = authorities::<Box<usize>>(2);
        let (source, destination) = homes.split_at_mut(1);
        let accepted = make_accepted(&mut source[0], &mut destination[0]);
        let flight = source[0]
            .begin_transfer(accepted, Box::new(41))
            .expect("exact source publishes owner atomically");
        let completed = destination[0]
            .complete_flight(flight)
            .expect("exact destination completes owner");

        assert_eq!(completed.completion(), GrantCompletion::Idle);
        assert_eq!(*completed.into_owner(), 41);
        assert_eq!(vm.proof_recovery_lock_count(), 0);
    }

    #[test]
    fn table_and_home_authorities_reject_siblings_without_numeric_selectors() {
        let domain = VmIdentityDomain::new();
        let first = OwnerGrantSet::<usize>::new(domain.clone(), 3)
            .expect("first topology is valid")
            .expect("first topology installs authority");
        let second = OwnerGrantSet::<usize>::new(domain.clone(), 3)
            .expect("second topology is valid")
            .expect("second topology installs authority");
        let (mut first_vm, first_homes, first_lifecycle) = first.into_parts();
        let (_second_vm, second_homes, second_lifecycle) = second.into_parts();
        let mut first_homes = first_homes.into_vec();
        let mut second_homes = second_homes.into_vec();
        let mut first_lifecycle = first_lifecycle.into_vec();
        let mut second_lifecycle = second_lifecycle.into_vec();

        assert!(first_vm.belongs_to_vm(&domain));
        assert!(!first_vm.belongs_to_vm(&VmIdentityDomain::new()));
        let demand = first_homes[2]
            .publish_demand()
            .expect("first destination publishes demand");
        let refusal = second_homes[0]
            .offer(demand)
            .expect_err("a sibling table cannot offer");
        assert_eq!(refusal.reason(), GrantRefusalReason::ForeignTable);
        drop(refusal.into_capability());
        assert_eq!(
            first_vm.close_destination(&mut second_lifecycle[2]),
            Err(GrantRefusalReason::ForeignTable)
        );
        assert!(matches!(
            first_vm.take_recovery(&mut second_lifecycle[2]),
            Err(GrantRefusalReason::ForeignTable)
        ));

        let demand = first_homes[1]
            .publish_demand()
            .expect("first home publishes another demand");
        let refusal = first_homes[1]
            .offer(demand)
            .expect_err("one home cannot offer itself");
        assert_eq!(refusal.reason(), GrantRefusalReason::SameHome);
        assert_eq!(
            first_vm
                .close_destination(&mut first_lifecycle[2])
                .expect("aligned lifecycle handle names its destination"),
            TerminalClose::NoFlightOutstanding
        );
        assert!(matches!(
            first_homes[2].publish_demand(),
            Err(DemandUnavailable::Closed)
        ));
        assert!(first_homes[0].publish_demand().is_ok());
    }

    #[test]
    fn transfer_refusal_and_unwind_return_only_through_the_exact_source() {
        let (mut vm, mut homes, mut lifecycle) = authorities::<usize>(3);
        let (source_and_sibling, destination) = homes.split_at_mut(2);
        let accepted = make_accepted(&mut source_and_sibling[0], &mut destination[0]);
        let refusal = source_and_sibling[1]
            .begin_transfer(accepted, 17)
            .expect_err("a sibling source cannot publish transfer");
        assert_eq!(refusal.reason(), GrantRefusalReason::WrongHome);
        let (accepted, owner) = refusal.into_parts();
        let flight = source_and_sibling[0]
            .begin_transfer(accepted, owner)
            .expect("the exact source publishes the owner");
        drop(flight);

        let recovery = source_recovery(
            vm.take_recovery(&mut lifecycle[2])
                .expect("destination belongs to table")
                .expect("flight deposited its owner"),
        );
        let refusal = destination[0]
            .restore(recovery)
            .expect_err("the destination cannot restore source ownership");
        assert_eq!(refusal.reason(), GrantRefusalReason::WrongHome);
        let completed = source_and_sibling[0]
            .restore(refusal.into_capability())
            .expect("the exact source restores its owner");
        assert_eq!(completed.completion(), GrantCompletion::Idle);
        assert_eq!(completed.into_owner(), 17);
    }

    #[test]
    fn flight_unwind_recovers_without_searching_other_destinations() {
        let (mut vm, mut homes, mut lifecycle) = authorities::<usize>(4);
        let (sources, destinations) = homes.split_at_mut(2);
        let accepted_left = make_accepted(&mut sources[0], &mut destinations[0]);
        let accepted_right = make_accepted(&mut sources[1], &mut destinations[1]);
        let left = sources[0]
            .begin_transfer(accepted_left, 23)
            .expect("left source publishes owner");
        let right = sources[1]
            .begin_transfer(accepted_right, 29)
            .expect("right source publishes owner");

        thread::scope(|scope| {
            scope.spawn(move || drop(left));
            scope.spawn(move || drop(right));
        });

        let left = source_recovery(
            vm.take_recovery(&mut lifecycle[2])
                .expect("left destination belongs to table")
                .expect("left flight deposited owner"),
        );
        let right = source_recovery(
            vm.take_recovery(&mut lifecycle[3])
                .expect("right destination belongs to table")
                .expect("right flight deposited owner"),
        );
        assert_eq!(
            sources[0]
                .restore(left)
                .expect("left source restores owner")
                .into_owner(),
            23
        );
        assert_eq!(
            sources[1]
                .restore(right)
                .expect("right source restores owner")
                .into_owner(),
            29
        );
    }

    #[test]
    fn close_before_transfer_returns_owner_and_flight_close_requires_cleanup() {
        let (mut accepted_vm, mut accepted_homes, mut accepted_lifecycle) = authorities::<usize>(2);
        let (accepted_source, accepted_destination) = accepted_homes.split_at_mut(1);
        let accepted = make_accepted(&mut accepted_source[0], &mut accepted_destination[0]);
        assert_eq!(
            accepted_vm
                .close_destination(&mut accepted_lifecycle[1])
                .expect("accepted destination belongs to table"),
            TerminalClose::NoFlightOutstanding
        );
        let refusal = accepted_source[0]
            .begin_transfer(accepted, 31)
            .expect_err("close wins before owner publication");
        assert_eq!(refusal.reason(), GrantRefusalReason::StateChanged);
        let (accepted, owner) = refusal.into_parts();
        assert_eq!(owner, 31);
        drop(accepted);
        assert_eq!(accepted_vm.proof_recovery_lock_count(), 0);
        assert!(
            accepted_vm
                .take_recovery(&mut accepted_lifecycle[1])
                .expect("accepted destination belongs to table")
                .is_none()
        );

        let (mut flight_vm, mut flight_homes, mut flight_lifecycle) = authorities::<usize>(2);
        let (flight_source, flight_destination) = flight_homes.split_at_mut(1);
        let accepted = make_accepted(&mut flight_source[0], &mut flight_destination[0]);
        let flight = flight_source[0]
            .begin_transfer(accepted, 37)
            .expect("source publishes flight atomically");
        assert_eq!(
            flight_vm
                .close_destination(&mut flight_lifecycle[1])
                .expect("flight destination belongs to table"),
            TerminalClose::FlightRecoveryPending
        );
        drop(flight);
        let cleanup = terminal_recovery(
            flight_vm
                .take_recovery(&mut flight_lifecycle[1])
                .expect("flight destination belongs to table")
                .expect("flight deposited owner"),
        );
        let (mut foreign_vm, _foreign_homes, _foreign_lifecycle) = authorities::<usize>(2);
        let refusal = cleanup
            .finish(&mut foreign_vm)
            .expect_err("foreign VM cannot finish terminal cleanup");
        assert_eq!(refusal.reason(), GrantRefusalReason::ForeignTable);
        assert_eq!(
            refusal
                .into_capability()
                .finish(&mut flight_vm)
                .expect("closing flight is terminal"),
            37
        );
    }

    #[test]
    fn dropping_a_taken_recovery_token_redeposits_the_same_owner() {
        let (mut vm, mut homes, mut lifecycle) = authorities::<usize>(2);
        let (source, destination) = homes.split_at_mut(1);
        let accepted = make_accepted(&mut source[0], &mut destination[0]);
        let flight = source[0]
            .begin_transfer(accepted, 43)
            .expect("source publishes owner");
        drop(flight);
        let recovery = source_recovery(
            vm.take_recovery(&mut lifecycle[1])
                .expect("destination belongs to table")
                .expect("flight deposited owner"),
        );
        drop(recovery);
        let recovery = source_recovery(
            vm.take_recovery(&mut lifecycle[1])
                .expect("destination belongs to table")
                .expect("token re-deposited owner"),
        );
        assert_eq!(
            source[0]
                .restore(recovery)
                .expect("source restores re-deposited owner")
                .into_owner(),
            43
        );
    }

    #[test]
    fn poisoned_recovery_slot_is_recovered_before_owner_deposit() {
        let (mut vm, mut homes, mut lifecycle) = authorities::<usize>(2);
        let (source, destination) = homes.split_at_mut(1);
        let accepted = make_accepted(&mut source[0], &mut destination[0]);
        let flight = source[0]
            .begin_transfer(accepted, 47)
            .expect("source publishes owner");
        let shared = Arc::clone(&destination[0].shared);
        let destination_home = destination[0].home;
        assert!(
            thread::spawn(move || {
                let _guard = shared
                    .recovery_slot(destination_home)
                    .owner
                    .lock()
                    .expect("unpoisoned recovery lock");
                panic!("poison exact recovery slot");
            })
            .join()
            .is_err()
        );

        drop(flight);
        let recovery = source_recovery(
            vm.take_recovery(&mut lifecycle[1])
                .expect("destination belongs to table")
                .expect("poison recovery retained owner"),
        );
        assert_eq!(
            source[0]
                .restore(recovery)
                .expect("source restores owner after poison")
                .into_owner(),
            47
        );
    }

    #[test]
    fn topology_and_generation_exhaustion_are_exact() {
        assert!(matches!(
            OwnerGrantSet::<usize>::new(VmIdentityDomain::new(), 0),
            Err(DemandTopologyError::Empty)
        ));
        assert!(
            OwnerGrantSet::<usize>::new(VmIdentityDomain::new(), 1)
                .expect("one scheduler is valid")
                .is_none()
        );
        assert!(
            OwnerGrantSet::<usize>::new(VmIdentityDomain::new(), DEMAND_MAX_SCHEDULERS)
                .expect("maximum topology is valid")
                .is_some()
        );
        assert!(matches!(
            OwnerGrantSet::<usize>::new(VmIdentityDomain::new(), DEMAND_MAX_SCHEDULERS + 1),
            Err(DemandTopologyError::TooMany { .. })
        ));

        let set =
            OwnerGrantSet::<usize>::for_proof(VmIdentityDomain::new(), 2, DEMAND_MAX_GENERATION)
                .expect("final generation topology is valid")
                .expect("multi-scheduler topology installs authority");
        let (_vm, homes, _lifecycle) = set.into_parts();
        let mut homes = homes.into_vec();
        let (source, destination) = homes.split_at_mut(1);
        let accepted = make_accepted(&mut source[0], &mut destination[0]);
        let flight = source[0]
            .begin_transfer(accepted, 53)
            .expect("source publishes final generation atomically");
        let completed = destination[0]
            .complete_flight(flight)
            .expect("destination completes final generation");
        assert_eq!(completed.completion(), GrantCompletion::Exhausted);
        assert_eq!(completed.into_owner(), 53);
        assert!(matches!(
            destination[0].publish_demand(),
            Err(DemandUnavailable::Exhausted)
        ));
    }

    #[test]
    fn all_move_only_capabilities_remain_send_when_the_owner_is_send() {
        fn require_send<T: Send>() {}

        require_send::<VmGrantAuthority<Box<usize>>>();
        require_send::<HomeGrantAuthority<Box<usize>>>();
        require_send::<DestinationLifecycleAuthority<Box<usize>>>();
        require_send::<DemandPermit<Box<usize>>>();
        require_send::<OfferedGrant<Box<usize>>>();
        require_send::<AcceptedGrant<Box<usize>>>();
        require_send::<TransferRefusal<Box<usize>>>();
        require_send::<FlightOwner<Box<usize>>>();
        require_send::<RecoveryOwner<Box<usize>>>();
        require_send::<SourceRecovery<Box<usize>>>();
        require_send::<TerminalCleanup<Box<usize>>>();
        require_send::<FlightOwner<SendNotSync<usize>>>();
        require_not_impl!(FlightOwner<SendNotSync<usize>>, Sync);

        require_not_impl!(VmGrantAuthority<Box<usize>>, Clone);
        require_not_impl!(HomeGrantAuthority<Box<usize>>, Clone);
        require_not_impl!(DestinationLifecycleAuthority<Box<usize>>, Clone);
        require_not_impl!(DemandPermit<Box<usize>>, Clone);
        require_not_impl!(OfferedGrant<Box<usize>>, Clone);
        require_not_impl!(AcceptedGrant<Box<usize>>, Clone);
        require_not_impl!(TransferRefusal<Box<usize>>, Clone);
        require_not_impl!(FlightOwner<Box<usize>>, Clone);
        require_not_impl!(RecoveryOwner<Box<usize>>, Clone);
        require_not_impl!(SourceRecovery<Box<usize>>, Clone);
        require_not_impl!(TerminalCleanup<Box<usize>>, Clone);

        require_not_impl!(VmGrantAuthority<Box<usize>>, Sync);
        require_not_impl!(HomeGrantAuthority<Box<usize>>, Sync);
        require_not_impl!(DestinationLifecycleAuthority<Box<usize>>, Sync);
        require_not_impl!(DemandPermit<Box<usize>>, Sync);
        require_not_impl!(OfferedGrant<Box<usize>>, Sync);
        require_not_impl!(AcceptedGrant<Box<usize>>, Sync);
        require_not_impl!(TransferRefusal<Box<usize>>, Sync);
        require_not_impl!(FlightOwner<Box<usize>>, Sync);
        require_not_impl!(RecoveryOwner<Box<usize>>, Sync);
        require_not_impl!(SourceRecovery<Box<usize>>, Sync);
        require_not_impl!(TerminalCleanup<Box<usize>>, Sync);
    }
}
