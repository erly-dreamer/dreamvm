#![allow(missing_docs)]

// Criterion benchmarks for erly-etf encode and decode.
//
// Four encode workloads and four decode workloads per the scope doc:
//
//   leaf   -- A single SmallInteger. Guards the direct encode path against
//             continuation-machinery overhead.
//
//   small  -- A small term: `{ok, 42}`. Representative of the distribution
//             decode hot path (atom, small tuple).
//
//   record -- A synthetic "record-like" tuple (~237 bytes encoded).
//             Representative of BEAM chunk payloads.
//
//   1mb    -- The small term replicated until the encoded payload reaches
//             >= 1 MB. Tests throughput ceiling.
//
//   64kb string -- A maximum-size STRING_EXT. Guards the memory-layout-sensitive
//                  byte-list decode path.
//
// Encode covers leaf, small, record, and 1mb; decode covers small, record,
// 1mb, and the 64kb string (a decode-only input, so no encode case).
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
    // Synthetic record-like tuple with various field types (~237 bytes
    // encoded).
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

/// One flat list of `{ok, 42}` tuples sized so the encoded payload
/// reaches at least 1 MB. Copy count derives from the term's in-list
/// encoding (the prefixed unit minus the version byte); the list frame
/// adds the version byte, the `LIST_EXT` header, and the `[]` tail, so
/// the encoded size lands just above the target.
fn large_list() -> Term {
    let element_len = encode_with_prefix(&small_term()).len() - 1;
    let copies = (1_000_000 / element_len).max(1);
    let elements: Vec<Term> = (0..copies).map(|_| small_term()).collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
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

// ---------------------------------------------------------------------------
// Benchmark groups
// ---------------------------------------------------------------------------

fn bench_encode(c: &mut Criterion) {
    let leaf = Term::SmallInteger(42);
    let small = small_term();
    let medium = medium_term();
    let large = large_list();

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
    group.bench_function(BenchmarkId::new("record", "237b"), |b| {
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
    let large_bytes = encode_with_prefix(&large_list());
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
    group.bench_function(BenchmarkId::new("record", "237b"), |b| {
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
// Both arms are measured on the same owned term shape, with
// `iter_batched` rebuilding the term per iteration (`into_*` consumes
// it) and excluding that setup from the timing. Each arm's input
// teardown differs and stays inside its measurement: the clone arm
// drops the original payload inside the timed routine, while `into_*`
// moves the buffer into its return value, which criterion drops after
// timing. So what is measured is the extraction plus teardown, and the
// clone arm pays one payload-sized deallocation the move arm avoids.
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
