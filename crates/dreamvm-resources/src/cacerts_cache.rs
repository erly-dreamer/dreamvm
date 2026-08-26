//! VM-owned cache for the operating-system CA certificate set.
//!
//! The cache retains raw DER bytes rather than BEAM terms. Callers build fresh
//! terms for the process heap that receives `public_key:cacerts_get/0`.

use std::sync::{Arc, RwLock};

#[derive(Debug, Default)]
struct CaCertsCacheState {
    generation: u64,
    ders: Option<Arc<[Vec<u8>]>>,
}

/// The cache cannot issue another publication generation without wrapping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CaCertsGenerationExhausted;

/// One exact cache read or a move-only authority to fill the observed miss.
#[doc(hidden)]
#[derive(Debug)]
pub enum CaCertsLookup {
    /// The cache already held one immutable DER snapshot.
    Cached(Arc<[Vec<u8>]>),
    /// The cache was empty and this exact generation may fill it.
    LazyFill(CaCertsLazyFillIntent),
}

/// Move-only authority to publish one successful lazy load.
///
/// The exact cache and generation are captured on the caller before worker
/// admission. A clear or any later publication intent makes this intent stale,
/// so delayed worker completion cannot repopulate or replace newer state.
#[doc(hidden)]
#[derive(Debug)]
pub struct CaCertsLazyFillIntent {
    cache: Arc<CaCertsCache>,
    generation: u64,
}

/// Move-only authority to publish one explicit cache replacement.
///
/// The exact cache and generation are captured on the caller before worker
/// admission. A later load or clear wins even if this intent completes later.
#[doc(hidden)]
#[derive(Debug)]
pub struct CaCertsExplicitReplaceIntent {
    cache: Arc<CaCertsCache>,
    generation: u64,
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

    /// Capture the current snapshot or reserve an exact lazy-fill generation.
    ///
    /// Snapshot selection and miss reservation occur under one write lock, so
    /// the worker never has to rediscover an ambient VM or cache.
    #[doc(hidden)]
    pub fn snapshot_or_lazy_fill(
        self: &Arc<Self>,
    ) -> Result<CaCertsLookup, CaCertsGenerationExhausted> {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(ders) = state.ders.as_ref() {
            return Ok(CaCertsLookup::Cached(Arc::clone(ders)));
        }
        let generation = reserve_generation(&mut state)?;
        Ok(CaCertsLookup::LazyFill(CaCertsLazyFillIntent {
            cache: Arc::clone(self),
            generation,
        }))
    }

    /// Reserve the exact generation for one explicit cache replacement.
    #[doc(hidden)]
    pub fn explicit_replace(
        self: &Arc<Self>,
    ) -> Result<CaCertsExplicitReplaceIntent, CaCertsGenerationExhausted> {
        let generation = reserve_generation(
            &mut self
                .state
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )?;
        Ok(CaCertsExplicitReplaceIntent {
            cache: Arc::clone(self),
            generation,
        })
    }

    /// Replace the cached certificate set on the synchronous compatibility
    /// path.
    ///
    /// # Errors
    ///
    /// Returns [`CaCertsGenerationExhausted`] without changing the cache when
    /// its non-wrapping generation space is exhausted.
    pub fn replace(&self, ders: Vec<Vec<u8>>) -> Result<(), CaCertsGenerationExhausted> {
        self.replace_prebuilt(ders.into())
    }

    /// Replace the cache with a snapshot whose allocation is already complete.
    ///
    /// The generation advance and `Arc` swap occur under one lock. Exhaustion
    /// preserves both the prior snapshot and the final representable
    /// generation.
    ///
    /// # Errors
    ///
    /// Returns [`CaCertsGenerationExhausted`] without changing the cache when
    /// its non-wrapping generation space is exhausted.
    pub fn replace_prebuilt(&self, ders: Arc<[Vec<u8>]>) -> Result<(), CaCertsGenerationExhausted> {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reserve_generation(&mut state)?;
        state.ders = Some(ders);
        Ok(())
    }

    /// Clear the cache, returning whether it held a certificate set.
    ///
    /// An empty clear still advances the generation so an in-flight lazy fill
    /// cannot repopulate the cache after the caller observed `false`.
    ///
    /// # Errors
    ///
    /// Returns [`CaCertsGenerationExhausted`] without changing the cache when
    /// its non-wrapping generation space is exhausted.
    pub fn clear(&self) -> Result<bool, CaCertsGenerationExhausted> {
        let mut state = self
            .state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reserve_generation(&mut state)?;
        Ok(state.ders.take().is_some())
    }
}

