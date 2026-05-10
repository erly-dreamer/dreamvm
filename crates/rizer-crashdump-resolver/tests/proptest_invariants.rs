//! Property tests for rizer-crashdump-resolver.
//!
//! Two invariants from the scope doc test strategy:
//!
//! 1. **Sharing-vs-cycle inversion**: for every dump, the count of `Cycle`
//!    markers under `follow_shared = false` is at least the count under
//!    `follow_shared = true`. Cycles never disappear when sharing is disabled.
//!
//! 2. **Idempotence under re-resolve**: resolving the same address twice in
//!    sequence (two separate top-level calls on the same resolver) produces
//!    the same result. This verifies the per-call visited-set reset.

use rizer_crashdump::from_bytes;
use rizer_crashdump_resolver::{HeapResolver, ResolveOptions, ResolvedTerm};

// ---------------------------------------------------------------------------
// Fixture loading
// ---------------------------------------------------------------------------

fn read_fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("rizer-crashdump/tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read fixture {:?}: {e}", path))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn count_cycles(t: &ResolvedTerm) -> u64 {
    match t {
        ResolvedTerm::Cycle { .. } => 1,
        ResolvedTerm::Cons(h, tail) => count_cycles(h) + count_cycles(tail),
        ResolvedTerm::Tuple(elems) => elems.iter().map(count_cycles).sum(),
        ResolvedTerm::Map(pairs) => pairs
            .iter()
            .map(|(k, v)| count_cycles(k) + count_cycles(v))
            .sum(),
        _ => 0,
    }
}

fn dump_prefix() -> String {
    concat!(
        "=erl_crash_dump:0.5\n",
        "Mon Jan  1 00:00:00 2025\n",
        "Slogan: test crash\n",
        "System version: Erlang/OTP 28 [erts-16.2]\n",
        "Taints: \n",
        "Atoms: 2\n",
        "Calling Thread: scheduler:1\n",
        "=no_distribution\n",
        "=memory\n",
        "total: 1000\n",
        "processes: 100\n",
        "=atoms\n",
        "nonode@nohost\n",
        "ok\n",
    )
    .to_string()
}

fn build_dump(body: &str) -> Vec<u8> {
    format!("{}{}=end\n", dump_prefix(), body).into_bytes()
}

// ---------------------------------------------------------------------------
// Invariant 1: sharing-vs-cycle inversion
//
// For every heap, cycle count under follow_shared=false >= cycle count under
// follow_shared=true.  We test this on both hand-constructed cases and real
// fixtures.
// ---------------------------------------------------------------------------

#[test]
fn sharing_false_cycle_count_geq_sharing_true_hand_constructed() {
    // Tuple with two pointers to the same address: {H200, H200}.
    // Under follow_shared=true: post-order pop means both resolve fully -> 0 cycles.
    // Under follow_shared=false: second H200 becomes Cycle -> 1 cycle.
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:t2:H200,H200\n",
        "200:t1:A2:ok\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();

    let opts_shared = ResolveOptions {
        follow_shared: true,
        max_depth: 64,
    };
    let opts_not_shared = ResolveOptions {
        follow_shared: false,
        max_depth: 64,
    };

    let r_shared = HeapResolver::with_options(&cd, opts_shared);
    let r_not_shared = HeapResolver::with_options(&cd, opts_not_shared);

    // Resolve address 0x100 with both options.
    let res_shared = r_shared
        .resolve_at(0x100)
        .expect("0x100 should be registered");
    let res_not_shared = r_not_shared
        .resolve_at(0x100)
        .expect("0x100 should be registered");

    let cycles_shared = count_cycles(&res_shared);
    let cycles_not_shared = count_cycles(&res_not_shared);

    assert!(
        cycles_not_shared >= cycles_shared,
        "follow_shared=false should produce >= cycles than follow_shared=true: \
         not_shared={cycles_not_shared}, shared={cycles_shared}"
    );
    // Specifically: with sharing disabled, the second H200 becomes Cycle.
    assert_eq!(
        cycles_not_shared, 1,
        "expected exactly 1 cycle under follow_shared=false"
    );
    assert_eq!(
        cycles_shared, 0,
        "expected 0 cycles under follow_shared=true (sharing preserves both resolutions)"
    );
}

