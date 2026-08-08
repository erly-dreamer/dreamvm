//! Pointer-sized stopped-owner challenger for the compact holder tournament.
//!
//! The outer token owns a unique heap cell containing the exact table `Arc`
//! and packed route key. This keeps drop and cross-VM authentication local to
//! the capability. It deliberately claims neither an allocation advantage nor
//! a total-memory advantage over the direct-owner candidates.

use core::fmt;
use core::marker::PhantomData;
#[cfg(target_pointer_width = "64")]
use core::mem::size_of;
use std::cell::Cell;

use super::super::super::Arc;
use super::super::{CompactCodeBindingTable, CompactTokenError, Heap8TokenPolicy};
use super::{
    CompactActiveLease, DirectOwned, HolderPhase, OwnerTransfer, ReleasedOwner, release_holder,
    transition_holder,
};

/// Run-bound active authority for the Heap8 candidate.
pub type Heap8ActiveLease<'run> = CompactActiveLease<'run, Heap8TokenPolicy>;

/// Pointer-sized move-only suspended authority.
///
/// The eight-byte claim covers this outer token on supported 64-bit targets.
/// Its unique allocation retains the exact table `Arc` and packed key, and
/// remains an explicit cost for the later tournament accounting slice.
///
/// It is `Send` but deliberately not `Sync` or `Clone`.
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::Heap8SuspendedLease;
///
/// fn requires_sync<T: Sync>() {}
/// requires_sync::<Heap8SuspendedLease>();
/// ```
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::Heap8SuspendedLease;
///
/// fn requires_clone<T: Clone>() {}
/// requires_clone::<Heap8SuspendedLease>();
/// ```
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::Heap8SuspendedLease;
///
/// let _ = Heap8SuspendedLease {};
/// ```
pub struct Heap8SuspendedLease {
    owner: Option<Box<DirectOwned<Heap8TokenPolicy>>>,
    _not_sync: PhantomData<Cell<()>>,
}

/// Pointer-sized move-only exit authority.
///
/// Exit kind remains outside this representation in RA-6 typed exit state.
/// The outer token is `Send` but deliberately not `Sync` or `Clone`.
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::Heap8ExitLease;
///
/// fn requires_sync<T: Sync>() {}
/// requires_sync::<Heap8ExitLease>();
/// ```
///
/// ```compile_fail
/// use dreamvm_jit_cranelift::Heap8ExitLease;
///
/// fn requires_clone<T: Clone>() {}
/// requires_clone::<Heap8ExitLease>();
/// ```
pub struct Heap8ExitLease {
    owner: Option<Box<DirectOwned<Heap8TokenPolicy>>>,
    _not_sync: PhantomData<Cell<()>>,
}

#[cfg(target_pointer_width = "64")]
const _: [(); 8] = [(); size_of::<Heap8SuspendedLease>()];
#[cfg(target_pointer_width = "64")]
const _: [(); 8] = [(); size_of::<Heap8ExitLease>()];

impl fmt::Debug for Heap8SuspendedLease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Heap8SuspendedLease")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for Heap8ExitLease {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Heap8ExitLease")
            .finish_non_exhaustive()
    }
}

impl CompactActiveLease<'_, Heap8TokenPolicy> {
    pub fn suspend(mut self) -> Result<Heap8SuspendedLease, CompactTokenError> {
        // Allocate before mutating holder state. If allocation cannot complete,
        // normal Rust allocation failure semantics apply while `self` still
        // owns the active phase. A later allocator experiment is out of scope.
        let owner = Box::new(DirectOwned::new(&self.table.shared, self.key));
        self.transition(HolderPhase::Suspended, OwnerTransfer::CreateStopped)?;
        self.armed = false;
        Ok(Heap8SuspendedLease {
            owner: Some(owner),
            _not_sync: PhantomData,
        })
    }

    pub fn into_exit(mut self) -> Result<Heap8ExitLease, CompactTokenError> {
        let owner = Box::new(DirectOwned::new(&self.table.shared, self.key));
        self.transition(HolderPhase::Exit, OwnerTransfer::CreateStopped)?;
        self.armed = false;
        Ok(Heap8ExitLease {
            owner: Some(owner),
            _not_sync: PhantomData,
        })
    }
}

impl Heap8SuspendedLease {
    /// Transfers this exact stopped authority back into its owning table.
    ///
    /// The heap cell carries allocation provenance, so a table with the same
    /// public identity is still rejected. Resume transfers one existing holder
    /// and intentionally remains available while purge or close drains it.
    pub fn resume<'run>(
        mut self,
        table: &'run CompactCodeBindingTable<Heap8TokenPolicy>,
    ) -> Result<Heap8ActiveLease<'run>, CompactTokenError> {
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

impl Drop for Heap8SuspendedLease {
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

impl Heap8ExitLease {
    pub fn consume(self) {
        drop(self);
    }
}

impl Drop for Heap8ExitLease {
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
