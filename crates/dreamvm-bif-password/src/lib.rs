//! `dreamvm-bif-password`: native Argon2id/bcrypt/scrypt password hashing.
//!
//! ## What this crate is
//!
//! Native Rust password-hashing primitives for DREAM's no-C-NIF-ABI strategy.
//! Real Phoenix/Elixir auth (`mix phx.gen.auth`) depends on C-NIF-backed
//! password libraries (`:bcrypt_elixir`, `:argon2_elixir`). DREAM has no
//! C-NIF ABI; this crate replaces their computation kernels with pure Rust
//! implementations whose output formats are byte-for-byte identical, so
//! credentials produced by DREAM verify on C BEAM and vice versa.
//!
//! ## Algorithms
//!
//! - **Argon2id** (`argon2` 0.5, RustCrypto): PHC string `$argon2id$v=19$...`
//! - **bcrypt** (`bcrypt` 0.16): `$2b$<cost>$...` standard OpenBSD format
//! - **scrypt** (`scrypt` 0.11, RustCrypto): PHC string `$scrypt$ln=...,r=...,p=...$...`
//!
//! ## Surface
//!
//! Plain `pub` functions. BIF registration (MFA interception in
//! `dreamvm-interp`) is deferred to the follow-up dispatch chunk that pins
//! the community-NIF MFAs empirically against the locked hex packages.
//!
//! ## Layer
//!
//! Layer 6. Same tier as `dreamvm-bif-crypto`. Pure sans-io computation.
//! Depends downward on `dreamvm-term` (4), `dreamvm-error` (5),
//! `dreamvm-bif-traits` (5). No async, no I/O beyond OS entropy for salts.

pub mod argon2id;
pub mod bcrypt;
pub mod scrypt;

pub use argon2id::{Argon2idParams, hash_argon2id, verify_argon2id};
pub use bcrypt::{hash_bcrypt, verify_bcrypt};
pub use scrypt::{ScryptParams, hash_scrypt, verify_scrypt};

/// Errors from password hashing/verification.
///
/// Returned as values; callers map to `Exception` as needed.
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
