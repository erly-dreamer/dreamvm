//! Validation of an expanded ML-DSA private key (FIPS 204 `skDecode`), done
//! directly on the encoded bytes before the `ml-dsa` decoder sees them.
//!
//! That decoder neither validates a key nor refrains from panicking on a bad
//! one. OpenSSL refuses a key unless every `s1` and `s2` coefficient lies in
//! `[-eta, eta]`, `t0` is the low part of `t = A*s1 + s2`, and `tr` is the hash
//! of the public key derived from `t`; `K` is not checked. This module makes
//! the same decision, in bounded time and without panicking, by recomputing `t`
//! from the `ExpandA` matrix with NTT arithmetic.

use sha3::digest::{ExtendableOutput, Update, XofReader};
use sha3::{Shake128, Shake256};

use super::Variant;

const Q: u64 = 8_380_417;
const DEGREE: usize = 256;
/// Bits dropped by `Power2Round`.
const D: u32 = 13;
/// Bytes of one packed `t0` polynomial (13 bits per coefficient).
const T0_POLY_BYTES: usize = DEGREE * 13 / 8;
/// Bytes of one packed `t1` polynomial (10 bits per coefficient).
const T1_POLY_BYTES: usize = DEGREE * 10 / 8;
const RHO_LEN: usize = 32;
const KEY_SEED_LEN: usize = 32;
const TR_LEN: usize = 64;

/// A parameter set's matrix shape and secret-coefficient bound.
struct Shape {
    rows: usize,
    columns: usize,
    eta: u32,
}

impl Shape {
    fn of(variant: Variant) -> Self {
        let (rows, columns, eta) = match variant {
            Variant::MlDsa44 => (4, 4, 2),
            Variant::MlDsa65 => (6, 5, 4),
            Variant::MlDsa87 => (8, 7, 2),
        };
        Self { rows, columns, eta }
    }

    /// Bits of one packed `s1` or `s2` coefficient: `bitlen(2 * eta)`.
    fn eta_bits(&self) -> usize {
        if self.eta == 2 { 3 } else { 4 }
    }

    fn secret_poly_bytes(&self) -> usize {
        DEGREE * self.eta_bits() / 8
    }

    fn encoded_len(&self) -> usize {
        RHO_LEN
            + KEY_SEED_LEN
            + TR_LEN
            + (self.columns + self.rows) * self.secret_poly_bytes()
            + self.rows * T0_POLY_BYTES
    }
}

type Poly = [u32; DEGREE];

/// Whether `key` is a well-formed, self-consistent expanded private key.
pub(super) fn is_valid(variant: Variant, key: &[u8]) -> bool {
    let shape = Shape::of(variant);
    if key.len() != shape.encoded_len() {
        return false;
    }
    let (rho, rest) = key.split_at(RHO_LEN);
    let (_key_seed, rest) = rest.split_at(KEY_SEED_LEN);
    let (tr, rest) = rest.split_at(TR_LEN);
    let (s1_bytes, rest) = rest.split_at(shape.columns * shape.secret_poly_bytes());
    let (s2_bytes, t0_bytes) = rest.split_at(shape.rows * shape.secret_poly_bytes());

    let Some(s1) = decode_secret(&shape, s1_bytes, shape.columns) else {
        return false;
    };
    let Some(s2) = decode_secret(&shape, s2_bytes, shape.rows) else {
        return false;
    };

    let zetas = zetas();
    let s1_hat: Vec<Poly> = s1
        .into_iter()
        .map(|mut poly| {
            ntt(&mut poly, &zetas);
            poly
        })
        .collect();
    let mut public_key = rho.to_vec();
    for (row, (s2_poly, t0_poly)) in s2
        .iter()
        .zip(t0_bytes.as_chunks::<T0_POLY_BYTES>().0)
        .enumerate()
    {
        // t = NTT^-1(sum_s A[row][s] * s1_hat[s]) + s2[row]
        let mut sum = [0_u32; DEGREE];
        for (column, s1_poly) in s1_hat.iter().enumerate() {
            let a_hat = expand_a_entry(rho, row, column);
            for ((total, a), s) in sum.iter_mut().zip(a_hat).zip(s1_poly) {
                *total = ((u64::from(*total) + u64::from(a) * u64::from(*s)) % Q) as u32;
            }
        }
        inverse_ntt(&mut sum, &zetas);
        let mut t1_poly = [0_u32; DEGREE];
        let mut t0_decoded = [0_i32; DEGREE];
        unpack_t0(t0_poly, &mut t0_decoded);
        for i in 0..DEGREE {
            let t = (u64::from(sum[i]) + u64::from(s2_poly[i])) % Q;
            let (t1, t0) = power2round(t);
            if t0 != t0_decoded[i] {
                return false;
            }
            t1_poly[i] = t1;
        }
        pack_t1(&t1_poly, &mut public_key);
    }
    let mut hash = [0_u8; TR_LEN];
    let mut shake = Shake256::default();
    shake.update(&public_key);
    shake.finalize_xof().read(&mut hash);
    hash == tr
}

/// Reads bit `index` of `bytes`, least significant bit first.
fn bit(bytes: &[u8], index: usize) -> u32 {
    u32::from(bytes[index / 8] >> (index % 8)) & 1
}

