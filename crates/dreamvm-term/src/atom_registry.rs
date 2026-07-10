//! The process-global, immortal, monotonic atom registry -- the load-bearing
//! prerequisite for immediate atoms (task #40 step-b, ADR 0013 section 1.3).
//!
//! # Why this exists
//!
//! Making an atom a tagged-immediate word (`0b011`, ADR 0013 / the N3 playbook
//! section 1.3) means the word carries only a packed *index*, not the canonical
//! `erly_symbols::Atom` (`Arc<str>`). `Term`'s `PartialEq`/`Ord`/`Hash`/`Display`
//! are trait impls with **no atom-table parameter**, so to recover an atom's
//! string / collation key from an immediate word they need a process-global
//! `index -> (Atom, ord0)` table they can reach without threading a runtime
//! handle. `dreamvm-atom-table` cannot serve this: it is a **per-runtime**
//! sharded instance (constructed ~30 places), it recycles indices with a
//! generation counter, and it sits at layer 5 -- *above* `dreamvm-term` (layer
//! 4), so `Term`'s trait impls cannot depend on it. This registry is that
//! missing piece, and it lives here in `dreamvm-term` precisely so the
//! parameterless trait impls can reach it.
//!
//! # The invariants that make immediate atoms sound
//!
//! - **Canonical.** One index per unique atom name, process-wide. Every atom
//!   `Term` routes its index assignment through [`intern`], so
//!   index-equality `<=>` name-equality -- which is what lets an immediate
//!   atom's `Eq` be a bare word compare (OTP `am_X == am_Y`). Two different
//!   `dreamvm-atom-table` instances assign *different* per-shard indices to the
//!   same name; this registry is the single source of index truth that the
//!   immediate word encodes, so those per-runtime indices never leak into atom
//!   identity.
//! - **Immortal + monotonic.** Atoms are never recycled: an index, once
//!   assigned, is valid for the life of the process. This is MORE OTP-faithful
//!   than the per-runtime table's generational recycling (OTP's atom table is
//!   effectively never GC'd; atom GC is experimental and off by default) and it
//!   removes the generation/ABA machinery entirely -- an immediate word needs
//!   no generation bits.
//! - **Stable-address entries.** Each entry is `Box::leak`ed to a `&'static
//!   AtomEntry`, so its address never changes even as the index vector grows.
//!   This is what lets [`resolve`] hand out a `&'static AtomEntry` (hence a
//!   `&'static AtomIndex`) that the `Term::view` projection can return as
//!   `ReprView::Atom(&'a AtomIndex)` with **zero downstream churn** -- the
//!   ~320 workspace sites that match `ReprView::Atom(a)` keep borrowing a real
//!   `&AtomIndex`, now pointing into the immortal registry instead of a boxed
//!   payload. (An index-only-by-value arm would have forced edits across all of
//!   them; the immortal registry is what avoids that.)
//!
//! # Concurrency
//!
//! Reads (`resolve` / `ord0`) are hot; interns are rare (one per unique name,
//! and effectively zero after warmup -- atoms are immortal). This first cut
//! uses a single `RwLock`: correct and simple, with `Box::leak`ed entries so a
//! recovered `&'static AtomEntry` outlives any lock guard. A `RwLock` *read*
//! per atom comparison could bounce a cache line under the multi-scheduler
//! default; a lock-free append-only read path (an atomically-published
//! segmented store) is the documented follow-up if the immediate-atom flip's
//! measurement shows the read cost regresses the atom-heavy rows. It is
//! deliberately NOT done here: correctness first, then measure, then optimise.
//!
//! # ADR 0004
//!
//! This does not fork identity. The registry maps an index to the canonical
//! `erly_symbols::Atom` (via [`AtomIndex`], which wraps it); `Atom` remains the
//! identity type and the authority for equality/ordering. The registry is an
//! index cache over it -- the exact "in-VM packed handle over a canonical
//! identity" shape ADR 0004 already blesses for `AtomIndex`.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

use erly_symbols::Atom;

use crate::AtomIndex;

/// The 24-bit index ceiling (`(1 << 24) - 1`), matching [`AtomIndex`]'s
/// `INDEX_BITS` and `dreamvm-atom-table`'s hard index ceiling. A monotonic,
/// never-recycled registry that reaches this bound is a `system_limit`
/// condition; see [`AtomRegistry::intern_atom`].
const INDEX_CEILING: usize = (1 << 24) - 1;

