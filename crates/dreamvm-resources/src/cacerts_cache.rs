//! VM-owned cache for the operating-system CA certificate set.
//!
//! The cache retains raw DER bytes rather than BEAM terms. Callers build fresh
//! terms for the process heap that receives `public_key:cacerts_get/0`.

use std::sync::{Arc, RwLock};

#[derive(Debug, Default)]
struct CaCertsCacheState {
    reservations: u64,
    ders: Option<Arc<[Vec<u8>]>>,
}

/// The cache cannot reserve another store transaction without wrapping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaCertsTransactionExhausted;

/// One exact cache read or a move-only authority to store a successful fill.
#[doc(hidden)]
#[derive(Debug)]
pub enum CaCertsLookup {
    /// The cache already held one immutable DER snapshot.
    Cached(Arc<[Vec<u8>]>),
    /// The cache was empty and this operation may store a successful fill.
    LazyFill(CaCertsLazyFillIntent),
}

/// Move-only authority to publish one successful lazy load.
///
/// The exact cache is captured on the caller before worker admission. The
/// intent publishes only after its worker and destination process both commit.
/// Merely reserving or failing a later operation cannot suppress this store.
#[doc(hidden)]
#[derive(Debug)]
pub struct CaCertsLazyFillIntent {
    cache: Arc<CaCertsCache>,
}

/// Move-only authority to publish one explicit cache replacement.
///
/// The exact cache is captured on the caller before worker admission. The
/// intent publishes only after its worker and destination process both commit.
/// Successful loads and clears linearize at their actual cache mutation.
#[doc(hidden)]
#[derive(Debug)]
pub struct CaCertsExplicitReplaceIntent {
    cache: Arc<CaCertsCache>,
}

/// Raw CA certificate bytes cached for one VM.
#[derive(Debug, Default)]
pub struct CaCertsCache {
    state: RwLock<CaCertsCacheState>,
}

impl CaCertsCache {
    /// Return a stable snapshot of the cached DER bytes, if loaded.
    ///
    /// Cloning the `Arc` releases the cache lock before callers decode the
    /// certificates and build process-local terms.
    #[must_use]
    pub fn snapshot(&self) -> Option<Arc<[Vec<u8>]>> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .ders
            .clone()
    }

    /// Capture the current snapshot or reserve one lazy-fill transaction.
    ///
    /// Snapshot selection and miss reservation occur under one write lock, so
    /// the worker never has to rediscover an ambient VM or cache.
    #[doc(hidden)]
    pub fn snapshot_or_lazy_fill(
        self: &Arc<Self>,
    ) -> Result<CaCertsLookup, CaCertsTransactionExhausted> {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(ders) = state.ders.as_ref() {
            return Ok(CaCertsLookup::Cached(Arc::clone(ders)));
        }
        reserve_transaction(&mut state)?;
        Ok(CaCertsLookup::LazyFill(CaCertsLazyFillIntent {
            cache: Arc::clone(self),
        }))
    }

    /// Reserve one explicit cache-replacement transaction.
    #[doc(hidden)]
    pub fn explicit_replace(
        self: &Arc<Self>,
    ) -> Result<CaCertsExplicitReplaceIntent, CaCertsTransactionExhausted> {
        reserve_transaction(
            &mut self
                .state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )?;
        Ok(CaCertsExplicitReplaceIntent {
            cache: Arc::clone(self),
        })
    }

    /// Replace the cached certificate set on the synchronous compatibility
    /// path.
    ///
    /// # Errors
    ///
    /// Returns [`CaCertsTransactionExhausted`] without changing the cache when
    /// its non-wrapping reservation space is exhausted.
    pub fn replace(&self, ders: Vec<Vec<u8>>) -> Result<(), CaCertsTransactionExhausted> {
        self.replace_prebuilt(ders.into())
    }

    /// Replace the cache with a snapshot whose allocation is already complete.
    ///
    /// The reservation advance and `Arc` swap occur under one lock. Exhaustion
    /// preserves both the prior snapshot and the final representable counter.
    ///
    /// # Errors
    ///
    /// Returns [`CaCertsTransactionExhausted`] without changing the cache when
    /// its non-wrapping reservation space is exhausted.
    pub fn replace_prebuilt(
        &self,
        ders: Arc<[Vec<u8>]>,
    ) -> Result<(), CaCertsTransactionExhausted> {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reserve_transaction(&mut state)?;
        state.ders = Some(ders);
        Ok(())
    }

    /// Clear the cache, returning whether it held a certificate set.
    ///
    /// An empty clear still consumes one reservation. A successful load that
    /// stores later may repopulate the cache, matching OTP's ordering of the
    /// actual `persistent_term:erase/1` and `persistent_term:put/2` calls.
    ///
    /// # Errors
    ///
    /// Returns [`CaCertsTransactionExhausted`] without changing the cache when
    /// its non-wrapping reservation space is exhausted.
    pub fn clear(&self) -> Result<bool, CaCertsTransactionExhausted> {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reserve_transaction(&mut state)?;
        Ok(state.ders.take().is_some())
    }
}

