//! Reversible lifecycle admission for one exact VM-wide trace control.
//!
//! Environment owns this coordinator. It retains scalar progress and a weak
//! reference to the original parsed operation, never a process heap or alternate
//! membership authority. The issuer retains the strong source until revocation.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum Phase {
    Open = 0,
    Gathering = 1,
    Exclusive = 2,
    Terminal = 3,
}

#[derive(Clone, Copy, Default)]
struct OwnerControlSlot {
    acknowledged: u64,
    process_extent: Option<usize>,
    next_process: usize,
    process_count: usize,
    failed: bool,
    next_issuer_seat: usize,
}

/// Failure of a qualified visit, without retaining a panic payload under locks.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum TraceLifecycleVisitFailure {
    /// The original operation is no longer exclusive.
    Revoked,
    /// An installed owner reported a terminal service failure.
    OwnerService,
    /// The exact combined count exceeds its scalar extent.
    Exhausted,
}

/// Scalar operation observation; the installed home grant supplies authority.
#[doc(hidden)]
#[derive(Clone)]
pub struct TraceLifecycleProcessVisit {
    /// Original parsed session identity.
    pub session_id: u64,
    /// Original parsed flags removed by this operation.
    pub mask: u32,
    /// Original immutable issuer source, upgraded only after this visit returns.
    pub operation: Option<Weak<TraceLifecycleProcessOperation>>,
    /// Next physical canonical Store seat.
    pub next: usize,
    /// This home's frozen physical Store extent.
    pub extent: usize,
}

/// Immutable input retained by the original issuer's yielding purpose.
///
/// A home borrows a strong share while preparing one physical-seat visit.
/// Neither this data nor the coordinator grants publication without the
/// original home grant's generation and cursor check.
#[doc(hidden)]
pub struct TraceLifecycleProcessOperation {
    /// Parsed flags, target domain and detached tracer state.
    pub request: dreamvm_error::YieldingTrace4Request,
    /// Strong session lifetime retained through the operation.
    pub session: Option<Arc<dreamvm_trace::registry::SelectedTraceSessionHandle>>,
    /// Original code admission, including module-tracer callback generation.
    pub admission: Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>,
}

impl TraceLifecycleProcessOperation {
    /// Retire the original immutable input outside all owner loans.
    /// Every issued share retires through this method. Exactly one concurrent
    /// final retirement receives and contains the original user sources.
    ///
    /// # Errors
    /// Returns the first cleanup incident after attempting independent roles.
    pub fn retire(self: Arc<Self>) -> std::thread::Result<()> {
        let Some(Self {
            request,
            session,
            admission,
        }) = Arc::into_inner(self)
        else {
            return Ok(());
        };
        let mut first = None;
        for result in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(request))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(session))),
            admission.retire(),
        ] {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    core::mem::forget(payload);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

#[derive(Clone)]
struct ProcessDomainSpec {
    session_id: u64,
    mask: u32,
    operation: Option<Weak<TraceLifecycleProcessOperation>>,
}

struct State {
    generation: u64,
    admitted: usize,
    acknowledged: Vec<OwnerControlSlot>,
    process_domain: Option<ProcessDomainSpec>,
    topology: u64,
}

/// The same per-VM coordinator borrowed by lifecycle publication owners.
#[doc(hidden)]
pub struct TraceLifecycleControl {
    // Sole phase representation. Transitions remain serialized by state.
    phase: AtomicU8,
    state: Mutex<State>,
    changed: tokio::sync::Notify,
    wake_pending: AtomicBool,
}

/// Refusal before a lifecycle producer withdraws its original source.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TraceLifecycleRefusal {
    /// An accepted reversible control requires the unchanged producer to retry.
    Busy,
    /// Immediate shutdown has permanently closed ordinary admission.
    Terminal,
    /// Exact scalar reservation space is exhausted.
    Exhausted,
}

/// Domain-qualified request coordinate, never publication authority itself.
#[doc(hidden)]
#[derive(Clone)]
pub struct TraceLifecycleRequest {
    owner: Weak<TraceLifecycleControl>,
    generation: u64,
}

