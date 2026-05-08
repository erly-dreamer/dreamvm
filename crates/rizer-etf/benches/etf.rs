// Criterion benchmarks for rizer-etf encode and decode.
//
// Three workloads per the scope doc:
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
// Each workload benchmarks both encode and decode.
//
// Performance budget (from the scope doc):
//   - Decode: >= 200 MB/s sustained on commodity x86_64 for the 1 MB workload.
//   - Small term: O(100 ns) decode.
//   - Encode mirrors decode within a small factor.

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use rizer_etf::{BigInt, EtfFloat, Export, Sign, Term, decode_with_prefix, encode_with_prefix};
use rizer_symbols::Atom;

fn atom(s: &str) -> Atom {
    s.parse().unwrap()
}

// ---------------------------------------------------------------------------
// Term builders
// ---------------------------------------------------------------------------

fn small_term() -> Term {
    // {ok, 42}
    Term::Tuple(vec![Term::Atom(atom("ok")), Term::SmallInteger(42)])
}

fn medium_term() -> Term {
    // Synthetic record-like tuple with various field types, targeting ~1 KB.
    Term::Tuple(vec![
        Term::Atom(atom("record")),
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
                Term::Atom(atom("admin")),
                Term::Atom(atom("user")),
                Term::Atom(atom("moderator")),
            ],
            tail: Box::new(Term::Nil),
        },
        // binary data
        Term::Binary(b"some binary payload data here, longer than a few bytes".to_vec()),
        // map
        Term::Map(vec![
            (Term::Atom(atom("status")), Term::Atom(atom("active"))),
            (Term::Atom(atom("level")), Term::SmallInteger(7)),
            (Term::Atom(atom("score")), Term::Integer(12345)),
        ]),
        // big integer
        Term::BigInt(BigInt {
            sign: Sign::Positive,
            digits: (1u8..=32u8).collect(),
        }),
        // export
        Term::Export(Export {
            module: atom("erlang"),
            function: atom("apply"),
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
    let small = small_term();
    let medium = medium_term();
    let large = large_term();

    let small_encoded = encode_with_prefix(&small);
    let medium_encoded = encode_with_prefix(&medium);
    let large_encoded = encode_with_prefix(&large);

    let mut group = c.benchmark_group("encode");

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

    group.finish();
}

criterion_group!(benches, bench_encode, bench_decode);
criterion_main!(benches);
