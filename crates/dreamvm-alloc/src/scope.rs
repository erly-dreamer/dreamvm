use std::{
    cell::{Cell, RefCell},
    marker::PhantomData,
    rc::Rc,
};

use crate::{AccountingContext, account::Account};

thread_local! {
    // Entering and restoring a scope only moves existing `Arc` handles, so it
    // never allocates while the allocator is reading the scope. Freeing a
    // block never reads this cell, so frees still work during thread teardown.
    static CURRENT: RefCell<Option<Scope>> = const { RefCell::new(None) };
    // The slot of the current scope, or `0` for none. The allocator reads
    // only this: a plain `Cell` with no destructor, so it needs no borrow and
    // no `Arc` operation and stays readable during thread teardown.
    static ORIGIN: Cell<u16> = const { Cell::new(0) };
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

    fn slot(&self) -> u16 {
        match self {
            Self::Account(account) => account.slot(),
            Self::Context(context) => context.account().slot(),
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
        let slot = previous.as_ref().map_or(0, Scope::slot);
        let displaced = CURRENT.try_with(|current| current.replace(previous));
        // Once the scope cell is gone the thread has no scope.
        ORIGIN.with(|origin| origin.set(if displaced.is_ok() { slot } else { 0 }));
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
    let slot = scope.as_ref().map_or(0, Scope::slot);
    let restore = match CURRENT.try_with(|current| current.replace(scope)) {
        Ok(previous) => {
            ORIGIN.with(|origin| origin.set(slot));
            Restore::To {
                previous,
                installed,
            }
        }
        Err(_) => {
            ORIGIN.with(|origin| origin.set(0));
            Restore::Nothing
        }
    };
    AccountingScopeGuard {
        restore,
        _not_send: PhantomData,
    }
}

/// Fast stack-scoped guard switching `ORIGIN` (`Cell<u16>`) to `slot` (`0` = no-op)
/// and restoring the previous `u16` slot on `Drop` (`0` borrows, `0` `Arc` clones).
pub struct OriginSlotGuard {
    prev: Option<u16>,
}

impl Drop for OriginSlotGuard {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(prev) = self.prev {
            ORIGIN.with(|o| o.set(prev));
        }
    }
}

/// Switches the active thread's allocation origin to a slot from a live account.
/// Keep that account alive for the scope. Slot zero and out-of-range slots leave
/// the current origin in place.
#[inline(always)]
#[must_use]
pub fn enter_origin_slot(slot: u16) -> OriginSlotGuard {
    if slot == 0 || usize::from(slot) > crate::account::MAX_ORIGINS {
        return OriginSlotGuard { prev: None };
    }
    let prev = ORIGIN.with(|o| o.replace(slot));
    OriginSlotGuard { prev: Some(prev) }
}

pub(crate) fn enter_context(context: AccountingContext) -> AccountingScopeGuard {
    enter(Some(Scope::Context(context)))
}

pub(crate) fn enter_account(account: Account) -> AccountingScopeGuard {
    enter(Some(Scope::Account(account)))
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

/// The slot of the scope new allocations on this thread are charged to, or
/// `0` for a host allocation. Inlined into `Allocator`, which is compiled in
/// the executable crate.
#[inline]
pub(crate) fn current_origin() -> u16 {
    ORIGIN.with(Cell::get)
}

/// The owner handle of the current scope, for a handle that must keep the
/// origin alive. Cold: it clones an `Arc`.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_out_of_range_slot_leaves_the_current_origin_in_place() {
        let account = Account::new();
        let origin = with_account(&account, || {
            let _invalid = enter_origin_slot(u16::MAX);
            current_origin()
        });
        assert_eq!(origin, account.slot());
    }
}