/// Assembly-minted authority belonging to one actual scheduler owner.
/// No index constructor or Clone is exposed. SchedulerSet moves each grant
/// into its original owner; control initiators hold none of these grants.
#[doc(hidden)]
pub struct TraceLifecycleOwnerGrant {
    owner: Weak<TraceLifecycleControl>,
    index: usize,
    topology: u64,
    _not_sync: std::marker::PhantomData<std::cell::Cell<()>>,
}

/// One already admitted lexical publication, retained through commit/rollback.
#[doc(hidden)]
#[must_use = "publication must retain its permit through commit or rollback"]
pub struct TraceLifecyclePermit {
    owner: Arc<TraceLifecycleControl>,
}

/// Unique reversible request owner retained until release or cancellation.
#[doc(hidden)]
#[must_use = "a reversible request must complete or release its exclusion"]
pub struct TraceLifecycleReservation {
    owner: Arc<TraceLifecycleControl>,
    generation: u64,
}

/// Granted exclusion after every admitted producer and owner boundary drained.
#[doc(hidden)]
#[must_use = "release exclusion before retiring displaced user sources"]
pub struct TraceLifecycleExclusive {
    reservation: TraceLifecycleReservation,
}

impl TraceLifecycleControl {
    fn phase(&self) -> Phase {
        match self.phase.load(Ordering::Acquire) {
            0 => Phase::Open,
            1 => Phase::Gathering,
            2 => Phase::Exclusive,
            3 => Phase::Terminal,
            _ => unreachable!("the coordinator stores only its private phase variants"),
        }
    }

    /// Construct at VM assembly with the actual total scheduler topology.
    ///
    /// # Panics
    /// Panics for an empty topology, which cannot describe a live VM.
    pub fn new(owners: usize) -> Self {
        assert_ne!(owners, 0, "trace exclusion needs an actual runtime owner");
        Self {
            phase: AtomicU8::new(Phase::Open as u8),
            state: Mutex::new(State {
                generation: 0,
                admitted: 0,
                acknowledged: vec![OwnerControlSlot::default(); owners],
                process_domain: None,
                topology: 0,
            }),
            changed: tokio::sync::Notify::new(),
            wake_pending: AtomicBool::new(false),
        }
    }