impl CaCertsLazyFillIntent {
    /// Publish a fully allocated DER snapshot if this generation is current.
    ///
    /// This consumes the move-only intent. Publication only compares one
    /// scalar and swaps one `Arc` while holding the cache lock.
    #[doc(hidden)]
    #[must_use]
    pub fn publish(self, ders: Arc<[Vec<u8>]>) -> bool {
        publish_if_current(&self.cache, self.generation, ders)
    }
}

impl CaCertsExplicitReplaceIntent {
    /// Publish a fully allocated DER snapshot if this generation is current.
    ///
    /// This consumes the move-only intent. Publication only compares one
    /// scalar and swaps one `Arc` while holding the cache lock.
    #[doc(hidden)]
    #[must_use]
    pub fn publish(self, ders: Arc<[Vec<u8>]>) -> bool {
        publish_if_current(&self.cache, self.generation, ders)
    }
}

fn reserve_generation(state: &mut CaCertsCacheState) -> Result<u64, CaCertsGenerationExhausted> {
    let generation = state
        .generation
        .checked_add(1)
        .ok_or(CaCertsGenerationExhausted)?;
    state.generation = generation;
    Ok(generation)
}

fn publish_if_current(cache: &CaCertsCache, generation: u64, ders: Arc<[Vec<u8>]>) -> bool {
    let mut state = cache
        .state
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if state.generation != generation {
        return false;
    }
    state.ders = Some(ders);
    true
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
    fn generation_intents_are_move_only_and_publish_prebuilt_identity() {
        assert_not_impl!(CaCertsLazyFillIntent: Clone);
        assert_not_impl!(CaCertsExplicitReplaceIntent: Clone);

        let cache = Arc::new(CaCertsCache::default());
        let CaCertsLookup::LazyFill(fill) = cache.snapshot_or_lazy_fill().unwrap() else {
            panic!("empty cache reserves a lazy fill")
        };
        let prepared: Arc<[Vec<u8>]> = Arc::from([vec![1, 2, 3]]);
        let identity = Arc::clone(&prepared);

        assert!(fill.publish(prepared));
        assert!(Arc::ptr_eq(
            &identity,
            &cache.snapshot().expect("published snapshot")
        ));
    }

    #[test]
    fn later_load_and_clear_make_older_publications_stale() {
        let cache = Arc::new(CaCertsCache::default());
        let CaCertsLookup::LazyFill(fill) = cache.snapshot_or_lazy_fill().unwrap() else {
            panic!("empty cache reserves a lazy fill")
        };
        let replacement = cache.explicit_replace().unwrap();
        let newer: Arc<[Vec<u8>]> = Arc::from([vec![4, 5, 6]]);

        assert!(!fill.publish(Arc::from([vec![1, 2, 3]])));
        assert!(replacement.publish(Arc::clone(&newer)));
        assert!(Arc::ptr_eq(
            &newer,
            &cache.snapshot().expect("newer replacement")
        ));

        let stale_replace = cache.explicit_replace().unwrap();
        assert!(cache.clear().unwrap());
        assert!(!stale_replace.publish(Arc::from([vec![7, 8, 9]])));
        assert!(cache.snapshot().is_none());
    }

    #[test]
    fn final_generation_publishes_once_and_exhaustion_preserves_state() {
        let cache = Arc::new(CaCertsCache::default());
        {
            let mut state = cache.state.write().unwrap();
            state.generation = u64::MAX - 1;
        }
        let final_intent = cache.explicit_replace().unwrap();
        let final_snapshot: Arc<[Vec<u8>]> = Arc::from([vec![9]]);
        assert!(final_intent.publish(Arc::clone(&final_snapshot)));

        assert_eq!(
            cache.explicit_replace().unwrap_err(),
            CaCertsGenerationExhausted
        );
        assert_eq!(cache.clear().unwrap_err(), CaCertsGenerationExhausted);
        assert_eq!(
            cache.replace(vec![vec![0]]).unwrap_err(),
            CaCertsGenerationExhausted
        );
        assert!(Arc::ptr_eq(
            &final_snapshot,
            &cache
                .snapshot()
                .expect("exhaustion preserves final snapshot")
        ));
    }
}
