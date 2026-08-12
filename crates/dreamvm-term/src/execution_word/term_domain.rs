//! VM-lifetime coordination for cold term publication.
//!
//! This module owns no process lookup, process storage, RegionSet, attachment
//! slot, root, or projection authority. Its shared state is coordination
//! metadata only: publication phase, exact lease accounting, guard accounting
//! that degrades sticky to inconclusive on impossible telemetry state or a
//! poisoned control lock, two nonwrapping clocks, and a one-way admission seal
//! used during cold teardown.
//! The private target marker is owned by the term-only `RegionSetOwner` core;
//! this module itself provides no process storage or production publication
//! target.

use core::marker::PhantomData;
use std::fmt;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};

use crate::VmIdentityDomain;

/// Publication state of one VM term domain.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermPublicationPhase {
    /// Scheduler leases and publication guards may still be admitted.
    Open,
    /// New admission is closed while scheduler-owned term storage drains.
    Closing,
    /// The final scheduler lease has retired and publication cannot reopen.
    Terminal,
}

/// Whether cold publication-guard accounting can support exact claims.
///
/// `Inconclusive` is sticky. Functional publication authority does not depend
/// on telemetry precision, so impossible accounting state or mutex poison
/// never unwinds a completed publication.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermGuardAccountingPrecision {
    /// Every admitted and released guard transition remains exactly counted.
    Exact,
    /// An underflow, overflow, corrupt state, or poisoned lock was observed.
    Inconclusive,
}

/// Why a scheduler term lease could not be admitted.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchedulerTermLeaseRejection {
    /// Explicit close has stopped new scheduler admission.
    Closing,
    /// The final scheduler lease already terminalized the domain.
    Terminal,
    /// Exact lease accounting cannot represent another live lease.
    AccountingExhausted,
}

impl fmt::Display for SchedulerTermLeaseRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Closing => "term-domain scheduler admission is closing",
            Self::Terminal => "term-domain scheduler admission is terminal",
            Self::AccountingExhausted => "term-domain scheduler lease accounting is exhausted",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for SchedulerTermLeaseRejection {}

/// Why one of the term-domain clocks could not issue a new value.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermDomainClockRejection {
    /// Explicit close has stopped new owner and scope admission.
    Closing,
    /// The final scheduler lease already terminalized the domain.
    Terminal,
    /// VM identity terminalized before its claimed term domain.
    VmIdentityTerminal,
    /// A target marker was presented to another term domain.
    DomainMismatch,
    /// The RegionSet-owner generation clock reached `u64::MAX`.
    RegionOwnerGenerationExhausted,
    /// The term-scope epoch clock reached `u64::MAX`.
    TermScopeEpochExhausted,
}

impl fmt::Display for TermDomainClockRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Closing => "term-domain generation admission is closing",
            Self::Terminal => "term-domain generation admission is terminal",
            Self::VmIdentityTerminal => "the VM identity domain is terminal",
            Self::DomainMismatch => "publication target belongs to another term domain",
            Self::RegionOwnerGenerationExhausted => "RegionSet-owner generation space is exhausted",
            Self::TermScopeEpochExhausted => "term-scope epoch space is exhausted",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for TermDomainClockRejection {}

/// Why a cold publication guard could not be admitted.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermPublicationGuardRejection {
    /// Explicit close has stopped new publication.
    Closing,
    /// The final scheduler lease already terminalized the domain.
    Terminal,
    /// The VM identity terminalized before its term domain.
    VmIdentityTerminal,
    /// The exclusive target witness belongs to another term domain.
    DomainMismatch,
    /// The witnessed owner generation is not the admitted generation.
    OwnerGenerationMismatch,
    /// The witnessed scope epoch is not the admitted epoch.
    ScopeEpochMismatch,
    /// Exact guard accounting cannot represent another live guard.
    AccountingExhausted,
}

impl fmt::Display for TermPublicationGuardRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Closing => "term publication is closing",
            Self::Terminal => "term publication is terminal",
            Self::VmIdentityTerminal => "the VM identity domain is terminal",
            Self::DomainMismatch => "publication target belongs to another term domain",
            Self::OwnerGenerationMismatch => "publication target owner generation is stale",
            Self::ScopeEpochMismatch => "publication target scope epoch is stale",
            Self::AccountingExhausted => "term publication guard accounting is exhausted",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for TermPublicationGuardRejection {}

/// Nonzero identity of one private `RegionSetOwner` lifetime.
///
/// This clock is distinct from [`TermScopeEpoch`] and from every attachment
/// slot generation. Exhaustion never wraps into an earlier owner identity.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegionOwnerGeneration(NonZeroU64);

impl RegionOwnerGeneration {
    /// Return the exact nonzero generation.
    #[must_use]
    pub const fn get(self) -> NonZeroU64 {
        self.0
    }
}

/// Nonzero identity of one projection, collection, or publication scope.
///
/// This clock is distinct from [`RegionOwnerGeneration`] and from every
/// attachment slot generation. Exhaustion refuses a new scope rather than
/// wrapping into stale authority.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TermScopeEpoch(NonZeroU64);

impl TermScopeEpoch {
    /// Return the exact nonzero epoch.
    #[must_use]
    pub const fn get(self) -> NonZeroU64 {
        self.0
    }
}

