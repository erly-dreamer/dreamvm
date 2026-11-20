//! The private `crypto:hash_equals_nif/2` binary comparison helper.
//!
//! OTP's public `hash_equals/2` stays in `crypto.beam` and delegates to its
//! NIF stub. The C implementation inspects two binaries, rejects unequal
//! lengths with `badarg`, then compares every byte with `CRYPTO_memcmp`.

use std::sync::atomic::{Ordering, compiler_fence};

pub(crate) fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    debug_assert_eq!(left.len(), right.len());
    let mut difference = 0_u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    compiler_fence(Ordering::SeqCst);
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::constant_time_eq;

    #[test]
    fn comparison_reads_full_equal_length() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"xbc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
    }
}
