//! Holder authority layered on the compact publication table.
//!
//! Publication and route authority stay in the parent module. This module
//! owns only live execution authority, stopped-owner transfers, opaque exact
//! authorities, and the holder ledger that proves those authorities conserve.

use core::fmt;
use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;

use super::super::{Arc, BindingQuiescence, BindingState, lock};
use super::{
    Compact16TokenPolicy, CompactBindingRef, CompactCodeBindingTable, CompactTableInner,
    CompactTableShared, CompactTokenError, CompactTokenPolicy, Heap8TokenPolicy, Wide24TokenPolicy,
};

mod heap8;

pub use heap8::{Heap8ActiveLease, Heap8ExitLease, Heap8SuspendedLease};

/// State-event ledger for live compact binding authority.
///
/// Holder acquisition creates authority. Phase changes transfer that same
/// authority. Release consumes it. Owner counters separately classify the
/// `Arc`-backed values that can outlive an active run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactHolderLedger {
    pub saturated: bool,
    pub holder_acquire_attempts: u64,
    pub holder_acquire_rejections: u64,
    pub holder_acquires: u64,
    pub holder_releases: u64,
    pub holder_transfer_attempts: u64,
    pub holder_transfer_rejections: u64,
    pub holder_transfers: u64,
    pub active_to_suspended: u64,
    pub suspended_to_active: u64,
    pub active_to_exit: u64,
    pub stopped_owners_created: u64,
    pub stopped_owners_released: u64,
    pub statepoint_owners_created: u64,
    pub statepoint_owners_released: u64,
    pub exact_generation_owners_created: u64,
    pub exact_generation_owners_released: u64,
    pub foreign_token_rejections: u64,
    pub peak_live_holders: u64,
}

macro_rules! holder_ledger_add {
    ($ledger:expr, $field:ident, $amount:expr) => {{
        let ledger = &mut $ledger;
        let amount: u64 = $amount;
        if let Some(next) = ledger.$field.checked_add(amount) {
            ledger.$field = next;
        } else {
            ledger.$field = u64::MAX;
            ledger.saturated = true;
        }
    }};
}