    /// Replace the assembly-time topology before any control is accepted.
    /// Permits admitted during assembly remain counted across replacement and
    /// must drain before a subsequent reservation can enter Exclusive.
    ///
    /// # Errors
    /// Returns scratch allocation refusal without changing the topology.
    ///
    /// # Panics
    /// Panics if assembly tries to replace a live control topology.
    pub fn try_set_owners(
        self: &Arc<Self>,
        owners: usize,
    ) -> Result<Vec<TraceLifecycleOwnerGrant>, std::collections::TryReserveError> {
        assert_ne!(owners, 0, "trace exclusion needs an actual runtime owner");
        let mut acknowledged = Vec::new();
        acknowledged.try_reserve_exact(owners)?;
        acknowledged.resize(owners, OwnerControlSlot::default());
        let mut grants = Vec::new();
        grants.try_reserve_exact(owners)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            self.phase(),
            Phase::Open,
            "topology changes only during assembly"
        );
        assert_eq!(
            state.generation, 0,
            "an accepted control freezes its topology"
        );
        let topology = state
            .topology
            .checked_add(1)
            .expect("assembly topology stamp is not reused");
        for index in 0..owners {
            grants.push(TraceLifecycleOwnerGrant {
                owner: Arc::downgrade(self),
                index,
                topology,
                _not_sync: std::marker::PhantomData,
            });
        }
        state.acknowledged = acknowledged;
        state.topology = topology;
        Ok(grants)
    }

    /// Admit before withdrawing a lifecycle source or reserving a visible owner.
    /// No lock is retained while the producer executes or rolls back.
    ///
    /// # Errors
    /// Returns an unchanged-source retry or terminal admission refusal.
    pub fn try_admit(self: &Arc<Self>) -> Result<TraceLifecyclePermit, TraceLifecycleRefusal> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match self.phase() {
            Phase::Open => {
                state.admitted = state
                    .admitted
                    .checked_add(1)
                    .ok_or(TraceLifecycleRefusal::Exhausted)?;
                Ok(TraceLifecyclePermit {
                    owner: Arc::clone(self),
                })
            }
            Phase::Gathering | Phase::Exclusive => Err(TraceLifecycleRefusal::Busy),
            Phase::Terminal => Err(TraceLifecycleRefusal::Terminal),
        }
    }

    /// Reserve the unique reversible operation after its source/return admission.
    /// Existing lexical producers may finish; new producers receive Busy.
    ///
    /// # Errors
    /// Refuses before installing any operation if another control owns admission.
    pub fn try_reserve(
        self: &Arc<Self>,
    ) -> Result<TraceLifecycleReservation, TraceLifecycleRefusal> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match self.phase() {
            Phase::Open => {}
            Phase::Gathering | Phase::Exclusive => return Err(TraceLifecycleRefusal::Busy),
            Phase::Terminal => return Err(TraceLifecycleRefusal::Terminal),
        }
        let generation = state
            .generation
            .checked_add(1)
            .ok_or(TraceLifecycleRefusal::Exhausted)?;
        state.generation = generation;
        state.process_domain = None;
        state.acknowledged.fill(OwnerControlSlot::default());
        self.phase.store(Phase::Gathering as u8, Ordering::Release);
        drop(state);
        self.wake_pending.store(true, Ordering::Release);
        Ok(TraceLifecycleReservation {
            owner: Arc::clone(self),
            generation,
        })
    }

    /// Observe the exact pause request at an owner control boundary.
    /// This coordinate authorizes neither lifecycle publication nor trace mutation.
    #[inline]
    pub fn request(self: &Arc<Self>) -> Option<TraceLifecycleRequest> {
        // This is the original phase, not notification debt or an admission
        // receipt. A concurrent Open observation grants no owner ACK, so a
        // newly published Gathering cannot become exclusive until this owner
        // observes and acknowledges its exact generation at a later boundary.
        if matches!(self.phase(), Phase::Open | Phase::Terminal) {
            return None;
        }
        self.request_slow()
    }

    #[cold]
    #[inline(never)]
    fn request_slow(self: &Arc<Self>) -> Option<TraceLifecycleRequest> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        matches!(self.phase(), Phase::Gathering | Phase::Exclusive).then(|| TraceLifecycleRequest {
            owner: Arc::downgrade(self),
            generation: state.generation,
        })
    }

    /// Borrow the existing coordination wake without observing or granting state.
    /// A parked caller must enable its Notified future before checking state,
    /// then await only if its exact request still needs progress.
    pub fn wake(&self) -> &tokio::sync::Notify {
        &self.changed
    }

    /// Flush scalar state-change notification after restoring all owner guards.
    /// Permit Drop only marks this debt; it never invokes a potentially arbitrary
    /// waker under a lifecycle, code, registry, or heap loan. Slot epilogues and
    /// native publication completions must call this before parking.
    pub fn flush_wake_after_restore(&self) {
        // An empty probe clears no debt. A concurrent later publication
        // retains its producer's obligation to flush after owner restoration.
        if !self.wake_pending.load(Ordering::Acquire) {
            return;
        }
        if self.wake_pending.swap(false, Ordering::AcqRel) {
            self.changed.notify_waiters();
        }
    }

    /// Immediate shutdown supersedes reversible admission without waiting for it.
    /// The existing VM shutdown consumer still owns domain sealing and cleanup.
    pub fn take_over_for_halt(&self) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.phase.store(Phase::Terminal as u8, Ordering::Release);
        drop(state);
        self.wake_pending.store(true, Ordering::Release);
    }
}

