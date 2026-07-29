//! Allocation-sensitive comparison for public-key integer marshaling.
//!
//! The legacy cases reproduce the removed conversion seams exactly. The limb
//! cases reproduce the production adapters in `pubkey.rs`. A 4096-bit value is
//! the largest modulus accepted by the default RSA public-key backend.
//!
//! At that size the former BigInt-to-num-bigint path owned three heap buffers
//! (digits, bytes, result), while the borrowed magnitude clone owns only its
//! result. Composing that old path with RSA owned five buffers; direct native
//! limb collection owns the RSA result alone. The timings make the copy cost
//! independently reproducible without adding allocator instrumentation to the
//! production crate.

use criterion::{Criterion, criterion_group, criterion_main};
use num_bigint::{BigInt, BigUint, Sign};

fn key_value() -> BigInt {
    BigInt::from(
        (BigUint::from(1_u8) << 4_095_usize)
            | (BigUint::from(1_u8) << 2_047_usize)
            | BigUint::from(0xfeed_beef_u32),
    )
}

fn legacy_bigint_to_biguint(value: &BigInt) -> BigUint {
    let (sign, digits) = value.to_u32_digits();
    assert_ne!(sign, Sign::Minus);
    let mut bytes = Vec::new();
    for digit in digits.iter().rev() {
        bytes.extend_from_slice(&digit.to_be_bytes());
    }
    BigUint::from_bytes_be(&bytes)
}

fn limb_bigint_to_biguint(value: &BigInt) -> BigUint {
    value.to_biguint().expect("benchmark magnitude is positive")
}

fn legacy_biguint_to_rsa(value: &BigUint) -> rsa::BigUint {
    rsa::BigUint::from_bytes_be(&value.to_bytes_be())
}

fn limb_biguint_to_rsa(value: &BigUint) -> rsa::BigUint {
    rsa::BigUint::new_native(value.iter_u64_digits().collect())
}

fn legacy_bigint_to_rsa(value: &BigInt) -> rsa::BigUint {
    legacy_biguint_to_rsa(&legacy_bigint_to_biguint(value))
}

fn limb_bigint_to_rsa(value: &BigInt) -> rsa::BigUint {
    rsa::BigUint::new_native(value.iter_u64_digits().collect())
}

fn conversions(c: &mut Criterion) {
    let bigint = key_value();
    let biguint = bigint.to_biguint().expect("positive benchmark value");

    let mut group = c.benchmark_group("4096_bit_key_integer");
    group.bench_function("legacy_bigint_to_num_biguint", |b| {
        b.iter(|| legacy_bigint_to_biguint(std::hint::black_box(&bigint)));
    });
    group.bench_function("limb_bigint_to_num_biguint", |b| {
        b.iter(|| limb_bigint_to_biguint(std::hint::black_box(&bigint)));
    });
    group.bench_function("legacy_num_biguint_to_rsa", |b| {
        b.iter(|| legacy_biguint_to_rsa(std::hint::black_box(&biguint)));
    });
    group.bench_function("limb_num_biguint_to_rsa", |b| {
        b.iter(|| limb_biguint_to_rsa(std::hint::black_box(&biguint)));
    });
    group.bench_function("legacy_bigint_to_rsa_pipeline", |b| {
        b.iter(|| legacy_bigint_to_rsa(std::hint::black_box(&bigint)));
    });
    group.bench_function("direct_bigint_to_rsa", |b| {
        b.iter(|| limb_bigint_to_rsa(std::hint::black_box(&bigint)));
    });
    group.finish();
}

criterion_group!(benches, conversions);
criterion_main!(benches);
