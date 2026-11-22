//! A large map built from a list in slices, as OTP builds one in bulk
//! (`hashmap_from_validated_list`, `hashmap_from_unsorted_array`): every
//! pair is collected once, a key seen again keeps its later value, and the
//! canonical trie is then built bottom up, never one put at a time.
//!
//! The pairs' words stay in the caller's rooted words, where a collection
//! between slices updates them in place; the build refers to them by index.
//! The subtrees built so far sit on a short stack at the end of those words.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use dreamvm_core_word::RawWord;

use crate::ProcWordVec;
use crate::hamt::{alloc_hamt_node, hamt_keys_eq_in_heap};
use crate::region::{HeapErr, HeapMut};

/// A pair's index among the caller's pair words and its map hash.
#[derive(Clone, Copy)]
struct Entry {
    hash: u64,
    pair: u32,
}

enum Task {
    /// Build the subtrie of `entries[start..end]` below `shift` hash bits.
    Build {
        shift: u32,
        start: usize,
        end: usize,
    },
    /// Make a node of the last `children` results.
    Assemble {
        head_size: Option<usize>,
        bitmap: u16,
        children: usize,
    },
}

/// Hashes that are already map hashes need no more mixing.
#[derive(Default)]
struct HashIsKey(u64);

impl Hasher for HashIsKey {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 << 8) | u64::from(b);
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = n;
    }
}

/// A map being built from pairs: first [`Self::add`] each pair, then
/// [`Self::build`] the trie in slices.
#[derive(Default)]
pub struct HamtBulk {
    entries: Vec<Entry>,
    /// The first entry of each hash, and each entry's next of the same hash.
    by_hash: HashMap<u64, u32, BuildHasherDefault<HashIsKey>>,
    same_hash: Vec<u32>,
    tasks: Vec<Task>,
    started: bool,
    leaves: u64,
}

const NO_ENTRY: u32 = u32::MAX;

impl HamtBulk {
    /// No pairs yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The number of distinct keys added.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// The leaves built so far.
    #[must_use]
    pub fn leaves_built(&self) -> u64 {
        self.leaves
    }

    /// Whether no pair was added.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Adds `k => v`, whose words the caller keeps at `roots[base..]` two to
    /// a pair; a key added before keeps its place and takes `v`.
    pub fn add(
        &mut self,
        heap: &HeapMut<'_>,
        roots: &mut ProcWordVec,
        base: usize,
        k: RawWord,
        v: RawWord,
    ) -> Result<(), HeapErr> {
        let hash = crate::etf_wire::otp_map_hash(heap, k);
        let mut at = self.by_hash.get(&hash).copied().unwrap_or(NO_ENTRY);
        let first = at;
        while at != NO_ENTRY {
            let pair = base + 2 * self.entries[at as usize].pair as usize;
            if hamt_keys_eq_in_heap(heap, roots[pair], k) {
                roots[pair + 1] = v;
                return Ok(());
            }
            at = self.same_hash[at as usize];
        }
        let index = u32::try_from(self.entries.len()).map_err(|_| HeapErr::BadMap)?;
        let pair = u32::try_from((roots.len() - base) / 2).map_err(|_| HeapErr::BadMap)?;
        roots.push(k);
        roots.push(v);
        self.entries.push(Entry { hash, pair });
        self.same_hash.push(first);
        self.by_hash.insert(hash, index);
        Ok(())
    }

