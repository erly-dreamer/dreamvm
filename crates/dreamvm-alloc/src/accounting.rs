use crate::{OriginAccount, origin};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};

/// Allocation categories within an existing VM's supplied accounting owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum AllocationCategory {
    /// Process-owned allocations.
    Processes,
    /// Atom storage.
    Atom,
    /// Binary backing allocated by the runtime.
    Binary,
    /// Loaded code and its runtime metadata.
    Code,
    /// ETS table storage.
    Ets,
    /// Other VM allocations, excluding the system subsets above.
    System,
}

#[derive(Debug)]
struct Owner {
    accounts: [OriginAccount; 6],
    complete: AtomicBool,
}

/// Accounting owner supplied by one VM, without defining a VM identity.
#[derive(Clone, Debug)]
pub struct VmAccounting(Arc<Owner>);

/// Exact requested allocated extents from independent category observations.
///
/// Reads are non-atomic across categories. System includes atom, binary, code
/// and ETS once. Used-block values are deliberately absent until their owning
/// pool contracts are qualified; this is not a complete `erlang:memory` result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AllocationSnapshot {
    /// Process allocations.
    pub processes: usize,
    /// All non-process allocations.
    pub system: usize,
    /// Atom allocations, a system subset.
    pub atom: usize,
    /// Binary allocations, a system subset.
    pub binary: usize,
    /// Code allocations, a system subset.
    pub code: usize,
    /// ETS allocations, a system subset.
    pub ets: usize,
    /// Checked sum of processes and system.
    pub total: usize,
}

/// A capability or arithmetic refusal from allocation observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccountingError {
    /// The actual global allocation probe was not observed exactly.
    GlobalObservationUnavailable,
    /// The adapter has not certified every allocating runtime context.
    IncompleteContexts,
    /// Independently observed extents cannot be represented in one sum.
    ExtentOverflow,
}
impl std::fmt::Display for AccountingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::GlobalObservationUnavailable => "global allocation observation unavailable",
            Self::IncompleteContexts => "runtime allocation contexts incomplete",
            Self::ExtentOverflow => "allocation extent overflow",
        })
    }
}
impl std::error::Error for AccountingError {}

/// Evidence from a controlled allocation through the installed global allocator.
#[derive(Clone, Copy, Debug)]
pub struct GlobalObservation {
    _private: (),
}
impl GlobalObservation {
    #[cfg(feature = "origin-handles-qualification")]
    pub(crate) fn proved_provider() -> Self {
        Self { _private: () }
    }

    /// Probes exact global allocation and final release in a fresh origin.
    ///
    /// The black-boxed live allocation must charge exactly its requested extent,
    /// then return to zero. Elision or another global allocator produces refusal.
    /// No unrelated counter change or direct provider call establishes capability.
    ///
    /// # Errors
    /// Returns unavailable if either original allocation or release is unobserved.
    pub fn probe() -> Result<Self, AccountingError> {
        let account = OriginAccount::new();
        let observed = account.origin().with_scope(|| {
            let value = std::hint::black_box(Box::new(std::hint::black_box([0_u8; 257])));
            std::hint::black_box(value.as_ptr());
            let live = account.snapshot().live_bytes;
            drop(value);
            live == 257 && account.snapshot().live_bytes == 0
        });
        if observed {
            Ok(Self { _private: () })
        } else {
            Err(AccountingError::GlobalObservationUnavailable)
        }
    }
}

impl VmAccounting {
    /// Constructs all accounting metadata in explicit Host scope.
    #[must_use]
    pub fn new() -> Self {
        origin::host_scope(|| {
            Self(Arc::new(Owner {
                accounts: std::array::from_fn(|_| OriginAccount::new()),
                complete: AtomicBool::new(false),
            }))
        })
    }

    /// Captures this same owner and category without allocating.
    #[must_use]
    pub fn context(&self, category: AllocationCategory) -> AccountingContext {
        AccountingContext {
            owner: self.clone(),
            category,
        }
    }

    /// Certifies that the integrating adapter scopes every allocating context.
    ///
    /// Call only after construction, loading, drive, auxiliary work, native polls
    /// and all category producers join this same owner. This explicit coverage
    /// assertion is not inferred from counters and cannot be revoked. Its global
    /// capability must come from the actual allocation probe. This does not
    /// certify used-block ownership or enable the complete BEAM memory query.
    pub fn certify_complete_contexts(&self, _observation: GlobalObservation) {
        self.0.complete.store(true, Ordering::Release);
    }

    /// Observes allocated category extents after explicit context certification.
    ///
    /// # Errors
    /// Returns incomplete until certified, or overflow on an unrepresentable sum.
    pub fn snapshot(&self) -> Result<AllocationSnapshot, AccountingError> {
        if !self.0.complete.load(Ordering::Acquire) {
            return Err(AccountingError::IncompleteContexts);
        }
        let values = self
            .0
            .accounts
            .each_ref()
            .map(|account| account.snapshot().live_bytes);
        let [processes, atom, binary, code, ets, other] = values;
        let system = [atom, binary, code, ets, other]
            .into_iter()
            .try_fold(0_usize, usize::checked_add)
            .ok_or(AccountingError::ExtentOverflow)?;
        let total = processes
            .checked_add(system)
            .ok_or(AccountingError::ExtentOverflow)?;
        Ok(AllocationSnapshot {
            processes,
            system,
            atom,
            binary,
            code,
            ets,
            total,
        })
    }
}
impl Default for VmAccounting {
    fn default() -> Self {
        Self::new()
    }
}

