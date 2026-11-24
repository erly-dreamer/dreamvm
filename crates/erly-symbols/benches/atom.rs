#![allow(missing_docs)]

// Criterion benchmarks for Atom: construction, clone, hash, and equality.
//
// Representative lengths (per scope doc performance budget):
//   short  -- "gen_server"   (10 bytes / 10 chars)
//   medium -- 50 ascii chars
//   long   -- 250 ascii chars (near the 255-char OTP cap)

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use erly_symbols::Atom;

fn make_atom(len: usize) -> Atom {
    let s: String = "a".repeat(len);
    Atom::from_utf8(s.as_bytes()).expect("ascii within cap")
}

fn bench_construct(c: &mut Criterion) {
    let mut g = c.benchmark_group("atom/construct");
    let inputs = [
        ("ascii_10", "a".repeat(10)),
        ("ascii_250", "a".repeat(250)),
        ("multibyte_255", "\u{00e9}".repeat(255)),
    ];
    for (label, input) in &inputs {
        g.bench_with_input(BenchmarkId::new("from_utf8", label), input, |b, input| {
            b.iter(|| {
                let atom = Atom::from_utf8(black_box(input.as_bytes())).expect("input within cap");
                black_box(atom);
            });
        });
        g.bench_with_input(BenchmarkId::new("from_str", label), input, |b, input| {
            b.iter(|| {
                let atom: Atom = black_box(input.as_str()).parse().expect("input within cap");
                black_box(atom);
            });
        });
    }
    g.finish();
}

fn bench_clone(c: &mut Criterion) {
    let mut g = c.benchmark_group("atom/clone");
    for (label, len) in [("short_10", 10), ("medium_50", 50), ("long_250", 250)] {
        let atom = make_atom(len);
        g.bench_with_input(BenchmarkId::new("clone", label), &atom, |b, a| {
            b.iter(|| {
                let cloned = a.clone();
                black_box(cloned);
            });
        });
    }
    g.finish();
}

fn bench_hash(c: &mut Criterion) {
    let mut g = c.benchmark_group("atom/hash");
    for (label, len) in [("short_10", 10), ("medium_50", 50), ("long_250", 250)] {
        let atom = make_atom(len);
        g.bench_with_input(BenchmarkId::new("hash", label), &atom, |b, a| {
            b.iter(|| {
                let mut h = DefaultHasher::new();
                black_box(a).hash(&mut h);
                black_box(h.finish());
            });
        });
    }
    g.finish();
}

fn bench_eq_equal(c: &mut Criterion) {
    let mut g = c.benchmark_group("atom/eq_equal");
    for (label, len) in [("short_10", 10), ("medium_50", 50), ("long_250", 250)] {
        let a = make_atom(len);
        let b = make_atom(len); // different Arc, same content
        g.bench_with_input(
            BenchmarkId::new("eq_equal", label),
            &(a, b),
            |bench, (a, b)| {
                bench.iter(|| {
                    black_box(black_box(a) == black_box(b));
                });
            },
        );
    }
    g.finish();
}

fn bench_eq_not_equal(c: &mut Criterion) {
    let mut g = c.benchmark_group("atom/eq_not_equal");
    let short = make_atom(10);
    let long = make_atom(250);
    let a50: String = "a".repeat(50);
    let b50: String = "b".repeat(50);
    let atom_a50 = Atom::from_utf8(a50.as_bytes()).unwrap();
    let atom_b50 = Atom::from_utf8(b50.as_bytes()).unwrap();

    g.bench_function("diff_len", |b| {
        b.iter(|| black_box(black_box(&short) == black_box(&long)));
    });
    g.bench_function("same_len_diff_content", |b| {
        b.iter(|| black_box(black_box(&atom_a50) == black_box(&atom_b50)));
    });
    g.finish();
}

criterion_group!(
    benches,
    bench_construct,
    bench_clone,
    bench_hash,
    bench_eq_equal,
    bench_eq_not_equal
);
criterion_main!(benches);
