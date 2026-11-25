use crate::{account::Account, scope};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

/// Memory categories for [`VmAccounting`] allocation scopes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AllocationCategory {
    /// Process heaps, stacks, mailboxes, and other per-process memory.
    Processes,
    /// The atom table and atom names.
    Atom,
    /// Binary data.
    Binary,
    /// Loaded code and its metadata.
    Code,
    /// ETS tables.
    Ets,
    /// VM memory that belongs to none of the categories above.
    Other,
}

#[derive(Debug)]
struct Owner {
    accounts: [Account; 6],
    complete: AtomicBool,
    /// No origin slots were left, so this VM charges nothing and cannot answer.
    exhausted: bool,
}

/// One VM's accounts, one per [`AllocationCategory`].
///
/// Clones share the same accounts. Hand out [`AccountingContext`]s from
/// [`VmAccounting::context`] to the code that allocates for each category.
#[derive(Clone, Debug)]
pub struct VmAccounting(Arc<Owner>);

/// Live requested bytes per category, from [`VmAccounting::snapshot`].
///
/// Categories are read one after another, not atomically together, so a
/// snapshot taken while other threads allocate can mix slightly different
/// moments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllocationSnapshot {
    /// Bytes in [`AllocationCategory::Processes`].
    pub processes: usize,
    /// Bytes in every category except processes: atom, binary, code, ETS, and
    /// other.
    pub system: usize,
    /// Bytes in [`AllocationCategory::Atom`]; part of `system`.
    pub atom: usize,
    /// Bytes in [`AllocationCategory::Binary`]; part of `system`.
    pub binary: usize,
    /// Bytes in [`AllocationCategory::Code`]; part of `system`.
    pub code: usize,
    /// Bytes in [`AllocationCategory::Ets`]; part of `system`.
    pub ets: usize,
    /// `processes + system`.
    pub total: usize,
}

/// Why allocation accounting cannot answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountingError {
    /// [`Allocator::observe_global`](crate::Allocator::observe_global) found
    /// that this `Allocator` is not the installed global allocator, or a
    /// different instance was already confirmed, or a probe origin was
    /// unavailable.
    GlobalObservationUnavailable,
    /// [`VmAccounting::certify_complete_contexts`] has not been called, so the
    /// counts may be missing allocations made outside any scope.
    IncompleteContexts,
    /// The process has no free allocation origin left for this VM, so it
    /// cannot count its memory. See [`VmAccounting::try_new`].
    OriginsExhausted,
}

impl std::fmt::Display for AccountingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::GlobalObservationUnavailable => "global allocation observation unavailable",
            Self::IncompleteContexts => "runtime allocation contexts incomplete",
            Self::OriginsExhausted => "allocation origins exhausted",
        })
    }
}

impl std::error::Error for AccountingError {}

/// Proof that this crate's [`Allocator`](crate::Allocator) is the installed
/// global allocator. Obtained from
/// [`Allocator::observe_global`](crate::Allocator::observe_global) and
/// required by [`VmAccounting::certify_complete_contexts`].
#[derive(Clone, Copy, Debug)]
pub struct GlobalObservation {
    _private: (),
}

impl GlobalObservation {
    pub(crate) fn new() -> Self {
        Self { _private: () }
    }
}

impl VmAccounting {
    /// Creates empty accounts for every category. Snapshots are refused until
    /// [`certify_complete_contexts`](Self::certify_complete_contexts) is
    /// called.
    ///
    /// If the process has run out of allocation origins the VM still works,
    /// but charges nothing and [`snapshot`](Self::snapshot) answers
    /// [`AccountingError::OriginsExhausted`]. Use [`try_new`](Self::try_new)
    /// to learn that at creation.
    #[must_use]
    pub fn new() -> Self {
        Self::try_new().unwrap_or_else(|_| Self::exhausted())
    }