/// One immortal registry entry: the canonical [`AtomIndex`] for a name plus its
/// OTP `ord0` collation key.
///
/// Entries are `Box::leak`ed, so `&'static AtomEntry` references handed out by
/// [`AtomRegistry::resolve`] are valid for the life of the process and never
/// move as the index vector grows.
#[derive(Debug)]
pub struct AtomEntry {
    /// The canonical identity: the `erly_symbols::Atom` (`Arc<str>`) packed with
    /// this registry's monotonic index (generation 0 -- atoms never recycle).
    atom_index: AtomIndex,
    /// The OTP `ord0` collation key: the first up-to-4 name bytes packed with
    /// OTP's staggered-shift formula, for lexicographic atom ordering without a
    /// full string compare (BEAM's ord0-then-memcmp). See [`ord0_of`].
    ord0: u32,
}

impl AtomEntry {
    /// The canonical [`AtomIndex`] (carries the `Atom` and the registry index).
    #[inline]
    pub fn atom_index(&self) -> &AtomIndex {
        &self.atom_index
    }

    /// The canonical atom name.
    #[inline]
    pub fn name(&self) -> &str {
        self.atom_index.atom().as_str()
    }

    /// The monotonic registry index (the value an immediate atom word encodes).
    #[inline]
    pub fn index(&self) -> u32 {
        self.atom_index.index()
    }

    /// The OTP `ord0` collation key (see [`ord0_of`]).
    #[inline]
    pub fn ord0(&self) -> u32 {
        self.ord0
    }
}

/// Mutable registry state behind the lock.
struct Inner {
    /// Name -> canonical monotonic index. The key is an owned `Box<str>` so the
    /// map does not borrow the leaked entry's `Arc<str>` and interning does not
    /// double-allocate the name on the hot (already-present) path.
    by_name: HashMap<Box<str>, u32>,
    /// Index -> immortal entry. Append-only; `entries[i]` is the entry with
    /// index `i`. The stored value is a `&'static` reference to a leaked box, so
    /// the entry's address is stable even when this vector reallocates.
    entries: Vec<&'static AtomEntry>,
}

/// The process-global atom registry. See the [module docs](self).
pub struct AtomRegistry {
    inner: RwLock<Inner>,
}

static REGISTRY: OnceLock<AtomRegistry> = OnceLock::new();

/// The process-global registry singleton.
#[inline]
pub fn global() -> &'static AtomRegistry {
    REGISTRY.get_or_init(AtomRegistry::new)
}

/// Intern `name` into the global registry, returning its canonical [`AtomIndex`].
///
/// Convenience wrapper over [`global`] + [`AtomRegistry::intern`].
#[inline]
pub fn intern(name: &str) -> AtomIndex {
    global().intern(name)
}

/// Intern `atom` into the global registry, returning its canonical [`AtomIndex`].
///
/// Convenience wrapper over [`global`] + [`AtomRegistry::intern_atom`].
#[inline]
pub fn intern_atom(atom: &Atom) -> AtomIndex {
    global().intern_atom(atom)
}

/// Recover the immortal entry for a canonical registry index, or `None` if the
/// index was never assigned. Convenience wrapper over [`global`].
#[inline]
pub fn resolve(index: u32) -> Option<&'static AtomEntry> {
    global().resolve(index)
}

impl AtomRegistry {
    /// A fresh, empty registry. Use [`global`] for the process singleton; a
    /// standalone instance exists only for tests (isolation from the singleton's
    /// accumulated state).
    fn new() -> Self {
        Self {
            inner: RwLock::new(Inner {
                by_name: HashMap::new(),
                entries: Vec::new(),
            }),
        }
    }

    /// Intern `name`, returning its canonical [`AtomIndex`] (interning if absent).
    pub fn intern(&self, name: &str) -> AtomIndex {
        let atom = name
            .parse::<Atom>()
            .expect("atom_registry::intern called with a name that is not a valid atom");
        self.intern_atom(&atom)
    }