macro_rules! holder_ledger_inc {
    ($ledger:expr, $field:ident) => {
        holder_ledger_add!($ledger, $field, 1_u64)
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HolderPhase {
    Active,
    Suspended,
    Exit,
    Statepoint,
    ExactGeneration,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CompactHolderCounts {
    total: u64,
    active: u64,
    suspended: u64,
    exit: u64,
    statepoint: u64,
    exact_generation: u64,
}

impl CompactHolderCounts {
    pub(super) fn total(self) -> u64 {
        self.total
    }

    pub(super) fn is_empty(self) -> bool {
        self.total == 0
    }

    pub(super) fn phases_checked(self) -> Option<u64> {
        self.active
            .checked_add(self.suspended)?
            .checked_add(self.exit)
            .and_then(|total| total.checked_add(self.statepoint))
            .and_then(|total| total.checked_add(self.exact_generation))
    }

    fn phase(self, phase: HolderPhase) -> u64 {
        match phase {
            HolderPhase::Active => self.active,
            HolderPhase::Suspended => self.suspended,
            HolderPhase::Exit => self.exit,
            HolderPhase::Statepoint => self.statepoint,
            HolderPhase::ExactGeneration => self.exact_generation,
        }
    }

    fn set_phase(&mut self, phase: HolderPhase, value: u64) {
        match phase {
            HolderPhase::Active => self.active = value,
            HolderPhase::Suspended => self.suspended = value,
            HolderPhase::Exit => self.exit = value,
            HolderPhase::Statepoint => self.statepoint = value,
            HolderPhase::ExactGeneration => self.exact_generation = value,
        }
    }

    pub(super) fn as_quiescence(self) -> BindingQuiescence {
        BindingQuiescence {
            active: self.active,
            suspended: self.suspended,
            exit_records: self.exit,
            statepoints: self.statepoint,
            exact_generation_references: self.exact_generation,
        }
    }
}

impl<P: CompactTokenPolicy> CompactTableInner<P> {
    fn check_current_entry_gate(&self, key: P::Key) -> Result<(), CompactTokenError> {
        let entry = self.entry(key)?;
        let route_index = entry.route_index as usize;
        let is_current = entry.state == BindingState::Current
            && self
                .routes
                .get(route_index)
                .is_some_and(|route| route.module == entry.module && route.current == Some(key));
        if is_current {
            Ok(())
        } else {
            Err(CompactTokenError::IllegalTransition)
        }
    }

    fn consume_holder_overflow_fault(&mut self, phase: HolderPhase) -> bool {
        if self.fault_next_holder_overflow == Some(phase) {
            self.fault_next_holder_overflow = None;
            true
        } else {
            false
        }
    }

    fn increment_holder(
        &mut self,
        key: P::Key,
        phase: HolderPhase,
    ) -> Result<(), CompactTokenError> {
        holder_ledger_inc!(self.holder_ledger, holder_acquire_attempts);
        let inject_overflow = self.consume_holder_overflow_fault(phase);
        let holders = self.entry(key)?.holders;
        let next_total = holders.total.checked_add(1);
        let next_live_holders = self.live_holder_count.checked_add(1);
        let next_phase = if inject_overflow {
            None
        } else {
            holders.phase(phase).checked_add(1)
        };
        let (Some(next_total), Some(next_phase), Some(next_live_holders)) =
            (next_total, next_phase, next_live_holders)
        else {
            holder_ledger_inc!(self.holder_ledger, holder_acquire_rejections);
            return Err(CompactTokenError::CounterOverflow);
        };
        let next_memory = match self.memory_ledger.with_holder_acquired::<P>(phase) {
            Ok(next) => next,
            Err(error) => {
                holder_ledger_inc!(self.holder_ledger, holder_acquire_rejections);
                return Err(error);
            }
        };
        let holders = &mut self.entry_mut(key)?.holders;
        holders.total = next_total;
        holders.set_phase(phase, next_phase);
        debug_assert_eq!(holders.phases_checked(), Some(holders.total));
        self.live_holder_count = next_live_holders;
        self.memory_ledger = next_memory;
        holder_ledger_inc!(self.holder_ledger, holder_acquires);
        self.holder_ledger.peak_live_holders =
            self.holder_ledger.peak_live_holders.max(next_live_holders);
        Ok(())
    }

    fn transfer_holder(
        &mut self,
        key: P::Key,
        from: HolderPhase,
        to: HolderPhase,
    ) -> Result<(), CompactTokenError> {
        let supported = matches!(
            (from, to),
            (HolderPhase::Active, HolderPhase::Suspended)
                | (HolderPhase::Suspended, HolderPhase::Active)
                | (HolderPhase::Active, HolderPhase::Exit)
        );
        if !supported {
            return Err(CompactTokenError::IllegalTransition);
        }
        holder_ledger_inc!(self.holder_ledger, holder_transfer_attempts);
        let inject_overflow = self.consume_holder_overflow_fault(to);
        let holders = self.entry(key)?.holders;
        let source = holders.phase(from);
        let next_destination = if inject_overflow {
            None
        } else {
            holders.phase(to).checked_add(1)
        };
        if source == 0 || next_destination.is_none() {
            holder_ledger_inc!(self.holder_ledger, holder_transfer_rejections);
            return Err(if next_destination.is_none() {
                CompactTokenError::CounterOverflow
            } else {
                CompactTokenError::IllegalTransition
            });
        }
        let next_memory = match self.memory_ledger.with_holder_transferred::<P>(from, to) {
            Ok(next) => next,
            Err(error) => {
                holder_ledger_inc!(self.holder_ledger, holder_transfer_rejections);
                return Err(error);
            }
        };
        let holders = &mut self.entry_mut(key)?.holders;
        holders.set_phase(from, source - 1);
        holders.set_phase(
            to,
            next_destination.expect("checked holder destination is present"),
        );
        debug_assert_eq!(holders.phases_checked(), Some(holders.total));
        self.memory_ledger = next_memory;
        holder_ledger_inc!(self.holder_ledger, holder_transfers);
        match (from, to) {
            (HolderPhase::Active, HolderPhase::Suspended) => {
                holder_ledger_inc!(self.holder_ledger, active_to_suspended)
            }
            (HolderPhase::Suspended, HolderPhase::Active) => {
                holder_ledger_inc!(self.holder_ledger, suspended_to_active)
            }
            (HolderPhase::Active, HolderPhase::Exit) => {
                holder_ledger_inc!(self.holder_ledger, active_to_exit)
            }
            _ => unreachable!("supported holder transition was classified above"),
        }
        Ok(())
    }

    fn decrement_holder(
        &mut self,
        key: P::Key,
        phase: HolderPhase,
    ) -> Result<bool, CompactTokenError> {
        let holders = self.entry(key)?.holders;
        let phase_value = holders.phase(phase);
        if phase_value == 0 || holders.total == 0 {
            return Err(CompactTokenError::IllegalTransition);
        }
        let next_live_holders = self
            .live_holder_count
            .checked_sub(1)
            .ok_or(CompactTokenError::IllegalTransition)?;
        let next_memory = self.memory_ledger.with_holder_released::<P>(phase)?;
        let should_reclaim = {
            let entry = self.entry_mut(key)?;
            entry.holders.set_phase(phase, phase_value - 1);
            entry.holders.total -= 1;
            debug_assert_eq!(entry.holders.phases_checked(), Some(entry.holders.total));
            entry.holders.total == 0 && entry.state == BindingState::Purging
        };
        self.live_holder_count = next_live_holders;
        self.memory_ledger = next_memory;
        Ok(should_reclaim)
    }
}

#[derive(Clone, Copy)]
enum OwnerTransfer {
    CreateStopped,
    ReleaseStopped,
}

fn transition_holder<P: CompactTokenPolicy>(
    table: &Arc<CompactTableShared<P>>,
    key: P::Key,
    from: HolderPhase,
    to: HolderPhase,
    owner: OwnerTransfer,
) -> Result<(), CompactTokenError> {
    let mut inner = lock(&table.inner);
    inner.transfer_holder(key, from, to)?;
    match owner {
        OwnerTransfer::CreateStopped => {
            holder_ledger_inc!(inner.holder_ledger, stopped_owners_created)
        }
        OwnerTransfer::ReleaseStopped => {
            holder_ledger_inc!(inner.holder_ledger, stopped_owners_released)
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ReleasedOwner {
    None,
    Stopped,
    Statepoint,
    ExactGeneration,
}

fn release_holder<P: CompactTokenPolicy>(
    table: &Arc<CompactTableShared<P>>,
    key: P::Key,
    phase: HolderPhase,
    owner: ReleasedOwner,
    foreign_token_rejection: bool,
) {
    let mut inner = lock(&table.inner);
    if foreign_token_rejection {
        holder_ledger_inc!(inner.holder_ledger, foreign_token_rejections);
    }
    let should_reclaim = inner
        .decrement_holder(key, phase)
        .expect("owned compact holder names its resident binding and phase");
    holder_ledger_inc!(inner.holder_ledger, holder_releases);
    match owner {
        ReleasedOwner::None => {}
        ReleasedOwner::Stopped => {
            holder_ledger_inc!(inner.holder_ledger, stopped_owners_released)
        }
        ReleasedOwner::Statepoint => {
            holder_ledger_inc!(inner.holder_ledger, statepoint_owners_released)
        }
        ReleasedOwner::ExactGeneration => {
            holder_ledger_inc!(inner.holder_ledger, exact_generation_owners_released)
        }
    }
    if should_reclaim {
        inner
            .reclaim(key)
            .expect("last compact holder reclaims its purging binding");
    }
}

pub(super) struct DirectOwned<P: CompactTokenPolicy> {
    table: Arc<CompactTableShared<P>>,
    key: P::Key,
}

impl<P: CompactTokenPolicy> DirectOwned<P> {
    fn new(table: &Arc<CompactTableShared<P>>, key: P::Key) -> Self {
        Self {
            table: Arc::clone(table),
            key,
        }
    }
}

/// Run-bound active authority for one exact compact binding.
///
/// The run-local marker makes active authority neither `Send` nor `Sync`.
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::Compact16ActiveLease;
///
/// fn requires_send<T: Send>() {}
/// requires_send::<Compact16ActiveLease<'static>>();
/// ```
pub struct CompactActiveLease<'run, P: CompactTokenPolicy> {
    table: &'run CompactCodeBindingTable<P>,
    key: P::Key,
    armed: bool,
    _run_local: PhantomData<Rc<()>>,
}

impl<P: CompactTokenPolicy> fmt::Debug for CompactActiveLease<'_, P> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompactActiveLease")
            .field("policy", &P::NAME)
            .field("slot", &P::slot(self.key))
            .finish_non_exhaustive()
    }
}

impl<P: CompactTokenPolicy> CompactActiveLease<'_, P> {
    pub fn acquire_statepoint(&self) -> Result<CompactStatepointLease<P>, CompactTokenError> {
        let mut table = lock(&self.table.shared.inner);
        if !matches!(
            table.entry(self.key)?.state,
            BindingState::Current | BindingState::Old
        ) {
            return Err(CompactTokenError::IllegalTransition);
        }
        table.increment_holder(self.key, HolderPhase::Statepoint)?;
        holder_ledger_inc!(table.holder_ledger, statepoint_owners_created);
        drop(table);
        Ok(CompactStatepointLease {
            owner: Some(DirectOwned::new(&self.table.shared, self.key)),
            _not_sync: PhantomData,
        })
    }

    /// Derives exact-generation authority from existing execution authority.
    ///
    /// A cloneable [`CompactBindingRef`] cannot mint this lease. That keeps old
    /// navigation handles from extending code lifetime after reload or purge.
    pub fn acquire_exact_generation_reference(
        &self,
    ) -> Result<CompactExactGenerationLease<P>, CompactTokenError> {
        let mut table = lock(&self.table.shared.inner);
        if !matches!(
            table.entry(self.key)?.state,
            BindingState::Current | BindingState::Old
        ) {
            return Err(CompactTokenError::IllegalTransition);
        }
        table.increment_holder(self.key, HolderPhase::ExactGeneration)?;
        holder_ledger_inc!(table.holder_ledger, exact_generation_owners_created);
        drop(table);
        Ok(CompactExactGenerationLease {
            owner: Some(DirectOwned::new(&self.table.shared, self.key)),
            _not_sync: PhantomData,
        })
    }

    fn transition(&self, next: HolderPhase, owner: OwnerTransfer) -> Result<(), CompactTokenError> {
        transition_holder(
            &self.table.shared,
            self.key,
            HolderPhase::Active,
            next,
            owner,
        )
    }
}

impl<P: CompactTokenPolicy> Drop for CompactActiveLease<'_, P> {
    fn drop(&mut self) {
        if self.armed {
            release_holder(
                &self.table.shared,
                self.key,
                HolderPhase::Active,
                ReleasedOwner::None,
                false,
            );
        }
    }
}

pub type Compact16ActiveLease<'run> = CompactActiveLease<'run, Compact16TokenPolicy>;
pub type Wide24ActiveLease<'run> = CompactActiveLease<'run, Wide24TokenPolicy>;

/// Move-only direct stopped authority that may cross scheduler ownership.
///
/// It is `Send` but deliberately not `Sync`.
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::Compact16SuspendedLease;
///
/// fn requires_sync<T: Sync>() {}
/// requires_sync::<Compact16SuspendedLease>();
/// ```
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::Compact16SuspendedLease;
///
/// let _ = Compact16SuspendedLease {};
/// ```
pub struct CompactSuspendedLease<P: CompactTokenPolicy> {
    owner: Option<DirectOwned<P>>,
    _not_sync: PhantomData<Cell<()>>,
}

/// Move-only direct exit authority.
///
/// It is `Send` but deliberately not `Sync`.
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::Compact16ExitLease;
///
/// fn requires_sync<T: Sync>() {}
/// requires_sync::<Compact16ExitLease>();
/// ```
pub struct CompactExitLease<P: CompactTokenPolicy> {
    owner: Option<DirectOwned<P>>,
    _not_sync: PhantomData<Cell<()>>,
}

pub type Compact16SuspendedLease = CompactSuspendedLease<Compact16TokenPolicy>;
pub type Wide24SuspendedLease = CompactSuspendedLease<Wide24TokenPolicy>;
pub type Compact16ExitLease = CompactExitLease<Compact16TokenPolicy>;
pub type Wide24ExitLease = CompactExitLease<Wide24TokenPolicy>;

macro_rules! impl_direct_stopped_transfers {
    ($policy:ty) => {
        impl CompactActiveLease<'_, $policy> {
            pub fn suspend(mut self) -> Result<CompactSuspendedLease<$policy>, CompactTokenError> {
                self.transition(HolderPhase::Suspended, OwnerTransfer::CreateStopped)?;
                let owner = DirectOwned::new(&self.table.shared, self.key);
                self.armed = false;
                Ok(CompactSuspendedLease {
                    owner: Some(owner),
                    _not_sync: PhantomData,
                })
            }

            pub fn into_exit(mut self) -> Result<CompactExitLease<$policy>, CompactTokenError> {
                self.transition(HolderPhase::Exit, OwnerTransfer::CreateStopped)?;
                let owner = DirectOwned::new(&self.table.shared, self.key);
                self.armed = false;
                Ok(CompactExitLease {
                    owner: Some(owner),
                    _not_sync: PhantomData,
                })
            }
        }
    };
}