    /// The distinct pairs, in the order they were first added.
    pub fn pairs<'r>(
        &self,
        roots: &'r [RawWord],
        base: usize,
    ) -> impl Iterator<Item = (RawWord, RawWord)> + 'r {
        let pairs: Vec<usize> = self.entries.iter().map(|e| e.pair as usize).collect();
        pairs
            .into_iter()
            .map(move |p| (roots[base + 2 * p], roots[base + 2 * p + 1]))
    }

    /// Builds the trie of the added pairs (more than a flatmap holds) in
    /// slices of about `units` entries of work; `Some` with the trie once it
    /// is built. Results so far are kept at the end of `roots`, past the
    /// pairs at `roots[base..]`.
    pub fn build(
        &mut self,
        heap: &mut HeapMut<'_>,
        roots: &mut ProcWordVec,
        base: usize,
        units: u64,
    ) -> Result<Option<RawWord>, HeapErr> {
        if !self.started {
            self.started = true;
            // Collecting is done; the hash index is not needed again.
            self.by_hash = HashMap::default();
            self.same_hash = Vec::new();
            self.tasks.push(Task::Build {
                shift: 0,
                start: 0,
                end: self.entries.len(),
            });
        }
        let results = base + 2 * self.entries.len();
        let mut spent = 0u64;
        while let Some(task) = self.tasks.pop() {
            if spent >= units {
                self.tasks.push(task);
                return Ok(None);
            }
            match task {
                Task::Assemble {
                    head_size,
                    bitmap,
                    children,
                } => {
                    let split = roots.len() - children;
                    let mut words = Vec::with_capacity(1 + children);
                    let hdr = match head_size {
                        Some(size) => {
                            words.push(RawWord::small(size as i64));
                            RawWord::hamt_head_header(bitmap as u32)
                        }
                        None => RawWord::hamt_inner_header(bitmap as u32),
                    };
                    words.extend_from_slice(&roots[split..]);
                    roots.truncate(split);
                    roots.push(alloc_hamt_node(heap, hdr, &words));
                    spent += 1;
                }
                Task::Build { shift, start, end } => {
                    spent += (end - start) as u64;
                    if shift > 0 && start + 1 == end {
                        let leaf = self.leaf(heap, roots, base, start);
                        roots.push(leaf);
                    } else if shift >= 64 {
                        // A collision node keeps its leaves in term order.
                        let mut leaves = Vec::with_capacity(end - start);
                        for i in start..end {
                            leaves.push(self.leaf(heap, roots, base, i));
                        }
                        leaves.sort_by(|&a, &b| {
                            let ka = heap
                                .object_tail(a, dreamvm_core_word::TAG_CONS)
                                .map(|c| c[0]);
                            let kb = heap
                                .object_tail(b, dreamvm_core_word::TAG_CONS)
                                .map(|c| c[0]);
                            match (ka, kb) {
                                (Some(ka), Some(kb)) => {
                                    crate::compare::beam_cmp_in_heap(heap, ka, kb, true)
                                }
                                _ => core::cmp::Ordering::Equal,
                            }
                        });
                        let hdr = RawWord::hamt_collision_header(leaves.len());
                        roots.push(alloc_hamt_node(heap, hdr, &leaves));
                    } else {
                        self.split(shift, start, end);
                    }
                }
            }
        }
        debug_assert_eq!(roots.len(), results + 1);
        Ok(roots.pop())
    }

    /// Orders `entries[start..end]` by their hash nibble at `shift`, keeping
    /// their order within a nibble, and queues a subtrie for each nibble and
    /// then the node of them.
    fn split(&mut self, shift: u32, start: usize, end: usize) {
        let nibble = |e: &Entry| (e.hash.unbounded_shr(shift) & 0xF) as usize;
        let mut counts = [0usize; 16];
        for e in &self.entries[start..end] {
            counts[nibble(e)] += 1;
        }
        let mut offsets = [0usize; 16];
        let mut acc = 0;
        for (o, &c) in offsets.iter_mut().zip(counts.iter()) {
            *o = acc;
            acc += c;
        }
        let mut sorted = vec![Entry { hash: 0, pair: 0 }; end - start];
        let mut next = offsets;
        for e in &self.entries[start..end] {
            let n = nibble(e);
            sorted[next[n]] = *e;
            next[n] += 1;
        }
        self.entries[start..end].copy_from_slice(&sorted);
        let mut bitmap = 0u16;
        let mut runs = Vec::with_capacity(16);
        for n in 0..16 {
            if counts[n] > 0 {
                bitmap |= 1 << n;
                runs.push((start + offsets[n], start + offsets[n] + counts[n]));
            }
        }
        self.tasks.push(Task::Assemble {
            head_size: (shift == 0).then_some(end - start),
            bitmap,
            children: runs.len(),
        });
        for &(rs, re) in runs.iter().rev() {
            self.tasks.push(Task::Build {
                shift: shift + 4,
                start: rs,
                end: re,
            });
        }
    }

    /// The `[K | V]` leaf of entry `i`.
    fn leaf(
        &mut self,
        heap: &mut HeapMut<'_>,
        roots: &ProcWordVec,
        base: usize,
        i: usize,
    ) -> RawWord {
        self.leaves += 1;
        let p = base + 2 * self.entries[i].pair as usize;
        heap.alloc_cons(roots[p], roots[p + 1])
    }
}