impl TraceLifecycleRequest {
    /// Compare the retained unique operation, without granting publication rights.
    #[doc(hidden)]
    pub fn matches_reservation(&self, reservation: &TraceLifecycleReservation) -> bool {
        self.generation == reservation.generation
            && std::ptr::eq(self.owner.as_ptr(), Arc::as_ptr(&reservation.owner))
    }

    /// Compare original request identity without granting publication authority.
    #[must_use]
    pub fn same_operation(&self, other: &Self) -> bool {
        self.generation == other.generation && Weak::ptr_eq(&self.owner, &other.owner)
    }

    /// Observe whether this exact generation still owns Exclusive visitation.
    /// Mutation must still revalidate the original home grant and seat.
    #[must_use]
    pub fn is_exclusive(&self) -> bool {
        let Some(owner) = self.owner.upgrade() else {
            return false;
        };
        let state = owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.generation == self.generation && owner.phase() == Phase::Exclusive
    }

    /// Whether this exact control still needs an already admitted producer.
    /// Stale, released and terminal requests grant no dispatch permission.
    pub fn needs_accepted_progress(&self) -> bool {
        let Some(owner) = self.owner.upgrade() else {
            return false;
        };
        let state = owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.generation == self.generation
            && owner.phase() == Phase::Gathering
            && state.admitted != 0
    }
}

impl TraceLifecycleOwnerGrant {
    /// Visit a physical issuer seat under this installed home, without a PID list.
    /// Only the original retained purpose can advance the reservation found there.
    #[doc(hidden)]
    pub fn next_issuer_seat(
        &mut self,
        request: &TraceLifecycleRequest,
        extent: usize,
    ) -> Option<usize> {
        if extent == 0 || !Weak::ptr_eq(&self.owner, &request.owner) {
            return None;
        }
        let owner = self.owner.upgrade()?;
        let mut state = owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.generation != request.generation
            || state.topology != self.topology
            || !matches!(owner.phase(), Phase::Gathering | Phase::Exclusive)
            || state.process_domain.is_none()
            || self.index >= state.acknowledged.len()
            || state.acknowledged[self.index].acknowledged != request.generation
        {
            return None;
        }
        let slot = &mut state.acknowledged[self.index];
        let next = slot.next_issuer_seat.min(extent - 1);
        slot.next_issuer_seat = if next + 1 == extent { 0 } else { next + 1 };
        Some(next)
    }

    /// Borrow this home's scalar canonical-seat progress after every home pauses.
    /// The physical extent comes from this owner's restored Store, not a PID list.
    pub fn process_visit(
        &mut self,
        request: &TraceLifecycleRequest,
        extent: usize,
    ) -> Option<TraceLifecycleProcessVisit> {
        if !Weak::ptr_eq(&self.owner, &request.owner) {
            return None;
        }
        let owner = self.owner.upgrade()?;
        let mut state = owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if owner.phase() != Phase::Exclusive
            || state.generation != request.generation
            || state.topology != self.topology
            || state.acknowledged[self.index].acknowledged != request.generation
        {
            return None;
        }
        let spec = state.process_domain.as_ref()?.clone();
        let slot = &mut state.acknowledged[self.index];
        if slot.failed {
            return None;
        }
        let extent = *slot.process_extent.get_or_insert(extent);
        Some(TraceLifecycleProcessVisit {
            session_id: spec.session_id,
            mask: spec.mask,
            operation: spec.operation.clone(),
            next: slot.next_process,
            extent,
        })
    }