impl_direct_stopped_transfers!(Compact16TokenPolicy);
impl_direct_stopped_transfers!(Wide24TokenPolicy);

impl<P: CompactTokenPolicy> CompactSuspendedLease<P> {
    /// Transfers existing authority back into an active run.
    ///
    /// Resume intentionally bypasses current-entry and table-lifecycle gates:
    /// a stopped owner may resume while its exact binding drains purge or VM
    /// close. It does not create a new holder.
    pub fn resume<'run>(
        mut self,
        table: &'run CompactCodeBindingTable<P>,
    ) -> Result<CompactActiveLease<'run, P>, CompactTokenError> {
        let owner = self.owner.take().expect("stopped lease retains one owner");
        if !Arc::ptr_eq(&owner.table, &table.shared) {
            release_holder(
                &owner.table,
                owner.key,
                HolderPhase::Suspended,
                ReleasedOwner::Stopped,
                true,
            );
            return Err(CompactTokenError::ForeignToken);
        }
        if let Err(error) = transition_holder(
            &owner.table,
            owner.key,
            HolderPhase::Suspended,
            HolderPhase::Active,
            OwnerTransfer::ReleaseStopped,
        ) {
            release_holder(
                &owner.table,
                owner.key,
                HolderPhase::Suspended,
                ReleasedOwner::Stopped,
                false,
            );
            return Err(error);
        }
        let key = owner.key;
        drop(owner);
        Ok(CompactActiveLease {
            table,
            key,
            armed: true,
            _run_local: PhantomData,
        })
    }

    pub fn materialize(self) {
        drop(self);
    }
}

