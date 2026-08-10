//! Process-heap authority for the temporary legacy family bridge.

use std::marker::PhantomData;

use dreamvm_term::external_manifest::ExternalLeaseKind;
use dreamvm_term::{
    LegacyFamilyBridge, LegacyFamilyObligation, MigrationTermFamily, OffHeapTerm, Term,
};

use crate::migration_authority::MigrationHeapAuthority;

/// Why a current owner cannot enter the requested legacy bridge state.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyAdmissionFailure {
    /// The input is an immediate word and therefore owns no legacy storage.
    ImmediateHasNoOwner,
    /// A process-resident HAMT has an immutable shared interior and must detach.
    ProcessHamtRequiresDetachment,
}

/// Failed legacy-owner admission that returns the unconsumed input.
#[doc(hidden)]
pub struct LegacyAdmissionError<T> {
    reason: LegacyAdmissionFailure,
    owner: T,
}

impl<T> LegacyAdmissionError<T> {
    /// Stable reason the owner was rejected.
    #[must_use]
    pub const fn reason(&self) -> LegacyAdmissionFailure {
        self.reason
    }

    /// Recover the input whose ownership never entered the bridge.
    #[must_use]
    pub fn into_owner(self) -> T {
        self.owner
    }
}

impl<T> std::fmt::Debug for LegacyAdmissionError<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LegacyAdmissionError")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// Move-only legacy owner admitted to one process heap.
///
/// This wrapper deliberately has no `Clone` implementation. The scoped bridge
/// performs the explicit family-dispatched owner clone and release operations.
/// Ordinary field drop remains the exactly-once fallback if execution unwinds
/// or the caller does not request an observable release operation.
///
/// ```compile_fail
/// use dreamvm_gc::ProcessHeap;
/// use dreamvm_term::Term;
///
/// let mut heap = ProcessHeap::new();
/// heap.with_family_migration_scope(|mut scope| {
///     let owner = scope
///         .admit_process_owner(Term::tuple1(Term::int(1)))
///         .unwrap();
///     let duplicate = owner.clone();
///     # drop(duplicate);
/// });
/// ```
///
/// Its fresh scope brand also prevents the owner from escaping the callback:
///
/// ```compile_fail
/// use dreamvm_gc::ProcessHeap;
/// use dreamvm_term::Term;
///
/// let mut heap = ProcessHeap::new();
/// let escaped = heap.with_family_migration_scope(|mut scope| {
///     scope
///         .admit_process_owner(Term::tuple1(Term::int(1)))
///         .unwrap()
/// });
/// drop(escaped);
/// ```
#[doc(hidden)]
#[derive(Debug)]
#[repr(transparent)]
pub struct LegacyProcessTerm<'scope> {
    term: Term,
    _scope: ScopeBrand<'scope>,
}

impl LegacyProcessTerm<'_> {
    /// Borrow the admitted owning term without duplicating ownership.
    #[must_use]
    pub const fn as_term(&self) -> &Term {
        &self.term
    }

    /// Exact legacy family represented by this owner.
    #[must_use]
    pub fn family(&self) -> MigrationTermFamily {
        LegacyFamilyBridge::claim_for_process_heap().classify(&self.term)
    }

    /// Remaining clone, drop, trace, or manifest work for this family.
    #[must_use]
    pub fn obligation(&self) -> LegacyFamilyObligation {
        self.family().obligation()
    }

    /// Future external manifest kind required by this leaf, if any.
    ///
    /// This is a classification result only. This proof packet does not attach
    /// a production manifest table or acquire a lease.
    #[must_use]
    pub fn future_manifest_kind(&self) -> Option<ExternalLeaseKind> {
        match self.obligation() {
            LegacyFamilyObligation::ExternalManifest(kind) => Some(kind.lease_kind()),
            LegacyFamilyObligation::ImmediateNoOwner
            | LegacyFamilyObligation::OwningWordOnly
            | LegacyFamilyObligation::TraceChildSlots
            | LegacyFamilyObligation::DetachedOnly => None,
        }
    }
}

/// Move-only heap-independent owner for a detached legacy family.
///
/// A detached HAMT can enter this wrapper, but it never gains a process trace
/// operation. Its immutable interior remains owned by the detached carrier.
/// Ordinary field drop remains the exactly-once fallback during unwinding.
#[doc(hidden)]
#[derive(Debug)]
#[repr(transparent)]
pub struct LegacyDetachedTerm<'scope> {
    term: OffHeapTerm,
    _scope: ScopeBrand<'scope>,
}

