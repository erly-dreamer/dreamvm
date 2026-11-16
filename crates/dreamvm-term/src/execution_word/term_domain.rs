//! VM-lifetime coordination for cold term publication.
//!
//! This module owns no process lookup, process storage, RegionSet, attachment
//! slot, root, or projection authority. Its shared state retains the one VM's
//! term-publication coordination plus the joined Fragment and external-manifest
//! admission domains. Persistent table versions may retain the actual Fragment
//! publication capability without retaining a scheduler lease. Shutdown stays
//! with the original Term owner. Cold shutdown first linearizes
//! the term phase as Closing, then closes Fragment admission before manifest
//! admission.
//! The private target marker is owned by the term-only `RegionSetOwner` core;
//! this module itself provides no process storage or production publication
//! target.

mod module_literal;

pub use module_literal::{
    ActivatedModuleLiteralCohort, ActivatedModuleLiteralSelection,
    ActivatedModuleLiteralSemanticCapability, ActivatedModuleLiteralTermRef,
    ModuleLiteralActivationIdentity, ModuleLiteralActivationRejection, ModuleLiteralInput,
    ModuleLiteralLocalFun, ModuleLiteralValueBatchPreparationRejection,
    PreparedModuleLiteralValueBatch, PublicLiteralAreaRoot,
};
pub(in crate::execution_word) use module_literal::{
    ActivatedModuleLiteralHamtCohort, ActivatedModuleLiteralInline,
    PreparedActivatedModuleLiteralHamtCohort, PreparedModuleLiteralValueBatchRole,
};

use core::marker::PhantomData;
use std::fmt;
use std::num::NonZeroU64;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use crate::binary_storage::BINARY_SYSTEM_LIMIT_BITS;
use crate::{AtomIndex, VmIdentityDomain, atom_registry};

use super::fragment_lifecycle::{
    FragmentProtocolVmOwner, FragmentVmDomain, ModuleLiteralManifestEntry,
    RegionSetDetachBinaryManifestEntry,
};
use super::{
    BINARY_WINDOW_INLINE, BINARY_WINDOW_LEASED, DetachedTerm, FragmentBuildRejection,
    FragmentObjectShape, FragmentReferenceKind, FragmentRootShape, FragmentStorageWordError,
    LocalFragmentBuilding, ObjectKind, OwnedBinaryBytes, OwnedTerm, OwnedTermPublicationRejection,
    SealedUniqueFragment, SegmentId, StructuralFragmentSealRejection,
    ValidatedFragmentStorageProof, WordCount, WordOffset, execution_word_proof,
};

/// Why one destination-scoped two-atom return value could not be detached.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrapTuple2BuildRejection {
    /// One supplied packed atom index did not name its canonical registry atom.
    AtomIdentity,
    /// Exact candidate storage could not be reserved before publication.
    Allocation,
    /// A canonical tuple word could not be encoded.
    Word(FragmentStorageWordError),
    /// The private structural tuple proof rejected before Fragment admission.
    Structural(StructuralFragmentSealRejection),
    /// The VM-local Fragment domain rejected publication.
    Fragment(FragmentBuildRejection),
    /// The sole declared tuple root unexpectedly failed exact resolution.
    RootResolution,
}

impl fmt::Display for TrapTuple2BuildRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AtomIdentity => formatter.write_str(
                "a trap-return atom index does not match its canonical registry identity",
            ),
            Self::Allocation => {
                formatter.write_str("trap-return tuple candidate storage is unavailable")
            }
            Self::Word(rejection) => {
                write!(formatter, "Fragment word encoding rejected: {rejection:?}")
            }
            Self::Structural(rejection) => {
                write!(
                    formatter,
                    "Fragment structural seal rejected: {:?}",
                    rejection
                )
            }
            Self::Fragment(rejection) => write!(formatter, "{rejection}"),
            Self::RootResolution => {
                formatter.write_str("the sealed trap-return tuple root is not resolvable")
            }
        }
    }
}

impl std::error::Error for TrapTuple2BuildRejection {}

/// Immutable owners for the boot-time `erl_prim_loader` persistent term.
///
/// The key is the portable atom `erl_prim_loader`. The value owns one
/// manifest-free same-VM Fragment containing exactly `{efile, undefined}`.
/// Neither owner exposes its Fragment backing or a VM-local execution word.
#[doc(hidden)]
#[must_use = "the boot persistent-term owners must publish or retire"]
pub struct PrimLoaderPersistentTermSeed {
    key: OwnedTerm,
    value: OwnedTerm,
}

impl PrimLoaderPersistentTermSeed {
    /// Consume the seed into the exact key and value owners.
    pub fn into_parts(self) -> (OwnedTerm, OwnedTerm) {
        (self.key, self.value)
    }
}

/// Why the fixed boot-time persistent-term owners could not be produced.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrimLoaderPersistentTermSeedRejection {
    /// A supplied atom was not the expected canonical registry identity.
    AtomIdentity,
    /// The private tuple Fragment could not be built.
    Tuple(TrapTuple2BuildRejection),
    /// The unique tuple Fragment could not enter immutable owned authority.
    Publication(OwnedTermPublicationRejection),
}

impl fmt::Display for PrimLoaderPersistentTermSeedRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AtomIdentity => {
                formatter.write_str("the prim-loader persistent-term seed atoms are not canonical")
            }
            Self::Tuple(rejection) => write!(formatter, "{rejection}"),
            Self::Publication(rejection) => write!(formatter, "{rejection}"),
        }
    }
}

impl std::error::Error for PrimLoaderPersistentTermSeedRejection {}

/// Why one destination-scoped `{rust_panic, Binary}` owner could not be built.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RustPanicReasonBuildRejection {
    /// The supplied byte extent exceeds the VM binary system limit.
    Capacity,
    /// Exact candidate or binary-owner storage could not be reserved.
    Allocation,
    /// A canonical Fragment word could not be encoded.
    Word(FragmentStorageWordError),
    /// The private structural proof rejected before Fragment admission.
    Structural(StructuralFragmentSealRejection),
    /// The VM-local Fragment domain rejected publication.
    Fragment(FragmentBuildRejection),
    /// The sole declared tuple root unexpectedly failed exact resolution.
    RootResolution,
    /// The sealed unique root could not enter move-only owned authority.
    Publication(OwnedTermPublicationRejection),
}

impl fmt::Display for RustPanicReasonBuildRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capacity => formatter.write_str("Rust panic binary exceeds the system limit"),
            Self::Allocation => {
                formatter.write_str("Rust panic reason candidate storage is unavailable")
            }
            Self::Word(rejection) => {
                write!(formatter, "Fragment word encoding rejected: {rejection:?}")
            }
            Self::Structural(rejection) => {
                write!(
                    formatter,
                    "Fragment structural seal rejected: {rejection:?}"
                )
            }
            Self::Fragment(rejection) => write!(formatter, "{rejection}"),
            Self::RootResolution => {
                formatter.write_str("the sealed Rust panic reason root is not resolvable")
            }
            Self::Publication(rejection) => write!(formatter, "{rejection}"),
        }
    }
}

