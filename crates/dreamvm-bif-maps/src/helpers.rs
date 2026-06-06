//! Shared helpers for maps BIF bodies.
//!
//! Centralises map-type checking, `{badmap, M}` / `{badkey, K}` exception
//! construction, and the sorted-Vec map representation utilities.
//!
//! ## Two-representation maps
//!
//! Small maps (<=32 entries) are `Repr::Map(SortedMap)`; large maps
//! (>32 entries) are `Repr::HamtMap(imbl::HashMap)`. The `as_map` helper
//! returns a `Cow<'_, [(Term, Term)]>`:
//!
//! - `Repr::Map(SortedMap)` -- `Cow::Borrowed` over the existing slice.
//!   Zero allocation; the sorted invariant is already held by `SortedMap`.
//! - `Repr::HamtMap` -- `Cow::Owned` over a freshly-collected, sorted Vec.
//!   Allocation is unavoidable: the HAMT has no contiguous sorted slice.
//!
//! Read-only callers (`.iter()`, binary-search, `.len()`) use the `Deref`
//! impl on `Cow` at zero cost for the common small-map path. Callers that
//! pass the pairs to mutating helpers (`map_put`, `map_remove`, `map_update`)
//! call `.into_owned()` to materialise the Vec only when needed.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

// ---------------------------------------------------------------------------
// Map representation helpers
// ---------------------------------------------------------------------------

/// Extract map pairs as a sorted slice-or-vec, or return `None` if not a map.
///
/// For `Repr::Map(SortedMap)`: returns `Cow::Borrowed` over the existing
/// sorted slice -- zero allocation on the small-map (common) path.
/// For `Repr::HamtMap`: collects, sorts, and returns `Cow::Owned`.
///
/// The returned pairs are always in strictly-ascending BEAM term order.
/// Read-only callers use the slice via `Deref`. Callers that need an owned
/// `Vec` for mutation call `.into_owned()` on the returned `Cow`.
#[inline]
pub fn as_map(t: &Term) -> Option<Cow<'_, [(Term, Term)]>> {
    match &t.0 {
        Repr::Map(sm) => Some(Cow::Borrowed(sm.as_slice())),
        Repr::HamtMap(hamt) => {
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
/// Binary search on BEAM term order. Returns `Some(&value)` if found.
///
/// OTP source: `erl_map.c` `erts_maps_get` (line 185): linear scan for
/// flatmap (sorted by key); binary search is an optimisation DREAM makes.
pub fn map_get<'a>(pairs: &'a [(Term, Term)], key: &Term) -> Option<&'a Term> {
    match pairs.binary_search_by(|(k, _)| k.cmp(key)) {
        Ok(idx) => Some(&pairs[idx].1),
        Err(_) => None,
    }
}

/// Returns `true` if `key` exists in the sorted map Vec.
#[inline]
pub fn map_contains_key(pairs: &[(Term, Term)], key: &Term) -> bool {
    pairs.binary_search_by(|(k, _)| k.cmp(key)).is_ok()
}

/// Insert or replace a key in a sorted map Vec, returning the new Vec.
///
/// Maintains sorted-key order.
/// OTP source: `erl_map.c` `maps_put_3` (line 1898): put always succeeds
/// (no badkey); replaces if present, inserts if absent.
pub fn map_put(mut pairs: Vec<(Term, Term)>, key: Term, value: Term) -> Vec<(Term, Term)> {
    match pairs.binary_search_by(|(k, _)| k.cmp(&key)) {
        Ok(idx) => {
            pairs[idx].1 = value;
        }
        Err(idx) => {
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
    if let Ok(idx) = pairs.binary_search_by(|(k, _)| k.cmp(key)) {
        pairs.remove(idx);
    }
    pairs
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
    match pairs.binary_search_by(|(k, _)| k.cmp(key)) {
        Ok(idx) => {
            pairs[idx].1 = value;
            Some(pairs)
        }
        Err(_) => None,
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
    let value = Term(Repr::Tuple(vec![tag, m]));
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
    let value = Term(Repr::Tuple(vec![tag, k]));
    Exception::error(value)
}

/// `error:badarg` -- generic bad argument (for non-list Ks args, etc.).
///
/// Delegates to `Exception::badarg_no_interner`.
#[inline]
pub fn badarg() -> Exception {
    Exception::badarg_no_interner()
}

/// Build a proper list (Cons chain) from a Vec of Terms.
///
/// `[a, b, c]` becomes `Cons(a, Cons(b, Cons(c, Nil)))`.
pub fn vec_to_list(items: Vec<Term>) -> Term {
    let mut list = Term(Repr::Nil);
    for item in items.into_iter().rev() {
        list = Term(Repr::Cons(Box::new((item, list))));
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
        match &cur.0 {
            Repr::Nil => return Some(out),
            Repr::Cons(cell) => {
                out.push(cell.0.clone());
                cur = &cell.1;
            }
            _ => return None,
        }
    }
}