/// Captured original owner/category, retained across suspension and shutdown.
#[derive(Clone, Debug)]
pub struct AccountingContext {
    owner: VmAccounting,
    category: AllocationCategory,
}
impl AccountingContext {
    /// Selects another category of this same original accounting owner.
    ///
    /// This clones existing handles without allocating. Existing backing keeps
    /// its original attribution; only new allocations enter the selected category.
    #[must_use]
    pub fn with_category(&self, category: AllocationCategory) -> Self {
        Self {
            owner: self.owner.clone(),
            category,
        }
    }

    /// Returns the captured category.
    #[must_use]
    pub fn category(&self) -> AllocationCategory {
        self.category
    }

    /// Installs this context and returns an owned thread-bound restoration guard.
    ///
    /// Admission clones existing handles without allocating. Drop nested guards
    /// in reverse entry order, and end the guard before asynchronous suspension.
    pub fn enter(&self) -> crate::AccountingScopeGuard {
        let origin = self.owner.0.accounts[self.category as usize].origin();
        origin::enter_context(self.clone(), origin)
    }

    /// Enters this context for synchronous work without allocating.
    pub fn with_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        let _guard = self.enter();
        f()
    }

    /// Polls the caller's original pinned future in its captured context.
    /// The scope ends before returning Pending; no future or owner is replaced.
    pub fn poll<F: Future>(&self, future: Pin<&mut F>, cx: &mut Context<'_>) -> Poll<F::Output> {
        self.with_scope(|| future.poll(cx))
    }
}

/// Captures the current exact owner/category, or None outside a VM scope.
#[must_use]
pub fn capture_context() -> Option<AccountingContext> {
    origin::capture_context()
}

/// Runs in another category of the current owner, preserving the scope if absent.
pub fn with_current_category<R>(category: AllocationCategory, f: impl FnOnce() -> R) -> R {
    match capture_context() {
        Some(mut context) => {
            context.category = category;
            context.with_scope(f)
        }
        None => f(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_guard_outlives_entry_handle_and_restores_after_nested_unwind() {
        fn install(context: AccountingContext) -> crate::AccountingScopeGuard {
            let guard = context.enter();
            drop(context);
            guard
        }
        let first = VmAccounting::new();
        let second = VmAccounting::new();
        let observation = GlobalObservation::probe().unwrap();
        first.certify_complete_contexts(observation);
        second.certify_complete_contexts(observation);
        let outer = install(first.context(AllocationCategory::Processes));
        let _ = std::panic::catch_unwind(|| {
            let _inner = install(second.context(AllocationCategory::Processes));
            panic!("nested owned scope unwind");
        });
        let first_before = first.snapshot().unwrap().processes;
        let second_before = second.snapshot().unwrap().processes;
        let value = std::hint::black_box(Box::new([1_u8; 8]));
        assert_eq!(first.snapshot().unwrap().processes, first_before + 8);
        assert_eq!(second.snapshot().unwrap().processes, second_before);
        drop(value);
        let inner = install(second.context(AllocationCategory::Code));
        assert_eq!(
            capture_context().unwrap().category(),
            AllocationCategory::Code
        );
        drop(inner);
        assert_eq!(
            capture_context().unwrap().category(),
            AllocationCategory::Processes
        );
        drop(outer);
        assert!(capture_context().is_none());
    }

    #[test]
    fn complete_context_snapshot_keeps_vm_categories_and_poll_scope_distinct() {
        let first = VmAccounting::new();
        let second = VmAccounting::new();
        assert_eq!(first.snapshot(), Err(AccountingError::IncompleteContexts));
        let observation = GlobalObservation::probe().unwrap();
        first.certify_complete_contexts(observation);
        second.certify_complete_contexts(observation);
        let (process, binary) = first.context(AllocationCategory::Processes).with_scope(|| {
            let process = std::hint::black_box(Box::new([1_u8; 16]));
            let binary = with_current_category(AllocationCategory::Binary, || {
                std::hint::black_box(Box::new([2_u8; 32]))
            });
            assert_eq!(
                capture_context().unwrap().category(),
                AllocationCategory::Processes
            );
            (process, binary)
        });
        let code = second
            .context(AllocationCategory::Code)
            .with_scope(|| std::hint::black_box(Box::new([3_u8; 8])));
        let snapshot = first.snapshot().unwrap();
        assert_eq!(snapshot.processes, 16);
        assert_eq!(snapshot.binary, 32);
        assert_eq!(snapshot.system, 32);
        assert_eq!(snapshot.total, 48);
        assert_eq!(second.snapshot().unwrap().code, 8);
        assert!(capture_context().is_none());
        let context = first.context(AllocationCategory::System);
        let mut future = std::future::poll_fn(|_| {
            assert_eq!(
                capture_context().unwrap().category(),
                AllocationCategory::System
            );
            Poll::<()>::Pending
        });
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(context.poll(Pin::new(&mut future), &mut cx).is_pending());
        assert!(capture_context().is_none());
        drop((process, binary, code));
        assert_eq!(first.snapshot().unwrap().total, 0);
        assert_eq!(second.snapshot().unwrap().total, 0);
    }
}