/// Exact cold-path lifecycle accounting for one VM term domain.
///
/// A snapshot is mutually consistent because all fields share one cold
/// control lock. Therefore `leases_acquired = leases_released + active_leases`
/// always holds. Guard conservation is exact only while
/// [`TermDomainLifecycleSnapshot::has_exact_guard_accounting`] returns true.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TermDomainLifecycleSnapshot {
    /// Current publication phase.
    pub phase: TermPublicationPhase,
    /// Scheduler leases admitted during this domain lifetime.
    pub leases_acquired: u64,
    /// Scheduler leases released during this domain lifetime.
    pub leases_released: u64,
    /// Scheduler leases currently retaining term storage.
    pub active_leases: u64,
    /// Cold publication guards admitted during this domain lifetime.
    pub guards_admitted: u64,
    /// Cold publication guards released during this domain lifetime.
    pub guards_released: u64,
    /// Cold publication guards currently spanning publication.
    pub active_guards: u64,
    /// Guard admissions rejected before publication.
    pub guard_rejections: u64,
    /// Sticky precision state for all guard telemetry fields.
    pub guard_accounting_precision: TermGuardAccountingPrecision,
    /// RegionSet-owner generations issued by the distinct owner clock.
    pub region_owner_generations_issued: u64,
    /// Term-scope epochs issued by the distinct scope clock.
    pub term_scope_epochs_issued: u64,
    /// Open-to-closing transitions. This is at most one.
    pub close_transitions: u64,
    /// Exactly-once final terminal transitions. This is at most one.
    pub terminalizations: u64,
}

impl TermDomainLifecycleSnapshot {
    /// Whether the guard counters support an exact conservation claim.
    ///
    /// Raw guard counters remain best-effort observations after this returns
    /// false and must not be used to assert conservation.
    #[must_use]
    pub const fn has_exact_guard_accounting(self) -> bool {
        if !matches!(
            self.guard_accounting_precision,
            TermGuardAccountingPrecision::Exact
        ) {
            return false;
        }
        match self.guards_released.checked_add(self.active_guards) {
            Some(observed) => observed == self.guards_admitted,
            None => false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum NonwrappingClock {
    Next(NonZeroU64),
    Exhausted,
}

impl NonwrappingClock {
    const fn new() -> Self {
        Self::Next(NonZeroU64::MIN)
    }

    #[cfg(test)]
    const fn starting_at(next: NonZeroU64) -> Self {
        Self::Next(next)
    }

    fn issue(&mut self) -> Option<NonZeroU64> {
        let Self::Next(current) = *self else {
            return None;
        };
        *self = current
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .map(Self::Next)
            .unwrap_or(Self::Exhausted);
        Some(current)
    }
}

struct TermDomainControl {
    phase: TermPublicationPhase,
    active_leases: u64,
    active_guards: u64,
    leases_acquired: u64,
    leases_released: u64,
    guards_admitted: u64,
    guards_released: u64,
    guard_rejections: u64,
    guard_accounting_precision: TermGuardAccountingPrecision,
    region_owner_generations_issued: u64,
    term_scope_epochs_issued: u64,
    close_transitions: u64,
    terminalizations: u64,
    region_owner_generation: NonwrappingClock,
    term_scope_epoch: NonwrappingClock,
}

impl TermDomainControl {
    fn new() -> Self {
        Self {
            phase: TermPublicationPhase::Open,
            active_leases: 1,
            active_guards: 0,
            leases_acquired: 1,
            leases_released: 0,
            guards_admitted: 0,
            guards_released: 0,
            guard_rejections: 0,
            guard_accounting_precision: TermGuardAccountingPrecision::Exact,
            region_owner_generations_issued: 0,
            term_scope_epochs_issued: 0,
            close_transitions: 0,
            terminalizations: 0,
            region_owner_generation: NonwrappingClock::new(),
            term_scope_epoch: NonwrappingClock::new(),
        }
    }

    fn snapshot(&self) -> TermDomainLifecycleSnapshot {
        TermDomainLifecycleSnapshot {
            phase: self.phase,
            leases_acquired: self.leases_acquired,
            leases_released: self.leases_released,
            active_leases: self.active_leases,
            guards_admitted: self.guards_admitted,
            guards_released: self.guards_released,
            active_guards: self.active_guards,
            guard_rejections: self.guard_rejections,
            guard_accounting_precision: self.guard_accounting_precision,
            region_owner_generations_issued: self.region_owner_generations_issued,
            term_scope_epochs_issued: self.term_scope_epochs_issued,
            close_transitions: self.close_transitions,
            terminalizations: self.terminalizations,
        }
    }

    fn mark_guard_accounting_inconclusive(&mut self) {
        self.guard_accounting_precision = TermGuardAccountingPrecision::Inconclusive;
    }

    fn reject_guard(
        &mut self,
        rejection: TermPublicationGuardRejection,
    ) -> TermPublicationGuardRejection {
        if let Some(rejections) = self.guard_rejections.checked_add(1) {
            self.guard_rejections = rejections;
        } else {
            self.mark_guard_accounting_inconclusive();
        }
        rejection
    }

    fn release_guard(&mut self) {
        let active_guards = self.active_guards.checked_sub(1);
        let guards_released = self.guards_released.checked_add(1);
        match (active_guards, guards_released) {
            (Some(active_guards), Some(guards_released)) => {
                self.active_guards = active_guards;
                self.guards_released = guards_released;
            }
            (active_guards, guards_released) => {
                self.mark_guard_accounting_inconclusive();
                if let Some(active_guards) = active_guards {
                    self.active_guards = active_guards;
                }
                if let Some(guards_released) = guards_released {
                    self.guards_released = guards_released;
                }
            }
        }
        if self.guards_released.checked_add(self.active_guards) != Some(self.guards_admitted) {
            self.mark_guard_accounting_inconclusive();
        }
    }

    fn begin_close(&mut self) {
        if self.phase == TermPublicationPhase::Open {
            self.phase = TermPublicationPhase::Closing;
            self.close_transitions = self
                .close_transitions
                .checked_add(1)
                .expect("term-domain close accounting exhausted");
        }
    }

    fn terminalize_once(&mut self) {
        if self.phase == TermPublicationPhase::Terminal {
            return;
        }
        assert_eq!(
            self.active_leases, 0,
            "term domain can terminalize only after its final scheduler lease"
        );
        if self.active_guards != 0 {
            self.active_guards = 0;
            self.mark_guard_accounting_inconclusive();
        }
        self.begin_close();
        self.phase = TermPublicationPhase::Terminal;
        self.terminalizations = self
            .terminalizations
            .checked_add(1)
            .expect("term-domain terminalization accounting exhausted");
    }
}

struct TermDomainState {
    vm: VmIdentityDomain,
    control: Mutex<TermDomainControl>,
}

impl TermDomainState {
    fn lock_control(&self) -> std::sync::MutexGuard<'_, TermDomainControl> {
        match self.control.lock() {
            Ok(control) => control,
            Err(poisoned) => {
                // An unwind crossed a locked transition. Even coherent values
                // can no longer support an exact accounting claim.
                let mut control = poisoned.into_inner();
                control.mark_guard_accounting_inconclusive();
                control
            }
        }
    }

    fn acquire_scheduler_lease(
        self: &Arc<Self>,
    ) -> Result<SchedulerTermLease, SchedulerTermLeaseRejection> {
        let mut control = self.lock_control();
        match control.phase {
            TermPublicationPhase::Open => {}
            TermPublicationPhase::Closing => return Err(SchedulerTermLeaseRejection::Closing),
            TermPublicationPhase::Terminal => return Err(SchedulerTermLeaseRejection::Terminal),
        }
        let Some(active_leases) = control.active_leases.checked_add(1) else {
            return Err(SchedulerTermLeaseRejection::AccountingExhausted);
        };
        let Some(leases_acquired) = control.leases_acquired.checked_add(1) else {
            return Err(SchedulerTermLeaseRejection::AccountingExhausted);
        };
        control.active_leases = active_leases;
        control.leases_acquired = leases_acquired;
        Ok(SchedulerTermLease {
            state: Arc::clone(self),
            _not_sync: PhantomData,
        })
    }

    fn begin_close(&self) {
        let mut control = self.lock_control();
        control.begin_close();
    }

    fn snapshot(&self) -> TermDomainLifecycleSnapshot {
        self.lock_control().snapshot()
    }
}

/// Unique VM-lifetime owner of one term publication domain.
///
/// The existing VM identity runtime-owner group can claim this authority once.
/// That claim atomically returns the first scheduler lease, so an open domain
/// never exists without a lease. The owner is deliberately not cloneable.
/// Calling [`Self::begin_close`] is idempotent and nonblocking: it seals new
/// lease and guard admission immediately. Existing guards borrow leases, so
/// safe Rust cannot release the final lease until every guard is gone. The
/// final lease terminalizes exactly once. Dropping the owner only applies the
/// same nonblocking seal.
#[doc(hidden)]
#[must_use = "dropping the term-domain owner closes publication admission"]
pub struct TermDomainOwner {
    state: Arc<TermDomainState>,
}

impl TermDomainOwner {
    pub(crate) fn from_runtime_claim(vm: VmIdentityDomain) -> (Self, SchedulerTermLease) {
        debug_assert!(
            vm.accepts_fragment_publication(),
            "a live runtime owner keeps VM identity nonterminal"
        );
        Self::with_control(vm, TermDomainControl::new())
    }

    fn with_control(
        vm: VmIdentityDomain,
        control: TermDomainControl,
    ) -> (Self, SchedulerTermLease) {
        let state = Arc::new(TermDomainState {
            vm,
            control: Mutex::new(control),
        });
        let lease = SchedulerTermLease {
            state: Arc::clone(&state),
            _not_sync: PhantomData,
        };
        (Self { state }, lease)
    }

    /// Admit one additional scheduler while publication remains open.
    ///
    /// # Errors
    ///
    /// Rejects admission after explicit close, final-lease terminalization,
    /// or exact accounting exhaustion.
    pub fn acquire_scheduler_lease(
        &self,
    ) -> Result<SchedulerTermLease, SchedulerTermLeaseRejection> {
        self.state.acquire_scheduler_lease()
    }

    /// Seal new publication admission without blocking.
    ///
    /// This operation is idempotent. Existing guards keep their borrowed
    /// leases alive. Each scheduler drains and drops its own term storage,
    /// then releases its lease; the final lease performs terminalization.
    pub fn begin_close(&self) {
        self.state.begin_close();
    }

    /// Snapshot mutually consistent cold lifecycle accounting.
    #[must_use]
    pub fn lifecycle_snapshot(&self) -> TermDomainLifecycleSnapshot {
        self.state.snapshot()
    }
}

impl Drop for TermDomainOwner {
    fn drop(&mut self) {
        self.begin_close();
    }
}

impl fmt::Debug for TermDomainOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("TermDomainOwner(..)")
    }
}