impl LegacyDetachedTerm<'_> {
    /// Borrow the detached legacy term without duplicating ownership.
    #[must_use]
    pub fn as_term(&self) -> &Term {
        self.term.as_term()
    }

    /// Exact legacy family represented by this detached owner.
    #[must_use]
    pub fn family(&self) -> MigrationTermFamily {
        LegacyFamilyBridge::claim_for_process_heap().classify(self.term.as_term())
    }

    /// Remaining clone, drop, trace, or manifest work for this family.
    #[must_use]
    pub fn obligation(&self) -> LegacyFamilyObligation {
        self.family().obligation()
    }

    /// Future manifest carrier kind for this detached owner.
    ///
    /// Binary, resource, and magic leaves keep their precise payload kind.
    /// Other legacy owners, including a detached HAMT, use the migration-only
    /// detached-legacy carrier class. This classification does not claim that
    /// the production attachment table already owns a lease.
    #[must_use]
    pub fn future_manifest_kind(&self) -> ExternalLeaseKind {
        match self.obligation() {
            LegacyFamilyObligation::ExternalManifest(kind) => kind.lease_kind(),
            LegacyFamilyObligation::OwningWordOnly
            | LegacyFamilyObligation::TraceChildSlots
            | LegacyFamilyObligation::DetachedOnly => ExternalLeaseKind::DetachedLegacy,
            LegacyFamilyObligation::ImmediateNoOwner => {
                unreachable!("detached legacy admission rejects immediates")
            }
        }
    }
}

/// Exclusive safe-heap scope for legacy owner admission and tracing.
///
/// [`ProcessHeap::with_family_migration_scope`](crate::ProcessHeap::with_family_migration_scope)
/// creates a fresh invariant brand for each callback. An admitted owner cannot
/// escape that callback or enter a different heap's scope:
///
/// ```compile_fail
/// use dreamvm_gc::ProcessHeap;
/// use dreamvm_term::Term;
///
/// let mut first_heap = ProcessHeap::new();
/// let mut second_heap = ProcessHeap::new();
/// first_heap.with_family_migration_scope(|mut first| {
///     let mut owner = first
///         .admit_process_owner(Term::tuple1(Term::int(1)))
///         .unwrap();
///     second_heap.with_family_migration_scope(|mut second| {
///         second.trace_process_children(&mut owner, &mut |_| {});
///     });
/// });
/// ```
#[doc(hidden)]
pub struct FamilyMigrationScope<'heap, 'scope> {
    _authority: &'heap mut MigrationHeapAuthority,
    bridge: LegacyFamilyBridge,
    _scope: ScopeBrand<'scope>,
}

type ScopeBrand<'scope> = PhantomData<fn(&'scope mut ()) -> &'scope mut ()>;

impl<'heap, 'scope> FamilyMigrationScope<'heap, 'scope> {
    pub(crate) fn new(authority: &'heap mut MigrationHeapAuthority) -> Self {
        Self {
            _authority: authority,
            bridge: LegacyFamilyBridge::claim_for_process_heap(),
            _scope: PhantomData,
        }
    }