impl std::error::Error for RustPanicReasonBuildRejection {}

fn trap_tuple_exact_vec<T>(len: usize) -> Result<Vec<T>, TrapTuple2BuildRejection> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(len)
        .map_err(|_| TrapTuple2BuildRejection::Allocation)?;
    if values.capacity() != len {
        return Err(TrapTuple2BuildRejection::Allocation);
    }
    Ok(values)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TrapTuple2BuildFault {
    None,
    #[cfg(test)]
    BeforeFragmentPublication,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RustPanicReasonBuildFault {
    None,
    #[cfg(test)]
    BeforeCandidateAllocation,
    #[cfg(test)]
    BeforeFragmentPublication,
    #[cfg(test)]
    BeforeRootPublication,
}

fn rust_panic_exact_vec<T>(len: usize) -> Result<Vec<T>, RustPanicReasonBuildRejection> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(len)
        .map_err(|_| RustPanicReasonBuildRejection::Allocation)?;
    if values.capacity() != len {
        return Err(RustPanicReasonBuildRejection::Allocation);
    }
    Ok(values)
}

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

/// Nonzero owner-local publication revision.
///
/// The globally unique [`RegionOwnerGeneration`] qualifies this local
/// revision, so stopped replacements advance it without consulting a
/// VM-global clock. It is distinct from every attachment slot generation.
/// Exhaustion refuses a new publication rather than wrapping into stale
/// authority.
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
/// always holds.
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
    /// RegionSet-owner generations issued by the distinct owner clock.
    pub region_owner_generations_issued: u64,
    /// Initial term-scope epochs issued while owners are admitted.
    pub term_scope_epochs_issued: u64,
    /// Open-to-closing transitions. This is at most one.
    pub close_transitions: u64,
    /// Exactly-once final terminal transitions. This is at most one.
    pub terminalizations: u64,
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
    leases_acquired: u64,
    leases_released: u64,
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
            leases_acquired: 1,
            leases_released: 0,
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
            region_owner_generations_issued: self.region_owner_generations_issued,
            term_scope_epochs_issued: self.term_scope_epochs_issued,
            close_transitions: self.close_transitions,
            terminalizations: self.terminalizations,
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
        self.begin_close();
        self.phase = TermPublicationPhase::Terminal;
        self.terminalizations = self
            .terminalizations
            .checked_add(1)
            .expect("term-domain terminalization accounting exhausted");
    }
}

const PHASE_OPEN: u8 = 0;
const PHASE_CLOSING: u8 = 1;
const PHASE_TERMINAL: u8 = 2;

const fn encode_phase(phase: TermPublicationPhase) -> u8 {
    match phase {
        TermPublicationPhase::Open => PHASE_OPEN,
        TermPublicationPhase::Closing => PHASE_CLOSING,
        TermPublicationPhase::Terminal => PHASE_TERMINAL,
    }
}

struct TermDomainState {
    vm: VmIdentityDomain,
    phase_atomic: std::sync::atomic::AtomicU8,
    control: Mutex<TermDomainControl>,
    fragment_protocol: Mutex<FragmentProtocolVmOwner>,
    fragment_domain: FragmentVmDomain,
}

impl TermDomainState {
    fn lock_control(&self) -> std::sync::MutexGuard<'_, TermDomainControl> {
        match self.control.lock() {
            Ok(control) => control,
            Err(poisoned) => poisoned.into_inner(),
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
        self.phase_atomic.store(
            encode_phase(control.phase),
            std::sync::atomic::Ordering::Release,
        );
        self.fragment_protocol
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin_close();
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
    /// Retain this VM's existing Fragment publication capability.
    ///
    /// The capability is shareable across immutable storage owners. It does
    /// not acquire a scheduler lease or extend scheduler shutdown; this owner
    /// still closes Fragment publication when its Term domain closes.
    #[must_use]
    pub fn fragment_publication_domain(&self) -> FragmentVmDomain {
        self.state.fragment_domain.clone()
    }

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
        let (fragment_protocol, fragment_domain) = FragmentProtocolVmOwner::new(vm.clone())
            .unwrap_or_else(|rejection| {
                panic!("a live one-shot term-domain claim must join Fragment protocol: {rejection}")
            });
        let initial_phase = encode_phase(control.phase);
        let state = Arc::new(TermDomainState {
            vm,
            phase_atomic: std::sync::atomic::AtomicU8::new(initial_phase),
            control: Mutex::new(control),
            fragment_protocol: Mutex::new(fragment_protocol),
            fragment_domain,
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

/// A shared activation scope borrowing an original scheduler lease.
/// Scoped workers join before the scheduler lease can move or retire.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct ScopedModuleActivationLease<'lease> {
    state: &'lease Arc<TermDomainState>,
}

impl ScopedModuleActivationLease<'_> {
    /// Capture the caller's allocation category for joined activation workers.
    #[doc(hidden)]
    pub fn allocation_context(&self) -> Option<dreamvm_alloc::AccountingContext> {
        dreamvm_alloc::capture_context()
    }

    /// Compare the exact destination VM without creating another lease.
    pub fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.state.vm.same_vm(vm)
    }
    fn build_module_literal_fragment(
        &self,
        proof: ValidatedFragmentStorageProof,
        entries: Box<[ModuleLiteralManifestEntry]>,
    ) -> Result<LocalFragmentBuilding, FragmentBuildRejection> {
        if self
            .state
            .phase_atomic
            .load(std::sync::atomic::Ordering::Acquire)
            != PHASE_OPEN
        {
            return Err(FragmentBuildRejection::DomainClosed);
        }
        let manifest = self
            .state
            .fragment_domain
            .module_literal_manifest(entries)?;
        self.state.fragment_domain.begin_local(proof, manifest)
    }
}

impl SchedulerTermLease {
    /// Lend only module activation authority to joined scoped workers.
    #[doc(hidden)]
    pub fn scoped_module_activation_lease(&self) -> ScopedModuleActivationLease<'_> {
        ScopedModuleActivationLease { state: &self.state }
    }

    pub(super) fn vm_identity_domain(&self) -> VmIdentityDomain {
        self.state.vm.clone()
    }

    #[cfg(test)]
    pub(super) fn domain_weak_count(&self) -> usize {
        Arc::weak_count(&self.state)
    }

    #[inline]
    fn validate_fragment_heap_copy_open(&self) -> Result<(), TermDomainClockRejection> {
        match self
            .state
            .phase_atomic
            .load(std::sync::atomic::Ordering::Acquire)
        {
            PHASE_OPEN => {}
            PHASE_CLOSING => return Err(TermDomainClockRejection::Closing),
            _ => return Err(TermDomainClockRejection::Terminal),
        }
        if !self.state.vm.accepts_fragment_publication() {
            return Err(TermDomainClockRejection::VmIdentityTerminal);
        }
        Ok(())
    }

