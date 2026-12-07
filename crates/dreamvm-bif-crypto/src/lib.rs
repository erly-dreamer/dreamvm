//! Native implementations of OTP's `crypto` and `public_key` built-in
//! functions.
//!
//! Supply the native leaves behind OTP's `crypto` and `public_key` modules:
//! hash functions and MACs, random generation, symmetric and AEAD ciphers, key
//! derivation, and public-key and post-quantum operations. The pure Erlang
//! halves of OTP's `crypto` and `public_key` modules remain part of the
//! implementation, including all DER and certificate decoding; this crate
//! fills the native role those modules normally delegate to OpenSSL NIFs.
//!
//! For example, loaded OTP code can call the ordinary BEAM wrapper:
//!
//! ```erlang
//! crypto:hash(sha256, <<"hello">>).
//! ```
//!
//! DREAM dispatches the wrapper's native leaves through the VM's lexical BIF
//! inventory and builds returned terms in the calling process.
//!
//! ## Background: the crypto BIFs and the backend split
//!
//! On OTP, `crypto` is a NIF application backed by OpenSSL. Erlang, Elixir,
//! and Gleam code calls `crypto:hash(sha, Data)`, `crypto:strong_rand_bytes/1`,
//! `public_key:der_decode/2`, and so on. OTP BEAM wrappers call native NIF
//! leaves for the work they cannot perform themselves. This crate supplies
//! those leaves for a DREAM VM so BEAM code can keep the OTP wrapper behavior.
//!
//! The default build is pure safe Rust, backed by `ring` and the RustCrypto
//! family. The optional `c-openssl` Cargo feature adds an OpenSSL backend for
//! the algorithms that have no mature pure-Rust implementation: Ed448, the
//! brainpool and binary elliptic-curve families, DSS/DSA, and RSA X9.31.
//! See [Runtime stance and features](#runtime-stance-and-features).
//!
//! ## Main entry points
//!
//! - The lexical BIF inventory supplies OTP's private `crypto:*` native leaves
//!   to the VM when it loads `crypto.beam`.
//!
//! ## Related crates
//!
//! `dreamvm-bif-stdlib` holds the `erlang:*` and stdlib BIF family and follows the same
//! registry and dispatch shape. The host runtime (`dreamvm-host-runtime`) and the
//! public SDK facade (`dreamvm`) consume the active BIF inventory at startup.
//! Loaded OTP `ssl.beam` calls the `crypto.beam` and
//! `public_key.beam` wrappers that reach these native leaves.
//!
//! ## Runtime stance and features
//!
//! Most bounded work here is synchronous CPU computation charged through
//! reduction costs. A PBKDF2 request over OTP's direct threshold (more than
//! 100 iterations or 64 bytes of output, which OTP hands to a dirty CPU
//! scheduler in `pbkdf2_hmac.c`) runs in reduction-budgeted slices on the
//! calling process's own turns and publishes the key when the last slice ends,
//! as does one whose password and salt together exceed 16 KiB, whose hashing is
//! billed by the bytes it covers; the output of both sliced jobs is reserved,
//! and charged to the isolate, before any work and handed to the heap without a
//! copy; an XOF read of more than 64 KiB (`hash_final_xof_nif`, which OTP generates
//! in the call) is sliced the same way, billed for the bytes each slice makes.
//! RSA key generation (`rsa_generate_key_nif`) and the four Zstandard
//! dictionary load and preparation leaves are dirty CPU jobs in OTP and here:
//! each checks its arguments and takes owned copies of its inputs on the
//! calling process's turn, runs on the dirty CPU pool, and builds its result
//! on the caller's turn. A VM that does not schedule in real time runs the job
//! in the call. OTP keeps modular
//! exponentiation, RSA encrypt/decrypt, ordinary signing, verification, and
//! every ML-KEM/ML-DSA operation direct; DREAM does the same. ML-DSA is not
//! OTP's heavy signing case: that separate entry is selected only for
//! SLH-DSA. OTP also moves large cipher updates to a dirty scheduler; this
//! crate slices them instead, so an update over a size threshold runs in
//! reduction-budgeted slices that yield between chunks and publish the output
//! only when the last slice completes. The crate owns no async runtime of its
//! own.
//!
//! The crate denies unsafe Rust (`unsafe_code = "deny"`); its one exception
//! is the Zstandard frame-header call in `zstd/backend.rs`, which crosses the
//! `zstd-sys` FFI boundary. The default build's `zstd` module compiles and
//! links that C library, so the default build does need a C toolchain. The
//! crypto, public-key, and password algorithms link no C and need no OpenSSL:
//! every algorithm they advertise is backed by `ring` or a RustCrypto crate.
//! The optional `c-openssl` feature turns on an additive
//! OpenSSL backend for the exotic tail named above. It is purely additive:
//! default builds keep their pure-Rust behaviour, and feature builds only fill
//! sites that return `notsup` in the default build. Algorithms with no backend
//! in the current build return `notsup` and are omitted from
//! `crypto:supports/0,1`, so the capability surface never advertises an
//! algorithm it cannot execute.
//! `crypto:hash_info/1` and `crypto:cipher_info/1` cover that same advertised
//! hash and cipher inventory. Their fixed map shapes and values match the
//! pinned OTP build in both the default and `c-openssl` feature shapes; the
//! optional backend does not widen these two metadata categories.
//!
//! Error class, argument validation order, encoded key and record shapes, and
//! `crypto:supports/*` output are BEAM-visible contracts preserved against the
//! pinned OTP release.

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