/// Non-cloneable lease retaining one scheduler's term-storage lifetime.
///
/// A lease is movable to its scheduler thread but is not shareable. A cold
/// publication guard borrows it, so safe Rust cannot release the final lease
/// while a guard remains admitted.
#[doc(hidden)]
#[must_use = "the scheduler lease must outlive all scheduler-owned term storage"]
pub struct SchedulerTermLease {
    state: Arc<TermDomainState>,
    _not_sync: PhantomData<std::cell::Cell<()>>,
}

impl SchedulerTermLease {
    #[cfg(test)]
    pub(super) fn domain_weak_count(&self) -> usize {
        Arc::weak_count(&self.state)
    }

    fn validate_fragment_heap_copy_open(&self) -> Result<(), TermDomainClockRejection> {
        let control = self.state.lock_control();
        match control.phase {
            TermPublicationPhase::Open => {}
            TermPublicationPhase::Closing => return Err(TermDomainClockRejection::Closing),
            TermPublicationPhase::Terminal => return Err(TermDomainClockRejection::Terminal),
        }
        if !self.state.vm.accepts_fragment_publication() {
            return Err(TermDomainClockRejection::VmIdentityTerminal);
        }
        Ok(())
    }

    /// Snapshot mutually consistent cold lifecycle accounting.
    #[must_use]
    pub fn lifecycle_snapshot(&self) -> TermDomainLifecycleSnapshot {
        self.state.snapshot()
    }