    /// Preflight the exact scheduler and VM publication clocks before a
    /// RegionSet inverse copy performs source traversal or candidate work.
    /// Final Fragment sealing repeats these checks at its publication point.
    pub(super) fn validate_region_set_detach_open(&self) -> Result<(), TermDomainClockRejection> {
        self.validate_fragment_heap_copy_open()
    }

    /// Snapshot mutually consistent cold lifecycle accounting.
    #[must_use]
    pub fn lifecycle_snapshot(&self) -> TermDomainLifecycleSnapshot {
        self.state.snapshot()
    }

    #[cfg(any(test, feature = "test-observability"))]
    /// Observe immutable Fragment ownership without exposing publication authority.
    ///
    /// The snapshot contains only scalar lifecycle and retained-storage counts.
    /// It is intended for boundary tests which must prove that queued owners
    /// retain a Fragment through their final clone and retire it exactly once.
    #[doc(hidden)]
    #[must_use]
    pub fn fragment_lifecycle_snapshot(
        &self,
    ) -> super::fragment_lifecycle::FragmentLifecycleSnapshot {
        self.state.fragment_domain.lifecycle_snapshot()
    }

    #[cfg(test)]
    pub(super) fn fragment_lifecycle_snapshot_for_test(
        &self,
    ) -> super::fragment_lifecycle::FragmentLifecycleSnapshot {
        self.fragment_lifecycle_snapshot()
    }