    /// Admit an existing owning term to the process-resident legacy bridge.
    ///
    /// Immediates are not owners. HAMTs are rejected because their shared
    /// interiors cannot expose process pointers for collector rewriting.
    ///
    /// # Errors
    ///
    /// Returns the unconsumed term with
    /// [`LegacyAdmissionFailure::ImmediateHasNoOwner`] for an immediate or
    /// [`LegacyAdmissionFailure::ProcessHamtRequiresDetachment`] for a HAMT.
    pub fn admit_process_owner(
        &mut self,
        term: Term,
    ) -> Result<LegacyProcessTerm<'scope>, LegacyAdmissionError<Term>> {
        match self.bridge.classify(&term) {
            MigrationTermFamily::Immediate => Err(LegacyAdmissionError {
                reason: LegacyAdmissionFailure::ImmediateHasNoOwner,
                owner: term,
            }),
            MigrationTermFamily::HamtMap => Err(LegacyAdmissionError {
                reason: LegacyAdmissionFailure::ProcessHamtRequiresDetachment,
                owner: term,
            }),
            MigrationTermFamily::Cons
            | MigrationTermFamily::BigInt
            | MigrationTermFamily::Float
            | MigrationTermFamily::Ref
            | MigrationTermFamily::MagicRef
            | MigrationTermFamily::Fun
            | MigrationTermFamily::Port
            | MigrationTermFamily::Resource
            | MigrationTermFamily::Pid
            | MigrationTermFamily::Tuple
            | MigrationTermFamily::FlatMap
            | MigrationTermFamily::Binary
            | MigrationTermFamily::BitBinary
            | MigrationTermFamily::MatchContext
            | MigrationTermFamily::NativeRecord => Ok(LegacyProcessTerm {
                term,
                _scope: PhantomData,
            }),
        }
    }

    /// Admit an already detached heap owner to the legacy manifest bridge.
    ///
    /// Every heap-backed family is valid here, including a HAMT. An immediate
    /// still owns nothing and is returned unchanged on rejection.
    ///
    /// # Errors
    ///
    /// Returns the unconsumed owner with
    /// [`LegacyAdmissionFailure::ImmediateHasNoOwner`] for an immediate.
    pub fn admit_detached_owner(
        &mut self,
        term: OffHeapTerm,
    ) -> Result<LegacyDetachedTerm<'scope>, LegacyAdmissionError<OffHeapTerm>> {
        match self.bridge.classify(term.as_term()) {
            MigrationTermFamily::Immediate => Err(LegacyAdmissionError {
                reason: LegacyAdmissionFailure::ImmediateHasNoOwner,
                owner: term,
            }),
            MigrationTermFamily::Cons
            | MigrationTermFamily::BigInt
            | MigrationTermFamily::Float
            | MigrationTermFamily::Ref
            | MigrationTermFamily::MagicRef
            | MigrationTermFamily::Fun
            | MigrationTermFamily::Port
            | MigrationTermFamily::Resource
            | MigrationTermFamily::Pid
            | MigrationTermFamily::Tuple
            | MigrationTermFamily::FlatMap
            | MigrationTermFamily::HamtMap
            | MigrationTermFamily::Binary
            | MigrationTermFamily::BitBinary
            | MigrationTermFamily::MatchContext
            | MigrationTermFamily::NativeRecord => Ok(LegacyDetachedTerm {
                term,
                _scope: PhantomData,
            }),
        }
    }

    /// Clone one process owner through the explicit legacy family dispatch.
    #[must_use]
    pub fn clone_process_owner(
        &mut self,
        owner: &LegacyProcessTerm<'scope>,
    ) -> LegacyProcessTerm<'scope> {
        match owner.family() {
            MigrationTermFamily::Cons
            | MigrationTermFamily::BigInt
            | MigrationTermFamily::Float
            | MigrationTermFamily::Ref
            | MigrationTermFamily::MagicRef
            | MigrationTermFamily::Fun
            | MigrationTermFamily::Port
            | MigrationTermFamily::Resource
            | MigrationTermFamily::Pid
            | MigrationTermFamily::Tuple
            | MigrationTermFamily::FlatMap
            | MigrationTermFamily::Binary
            | MigrationTermFamily::BitBinary
            | MigrationTermFamily::MatchContext
            | MigrationTermFamily::NativeRecord => LegacyProcessTerm {
                term: owner.term.clone(),
                _scope: PhantomData,
            },
            MigrationTermFamily::Immediate | MigrationTermFamily::HamtMap => {
                unreachable!("process admission excluded this family")
            }
        }
    }

    /// Release one process owner through the explicit legacy family dispatch.
    ///
    /// This operation makes the family-dispatched release point observable.
    /// Dropping the move-only wrapper normally or during unwinding performs
    /// the same exactly-once field drop without requiring a live scope.
    pub fn release_process_owner(&mut self, owner: LegacyProcessTerm<'scope>) {
        match owner.family() {
            MigrationTermFamily::Cons
            | MigrationTermFamily::BigInt
            | MigrationTermFamily::Float
            | MigrationTermFamily::Ref
            | MigrationTermFamily::MagicRef
            | MigrationTermFamily::Fun
            | MigrationTermFamily::Port
            | MigrationTermFamily::Resource
            | MigrationTermFamily::Pid
            | MigrationTermFamily::Tuple
            | MigrationTermFamily::FlatMap
            | MigrationTermFamily::Binary
            | MigrationTermFamily::BitBinary
            | MigrationTermFamily::MatchContext
            | MigrationTermFamily::NativeRecord => drop(owner.term),
            MigrationTermFamily::Immediate | MigrationTermFamily::HamtMap => {
                unreachable!("process admission excluded this family")
            }
        }
    }

    /// Clone one heap-independent owner through explicit family dispatch.
    #[must_use]
    pub fn clone_detached_owner(
        &mut self,
        owner: &LegacyDetachedTerm<'scope>,
    ) -> LegacyDetachedTerm<'scope> {
        match owner.family() {
            MigrationTermFamily::Cons
            | MigrationTermFamily::BigInt
            | MigrationTermFamily::Float
            | MigrationTermFamily::Ref
            | MigrationTermFamily::MagicRef
            | MigrationTermFamily::Fun
            | MigrationTermFamily::Port
            | MigrationTermFamily::Resource
            | MigrationTermFamily::Pid
            | MigrationTermFamily::Tuple
            | MigrationTermFamily::FlatMap
            | MigrationTermFamily::HamtMap
            | MigrationTermFamily::Binary
            | MigrationTermFamily::BitBinary
            | MigrationTermFamily::MatchContext
            | MigrationTermFamily::NativeRecord => LegacyDetachedTerm {
                term: owner.term.clone(),
                _scope: PhantomData,
            },
            MigrationTermFamily::Immediate => {
                unreachable!("detached admission excluded this family")
            }
        }
    }

    /// Release one heap-independent owner through explicit family dispatch.
    ///
    /// This operation is not required for safety. Ordinary wrapper drop remains
    /// the unwind-safe exactly-once fallback.
    pub fn release_detached_owner(&mut self, owner: LegacyDetachedTerm<'scope>) {
        match owner.family() {
            MigrationTermFamily::Cons
            | MigrationTermFamily::BigInt
            | MigrationTermFamily::Float
            | MigrationTermFamily::Ref
            | MigrationTermFamily::MagicRef
            | MigrationTermFamily::Fun
            | MigrationTermFamily::Port
            | MigrationTermFamily::Resource
            | MigrationTermFamily::Pid
            | MigrationTermFamily::Tuple
            | MigrationTermFamily::FlatMap
            | MigrationTermFamily::HamtMap
            | MigrationTermFamily::Binary
            | MigrationTermFamily::BitBinary
            | MigrationTermFamily::MatchContext
            | MigrationTermFamily::NativeRecord => drop(owner.term),
            MigrationTermFamily::Immediate => {
                unreachable!("detached admission excluded this family")
            }
        }
    }

    /// Visit every mutable interior slot of one admitted process owner.
    ///
    /// A child-slot borrow cannot escape the callback or the heap scope:
    ///
    /// ```compile_fail
    /// use dreamvm_gc::ProcessHeap;
    /// use dreamvm_term::Term;
    ///
    /// let mut heap = ProcessHeap::new();
    /// heap.with_family_migration_scope(|mut scope| {
    ///     let mut owner = scope
    ///         .admit_process_owner(Term::tuple1(Term::int(1)))
    ///         .unwrap();
    ///     let mut escaped = None;
    ///     scope.trace_process_children(&mut owner, &mut |slot| escaped = Some(slot));
    /// });
    /// ```
    ///
    /// # Panics
    ///
    /// Panics only if an internal bridge bug violates the branded process
    /// owner's admission invariant.
    pub fn trace_process_children(
        &mut self,
        owner: &mut LegacyProcessTerm<'scope>,
        visit: &mut dyn FnMut(&mut Term),
    ) {
        self.bridge
            .visit_process_child_slots(&mut owner.term, visit)
            .expect("process admission guarantees a traceable legacy family");
    }
}