    /// Creates empty accounts for every category, each with its own
    /// allocation origin.
    ///
    /// # Errors
    ///
    /// [`AccountingError::OriginsExhausted`] when the origin table has too
    /// few free slots. Live accounts and retired slots with live blocks
    /// occupy the table.
    pub fn try_new() -> Result<Self, AccountingError> {
        scope::host_scope(|| {
            let lease = || Account::try_new().map_err(|_| AccountingError::OriginsExhausted);
            Ok(Self(Arc::new(Owner {
                accounts: [lease()?, lease()?, lease()?, lease()?, lease()?, lease()?],
                complete: AtomicBool::new(false),
                exhausted: false,
            })))
        })
    }

    fn exhausted() -> Self {
        scope::host_scope(|| {
            Self(Arc::new(Owner {
                accounts: std::array::from_fn(|_| Account::none()),
                complete: AtomicBool::new(false),
                exhausted: true,
            }))
        })
    }

    /// Returns a context that charges allocations to `category` when entered.
    #[must_use]
    pub fn context(&self, category: AllocationCategory) -> AccountingContext {
        AccountingContext {
            owner: self.clone(),
            category,
        }
    }

    /// Allows [`snapshot`](Self::snapshot) to report counts.
    ///
    /// Call this once the embedder has arranged for every VM allocation to
    /// happen inside a scope from this `VmAccounting`: construction, code
    /// loading, scheduling, native polls, and every category producer. Until
    /// then the counts would miss allocations, so `snapshot` refuses. The
    /// [`GlobalObservation`] shows the observing allocator is installed. This
    /// cannot be undone.
    pub fn certify_complete_contexts(&self, _observation: GlobalObservation) {
        self.0.complete.store(true, Ordering::Release);
    }

    /// Reports live requested bytes per category.
    ///
    /// # Errors
    ///
    /// [`AccountingError::IncompleteContexts`] until
    /// [`certify_complete_contexts`](Self::certify_complete_contexts) has been
    /// called, and [`AccountingError::OriginsExhausted`] for a VM that could
    /// not lease origins.
    pub fn snapshot(&self) -> Result<AllocationSnapshot, AccountingError> {
        if self.0.exhausted {
            return Err(AccountingError::OriginsExhausted);
        }
        if !self.0.complete.load(Ordering::Acquire) {
            return Err(AccountingError::IncompleteContexts);
        }
        let [processes, atom, binary, code, ets, other] =
            self.0.accounts.each_ref().map(Account::snapshot_bytes);
        // The counts are live requested bytes of disjoint allocations, so
        // their sum fits in the address space.
        let system = atom + binary + code + ets + other;
        Ok(AllocationSnapshot {
            processes,
            system,
            atom,
            binary,
            code,
            ets,
            total: processes + system,
        })
    }
}

impl Default for VmAccounting {
    fn default() -> Self {
        Self::new()
    }
}

/// A VM's account for one category, ready to be entered on any thread.
///
/// Get one from [`VmAccounting::context`] or [`capture_context`](crate::capture_context).
/// It can be cloned, sent to other threads, and kept after the VM shuts
/// down; its account stays valid as long as the context does.
#[derive(Clone, Debug)]
pub struct AccountingContext {
    owner: VmAccounting,
    category: AllocationCategory,
}

impl AccountingContext {
    /// Returns a context for another category of the same VM.
    ///
    /// Only allocations made while the new context is entered are charged to
    /// `category`; earlier allocations stay where they were charged.
    #[must_use]
    pub fn with_category(&self, category: AllocationCategory) -> Self {
        Self {
            owner: self.owner.clone(),
            category,
        }
    }

    /// The category this context charges.
    #[must_use]
    pub fn category(&self) -> AllocationCategory {
        self.category
    }

    /// Charges new allocations on this thread to this context until the guard
    /// is dropped, then restores the previous scope.
    ///
    /// Entering allocates nothing. See [`AccountingScopeGuard`](crate::AccountingScopeGuard)
    /// for the rules on dropping the guard.
    pub fn enter(&self) -> crate::AccountingScopeGuard {
        scope::enter_context(self.clone())
    }

