#![allow(missing_docs)]

// Criterion benchmarks for erly-etf encode and decode.
//
// Four encode workloads and four decode workloads per the scope doc:
//
//   leaf   -- A single SmallInteger. Guards the direct encode path against
//             continuation-machinery overhead.
//
//   small  -- A small term: `{ok, 42}`. Representative of the distribution
//             decode hot path (PID, atom, small tuple).
//
//   1kb    -- A synthetic "record-like" tuple with strings, ints, and atoms.
//             Representative of BEAM chunk payloads.
//
//   1mb    -- The small term replicated until the encoded payload reaches ~1 MB.
//             Tests throughput ceiling.
//
//   64kb string -- A maximum-size STRING_EXT. Guards the memory-layout-sensitive
//                  byte-list decode path.
//
// Each workload benchmarks both encode and decode.
//
// Performance budget (from the scope doc):
//   - Decode: >= 200 MB/s sustained on commodity x86_64 for the 1 MB workload.
//   - Small term: O(100 ns) decode.
//   - Encode mirrors decode within a small factor.

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use erly_etf::{BigInt, EtfFloat, Export, Sign, Term, decode_with_prefix, encode_with_prefix};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Term builders
// ---------------------------------------------------------------------------

fn small_term() -> Term {
    // {ok, 42}
    Term::Tuple(vec![Term::Atom(Atom::known("ok")), Term::SmallInteger(42)])
}

fn medium_term() -> Term {
    // Synthetic record-like tuple with various field types, targeting ~1 KB.
    Term::Tuple(vec![
        Term::Atom(Atom::known("record")),
        // name: a string (STRING_EXT of small ints)
        Term::List {
            elements: "Alice Wonderland".bytes().map(Term::SmallInteger).collect(),
            tail: Box::new(Term::Nil),
        },
        Term::SmallInteger(42),
        Term::Float(EtfFloat::try_from(99.5_f64).unwrap()),
        // tags: list of atoms
        Term::List {
            elements: vec![
                Term::Atom(Atom::known("admin")),
                Term::Atom(Atom::known("user")),
                Term::Atom(Atom::known("moderator")),
            ],
            tail: Box::new(Term::Nil),
        },
        // binary data
        Term::Binary(b"some binary payload data here, longer than a few bytes".to_vec()),
        // map
        Term::Map(vec![
            (
                Term::Atom(Atom::known("status")),
                Term::Atom(Atom::known("active")),
            ),
            (Term::Atom(Atom::known("level")), Term::SmallInteger(7)),
            (Term::Atom(Atom::known("score")), Term::Integer(12345)),
        ]),
        // big integer
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: (1u8..=32u8).collect(),
        }),
        // export
        Term::Export(Export {
            module: Atom::known("erlang"),
            function: Atom::known("apply"),
            arity: 2,
        }),
        // nested tuple
        Term::Tuple(vec![
            Term::SmallInteger(1),
            Term::SmallInteger(2),
            Term::SmallInteger(3),
            Term::SmallInteger(4),
            Term::SmallInteger(5),
        ]),
    ])
}

fn large_encoded_payload() -> Vec<u8> {
    // Replicate the small term until the encoded payload is >= 1 MB.
    let unit = encode_with_prefix(&small_term());
    let copies = (1_000_000 / unit.len()).max(1);
    let elements: Vec<Term> = (0..copies).map(|_| small_term()).collect();
    let big_list = Term::List {
        elements,
        tail: Box::new(Term::Nil),
    };
    encode_with_prefix(&big_list)
}

fn maximum_string_ext_payload() -> Vec<u8> {
    let encoded_len = 1 + 1 + 2 + u16::MAX as usize;
    let mut encoded = Vec::with_capacity(encoded_len);
    encoded.push(131);
    encoded.push(107);
    encoded.extend_from_slice(&u16::MAX.to_be_bytes());
    encoded.resize(encoded_len, b'x');
    encoded
}