    /// Whether this scheduler lease belongs to the exact VM semantic domain.
    ///
    /// This is a nonowning comparison used by private term-storage builders;
    /// it neither clones the VM capability nor creates publication authority.
    pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.state.vm.same_vm(vm)
    }

    #[cfg(test)]
    fn set_unissued_clock_starts(
        &self,
        region_owner_generation: NonZeroU64,
        term_scope_epoch: NonZeroU64,
    ) {
        let mut control = self.state.lock_control();
        assert_eq!(control.region_owner_generations_issued, 0);
        assert_eq!(control.term_scope_epochs_issued, 0);
        control.region_owner_generation = NonwrappingClock::starting_at(region_owner_generation);
        control.term_scope_epoch = NonwrappingClock::starting_at(term_scope_epoch);
    }

    #[allow(
        dead_code,
        reason = "the private RegionSet path is not embedded in production storage"
    )]
    pub(super) fn mint_publication_target_marker(
        &self,
    ) -> Result<PublicationTargetMarker, TermDomainClockRejection> {
        let mut control = self.state.lock_control();
        match control.phase {
            TermPublicationPhase::Open => {}
            TermPublicationPhase::Closing => return Err(TermDomainClockRejection::Closing),
            TermPublicationPhase::Terminal => return Err(TermDomainClockRejection::Terminal),
        }
        if !self.state.vm.accepts_fragment_publication() {
            return Err(TermDomainClockRejection::VmIdentityTerminal);
        }

        let Some(region_issued) = control.region_owner_generations_issued.checked_add(1) else {
            return Err(TermDomainClockRejection::RegionOwnerGenerationExhausted);
        };
        let Some(scope_issued) = control.term_scope_epochs_issued.checked_add(1) else {
            return Err(TermDomainClockRejection::TermScopeEpochExhausted);
        };
        let mut region_clock = control.region_owner_generation;
        let generation = region_clock
            .issue()
            .ok_or(TermDomainClockRejection::RegionOwnerGenerationExhausted)?;
        let mut scope_clock = control.term_scope_epoch;
        let epoch = scope_clock
            .issue()
            .ok_or(TermDomainClockRejection::TermScopeEpochExhausted)?;

        control.region_owner_generation = region_clock;
        control.term_scope_epoch = scope_clock;
        control.region_owner_generations_issued = region_issued;
        control.term_scope_epochs_issued = scope_issued;
        Ok(PublicationTargetMarker {
            domain: Arc::downgrade(&self.state),
            generation: RegionOwnerGeneration(generation),
            epoch: TermScopeEpoch(epoch),
            _not_sync: PhantomData,
        })
    }

    #[allow(
        dead_code,
        reason = "the guarded consumer remains private and outside production storage"
    )]
    pub(super) fn admit_publication<'lease, 'target>(
        &'lease self,
        target: &'target mut ExclusivePublicationTargetWitness<'_>,
        claim: &PublicationTargetClaim,
    ) -> Result<TermPublicationGuard<'lease, 'target>, TermPublicationGuardRejection> {
        let mut control = self.state.lock_control();
        match control.phase {
            TermPublicationPhase::Open => {}
            TermPublicationPhase::Closing => {
                return Err(control.reject_guard(TermPublicationGuardRejection::Closing));
            }
            TermPublicationPhase::Terminal => {
                return Err(control.reject_guard(TermPublicationGuardRejection::Terminal));
            }
        }
        if !self.state.vm.accepts_fragment_publication() {
            return Err(control.reject_guard(TermPublicationGuardRejection::VmIdentityTerminal));
        }
        let own_domain = Arc::downgrade(&self.state);
        if !Weak::ptr_eq(&own_domain, &target.domain) {
            return Err(control.reject_guard(TermPublicationGuardRejection::DomainMismatch));
        }
        if !Weak::ptr_eq(&claim.domain, &target.domain) {
            return Err(control.reject_guard(TermPublicationGuardRejection::DomainMismatch));
        }
        if target.generation != claim.generation {
            return Err(
                control.reject_guard(TermPublicationGuardRejection::OwnerGenerationMismatch)
            );
        }
        if target.epoch != claim.epoch {
            return Err(control.reject_guard(TermPublicationGuardRejection::ScopeEpochMismatch));
        }
        let Some(active_guards) = control.active_guards.checked_add(1) else {
            return Err(control.reject_guard(TermPublicationGuardRejection::AccountingExhausted));
        };
        let Some(guards_admitted) = control.guards_admitted.checked_add(1) else {
            return Err(control.reject_guard(TermPublicationGuardRejection::AccountingExhausted));
        };
        control.active_guards = active_guards;
        control.guards_admitted = guards_admitted;
        drop(control);
        Ok(TermPublicationGuard {
            lease: self,
            _target: PhantomData,
            _thread_bound: PhantomData,
        })
    }
}

impl Drop for SchedulerTermLease {
    fn drop(&mut self) {
        let mut control = self.state.lock_control();
        control.active_leases = control
            .active_leases
            .checked_sub(1)
            .expect("scheduler term lease accounting underflow");
        control.leases_released = control
            .leases_released
            .checked_add(1)
            .expect("scheduler term lease release accounting exhausted");
        if control.active_leases == 0 {
            control.terminalize_once();
        }
    }
}

impl fmt::Debug for SchedulerTermLease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SchedulerTermLease(..)")
    }
}

/// Cold guard spanning exact target admission through future slot publication.
///
/// The guard borrows both one scheduler lease and one exclusive publication
/// target witness. Its private `Rc` marker makes it `!Send + !Sync`, and the
/// two lifetimes prevent either authority from retiring first. Dropping the
/// guard performs exact release accounting in normal state and never unwinds
/// on impossible telemetry state or mutex poison; precision instead becomes
/// sticky inconclusive. Closing never waits: this borrow itself prevents
/// final-lease retirement until the guard leaves. This slice grants no
/// operation by itself. The private RegionSet transaction consumes it as
/// admission evidence before publishing storage and minting authority.
#[doc(hidden)]
#[must_use = "dropping the publication guard ends its admitted interval"]
pub struct TermPublicationGuard<'lease, 'target> {
    lease: &'lease SchedulerTermLease,
    _target: PhantomData<&'target mut ()>,
    _thread_bound: PhantomData<Rc<()>>,
}

