// Criterion A/B for the binary-match context ownership repair.
//
// The workload walks a 1 MiB binary as aligned unsigned 32-bit fields, the
// same hot loop used by the maintained `subsys_binparse` acceptance row. The
// checked-unique leg is the production `bs_match` projection. The generic-COW
// leg preserves the former behavior by entering `Term::view_mut` through
// `as_match_context_mut`, which copies and re-boxes the context before each
// field under `unsafe-arena`.
//
// Run the shipped representation:
//
//   cargo bench -p dreamvm-term --features unsafe-arena \
//     --bench match_context_projection

#![allow(missing_docs)]

use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use dreamvm_term::{BinaryMatchContext, FieldFlags, Term};

const SUBJECT_BYTES: usize = 1024 * 1024;
const FIELD_BITS: usize = 32;

fn walk_checked_unique(base: &Arc<[u8]>) -> usize {
    let mut context = Term::match_context(BinaryMatchContext::from_bytes(Arc::clone(base)));
    let mut fields = 0;

    loop {
        let match_context = context
            .match_context_mut_unique()
            .expect("fresh binary-match context remains uniquely owned");
        match match_context.get_integer(FIELD_BITS, FieldFlags::default()) {
            Ok(value) => {
                black_box(value);
                fields += 1;
            }
            Err(_) => break,
        }
    }

    black_box(context);
    fields
}

fn walk_generic_cow_reference(base: &Arc<[u8]>) -> usize {
    let mut context = Term::match_context(BinaryMatchContext::from_bytes(Arc::clone(base)));
    let mut fields = 0;

    loop {
        let match_context = context
            .as_match_context_mut()
            .expect("binary-match context retains its variant after COW");
        match match_context.get_integer(FIELD_BITS, FieldFlags::default()) {
            Ok(value) => {
                black_box(value);
                fields += 1;
            }
            Err(_) => break,
        }
    }

    black_box(context);
    fields
}

fn bench_projection(c: &mut Criterion) {
    let base: Arc<[u8]> = Arc::from(vec![0xA5; SUBJECT_BYTES]);
    let fields = SUBJECT_BYTES / (FIELD_BITS / 8);
    assert_eq!(walk_checked_unique(&base), fields);
    assert_eq!(walk_generic_cow_reference(&base), fields);

    let mut group = c.benchmark_group("match_context_projection_1mib_32bit_walk");
    group.throughput(Throughput::Elements(fields as u64));
    group.bench_function("checked_unique", |b| {
        b.iter(|| black_box(walk_checked_unique(black_box(&base))))
    });
    group.bench_function("generic_cow_reference", |b| {
        b.iter(|| black_box(walk_generic_cow_reference(black_box(&base))))
    });
    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default()
        .sample_size(20)
        .warm_up_time(Duration::from_secs(2))
        .measurement_time(Duration::from_secs(5));
    targets = bench_projection
}
criterion_main!(benches);