fn large_term() -> Term {
    let unit = encode_with_prefix(&small_term());
    let copies = (1_000_000 / unit.len()).max(1);
    let elements: Vec<Term> = (0..copies).map(|_| small_term()).collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

// ---------------------------------------------------------------------------
// Benchmark groups
// ---------------------------------------------------------------------------

fn bench_encode(c: &mut Criterion) {
    let leaf = Term::SmallInteger(42);
    let small = small_term();
    let medium = medium_term();
    let large = large_term();

    let leaf_encoded = encode_with_prefix(&leaf);
    let small_encoded = encode_with_prefix(&small);
    let medium_encoded = encode_with_prefix(&medium);
    let large_encoded = encode_with_prefix(&large);

    let mut group = c.benchmark_group("encode");

    group.throughput(Throughput::Bytes(leaf_encoded.len() as u64));
    group.bench_function(BenchmarkId::new("leaf", "small_integer_42"), |b| {
        b.iter(|| encode_with_prefix(criterion::black_box(&leaf)));
    });

    group.throughput(Throughput::Bytes(small_encoded.len() as u64));
    group.bench_function(BenchmarkId::new("small", "ok_42"), |b| {
        b.iter(|| encode_with_prefix(criterion::black_box(&small)));
    });

    group.throughput(Throughput::Bytes(medium_encoded.len() as u64));
    group.bench_function(BenchmarkId::new("1kb", "record"), |b| {
        b.iter(|| encode_with_prefix(criterion::black_box(&medium)));
    });

    group.throughput(Throughput::Bytes(large_encoded.len() as u64));
    group.bench_function(BenchmarkId::new("1mb", "list_of_ok_42"), |b| {
        b.iter(|| encode_with_prefix(criterion::black_box(&large)));
    });

    group.finish();
}

fn bench_decode(c: &mut Criterion) {
    let small_bytes = encode_with_prefix(&small_term());
    let medium_bytes = encode_with_prefix(&medium_term());
    let large_bytes = large_encoded_payload();
    let string_ext_bytes = maximum_string_ext_payload();

    // Every timed closure decodes an input its own setup built; assert
    // once, outside the timed loops, that each input decodes.
    for (name, bytes) in [
        ("small", &small_bytes),
        ("medium", &medium_bytes),
        ("large", &large_bytes),
        ("string_ext", &string_ext_bytes),
    ] {
        assert!(
            decode_with_prefix(bytes).is_ok(),
            "bench input {name} must decode before it can be timed"
        );
    }

    let mut group = c.benchmark_group("decode");

    group.throughput(Throughput::Bytes(small_bytes.len() as u64));
    group.bench_function(BenchmarkId::new("small", "ok_42"), |b| {
        b.iter(|| decode_with_prefix(criterion::black_box(&small_bytes)));
    });

    group.throughput(Throughput::Bytes(medium_bytes.len() as u64));
    group.bench_function(BenchmarkId::new("1kb", "record"), |b| {
        b.iter(|| decode_with_prefix(criterion::black_box(&medium_bytes)));
    });

    group.throughput(Throughput::Bytes(large_bytes.len() as u64));
    group.bench_function(BenchmarkId::new("1mb", "list_of_ok_42"), |b| {
        b.iter(|| decode_with_prefix(criterion::black_box(&large_bytes)));
    });

    group.throughput(Throughput::Bytes(string_ext_bytes.len() as u64));
    group.bench_function(BenchmarkId::new("64kb", "string_ext"), |b| {
        b.iter(|| decode_with_prefix(criterion::black_box(&string_ext_bytes)));
    });

    group.finish();
}

// Owned-payload extraction: the `into_*` family against the
// `expect_*`-plus-clone shape it replaces.
//
// Both arms are measured on the same owned term so the comparison is the
// payload copy and nothing else. `iter_batched` rebuilds the term per
// iteration -- `into_*` consumes it -- and excludes that setup from the
// timing, so what is measured is the extraction alone.
//
// Workloads are the two real shapes the workspace was paying for: a
// whole compiled BEAM module arriving as one `Term::Binary`, and an RPC
// result list arriving as one `Term::List`.
fn bench_owned_extraction(c: &mut Criterion) {
    // A stand-in for a compiled BEAM module: 1 MiB of binary payload.
    let beam_bytes: Vec<u8> = (0..1024 * 1024).map(|i| (i % 251) as u8).collect();
    // A stand-in for an RPC result list: 64k small terms.
    let elements: Vec<Term> = (0..65_536)
        .map(|i| Term::SmallInteger((i % 256) as u8))
        .collect();

    let mut group = c.benchmark_group("owned_extraction");

    group.throughput(Throughput::Bytes(beam_bytes.len() as u64));
    group.bench_function(BenchmarkId::new("1mb_binary", "expect_then_clone"), |b| {
        b.iter_batched(
            || Term::Binary(beam_bytes.clone()),
            |t| match criterion::black_box(&t) {
                Term::Binary(bytes) => bytes.clone(),
                _ => unreachable!(),
            },
            criterion::BatchSize::LargeInput,
        );
    });
    group.bench_function(BenchmarkId::new("1mb_binary", "into_binary"), |b| {
        b.iter_batched(
            || Term::Binary(beam_bytes.clone()),
            |t| erly_etf::into_binary(criterion::black_box(t)).unwrap(),
            criterion::BatchSize::LargeInput,
        );
    });

    group.throughput(Throughput::Elements(elements.len() as u64));
    group.bench_function(BenchmarkId::new("64k_list", "expect_then_clone"), |b| {
        b.iter_batched(
            || Term::List {
                elements: elements.clone(),
                tail: Box::new(Term::Nil),
            },
            |t| {
                erly_etf::expect_list_ref(criterion::black_box(&t))
                    .unwrap()
                    .to_vec()
            },
            criterion::BatchSize::LargeInput,
        );
    });
    group.bench_function(BenchmarkId::new("64k_list", "into_list"), |b| {
        b.iter_batched(
            || Term::List {
                elements: elements.clone(),
                tail: Box::new(Term::Nil),
            },
            |t| erly_etf::into_list(criterion::black_box(t)).unwrap(),
            criterion::BatchSize::LargeInput,
        );
    });

    group.finish();
}

criterion_group!(benches, bench_encode, bench_decode, bench_owned_extraction);
criterion_main!(benches);
