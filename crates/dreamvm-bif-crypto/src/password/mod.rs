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
