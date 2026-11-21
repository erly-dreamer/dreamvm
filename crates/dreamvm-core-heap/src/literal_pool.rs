//! The VM's global literal pool: one append-only word arena that holds every
//! module's literals and every `persistent_term` binding.
//!
//! A `SPACE_LITERAL` pointer is a plain index into this arena. Processes read it
//! through an immutable `Arc<[RawWord]>` snapshot (`RegionOwner::lit`), so the
//! interpreter and the JIT see one contiguous slice. Every snapshot is a prefix of
//! the arena, and a word never changes once appended, so a longer snapshot always
//! answers every index a shorter one does.
//!
//! Appending is amortized `O(appended words)`: words go into the arena under the
//! pool lock and are published into a new snapshot only when a reader needs an
//! index the current snapshot does not cover ([`LiteralPool::covering`]). Module
//! loading publishes eagerly because the loaded code is about to run; a
//! `persistent_term:put/2` does not, and the first lookup that needs the new
//! binding publishes once for every put before it.
//!
//! Nothing is reclaimed yet: a replaced or erased binding and the literals of a
//! module whose `on_load` failed stay in the arena.

use std::sync::{Arc, Mutex, MutexGuard};

use dreamvm_core_word::RawWord;

struct PoolState {
    /// Every word ever appended. Index `0` is a reserved `[]`.
    words: Vec<RawWord>,
    /// The latest published snapshot, a prefix of `words`.
    published: Arc<[RawWord]>,
}

impl PoolState {
    fn publish(&mut self) -> Arc<[RawWord]> {
        if self.published.len() < self.words.len() {
            self.published = Arc::from(self.words.as_slice());
        }
        Arc::clone(&self.published)
    }
}

/// The append-only literal arena shared by one VM's code server and
/// `persistent_term` table.
pub struct LiteralPool {
    state: Mutex<PoolState>,
}

impl Default for LiteralPool {
    fn default() -> Self {
        Self::new()
    }
}

impl core::fmt::Debug for LiteralPool {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LiteralPool")
            .field("len", &self.len())
            .finish()
    }
}

impl LiteralPool {
    /// An arena holding only the reserved `[]` at index `0`.
    #[must_use]
    pub fn new() -> Self {
        let words = vec![RawWord::nil()];
        let published = Arc::from(words.as_slice());
        Self {
            state: Mutex::new(PoolState { words, published }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The number of appended words, published or not.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().words.len()
    }

    /// Always `false`: index `0` is reserved.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        false
    }

    /// The latest published snapshot. It may omit words appended since the last
    /// publication; use [`Self::covering`] for an index that must resolve.
    #[must_use]
    pub fn snapshot(&self) -> Arc<[RawWord]> {
        Arc::clone(&self.lock().published)
    }

    /// A snapshot holding at least the first `len` words, publishing a new one if
    /// the latest is shorter.
    #[must_use]
    pub fn covering(&self, len: usize) -> Arc<[RawWord]> {
        let mut state = self.lock();
        if state.published.len() >= len {
            return Arc::clone(&state.published);
        }
        state.publish()
    }

    /// Publishes every appended word and returns that snapshot.
    #[must_use]
    pub fn publish(&self) -> Arc<[RawWord]> {
        self.lock().publish()
    }

    /// Runs `f` on the arena so it can append words, which it addresses from the
    /// arena's current length. `f` must only append. If it fails, everything it
    /// appended is removed: no snapshot can hold words that were never published.
    pub fn append<R, E>(&self, f: impl FnOnce(&mut Vec<RawWord>) -> Result<R, E>) -> Result<R, E> {
        let mut state = self.lock();
        let base = state.words.len();
        let out = f(&mut state.words);
        if out.is_err() {
            state.words.truncate(base);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_publish_lazily_and_snapshots_stay_prefixes() {
        let pool = LiteralPool::new();
        let first = pool.snapshot();
        assert_eq!(first.len(), 1);

        let idx = pool
            .append::<_, ()>(|words| {
                let idx = words.len();
                words.push(RawWord::tuple_header(1));
                words.push(RawWord::small(7));
                Ok(idx)
            })
            .unwrap();
        assert_eq!(idx, 1);
        assert_eq!(pool.len(), 3);
        // Appending alone publishes nothing.
        assert_eq!(pool.snapshot().len(), 1);

        let covered = pool.covering(idx + 2);
        assert_eq!(covered.len(), 3);
        assert_eq!(covered[2], RawWord::small(7));
        // A covered request reuses the published snapshot.
        assert!(Arc::ptr_eq(&covered, &pool.covering(2)));
        assert_eq!(&covered[..1], &first[..]);
    }

    #[test]
    fn failed_append_leaves_no_words() {
        let pool = LiteralPool::new();
        let res: Result<(), &str> = pool.append(|words| {
            words.push(RawWord::small(1));
            Err("refused")
        });
        assert!(res.is_err());
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.publish().len(), 1);
    }
}