const _: () = {
    assert!(std::mem::size_of::<LegacyProcessTerm<'static>>() == std::mem::size_of::<Term>());
    assert!(
        std::mem::size_of::<LegacyDetachedTerm<'static>>() == std::mem::size_of::<OffHeapTerm>()
    );
};

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use std::any::Any;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use dreamvm_term::{ErasedResource, ReprView, ResourceRef};

    use super::*;
    use crate::ProcessHeap;

    struct CountingResource(AtomicBool);

    impl ErasedResource for CountingResource {
        fn is_closed(&self) -> bool {
            self.0.load(Ordering::Relaxed)
        }

        fn force_close(&self) {
            self.0.store(true, Ordering::Relaxed);
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    #[test]
    fn process_hamt_rejects_and_detached_hamt_admits() {
        let mut heap = ProcessHeap::new();
        heap.with_family_migration_scope(|mut scope| {
            let hamt = Term::hamt_map(std::iter::once((Term::int(1), Term::int(2))).collect());
            let ReprView::HamtMap(before) = hamt.view() else {
                unreachable!("constructor selected a HAMT")
            };
            let before = std::ptr::from_ref(before);

            let error = scope
                .admit_process_owner(hamt)
                .expect_err("process HAMT must not hide future migrated words");
            assert_eq!(
                error.reason(),
                LegacyAdmissionFailure::ProcessHamtRequiresDetachment
            );
            let hamt = error.into_owner();
            let ReprView::HamtMap(after) = hamt.view() else {
                unreachable!("rejected owner remains a HAMT")
            };
            assert!(
                std::ptr::eq(before, after),
                "rejection must return the identical unconsumed HAMT owner"
            );
            let detached = scope
                .admit_detached_owner(OffHeapTerm::detach(&hamt))
                .expect("heap-independent HAMT is an admissible detached carrier");
            assert_eq!(detached.family(), MigrationTermFamily::HamtMap);
            assert_eq!(detached.obligation(), LegacyFamilyObligation::DetachedOnly);
            assert_eq!(
                detached.future_manifest_kind(),
                ExternalLeaseKind::DetachedLegacy
            );
            scope.release_detached_owner(detached);
        });
    }

    #[test]
    fn process_scope_traces_every_admitted_child_slot() {
        let mut heap = ProcessHeap::new();
        heap.with_family_migration_scope(|mut scope| {
            let mut owner = scope
                .admit_process_owner(Term::tuple2(Term::int(1), Term::int(2)))
                .expect("tuple is a traceable legacy process owner");
            let mut visits = 0;
            scope.trace_process_children(&mut owner, &mut |slot| {
                visits += 1;
                *slot = Term::int(9);
            });
            assert_eq!(visits, 2);
            assert_eq!(owner.as_term(), &Term::tuple2(Term::int(9), Term::int(9)));
            scope.release_process_owner(owner);
        });
    }

    #[test]
    fn explicit_clone_and_release_preserve_resource_cardinality() {
        let inner: Arc<dyn ErasedResource> = Arc::new(CountingResource(AtomicBool::new(false)));
        let handle = ResourceRef::from_erased(inner, "test::CountingResource");
        let term = Term::resource(handle.clone());
        assert_eq!(handle.strong_count(), 2);

        let mut heap = ProcessHeap::new();
        heap.with_family_migration_scope(|mut scope| {
            let owner = scope
                .admit_process_owner(term)
                .expect("resource is a legacy process owner");
            assert_eq!(
                owner.future_manifest_kind(),
                Some(ExternalLeaseKind::Resource)
            );
            let clone = scope.clone_process_owner(&owner);
            assert_eq!(handle.strong_count(), 3);
            scope.release_process_owner(clone);
            assert_eq!(handle.strong_count(), 2);
            scope.release_process_owner(owner);
        });
        assert_eq!(handle.strong_count(), 1);
    }

    #[test]
    fn ordinary_wrapper_drop_releases_owner_during_unwind() {
        let inner: Arc<dyn ErasedResource> = Arc::new(CountingResource(AtomicBool::new(false)));
        let handle = ResourceRef::from_erased(inner, "test::UnwindResource");
        let mut heap = ProcessHeap::new();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            heap.with_family_migration_scope(|mut scope| {
                let _owner = scope
                    .admit_process_owner(Term::resource(handle.clone()))
                    .expect("resource is a legacy process owner");
                assert_eq!(handle.strong_count(), 2);
                panic!("exercise ordinary wrapper drop");
            });
        }));
        assert!(result.is_err());
        assert_eq!(handle.strong_count(), 1);
    }

    #[test]
    fn immediate_rejection_returns_the_unconsumed_word() {
        let mut heap = ProcessHeap::new();
        heap.with_family_migration_scope(|mut scope| {
            let error = scope
                .admit_process_owner(Term::int(7))
                .expect_err("immediate owns no legacy storage");
            assert_eq!(error.reason(), LegacyAdmissionFailure::ImmediateHasNoOwner);
            assert_eq!(error.into_owner(), Term::int(7));
        });
    }

    #[test]
    fn bridge_wrappers_and_current_safe_heap_layout_are_pinned() {
        assert_eq!(std::mem::size_of::<LegacyProcessTerm<'static>>(), 8);
        assert_eq!(std::mem::size_of::<LegacyDetachedTerm<'static>>(), 8);
        assert_eq!(std::mem::size_of::<ProcessHeap>(), 112);
    }

    #[test]
    fn detached_owner_remains_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<LegacyDetachedTerm<'static>>();
    }
}
