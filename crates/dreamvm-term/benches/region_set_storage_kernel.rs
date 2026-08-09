//! Safe exact-start index observation for the compact RegionSet tournament.
//!
//! Both arms scan the same direct-word shape sequence. The dense control uses
//! one byte per word; the retained packed candidate uses two bits per word.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use dreamvm_term::{RegionSetObservedStartShape, execution_word_proof};

const WORDS: usize = 16_384;

fn shapes() -> Vec<RegionSetObservedStartShape> {
    (0..WORDS)
        .map(|word| match word % 16 {
            0 => RegionSetObservedStartShape::Boxed,
            4 | 8 => RegionSetObservedStartShape::Cons,
            _ => RegionSetObservedStartShape::NotStart,
        })
        .collect()
}

fn bench_start_lookup(c: &mut Criterion) {
    let observation = execution_word_proof()
        .observe_region_set_start_index(&shapes())
        .expect("the fixed observation must fit memory");
    assert_eq!(observation.dense_requested_bytes(), WORDS);
    assert_eq!(observation.packed_requested_bytes(), WORDS / 4);

    let mut group = c.benchmark_group("region_set_storage/start_index_scan");
    group.throughput(Throughput::Elements(WORDS as u64));
    group.bench_function("dense_byte", |b| {
        b.iter(|| {
            let mut checksum = 0_u64;
            for word in 0..WORDS {
                checksum += black_box(&observation).dense_shape(word).unwrap() as u64;
            }
            black_box(checksum)
        });
    });
    group.bench_function("packed_two_bit", |b| {
        b.iter(|| {
            let mut checksum = 0_u64;
            for word in 0..WORDS {
                checksum += black_box(&observation).packed_shape(word).unwrap() as u64;
            }
            black_box(checksum)
        });
    });
    group.finish();
}

criterion_group!(benches, bench_start_lookup);
criterion_main!(benches);