#[test]
fn sharing_invariant_holds_on_minimal_fixture() {
    let bytes = read_fixture("minimal.dump");
    let mut cd = from_bytes(&bytes).expect("minimal.dump should parse");
    cd.load_all_terms();

    let opts_shared = ResolveOptions {
        follow_shared: true,
        max_depth: 64,
    };
    let opts_not_shared = ResolveOptions {
        follow_shared: false,
        max_depth: 64,
    };

    let r_shared = HeapResolver::with_options(&cd, opts_shared);
    let r_not_shared = HeapResolver::with_options(&cd, opts_not_shared);

    let mut total_cycles_shared: u64 = 0;
    let mut total_cycles_not_shared: u64 = 0;

    // Walk every address in both resolvers. The resolver borrows immutably so
    // we must collect addresses first (the addr_map is private; use
    // iter_addresses to enumerate).
    let addrs: Vec<u64> = r_shared.iter_addresses().map(|(a, _)| a).collect();
    for addr in &addrs {
        if let Some(r) = r_shared.resolve_at(*addr) {
            total_cycles_shared += count_cycles(&r);
        }
        if let Some(r) = r_not_shared.resolve_at(*addr) {
            total_cycles_not_shared += count_cycles(&r);
        }
    }

    assert!(
        total_cycles_not_shared >= total_cycles_shared,
        "follow_shared=false should produce >= total cycles vs follow_shared=true: \
         not_shared={total_cycles_not_shared}, shared={total_cycles_shared}"
    );
}

// ---------------------------------------------------------------------------
// Invariant 2: idempotence under re-resolve
//
// Resolving the same address twice via two separate top-level resolve_at calls
// on the same resolver produces equal results. This verifies the per-call
// visited-set reset: the second call is not affected by the first.
// ---------------------------------------------------------------------------

#[test]
fn re_resolve_is_idempotent_hand_constructed() {
    // A tuple with shared structure: both elements are the same atom.
    let body = concat!(
        "=proc_heap:<0.1.0>\n",
        "100:t2:H200,H200\n",
        "200:t1:A2:ok\n",
    );
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let r1 = resolver.resolve_at(0x100).expect("0x100 registered");
    let r2 = resolver.resolve_at(0x100).expect("0x100 registered");
    assert_eq!(
        r1, r2,
        "two resolve_at calls on the same address should be equal"
    );
}

#[test]
fn re_resolve_is_idempotent_simple_tuple() {
    let body = concat!("=proc_heap:<0.1.0>\n", "100:t3:I1,I2,I3\n",);
    let bytes = build_dump(body);
    let mut cd = from_bytes(&bytes).expect("dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    let r1 = resolver.resolve_at(0x100).expect("0x100 registered");
    let r2 = resolver.resolve_at(0x100).expect("0x100 registered");
    assert_eq!(r1, r2, "idempotent on simple tuple");
}

#[test]
fn re_resolve_is_idempotent_on_minimal_fixture() {
    let bytes = read_fixture("minimal.dump");
    let mut cd = from_bytes(&bytes).expect("minimal.dump should parse");
    cd.load_all_terms();
    let resolver = HeapResolver::new(&cd);

    // Spot-check the first 50 addresses for idempotence.
    let addrs: Vec<u64> = resolver.iter_addresses().map(|(a, _)| a).take(50).collect();

    for addr in addrs {
        let r1 = resolver
            .resolve_at(addr)
            .expect("addr should be registered");
        let r2 = resolver
            .resolve_at(addr)
            .expect("addr should be registered");
        assert_eq!(
            r1, r2,
            "resolve_at({addr:#x}) was not idempotent between two calls"
        );
    }
}
