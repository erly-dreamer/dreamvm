use std::{
    cell::RefCell,
    marker::PhantomData,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Debug)]
pub(crate) struct Account {
    live: AtomicUsize,
    slot: crate::origin_slots::SlotLease,
}

/// A dynamic allocation account whose own storage has Host origin.
///
/// Original allocation index entries retain this same account after its public
/// owner and scope tokens are dropped. No VM or category registry is supplied.
#[derive(Clone, Debug)]
pub struct OriginAccount(Arc<Account>);

/// Current requested allocation extent belonging to one origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OriginSnapshot {
    /// Live requested bytes of original inner allocations.
    pub live_bytes: usize,
}

impl OriginAccount {
    /// Creates a dynamic account in Host scope, independently of current origin.
    #[must_use]
    pub fn new() -> Self {
        scoped(None, || {
            Self(Arc::new(Account {
                live: AtomicUsize::new(0),
                slot: crate::origin_slots::claim(),
            }))
        })
    }

    /// Retains this exact account as an origin without allocating.
    #[must_use]
    pub fn origin(&self) -> Origin {
        Origin(Arc::clone(&self.0))
    }

    /// Reads the original live requested-byte counter.
    #[must_use]
    pub fn snapshot(&self) -> OriginSnapshot {
        OriginSnapshot {
            live_bytes: self.0.live.load(Ordering::Relaxed),
        }
    }
}
impl Default for OriginAccount {
    fn default() -> Self {
        Self::new()
    }
}

/// Clonable immutable origin for separately scoped concurrent threads.
#[derive(Clone, Debug)]
pub struct Origin(Arc<Account>);

thread_local! {
    // Admission and restoration clone only existing Arc handles, never an
    // allocating stack. Final release does not consult this destructible TLS.
    static CURRENT: RefCell<Option<Current>> = const { RefCell::new(None) };
}

impl Origin {
    pub(crate) fn slot(&self) -> usize {
        self.0.slot.index()
    }

    /// Runs a synchronous closure in this origin, restoring its predecessor.
    ///
    /// Return and unwind both restore the original scope. End the closure before
    /// an asynchronous suspension; enter again when the future is polled.
    pub fn with_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        scoped(
            Some(Current {
                origin: self.clone(),
                context: None,
            }),
            f,
        )
    }
}

fn scoped<R>(origin: Option<Current>, f: impl FnOnce() -> R) -> R {
    let _guard = enter(origin);
    f()
}

fn enter(origin: Option<Current>) -> AccountingScopeGuard {
    let previous = CURRENT.with(|current| current.replace(origin));
    AccountingScopeGuard {
        previous,
        _not_send: PhantomData,
    }
}

/// Owned thread-bound guard restoring the preceding allocation context.
///
/// Drop nested guards in reverse entry order on their originating thread. The
/// guard retains the original previous owner/category and contains no borrowed
/// token or self-reference. It must end before asynchronous suspension.
#[must_use = "dropping the guard immediately restores the previous context"]
pub struct AccountingScopeGuard {
    previous: Option<Current>,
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
        let previous = self.previous.take();
        let displaced = CURRENT.try_with(|current| current.replace(previous));
        // Release displaced handles after the RefCell loan. If TLS has already
        // been destroyed, try_with drops the uncalled closure and its previous
        // context offloan; final allocation release needs no TLS at all.
        drop(displaced);
    }
}

// Sealed supported backends cannot reenter Rust accounting scopes. The
// immutable TLS loan retains the original origin until index admission ends.
#[inline]
pub(crate) fn with_current<R>(f: impl FnOnce(Option<&Origin>) -> R) -> R {
    let mut f = Some(f);
    match CURRENT.try_with(|current| {
        let Ok(loan) = current.try_borrow() else {
            std::process::abort();
        };
        f.take().unwrap_or_else(|| std::process::abort())(
            loan.as_ref().map(|current| &current.origin),
        )
    }) {
        Ok(result) => result,
        Err(_) => f.take().unwrap_or_else(|| std::process::abort())(None),
    }
}

#[cfg(test)]
pub(crate) fn current() -> Option<Origin> {
    with_current(|origin| origin.cloned())
}

// This immutable per-origin sink is sealed: no callback can allocate, unwind,
// inspect a value, or release a charged runtime owner. No reset is available.
#[inline]
pub(crate) fn allocated(origin: Option<&Origin>, extent: usize) -> bool {
    origin.is_none_or(|Origin(account)| {
        account
            .live
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_add(extent)
            })
            .is_ok()
    })
}
#[inline]
pub(crate) fn released(origin: Option<&Origin>, extent: usize) {
    // Exact entry removal withdraws each extent once. Its charge remains in
    // live until this operation, so other valid releases cannot underflow it.
    // Underflow is an internal ownership violation, never a resource refusal.
    if let Some(Origin(account)) = origin
        && account.live.fetch_sub(extent, Ordering::Relaxed) < extent
    {
        std::process::abort();
    }
}

#[cfg(test)]
pub(crate) fn account_weak(account: &OriginAccount) -> std::sync::Weak<Account> {
    Arc::downgrade(&account.0)
}

#[cfg(test)]
pub(crate) fn same_account(left: &Origin, right: &Origin) -> bool {
    Arc::ptr_eq(&left.0, &right.0)
}

#[cfg(test)]
pub(crate) fn inject_live_bytes(account: &OriginAccount, bytes: usize) {
    account.0.live.store(bytes, Ordering::Relaxed);
}

#[derive(Clone)]
struct Current {
    origin: Origin,
    context: Option<crate::AccountingContext>,
}

pub(crate) fn host_scope<R>(f: impl FnOnce() -> R) -> R {
    scoped(None, f)
}
pub(crate) fn enter_context(
    context: crate::AccountingContext,
    origin: Origin,
) -> AccountingScopeGuard {
    enter(Some(Current {
        origin,
        context: Some(context),
    }))
}

pub(crate) fn capture_context() -> Option<crate::AccountingContext> {
    CURRENT
        .try_with(|current| {
            let Ok(loan) = current.try_borrow() else {
                std::process::abort();
            };
            loan.as_ref().and_then(|current| current.context.clone())
        })
        .ok()
        .flatten()
}
