//! VM-owned cache for the operating-system CA certificate set.
//!
//! The cache retains raw DER bytes rather than BEAM terms. Callers build fresh
//! terms for the process heap that receives `public_key:cacerts_get/0`.

use std::sync::{Arc, RwLock};

/// Raw CA certificate bytes cached for one VM.
#[derive(Debug, Default)]
pub struct CaCertsCache {
    ders: RwLock<Option<Arc<[Vec<u8>]>>>,
}

impl CaCertsCache {
    /// Return a stable snapshot of the cached DER bytes, if loaded.
    ///
    /// Cloning the `Arc` releases the cache lock before callers decode the
    /// certificates and build process-local terms.
    #[must_use]
    pub fn snapshot(&self) -> Option<Arc<[Vec<u8>]>> {
        self.ders
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Replace the cached certificate set.
    pub fn replace(&self, ders: Vec<Vec<u8>>) {
        *self
            .ders
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ders.into());
    }

    /// Clear the cache, returning whether it held a certificate set.
    pub fn clear(&self) -> bool {
        self.ders
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_survive_replacement_without_copying_der_bytes() {
        let cache = CaCertsCache::default();
        cache.replace(vec![vec![1, 2, 3]]);

        let first = cache.snapshot().expect("first certificate set");
        cache.replace(vec![vec![4, 5, 6]]);

        assert_eq!(first.as_ref(), [vec![1, 2, 3]]);
        assert_eq!(
            cache.snapshot().expect("replacement").as_ref(),
            [vec![4, 5, 6]]
        );
        assert!(cache.clear());
        assert!(!cache.clear());
    }
}