    /// Whether this scheduler lease belongs to the exact VM semantic domain.
    ///
    /// This is a nonowning comparison used by private term-storage builders;
    /// it neither clones the VM capability nor creates publication authority.
    #[doc(hidden)]
    pub fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.state.vm.same_vm(vm)
    }

    /// Build one same-VM detached `{Atom1, Atom2}` return value.
    ///
    /// Both atom indices must already have been resolved by the destination
    /// VM's atom authority. This operation only validates their canonical
    /// packed registry identity and publishes one private, manifest-free
    /// Fragment. It performs no atom admission and exposes no Fragment domain.
    ///
    /// # Errors
    ///
    /// Returns a typed identity, allocation, structural, domain, or root
    /// resolution rejection before the returned detached value exists.
    #[doc(hidden)]
    pub fn build_trap_return_tuple2_atoms(
        &self,
        first: &AtomIndex,
        second: &AtomIndex,
    ) -> Result<DetachedTerm, TrapTuple2BuildRejection> {
        self.build_trap_return_tuple2_atoms_inner(first, second, TrapTuple2BuildFault::None)
    }

    /// Build the fixed boot-time persistent term
    /// `erl_prim_loader => {efile, undefined}`.
    ///
    /// The caller supplies atom indices already resolved by this VM's atom
    /// authority. This facade verifies their canonical registry identities and
    /// exact names before any Fragment work. The returned key is portable
    /// semantic atom ownership; the value owns one immutable, manifest-free
    /// Fragment produced by the same audited tuple builder as scheduler trap
    /// returns. Publication into a persistent-term table remains a separate
    /// owner transaction.
    ///
    /// # Errors
    ///
    /// Returns a typed identity, tuple construction, or immutable publication
    /// rejection before either owner can enter a table.
    #[doc(hidden)]
    pub fn build_prim_loader_persistent_term_seed(
        &self,
        key: &AtomIndex,
        efile: &AtomIndex,
        undefined: &AtomIndex,
    ) -> Result<PrimLoaderPersistentTermSeed, PrimLoaderPersistentTermSeedRejection> {
        for (atom, expected) in [
            (key, "erl_prim_loader"),
            (efile, "efile"),
            (undefined, "undefined"),
        ] {
            let Some(resolved) = atom_registry::resolve(atom.index()) else {
                return Err(PrimLoaderPersistentTermSeedRejection::AtomIdentity);
            };
            if resolved.atom_index() != atom
                || atom.generation() != 0
                || atom.reserved() != 0
                || atom.atom().as_str() != expected
            {
                return Err(PrimLoaderPersistentTermSeedRejection::AtomIdentity);
            }
        }

        let value = self
            .build_trap_return_tuple2_atoms(efile, undefined)
            .map_err(PrimLoaderPersistentTermSeedRejection::Tuple)?
            .into_owned()
            .map_err(PrimLoaderPersistentTermSeedRejection::Publication)?;
        Ok(PrimLoaderPersistentTermSeed {
            key: OwnedTerm::portable_atom(key.atom().clone()),
            value,
        })
    }

    #[cfg(test)]
    fn build_trap_return_tuple2_atoms_with_fault(
        &self,
        first: &AtomIndex,
        second: &AtomIndex,
        fault: TrapTuple2BuildFault,
    ) -> Result<DetachedTerm, TrapTuple2BuildRejection> {
        self.build_trap_return_tuple2_atoms_inner(first, second, fault)
    }

    fn build_trap_return_tuple2_atoms_inner(
        &self,
        first: &AtomIndex,
        second: &AtomIndex,
        fault: TrapTuple2BuildFault,
    ) -> Result<DetachedTerm, TrapTuple2BuildRejection> {
        self.validate_fragment_heap_copy_open()
            .map_err(|rejection| {
                TrapTuple2BuildRejection::Fragment(match rejection {
                    TermDomainClockRejection::Closing | TermDomainClockRejection::Terminal => {
                        FragmentBuildRejection::DomainClosed
                    }
                    TermDomainClockRejection::VmIdentityTerminal => {
                        FragmentBuildRejection::VmTerminal
                    }
                    _ => FragmentBuildRejection::DomainClosed,
                })
            })?;

        for atom in [first, second] {
            let Some(resolved) = atom_registry::resolve(atom.index()) else {
                return Err(TrapTuple2BuildRejection::AtomIdentity);
            };
            if resolved.atom_index() != atom || atom.generation() != 0 || atom.reserved() != 0 {
                return Err(TrapTuple2BuildRejection::AtomIdentity);
            }
        }

        let proof = execution_word_proof();
        let segment_id =
            SegmentId::new(1).expect("one is a canonical private trap-return segment identity");
        let root_offset =
            WordOffset::new(0).expect("zero is a canonical private trap-return root offset");
        let extent =
            WordCount::new(3).expect("one tuple header and two fields fit the Fragment schema");

        let mut words = trap_tuple_exact_vec(3)?;
        words.push(
            proof
                .fragment_header(ObjectKind::Tuple, 2)
                .map_err(TrapTuple2BuildRejection::Word)?,
        );
        words.push(
            proof
                .fragment_atom(first.index())
                .map_err(TrapTuple2BuildRejection::Word)?,
        );
        words.push(
            proof
                .fragment_atom(second.index())
                .map_err(TrapTuple2BuildRejection::Word)?,
        );

        let mut starts = trap_tuple_exact_vec(1)?;
        starts.push(proof.fragment_object_start(root_offset, FragmentObjectShape::Tuple));
        let segment = proof.structural_fragment_segment(segment_id, extent, words, starts);

        let mut segments = trap_tuple_exact_vec(1)?;
        segments.push(segment);
        let mut roots = trap_tuple_exact_vec(1)?;
        roots.push(proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, root_offset));
        let candidate = proof.fragment_storage_seal_candidate(segments, roots);
        let (validated, _) = candidate
            .seal()
            .map_err(|error| TrapTuple2BuildRejection::Structural(error.reason()))?
            .into_parts();
        let empty_manifest = Vec::new().into_boxed_slice();
        let fragment = match fault {
            TrapTuple2BuildFault::None => self
                .seal_region_set_detach(validated, empty_manifest)
                .map_err(TrapTuple2BuildRejection::Fragment)?,
            #[cfg(test)]
            TrapTuple2BuildFault::BeforeFragmentPublication => self
                .seal_region_set_detach_publication_fault(validated, empty_manifest)
                .map_err(TrapTuple2BuildRejection::Fragment)?,
        };
        fragment
            .into_detached_root(0)
            .map_err(|_| TrapTuple2BuildRejection::RootResolution)
    }

    /// Build one same-VM owned `{rust_panic, Binary}` reason.
    ///
    /// The fixed tag uses the canonical known atom. The message is consumed
    /// directly into one private Fragment: values through 512 bits use the
    /// inline binary layout, while larger values retain one exact binary
    /// manifest owner. No process heap or RegionSet owner participates.
    ///
    /// # Errors
    ///
    /// Returns a typed capacity, allocation, structural, domain, root, or
    /// owned-publication rejection before an owned reason is returned.
    #[doc(hidden)]
    pub fn build_rust_panic_reason(
        &self,
        message: OwnedBinaryBytes,
    ) -> Result<OwnedTerm, RustPanicReasonBuildRejection> {
        self.build_rust_panic_reason_inner(message, RustPanicReasonBuildFault::None)
    }

    #[cfg(test)]
    fn build_rust_panic_reason_with_fault(
        &self,
        message: OwnedBinaryBytes,
        fault: RustPanicReasonBuildFault,
    ) -> Result<OwnedTerm, RustPanicReasonBuildRejection> {
        self.build_rust_panic_reason_inner(message, fault)
    }

    fn build_rust_panic_reason_inner(
        &self,
        message: OwnedBinaryBytes,
        fault: RustPanicReasonBuildFault,
    ) -> Result<OwnedTerm, RustPanicReasonBuildRejection> {
        self.validate_fragment_heap_copy_open()
            .map_err(|rejection| {
                RustPanicReasonBuildRejection::Fragment(match rejection {
                    TermDomainClockRejection::Closing | TermDomainClockRejection::Terminal => {
                        FragmentBuildRejection::DomainClosed
                    }
                    TermDomainClockRejection::VmIdentityTerminal => {
                        FragmentBuildRejection::VmTerminal
                    }
                    _ => FragmentBuildRejection::DomainClosed,
                })
            })?;

        static RUST_PANIC_ATOM_INDEX: OnceLock<u32> = OnceLock::new();
        let rust_panic_atom = *RUST_PANIC_ATOM_INDEX.get_or_init(|| {
            atom_registry::intern_atom(&erly_symbols::Atom::known("rust_panic")).index()
        });
        let bytes = message.into_vec();
        let bit_len = u64::try_from(bytes.len())
            .ok()
            .and_then(|len| len.checked_mul(8))
            .ok_or(RustPanicReasonBuildRejection::Capacity)?;
        if bit_len > BINARY_SYSTEM_LIMIT_BITS {
            return Err(RustPanicReasonBuildRejection::Capacity);
        }
        #[cfg(test)]
        if fault == RustPanicReasonBuildFault::BeforeCandidateAllocation {
            return Err(RustPanicReasonBuildRejection::Allocation);
        }

        let proof = execution_word_proof();
        let segment_id =
            SegmentId::new(1).expect("one is a canonical private Rust panic segment identity");
        let tuple_offset =
            WordOffset::new(0).expect("zero is a canonical private Rust panic root offset");
        let binary_offset = WordOffset::new(3).expect("the binary follows the three-word tuple");
        let inline = bit_len <= 512;
        let data_words = if inline { bytes.len().div_ceil(8) } else { 0 };
        let binary_words = if inline {
            3_usize
                .checked_add(data_words)
                .ok_or(RustPanicReasonBuildRejection::Capacity)?
        } else {
            5
        };
        let word_len = 3_usize
            .checked_add(binary_words)
            .ok_or(RustPanicReasonBuildRejection::Capacity)?;
        let extent = u64::try_from(word_len)
            .ok()
            .and_then(|len| WordCount::new(len).ok())
            .ok_or(RustPanicReasonBuildRejection::Capacity)?;

        let mut words = rust_panic_exact_vec(word_len)?;
        let mut starts = rust_panic_exact_vec(2)?;
        let mut segments = rust_panic_exact_vec(1)?;
        let mut roots = rust_panic_exact_vec(1)?;
        let mut manifest_entries = rust_panic_exact_vec(usize::from(!inline))?;

        words.push(
            proof
                .fragment_header(ObjectKind::Tuple, 2)
                .map_err(RustPanicReasonBuildRejection::Word)?,
        );
        words.push(
            proof
                .fragment_atom(rust_panic_atom)
                .map_err(RustPanicReasonBuildRejection::Word)?,
        );
        words.push(proof.fragment_local(FragmentReferenceKind::Boxed, segment_id, binary_offset));

        if inline {
            words.push(
                proof
                    .fragment_header(
                        ObjectKind::Binary,
                        u64::try_from(2 + data_words)
                            .map_err(|_| RustPanicReasonBuildRejection::Capacity)?,
                    )
                    .map_err(RustPanicReasonBuildRejection::Word)?,
            );
            words.push(proof.fragment_bigint_limb(BINARY_WINDOW_INLINE));
            words.push(proof.fragment_bigint_limb(bit_len));
            for chunk in bytes.chunks(8) {
                let mut packed = [0_u8; 8];
                packed[..chunk.len()].copy_from_slice(chunk);
                words.push(proof.fragment_bigint_limb(u64::from_be_bytes(packed)));
            }
        } else {
            words.push(
                proof
                    .fragment_header(ObjectKind::Binary, 4)
                    .map_err(RustPanicReasonBuildRejection::Word)?,
            );
            words.push(proof.fragment_bigint_limb(BINARY_WINDOW_LEASED));
            words.push(proof.fragment_bigint_limb(bit_len));
            words.push(proof.fragment_bigint_limb(0));
            words.push(proof.fragment_bigint_limb(1));
            let lease_word_offset =
                WordOffset::new(7).expect("the leased owner ID is the final Rust panic word");
            manifest_entries.push(
                RegionSetDetachBinaryManifestEntry::try_from_prepared_bytes(
                    bytes,
                    segment_id,
                    lease_word_offset,
                )
                .map_err(|_| RustPanicReasonBuildRejection::Allocation)?,
            );
        }

        starts.push(proof.fragment_object_start(tuple_offset, FragmentObjectShape::Tuple));
        starts.push(proof.fragment_object_start(binary_offset, FragmentObjectShape::Binary));
        segments.push(proof.structural_fragment_segment(segment_id, extent, words, starts));
        roots.push(proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment_id,
            tuple_offset,
        ));
        let candidate = proof.fragment_storage_seal_candidate(segments, roots);
        let (validated, _) = candidate
            .seal()
            .map_err(|error| RustPanicReasonBuildRejection::Structural(error.reason()))?
            .into_parts();
        let entries = manifest_entries.into_boxed_slice();
        let fragment = match fault {
            RustPanicReasonBuildFault::None => self
                .seal_region_set_detach(validated, entries)
                .map_err(RustPanicReasonBuildRejection::Fragment)?,
            #[cfg(test)]
            RustPanicReasonBuildFault::BeforeCandidateAllocation
            | RustPanicReasonBuildFault::BeforeRootPublication => self
                .seal_region_set_detach(validated, entries)
                .map_err(RustPanicReasonBuildRejection::Fragment)?,
            #[cfg(test)]
            RustPanicReasonBuildFault::BeforeFragmentPublication => self
                .seal_region_set_detach_publication_fault(validated, entries)
                .map_err(RustPanicReasonBuildRejection::Fragment)?,
        };
        let detached = fragment
            .into_detached_root(0)
            .map_err(|_| RustPanicReasonBuildRejection::RootResolution)?;
        #[cfg(test)]
        if fault == RustPanicReasonBuildFault::BeforeRootPublication {
            super::fragment_lifecycle::arm_shared_root_publication_fault_after(1);
        }
        detached
            .into_owned()
            .map_err(RustPanicReasonBuildRejection::Publication)
    }

    /// Retain this real loan's Fragment publication capability without
    /// acquiring or retaining a scheduler lease. The original owner still
    /// closes publication for every retained capability.
    #[must_use]
    pub fn fragment_publication_domain(&self) -> FragmentVmDomain {
        self.state.fragment_domain.clone()
    }

    pub(super) fn seal_region_set_detach(
        &self,
        proof: ValidatedFragmentStorageProof,
        entries: impl Into<super::structural_fragment::FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    ) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        if self
            .state
            .phase_atomic
            .load(std::sync::atomic::Ordering::Acquire)
            != PHASE_OPEN
        {
            return Err(FragmentBuildRejection::DomainClosed);
        }
        self.state
            .fragment_domain
            .seal_region_set_detach(proof, entries)
    }

    #[cfg(test)]
    pub(super) fn seal_region_set_detach_manifest_fault(
        &self,
        proof: ValidatedFragmentStorageProof,
        entries: impl Into<super::structural_fragment::FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    ) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        {
            let control = self.state.lock_control();
            if control.phase != TermPublicationPhase::Open {
                return Err(FragmentBuildRejection::DomainClosed);
            }
        }
        self.state
            .fragment_domain
            .seal_region_set_detach_manifest_fault(proof, entries)
    }

    #[cfg(test)]
    pub(super) fn seal_region_set_detach_after_join_fault(
        &self,
        proof: ValidatedFragmentStorageProof,
        entries: impl Into<super::structural_fragment::FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    ) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        {
            let control = self.state.lock_control();
            if control.phase != TermPublicationPhase::Open {
                return Err(FragmentBuildRejection::DomainClosed);
            }
        }
        self.state
            .fragment_domain
            .seal_region_set_detach_after_join_fault(proof, entries)
    }

    #[cfg(test)]
    pub(super) fn seal_region_set_detach_publication_fault(
        &self,
        proof: ValidatedFragmentStorageProof,
        entries: impl Into<super::structural_fragment::FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    ) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        {
            let control = self.state.lock_control();
            if control.phase != TermPublicationPhase::Open {
                return Err(FragmentBuildRejection::DomainClosed);
            }
        }
        self.state
            .fragment_domain
            .seal_region_set_detach_publication_fault(proof, entries)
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
            control.begin_close();
            self.state
                .phase_atomic
                .store(PHASE_CLOSING, std::sync::atomic::Ordering::Release);
            self.state
                .fragment_protocol
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .begin_close();
            control.terminalize_once();
            self.state
                .phase_atomic
                .store(PHASE_TERMINAL, std::sync::atomic::Ordering::Release);
        }
    }
}