    /// Commit one prepared row plus this home's exact scalar progress.
    /// Preparation, allocation and source retirement must be outside this loan.
    /// A stale coordinate, exhausted count or Immediate takeover invokes nothing.
    ///
    /// # Errors
    /// Returns exhaustion before invoking the prepared publication.
    pub fn commit_process_visit<R>(
        &mut self,
        request: &TraceLifecycleRequest,
        expected_next: usize,
        count: usize,
        publish: impl FnOnce() -> R,
    ) -> Result<Option<R>, TraceLifecycleRefusal> {
        if !Weak::ptr_eq(&self.owner, &request.owner) {
            return Ok(None);
        }
        let Some(owner) = self.owner.upgrade() else {
            return Ok(None);
        };
        let mut state = owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if owner.phase() != Phase::Exclusive
            || state.generation != request.generation
            || state.topology != self.topology
            || state.process_domain.is_none()
            || state.acknowledged[self.index].acknowledged != request.generation
        {
            return Ok(None);
        }
        let slot = &mut state.acknowledged[self.index];
        if slot.next_process != expected_next
            || slot
                .process_extent
                .is_none_or(|extent| expected_next >= extent)
        {
            return Ok(None);
        }
        let next = expected_next
            .checked_add(1)
            .ok_or(TraceLifecycleRefusal::Exhausted)?;
        let total = slot
            .process_count
            .checked_add(count)
            .ok_or(TraceLifecycleRefusal::Exhausted)?;
        let result = publish();
        slot.next_process = next;
        slot.process_count = total;
        drop(state);
        owner.wake_pending.store(true, Ordering::Release);
        Ok(Some(result))
    }

    /// Record a terminal service failure after source retirement leaves all loans.
    /// Only this installed home can complete its own current operation slot.
    pub fn fail_process_visit(&mut self, request: &TraceLifecycleRequest) -> bool {
        if !Weak::ptr_eq(&self.owner, &request.owner) {
            return false;
        }
        let Some(owner) = self.owner.upgrade() else {
            return false;
        };
        let mut state = owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if owner.phase() != Phase::Exclusive
            || state.generation != request.generation
            || state.topology != self.topology
            || state.acknowledged[self.index].acknowledged != request.generation
        {
            return false;
        }
        state.acknowledged[self.index].failed = true;
        drop(state);
        owner.wake_pending.store(true, Ordering::Release);
        true
    }

    /// Acknowledge this original owner after restoring every lease and effect.
    /// No owner may pause while an earlier admitted producer could still need
    /// accepted control progress on another home. On success this owner remains
    /// paused until the exact request is released or terminal takeover occurs.
    /// Foreign/stale request coordinates and superseded assembly grants refuse.
    pub fn acknowledge(&mut self, request: &TraceLifecycleRequest) -> bool {
        if !Weak::ptr_eq(&self.owner, &request.owner) {
            return false;
        }
        let Some(owner) = self.owner.upgrade() else {
            return false;
        };
        let mut state = owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.topology != self.topology
            || owner.phase() != Phase::Gathering
            || state.generation != request.generation
            || state.admitted != 0
        {
            return false;
        }
        state.acknowledged[self.index].acknowledged = request.generation;
        drop(state);
        owner.wake_pending.store(true, Ordering::Release);
        true
    }
}

impl TraceLifecycleReservation {
    /// Configure parsed operation scalars while retaining the unique reservation.
    /// No trace row or caller source is stored in the coordinator.
    pub fn prepare_disable_all(&self, session_id: u64, mask: u32) -> bool {
        let mut state = self
            .owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.owner.phase() != Phase::Gathering
            || state.generation != self.generation
            || state.process_domain.is_some()
        {
            return false;
        }
        state.process_domain = Some(ProcessDomainSpec {
            session_id,
            mask,
            operation: None,
        });
        true
    }

    /// Lend the issuer's immutable process-domain source to the same control.
    /// The caller retains its strong share until this reservation is revoked.
    pub fn prepare_process_domain(&self, operation: &Arc<TraceLifecycleProcessOperation>) -> bool {
        let mut state = self
            .owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.owner.phase() != Phase::Gathering
            || state.generation != self.generation
            || state.process_domain.is_some()
        {
            return false;
        }
        state.process_domain = Some(ProcessDomainSpec {
            session_id: operation.request.session_id,
            mask: operation.request.flags,
            operation: Some(Arc::downgrade(operation)),
        });
        true
    }

