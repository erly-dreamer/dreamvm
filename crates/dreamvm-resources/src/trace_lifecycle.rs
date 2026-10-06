//! Reversible lifecycle admission for one exact VM-wide trace control.
//!
//! Environment owns this coordinator. It carries no PID, port, trace row,
//! process word, callback, or alternate membership authority. Runtime owners
//! must join the admission and boundary protocol before enabling the consumer.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Open,
    Gathering,
    Exclusive,
    Terminal,
}

struct State {
    phase: Phase,
    generation: u64,
    admitted: usize,
    acknowledged: Vec<u64>,
    topology: u64,
}

/// The same per-VM coordinator borrowed by lifecycle publication owners.
#[doc(hidden)]
pub struct TraceLifecycleControl {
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
    /// Construct at VM assembly with the actual total scheduler topology.
    ///
    /// # Panics
    /// Panics for an empty topology, which cannot describe a live VM.
    pub fn new(owners: usize) -> Self {
        assert_ne!(owners, 0, "trace exclusion needs an actual runtime owner");
        Self {
            state: Mutex::new(State {
                phase: Phase::Open,
                generation: 0,
                admitted: 0,
                acknowledged: vec![0; owners],
                topology: 0,
            }),
            changed: tokio::sync::Notify::new(),
            wake_pending: AtomicBool::new(false),
        }
    }

    /// Replace the assembly-time topology before any control is accepted.
    /// Existing boot producers must have restored their lexical permits.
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
        acknowledged.resize(owners, 0);
        let mut grants = Vec::new();
        grants.try_reserve_exact(owners)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            state.phase,
            Phase::Open,
            "topology changes only during assembly"
        );
        assert_eq!(
            state.generation, 0,
            "an accepted control freezes its topology"
        );
        assert_eq!(state.admitted, 0, "assembly restores every producer permit");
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
        match state.phase {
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
        match state.phase {
            Phase::Open => {}
            Phase::Gathering | Phase::Exclusive => return Err(TraceLifecycleRefusal::Busy),
            Phase::Terminal => return Err(TraceLifecycleRefusal::Terminal),
        }
        let generation = state
            .generation
            .checked_add(1)
            .ok_or(TraceLifecycleRefusal::Exhausted)?;
        state.generation = generation;
        state.phase = Phase::Gathering;
        drop(state);
        self.wake_pending.store(true, Ordering::Release);
        Ok(TraceLifecycleReservation {
            owner: Arc::clone(self),
            generation,
        })
    }

    /// Observe the exact pause request at an owner control boundary.
    /// This coordinate authorizes neither lifecycle publication nor trace mutation.
    pub fn request(self: &Arc<Self>) -> Option<TraceLifecycleRequest> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        matches!(state.phase, Phase::Gathering | Phase::Exclusive).then(|| TraceLifecycleRequest {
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
        if self.wake_pending.swap(false, Ordering::AcqRel) {
            self.changed.notify_waiters();
        }
    }

    /// Immediate shutdown supersedes reversible admission without waiting for it.
    /// The existing VM shutdown consumer still owns domain sealing and cleanup.
    pub fn take_over_for_halt(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .phase = Phase::Terminal;
        self.wake_pending.store(true, Ordering::Release);
    }
}

impl TraceLifecycleRequest {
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
            && state.phase == Phase::Gathering
            && state.admitted != 0
    }
}

impl TraceLifecycleOwnerGrant {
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
            || state.phase != Phase::Gathering
            || state.generation != request.generation
            || state.admitted != 0
        {
            return false;
        }
        state.acknowledged[self.index] = request.generation;
        drop(state);
        owner.wake_pending.store(true, Ordering::Release);
        true
    }
}

impl TraceLifecycleReservation {
    /// Acquire only after every configured owner paused and prior permits drained.
    /// Pending returns this same unique reservation without changing its request.
    ///
    /// # Errors
    /// Returns the original reservation while owners or admitted producers remain.
    pub fn try_exclusive(self) -> Result<TraceLifecycleExclusive, Self> {
        let ready = {
            let mut state = self
                .owner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.phase == Phase::Gathering
                && state.generation == self.generation
                && state.admitted == 0
                && state
                    .acknowledged
                    .iter()
                    .all(|generation| *generation == self.generation)
            {
                state.phase = Phase::Exclusive;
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
        if state.phase != Phase::Exclusive || state.generation != self.reservation.generation {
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
        let state = self
            .owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(state.phase, Phase::Open | Phase::Gathering) {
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
        let mut state = self
            .owner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let release = state.generation == self.generation
            && matches!(state.phase, Phase::Gathering | Phase::Exclusive);
        if release {
            state.phase = Phase::Open;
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
    fn admission_and_exact_owner_boundaries_precede_exclusion() {
        let control = Arc::new(TraceLifecycleControl::new(2));
        let mut owners = control.try_set_owners(2).expect("actual owner grants");
        let prior = control
            .try_admit()
            .unwrap_or_else(|_| panic!("open admission"));
        let reservation = control
            .try_reserve()
            .unwrap_or_else(|_| panic!("first request"));
        assert!(matches!(
            control.try_admit(),
            Err(TraceLifecycleRefusal::Busy)
        ));
        let request = control.request().expect("accepted request");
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
        exclusive.release();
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
    fn immediate_takeover_revokes_exclusive_effects_and_never_reopens() {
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
        control.take_over_for_halt();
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