impl fmt::Debug for SchedulerTermLease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SchedulerTermLease(..)")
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

    pub(super) fn same_owner_generation(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.domain, &other.domain) && self.generation == other.generation
    }

    pub(super) fn same_publication(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.domain, &other.domain)
            && self.generation == other.generation
            && self.epoch == other.epoch
    }

    pub(super) fn matches_marker(&self, marker: &PublicationTargetMarker) -> bool {
        Weak::ptr_eq(&self.domain, &marker.domain)
            && self.generation == marker.generation
            && self.epoch == marker.epoch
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
pub(super) struct PublicationTargetMarker {
    domain: Weak<TermDomainState>,
    generation: RegionOwnerGeneration,
    epoch: TermScopeEpoch,
    _not_sync: PhantomData<std::cell::Cell<()>>,
}

/// A strong edge to a term domain. While one exists the domain cannot
/// terminalize, so a read under it needs no liveness proof of its own.
pub(super) struct DomainPin(
    #[allow(dead_code, reason = "held for its strong count")] Arc<TermDomainState>,
);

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

impl PublicationTargetMarker {
    pub(super) fn pin_receipt(&self) -> PublicationTargetReceipt {
        PublicationTargetReceipt {
            domain: self.domain.clone(),
            generation: self.generation,
            epoch: self.epoch,
        }
    }

    /// Validate the marker's nonowning term-domain edge for a lexical read
    /// that does not project local identities into wire vocabulary.
    pub(super) fn validate_domain_liveness(&self) -> Result<(), TermDomainClockRejection> {
        #[cfg(feature = "test-observability")]
        crate::storage_access_observation::note_domain_upgrade();
        let _state = self
            .domain
            .upgrade()
            .ok_or(TermDomainClockRejection::Terminal)?;
        Ok(())
    }

    /// Take one strong edge to the term domain, for a scope that reads under
    /// it without proving liveness again.
    pub(super) fn pin_domain(&self) -> Result<DomainPin, TermDomainClockRejection> {
        self.domain
            .upgrade()
            .map(DomainPin)
            .ok_or(TermDomainClockRejection::Terminal)
    }

    pub(super) fn current_vm_wire_identity(
        &self,
    ) -> Result<(erly_symbols::Atom, u32), TermDomainClockRejection> {
        #[cfg(feature = "test-observability")]
        {
            crate::storage_access_observation::note_domain_upgrade();
            crate::storage_access_observation::note_wire_identity_read();
        }
        let state = self
            .domain
            .upgrade()
            .ok_or(TermDomainClockRejection::Terminal)?;
        Ok(state
            .vm
            .with_wire_identity(|wire| (wire.atom().clone(), wire.creation())))
    }

    /// Fast liveness check for callers that already hold the immutable
    /// `VmIdentityDomain` on `RegionSetCore` and do not need to retain a strong
    /// `TermDomainState` pin across an operation.
    #[inline]
    pub(super) fn validate_domain_live_fast(&self) -> Result<(), TermDomainClockRejection> {
        if self.domain.strong_count() == 0 {
            Err(TermDomainClockRejection::Terminal)
        } else {
            Ok(())
        }
    }

    /// The immutable encode reader needs the original identity domain for
    /// local ETF validation and hashing, including synchronous size queries.
    pub(super) fn current_encode_identity_domain(
        &self,
    ) -> Result<VmIdentityDomain, TermDomainClockRejection> {
        self.domain
            .upgrade()
            .map(|state| state.vm.clone())
            .ok_or(TermDomainClockRejection::Terminal)
    }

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
        if !std::ptr::eq(self.domain.as_ptr(), Arc::as_ptr(&lease.state)) {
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

    /// Prove that this stopped candidate is the exact next publication.
    ///
    /// Fragment transit is bound to the still-published source marker. The
    /// unreachable candidate deliberately carries the next owner-local
    /// revision, so candidate validation accepts only that one successor and
    /// does not serialize independent owners on the term-domain control lock.
    pub(super) fn validate_stopped_replacement_destination(
        &self,
        destination: &FragmentHeapCopyDestination,
        lease: &SchedulerTermLease,
    ) -> Result<(), FragmentHeapCopyBindingRejection> {
        if !std::ptr::eq(self.domain.as_ptr(), Arc::as_ptr(&lease.state))
            || !Weak::ptr_eq(&self.domain, &destination.domain)
        {
            return Err(FragmentHeapCopyBindingRejection::DomainMismatch);
        }
        if !lease.state.vm.same_vm(&destination.vm) {
            return Err(FragmentHeapCopyBindingRejection::VmMismatch);
        }
        if !lease.state.vm.accepts_fragment_publication() {
            return Err(FragmentHeapCopyBindingRejection::VmTerminal);
        }
        if self.generation != destination.generation {
            return Err(FragmentHeapCopyBindingRejection::OwnerGenerationMismatch);
        }
        let next_epoch = destination
            .epoch
            .0
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(FragmentHeapCopyBindingRejection::ScopeEpochExhausted)?;
        if self.epoch != TermScopeEpoch(next_epoch) {
            return Err(FragmentHeapCopyBindingRejection::ScopeEpochMismatch);
        }
        Ok(())
    }

    /// Mint the next marker for a stopped RegionSet replacement candidate.
    ///
    /// The candidate remains unreachable while both markers exist. A failed
    /// preparation drops this clone and leaves the original target unchanged;
    /// a successful one-pointer publication retires the original allocation
    /// immediately afterward. The owner generation remains stable, while the
    /// scope epoch advances without wrapping so owner-relative semantic loci
    /// cannot survive a successful physical replacement.
    pub(super) fn next_for_stopped_relocation(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<Self, TermDomainClockRejection> {
        if !std::ptr::eq(self.domain.as_ptr(), Arc::as_ptr(&lease.state)) {
            return Err(TermDomainClockRejection::DomainMismatch);
        }
        if !lease.state.vm.accepts_fragment_publication() {
            return Err(TermDomainClockRejection::VmIdentityTerminal);
        }
        let epoch = self
            .epoch
            .0
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(TermDomainClockRejection::TermScopeEpochExhausted)?;
        Ok(Self {
            domain: self.domain.clone(),
            generation: self.generation,
            epoch: TermScopeEpoch(epoch),
            _not_sync: PhantomData,
        })
    }

    #[cfg(test)]
    pub(super) fn next_for_stopped_relocation_for_test(
        &self,
    ) -> Result<Self, TermDomainClockRejection> {
        let epoch = self
            .epoch
            .0
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(TermDomainClockRejection::TermScopeEpochExhausted)?;
        Ok(Self {
            domain: self.domain.clone(),
            generation: self.generation,
            epoch: TermScopeEpoch(epoch),
            _not_sync: PhantomData,
        })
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

    pub(super) fn root_scan_stamp(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PublicationTargetReceipt, TermDomainClockRejection> {
        if !std::ptr::eq(self.domain.as_ptr(), Arc::as_ptr(&lease.state)) {
            return Err(TermDomainClockRejection::DomainMismatch);
        }
        Ok(PublicationTargetReceipt {
            domain: self.domain.clone(),
            generation: self.generation,
            epoch: self.epoch,
        })
    }

    pub(super) fn root_scan_stamp_for_vm(
        &self,
        vm: &VmIdentityDomain,
    ) -> Result<PublicationTargetReceipt, TermDomainClockRejection> {
        if !self.belongs_to_vm(vm) {
            return Err(TermDomainClockRejection::DomainMismatch);
        }
        Ok(PublicationTargetReceipt {
            domain: self.domain.clone(),
            generation: self.generation,
            epoch: self.epoch,
        })
    }

    #[cfg(test)]
    pub(super) fn advance_scope_epoch(
        &mut self,
        lease: &SchedulerTermLease,
    ) -> Result<TermScopeEpoch, TermDomainClockRejection> {
        if !std::ptr::eq(self.domain.as_ptr(), Arc::as_ptr(&lease.state)) {
            return Err(TermDomainClockRejection::DomainMismatch);
        }
        if !lease.state.vm.accepts_fragment_publication() {
            return Err(TermDomainClockRejection::VmIdentityTerminal);
        }
        let epoch = self
            .epoch
            .0
            .get()
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .ok_or(TermDomainClockRejection::TermScopeEpochExhausted)?;
        self.epoch = TermScopeEpoch(epoch);
        Ok(self.epoch)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        OwnedTermVisitEvent, OwnedTermVisitFailure, OwnedTermVisitor, VmIdentityRuntimeOwner,
    };
    use erly_symbols::Atom;

    struct RustPanicReasonVisitor {
        stage: u8,
        bytes: Option<Vec<u8>>,
    }

    impl OwnedTermVisitor for RustPanicReasonVisitor {
        type Error = &'static str;

        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
            match (self.stage, event) {
                (0, OwnedTermVisitEvent::BeginTuple { arity: 2 }) => self.stage = 1,
                (1, OwnedTermVisitEvent::Atom(atom)) if atom.as_str() == "rust_panic" => {
                    self.stage = 2;
                }
                (
                    2,
                    OwnedTermVisitEvent::Binary {
                        bytes,
                        tail_bits: 0,
                    },
                ) => {
                    self.bytes = Some(bytes);
                    self.stage = 3;
                }
                (3, OwnedTermVisitEvent::End) => self.stage = 4,
                _ => return Err("unexpected Rust panic reason event"),
            }
            Ok(())
        }
    }

    fn consume_rust_panic_reason(reason: OwnedTerm) -> Vec<u8> {
        let mut visitor = RustPanicReasonVisitor {
            stage: 0,
            bytes: None,
        };
        reason
            .visit_consuming(&mut visitor)
            .unwrap_or_else(|failure| match failure {
                OwnedTermVisitFailure::Visitor(message) => panic!("{message}"),
                _ => panic!("Rust panic reason lost its sealed semantic contract"),
            });
        assert_eq!(visitor.stage, 4);
        visitor
            .bytes
            .expect("the exact Rust panic binary must be visited")
    }

    #[test]
    fn domain_owner_is_shareable_and_scheduler_lease_is_movable() {
        fn assert_send_sync<T: Send + Sync>() {}
        fn assert_send<T: Send>() {}

        assert_send_sync::<TermDomainOwner>();
        assert_send::<SchedulerTermLease>();
    }

    #[test]
    fn final_lease_terminalizes_once_before_identity_and_cannot_reopen() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
        let (owner, first) = runtime_owner.claim_term_domain_owner().unwrap();
        let marker = first.mint_publication_target_marker().unwrap();
        assert_eq!(marker.validate_domain_liveness(), Ok(()));
        assert!(marker.current_vm_wire_identity().is_ok());
        let second = owner.acquire_scheduler_lease().unwrap();
        assert!(owner.state.fragment_domain.empty_local_manifest().is_ok());
        drop(first);
        assert_eq!(owner.lifecycle_snapshot().phase, TermPublicationPhase::Open);

        drop(second);
        assert_eq!(
            owner
                .state
                .fragment_domain
                .empty_local_manifest()
                .unwrap_err(),
            super::super::fragment_lifecycle::FragmentBuildRejection::DomainClosed
        );
        let terminal = owner.lifecycle_snapshot();
        assert_eq!(terminal.phase, TermPublicationPhase::Terminal);
        assert_eq!(terminal.terminalizations, 1);
        // Publication terminalization does not retire the still-owned domain.
        assert_eq!(marker.validate_domain_liveness(), Ok(()));
        assert!(marker.current_vm_wire_identity().is_ok());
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
        assert_eq!(marker.validate_domain_liveness(), Ok(()));
        assert!(marker.current_vm_wire_identity().is_ok());
        assert_eq!(
            owner.acquire_scheduler_lease().unwrap_err(),
            SchedulerTermLeaseRejection::Terminal
        );
        // Neither marker validation retains the domain after its last owner.
        drop(owner);
        assert_eq!(
            marker.validate_domain_liveness(),
            Err(TermDomainClockRejection::Terminal)
        );
        assert_eq!(
            marker.current_vm_wire_identity(),
            Err(TermDomainClockRejection::Terminal)
        );
    }

    #[test]
    fn target_owned_owner_and_scope_clocks_exhaust_without_wrapping() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm);
        let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        lease.set_unissued_clock_starts(NonZeroU64::MAX, NonZeroU64::MAX);
        let mut marker = lease.mint_publication_target_marker().unwrap();
        assert_eq!(marker.generation().get(), NonZeroU64::MAX);
        assert_eq!(marker.epoch().get(), NonZeroU64::MAX);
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

    #[test]
    fn trap_tuple2_builder_validates_atoms_and_retires_one_private_fragment() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm);
        let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        let ok = atom_registry::intern_atom(&Atom::known("ok"));
        let closed = atom_registry::intern_atom(&Atom::known("closed"));
        let before = lease.fragment_lifecycle_snapshot_for_test();

        let detached = lease.build_trap_return_tuple2_atoms(&ok, &closed).unwrap();
        let live = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(live.builds, before.builds + 1);
        assert_eq!(live.seals, before.seals + 1);
        assert_eq!(live.live_registrations, before.live_registrations + 1);
        assert_eq!(
            live.live_backing_requested_bytes,
            before.live_backing_requested_bytes + 121,
            "the tuple retains its exact segment, start-index, directory, and root bytes"
        );
        assert_eq!(
            live.live_backing_requested_allocations,
            before.live_backing_requested_allocations + 4,
            "the tuple retains its exact structural allocation cohort"
        );
        assert_eq!(
            live.live_manifest_requested_bytes,
            before.live_manifest_requested_bytes
        );
        assert_eq!(
            live.live_manifest_requested_allocations,
            before.live_manifest_requested_allocations
        );
        assert_eq!(
            live.live_manifest_retained_binary_bytes,
            before.live_manifest_retained_binary_bytes
        );
        drop(detached);
        let retired = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(retired.live_registrations, before.live_registrations);
        assert_eq!(
            retired.live_backing_requested_bytes,
            before.live_backing_requested_bytes
        );
        assert_eq!(
            retired.live_backing_requested_allocations,
            before.live_backing_requested_allocations
        );
        assert_eq!(retired.retirements, before.retirements + 1);

        let before_fault = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            lease
                .build_trap_return_tuple2_atoms_with_fault(
                    &ok,
                    &closed,
                    TrapTuple2BuildFault::BeforeFragmentPublication,
                )
                .unwrap_err(),
            TrapTuple2BuildRejection::Fragment(FragmentBuildRejection::VmTerminal)
        );
        let after_fault = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(after_fault.builds, before_fault.builds + 1);
        assert_eq!(
            after_fault.seal_vm_terminal_rejections,
            before_fault.seal_vm_terminal_rejections + 1
        );
        assert_eq!(after_fault.retirements, before_fault.retirements + 1);
        assert_eq!(
            after_fault.live_registrations,
            before_fault.live_registrations
        );
        assert_eq!(
            after_fault.live_backing_requested_bytes,
            before_fault.live_backing_requested_bytes
        );
        assert_eq!(
            after_fault.live_backing_requested_allocations,
            before_fault.live_backing_requested_allocations
        );
        assert_eq!(
            after_fault.live_manifest_requested_bytes,
            before_fault.live_manifest_requested_bytes
        );
        assert_eq!(
            after_fault.live_manifest_requested_allocations,
            before_fault.live_manifest_requested_allocations
        );

        let forged = AtomIndex::pack(ok.atom().clone(), closed.index(), 0);
        assert_eq!(
            lease
                .build_trap_return_tuple2_atoms(&forged, &closed)
                .unwrap_err(),
            TrapTuple2BuildRejection::AtomIdentity
        );
        assert_eq!(
            lease.fragment_lifecycle_snapshot_for_test(),
            after_fault,
            "identity rejection must not begin Fragment publication"
        );

        owner.begin_close();
        let before_closed = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            lease
                .build_trap_return_tuple2_atoms(&ok, &closed)
                .unwrap_err(),
            TrapTuple2BuildRejection::Fragment(FragmentBuildRejection::DomainClosed)
        );
        assert_eq!(
            lease.fragment_lifecycle_snapshot_for_test(),
            before_closed,
            "the closed-domain preflight must reject before structural or Fragment work"
        );
    }

    #[test]
    fn prim_loader_seed_returns_exact_owned_pair_and_rejects_before_publication() {
        use crate::OwnedTermRolePath;

        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm);
        let (_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        let key = atom_registry::intern_atom(&Atom::known("erl_prim_loader"));
        let efile = atom_registry::intern_atom(&Atom::known("efile"));
        let undefined = atom_registry::intern_atom(&Atom::known("undefined"));
        let before = lease.fragment_lifecycle_snapshot_for_test();

        let seed = lease
            .build_prim_loader_persistent_term_seed(&key, &efile, &undefined)
            .unwrap();
        let live = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(live.builds, before.builds + 1);
        assert_eq!(live.seals, before.seals + 1);
        assert_eq!(live.live_registrations, before.live_registrations + 1);
        let (owned_key, owned_value) = seed.into_parts();
        assert_eq!(owned_key.as_portable_atom(), Some(key.atom()));

        let fields = owned_value
            .select_same_backing_roles(
                [
                    OwnedTermRolePath::root().tuple_field(0).unwrap(),
                    OwnedTermRolePath::root().tuple_field(1).unwrap(),
                ]
                .into(),
            )
            .unwrap()
            .into_roles();
        assert_eq!(fields[0].as_portable_atom(), Some(efile.atom()));
        assert_eq!(fields[1].as_portable_atom(), Some(undefined.atom()));
        drop(fields);
        assert_eq!(
            lease
                .fragment_lifecycle_snapshot_for_test()
                .live_registrations,
            before.live_registrations
        );

        let after_valid = lease.fragment_lifecycle_snapshot_for_test();
        let wrong_name = atom_registry::intern_atom(&Atom::known("ok"));
        assert_eq!(
            lease
                .build_prim_loader_persistent_term_seed(&wrong_name, &efile, &undefined)
                .err(),
            Some(PrimLoaderPersistentTermSeedRejection::AtomIdentity)
        );
        let forged = AtomIndex::pack(efile.atom().clone(), undefined.index(), 0);
        assert_eq!(
            lease
                .build_prim_loader_persistent_term_seed(&key, &forged, &undefined)
                .err(),
            Some(PrimLoaderPersistentTermSeedRejection::AtomIdentity)
        );
        assert_eq!(
            lease.fragment_lifecycle_snapshot_for_test(),
            after_valid,
            "name and registry-identity rejection must precede Fragment publication"
        );
    }

    #[test]
    fn rust_panic_reason_builder_preserves_inline_and_leased_bytes() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm);
        let (_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();

        for len in [0_usize, 7, 64, 65, 256] {
            let expected = (0..len)
                .map(|index| u8::try_from(index % 251).unwrap())
                .collect::<Vec<_>>();
            let before = lease.fragment_lifecycle_snapshot_for_test();
            let reason = lease
                .build_rust_panic_reason(OwnedBinaryBytes::from_vec(expected.clone()))
                .unwrap();
            let live = lease.fragment_lifecycle_snapshot_for_test();
            assert_eq!(live.builds, before.builds + 1);
            assert_eq!(live.seals, before.seals + 1);
            assert_eq!(live.live_registrations, before.live_registrations + 1);
            assert_eq!(
                live.live_manifest_retained_binary_bytes,
                before.live_manifest_retained_binary_bytes
                    + if len > 64 {
                        u64::try_from(len).unwrap()
                    } else {
                        0
                    }
            );
            assert_eq!(consume_rust_panic_reason(reason), expected);
            let retired = lease.fragment_lifecycle_snapshot_for_test();
            assert_eq!(retired.live_registrations, before.live_registrations);
            assert_eq!(
                retired.live_manifest_retained_binary_bytes,
                before.live_manifest_retained_binary_bytes
            );
            assert_eq!(retired.retirements, before.retirements + 1);
        }
    }

    #[test]
    fn rust_panic_reason_builder_faults_retire_every_private_owner() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm);
        let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();

        let before_allocation = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            lease
                .build_rust_panic_reason_with_fault(
                    OwnedBinaryBytes::from_vec(vec![0x41; 7]),
                    RustPanicReasonBuildFault::BeforeCandidateAllocation,
                )
                .unwrap_err(),
            RustPanicReasonBuildRejection::Allocation
        );
        assert_eq!(
            lease.fragment_lifecycle_snapshot_for_test(),
            before_allocation
        );

        crate::binary_storage::arm_prepared_owner_allocation_fault();
        assert_eq!(
            lease
                .build_rust_panic_reason(OwnedBinaryBytes::from_vec(vec![0x42; 65]))
                .unwrap_err(),
            RustPanicReasonBuildRejection::Allocation
        );
        assert_eq!(
            lease.fragment_lifecycle_snapshot_for_test(),
            before_allocation,
            "binary-owner allocation failure must precede Fragment publication"
        );

        assert_eq!(
            lease
                .build_rust_panic_reason_with_fault(
                    OwnedBinaryBytes::from_vec(vec![0x43; 65]),
                    RustPanicReasonBuildFault::BeforeFragmentPublication,
                )
                .unwrap_err(),
            RustPanicReasonBuildRejection::Fragment(FragmentBuildRejection::VmTerminal)
        );
        let after_fragment_fault = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(after_fragment_fault.live_registrations, 0);
        assert_eq!(after_fragment_fault.live_manifest_retained_binary_bytes, 0);

        assert_eq!(
            lease
                .build_rust_panic_reason_with_fault(
                    OwnedBinaryBytes::from_vec(vec![0x44; 64]),
                    RustPanicReasonBuildFault::BeforeRootPublication,
                )
                .unwrap_err(),
            RustPanicReasonBuildRejection::Publication(OwnedTermPublicationRejection::Roots(
                crate::SharedRootPublicationRejection::FaultInjected,
            ))
        );
        let after_root_fault = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(after_root_fault.live_registrations, 0);
        assert_eq!(after_root_fault.live_manifest_retained_binary_bytes, 0);

        owner.begin_close();
        let before_closed = lease.fragment_lifecycle_snapshot_for_test();
        assert_eq!(
            lease
                .build_rust_panic_reason(OwnedBinaryBytes::from_vec(vec![0x45; 5]))
                .unwrap_err(),
            RustPanicReasonBuildRejection::Fragment(FragmentBuildRejection::DomainClosed)
        );
        assert_eq!(lease.fragment_lifecycle_snapshot_for_test(), before_closed);
    }
}
