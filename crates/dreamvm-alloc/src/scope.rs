use std::{cell::RefCell, marker::PhantomData, rc::Rc};

use crate::{AccountingContext, account::Account};

thread_local! {
    // Entering and restoring a scope only moves existing `Arc` handles, so it
    // never allocates while the allocator is reading the scope. Freeing a
    // block never reads this cell, so frees still work during thread teardown.
    static CURRENT: RefCell<Option<Scope>> = const { RefCell::new(None) };
}

/// What new allocations on this thread are charged to.
#[derive(Clone)]
enum Scope {
    /// A bare account, used by this crate for its own probes and tests.
    Account(Account),
    /// A VM category. Its account is looked up from the context when needed.
    Context(AccountingContext),
}

impl Scope {
    fn account(&self) -> Account {
        match self {
            Self::Account(account) => account.clone(),
            Self::Context(context) => context.account().clone(),
        }
    }

    fn id(&self) -> usize {
        match self {
            Self::Account(account) => account.id(),
            Self::Context(context) => context.account().id(),
        }
    }
}

/// Restores the previous scope when dropped.
///
/// Guards must be dropped in the reverse of the order they were created, on
/// the thread that created them, and before the code holding them suspends at
/// an `.await`. Dropping guards out of order would leave the thread charging
/// allocations to a scope that has already ended; debug builds panic instead.
#[must_use = "dropping the guard immediately restores the previous scope"]
pub struct AccountingScopeGuard {
    restore: Restore,
    _not_send: PhantomData<Rc<()>>,
}

enum Restore {
    To {
        previous: Option<Scope>,
        installed: Option<usize>,
    },
    /// The thread-local scope was already destroyed when the guard was created.
    Nothing,
}

impl std::fmt::Debug for AccountingScopeGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountingScopeGuard")
            .finish_non_exhaustive()
    }
}

impl Drop for AccountingScopeGuard {
    fn drop(&mut self) {
        let Restore::To {
            previous,
            installed,
        } = std::mem::replace(&mut self.restore, Restore::Nothing)
        else {
            return;
        };
        // The displaced scope is dropped after the cell is released. If the
        // thread-local is already gone, the closure is dropped uncalled, and
        // `previous` with it.
        let displaced = CURRENT.try_with(|current| current.replace(previous));
        if let Ok(displaced) = displaced {
            debug_assert!(
                std::thread::panicking() || displaced.as_ref().map(Scope::id) == installed,
                "accounting scope guards dropped out of order"
            );
        }
    }
}

fn enter(scope: Option<Scope>) -> AccountingScopeGuard {
    let installed = scope.as_ref().map(Scope::id);
    // During thread teardown the cell may already be destroyed. Treat that as
    // "no scope" rather than panicking inside a destructor.
    let restore = match CURRENT.try_with(|current| current.replace(scope)) {
        Ok(previous) => Restore::To {
            previous,
            installed,
        },
        Err(_) => Restore::Nothing,
    };
    AccountingScopeGuard {
        restore,
        _not_send: PhantomData,
    }
}

pub(crate) fn enter_context(context: AccountingContext) -> AccountingScopeGuard {
    enter(Some(Scope::Context(context)))
}

/// Runs `f` with no scope, so its allocations are host allocations.
pub(crate) fn host_scope<R>(f: impl FnOnce() -> R) -> R {
    let _guard = enter(None);
    f()
}

/// Runs `f` charging new allocations to `account`.
pub(crate) fn with_account<R>(account: &Account, f: impl FnOnce() -> R) -> R {
    let _guard = enter(Some(Scope::Account(account.clone())));
    f()
}

// Inlined into `Allocator`, which is compiled in the executable crate. The
// cell is only mutably borrowed for a swap that cannot allocate, so a failed
// borrow is a broken invariant; abort rather than unwind out of the allocator.
#[inline]
pub(crate) fn current_account() -> Option<Account> {
    CURRENT
        .try_with(|current| {
            let Ok(scope) = current.try_borrow() else {
                std::process::abort();
            };
            scope.as_ref().map(Scope::account)
        })
        .ok()
        .flatten()
}

/// Returns the current thread's VM category scope, or `None` when no
/// category is entered.
///
/// Pass the returned context to work that continues elsewhere (another
/// thread, a later poll) so that it is charged to the same category.
#[must_use]
pub fn capture_context() -> Option<AccountingContext> {
    CURRENT
        .try_with(|current| match current.borrow().as_ref() {
            Some(Scope::Context(context)) => Some(context.clone()),
            _ => None,
        })
        .ok()
        .flatten()
}
