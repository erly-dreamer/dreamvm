//! Iteration BIFs: `keys/1`, `values/1`.

use dreamvm_error::Exception;
use dreamvm_term::Term;

use crate::helpers::{as_map, badmap, vec_to_list};

// ---------------------------------------------------------------------------
// maps:keys/1
// ---------------------------------------------------------------------------

/// `maps:keys/1` -- return all keys of `Map` as a list, in any order.
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_keys_1` (line ~210):
/// walks the flatmap key tuple and returns a list. For flatmaps the order
/// is the sorted key order (DREAM's Vec is sorted, so DREAM returns
/// keys in sorted BEAM term order, which is a valid "any order" result).
#[dreamvm_bif_macro::bif(module = "maps", name = "keys", arity = 1, cost = 2)]
pub fn maps_keys(map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    let keys: Vec<Term> = pairs.iter().map(|(k, _)| k.clone()).collect();
    Ok(vec_to_list(keys))
}

// ---------------------------------------------------------------------------
// maps:values/1
// ---------------------------------------------------------------------------

/// `maps:values/1` -- return all values of `Map` as a list, in any order.
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_values_1` (line ~220):
/// walks the flatmap value array and returns a list. Order follows key order
/// for flatmaps.
#[dreamvm_bif_macro::bif(module = "maps", name = "values", arity = 1, cost = 2)]
pub fn maps_values(map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    let values: Vec<Term> = pairs.iter().map(|(_, v)| v.clone()).collect();
    Ok(vec_to_list(values))
}