impl<P: CompactTokenPolicy> Drop for CompactSuspendedLease<P> {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            release_holder(
                &owner.table,
                owner.key,
                HolderPhase::Suspended,
                ReleasedOwner::Stopped,
                false,
            );
        }
    }
}

impl<P: CompactTokenPolicy> CompactExitLease<P> {
    pub fn consume(self) {
        drop(self);
    }
}

impl<P: CompactTokenPolicy> Drop for CompactExitLease<P> {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            release_holder(
                &owner.table,
                owner.key,
                HolderPhase::Exit,
                ReleasedOwner::Stopped,
                false,
            );
        }
    }
}

/// Move-only exact statepoint authority derived from an active generation.
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::Compact16StatepointLease;
///
/// fn requires_clone<T: Clone>() {}
/// requires_clone::<Compact16StatepointLease>();
/// ```
pub struct CompactStatepointLease<P: CompactTokenPolicy> {
    owner: Option<DirectOwned<P>>,
    _not_sync: PhantomData<Cell<()>>,
}

/// Move-only exact-generation authority derived from an active generation.
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::Compact16ExactGenerationLease;
///
/// fn requires_clone<T: Clone>() {}
/// requires_clone::<Compact16ExactGenerationLease>();
/// ```
pub struct CompactExactGenerationLease<P: CompactTokenPolicy> {
    owner: Option<DirectOwned<P>>,
    _not_sync: PhantomData<Cell<()>>,
}