    /// Runs `f` with this context entered, restoring the previous scope when
    /// `f` returns or unwinds.
    ///
    /// `f` must not suspend; enter again on each poll instead.
    pub fn with_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = self.enter();
        f()
    }

    pub(crate) fn account(&self) -> &Account {
        let [processes, atom, binary, code, ets, other] = &self.owner.0.accounts;
        match self.category {
            AllocationCategory::Processes => processes,
            AllocationCategory::Atom => atom,
            AllocationCategory::Binary => binary,
            AllocationCategory::Code => code,
            AllocationCategory::Ets => ets,
            AllocationCategory::Other => other,
        }
    }
}

/// Runs `f` charging to `category` of the current VM scope.
///
/// With no VM scope entered, `f` runs unchanged and its allocations stay
/// wherever they would have gone.
pub fn with_current_category<R>(category: AllocationCategory, f: impl FnOnce() -> R) -> R {
    match scope::capture_context() {
        Some(mut context) => {
            context.category = category;
            let _guard = scope::enter_context(context);
            f()
        }
        None => f(),
    }
}

/// An allocation account for a native actor or service cohort.
///
/// With [`Allocator`](crate::Allocator) installed globally, successful
/// allocations through it charge the active origin on the current thread.
/// Freeing a tracked block releases its charge on any thread. Entering an
/// account allocates nothing. [`Self::none`] supplies an unattributed scope.
#[derive(Clone, Debug)]
pub struct NativeAccount(Account);

impl NativeAccount {
    /// Leases an origin slot for this account.
    ///
    /// # Errors
    ///
    /// Returns [`AccountingError::OriginsExhausted`] when no origin slot is free.
    pub fn try_new() -> Result<Self, AccountingError> {
        Account::try_new()
            .map(Self)
            .map_err(|_| AccountingError::OriginsExhausted)
    }

    /// An unattributed handle (`slot == 0`) used when origin slots are exhausted.
    #[must_use]
    pub fn none() -> Self {
        Self(Account::none())
    }

    /// Raw `u16` origin slot identifier (`0` when unattributed).
    #[inline]
    #[must_use]
    pub fn slot(&self) -> u16 {
        self.0.slot()
    }

    /// Current live requested bytes attributed to this account.
    #[must_use]
    pub fn live_bytes(&self) -> usize {
        self.0.snapshot_bytes()
    }

    /// Makes this account the active origin until the guard drops.
    pub fn enter(&self) -> crate::AccountingScopeGuard {
        scope::enter_account(self.0.clone())
    }

    /// Runs `f` with this account entered, restoring the outer scope on return or unwind.
    pub fn with_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = self.enter();
        f()
    }
}

