//! Shared helpers for maps BIF bodies.
//!
//! Centralises map-type checking, `{badmap, M}` / `{badkey, K}` exception
//! construction, and the sorted-Vec map representation utilities.
//!
//! ## Two-representation maps
//!
//! Small maps (<=32 entries) are `Repr::Map(SortedMap)`; large maps
//! (>32 entries) are `Repr::HamtMap`, whose shared storage owns a
//! [`HamtStore`](dreamvm_term::HamtStore) and an iteration-snapshot cache.
//! Three helpers give callers access to the map itself.
//!
//! ### `map_repr(t)` -- zero-cost dispatch helper (preferred for read-only BIFs)
//!
//! Returns `Some(MapRepr::Small(&[...]))` or `Some(MapRepr::Large(&HamtStore))`
//! without any allocation or sort. Callers match on the variant and use the
//! right access pattern:
//!
//! - `MapRepr::Small` -- bounded equality scan on a slice of at most 32
//!   entries, O(n).
//! - `MapRepr::Large` -- `get` / `contains_key`, O(log n) HAMT.
//!
//! Use this for single-key read BIFs (`get/2`, `find/2`, `is_key/2`, etc.) --
//! they do not need to sort the full HAMT for a point lookup.
//!
//! ### `enumeration_pairs(t)` -- the undefined-order enumeration (bulk BIFs)
//!
//! Returns the map's pairs in the order every undefined-order surface must
//! report: stored order for a small map, HAMT representation order for a large
//! one. `keys/1`, `values/1`, and `to_list/1` use this, and the
//! `erts_internal:map_next/3` snapshot is built from the same
//! [`Term::hamt_enumeration_order`](dreamvm_term::Term::hamt_enumeration_order)
//! authority, which is what keeps them -- plus `maps:fold/3` and map
//! comprehensions -- consistent with each other.
//!
//! ### `as_map(t)` -- sorted-pairs materialiser (needed for ordered BIFs)
//!
//! Returns `Cow::Borrowed` for small maps (zero cost) and `Cow::Owned` with a
//! freshly-collected, sorted Vec for large maps (O(n log n) allocation).
//! Use this only when the caller genuinely needs ascending term order:
//! `iterator/2`'s `ordered` and `reversed` forms, `without/2`, `with/2`, and
//! the multi-pair mutation helpers that rebuild through the sorted-Vec
//! constructor. `merge/2` preserves the HAMT representation directly.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{HamtStore, ReprView, Term};

// ---------------------------------------------------------------------------
// Map representation helpers
// ---------------------------------------------------------------------------

/// Zero-cost view of a map's internal representation.
///
/// Returned by [`map_repr`]; allows callers to dispatch directly to the
/// appropriate data structure without a sort allocation for HAMT maps.
///
/// - `Small` wraps a sorted `&[(Term, Term)]` slice from `SortedMap`.
/// - `Large` wraps a `&HamtStore` from `HamtMap`.
pub enum MapRepr<'a> {
    /// Small map (<=32 entries): key-value slice. Equality scan is O(n).
    Small(&'a [(Term, Term)]),
    /// Large map (>32 entries): persistent HAMT. `.get()` / `.contains_key()` are O(log n).
    Large(&'a HamtStore),
}

/// Return the zero-cost map representation, or `None` if `t` is not a map.
///
/// Prefer this over [`as_map`] for single-key read operations (`get/2`,
/// `find/2`, `is_key/2`, `size/1`, `take/2`).  For `MapRepr::Large`, callers
/// use `hamt.get(key)` and `hamt.contains_key(key)` directly at O(log n),
/// avoiding the O(n log n) full-sort that `as_map` pays for `Repr::HamtMap`.
#[inline]
pub fn map_repr(t: &Term) -> Option<MapRepr<'_>> {
    match t.view() {
        ReprView::Map(sm) => Some(MapRepr::Small(sm.as_slice())),
        ReprView::HamtMap(hamt) => Some(MapRepr::Large(hamt)),
        _ => None,
    }
}

/// Convenience: look up a key using the zero-cost `MapRepr`.
///
/// O(n), bounded at 32 entries, for a small map and O(log n) for a HAMT.
/// Returns `Some(&value)` if found.
#[inline]
pub fn map_repr_get<'a>(repr: &'a MapRepr<'_>, key: &Term) -> Option<&'a Term> {
    match repr {
        MapRepr::Small(pairs) => map_get(pairs, key),
        MapRepr::Large(hamt) => hamt.get(key),
    }
}

