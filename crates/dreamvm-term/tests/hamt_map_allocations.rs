//! Allocation budgets for HAMT comparison and hashing.
//!
//! Both operations walk a large map in ascending key term order, which a HAMT
//! does not traverse natively. The budget is what deriving that schedule is
//! allowed to cost: nothing at all once a map has cached one, and a single
//! buffer per walked map when its keys make caching unsound.
//!
//! One test owns this binary. `stats_alloc` instruments the process-global
//! allocator, so a second measuring test running beside this one would charge
//! its allocations here.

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

/// Two map sizes an order of magnitude apart. A schedule costing one buffer
/// per walked map reports the same counts for both; one costing anything per
/// entry does not.
const SMALL: i64 = 32;
const LARGE: i64 = 1024;

fn large_map(entries: i64, extra_key: Term) -> Term {
    let mut pairs: Vec<_> = (0..entries)
        .map(|key| (Term::int(key), Term::int(key * 10)))
        .collect();
    pairs.push((extra_key, Term::int(entries * 10)));
    Term::map_from_pairs(pairs)
}

fn hash(term: &Term) -> u64 {
    let mut hasher = DefaultHasher::new();
    term.hash(&mut hasher);
    hasher.finish()
}

/// Allocations charged to one comparison of two equal maps, then to one hash
/// of a single map. Both are compared and hashed once beforehand so the
/// measurement sees a warmed schedule rather than its construction.
fn walk_allocations(left: &Term, equal: &Term) -> (usize, usize) {
    assert_eq!(left.cmp(equal), Ordering::Equal);
    assert_eq!(hash(left), hash(equal));

    let region = Region::new(GLOBAL);
    let ordering = black_box(left).cmp(black_box(equal));
    let comparison = region.change();
    assert_eq!(ordering, Ordering::Equal);
    assert_eq!(
        comparison.reallocations, 0,
        "comparison must not reallocate"
    );

    let mut hasher = DefaultHasher::new();
    let region = Region::new(GLOBAL);
    black_box(left).hash(&mut hasher);
    let digest = hasher.finish();
    let hashing = region.change();
    black_box(digest);
    assert_eq!(hashing.reallocations, 0, "hashing must not reallocate");

    (comparison.allocations, hashing.allocations)
}

#[test]
fn hamt_value_operations_pay_at_most_one_buffer_per_walked_map() {
    // A map whose keys are all lifecycle-stable caches its sorted key schedule
    // on its own storage, so every walk after the first is free.
    for entries in [SMALL, LARGE] {
        let left = large_map(entries, Term::int(entries));
        let equal = large_map(entries, Term::int(entries));
        assert_eq!(
            walk_allocations(&left, &equal),
            (0, 0),
            "a warmed {entries}-entry stable HAMT must walk without allocating"
        );
    }

    // A map holding a VM-local identity key gets no cached schedule -- an
    // internal pid, port, or ref changes what it compares as when distribution
    // activates, so a cached order could go stale. Each walk therefore sorts
    // borrowed pairs afresh: one buffer for the map it walks, none per entry.
    let domain = VmIdentityDomain::new();
    let _owner = VmIdentityRuntimeOwner::new(domain.clone());
    let local_pid = Term::pid(domain.mint_pid(7, 0).expect("mint local pid"));

    for entries in [SMALL, LARGE] {
        let left = large_map(entries, local_pid.clone());
        let equal = large_map(entries, local_pid.clone());
        assert_eq!(
            walk_allocations(&left, &equal),
            (2, 1),
            "a {entries}-entry identity-keyed HAMT must sort one buffer per walked map"
        );
    }

    assert_identity_sensitive_order_tracks_activation();
}

/// The reason that schedule is not cached, stated as behaviour: activating
/// distribution renames the local node, which moves the VM-local pid across
/// the external pid it shares the map with, and the two maps swap order.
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
