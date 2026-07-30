// Criterion benchmark for binary integer-field extraction and construction.
//
// DREAM's bit-syntax integer extract/construct (`bs_get_integer2` /
// `bs_put_integer`) formerly accumulated every field a bit at a time into a
// `num_bigint::BigInt` -- a heap allocation and bignum op PER BIT, even for the
// 8/16/32/64-bit fields that dominate protocol parsing, ETF, and distribution.
// The fast path (`dreamvm-term` `match_context::get_integer_u64` /
// `binary_builder::push_u64_*`) accumulates <=64-bit fields in a `u64`
// register instead. This bench quantifies that win by measuring, for the same
// inputs, the public entry point against benchmark-local former extraction
// arithmetic and the retained construction reference.
//
//   cargo bench -p dreamvm-term --bench binary_bitfield
//
// Widths 8/16/32/64 at an aligned (offset 0) and an unaligned (offset 3, the
// byte-straddling path) position. Extraction is unsigned big-endian and
// construction is big-endian -- representative of the hot protocol shape; the
// signedness/endianness variants share the same accumulation cost and are
// covered exhaustively for correctness by the in-crate property tests.

#![allow(missing_docs)]

use std::hint::black_box;
use std::sync::Arc;

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_term::{BinaryBuilder, BinaryMatchContext, BuildFlags, FieldFlags, Term};
use num_bigint::BigInt;

const WIDTHS: &[usize] = &[8, 16, 32, 64];
const OFFSETS: &[(usize, &str)] = &[(0, "aligned"), (3, "unaligned")];

fn extract(c: &mut Criterion) {
    // A 16-byte subject: room for a 64-bit field at offset 3 (67 bits).
    let base: Arc<[u8]> = Arc::from(vec![
        0x12u8, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0, 0x0F, 0xED, 0xCB, 0xA9, 0x87, 0x65, 0x43,
        0x21,
    ]);
    let flags = FieldFlags::default(); // unsigned, big-endian

    let mut g = c.benchmark_group("extract");
    for &width in WIDTHS {
        for &(offset, label) in OFFSETS {
            let mut ctx = BinaryMatchContext::from_bytes(Arc::clone(&base));
            g.bench_function(format!("fast/{width}/{label}"), |b| {
                b.iter(|| {
                    ctx.set_bit_pos(offset).expect("benchmark offset is valid");
                    black_box(ctx.get_integer(black_box(width), flags)).ok();
                })
            });
            g.bench_function(format!("bigint/{width}/{label}"), |b| {
                b.iter(|| {
                    black_box(bitwise_reference(&base, offset, black_box(width)));
                })
            });
        }
    }
    g.finish();
}

fn bitwise_reference(bytes: &[u8], offset: usize, width: usize) -> BigInt {
    let mut value = BigInt::from(0u8);
    for bit in offset..offset + width {
        let source = (bytes[bit / 8] >> (7 - bit % 8)) & 1;
        value = (value << 1) | BigInt::from(source);
    }
    value
}

fn extract_wide(c: &mut Criterion) {
    let base: Arc<[u8]> = Arc::from(vec![0xA5u8; 132]);
    let flags = FieldFlags::default();
    let mut group = c.benchmark_group("extract_wide");
    for width in [72, 256, 1024] {
        for &(offset, label) in OFFSETS {
            let mut context = BinaryMatchContext::from_bytes(Arc::clone(&base));
            group.bench_function(format!("packed/{width}/{label}"), |b| {
                b.iter(|| {
                    context.set_bit_pos(offset).unwrap();
                    black_box(context.get_integer(black_box(width), flags)).ok();
                })
            });
            group.bench_function(format!("bitwise/{width}/{label}"), |b| {
                b.iter(|| black_box(bitwise_reference(&base, offset, black_box(width))))
            });
        }
    }
    group.finish();
}

fn construct(c: &mut Criterion) {
    let value = Term::int(0x0123_4567_89AB_CDEFi64);
    let flags = BuildFlags::default(); // big-endian

    let mut g = c.benchmark_group("construct");
    for &width in WIDTHS {
        for &(prefix, label) in OFFSETS {
            g.bench_function(format!("fast/{width}/{label}"), |b| {
                b.iter(|| {
                    let mut builder = BinaryBuilder::new();
                    if prefix > 0 {
                        builder
                            .push_integer(&Term::int(0), prefix, BuildFlags::default())
                            .ok();
                    }
                    builder
                        .push_integer(black_box(&value), black_box(width), flags)
                        .ok();
                    black_box(builder.finish());
                })
            });
            g.bench_function(format!("bigint/{width}/{label}"), |b| {
                b.iter(|| {
                    let mut builder = BinaryBuilder::new();
                    if prefix > 0 {
                        builder
                            .push_integer_bigint(&Term::int(0), prefix, BuildFlags::default())
                            .ok();
                    }
                    builder
                        .push_integer_bigint(black_box(&value), black_box(width), flags)
                        .ok();
                    black_box(builder.finish());
                })
            });
        }
    }
    g.finish();
}

criterion_group!(benches, extract, extract_wide, construct);
criterion_main!(benches);