/// Convenience: test key presence using the zero-cost `MapRepr`.
///
/// O(n), bounded at 32 entries, for a small map and O(log n) for a HAMT.
#[inline]
pub fn map_repr_contains(repr: &MapRepr<'_>, key: &Term) -> bool {
    match repr {
        MapRepr::Small(pairs) => map_contains_key(pairs, key),
        MapRepr::Large(hamt) => hamt.contains_key(key),
    }
}

/// Length of the map, via `MapRepr`.
#[inline]
pub fn map_repr_len(repr: &MapRepr<'_>) -> usize {
    match repr {
        MapRepr::Small(pairs) => pairs.len(),
        MapRepr::Large(hamt) => hamt.len(),
    }
}

/// Extract map pairs in *enumeration order*, or `None` if `t` is not a map.
///
/// This is the order BEAM leaves unspecified but requires to be consistent
/// across `maps:keys/1`, `maps:values/1`, `maps:to_list/1`, `maps:iterator/1`,
/// `maps:fold/3`, and `K := V <- Map` comprehensions
/// (`maps_SUITE:t_order_consistency`). A small map yields its stored slice
/// with no allocation; a large map yields its HAMT representation order,
/// cloned into an owned `Vec` with no comparison work.
///
/// It is deliberately **not** ascending term order. `ets_SUITE` grows a map
/// until an atom key falls between integer keys in enumeration order
/// (`make_lm_with_dollar/3`), which a sorted order can never produce.
///
/// Use [`as_map`] instead when a caller genuinely needs ascending term order.
#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn enumeration_pairs(t: &Term) -> Option<Cow<'_, [(Term, Term)]>> {
    match t.view() {
        ReprView::Map(sm) => Some(Cow::Borrowed(sm.as_slice())),
        ReprView::HamtMap(_) => Some(Cow::Owned(
            t.hamt_enumeration_order()
                .expect("the HamtMap view confirmed a large map")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        )),
        _ => None,
    }
}

/// Extract map pairs as a sorted slice-or-vec, or return `None` if not a map.
///
/// For `Repr::Map(SortedMap)`: returns `Cow::Borrowed` over the existing
/// sorted slice -- zero allocation on the small-map (common) path.
/// For `Repr::HamtMap`: collects, sorts, and returns `Cow::Owned` -- O(n log n).
///
/// **When to use this**: bulk callers that need sorted iteration order
/// (`to_list/1`, `keys/1`, `values/1`, `without/2`, `with/2`, mutation
/// helpers). For single-key lookups, use [`map_repr`] instead to avoid the
/// O(n log n) sort on large maps. Undefined-order iterator BIFs use the map's
/// lazy representation-order snapshot. `merge/2` uses persistent HAMT updates
/// and does not pass through this helper.
///
/// A large map is returned in current BEAM term order. A flat map preserves
/// its stored enumeration order, which can be lifecycle-stale after an
/// internal identity's visible node incarnation changes. Callers that need an
/// owned `Vec` for mutation call `.into_owned()` and must not assume a borrowed
/// flat-map slice is currently sorted.
#[inline]
pub fn as_map(t: &Term) -> Option<Cow<'_, [(Term, Term)]>> {
    match t.view() {
        ReprView::Map(sm) => Some(Cow::Borrowed(sm.as_slice())),
        ReprView::HamtMap(hamt) => {
            let mut pairs: Vec<(Term, Term)> =
                hamt.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            pairs.sort_by(|(ak, _), (bk, _)| ak.cmp(bk));
            Some(Cow::Owned(pairs))
        }
        _ => None,
    }
}

/// Construct a `Term::Map` from a sorted key-value vec.
///
/// **Invariant**: the caller must ensure `pairs` is sorted by key in strictly
/// ascending BEAM term order with no duplicate keys.  A hard `assert!` fires
/// in both debug and release builds if the invariant is violated.  Use
/// `make_map_from_unsorted` when the order is not already established.
///
/// Call sites must document *why* the invariant holds -- see
/// [`Term::map_from_sorted_unchecked`].
#[inline]
pub fn make_map_sorted(pairs: Vec<(Term, Term)>) -> Term {
    Term::map_from_sorted_unchecked(pairs)
}