impl Drop for TermPublicationGuard<'_, '_> {
    fn drop(&mut self) {
        let mut control = self.lease.state.lock_control();
        control.release_guard();
    }
}

#[cfg(test)]
impl TermPublicationGuard<'_, '_> {
    pub(super) fn corrupt_release_accounting_for_test(&self) {
        let mut control = self.lease.state.lock_control();
        control.active_guards = 0;
        control.guards_released = u64::MAX;
    }

    pub(super) fn poison_control_for_test(&self) {
        let state = &self.lease.state;
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _control = state.lock_control();
            panic!("injected term-domain control poison");
        }));
    }
}

impl fmt::Debug for TermPublicationGuard<'_, '_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("TermPublicationGuard(..)")
    }
}

/// Non-authoritative publication identity captured before guarded admission.
///
/// Only a target-owned marker can create this value. It has no constructor
/// accepting caller-provided identity fields.
#[allow(
    dead_code,
    reason = "slice 3 proves target-owned claims before a guarded candidate consumer exists"
)]
#[derive(Clone)]
pub(super) struct PublicationTargetClaim {
    vm: VmIdentityDomain,
    domain: Weak<TermDomainState>,
    generation: RegionOwnerGeneration,
    epoch: TermScopeEpoch,
}

impl PublicationTargetClaim {
    pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.vm.same_vm(vm)
    }

    pub(super) fn same_target(&self, other: &Self) -> bool {
        self.vm.same_vm(&other.vm)
            && Weak::ptr_eq(&self.domain, &other.domain)
            && self.generation == other.generation
            && self.epoch == other.epoch
    }

    pub(super) const fn generation(&self) -> RegionOwnerGeneration {
        self.generation
    }

    pub(super) const fn epoch(&self) -> TermScopeEpoch {
        self.epoch
    }

    pub(super) fn nonowning_receipt(&self) -> PublicationTargetReceipt {
        PublicationTargetReceipt {
            domain: self.domain.clone(),
            generation: self.generation,
            epoch: self.epoch,
        }
    }
}

/// Nonowning identity stamp for one target receipt or root scan.
///
/// The weak domain stamp keeps neither the term domain nor its RegionSet
/// owner alive. Comparing it requires no upgrade or reference-count update.
#[derive(Clone)]
pub(super) struct PublicationTargetReceipt {
    domain: Weak<TermDomainState>,
    generation: RegionOwnerGeneration,
    epoch: TermScopeEpoch,
}

impl PublicationTargetReceipt {
    pub(super) const fn generation(&self) -> RegionOwnerGeneration {
        self.generation
    }

    pub(super) const fn epoch(&self) -> TermScopeEpoch {
        self.epoch
    }

    #[cfg(test)]
    pub(super) fn domain_strong_count(&self) -> usize {
        self.domain.strong_count()
    }

    #[cfg(test)]
    pub(super) fn domain_is_live(&self) -> bool {
        self.domain.upgrade().is_some()
    }
}

/// Identity field owned by the private term-only `RegionSetOwner` core.
///
/// The term domain mints the marker with its exact weak identity and distinct
/// nonwrapping owner and scope values. Borrowing the marker mutably creates the
/// only target witness accepted by a publication guard. The marker is
/// coordination metadata, not itself a production publication target.
#[allow(
    dead_code,
    reason = "the private RegionSet path is not embedded in production storage"
)]
pub(super) struct PublicationTargetMarker {
    domain: Weak<TermDomainState>,
    generation: RegionOwnerGeneration,
    epoch: TermScopeEpoch,
    _not_sync: PhantomData<std::cell::Cell<()>>,
}

/// Move-only, thread-bound identity of one exact B5 heap-copy destination.
///
/// This stamp grants no allocation, root, or publication authority. It binds
/// a private Fragment transfer to the live term domain, VM, owner generation,
/// and scope epoch that must still be present when the stopped copy begins.
pub(super) struct FragmentHeapCopyDestination {
    domain: Weak<TermDomainState>,
    vm: VmIdentityDomain,
    generation: RegionOwnerGeneration,
    epoch: TermScopeEpoch,
    _thread_bound: PhantomData<Rc<()>>,
}

/// Move-only destination binding carried by the VM-local Fragment transfer.
pub(super) struct FragmentHeapCopyBinding {
    domain: Weak<TermDomainState>,
    vm: VmIdentityDomain,
    generation: RegionOwnerGeneration,
    epoch: TermScopeEpoch,
}

/// Why the private heap-copy binding no longer names the exact live target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FragmentHeapCopyBindingRejection {
    DomainMismatch,
    VmMismatch,
    OwnerGenerationMismatch,
    ScopeEpochMismatch,
    Closing,
    Terminal,
    VmTerminal,
    OwnerGenerationExhausted,
    ScopeEpochExhausted,
}

impl FragmentHeapCopyBinding {
    pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.vm.same_vm(vm)
    }
}

impl FragmentHeapCopyDestination {
    pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.vm.same_vm(vm)
    }

    pub(super) fn validate_binding(
        &self,
        binding: &FragmentHeapCopyBinding,
    ) -> Result<(), FragmentHeapCopyBindingRejection> {
        if !Weak::ptr_eq(&self.domain, &binding.domain) {
            return Err(FragmentHeapCopyBindingRejection::DomainMismatch);
        }
        if !self.vm.same_vm(&binding.vm) {
            return Err(FragmentHeapCopyBindingRejection::VmMismatch);
        }
        if self.generation != binding.generation {
            return Err(FragmentHeapCopyBindingRejection::OwnerGenerationMismatch);
        }
        if self.epoch != binding.epoch {
            return Err(FragmentHeapCopyBindingRejection::ScopeEpochMismatch);
        }
        Ok(())
    }
}

