//! BigInt-to-f64 conversion cost for BEAM numeric coercion.
//!
//! The retained baseline formats the integer as decimal text and parses it
//! back as `f64`, which allocates and also differs from OTP's limb-by-limb
//! rounding on some inputs. The production path walks `num_bigint`'s borrowed
//! digits directly with the same multiply/add sequence as OTP `big_to_double`.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_term::bigint_to_f64;
use num_bigint::BigInt;

fn string_conversion(value: &BigInt) -> Option<f64> {
    let converted = value.to_string().parse::<f64>().ok()?;
    converted.is_finite().then_some(converted)
}

fn conversion(c: &mut Criterion) {
    let cases = [
        (
            "two_limbs",
            (BigInt::from(1u8) << 116) + (BigInt::from(1u8) << 63) + 1u8,
        ),
        ("large_finite", BigInt::from(1u8) << 1023),
    ];

    let mut group = c.benchmark_group("bigint_to_f64");
    for (name, value) in cases {
        group.bench_function(format!("decimal_string/{name}"), |b| {
            b.iter(|| black_box(string_conversion(black_box(&value))))
        });
        group.bench_function(format!("otp_limbs/{name}"), |b| {
            b.iter(|| black_box(bigint_to_f64(black_box(&value))))
        });
    }
    group.finish();
}

criterion_group!(benches, conversion);
criterion_main!(benches);
