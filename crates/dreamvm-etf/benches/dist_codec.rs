// Criterion benchmark: the per-message ETF / distribution codec floor.
//
// PURPOSE -- this is a MEASUREMENT rig, not a pass/fail test. It answers one
// question with numbers: how much CPU does a single distribution message cost
// to ENCODE (`term_to_binary`) and DECODE (`binary_to_term`) -- the per-message
// codec floor BENEATH the network round-trip. It is the dist analogue of
// `cold_start.rs`'s `scheduler_init` floor: the in-process, socket-free CPU
// cost that the 2-node `scripts/perf-dist-throughput.sh` network figure cannot
// isolate because the wire RTT masks it.
//
// This is the OPTIONAL in-process codec companion specified in
// `docs/design/testing/remaining-perf-rigs.md` Section 1.6: "in-process, deterministic,
// cheap, and safe to run in CI; it does NOT need the Section 4 OS-level guards
// (no daemon spawn). It informs the same atom-table / dispatch triggers by
// attributing the per-message cost."
//
// # Why `dreamvm-etf` and not `dreamvm-distribution`
//
// The design doc names `crates/dreamvm-distribution/benches/dist_codec.rs`, but
// it predates the codec's move: the `term_to_binary` / `binary_to_term` codec
// (and the `dream_to_etf` / `etf_to_dream` conversion beneath it) moved down to
// `dreamvm-etf` (layer 5) so the layer-6 BIFs could reach it without an upward
// dependency. `dreamvm-distribution`'s `term_conv.rs` is now a thin
// error-mapping wrapper that delegates here. The real per-message codec floor
// is `dreamvm_etf::{term_to_binary, binary_to_term}`, so the bench lives beside
// the code it measures and avoids pulling the TLS / tokio dist dep tree into a
// micro-bench.
//
// # The shapes measured (mirroring the dist message zoo)
//
//   small        -- {msg, Pid, 42}: an atom-tagged 3-tuple, the small-message
//                   shape Section 1.3's `dist_msg_small` storm sends. The common
//                   REG_SEND payload.
//   medium_prop  -- a proplist of {atom, value} pairs (config / metadata shape).
//   medium_map   -- a small map #{atom => value} (the gen_server state shape).
//   large_binary -- a ~64 KiB binary: the `dist_msg_large` fragmentation-class
//                   payload (big, fewer messages).
//   large_list   -- a 1000-element integer list (deep-ish container traversal).
//   pid / ref / port -- the dist-specific identity term kinds. These exercise
//                   the external-format identity encodings: NEW_PID_EXT,
//                   NEWER_REFERENCE_EXT, and the V4_PORT_EXT form -- the wire
//                   shapes a REG_SEND control message and its payload carry
//                   across a real dist link.
//
// Each shape is benched in two directions:
//   <shape>/encode  -- term_to_binary(&term)            (DREAM term -> ETF bytes)
//   <shape>/decode  -- binary_to_term(&pre_encoded)     (ETF bytes -> DREAM term)
// so the asymmetry between the enc and dec halves of a round trip is visible.
//
// HOW TO RUN IT:
//   cargo bench -p dreamvm-etf --bench dist_codec
//   cargo bench -p dreamvm-etf --bench dist_codec -- --quick   # fast smoke
//
// Read each `<shape>/encode` and `<shape>/decode` as the per-message codec
// floor for that shape. This rig hard-codes NO numbers and asserts NO bar (the
// bar lives in `docs/stewardship/performance-bar.md` Workload class 3; this rig
// feeds it by attributing the encode/decode share of the dist hot path).
//
// DISCIPLINE: this drives the REAL codec -- `dreamvm_etf::term_to_binary` /
// `binary_to_term`, the exact path `erlang:term_to_binary/1` and the
// distribution `dream_to_etf` / `etf_to_dream` conversion run. No mock: a codec
// micro-bench over a stub would measure the stub, not the wire cost.

#![allow(missing_docs)]