/// Rebuild a flat map after equality-preserving mutation without changing the
/// relative order of entries that were already present.
#[inline]
pub fn make_map_preserved(pairs: Vec<(Term, Term)>) -> Term {
    Term::map_from_preserved_pairs(pairs)
}

/// Construct a `Term::Map` from an unsorted key-value vec.
///
/// Delegates to [`Term::map_from_pairs`], which stably sorts by BEAM term
/// order and de-duplicates by key with last-value-wins semantics
/// (`maps:from_list/1`, OTP `erl_map.c::flatmap_from_validated_list`).
///
/// Wrapper retained so this crate's call sites read consistently against
/// the rest of the BIF helper surface.
#[inline]
pub fn make_map_from_unsorted(pairs: Vec<(Term, Term)>) -> Term {
    Term::map_from_pairs(pairs)
}

/// Look up a key in a sorted map Vec.
///
/// Bounded linear equality scan. Returns `Some(&value)` if found.
///
/// A flat map's stored order can become stale when an internal identity key's
/// visible node incarnation changes. OTP preserves that order and still finds
/// the key, so lookup must use equality rather than assuming current ordering.
/// Flat maps contain at most 32 entries.
pub fn map_get<'a>(pairs: &'a [(Term, Term)], key: &Term) -> Option<&'a Term> {
    flat_map_position(pairs, key).map(|index| &pairs[index].1)
}

/// Returns `true` if `key` exists in the sorted map Vec.
#[inline]
pub fn map_contains_key(pairs: &[(Term, Term)], key: &Term) -> bool {
    flat_map_position(pairs, key).is_some()
}

/// Find one flat-map key without assuming its stored order is current.
///
/// Ordinarily the map remains sorted and binary search wins. Distribution
/// lifecycle can change an internal identity's visible incarnation, so a miss
/// (or an ordering-equal but identity-distinct candidate) falls back to OTP's
/// exact-equality scan. The fallback is bounded by the 32-entry flat-map cap.
#[inline]
fn flat_map_position(pairs: &[(Term, Term)], key: &Term) -> Option<usize> {
    if let Ok(index) = pairs.binary_search_by(|(candidate, _)| candidate.cmp(key))
        && &pairs[index].0 == key
    {
        return Some(index);
    }
    pairs.iter().position(|(candidate, _)| candidate == key)
}

/// Insert or replace a key in a flat-map Vec, returning the new Vec.
///
/// Replacing a key preserves its stored position. A new key is inserted at
/// the first entry greater under the current term order without reordering
/// existing entries whose lifecycle-stale order is BEAM-observable.
/// OTP source: `erl_map.c` `maps_put_3` (line 1898): put always succeeds
/// (no badkey); replaces if present, inserts if absent.
pub fn map_put(mut pairs: Vec<(Term, Term)>, key: Term, value: Term) -> Vec<(Term, Term)> {
    match flat_map_position(&pairs, &key) {
        Some(idx) => {
            pairs[idx].1 = value;
        }
        None => {
            let idx = pairs
                .iter()
                .position(|(candidate, _)| candidate > &key)
                .unwrap_or(pairs.len());
            pairs.insert(idx, (key, value));
        }
    }
    pairs
}

/// Remove a key from a sorted map Vec, returning the new Vec.
///
/// If the key is absent, returns the original Vec unchanged.
/// OTP source: `erl_map.c` `maps_remove_2` (line ~1920): remove is
/// idempotent; removing a missing key returns the map unchanged.
pub fn map_remove(mut pairs: Vec<(Term, Term)>, key: &Term) -> Vec<(Term, Term)> {
    if let Some(idx) = flat_map_position(&pairs, key) {
        pairs.remove(idx);
    }
    pairs
}

// ---------------------------------------------------------------------------
// Persistent single-key mutation (the O(log n) put/update/remove path)
// ---------------------------------------------------------------------------
//
// A single-key `maps:put/3` / `update/3` / `remove/2` must not pay an O(n)
// whole-map materialise+sort+rebuild. The whole-map `as_map().into_owned()`
// path collapses a HamtMap to a sorted Vec and rebuilds it through
// `make_map_sorted` (which re-HAMTs from sorted pairs) -- so a fold doing N
// puts is O(N^2). These helpers mirror the map-update OPCODE path
// (`dreamvm-interp::dispatch::maps`): the small (sorted-Vec) arm is bounded at
// 32 entries (cheap by construction), and the large (HAMT) arm does a
// persistent O(log n) insert/remove on a structurally-shared clone of the
// source, off-heaping only the freshly-inserted key/value.
//
// ## The flip-ON off-heap invariant
//
// A `HamtMap` is structurally shared, so every interior `Term` it holds must be
// the heap-independent off-heap form -- a node
// pointing into a collectable young `Region` would dangle after that process's
// next GC. The source's interiors are already off-heap (they came from a
// previously-constructed map), and `imbl::HashMap::clone` / `without` only
// share them, so the only NEW interiors are the inserted key/value -- those are
// wrapped as `OffHeapTerm` before the insert. `hamt_map_with_updates` accepts
// only that detached shape and structurally shares the surviving entries,
// avoiding the O(n) copy without making the invariant caller-enforced.