    /// Acquire only after every configured owner paused and prior permits drained.
    /// Pending returns this same unique reservation without changing its request.
    ///
    /// # Errors
    /// Returns the original reservation while owners or admitted producers remain.
    pub fn try_exclusive(self) -> Result<TraceLifecycleExclusive, Self> {
        let ready = {
            let state = self
                .owner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.owner.phase() == Phase::Gathering
                && state.generation == self.generation
                && state.admitted == 0
                && state
                    .acknowledged
                    .iter()
                    .all(|slot| slot.acknowledged == self.generation)
            {
                self.owner
                    .phase
                    .store(Phase::Exclusive as u8, Ordering::Release);
                true
            } else {
                false
            }
        };
        if ready {
            Ok(TraceLifecycleExclusive { reservation: self })
        } else {
            Err(self)
        }
    }
}

impl TraceLifecycleExclusive {
    /// Borrow parsed scalars from this exact granted operation.
    #[doc(hidden)]
    pub fn disable_all_spec(&self) -> Option<(u64, u32)> {
        let state = self
            .reservation
            .owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.reservation.owner.phase() != Phase::Exclusive
            || state.generation != self.reservation.generation
        {
            return None;
        }
        state
            .process_domain
            .as_ref()
            .map(|spec| (spec.session_id, spec.mask))
    }

    /// Qualify the original issuer purpose without exposing its reservation.
    #[doc(hidden)]
    pub fn matches_request(&self, request: &TraceLifecycleRequest) -> bool {
        request.matches_reservation(&self.reservation)
    }

    /// Observe the completed process domain only. Port and future defaults still
    /// require their canonical visits before the caller can publish an all count.
    pub fn process_visit_count(&self) -> Result<Option<usize>, TraceLifecycleVisitFailure> {
        let state = self
            .reservation
            .owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.reservation.owner.phase() != Phase::Exclusive
            || state.generation != self.reservation.generation
        {
            return Err(TraceLifecycleVisitFailure::Revoked);
        }
        if state.acknowledged.iter().any(|slot| slot.failed) {
            return Err(TraceLifecycleVisitFailure::OwnerService);
        }
        if state.process_domain.is_none()
            || state.acknowledged.iter().any(|slot| {
                slot.process_extent
                    .is_none_or(|extent| slot.next_process != extent)
            })
        {
            return Ok(None);
        }
        state
            .acknowledged
            .iter()
            .try_fold(0usize, |count, slot| {
                count
                    .checked_add(slot.process_count)
                    .ok_or(TraceLifecycleVisitFailure::Exhausted)
            })
            .map(Some)
    }

    /// Serialize one bounded control publication against Immediate takeover.
    /// The closure must allocate no storage, retire no source, acquire no new
    /// lifecycle admission, and invoke no user callback. All such preparation
    /// precedes this loan and all source retirement follows it.
    /// The mutex is lexical and never spans a control ACK, future, or wait.
    pub fn with_current<R>(&self, publish: impl FnOnce() -> R) -> Option<R> {
        let state = self
            .reservation
            .owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.reservation.owner.phase() != Phase::Exclusive
            || state.generation != self.reservation.generation
        {
            return None;
        }
        Some(publish())
    }

    /// Release before any displaced association's finalizer can run.
    pub fn release(self) {
        drop(self);
    }
}

impl TraceLifecyclePermit {
    /// Compare the exact Environment-owned coordinator without granting admission.
    pub fn belongs_to(&self, control: &Arc<TraceLifecycleControl>) -> bool {
        Arc::ptr_eq(&self.owner, control)
    }

    /// Complete a bounded publication already admitted before Gathering.
    /// This lexical loan serializes the final commit against terminal takeover.
    /// The closure may allocate no storage, retire no source, acquire no new
    /// admission, invoke no callback, and wait for no future or control ACK.
    pub fn with_publication<R>(&self, publish: impl FnOnce() -> R) -> Option<R> {
        let _state = self
            .owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(self.owner.phase(), Phase::Open | Phase::Gathering) {
            return None;
        }
        Some(publish())
    }
}

