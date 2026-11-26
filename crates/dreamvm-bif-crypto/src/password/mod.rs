//! Native Argon2id, bcrypt, and scrypt password hashing for DREAM.

#![forbid(unsafe_code)]

pub mod argon2id;
pub mod bcrypt;
#[doc(hidden)]
pub mod core_bifs;
#[doc(hidden)]
pub mod nif;
pub mod scrypt;

#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;

pub use argon2id::{Argon2idParams, hash_argon2id, verify_argon2id};
pub use bcrypt::{hash_bcrypt, verify_bcrypt};
pub use scrypt::{ScryptParams, hash_scrypt, verify_scrypt};

use password_hash::{
    Salt, SaltString,
    rand_core::{OsRng, RngCore},
};

/// Generates a random PHC salt via fallible OS entropy, returning
/// `PasswordError::HashFailed` instead of panicking if entropy acquisition fails.
pub(crate) fn generate_salt() -> Result<SaltString, PasswordError> {
    generate_salt_with(&mut OsRng)
}

fn generate_salt_with<R: RngCore>(rng: &mut R) -> Result<SaltString, PasswordError> {
    let mut bytes = [0u8; Salt::RECOMMENDED_LENGTH];
    rng.try_fill_bytes(&mut bytes)
        .map_err(|e| PasswordError::HashFailed(format!("os entropy: {e}")))?;
    SaltString::encode_b64(&bytes)
        .map_err(|e| PasswordError::HashFailed(format!("salt encode: {e}")))
}

/// Fail with `HashFailed` unless `bytes` of working memory can be reserved.
pub(crate) fn ensure_reservable(bytes: Option<usize>) -> Result<(), PasswordError> {
    let mut probe: Vec<u8> = Vec::new();
    match bytes {
        Some(bytes) if probe.try_reserve_exact(bytes).is_ok() => Ok(()),
        _ => Err(PasswordError::HashFailed(
            "memory cost cannot be allocated".to_owned(),
        )),
    }
}

/// Errors from password hashing/verification.
#[derive(Debug, PartialEq, Eq)]
pub enum PasswordError {
    /// The hash string is not valid for this algorithm.
    InvalidHash(String),
    /// Parameters are out of range for this algorithm.
    InvalidParams(String),
    /// An error occurred during hash computation.
    HashFailed(String),
}

impl std::fmt::Display for PasswordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PasswordError::InvalidHash(msg) => write!(f, "invalid hash: {msg}"),
            PasswordError::InvalidParams(msg) => write!(f, "invalid params: {msg}"),
            PasswordError::HashFailed(msg) => write!(f, "hash failed: {msg}"),
        }
    }
}

impl std::error::Error for PasswordError {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::num::NonZeroU32;

    struct FailingRng;

    impl RngCore for FailingRng {
        fn next_u32(&mut self) -> u32 {
            unreachable!("fallible salt generation must not call next_u32")
        }

        fn next_u64(&mut self) -> u64 {
            unreachable!("fallible salt generation must not call next_u64")
        }

        fn fill_bytes(&mut self, _dest: &mut [u8]) {
            panic!("fallible salt generation must not call panicking fill_bytes")
        }

        fn try_fill_bytes(
            &mut self,
            _dest: &mut [u8],
        ) -> Result<(), password_hash::rand_core::Error> {
            Err(password_hash::rand_core::Error::from(
                NonZeroU32::new(1).expect("non-zero"),
            ))
        }
    }

    #[test]
    fn generate_salt_maps_entropy_error_to_hash_failed() {
        assert!(matches!(
            generate_salt_with(&mut FailingRng),
            Err(PasswordError::HashFailed(_))
        ));
    }
}
