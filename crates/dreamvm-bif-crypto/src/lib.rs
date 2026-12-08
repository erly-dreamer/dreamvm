//! **Internal DREAM runtime crate for cryptography and Zstandard compression.**<br>
//! For the public Rust SDK, use [`dreamvm`](https://docs.rs/dreamvm) (`dreamvm = "0.1"`).
//!
//! OTP's `crypto` and `public_key` modules call native functions here for
//! hashing, encryption, key generation, and signatures. For example,
//! `crypto:hash(sha256, Data)` uses the native hash implementation, while
//! certificate decoding stays in Erlang. The available algorithms depend
//! on the [enabled backends](#runtime-stance-and-features).
//!
//! ## Runtime stance and features
//!
//! The default `crypto`, `password`, and `zstd` features enable cryptographic
//! operations, password hashing, and Zstandard compression. The `password`
//! module supports hashing and verifying passwords with Argon2id, bcrypt,
//! and scrypt. The `zstd` module links the Zstandard C library.
//!
//! The optional `c-openssl` feature adds OpenSSL implementations for algorithms
//! such as Ed448. [`C_OPENSSL_ENABLED`] reports whether the backend was built,
//! and Erlang callers can query `crypto:supports/0` for available algorithms.

#[cfg(feature = "crypto")]
mod backend;
#[cfg(feature = "crypto")]
mod cipher_selected;
#[cfg(feature = "crypto")]
#[doc(hidden)]
pub mod core_bifs;
#[cfg(feature = "crypto")]
mod generate_key;
#[cfg(feature = "crypto")]
mod hash_equals;
#[cfg(feature = "crypto")]
mod info;
#[cfg(feature = "crypto")]
mod mac;
#[cfg(feature = "crypto")]
mod mldsa;
#[cfg(feature = "crypto")]
mod mlkem;
#[cfg(feature = "crypto")]
mod pbkdf2;
#[cfg(feature = "crypto")]
mod pkey_selected;
#[cfg(feature = "crypto")]
mod rand_selected;
#[cfg(feature = "crypto")]
mod rsa_crypt_selected;
#[cfg(feature = "crypto")]
mod streaming;
#[cfg(feature = "crypto")]
mod supports;

#[cfg(feature = "password")]
pub mod password;
#[cfg(feature = "zstd")]
pub mod zstd;

#[cfg(feature = "password")]
pub use password::{
    Argon2idParams, PasswordError, ScryptParams, hash_argon2id, hash_bcrypt, hash_scrypt,
    verify_argon2id, verify_bcrypt, verify_scrypt,
};

/// Whether the optional OpenSSL 3.x C backend (`c-openssl`) is enabled in this build.
pub const C_OPENSSL_ENABLED: bool = cfg!(feature = "c-openssl");

/// Link anchor retaining all enabled `dreamvm-bif-crypto` `CoreBifRegistration`s.
#[doc(hidden)]
#[must_use]
pub fn core_bif_link_anchor() -> usize {
    #[allow(unused_mut)]
    let mut total = 0usize;
    #[cfg(feature = "crypto")]
    {
        total += core_bifs::core_bif_link_anchor();
    }
    #[cfg(feature = "password")]
    {
        total += password::core_bif_link_anchor();
    }
    #[cfg(feature = "zstd")]
    {
        total += zstd::core_bif_link_anchor();
    }
    total
}