/// Off-heap a freshly-built key/value so it is safe to store in a structurally-
/// shared `HamtMap` interior. See the module note above.
#[inline]
fn off_heap(t: Term) -> dreamvm_term::OffHeapTerm {
    dreamvm_term::OffHeapTerm::detach(&t)
}

/// Persistent upsert: associate `key` with `value` in `map`, returning the new
/// map. Replaces an existing key, inserts a new one. O(log n) -- no whole-map
/// sort/rebuild. The caller has already validated `map` is a map.
///
/// A put that would store a value already stored under that key -- the SAME
/// term, not merely an equal one -- returns the source map itself, so
/// `erts_debug:same(maps:put(K, V, M), M)` is `true` and no heap is spent.
/// OTP does this at `erl_map.c`'s `found_key` label: `if (*vs == value) {
/// HRelease(...); return map; }`, a raw Eterm word comparison, which is the
/// same relation [`Term::has_same_tagged_word`] implements.
///
/// OTP source: `erl_map.c` `maps_put_3` (line 1898), `erts_maps_put`
/// (line 2105).
pub fn map_put_persistent(map: &Term, key: Term, value: Term) -> Term {
    match map.view() {
        ReprView::Map(sm) => {
            if let Some((_, stored)) = sm.as_slice().iter().find(|(k, _)| *k == key)
                && stored.has_same_tagged_word(&value)
            {
                return map.clone();
            }
            // Small map (<=32): clone, bounded equality scan, and preserve the
            // existing enumeration order. It may be lifecycle-stale.
            let merged = map_put(sm.as_slice().to_vec(), key, value);
            make_map_preserved(merged)
        }
        ReprView::HamtMap(_) => map
            .hamt_map_with_updates([(off_heap(key), off_heap(value))])
            .expect("matched HAMT map"),
        // Caller validated `map` is a map; reachable only on a logic bug.
        _ => unreachable!("map_put_persistent called on a non-map"),
    }
}

/// Persistent update of an EXISTING key only. Returns `None` if `key` is absent
/// (the caller raises `{badkey, Key}`). O(log n). The caller has already
/// validated `map` is a map.
///
/// OTP source: `erl_map.c` `maps_update_3` (line ~1940).
pub fn map_update_persistent(map: &Term, key: &Term, value: Term) -> Option<Term> {
    match map.view() {
        ReprView::Map(sm) => {
            let updated = map_update(sm.as_slice().to_vec(), key, value)?;
            Some(make_map_preserved(updated))
        }
        ReprView::HamtMap(hamt) => {
            if !hamt.contains_key(key) {
                return None;
            }
            // `insert` overwrites the existing key. Both inputs use the
            // unforgeable detached update shape.
            map.hamt_map_with_updates([(off_heap(key.clone()), off_heap(value))])
        }
        _ => unreachable!("map_update_persistent called on a non-map"),
    }
}

/// Persistent removal of `key`, returning the new map. Idempotent: an absent
/// key returns an equal map. O(log n) -- no whole-map sort/rebuild. The caller
/// has already validated `map` is a map.
///
/// OTP source: `erl_map.c` `maps_remove_2` (line ~1960).
pub fn map_remove_persistent(map: &Term, key: &Term) -> Term {
    match map.view() {
        ReprView::Map(sm) => make_map_preserved(map_remove(sm.as_slice().to_vec(), key)),
        ReprView::HamtMap(_) => {
            // `without` shares the surviving interiors (already off-heap); no new
            // interior is introduced.
            // A HamtMap that drops below the 33-entry floor on removal stays a
            // HamtMap rather than demoting to a sorted Vec. That is
            // BEAM-observably identical: DREAM's `Term::eq`/`Ord`/`Hash` compare a
            // HamtMap and a SortedMap with the same key/value pairs as equal
            // (`term.rs` map-eq arm), so the representation choice is invisible to
            // pure-BEAM code. It matches the existing `maps:take/2` HAMT arm.
            map.hamt_map_without(key).expect("matched HAMT map")
        }
        _ => unreachable!("map_remove_persistent called on a non-map"),
    }
}

