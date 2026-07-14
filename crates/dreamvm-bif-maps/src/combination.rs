//! Combination BIFs: `merge/2`.

use dreamvm_error::Exception;
use dreamvm_term::Term;

use crate::helpers::{badmap, map_merge_persistent, map_repr};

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
    map_repr(&map1).ok_or_else(|| badmap(map1.clone()))?;
    map_repr(&map2).ok_or_else(|| badmap(map2.clone()))?;
    Ok(map_merge_persistent(&map1, &map2))
}

#[cfg(test)]
mod tests {
    use dreamvm_term::{ReprView, Term};

    use crate::helpers::map_merge_persistent;

    fn entries(start: i64, len: i64, value_base: i64) -> Vec<(Term, Term)> {
        (start..start + len)
            .map(|key| (Term::int(key), Term::int(value_base + key)))
            .collect()
    }

    #[test]
    fn persistent_merge_matches_last_write_wins_across_map_shapes() {
        let sizes = [0, 1, 16, 32, 33, 64, 96];

        for left_len in sizes {
            for right_len in sizes {
                let left_entries = entries(0, left_len, 1_000);
                let right_start = left_len / 2;
                let right_entries = entries(right_start, right_len, 10_000);
                let left = Term::map_from_pairs(left_entries.clone());
                let right = Term::map_from_pairs(right_entries.clone());

                let mut expected_entries = left_entries;
                expected_entries.extend(right_entries);
                let expected = Term::map_from_pairs(expected_entries);
                let actual = map_merge_persistent(&left, &right);

                assert_eq!(
                    actual, expected,
                    "left_len={left_len}, right_len={right_len}"
                );
            }
        }
    }

    #[test]
    fn right_large_map_wins_without_demoting_the_result() {
        let left = Term::map_from_pairs(vec![
            (Term::int(1), Term::int(10)),
            (Term::float(1.0), Term::int(20)),
        ]);
        let mut right_entries = entries(0, 64, 1_000);
        right_entries.push((Term::float(1.0), Term::int(99)));
        let right = Term::map_from_pairs(right_entries);

        let merged = map_merge_persistent(&left, &right);
        let ReprView::HamtMap(map) = merged.view() else {
            panic!("a merge containing a large map must remain a HAMT");
        };

        assert_eq!(map.get(&Term::int(1)), Some(&Term::int(1_001)));
        assert_eq!(map.get(&Term::float(1.0)), Some(&Term::int(99)));
        assert_eq!(map.len(), 65, "1 and 1.0 are distinct exact map keys");
    }
}