use std::alloc::System;
use std::hint::black_box;
use std::sync::Arc;

use criterion::{BenchmarkId, Criterion};
use dreamvm_etf::{binary_to_term, term_to_binary};
use dreamvm_term::{
    Pid as DreamPid, Port as DreamPort, Ref as DreamRef, Term, VmIdentityDomain,
    VmIdentityRuntimeOwner,
};
use erly_symbols::{Atom, Pid as ErlPid, Port as ErlPort, Ref as ErlRef};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

#[inline(never)]
fn count_allocs<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let region = Region::new(GLOBAL);
    let result = f();
    let change = region.change();
    ((change.allocations + change.reallocations) as u64, result)
}

fn assert_identity_allocations() {
    let domain = VmIdentityDomain::new();
    let _owner = VmIdentityRuntimeOwner::new(domain.clone());
    let pid = domain.mint_pid(7, 2).unwrap();
    let port = domain.mint_port(11).unwrap();
    let reference = domain.mint_ref([13, 0, 0]).unwrap();
    let pid_term = Term::pid(pid.clone());
    let port_term = Term::port(port.clone());
    let ref_term = Term::reference(reference.clone());

    // Warm lazy allocator and encoder state before opening measured regions.
    black_box(domain.mint_pid(1, 0).unwrap());
    black_box(domain.mint_port(1).unwrap());
    black_box(domain.mint_ref([1, 0, 0]).unwrap());
    black_box(pid.clone());
    black_box(port.clone());
    black_box(reference.clone());
    black_box(pid_term.clone());
    black_box(port_term.clone());
    black_box(ref_term.clone());
    black_box(term_to_binary(&pid_term).unwrap());
    black_box(term_to_binary(&port_term).unwrap());
    black_box(term_to_binary(&ref_term).unwrap());

    for (label, allocations) in [
        ("mint_pid", count_allocs(|| domain.mint_pid(2, 0)).0),
        ("mint_port", count_allocs(|| domain.mint_port(2)).0),
        ("mint_ref", count_allocs(|| domain.mint_ref([2, 0, 0])).0),
        ("clone_pid", count_allocs(|| pid.clone()).0),
        ("clone_port", count_allocs(|| port.clone()).0),
        ("clone_ref", count_allocs(|| reference.clone()).0),
    ] {
        assert_eq!(
            allocations, 0,
            "{label} must not add a provenance allocation"
        );
    }

    for (label, allocations) in [
        ("copy_pid_term", count_allocs(|| pid_term.clone()).0),
        ("copy_port_term", count_allocs(|| port_term.clone()).0),
        ("copy_ref_term", count_allocs(|| ref_term.clone()).0),
    ] {
        assert_eq!(
            allocations, 1,
            "{label} must retain the existing one-box allocation posture"
        );
    }

    for (label, term, expected) in [
        ("encode_pid", &pid_term, 3),
        ("encode_port", &port_term, 3),
        ("encode_ref", &ref_term, 3),
    ] {
        let allocations = count_allocs(|| term_to_binary(term).unwrap()).0;
        assert_eq!(
            allocations, expected,
            "{label} changed its fixed output-buffer allocation posture"
        );
    }
}

// ---------------------------------------------------------------------------
// Message-shape fixtures (built once, outside the timed region)
// ---------------------------------------------------------------------------

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("ascii atom"))
}

/// A pid on a representative remote node -- the `From` field of a REG_SEND
/// payload. Encodes as NEW_PID_EXT.
fn sample_pid() -> Term {
    let node = Atom::from_utf8(b"n1@127.0.0.1").expect("ascii node atom");
    Term::pid(DreamPid::external(ErlPid::new(node, 42, 0, 1)))
}

/// A reference on a representative remote node -- the tag of an `erpc` call /
/// monitor. Encodes as NEWER_REFERENCE_EXT.
fn sample_ref() -> Term {
    let node = Atom::from_utf8(b"n1@127.0.0.1").expect("ascii node atom");
    let r =
        ErlRef::new(node, 1, &[0x0001_0203, 0x0405_0607, 0x0809_0a0b]).expect("ref construction");
    Term::reference(DreamRef::external(r))
}