/// Update an existing key in a sorted map Vec, returning the new Vec.
///
/// Returns `None` if the key is absent.
/// OTP source: `erl_map.c` `maps_update_3` (line ~1900): raises
/// `{badkey, Key}` if Key is not present.
pub fn map_update(
    mut pairs: Vec<(Term, Term)>,
    key: &Term,
    value: Term,
) -> Option<Vec<(Term, Term)>> {
    match flat_map_position(&pairs, key) {
        Some(idx) => {
            pairs[idx].1 = value;
            Some(pairs)
        }
        None => None,
    }
}

/// Merge two sorted map Vecs.
///
/// For duplicate keys, the value from `right` (Map2) wins.
/// OTP source: `erl_map.c` `maps_merge_2` (line ~1930): right-wins on
/// duplicate keys; `lib/stdlib/src/maps.erl` spec: "values from `Map2`
/// override those from `Map1` for duplicate keys."
pub fn map_merge(left: &[(Term, Term)], right: &[(Term, Term)]) -> Vec<(Term, Term)> {
    // Classic sorted-merge with right-wins on duplicates.
    let mut result = Vec::with_capacity(left.len() + right.len());
    let mut li = 0;
    let mut ri = 0;
    while li < left.len() && ri < right.len() {
        match left[li].0.cmp(&right[ri].0) {
            Ordering::Less => {
                result.push(left[li].clone());
                li += 1;
            }
            Ordering::Equal => {
                // Right wins: take the right value.
                result.push(right[ri].clone());
                li += 1;
                ri += 1;
            }
            Ordering::Greater => {
                result.push(right[ri].clone());
                ri += 1;
            }
        }
    }
    result.extend_from_slice(&left[li..]);
    result.extend_from_slice(&right[ri..]);
    result
}

/// Merge two map terms while preserving the persistent large-map shape.
///
/// The caller has already established that both arguments are maps. Two small
/// maps use the bounded sorted-Vec merge above. If either side is a HAMT, the
/// result starts from an existing HAMT and applies only the other side's
/// entries: large-map interiors are already detached and structurally shared;
/// small-map entries are detached before entering the shared representation.
/// Values from `right` win for duplicate keys.
///
/// A degenerate merge returns one of its ARGUMENTS rather than an equal copy,
/// so `erts_debug:same(maps:merge(#{}, M), M)` is `true` and the merge costs
/// no heap. OTP does the same in `erl_map.c`'s `flatmap_merge`: `if (n1 == 0)
/// return map2; if (n2 == 0) return map1;`, and its all-keys-from-one-side
/// paths likewise `return map2`. Merging a map with itself is the same case --
/// every key of `left` is in `right` with the identical value -- which is why
/// the identity check covers it directly.
pub fn map_merge_persistent(left: &Term, right: &Term) -> Term {
    // Cheap, and it subsumes `merge(M, M)`.
    if left.has_same_tagged_word(right) {
        return right.clone();
    }
    let left_len = map_repr(left).map_or(0, |repr| map_repr_len(&repr));
    if left_len == 0 {
        return right.clone();
    }
    if map_repr(right).map_or(0, |repr| map_repr_len(&repr)) == 0 {
        return left.clone();
    }
    match (left.view(), right.view()) {
        (ReprView::Map(left), ReprView::Map(right)) => {
            make_map_sorted(map_merge(left.as_slice(), right.as_slice()))
        }
        (ReprView::HamtMap(_), ReprView::HamtMap(_)) => left
            .hamt_map_with_shared_updates(right)
            .expect("matched two HAMT maps"),
        (ReprView::HamtMap(_), ReprView::Map(right)) => {
            let updates = right.iter().map(|(key, value)| {
                (
                    dreamvm_term::OffHeapTerm::detach(key),
                    dreamvm_term::OffHeapTerm::detach(value),
                )
            });
            left.hamt_map_with_updates(updates)
                .expect("matched left HAMT map")
        }
        (ReprView::Map(left), ReprView::HamtMap(right_hamt)) => {
            // Start from the right map so its values win. Only left-only keys
            // need inserting, and a flat map contributes at most 32 entries.
            let updates = left
                .iter()
                .filter(|(key, _)| !right_hamt.contains_key(key))
                .map(|(key, value)| {
                    (
                        dreamvm_term::OffHeapTerm::detach(key),
                        dreamvm_term::OffHeapTerm::detach(value),
                    )
                });
            right
                .hamt_map_with_updates(updates)
                .expect("matched right HAMT map")
        }
        _ => unreachable!("map_merge_persistent called with a non-map"),
    }
}

