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
}

/// A dynamic qualification account whose own storage has Host origin.
///
/// Original allocation headers retain this same account after its public
/// owner and scope tokens are dropped. No VM or category registry is supplied.
#[derive(Clone, Debug)]
pub struct OriginAccount(Arc<Account>);

/// Current requested wrapped extent belonging to one origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OriginSnapshot {
    /// Live requested bytes, including provider header and alignment padding.
    pub live_bytes: usize,
}

impl OriginAccount {
    /// Creates a dynamic account in Host scope, independently of current origin.
    #[must_use]
    pub fn new() -> Self {
        scoped(None, || {
            Self(Arc::new(Account {
                live: AtomicUsize::new(0),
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
    static CURRENT: RefCell<Option<Origin>> = const { RefCell::new(None) };
}

impl Origin {
    /// Runs a synchronous closure in this origin, restoring its predecessor.
    ///
    /// Return and unwind both restore the original scope. End the closure before
    /// an asynchronous suspension; enter again when the future is polled.
    pub fn with_scope<R>(&self, f: impl FnOnce() -> R) -> R {
        scoped(Some(self.clone()), f)
    }
}

fn scoped<R>(origin: Option<Origin>, f: impl FnOnce() -> R) -> R {
    CURRENT.with(|current| {
        let previous = current.replace(origin);
        let _guard = ScopeGuard {
            current,
            previous,
            _not_send: PhantomData,
        };
        f()
    })
}
struct ScopeGuard<'a> {
    current: &'a RefCell<Option<Origin>>,
    previous: Option<Origin>,
    _not_send: PhantomData<Rc<()>>,
}
impl Drop for ScopeGuard<'_> {
    fn drop(&mut self) {
        let retired = self.current.replace(self.previous.take());
        // Release handles after the RefCell loan. Their final account storage
        // is Host-origin and therefore cannot recurse into charged accounting.
        drop(retired);
    }
}

pub(crate) fn current() -> Option<Origin> {
    CURRENT
        .try_with(|current| {
            let Ok(loan) = current.try_borrow() else {
                std::process::abort();
            };
            loan.clone()
        })
        .ok()
        .flatten()
}
// This immutable per-origin sink is sealed: no callback can allocate, unwind,
// inspect a value, or release a charged runtime owner. No reset is available.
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
pub(crate) fn released(origin: Option<&Origin>, extent: usize) {
    if let Some(Origin(account)) = origin
        && account
            .live
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                value.checked_sub(extent)
            })
            .is_err()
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
