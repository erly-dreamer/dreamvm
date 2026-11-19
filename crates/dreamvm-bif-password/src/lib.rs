//! Hash and verify passwords with Argon2id, bcrypt, and scrypt in pure Rust,
//! and run the standard `:bcrypt_elixir` and `:argon2_elixir` packages on
//! DREAM without a C NIF.
//!
//! DREAM has no C-NIF ABI. Real Phoenix auth (`mix phx.gen.auth`) depends on
//! `:bcrypt_elixir` and `:argon2_elixir`, each a thin Elixir wrapper over a C
//! NIF kernel. This crate provides pure-Rust implementations of those kernels
//! whose output formats are byte-for-byte identical, so credentials produced
//! by DREAM verify on a C BEAM node and vice versa.
//!
//! ## Quick start
//!
//! The direct hashing functions are plain synchronous Rust and need no VM:
//!
//! ```
//! use dreamvm_bif_password::{hash_bcrypt, verify_bcrypt};
//!
//! let hash = hash_bcrypt(b"hunter2", 4)?;
//! assert!(hash.starts_with("$2b$04$"));
//! assert!(verify_bcrypt(b"hunter2", &hash)?);
//! assert!(!verify_bcrypt(b"wrong", &hash)?);
//! # Ok::<(), dreamvm_bif_password::PasswordError>(())
//! ```
//!
//! ## Background: password hashing on the BEAM
//!
//! Erlang and Elixir web apps hash passwords through community libraries that
//! wrap a C NIF. A NIF (natively implemented function) is a native function
//! registered with the BEAM and called directly from Erlang or Elixir code.
//! DREAM loads each library's Elixir wrapper normally and replaces only the C
//! kernel by intercepting the wrapper's NIF-stub module/function/arity at
//! interpreter dispatch time. The pure-Elixir option handling, salt
//! generation, and Comeonin integration stay with the upstream package.
//!
//! ## Main entry points
//!
//! - [`hash_argon2id`] / [`verify_argon2id`]: Argon2id in PHC string format.
//! - [`hash_bcrypt`] / [`verify_bcrypt`]: bcrypt in `$2b$` format.
//! - [`hash_scrypt`] / [`verify_scrypt`]: scrypt in PHC string format.
//! - [`PasswordError`]: error type returned by the direct functions.
//! - [`nif`]: lexical BIF providers for the intercepted
//!   `Elixir.Bcrypt.Base` and `Elixir.Argon2.Base` kernels.
//!
//! ## Related crates
//!
//! - `dreamvm-bif-erlang`: sibling lexical BIF providers.
//! - `dreamvm-bif-crypto`: sibling BIF crate for the `:crypto` NIF kernels.
//!
//! ## Runtime stance
//!
//! The direct hashing functions are plain synchronous Rust with no I/O beyond
//! OS entropy for salt generation; callers choose their own threading policy.
//! The package-facing BIFs ([`nif`]) run expensive hash and verify calls as
//! blocking native traps so they do not occupy a BEAM scheduler, while
//! formatting-only calls stay synchronous. Verification uses constant-time
//! comparison from the underlying crates.
//!
//! scrypt is a Rust API only; DREAM does not provide a BEAM NIF-stub contract
//! for it. PBKDF2 is not part of this crate; `:pbkdf2_elixir` is pure Elixir
//! over `:crypto` and belongs to `dreamvm-bif-crypto`.

pub mod argon2id;
pub mod bcrypt;
#[doc(hidden)]
pub mod core_bifs;
pub mod nif;
pub mod scrypt;

#[doc(hidden)]
pub use core_bifs::core_bif_link_anchor;

pub use argon2id::{Argon2idParams, hash_argon2id, verify_argon2id};
pub use bcrypt::{hash_bcrypt, verify_bcrypt};
pub use scrypt::{ScryptParams, hash_scrypt, verify_scrypt};

/// Retain selected password NIF providers in the final binary.
#[doc(hidden)]
#[must_use]
pub fn selected_stateless_bif_link_anchor() -> usize {
    let providers = [
        nif::bif_bcrypt_gensalt_nif_3_shim as *const (),
        nif::bif_bcrypt_hash_nif_2_shim as *const (),
        nif::bif_bcrypt_checkpass_nif_2_shim as *const (),
        nif::bif_argon2_hash_nif_10_shim as *const (),
        nif::bif_argon2_verify_nif_3_shim as *const (),
        nif::bif_argon2_error_nif_1_shim as *const (),
        nif::bif_argon2_encodedlen_nif_6_shim as *const (),
    ];
    core::hint::black_box(providers).len()
}

/// Fail with `HashFailed` unless `bytes` of working memory can be reserved.
///
/// The argon2 and scrypt crates allocate their work buffers infallibly, so an
/// unreservable cost parameter would abort the whole process instead of
/// returning an error. The reservation is released immediately; it only
/// proves the allocator can satisfy the request.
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

impl std::error::Error for PasswordError {}
