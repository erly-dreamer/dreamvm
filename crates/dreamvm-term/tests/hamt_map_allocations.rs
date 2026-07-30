//! Allocation regressions for HAMT comparison and hashing.

use std::alloc::System;
use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::hint::black_box;

use dreamvm_term::{
    NodeIdentityReservation, NodeName, Pid, Term, VmIdentityDomain, VmIdentityRuntimeOwner,
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn large_map(extra_key: Term) -> Term {
    let mut pairs: Vec<_> = (0..32)
        .map(|key| (Term::int(key), Term::int(key * 10)))
        .collect();
    pairs.push((extra_key, Term::int(320)));
    Term::map_from_pairs(pairs)
}

fn hash(term: &Term) -> u64 {
    let mut hasher = DefaultHasher::new();
    term.hash(&mut hasher);
    hasher.finish()
}

fn assert_no_allocations(stats: stats_alloc::Stats, operation: &str) {
    assert_eq!(
        stats.allocations, 0,
        "{operation} must not allocate for a warmed HAMT"
    );
    assert_eq!(
        stats.reallocations, 0,
        "{operation} must not reallocate for a warmed HAMT"
    );
}

fn assert_value_operations_do_not_allocate(left: &Term, equal: &Term, path: &str) {
    assert_eq!(left.cmp(equal), Ordering::Equal);
    assert_eq!(hash(left), hash(equal));

    let region = Region::new(GLOBAL);
    let ordering = black_box(left).cmp(black_box(equal));
    let stats = region.change();
    assert_eq!(ordering, Ordering::Equal);
    assert_no_allocations(stats, &format!("{path} comparison"));

    let mut hasher = DefaultHasher::new();
    let region = Region::new(GLOBAL);
    black_box(left).hash(&mut hasher);
    let hash = hasher.finish();
    let stats = region.change();
    black_box(hash);
    assert_no_allocations(stats, &format!("{path} hashing"));
}

#[test]
fn repeated_hamt_value_operations_reuse_or_avoid_order_storage() {
    let cached_left = large_map(Term::int(32));
    let cached_equal = large_map(Term::int(32));
    assert_value_operations_do_not_allocate(&cached_left, &cached_equal, "cached");

    let domain = VmIdentityDomain::new();
    let _owner = VmIdentityRuntimeOwner::new(domain.clone());
    let local_pid = Term::pid(domain.mint_pid(7, 0).expect("mint local pid"));
    let scanned_left = large_map(local_pid.clone());
    let scanned_equal = large_map(local_pid);
    assert_value_operations_do_not_allocate(&scanned_left, &scanned_equal, "scanned");

    assert_identity_sensitive_order_tracks_activation();
}

fn assert_identity_sensitive_order_tracks_activation() {
    let domain = VmIdentityDomain::new();
    let _owner = VmIdentityRuntimeOwner::new(domain.clone());
    let local = Term::pid(domain.mint_pid(7, 0).expect("mint local pid"));
    let external = Term::pid(Pid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::known("peer@hamt-order.test"),
        7,
        0,
        1,
    )));

    let maps = |local_value, external_value| {
        let mut pairs: Vec<_> = (0..31)
            .map(|key| (Term::int(key), Term::int(key)))
            .collect();
        pairs.push((local.clone(), Term::int(local_value)));
        pairs.push((external.clone(), Term::int(external_value)));
        Term::map_from_pairs(pairs)
    };
    let left = maps(0, 1);
    let right = maps(1, 0);
    assert_eq!(left.cmp(&right), Ordering::Less);

    let token = domain
        .begin_distribution_incarnation()
        .expect("reserve activation");
    let mut reservation =
        NodeIdentityReservation::exact(NodeName::parse("zed@hamt-order.test").unwrap(), 91)
            .expect("reserve exact node identity");
    domain
        .activate_distribution(&token, &mut reservation)
        .expect("activate distribution");

    assert_eq!(left.cmp(&right), Ordering::Greater);
}