/// A port on a representative remote node. Encodes as V4_PORT_EXT.
fn sample_port() -> Term {
    let node = Atom::from_utf8(b"n1@127.0.0.1").expect("ascii node atom");
    Term::port(DreamPort::external(ErlPort::new(node, 5, 1)))
}

/// `{msg, Pid, 42}` -- the small atom-tagged REG_SEND payload.
fn small_message() -> Term {
    Term::tuple(vec![atom("msg"), sample_pid(), Term::from(42i64)])
}

/// A proplist `[{key1, V}, {key2, V}, ...]` -- the config/metadata shape.
fn medium_proplist() -> Term {
    let pairs = [
        ("name", "dream"),
        ("vsn", "0.6.0"),
        ("proto", "inet_tls"),
        ("cookie", "secret"),
        ("transport", "tls"),
        ("compression", "none"),
    ];
    let mut list = Term::nil();
    // Build tail-first so the resulting list is in declaration order.
    for (k, v) in pairs.iter().rev() {
        let pair = Term::tuple(vec![atom(k), atom(v)]);
        list = Term::cons(pair, list);
    }
    list
}

/// `#{atom => value}` -- a small gen_server-state-shaped map.
fn medium_map() -> Term {
    Term::map_from_pairs(vec![
        (atom("id"), Term::from(7i64)),
        (atom("name"), atom("worker")),
        (atom("pid"), sample_pid()),
        (atom("ref"), sample_ref()),
        (atom("count"), Term::from(1_000_000i64)),
    ])
}

/// A ~64 KiB binary -- the large/fragmentation-class payload.
fn large_binary() -> Term {
    // Non-uniform bytes so the codec cannot trivially special-case a constant.
    let bytes: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
    Term::binary(bytes)
}

/// A 1000-element integer list -- a deeper container traversal.
fn large_list() -> Term {
    let mut list = Term::nil();
    for i in (0..1000i64).rev() {
        list = Term::cons(Term::from(i), list);
    }
    list
}

// ---------------------------------------------------------------------------
// Benchmark
// ---------------------------------------------------------------------------

fn bench_dist_codec(c: &mut Criterion) {
    // (label, term) -- each is encoded once for the decode leg's input.
    let shapes: &[(&str, Term)] = &[
        ("small", small_message()),
        ("medium_prop", medium_proplist()),
        ("medium_map", medium_map()),
        ("large_binary", large_binary()),
        ("large_list", large_list()),
        ("pid", sample_pid()),
        ("ref", sample_ref()),
        ("port", sample_port()),
    ];

    let mut group = c.benchmark_group("dist_codec");

    for (label, term) in shapes {
        // Pre-encode (outside the timed region) so the decode leg has bytes to
        // chew on and we can sanity-check the round trip once.
        let encoded: Arc<[u8]> = Arc::from(
            term_to_binary(term)
                .expect("term_to_binary must succeed for the bench fixtures")
                .into_boxed_slice(),
        );
        debug_assert!(
            binary_to_term(&encoded).is_ok(),
            "round-trip must hold for shape {label}"
        );

        group.bench_with_input(BenchmarkId::new("encode", label), term, |b, t| {
            b.iter(|| {
                let bytes = term_to_binary(black_box(t)).expect("encode");
                black_box(bytes);
            });
        });

        let encoded_for_decode = Arc::clone(&encoded);
        group.bench_with_input(
            BenchmarkId::new("decode", label),
            &encoded_for_decode,
            |b, bytes| {
                b.iter(|| {
                    let term = binary_to_term(black_box(bytes)).expect("decode");
                    black_box(term);
                });
            },
        );
    }

    group.finish();
}

fn main() {
    assert_identity_allocations();

    let mut criterion = Criterion::default().configure_from_args();
    bench_dist_codec(&mut criterion);
    criterion.final_summary();
}