    /// Intern `atom`, returning its canonical [`AtomIndex`] (interning if absent).
    ///
    /// The returned index is the single process-wide identity for the atom's
    /// name: two calls with equal names return equal indices, regardless of
    /// which thread or which `dreamvm-atom-table` instance the caller came from.
    ///
    /// # Panics
    ///
    /// Panics if the registry would exceed the 24-bit [`INDEX_CEILING`]. A
    /// monotonic, never-recycled registry reaching 16M distinct atoms is a
    /// `system_limit` condition and, in single-tenant DREAM, an invariant
    /// violation: the *tabled* atom path (`list_to_atom` via
    /// `dreamvm-atom-table`) enforces the OTP `+t` cap (default 1M) and returns
    /// a typed error long before this bound, so the only way to reach it is
    /// through the untabled `Term::atom` path, which is compile-time bounded.
    /// A hard cap here is a correctness bound (`docs/stewardship/resilience.md`).
    pub fn intern_atom(&self, atom: &Atom) -> AtomIndex {
        let name = atom.as_str();

        // Fast path: read lock, atom already present.
        {
            let inner = self.inner.read().expect("atom registry lock poisoned");
            if let Some(&index) = inner.by_name.get(name) {
                // The entry's `AtomIndex` is the canonical one; clone it (an
                // `Arc<str>` refcount bump) rather than rebuilding.
                return inner.entries[index as usize].atom_index().clone();
            }
        }

        // Slow path: write lock, insert if still absent (another writer may have
        // beaten us between the read and the write).
        let mut inner = self.inner.write().expect("atom registry lock poisoned");
        if let Some(&index) = inner.by_name.get(name) {
            return inner.entries[index as usize].atom_index().clone();
        }

        let index_usize = inner.entries.len();
        assert!(
            index_usize <= INDEX_CEILING,
            "atom registry exceeded the 24-bit index ceiling ({INDEX_CEILING} atoms): \
             system_limit -- the tabled path caps at OTP `+t` (default 1M) well before this"
        );
        let index = index_usize as u32;

        let entry: &'static AtomEntry = Box::leak(Box::new(AtomEntry {
            atom_index: AtomIndex::pack(atom.clone(), index, 0),
            ord0: ord0_of(name),
        }));

        inner.by_name.insert(Box::from(name), index);
        inner.entries.push(entry);

        entry.atom_index().clone()
    }

    /// Recover the immortal entry for `index`, or `None` if `index` was never
    /// assigned. The returned reference is valid for the life of the process.
    #[inline]
    pub fn resolve(&self, index: u32) -> Option<&'static AtomEntry> {
        let inner = self.inner.read().expect("atom registry lock poisoned");
        inner.entries.get(index as usize).copied()
    }

    /// The OTP `ord0` collation key for `index`, or `None` if unassigned.
    #[inline]
    pub fn ord0(&self, index: u32) -> Option<u32> {
        self.resolve(index).map(AtomEntry::ord0)
    }

    /// The number of distinct atoms interned so far.
    pub fn len(&self) -> usize {
        self.inner
            .read()
            .expect("atom registry lock poisoned")
            .entries
            .len()
    }

    /// Whether the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Compute the OTP-compatible `ord0` collation key for an atom name.
