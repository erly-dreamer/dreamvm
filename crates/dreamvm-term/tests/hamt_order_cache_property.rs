//! Value-law properties for lazily ordered HAMT storage.

use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use dreamvm_term::Term;
use proptest::prelude::*;

fn hash(term: &Term) -> u64 {
    let mut hasher = DefaultHasher::new();
    term.hash(&mut hasher);
    hasher.finish()
}

proptest! {
    #[test]
    fn insertion_order_does_not_change_hamt_value_laws(
        pairs in prop::collection::btree_map(any::<i16>(), any::<i16>(), 33..96),
    ) {
        let ascending: Vec<_> = pairs
            .iter()
            .map(|(&key, &value)| (Term::int(i64::from(key)), Term::int(i64::from(value))))
            .collect();
        let descending: Vec<_> = ascending.iter().cloned().rev().collect();
        let left = Term::map_from_pairs(ascending);
        let right = Term::map_from_pairs(descending);

        prop_assert_eq!(&left, &right);
        prop_assert_eq!(left.cmp(&right), Ordering::Equal);
        prop_assert_eq!(hash(&left), hash(&right));

        // Exercise the published schedules again rather than only their
        // initialization paths.
        prop_assert_eq!(right.cmp(&left), Ordering::Equal);
        prop_assert_eq!(hash(&right), hash(&left));
    }
}
