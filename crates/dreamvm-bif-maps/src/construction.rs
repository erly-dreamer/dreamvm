//! Construction and sizing BIFs: `new/0`, `from_list/1`, `to_list/1`,
//! `from_keys/2`, `size/1`, `is_key/2`.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::helpers::{
    as_map, badarg, badmap, list_to_vec, make_map_from_unsorted, make_map_sorted, map_contains_key,
    vec_to_list,
};

// ---------------------------------------------------------------------------
// maps:new/0
// ---------------------------------------------------------------------------

/// `maps:new/0` -- returns a new empty map.
///
/// OTP: `lib/stdlib/src/maps.erl` line 601: `new() -> #{}.`
/// Never raises.
#[dreamvm_bif_macro::bif(module = "maps", name = "new", arity = 0, cost = 1)]
pub fn maps_new() -> Result<Term, Exception> {
    Ok(make_map_sorted(Vec::new()))
}

// ---------------------------------------------------------------------------
// maps:from_list/1
// ---------------------------------------------------------------------------

/// `maps:from_list/1` -- build a map from a list of `{Key, Value}` tuples.
///
/// Raises `error:badarg` if the argument is not a proper list of 2-tuples.
/// If the same key appears more than once, the last (rightmost) value wins.
///
/// OTP: `lib/stdlib/src/maps.erl` BIF; implemented in
/// `erts/emulator/beam/erl_map.c` `maps_from_list_1_helper` (line ~302).
/// The C code validates list structure and calls `flatmap_from_validated_list`
/// which sorts keys; duplicate keys: last wins.
#[dreamvm_bif_macro::bif(module = "maps", name = "from_list", arity = 1, cost = 3)]
pub fn maps_from_list(list: Term) -> Result<Term, Exception> {
    let items = list_to_vec(&list).ok_or_else(badarg)?;
    let mut pairs = Vec::with_capacity(items.len());
    for item in items {
        match item.0 {
            Repr::Tuple(ref elems) if elems.len() == 2 => {
                pairs.push((elems[0].clone(), elems[1].clone()));
            }
            _ => return Err(badarg()),
        }
    }
    Ok(make_map_from_unsorted(pairs))
}

// ---------------------------------------------------------------------------
// maps:to_list/1
// ---------------------------------------------------------------------------

/// `maps:to_list/1` -- return the key-value pairs as a list of `{Key, Value}` tuples.
///
/// Raises `error:{badmap, Map}` if the argument is not a map.
///
/// OTP: `lib/stdlib/src/maps.erl` line 503: `to_list/1` delegates to
/// `erts_internal:map_next/3`; the result is a list of `{Key, Value}` pairs
/// in the map's internal order. For flatmaps this is sorted key order.
/// DREAM returns sorted order directly (the Vec is already sorted by key).
#[dreamvm_bif_macro::bif(module = "maps", name = "to_list", arity = 1, cost = 2)]
pub fn maps_to_list(map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    let tuples: Vec<Term> = pairs
        .iter()
        .map(|(k, v)| Term(Repr::Tuple(vec![k.clone(), v.clone()])))
        .collect();
    Ok(vec_to_list(tuples))
}

// ---------------------------------------------------------------------------
// maps:from_keys/2
// ---------------------------------------------------------------------------

/// `maps:from_keys/2` -- build a map from a list of keys, all mapped to `Value`.
///
/// Raises `error:badarg` if the first argument is not a proper list.
/// Duplicate keys produce a single entry (last write wins, but since the
/// value is always the same, this is moot).
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_from_keys_2_helper` (line ~272):
/// validates list, then builds flatmap or hashmap depending on size; all
/// keys map to the same value.
#[dreamvm_bif_macro::bif(module = "maps", name = "from_keys", arity = 2, cost = 3)]
pub fn maps_from_keys(keys_list: Term, value: Term) -> Result<Term, Exception> {
    let keys = list_to_vec(&keys_list).ok_or_else(badarg)?;
    let pairs: Vec<(Term, Term)> = keys.into_iter().map(|k| (k, value.clone())).collect();
    Ok(make_map_from_unsorted(pairs))
}

// ---------------------------------------------------------------------------
// maps:size/1
// ---------------------------------------------------------------------------

/// `maps:size/1` -- return the number of associations in the map.
///
/// Raises `error:{badmap, Map}` if the argument is not a map.
///
/// OTP: `lib/stdlib/src/maps.erl` BIF; implemented as a fast flatmap size
/// read in `erts/emulator/beam/erl_map.c` via `flatmap_get_size`.
/// Note: `erlang:map_size/1` is a separate BIF that does the same thing;
/// `maps:size/1` is defined in the stdlib module.
#[dreamvm_bif_macro::bif(module = "maps", name = "size", arity = 1, cost = 1)]
pub fn maps_size(map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    Ok(Term::from(pairs.len() as i64))
}

// ---------------------------------------------------------------------------
// maps:is_key/2
// ---------------------------------------------------------------------------

/// `maps:is_key/2` -- returns `true` if `Key` is a key in `Map`, else `false`.
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_is_key_2` (line ~230):
/// `erts_maps_get(key, map) != NULL` ? am_true : am_false.
#[dreamvm_bif_macro::bif(module = "maps", name = "is_key", arity = 2, cost = 1)]
pub fn maps_is_key(key: Term, map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    let found = map_contains_key(&pairs, &key);
    Ok(bool_term(found))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Build the atom `true` or `false` as a `Term`.
///
/// Uses `Term::atom` with a cached atom. Same pattern as the `is_integer`
/// BIF in `dreamvm-bif-erlang`.
pub(crate) fn bool_term(b: bool) -> Term {
    use std::sync::OnceLock;
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    if b {
        let atom = TRUE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("valid"))
            .clone();
        Term::atom(atom)
    } else {
        let atom = FALSE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"false").expect("valid"))
            .clone();
        Term::atom(atom)
    }
}