/// Reads the live bytes currently attributed to `slot` (`0` for `slot == 0` or out-of-range),
/// summing its 64 `128 B`-aligned stripes lock-free.
#[must_use]
pub fn origin_live_bytes(slot: u16) -> usize {
    if slot == 0 || usize::from(slot) > crate::account::MAX_ORIGINS {
        return 0;
    }
    let bytes = crate::account::live_bytes(slot);
    if bytes > isize::MAX as usize {
        0
    } else {
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{capture_context, test_global::GLOBAL};

    fn certified() -> VmAccounting {
        let accounting = VmAccounting::new();
        accounting.certify_complete_contexts(GLOBAL.observe_global().unwrap());
        accounting
    }

    fn hold(bytes: usize) -> Box<[u8]> {
        std::hint::black_box(vec![0_u8; bytes].into_boxed_slice())
    }

    #[test]
    fn snapshot_is_refused_until_certified() {
        let accounting = VmAccounting::new();
        assert_eq!(
            accounting.snapshot(),
            Err(AccountingError::IncompleteContexts)
        );
        accounting.certify_complete_contexts(GLOBAL.observe_global().unwrap());
        assert_eq!(accounting.snapshot().unwrap().total, 0);
    }

    #[test]
    fn snapshot_reports_each_category_and_the_system_and_total_sums() {
        let accounting = certified();
        let sizes = [
            (AllocationCategory::Processes, 16),
            (AllocationCategory::Atom, 1),
            (AllocationCategory::Binary, 32),
            (AllocationCategory::Code, 8),
            (AllocationCategory::Ets, 64),
            (AllocationCategory::Other, 3),
        ];
        let held: Vec<_> = sizes
            .iter()
            .map(|&(category, bytes)| accounting.context(category).with_scope(|| hold(bytes)))
            .collect();
        assert_eq!(
            accounting.snapshot().unwrap(),
            AllocationSnapshot {
                processes: 16,
                system: 1 + 32 + 8 + 64 + 3,
                atom: 1,
                binary: 32,
                code: 8,
                ets: 64,
                total: 16 + 1 + 32 + 8 + 64 + 3,
            }
        );
        drop(held);
        assert_eq!(accounting.snapshot().unwrap().total, 0);
    }

    #[test]
    fn current_category_switches_within_the_same_vm_and_restores() {
        let first = certified();
        let second = certified();
        let (process, binary) = first.context(AllocationCategory::Processes).with_scope(|| {
            let process = hold(16);
            let binary = with_current_category(AllocationCategory::Binary, || hold(32));
            assert_eq!(
                capture_context().unwrap().category(),
                AllocationCategory::Processes
            );
            (process, binary)
        });
        let code = second
            .context(AllocationCategory::Code)
            .with_scope(|| hold(8));
        assert!(capture_context().is_none());

        let snapshot = first.snapshot().unwrap();
        assert_eq!(
            (snapshot.processes, snapshot.binary, snapshot.total),
            (16, 32, 48)
        );
        assert_eq!(second.snapshot().unwrap().total, 8);

        let host = with_current_category(AllocationCategory::Atom, || hold(5));
        assert_eq!(host.len(), 5);
        assert_eq!(first.snapshot().unwrap(), snapshot);
        assert_eq!(second.snapshot().unwrap().total, 8);

        drop((process, binary, code, host));
        assert_eq!(first.snapshot().unwrap().total, 0);
        assert_eq!(second.snapshot().unwrap().total, 0);
    }

    #[test]
    fn guard_restores_the_previous_vm_after_nested_unwind() {
        let first = certified();
        let second = certified();
        let outer = first.context(AllocationCategory::Processes).enter();
        let _ = std::panic::catch_unwind(|| {
            let _inner = second.context(AllocationCategory::Processes).enter();
            panic!("nested scope unwind");
        });
        // The panic itself allocates inside the second VM's scope, and the
        // test harness keeps some of that, so compare deltas.
        let first_before = first.snapshot().unwrap().processes;
        let second_before = second.snapshot().unwrap().processes;
        let value = hold(8);
        assert_eq!(first.snapshot().unwrap().processes, first_before + 8);
        assert_eq!(second.snapshot().unwrap().processes, second_before);
        drop(value);

        let inner = second.context(AllocationCategory::Code).enter();
        assert_eq!(
            capture_context().unwrap().category(),
            AllocationCategory::Code
        );
        drop(inner);
        let value = hold(4);
        assert_eq!(
            first.snapshot().unwrap().processes,
            first_before + 4,
            "the first VM is current again"
        );
        drop(value);
        drop(outer);
        assert!(capture_context().is_none());
    }

    #[test]
    fn creating_accounts_inside_a_scope_charges_nothing_to_it() {
        let outer = certified();
        let created = outer
            .context(AllocationCategory::Processes)
            .with_scope(|| (VmAccounting::new(), crate::account::Account::new()));
        assert_eq!(outer.snapshot().unwrap().total, 0);
        drop(created);
    }

    #[test]
    #[cfg(debug_assertions)]
    fn dropping_guards_out_of_order_is_caught() {
        let vm = VmAccounting::new();
        let context = vm.context(AllocationCategory::Processes);
        let outer = context.enter();
        let _inner = context.enter();
        let first_drop = std::panic::catch_unwind(|| drop(outer));
        assert!(first_drop.is_err(), "the outer drop must panic immediately");
    }
}
