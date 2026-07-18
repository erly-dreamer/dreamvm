//! Native leaves for OTP's `crypto` and `public_key` modules.
//!
//! The crate implements hashes, MACs, random generation, symmetric and AEAD
//! ciphers, key derivation, public-key operations, post-quantum algorithms,
//! PEM/DER conversion, certificate helpers, and OS CA certificates. Pure BEAM
//! code in OTP's modules remains part of the implementation; this crate
//! supplies operations normally delegated to OpenSSL NIFs.
//!
//! [`BIF_REGISTRY`] is indexed into a VM-local [`BifTable`] at startup. The
//! default build uses `ring` and RustCrypto crates. The optional `c-openssl`
//! feature adds the exotic algorithms described by ADR 0026 through the safe
//! `openssl` wrapper. This crate forbids unsafe Rust.
//!
//! Error class, option validation order, encoded key and record shapes, and
//! `crypto:supports/*` output are BEAM-visible contracts. Tests compare them
//! with the OTP release pinned by `mise.toml`; an unsupported backend must not
//! be advertised as available.
//!
//! See `docs/crates/dreamvm-bif-crypto.md` for the surface map, known gaps, and
//! verification guide.

mod backend;
mod cacerts;
mod cipher;
mod dispatch;
mod exor;
mod extensions;
mod generate_key;
mod hash;
mod hash_equals;
mod info;
mod mac;
mod mldsa;
mod mlkem;
pub mod ocsp;
mod pbkdf2;
mod pki;
mod pubkey;
mod rand;
mod srp;
mod streaming;
mod supports;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use pki::{decode_otp_certificate, decode_otp_certificate_deep};