///
/// Packs the first up-to-4 bytes with OTP's staggered-shift formula
/// `(c[0] << 23) + (c[1] << 15) + (c[2] << 7) + (c[3] >> 1)` (missing bytes
/// treated as `0`). The shifts space the bytes so a signed difference of two
/// ord0 values reproduces lexicographic order without byte-boundary aliasing,
/// and leave the sign bit clear so the subtraction never overflows into it.
/// Verified against OTP `erts/emulator/beam/atom.c:173-184`.
///
/// This duplicates `dreamvm-atom-table`'s `ord0_of` by necessity: that crate is
/// at layer 5 (above `dreamvm-term`), so it cannot be imported here. The formula
/// is a small, frozen, OTP-defined pure function; both copies are pinned to the
/// same OTP source and guarded by the same collation tests.
fn ord0_of(name: &str) -> u32 {
    let b = name.as_bytes();
    let byte = |i: usize| -> u32 { u32::from(if i < b.len() { b[i] } else { 0 }) };
    (byte(0) << 23) + (byte(1) << 15) + (byte(2) << 7) + (byte(3) >> 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intern_same_name_twice_returns_canonical_equal_index() {
        let reg = AtomRegistry::new();
        let a = reg.intern("ok");
        let b = reg.intern("ok");
        // Canonical: equal names -> equal packed index (identity), not just
        // equal-by-string. This is the property immediate-atom `Eq` relies on:
        // index-equality <=> name-equality.
        assert_eq!(
            a.index(),
            b.index(),
            "same name must get the same registry index"
        );
        assert_eq!(a, b);
    }

    #[test]
    fn intern_different_names_get_distinct_monotonic_indices() {
        let reg = AtomRegistry::new();
        let a = reg.intern("alpha");
        let b = reg.intern("beta");
        let c = reg.intern("gamma");
        assert_eq!(a.index(), 0);
        assert_eq!(b.index(), 1);
        assert_eq!(c.index(), 2);
        assert_ne!(a.index(), b.index());
    }

    #[test]
    fn resolve_round_trips_name_and_index() {
        let reg = AtomRegistry::new();
        let idx = reg.intern("hello_world");
        let entry = reg.resolve(idx.index()).expect("just interned");
        assert_eq!(entry.name(), "hello_world");
        assert_eq!(entry.index(), idx.index());
        assert_eq!(entry.atom_index(), &idx);
    }

    #[test]
    fn resolve_unassigned_index_is_none() {
        let reg = AtomRegistry::new();
        reg.intern("only");
        assert!(reg.resolve(1).is_none(), "index 1 was never assigned");
        assert!(reg.resolve(999).is_none());
    }

    #[test]
    fn ord0_matches_the_otp_staggered_shift_formula() {
        let reg = AtomRegistry::new();
        let idx = reg.intern("abcd");
        // OTP packs "abcd" as (0x61<<23)+(0x62<<15)+(0x63<<7)+(0x64>>1) =
        // 0x30B131B2 (erts/emulator/beam/atom.c:173-184).
        let expected = (u32::from(b'a') << 23)
            + (u32::from(b'b') << 15)
            + (u32::from(b'c') << 7)
            + (u32::from(b'd') >> 1);
        assert_eq!(expected, 0x30B1_31B2);
        assert_eq!(reg.ord0(idx.index()), Some(expected));
    }

    #[test]
    fn ord0_preserves_lexicographic_order_for_short_and_differing_names() {
        let reg = AtomRegistry::new();
        // "apple" < "zebra": ord0 must reflect it (first byte differs).
        let apple = reg.ord0(reg.intern("apple").index()).unwrap();
        let zebra = reg.ord0(reg.intern("zebra").index()).unwrap();
        assert!(apple < zebra);
        // Short name zero-pads the missing bytes (OTP `for(; i<4; ++i) c[i]=0`).
        let ab = reg.ord0(reg.intern("ab").index()).unwrap();
        assert_eq!(ab, (u32::from(b'a') << 23) + (u32::from(b'b') << 15));
    }

    #[test]
    fn resolved_reference_stays_valid_across_further_interns() {
        // The immortal / stable-address invariant: a `&'static AtomEntry` handed
        // out by `resolve` must remain valid even after many more interns force
        // the index `Vec` to reallocate. This is what lets `Term::view` return
        // `ReprView::Atom(&'a AtomIndex)` borrowing the registry.
        let reg = AtomRegistry::new();
        let first = reg.resolve(reg.intern("first").index()).unwrap();
        let first_name_ptr = first.name().as_ptr();
        for i in 0..10_000 {
            reg.intern(&format!("filler_{i}"));
        }
        // The original reference is still readable and unmoved.
        assert_eq!(first.name(), "first");
        assert_eq!(first.name().as_ptr(), first_name_ptr, "entry must not move");
    }

    #[test]
    fn concurrent_interns_agree_on_the_canonical_index() {
        use std::sync::Arc;
        use std::thread;

        // The canonicality guarantee under contention: every thread interning
        // the same name must observe the SAME index. If two threads could mint
        // two indices for one name, immediate-atom identity (word == word) would
        // split one atom into two -- a silent BEAM divergence. This is the
        // registry's load-bearing concurrency contract.
        let reg = Arc::new(AtomRegistry::new());
        let names: Vec<String> = (0..64).map(|i| format!("shared_{i}")).collect();
        let names = Arc::new(names);

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let reg = Arc::clone(&reg);
                let names = Arc::clone(&names);
                thread::spawn(move || {
                    names
                        .iter()
                        .map(|n| (n.clone(), reg.intern(n).index()))
                        .collect::<Vec<_>>()
                })
            })
            .collect();

        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();

        // All threads must agree on the index for any given name.
        let mut canonical: HashMap<String, u32> = HashMap::new();
        for thread_result in &results {
            for (name, index) in thread_result {
                let entry = canonical.entry(name.clone()).or_insert(*index);
                assert_eq!(*entry, *index, "threads disagree on the index for {name:?}");
            }
        }
        // Exactly 64 distinct atoms were interned, no duplicates minted.
        assert_eq!(reg.len(), 64);
    }
}