pub type Compact16StatepointLease = CompactStatepointLease<Compact16TokenPolicy>;
pub type Wide24StatepointLease = CompactStatepointLease<Wide24TokenPolicy>;
pub type Heap8StatepointLease = CompactStatepointLease<Heap8TokenPolicy>;
pub type Compact16ExactGenerationLease = CompactExactGenerationLease<Compact16TokenPolicy>;
pub type Wide24ExactGenerationLease = CompactExactGenerationLease<Wide24TokenPolicy>;
pub type Heap8ExactGenerationLease = CompactExactGenerationLease<Heap8TokenPolicy>;

impl<P: CompactTokenPolicy> CompactStatepointLease<P> {
    pub fn release(self) {
        drop(self);
    }
}

impl<P: CompactTokenPolicy> Drop for CompactStatepointLease<P> {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            release_holder(
                &owner.table,
                owner.key,
                HolderPhase::Statepoint,
                ReleasedOwner::Statepoint,
                false,
            );
        }
    }
}

impl<P: CompactTokenPolicy> CompactExactGenerationLease<P> {
    pub fn release(self) {
        drop(self);
    }
}

impl<P: CompactTokenPolicy> Drop for CompactExactGenerationLease<P> {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            release_holder(
                &owner.table,
                owner.key,
                HolderPhase::ExactGeneration,
                ReleasedOwner::ExactGeneration,
                false,
            );
        }
    }
}

