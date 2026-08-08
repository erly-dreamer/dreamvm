//! Allocation regressions for flat-map comparison, equality, and hashing.

use std::alloc::System;
use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::hint::black_box;

use dreamvm_term::Term;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn atom(name: &str) -> Term {
    Term::atom(name.parse().expect("valid test atom"))
}

/// A 32-entry map -- the flat-map limit -- whose last two keys are atoms.
///
/// `atom_values` is given in atom NAME order, which is the order map
/// comparison walks the pairs in: `atom_values[0]` belongs to `early_name`.
fn full_flat_map(early_name: &Term, late_name: &Term, atom_values: [i64; 2]) -> Term {
    let mut pairs: Vec<_> = (0..30)
        .map(|key| (Term::int(key), Term::int(key * 10)))
        .collect();
    pairs.push((early_name.clone(), Term::int(atom_values[0])));
    pairs.push((late_name.clone(), Term::int(atom_values[1])));
    Term::map_from_pairs(pairs)
}

fn assert_no_allocations(stats: stats_alloc::Stats, operation: &str) {
    assert_eq!(
        stats.allocations, 0,
        "{operation} must not allocate for a flat map"
    );
    assert_eq!(
        stats.reallocations, 0,
        "{operation} must not reallocate for a flat map"
    );
}

#[test]
fn full_flat_map_value_operations_do_not_allocate() {
    // Registry order deliberately opposes atom name order: the name-late atom
    // is interned first and so holds the lower registry index. Map comparison
    // follows the NAME, so the name-early atom controls the value verdict --
    // and the flat-map path must reach it without allocating either way.
    let late_name = atom("dreamvm_f0026_z_interned_first");
    let early_name = atom("dreamvm_f0026_a_interned_second");
    assert!(
        late_name.as_atom().expect("atom").index() < early_name.as_atom().expect("atom").index()
    );

    let left = full_flat_map(&early_name, &late_name, [0, 1]);
    let equal = full_flat_map(&early_name, &late_name, [0, 1]);
    let greater = full_flat_map(&early_name, &late_name, [1, 0]);
    assert_eq!(left.cmp(&greater), Ordering::Less);

    let region = Region::new(GLOBAL);
    let ordering = black_box(&left).cmp(black_box(&equal));
    let stats = region.change();
    assert_eq!(ordering, Ordering::Equal);
    assert_no_allocations(stats, "comparison");

    let region = Region::new(GLOBAL);
    let is_equal = black_box(&left) == black_box(&equal);
    let stats = region.change();
    assert!(is_equal);
    assert_no_allocations(stats, "equality");

    let mut hasher = DefaultHasher::new();
    let region = Region::new(GLOBAL);
    black_box(&left).hash(&mut hasher);
    let hash = hasher.finish();
    let stats = region.change();
    black_box(hash);
    assert_no_allocations(stats, "hashing");
}
