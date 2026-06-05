//! Combination BIFs: `merge/2`.

use dreamvm_error::Exception;
use dreamvm_term::Term;

use crate::helpers::{as_map, badmap, make_map_sorted, map_merge};

// ---------------------------------------------------------------------------
// maps:merge/2
// ---------------------------------------------------------------------------

/// `maps:merge/2` -- merge `Map1` and `Map2`; `Map2` values win on conflict.
///
/// Raises `error:{badmap, Map}` for the first non-map argument.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_merge_2` (line ~1930):
/// for two flatmaps the merge produces a sorted result; values from `Map2`
/// override values from `Map1` for duplicate keys.
/// `lib/stdlib/src/maps.erl` spec line 343:
/// "values from `Map2` override those from `Map1` for duplicate keys."
#[dreamvm_bif_macro::bif(module = "maps", name = "merge", arity = 2, cost = 3)]
pub fn maps_merge(map1: Term, map2: Term) -> Result<Term, Exception> {
    let pairs1 = as_map(&map1).ok_or_else(|| badmap(map1.clone()))?;
    let pairs2 = as_map(&map2).ok_or_else(|| badmap(map2.clone()))?;
    let merged = map_merge(&pairs1, &pairs2);
    Ok(make_map_sorted(merged))
}