impl CaCertsLazyFillIntent {
    /// Publish a fully allocated DER snapshot as one successful store.
    ///
    /// This consumes the move-only intent. Publication swaps one `Arc` while
    /// holding the cache lock. Reservation order does not arbitrate stores
    /// because OTP only orders successful `persistent_term:put/2` calls; a
    /// failed later load performs no store.
    #[doc(hidden)]
    pub fn publish(self, ders: Arc<[Vec<u8>]>) {
        publish(&self.cache, ders);
    }
}

impl CaCertsExplicitReplaceIntent {
    /// Publish a fully allocated DER snapshot as one successful store.
    ///
    /// This consumes the move-only intent. Publication swaps one `Arc` while
    /// holding the cache lock. Concurrent successful stores linearize in
    /// publication order, matching OTP's `persistent_term:put/2` boundary.
    #[doc(hidden)]
    pub fn publish(self, ders: Arc<[Vec<u8>]>) {
        publish(&self.cache, ders);
    }
}

fn reserve_transaction(state: &mut CaCertsCacheState) -> Result<(), CaCertsTransactionExhausted> {
    let reservation = state
        .reservations
        .checked_add(1)
        .ok_or(CaCertsTransactionExhausted)?;
    state.reservations = reservation;
    Ok(())
}

fn publish(cache: &CaCertsCache, ders: Arc<[Vec<u8>]>) {
    let mut state = cache
        .state
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    state.ders = Some(ders);
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! assert_not_impl {
        ($type:ty: $bound:path) => {{
            struct Check<T: ?Sized>(std::marker::PhantomData<T>);
            trait AmbiguousIfImpl<A> {
                fn check() {}
            }
            impl<T: ?Sized> AmbiguousIfImpl<()> for Check<T> {}
            impl<T: ?Sized + $bound> AmbiguousIfImpl<u8> for Check<T> {}
            let _ = <Check<$type> as AmbiguousIfImpl<_>>::check;
        }};
    }

    #[test]
    fn snapshots_survive_replacement_without_copying_der_bytes() {
        let cache = CaCertsCache::default();
        cache.replace(vec![vec![1, 2, 3]]).unwrap();

        let first = cache.snapshot().expect("first certificate set");
        cache.replace(vec![vec![4, 5, 6]]).unwrap();

        assert_eq!(first.as_ref(), [vec![1, 2, 3]]);
        assert_eq!(
            cache.snapshot().expect("replacement").as_ref(),
            [vec![4, 5, 6]]
        );
        assert!(cache.clear().unwrap());
        assert!(!cache.clear().unwrap());
    }

    #[test]
    fn store_intents_are_move_only_and_publish_prebuilt_identity() {
        assert_not_impl!(CaCertsLazyFillIntent: Clone);
        assert_not_impl!(CaCertsExplicitReplaceIntent: Clone);

        let cache = Arc::new(CaCertsCache::default());
        let CaCertsLookup::LazyFill(fill) = cache.snapshot_or_lazy_fill().unwrap() else {
            panic!("empty cache reserves a lazy fill")
        };
        let prepared: Arc<[Vec<u8>]> = Arc::from([vec![1, 2, 3]]);
        let identity = Arc::clone(&prepared);

        fill.publish(prepared);
        assert!(Arc::ptr_eq(
            &identity,
            &cache.snapshot().expect("published snapshot")
        ));
    }

    #[test]
    fn later_failed_reservation_does_not_suppress_earlier_success() {
        let cache = Arc::new(CaCertsCache::default());
        let first = cache.explicit_replace().unwrap();
        let failed = cache.explicit_replace().unwrap();
        drop(failed);

        first.publish(Arc::from([vec![1]]));
        assert_eq!(cache.snapshot().unwrap().as_ref(), [vec![1]]);
    }

    #[test]
    fn later_cancelled_reservation_does_not_suppress_earlier_success() {
        let cache = Arc::new(CaCertsCache::default());
        let CaCertsLookup::LazyFill(first) = cache.snapshot_or_lazy_fill().unwrap() else {
            panic!("empty cache reserves a lazy fill")
        };
        let cancelled = cache.explicit_replace().unwrap();
        drop(cancelled);

        first.publish(Arc::from([vec![2]]));
        assert_eq!(cache.snapshot().unwrap().as_ref(), [vec![2]]);
    }

    #[test]
    fn clear_and_load_linearize_at_their_successful_store() {
        let cache = Arc::new(CaCertsCache::default());
        cache.replace(vec![vec![0]]).unwrap();
        let load_after_clear = cache.explicit_replace().unwrap();

        assert!(cache.clear().unwrap());
        load_after_clear.publish(Arc::from([vec![3]]));
        assert_eq!(cache.snapshot().unwrap().as_ref(), [vec![3]]);

        let load_before_clear = cache.explicit_replace().unwrap();
        load_before_clear.publish(Arc::from([vec![4]]));
        assert!(cache.clear().unwrap());
        assert!(cache.snapshot().is_none());
    }

    #[test]
    fn two_successes_linearize_in_publication_order() {
        let cache = Arc::new(CaCertsCache::default());
        let first = cache.explicit_replace().unwrap();
        let second = cache.explicit_replace().unwrap();

        second.publish(Arc::from([vec![2]]));
        first.publish(Arc::from([vec![1]]));
        assert_eq!(cache.snapshot().unwrap().as_ref(), [vec![1]]);

        let third = cache.explicit_replace().unwrap();
        let fourth = cache.explicit_replace().unwrap();
        third.publish(Arc::from([vec![3]]));
        fourth.publish(Arc::from([vec![4]]));
        assert_eq!(cache.snapshot().unwrap().as_ref(), [vec![4]]);
    }

    #[test]
    fn final_reservation_publishes_once_and_exhaustion_preserves_state() {
        let cache = Arc::new(CaCertsCache::default());
        {
            let mut state = cache.state.write().unwrap();
            state.reservations = u64::MAX - 1;
        }
        let final_intent = cache.explicit_replace().unwrap();
        let final_snapshot: Arc<[Vec<u8>]> = Arc::from([vec![9]]);
        final_intent.publish(Arc::clone(&final_snapshot));

        assert_eq!(
            cache.explicit_replace().unwrap_err(),
            CaCertsTransactionExhausted
        );
        assert_eq!(cache.clear().unwrap_err(), CaCertsTransactionExhausted);
        assert_eq!(
            cache.replace(vec![vec![0]]).unwrap_err(),
            CaCertsTransactionExhausted
        );
        assert!(Arc::ptr_eq(
            &final_snapshot,
            &cache
                .snapshot()
                .expect("exhaustion preserves final snapshot")
        ));
    }
}
