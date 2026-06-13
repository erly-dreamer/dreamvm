//! Invariant-range tests that drive the os_mon MFAs through the REGISTERED
//! dispatch path (`BifTable::lookup` + `BifTable::dispatch`) -- the exact path
//! `dreamvm-interp::try_intercept_os_mon` takes -- rather than an inner helper
//! with a self-invented shape (the test-discipline anti-pattern).
//!
//! Load + memory values are nondeterministic (they drift between reads), so
//! these pin the SHAPE and invariant RANGES, not exact values. Where a value
//! IS deterministic against a single host read, the test re-reads the same
//! `/proc` file and recomputes the OTP transform to compare exactly.

use dreamvm_bif_os_mon::{BifTable, read_loadavg, sunify};
use dreamvm_error::BifReturn;
use dreamvm_term::{ReprView, Term};

/// Dispatch an arity-0 os_mon MFA through the registered table.
fn call0(table: &BifTable, module: &str, function: &str) -> Term {
    let bif_ref = table
        .lookup(module, function, 0)
        .unwrap_or_else(|| panic!("no os_mon BIF for {module}:{function}/0"));
    match table.dispatch(bif_ref, &[]) {
        Ok(BifReturn::Term(t)) => t,
        Ok(_) => panic!("os_mon BIF unexpectedly trapped / returned a fun-call"),
        Err(exc) => panic!("os_mon BIF raised: {exc:?}"),
    }
}

fn as_int(t: &Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        other => panic!("expected integer, got {other:?}"),
    }
}

fn proplist_pairs(t: &Term) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return out,
            ReprView::Cons(h, tl) => {
                match h.view() {
                    ReprView::Tuple(elems) if elems.len() == 2 => {
                        let key = match elems[0].view() {
                            ReprView::Atom(a) => a.atom().as_str().to_string(),
                            o => panic!("proplist key not an atom: {o:?}"),
                        };
                        out.push((key, as_int(&elems[1])));
                    }
                    o => panic!("proplist element not a 2-tuple: {o:?}"),
                }
                cur = tl.clone();
            }
            o => panic!("not a proper list: {o:?}"),
        }
    }
}

#[test]
fn cpu_sup_avgs_are_non_negative_integers_through_dispatch() {
    let table = BifTable::new();
    for f in ["avg1", "avg5", "avg15"] {
        let v = as_int(&call0(&table, "cpu_sup", f));
        assert!(v >= 0, "cpu_sup:{f}/0 must be non-negative, got {v}");
    }
}

#[test]
fn cpu_sup_avg1_matches_sunify_of_a_same_read_snapshot() {
    // Deterministic-against-a-single-read differential: the registered MFA and
    // the OTP transform (`round(load1 * 256)`) recomputed from a fresh read of
    // the SAME /proc/loadavg must land in the same neighbourhood. Load can tick
    // between the two reads, so allow a small band rather than exact equality
    // (the snapshot-exact equality is proven in the proc.rs unit tests).
    if !cfg!(target_os = "linux") {
        return;
    }
    let table = BifTable::new();
    let via_bif = as_int(&call0(&table, "cpu_sup", "avg1"));
    let la = read_loadavg().expect("host /proc/loadavg readable");
    let recomputed = sunify(la.load1);
    // 1-minute load barely moves across two back-to-back reads; bound the
    // delta generously (a 0.25 load swing = 64 units) without asserting exact.
    let delta = (via_bif - recomputed).abs();
    assert!(
        delta <= 64,
        "cpu_sup:avg1 ({via_bif}) diverged from round(load1*256) ({recomputed}) by {delta}"
    );
}

#[test]
fn cpu_sup_nprocs_is_positive_on_linux() {
    let table = BifTable::new();
    let n = as_int(&call0(&table, "cpu_sup", "nprocs"));
    if cfg!(target_os = "linux") {
        assert!(
            n >= 1,
            "a live host has at least one scheduling entity, got {n}"
        );
    } else {
        assert_eq!(n, 0, "non-Linux dummy_reply is 0");
    }
}

#[test]
fn memsup_get_system_memory_data_proplist_invariants() {
    let table = BifTable::new();
    let pairs = proplist_pairs(&call0(&table, "memsup", "get_system_memory_data"));
    if !cfg!(target_os = "linux") {
        assert!(pairs.is_empty(), "non-Linux dummy_reply is []");
        return;
    }
    let keys: Vec<&str> = pairs.iter().map(|(k, _)| k.as_str()).collect();
    for required in ["total_memory", "free_memory", "system_total_memory"] {
        assert!(
            keys.contains(&required),
            "missing key {required} in {keys:?}"
        );
    }
    let get = |k: &str| pairs.iter().find(|(key, _)| key == k).map(|(_, v)| *v);
    let total = get("total_memory").expect("total_memory present");
    let free = get("free_memory").expect("free_memory present");
    assert!(total > 0, "total_memory must be positive bytes");
    assert!(
        free >= 0 && free <= total,
        "0 <= free_memory <= total_memory"
    );
    // system_total_memory repeats total_memory on Linux.
    assert_eq!(get("system_total_memory"), Some(total));
    // Every value is non-negative byte-scale.
    for (k, v) in &pairs {
        assert!(*v >= 0, "{k} bytes must be non-negative, got {v}");
    }
}

#[test]
fn memsup_get_memory_data_triple_invariants() {
    let table = BifTable::new();
    let t = call0(&table, "memsup", "get_memory_data");
    match t.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => {
            let total = as_int(&elems[0]);
            let alloc = as_int(&elems[1]);
            match elems[2].view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "undefined"),
                o => panic!("Worst must be `undefined`, got {o:?}"),
            }
            if cfg!(target_os = "linux") {
                assert!(total > 0, "Total must be positive");
                assert!(alloc >= 0 && alloc <= total, "0 <= Allocated <= Total");
            }
        }
        o => panic!("get_memory_data must be a 3-tuple, got {o:?}"),
    }
}

#[test]
fn memsup_get_os_wordsize_is_32_or_64() {
    let table = BifTable::new();
    let w = as_int(&call0(&table, "memsup", "get_os_wordsize"));
    assert!(w == 32 || w == 64, "wordsize must be 32 or 64, got {w}");
}