impl Drop for TraceLifecyclePermit {
    fn drop(&mut self) {
        let mut state = self
            .owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.admitted = state
            .admitted
            .checked_sub(1)
            .expect("one permit releases one admission");
        let drained = state.admitted == 0;
        drop(state);
        if drained {
            self.owner.wake_pending.store(true, Ordering::Release);
        }
    }
}

impl Drop for TraceLifecycleReservation {
    fn drop(&mut self) {
        let state = self
            .owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let release = state.generation == self.generation
            && matches!(self.owner.phase(), Phase::Gathering | Phase::Exclusive);
        if release {
            self.owner.phase.store(Phase::Open as u8, Ordering::Release);
        }
        drop(state);
        if release {
            self.owner.wake_pending.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topology_replacement_preserves_admitted_permits_until_drained() {
        let control = Arc::new(TraceLifecycleControl::new(1));
        let boot_permit = control.try_admit().expect("open boot admission");
        let mut owners = control.try_set_owners(4).expect("replacement owner grants");
        let reservation = control
            .try_reserve()
            .unwrap_or_else(|_| panic!("first request"));
        let request = control.request().expect("accepted coordinate");
        for owner in &mut owners {
            assert!(!owner.acknowledge(&request));
        }
        let reservation = match reservation.try_exclusive() {
            Ok(_) => panic!("boot producer still needs accepted progress"),
            Err(reservation) => reservation,
        };
        drop(boot_permit);
        for owner in &mut owners {
            assert!(owner.acknowledge(&request));
        }
        reservation
            .try_exclusive()
            .unwrap_or_else(|_| panic!("boot permit drained and every owner restored"))
            .release();
    }

    #[test]
    fn admission_and_exact_owner_boundaries_precede_exclusion() {
        let control = Arc::new(TraceLifecycleControl::new(2));
        let mut owners = control.try_set_owners(2).expect("actual owner grants");
        assert!(control.request().is_none());
        let prior = control
            .try_admit()
            .unwrap_or_else(|_| panic!("open admission"));
        let reservation = control
            .try_reserve()
            .unwrap_or_else(|_| panic!("first request"));
        assert!(reservation.prepare_disable_all(0, u32::MAX));
        assert!(matches!(
            control.try_admit(),
            Err(TraceLifecycleRefusal::Busy)
        ));
        control.flush_wake_after_restore();
        let request = control
            .request()
            .expect("accepted request survives wake flush");
        assert!(request.matches_reservation(&reservation));
        assert!(!owners[0].acknowledge(&request));
        assert!(!owners[1].acknowledge(&request));
        let reservation = match reservation.try_exclusive() {
            Ok(_) => panic!("existing publication must finish before any owner pauses"),
            Err(reservation) => reservation,
        };
        drop(prior);
        assert!(owners[0].acknowledge(&request));
        let reservation = match reservation.try_exclusive() {
            Ok(_) => panic!("one owner cannot freeze the topology"),
            Err(reservation) => reservation,
        };
        assert!(owners[1].acknowledge(&request));
        let exclusive = reservation
            .try_exclusive()
            .unwrap_or_else(|_| panic!("all owners restored"));
        assert_eq!(exclusive.with_current(|| 42), Some(42));
        assert!(
            exclusive
                .process_visit_count()
                .expect("current operation")
                .is_none()
        );
        let first = owners[0]
            .process_visit(&request, 2)
            .expect("first home extent");
        assert_eq!((first.next, first.extent), (0, 2));
        assert_eq!(
            owners[0]
                .commit_process_visit(&request, 0, 1, || 7)
                .expect("prepared first row"),
            Some(7)
        );
        assert_eq!(
            owners[0]
                .commit_process_visit(&request, 0, 1, || panic!("stale ordinal must not publish"))
                .expect("stale scalar refusal"),
            None::<()>
        );
        assert_eq!(
            owners[0]
                .commit_process_visit(&request, 1, 0, || ())
                .expect("vacant seat"),
            Some(())
        );
        let second = owners[1]
            .process_visit(&request, 0)
            .expect("empty home extent");
        assert_eq!((second.next, second.extent), (0, 0));
        assert_eq!(
            exclusive
                .process_visit_count()
                .expect("all exact homes complete"),
            Some(1)
        );
        exclusive.release();
        assert!(control.request().is_none());
        assert!(control.try_admit().is_ok());
    }

    #[test]
    fn stale_and_foreign_acknowledgements_cannot_grant_a_new_request() {
        let control = Arc::new(TraceLifecycleControl::new(1));
        let other = Arc::new(TraceLifecycleControl::new(1));
        let mut owners = control.try_set_owners(1).expect("actual owner grant");
        let mut foreign_owners = other.try_set_owners(1).expect("foreign owner grant");
        let first = control
            .try_reserve()
            .unwrap_or_else(|_| panic!("first request"));
        let stale = control.request().expect("first coordinate");
        drop(first);
        assert!(control.request().is_none());
        let second = control
            .try_reserve()
            .unwrap_or_else(|_| panic!("second request"));
        assert!(!owners[0].acknowledge(&stale));
        assert!(!foreign_owners[0].acknowledge(&stale));
        let current = control.request().expect("second coordinate");
        assert!(owners[0].acknowledge(&current));
        let exclusive = second
            .try_exclusive()
            .unwrap_or_else(|_| panic!("current owner restored"));
        exclusive.release();
    }

    #[test]
    fn issuer_seat_visit_survives_a_panic_inside_a_publication_closure() {
        let control = Arc::new(TraceLifecycleControl::new(1));
        let mut owners = control.try_set_owners(1).expect("actual owner grant");
        let reservation = control
            .try_reserve()
            .unwrap_or_else(|_| panic!("first request"));
        let request = control.request().expect("accepted coordinate");
        assert!(owners[0].acknowledge(&request));
        let exclusive = reservation
            .try_exclusive()
            .unwrap_or_else(|_| panic!("owner restored"));
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            exclusive.with_current(|| panic!("publication closure bug"))
        }));
        assert!(panicked.is_err());
        // The coordinator state is untouched by the unwind, so the poisoned
        // lock must not turn the next visit into a scheduler-thread panic.
        let _ = owners[0].next_issuer_seat(&request, 1);
        exclusive.release();
    }

    #[test]
    fn immediate_takeover_revokes_exclusive_effects_and_never_reopens() {
        let control = Arc::new(TraceLifecycleControl::new(1));
        let mut owners = control.try_set_owners(1).expect("actual owner grant");
        let reservation = control
            .try_reserve()
            .unwrap_or_else(|_| panic!("first request"));
        assert!(reservation.prepare_disable_all(0, u32::MAX));
        let request = control.request().expect("accepted coordinate");
        assert!(owners[0].acknowledge(&request));
        let exclusive = reservation
            .try_exclusive()
            .unwrap_or_else(|_| panic!("owner restored"));
        assert!(owners[0].process_visit(&request, 1).is_some());
        control.take_over_for_halt();
        assert!(control.request().is_none());
        assert_eq!(
            owners[0]
                .commit_process_visit(&request, 0, 1, || panic!("revoked row must not publish"))
                .expect("revoked scalar refusal"),
            None::<()>
        );
        assert_eq!(
            exclusive.with_current(|| panic!("revoked control cannot publish")),
            None::<()>
        );
        exclusive.release();
        assert!(matches!(
            control.try_admit(),
            Err(TraceLifecycleRefusal::Terminal)
        ));
        assert!(matches!(
            control.try_reserve(),
            Err(TraceLifecycleRefusal::Terminal)
        ));
    }
}

#[cfg(all(test, not(loom)))]
#[path = "trace_lifecycle_behaviour.rs"]
mod behaviour;

#[cfg(all(test, target_os = "linux", not(loom)))]
#[path = "trace_lifecycle_perf.rs"]
mod perf;
