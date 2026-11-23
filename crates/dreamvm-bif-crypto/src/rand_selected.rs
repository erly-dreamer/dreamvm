//! Pure random helpers behind OTP's `crypto.beam` wrappers.

use std::sync::OnceLock;

use num_bigint::BigUint;
use num_traits::Zero;
use ring::rand::{SecureRandom, SystemRandom};

pub(crate) fn system_random() -> &'static SystemRandom {
    static RNG: OnceLock<SystemRandom> = OnceLock::new();
    RNG.get_or_init(SystemRandom::new)
}

pub(crate) fn fill_random_bytes(dst: &mut [u8]) -> Result<(), ()> {
    if dreamvm_core_heap::clock::try_fill_deterministic_entropy(dst) {
        return Ok(());
    }
    system_random().fill(dst).map_err(|_| ())
}

/// Sample an integer below a positive bound. The callers select the
/// OTP-specific terminal on allocation or entropy failure.
pub(crate) fn rand_below(bound: &BigUint) -> Option<BigUint> {
    if bound.is_zero() {
        return None;
    }
    let byte_len = usize::try_from(bound.bits().div_ceil(8)).ok()?;
    let extra_bits = byte_len
        .checked_mul(8)?
        .checked_sub(bound.bits() as usize)?;
    let mask = 0xff_u8 >> extra_bits;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(byte_len).ok()?;
    bytes.resize(byte_len, 0);
    loop {
        fill_random_bytes(&mut bytes).ok()?;
        bytes[0] &= mask;
        let candidate = BigUint::from_bytes_be(&bytes);
        if candidate < *bound {
            return Some(candidate);
        }
    }
}

pub(crate) fn bn_bytes(value: &BigUint) -> Vec<u8> {
    if value.is_zero() {
        Vec::new()
    } else {
        value.to_bytes_be()
    }
}

/// OTP `bn.c:get_bn_from_mpint` checks a signed 32-bit length but imports
/// the payload with `BN_bin2bn`, without a sign interpretation.
pub(crate) fn unsigned_mpint(bytes: &[u8]) -> Option<BigUint> {
    if bytes.len() < 4 || bytes.len() > i32::MAX as usize - 4 {
        return None;
    }
    let length = i32::from_be_bytes(bytes[..4].try_into().ok()?);
    if length < 0 || length as usize != bytes.len() - 4 {
        return None;
    }
    Some(BigUint::from_bytes_be(&bytes[4..]))
}