// ---------------------------------------------------------------------------
// Exception constructors
// ---------------------------------------------------------------------------

/// Build a cached `erly_symbols::Atom` for a static ASCII name.
///
/// Used by the interner-free exception constructors below.
fn cached_atom(
    name: &'static str,
    cell: &'static OnceLock<erly_symbols::Atom>,
) -> erly_symbols::Atom {
    cell.get_or_init(|| {
        erly_symbols::Atom::from_utf8(name.as_bytes()).expect("ASCII atom is valid")
    })
    .clone()
}

/// `error:{badmap, M}` -- argument is not a map.
///
/// OTP source: `error.h` line 166: `EXC_BADMAP` (index 18). Expanded by
/// `expand_error_value` in `beam_common.c:756` as `{atom, value}` tuple
/// where atom is `error_atom[18] = am_badmap` and value is the non-map term.
///
/// This is the interner-free variant for `#[bif]`-generated wrappers.
pub fn badmap(m: Term) -> Exception {
    static BADMAP: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let tag = Term::atom(cached_atom("badmap", &BADMAP));
    let value = Term::tuple(vec![tag, m]);
    Exception::error(value)
}

/// `error:{badkey, K}` -- key not present in map.
///
/// OTP source: `error.h` line 168: `EXC_BADKEY` (index 19). Expanded by
/// `expand_error_value` in `beam_common.c:757` as `{atom, value}` tuple
/// where atom is `error_atom[19] = am_badkey` and value is the missing key.
///
/// This is the interner-free variant for `#[bif]`-generated wrappers.
pub fn badkey(k: Term) -> Exception {
    static BADKEY: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let tag = Term::atom(cached_atom("badkey", &BADKEY));
    let value = Term::tuple(vec![tag, k]);
    Exception::error(value)
}

/// `error:badarg` -- generic bad argument (for non-list Ks args, etc.).
///
/// Delegates to `Exception::badarg_no_interner`.
#[inline]
pub fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

/// `is_function(Fun, Arity)` -- true iff `t` is a fun of exactly `arity`.
///
/// Mirrors the BEAM guard the OTP higher-order `maps:*` clauses use to
/// validate their callback **before** any map lookup or iteration. A term
/// that is not a fun, or a fun of the wrong arity, fails the guard.
#[inline]
pub fn is_function_of_arity(t: &Term, arity: u32) -> bool {
    matches!(t.view(), ReprView::Fun(f) if f.arity == arity)
}

/// Build a proper list (Cons chain) from a Vec of Terms.
///
/// `[a, b, c]` becomes `Cons(a, Cons(b, Cons(c, Nil)))`.
#[cfg(any(test, not(feature = "term-heap-kernel-migration")))]
pub fn vec_to_list(items: Vec<Term>) -> Term {
    let mut list = Term::nil();
    for item in items.into_iter().rev() {
        list = Term::cons(item, list);
    }
    list
}

