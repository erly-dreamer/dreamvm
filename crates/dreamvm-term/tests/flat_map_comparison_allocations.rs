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

fn full_flat_map(first_atom: &Term, second_atom: &Term, atom_values: [i64; 2]) -> Term {
    let mut pairs: Vec<_> = (0..30)
        .map(|key| (Term::int(key), Term::int(key * 10)))
        .collect();
    pairs.push((first_atom.clone(), Term::int(atom_values[0])));
    pairs.push((second_atom.clone(), Term::int(atom_values[1])));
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
    // Registry order deliberately opposes lexical storage order. Observable
    // map comparison uses lexical atom order, so the second atom's value is
    // compared first.
    let first_atom = atom("dreamvm_f0026_z_first");
    let second_atom = atom("dreamvm_f0026_a_second");
    assert!(
        first_atom.as_atom().expect("atom").index() < second_atom.as_atom().expect("atom").index()
    );

    let left = full_flat_map(&first_atom, &second_atom, [0, 1]);
    let equal = full_flat_map(&first_atom, &second_atom, [0, 1]);
    let smaller = full_flat_map(&first_atom, &second_atom, [1, 0]);
    assert_eq!(left.cmp(&smaller), Ordering::Greater);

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