#[allow(
    dead_code,
    reason = "the private RegionSet path is not embedded in production storage"
)]
impl PublicationTargetMarker {
    pub(super) fn fragment_heap_copy_binding(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<FragmentHeapCopyBinding, TermDomainClockRejection> {
        let destination = self.fragment_heap_copy_destination(lease)?;
        Ok(FragmentHeapCopyBinding {
            domain: destination.domain,
            vm: destination.vm,
            generation: destination.generation,
            epoch: destination.epoch,
        })
    }

    pub(super) fn fragment_heap_copy_destination(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<FragmentHeapCopyDestination, TermDomainClockRejection> {
        let own_domain = Arc::downgrade(&lease.state);
        if !Weak::ptr_eq(&self.domain, &own_domain) {
            return Err(TermDomainClockRejection::DomainMismatch);
        }
        lease.validate_fragment_heap_copy_open()?;
        Ok(FragmentHeapCopyDestination {
            domain: self.domain.clone(),
            vm: lease.state.vm.clone(),
            generation: self.generation,
            epoch: self.epoch,
            _thread_bound: PhantomData,
        })
    }

    pub(super) fn validate_fragment_heap_copy_destination(
        &self,
        destination: &FragmentHeapCopyDestination,
        lease: &SchedulerTermLease,
    ) -> Result<(), FragmentHeapCopyBindingRejection> {
        let current = self
            .fragment_heap_copy_destination(lease)
            .map_err(|rejection| match rejection {
                TermDomainClockRejection::Closing => FragmentHeapCopyBindingRejection::Closing,
                TermDomainClockRejection::Terminal => FragmentHeapCopyBindingRejection::Terminal,
                TermDomainClockRejection::VmIdentityTerminal => {
                    FragmentHeapCopyBindingRejection::VmTerminal
                }
                TermDomainClockRejection::DomainMismatch => {
                    FragmentHeapCopyBindingRejection::DomainMismatch
                }
                TermDomainClockRejection::RegionOwnerGenerationExhausted => {
                    FragmentHeapCopyBindingRejection::OwnerGenerationExhausted
                }
                TermDomainClockRejection::TermScopeEpochExhausted => {
                    FragmentHeapCopyBindingRejection::ScopeEpochExhausted
                }
            })?;
        if !Weak::ptr_eq(&self.domain, &destination.domain) {
            return Err(FragmentHeapCopyBindingRejection::DomainMismatch);
        }
        if !current.vm.same_vm(&destination.vm) {
            return Err(FragmentHeapCopyBindingRejection::VmMismatch);
        }
        if current.generation != destination.generation {
            return Err(FragmentHeapCopyBindingRejection::OwnerGenerationMismatch);
        }
        if current.epoch != destination.epoch {
            return Err(FragmentHeapCopyBindingRejection::ScopeEpochMismatch);
        }
        Ok(())
    }

    /// Duplicate only the cold marker ownership needed by a stopped RegionSet
    /// relocation candidate.
    ///
    /// The candidate remains unreachable while both markers exist. A failed
    /// preparation drops this clone and leaves the original target unchanged;
    /// a successful one-pointer publication retires the original allocation
    /// immediately afterward. The owner and scope identities therefore do not
    /// advance merely because physical storage moved.
    pub(super) fn clone_for_stopped_relocation(&self) -> Self {
        Self {
            domain: self.domain.clone(),
            generation: self.generation,
            epoch: self.epoch,
            _not_sync: PhantomData,
        }
    }

    /// Whether this live marker belongs to the exact VM semantic domain.
    ///
    /// Upgrading the weak term-domain edge only for the comparison preserves
    /// the marker's nonowning law. A retired domain cannot validate a detached
    /// owner for relocation or projection.
    pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.domain
            .upgrade()
            .is_some_and(|state| state.vm.same_vm(vm))
    }

    pub(super) fn claim(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PublicationTargetClaim, TermDomainClockRejection> {
        let own_domain = Arc::downgrade(&lease.state);
        if !Weak::ptr_eq(&self.domain, &own_domain) {
            return Err(TermDomainClockRejection::DomainMismatch);
        }
        Ok(PublicationTargetClaim {
            vm: lease.state.vm.clone(),
            domain: self.domain.clone(),
            generation: self.generation,
            epoch: self.epoch,
        })
    }

    pub(super) fn root_scan_stamp(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PublicationTargetReceipt, TermDomainClockRejection> {
        let own_domain = Arc::downgrade(&lease.state);
        if !Weak::ptr_eq(&self.domain, &own_domain) {
            return Err(TermDomainClockRejection::DomainMismatch);
        }
        Ok(PublicationTargetReceipt {
            domain: self.domain.clone(),
            generation: self.generation,
            epoch: self.epoch,
        })
    }

    pub(super) fn advance_scope_epoch(
        &mut self,
        lease: &SchedulerTermLease,
    ) -> Result<TermScopeEpoch, TermDomainClockRejection> {
        let own_domain = Arc::downgrade(&lease.state);
        if !Weak::ptr_eq(&self.domain, &own_domain) {
            return Err(TermDomainClockRejection::DomainMismatch);
        }
        let mut control = lease.state.lock_control();
        match control.phase {
            TermPublicationPhase::Open => {}
            TermPublicationPhase::Closing => return Err(TermDomainClockRejection::Closing),
            TermPublicationPhase::Terminal => return Err(TermDomainClockRejection::Terminal),
        }
        if !lease.state.vm.accepts_fragment_publication() {
            return Err(TermDomainClockRejection::VmIdentityTerminal);
        }
        let Some(issued) = control.term_scope_epochs_issued.checked_add(1) else {
            return Err(TermDomainClockRejection::TermScopeEpochExhausted);
        };
        let mut scope_clock = control.term_scope_epoch;
        let epoch = scope_clock
            .issue()
            .ok_or(TermDomainClockRejection::TermScopeEpochExhausted)?;
        control.term_scope_epoch = scope_clock;
        control.term_scope_epochs_issued = issued;
        self.epoch = TermScopeEpoch(epoch);
        Ok(self.epoch)
    }

    pub(super) fn witness<'target>(
        &'target mut self,
        lease: &SchedulerTermLease,
    ) -> Result<ExclusivePublicationTargetWitness<'target>, TermDomainClockRejection> {
        let own_domain = Arc::downgrade(&lease.state);
        if !Weak::ptr_eq(&self.domain, &own_domain) {
            return Err(TermDomainClockRejection::DomainMismatch);
        }
        Ok(ExclusivePublicationTargetWitness {
            domain: self.domain.clone(),
            generation: self.generation,
            epoch: self.epoch,
            _exclusive: PhantomData,
            _thread_bound: PhantomData,
        })
    }

    pub(super) fn matches_receipt(&self, receipt: &PublicationTargetReceipt) -> bool {
        Weak::ptr_eq(&self.domain, &receipt.domain)
            && self.generation == receipt.generation
            && self.epoch == receipt.epoch
    }

    pub(super) fn same_domain(&self, stamp: &PublicationTargetReceipt) -> bool {
        Weak::ptr_eq(&self.domain, &stamp.domain)
    }

    pub(super) const fn generation(&self) -> RegionOwnerGeneration {
        self.generation
    }

    pub(super) const fn epoch(&self) -> TermScopeEpoch {
        self.epoch
    }
}

/// Exclusive, thread-bound identity view of a private publication target.
#[allow(
    dead_code,
    reason = "slice 3 validates the witness before a guarded installation consumer exists"
)]
pub(super) struct ExclusivePublicationTargetWitness<'target> {
    domain: Weak<TermDomainState>,
    generation: RegionOwnerGeneration,
    epoch: TermScopeEpoch,
    _exclusive: PhantomData<&'target mut PublicationTargetMarker>,
    _thread_bound: PhantomData<Rc<()>>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VmIdentityRuntimeOwner;

    fn domain() -> (VmIdentityRuntimeOwner, TermDomainOwner, SchedulerTermLease) {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm);
        let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        (runtime_owner, owner, lease)
    }

    fn target_guard<'lease, 'target>(
        lease: &'lease SchedulerTermLease,
        witness: &'target mut ExclusivePublicationTargetWitness<'_>,
        claim: &PublicationTargetClaim,
    ) -> TermPublicationGuard<'lease, 'target> {
        lease.admit_publication(witness, claim).unwrap()
    }

    #[test]
    fn domain_owner_is_shareable_and_scheduler_lease_is_movable() {
        fn assert_send_sync<T: Send + Sync>() {}
        fn assert_send<T: Send>() {}

        assert_send_sync::<TermDomainOwner>();
        assert_send::<SchedulerTermLease>();
    }

    #[test]
    fn lease_and_guard_accounting_is_exact() {
        let (_runtime_owner, owner, first) = domain();
        let second = owner.acquire_scheduler_lease().unwrap();
        let mut marker = first.mint_publication_target_marker().unwrap();
        let claim = marker.claim(&first).unwrap();
        let mut witness = marker.witness(&first).unwrap();

        let guard = target_guard(&first, &mut witness, &claim);
        let live = first.lifecycle_snapshot();
        assert_eq!(live.leases_acquired, 2);
        assert_eq!(live.leases_released, 0);
        assert_eq!(live.active_leases, 2);
        assert_eq!(live.guards_admitted, 1);
        assert_eq!(live.guards_released, 0);
        assert_eq!(live.active_guards, 1);
        assert_eq!(
            live.guard_accounting_precision,
            TermGuardAccountingPrecision::Exact
        );
        assert!(live.has_exact_guard_accounting());

        drop(guard);
        drop(second);
        let drained = first.lifecycle_snapshot();
        assert_eq!(
            drained.leases_acquired,
            drained.leases_released + drained.active_leases
        );
        assert_eq!(
            drained.guards_admitted,
            drained.guards_released + drained.active_guards
        );
        assert_eq!(drained.active_leases, 1);
        assert_eq!(drained.active_guards, 0);
        assert!(drained.has_exact_guard_accounting());

        owner.begin_close();
        drop(first);
        let terminal = owner.lifecycle_snapshot();
        assert_eq!(terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(terminal.leases_acquired, terminal.leases_released);
        assert_eq!(terminal.guards_admitted, terminal.guards_released);
        assert!(terminal.has_exact_guard_accounting());
        assert_eq!(terminal.terminalizations, 1);
    }

    #[test]
    fn close_seal_rejects_new_target_guard_and_scheduler_admission() {
        let (_runtime_owner, owner, lease) = domain();
        let mut marker = lease.mint_publication_target_marker().unwrap();
        let claim = marker.claim(&lease).unwrap();
        owner.begin_close();

        assert_eq!(
            owner.acquire_scheduler_lease().unwrap_err(),
            SchedulerTermLeaseRejection::Closing
        );
        assert_eq!(
            lease.mint_publication_target_marker().err(),
            Some(TermDomainClockRejection::Closing)
        );
        assert_eq!(
            marker.advance_scope_epoch(&lease).unwrap_err(),
            TermDomainClockRejection::Closing
        );
        let mut witness = marker.witness(&lease).unwrap();
        assert_eq!(
            lease.admit_publication(&mut witness, &claim).unwrap_err(),
            TermPublicationGuardRejection::Closing
        );
        assert_eq!(owner.lifecycle_snapshot().guard_rejections, 1);
    }

    #[test]
    fn begin_close_is_nonblocking_while_an_admitted_guard_borrows_the_final_lease() {
        let (_runtime_owner, owner, lease) = domain();
        let mut marker = lease.mint_publication_target_marker().unwrap();
        let claim = marker.claim(&lease).unwrap();
        let mut witness = marker.witness(&lease).unwrap();
        let guard = target_guard(&lease, &mut witness, &claim);

        owner.begin_close();
        assert_eq!(
            lease.lifecycle_snapshot().phase,
            TermPublicationPhase::Closing
        );
        assert_eq!(lease.lifecycle_snapshot().active_guards, 1);

        drop(guard);
        assert_eq!(owner.lifecycle_snapshot().active_guards, 0);
        assert_eq!(
            owner.lifecycle_snapshot().phase,
            TermPublicationPhase::Closing
        );
        drop(lease);
        assert_eq!(
            owner.lifecycle_snapshot().phase,
            TermPublicationPhase::Terminal
        );
    }

    #[test]
    fn final_lease_terminalizes_once_before_identity_and_cannot_reopen() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
        let (owner, first) = runtime_owner.claim_term_domain_owner().unwrap();
        let second = owner.acquire_scheduler_lease().unwrap();
        drop(first);
        assert_eq!(owner.lifecycle_snapshot().phase, TermPublicationPhase::Open);

        drop(second);
        let terminal = owner.lifecycle_snapshot();
        assert_eq!(terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(terminal.terminalizations, 1);
        assert!(
            vm.accepts_fragment_publication(),
            "term terminalization must not terminalize VM identity"
        );
        assert_eq!(
            owner.acquire_scheduler_lease().unwrap_err(),
            SchedulerTermLeaseRejection::Terminal
        );
        assert_eq!(
            runtime_owner.claim_term_domain_owner().unwrap_err(),
            crate::TermDomainOwnerClaimRejection::AlreadyClaimed
        );

        owner.begin_close();
        owner.begin_close();
        let still_terminal = owner.lifecycle_snapshot();
        assert_eq!(still_terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(still_terminal.close_transitions, 1);
        assert_eq!(still_terminal.terminalizations, 1);

        drop(runtime_owner);
        assert!(!vm.accepts_fragment_publication());
        assert_eq!(
            owner.acquire_scheduler_lease().unwrap_err(),
            SchedulerTermLeaseRejection::Terminal
        );
    }

    #[test]
    fn target_owned_owner_and_scope_clocks_exhaust_without_wrapping() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm);
        let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        lease.set_unissued_clock_starts(NonZeroU64::MAX, NonZeroU64::MAX);
        let mut marker = lease.mint_publication_target_marker().unwrap();
        let claim = marker.claim(&lease).unwrap();
        assert_eq!(claim.generation.get(), NonZeroU64::MAX);
        assert_eq!(claim.epoch.get(), NonZeroU64::MAX);
        assert_eq!(
            marker.advance_scope_epoch(&lease).unwrap_err(),
            TermDomainClockRejection::TermScopeEpochExhausted
        );
        assert_eq!(
            lease.mint_publication_target_marker().err(),
            Some(TermDomainClockRejection::RegionOwnerGenerationExhausted)
        );
        let snapshot = owner.lifecycle_snapshot();
        assert_eq!(snapshot.region_owner_generations_issued, 1);
        assert_eq!(snapshot.term_scope_epochs_issued, 1);
    }

    #[test]
    fn marker_owned_witness_rejects_stale_identity_and_cross_domain_use() {
        let (_first_runtime, _first_owner, first) = domain();
        let mut first_marker = first.mint_publication_target_marker().unwrap();
        let stale_scope = first_marker.claim(&first).unwrap();
        first_marker.advance_scope_epoch(&first).unwrap();
        let live_claim = first_marker.claim(&first).unwrap();
        let mut live_witness = first_marker.witness(&first).unwrap();
        assert_eq!(
            first
                .admit_publication(&mut live_witness, &stale_scope)
                .unwrap_err(),
            TermPublicationGuardRejection::ScopeEpochMismatch
        );

        let second_local_marker = first.mint_publication_target_marker().unwrap();
        let other_generation = second_local_marker.claim(&first).unwrap();
        assert_eq!(
            first
                .admit_publication(&mut live_witness, &other_generation)
                .unwrap_err(),
            TermPublicationGuardRejection::OwnerGenerationMismatch
        );

        let (_second_runtime, _second_owner, second) = domain();
        let mut foreign_marker = second.mint_publication_target_marker().unwrap();
        assert!(matches!(
            foreign_marker.witness(&first),
            Err(TermDomainClockRejection::DomainMismatch)
        ));
        let foreign_claim = foreign_marker.claim(&second).unwrap();
        assert_eq!(
            first
                .admit_publication(&mut live_witness, &foreign_claim)
                .unwrap_err(),
            TermPublicationGuardRejection::DomainMismatch
        );

        let guard = target_guard(&first, &mut live_witness, &live_claim);
        drop(guard);
    }

    #[test]
    fn runtime_owner_group_allows_exactly_one_term_domain_claim() {
        let vm = VmIdentityDomain::new();
        let first_runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
        let cloned_runtime_owner = first_runtime_owner.clone();
        let independent_runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());

        let (owner, lease) = first_runtime_owner.claim_term_domain_owner().unwrap();
        assert_eq!(
            cloned_runtime_owner.claim_term_domain_owner().unwrap_err(),
            crate::TermDomainOwnerClaimRejection::AlreadyClaimed
        );
        assert_eq!(
            independent_runtime_owner
                .claim_term_domain_owner()
                .unwrap_err(),
            crate::TermDomainOwnerClaimRejection::AlreadyClaimed
        );

        drop(lease);
        assert_eq!(
            owner.lifecycle_snapshot().phase,
            TermPublicationPhase::Terminal
        );
        assert_eq!(
            first_runtime_owner.claim_term_domain_owner().unwrap_err(),
            crate::TermDomainOwnerClaimRejection::AlreadyClaimed
        );
        assert!(vm.accepts_fragment_publication());
    }
}