/// Collect a proper list Term into a Vec of Terms.
///
/// Returns `None` if the argument is not a proper list (i.e., the tail is
/// not Nil).
pub fn list_to_vec(t: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = t;
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(cell_h, cell_t) => {
                out.push(cell_h.clone());
                cur = cell_t;
            }
            _ => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests for map_repr and helpers
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a large map (>32 entries) so it becomes a HamtMap.
    ///
    /// Each entry is `(i, i*10)` for `i` in `0..n`. `n` must be > 32.
    fn large_hamt(n: i64) -> Term {
        assert!(n > 32, "must exceed MAP_SMALL_MAP_LIMIT to get HamtMap");
        let pairs: Vec<(Term, Term)> = (0..n)
            .map(|i| (Term::from(i), Term::from(i * 10)))
            .collect();
        Term::map_from_pairs(pairs)
    }

    fn small_map(pairs: Vec<(i64, i64)>) -> Term {
        Term::map_from_pairs(
            pairs
                .into_iter()
                .map(|(k, v)| (Term::from(k), Term::from(v)))
                .collect(),
        )
    }

    // --- map_repr: small map --------------------------------------------------

    /// Small maps yield `MapRepr::Small` -- borrowed over the existing sorted
    /// slice with zero allocation.
    #[test]
    fn map_repr_small_borrows_sorted_slice() {
        let m = small_map(vec![(1, 10), (2, 20), (3, 30)]);
        let repr = map_repr(&m).expect("small map must produce Some");
        assert!(matches!(repr, MapRepr::Small(_)));
        // Verify lookup still works.
        let v = map_repr_get(&repr, &Term::from(2_i64)).expect("key 2 must be present");
        assert_eq!(*v, Term::from(20_i64));
    }

    /// Non-map returns `None` -- no allocation.
    #[test]
    fn map_repr_none_for_non_map() {
        assert!(map_repr(&Term::from(42_i64)).is_none());
        assert!(map_repr(&Term::nil()).is_none());
    }

    // --- map_repr: large HamtMap ----------------------------------------------

    /// Large maps (>32 entries) yield `MapRepr::Large` -- direct HAMT
    /// reference with zero allocation (no sort).
    ///
    /// This is the regression test for F1: before the fix `as_map` was called
    /// which paid O(n log n) sort; `map_repr` returns `MapRepr::Large` with
    /// the HAMT reference directly.
    #[test]
    fn map_repr_large_returns_hamt_ref_no_sort() {
        let m = large_hamt(50);
        // Verify the input is actually a HamtMap (not a small SortedMap).
        assert!(
            matches!(m.view(), ReprView::HamtMap(_)),
            "50-entry map must be HamtMap"
        );
        let repr = map_repr(&m).expect("HamtMap must produce Some(MapRepr::Large)");
        assert!(
            matches!(repr, MapRepr::Large(_)),
            "HamtMap must yield MapRepr::Large, got Small"
        );
    }

    /// Point lookup on a large HamtMap via `map_repr_get` is O(log n)
    /// with no sort allocation -- the key regression test for F1.
    #[test]
    fn map_repr_get_hamt_correct_lookup() {
        let m = large_hamt(50);
        let repr = map_repr(&m).unwrap();
        // Key 7 -> value 70.
        let v = map_repr_get(&repr, &Term::from(7_i64)).expect("key 7 must be present");
        assert_eq!(*v, Term::from(70_i64));
        // Key 0 -> value 0.
        let v = map_repr_get(&repr, &Term::from(0_i64)).expect("key 0 must be present");
        assert_eq!(*v, Term::from(0_i64));
        // Absent key returns None.
        assert!(map_repr_get(&repr, &Term::from(999_i64)).is_none());
    }

    /// `map_repr_contains` on a large HamtMap is O(log n); no sort.
    #[test]
    fn map_repr_contains_hamt_present_and_absent() {
        let m = large_hamt(50);
        let repr = map_repr(&m).unwrap();
        assert!(map_repr_contains(&repr, &Term::from(25_i64)));
        assert!(!map_repr_contains(&repr, &Term::from(100_i64)));
    }

    /// `map_repr_len` on a HamtMap is O(1).
    #[test]
    fn map_repr_len_hamt_returns_size() {
        let m = large_hamt(50);
        let repr = map_repr(&m).unwrap();
        assert_eq!(map_repr_len(&repr), 50);
    }

    // --- as_map still works for bulk callers ----------------------------------

    /// `as_map` on a HamtMap still returns a sorted Vec (needed for bulk ops).
    /// This test verifies the materialiser is still correct post-refactor.
    #[test]
    fn as_map_hamt_returns_sorted_pairs() {
        let m = large_hamt(40);
        let pairs = as_map(&m).expect("must be Some");
        // Must be owned (HamtMap materialises a Vec).
        assert!(matches!(pairs, std::borrow::Cow::Owned(_)));
        // Must be sorted.
        for window in pairs.windows(2) {
            assert!(
                window[0].0.cmp(&window[1].0) == std::cmp::Ordering::Less,
                "pairs must be in ascending key order"
            );
        }
        // Spot-check a value.
        let v = map_get(&pairs, &Term::from(7_i64)).expect("key 7 must be present");
        assert_eq!(*v, Term::from(70_i64));
    }
}