impl<P: CompactTokenPolicy> CompactCodeBindingTable<P> {
    pub fn enter<'run>(
        &'run self,
        binding: &CompactBindingRef<P>,
    ) -> Result<CompactActiveLease<'run, P>, CompactTokenError> {
        let key = self.authenticate(binding)?;
        self.acquire_current_key(key)
    }

    pub fn enter_current<'run>(
        &'run self,
        module: super::super::ModuleId,
    ) -> Result<CompactActiveLease<'run, P>, CompactTokenError> {
        let mut table = lock(&self.shared.inner);
        table.check_table_gate()?;
        let key = table
            .routes
            .iter()
            .find(|route| route.module == module)
            .and_then(|route| route.current)
            .ok_or(CompactTokenError::BindingUnavailable)?;
        self.acquire_current_key_locked(&mut table, key)
    }

    fn acquire_current_key<'run>(
        &'run self,
        key: P::Key,
    ) -> Result<CompactActiveLease<'run, P>, CompactTokenError> {
        let mut table = lock(&self.shared.inner);
        table.check_table_gate()?;
        self.acquire_current_key_locked(&mut table, key)
    }

    fn acquire_current_key_locked<'run>(
        &'run self,
        table: &mut CompactTableInner<P>,
        key: P::Key,
    ) -> Result<CompactActiveLease<'run, P>, CompactTokenError> {
        table.check_current_entry_gate(key)?;
        table.increment_holder(key, HolderPhase::Active)?;
        Ok(CompactActiveLease {
            table: self,
            key,
            armed: true,
            _run_local: PhantomData,
        })
    }

    pub fn binding_quiescence(&self, binding: &CompactBindingRef<P>) -> Option<BindingQuiescence> {
        let key = self.authenticate(binding).ok()?;
        lock(&self.shared.inner)
            .entry(key)
            .ok()
            .map(|entry| entry.holders.as_quiescence())
    }

    #[doc(hidden)]
    pub fn fault_next_active_increment_overflow(&self) {
        lock(&self.shared.inner).fault_next_holder_overflow = Some(HolderPhase::Active);
    }

    #[doc(hidden)]
    pub fn fault_next_suspended_increment_overflow(&self) {
        lock(&self.shared.inner).fault_next_holder_overflow = Some(HolderPhase::Suspended);
    }

    #[doc(hidden)]
    pub fn fault_next_exit_increment_overflow(&self) {
        lock(&self.shared.inner).fault_next_holder_overflow = Some(HolderPhase::Exit);
    }
}