/// Unpacks `count` polynomials of `eta`-bounded coefficients, each stored as
/// `eta - s`, to residues mod q. `None` if a coefficient is out of range.
fn decode_secret(shape: &Shape, bytes: &[u8], count: usize) -> Option<Vec<Poly>> {
    let bits = shape.eta_bits();
    let mut polys = Vec::with_capacity(count);
    for chunk in bytes.chunks_exact(shape.secret_poly_bytes()).take(count) {
        let mut poly = [0_u32; DEGREE];
        for (i, out) in poly.iter_mut().enumerate() {
            let stored = (0..bits).fold(0, |acc, j| acc | bit(chunk, i * bits + j) << j);
            if stored > 2 * shape.eta {
                return None;
            }
            // s = eta - stored, reduced into [0, q).
            *out = (Q as u32 + shape.eta - stored) % Q as u32;
        }
        polys.push(poly);
    }
    Some(polys)
}

/// Unpacks one `t0` polynomial: 13-bit values stored as `2^12 - t0`.
fn unpack_t0(bytes: &[u8], out: &mut [i32; DEGREE]) {
    for (i, coefficient) in out.iter_mut().enumerate() {
        let stored = (0..13).fold(0_i32, |acc, j| acc | (bit(bytes, i * 13 + j) as i32) << j);
        *coefficient = (1 << (D - 1)) - stored;
    }
}

/// `Power2Round`: `(t1, t0)` with `t = t1 * 2^13 + t0` and `t0` in `(-2^12, 2^12]`.
fn power2round(t: u64) -> (u32, i32) {
    let mut low = (t % (1 << D)) as i32;
    if low > 1 << (D - 1) {
        low -= 1 << D;
    }
    (((t as i64 - i64::from(low)) >> D) as u32, low)
}

/// Appends `SimpleBitPack(t1, 2^10 - 1)`.
fn pack_t1(t1: &Poly, out: &mut Vec<u8>) {
    let start = out.len();
    out.resize(start + T1_POLY_BYTES, 0);
    for (i, value) in t1.iter().enumerate() {
        for j in 0..10 {
            let position = i * 10 + j;
            out[start + position / 8] |= (((value >> j) & 1) as u8) << (position % 8);
        }
    }
}

/// `ExpandA` for one matrix entry, already in the NTT domain (`RejNTTPoly`).
fn expand_a_entry(rho: &[u8], row: usize, column: usize) -> Poly {
    let mut shake = Shake128::default();
    shake.update(rho);
    shake.update(&[column as u8, row as u8]);
    let mut reader = shake.finalize_xof();
    let mut poly = [0_u32; DEGREE];
    let mut filled = 0;
    while filled < DEGREE {
        let mut triple = [0_u8; 3];
        reader.read(&mut triple);
        let candidate =
            u32::from(triple[0]) | u32::from(triple[1]) << 8 | u32::from(triple[2] & 0x7f) << 16;
        if u64::from(candidate) < Q {
            poly[filled] = candidate;
            filled += 1;
        }
    }
    poly
}

/// `zetas[k] = 1753^BitRev8(k) mod q`.
fn zetas() -> [u32; DEGREE] {
    let mut table = [0_u32; DEGREE];
    for (k, zeta) in table.iter_mut().enumerate() {
        let exponent = (k as u8).reverse_bits();
        let mut value = 1_u64;
        for _ in 0..exponent {
            value = value * 1753 % Q;
        }
        *zeta = value as u32;
    }
    table
}

/// Forward NTT (FIPS 204 Algorithm 41).
fn ntt(poly: &mut Poly, zetas: &[u32; DEGREE]) {
    let mut m = 0;
    let mut len = DEGREE / 2;
    while len >= 1 {
        for start in (0..DEGREE).step_by(2 * len) {
            m += 1;
            let zeta = u64::from(zetas[m]);
            for j in start..start + len {
                let t = zeta * u64::from(poly[j + len]) % Q;
                poly[j + len] = ((u64::from(poly[j]) + Q - t) % Q) as u32;
                poly[j] = ((u64::from(poly[j]) + t) % Q) as u32;
            }
        }
        len /= 2;
    }
}

/// Inverse NTT (FIPS 204 Algorithm 42).
fn inverse_ntt(poly: &mut Poly, zetas: &[u32; DEGREE]) {
    let mut m = DEGREE;
    let mut len = 1;
    while len < DEGREE {
        for start in (0..DEGREE).step_by(2 * len) {
            m -= 1;
            let zeta = Q - u64::from(zetas[m]);
            for j in start..start + len {
                let t = u64::from(poly[j]);
                let u = u64::from(poly[j + len]);
                poly[j] = ((t + u) % Q) as u32;
                poly[j + len] = (zeta * ((t + Q - u) % Q) % Q) as u32;
            }
        }
        len *= 2;
    }
    // 256^-1 mod q.
    const INVERSE_DEGREE: u64 = 8_347_681;
    for coefficient in poly.iter_mut() {
        *coefficient = (INVERSE_DEGREE * u64::from(*coefficient) % Q) as u32;
    }
}
