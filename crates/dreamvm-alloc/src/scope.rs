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
    #[cfg(debug_assertions)]
    static DEPTH: Cell<usize> = const { Cell::new(0) };
}

#[cfg(debug_assertions)]
fn push_depth() -> usize {
    DEPTH.with(|depth| {
        let next = depth.get() + 1;
        depth.set(next);
        next
    })
}

#[cfg(debug_assertions)]
fn pop_depth(installed: usize) {
    DEPTH.with(|depth| {
        debug_assert!(
            std::thread::panicking() || depth.get() == installed,
            "accounting scope guards dropped out of order"
        );
        depth.set(installed - 1);
    });
}

/// What new allocations on this thread are charged to.
enum Scope {
    /// A standalone account, without a VM category.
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
/// allocations to a scope that has already ended. Debug builds check the
/// order of typed guards outside panic unwinding.
#[must_use = "dropping the guard immediately restores the previous scope"]
pub struct AccountingScopeGuard {
    previous: Option<Scope>,
    previous_origin: u16,
    #[cfg(debug_assertions)]
    depth: usize,
    _not_send: PhantomData<Rc<()>>,
}

impl std::fmt::Debug for AccountingScopeGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountingScopeGuard")
            .finish_non_exhaustive()
    }
}

impl Drop for AccountingScopeGuard {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        pop_depth(self.depth);
        // A displaced account can enter a host scope when dropped, so let
        // it drop after the cell is released and the origin is restored.
        let displaced = CURRENT.try_with(|current| current.replace(self.previous.take()));
        let slot = if displaced.is_ok() {
            self.previous_origin
        } else {
            0
        };
        ORIGIN.with(|origin| origin.set(slot));
    }
}

fn enter(scope: Option<Scope>) -> AccountingScopeGuard {
    let slot = scope.as_ref().map_or(0, Scope::slot);
    // Once the owned scope cell is destroyed, typed entry acts as a host scope.
    let previous = CURRENT.try_with(|current| current.replace(scope));
    let slot = if previous.is_ok() { slot } else { 0 };
    AccountingScopeGuard {
        previous: previous.ok().flatten(),
        previous_origin: ORIGIN.with(|origin| origin.replace(slot)),
        #[cfg(debug_assertions)]
        depth: push_depth(),
        _not_send: PhantomData,
    }
}

/// Restores the previous allocation origin when dropped on its creating thread.
/// Active guards follow the same drop order and suspension rules as
/// [`AccountingScopeGuard`]. Raw guards rely on the caller to enforce drop
/// order, including in debug builds. Entering a valid raw slot clones no account.
///
/// ```compile_fail
/// fn require_send<T: Send>() {}
/// require_send::<dreamvm_alloc::OriginSlotGuard>();
/// ```
pub struct OriginSlotGuard {
    prev: Option<u16>,
    _not_send: PhantomData<Rc<()>>,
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
/// the current origin in place. Use [`NativeAccount::enter`](crate::NativeAccount::enter)
/// when a container needs to capture an owned account.
#[inline(always)]
#[must_use]
pub fn enter_origin_slot(slot: u16) -> OriginSlotGuard {
    if slot == 0 || usize::from(slot) > crate::account::MAX_ORIGINS {
        return OriginSlotGuard {
            prev: None,
            _not_send: PhantomData,
        };
    }
    let prev = ORIGIN.with(|o| o.replace(slot));
    OriginSlotGuard {
        prev: Some(prev),
        _not_send: PhantomData,
    }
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

fn with_current_scope<R>(capture: impl FnOnce(&Scope) -> Option<R>) -> Option<R> {
    CURRENT
        .try_with(|current| {
            let Ok(scope) = current.try_borrow() else {
                std::process::abort();
            };
            capture(
                scope
                    .as_ref()
                    .filter(|scope| scope.slot() == current_origin())?,
            )
        })
        .ok()
        .flatten()
}

/// Clones the current origin's owner when an owned scope supplies it.
pub(crate) fn current_account() -> Option<Account> {
    with_current_scope(|scope| Some(scope.account()))
}

/// Returns the current thread's VM category scope, or `None` when no
/// category is active, including when a different raw slot overrides it.
///
/// Pass the returned context to work that continues elsewhere (another
/// thread, a later poll) so that it is charged to the same category.
#[must_use]
pub fn capture_context() -> Option<AccountingContext> {
    with_current_scope(|scope| match scope {
        Scope::Context(context) => Some(context.clone()),
        Scope::Account(_) => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_guard_clears_origin_when_dropped_after_scope_tls() {
        struct LateGuards(Cell<Option<(AccountingScopeGuard, AccountingScopeGuard)>>);

        impl Drop for LateGuards {
            fn drop(&mut self) {
                let (outer, inner) = self.0.get_mut().take().unwrap();
                drop(inner);
                assert_eq!(
                    current_origin(),
                    0,
                    "a destroyed scope cannot own the restored origin"
                );
                drop(outer);
            }
        }

        thread_local! {
            static LATE: LateGuards = const { LateGuards(Cell::new(None)) };
        }

        std::thread::spawn(|| {
            // Register LATE before CURRENT, so the scope cell drops first.
            LATE.with(|late| {
                let outer = enter_account(Account::new());
                let inner = enter_account(Account::new());
                late.0.set(Some((outer, inner)));
            });
        })
        .join()
        .unwrap();
    }

    #[test]
    fn an_out_of_range_slot_leaves_the_current_origin_in_place() {
        let account = Account::new();
        let origin = with_account(&account, || {
            let _invalid = enter_origin_slot(u16::MAX);
            current_origin()
        });
        assert_eq!(origin, account.slot());
    }

    #[test]
    fn typed_and_host_scopes_restore_the_surrounding_raw_origin() {
        let raw = Account::new();
        let typed = Account::new();
        let _raw_guard = enter_origin_slot(raw.slot());
        with_account(&typed, || assert_eq!(current_origin(), typed.slot()));
        assert_eq!(current_origin(), raw.slot());
        host_scope(|| assert_eq!(current_origin(), 0));
        assert_eq!(current_origin(), raw.slot());
        let value = std::hint::black_box(Box::new([0_u8; 17]));
        assert_eq!(raw.live_bytes(), 17);
        drop(value);
        assert_eq!(raw.live_bytes(), 0);
    }
}
