//! `dreamvm-bif-crypto`: `crypto:*` BIFs -- hash, HMAC, streaming hash, CSPRNG.
//!
//! ## What this crate is
//!
//! Implements a curated subset of Erlang's `crypto` module. At v0.4 A2, five
//! BIF groups ship:
//!
//! - `crypto:hash/2` -- one-shot hash over a binary using a named algorithm.
//!   Algorithms at v0.4: `sha` (SHA-1; the atom `sha1` is rejected like OTP),
//!   `sha224`, `sha256`, `sha384`, `sha512`,
//!   `sha512_224`, `sha512_256`, `sha3_224`, `sha3_256`, `sha3_384`, `sha3_512`,
//!   `ripemd160`, `sm3`, `md5`.
//!   Uses `ring` (SHA-1/256/512), `sha2` (SHA-2 family), `sha3` (SHA-3 family),
//!   `ripemd` (RIPEMD-160), `sm3` (SM3), `md-5` (MD5).
//!
//! - `crypto:hash_xof/3` -- extendable-output function hash.
//!   Algorithms: `shake128`, `shake256` (variable output length). Uses `sha3` crate.
//!   OTP source: `lib/crypto/src/crypto.erl:hash_xof/3`.
//!
//! - `crypto:mac/4` -- HMAC authentication code.
//!   `crypto:mac(hmac, HashAlgo, Key, Data)`. Backed by `hmac` + RustCrypto digest crates.
//!   OTP source: `lib/crypto/src/crypto.erl:mac/4`.
//!
//! - `crypto:hash_init/1`, `crypto:hash_update/2`, `crypto:hash_final/1` -- streaming hash.
//!   State is an opaque `Repr::Resource(ResourceRef)` wrapping `HashStateResource`.
//!   Copy-on-update semantics via `HashStateInner::clone`.
//!   OTP source: `lib/crypto/src/crypto.erl:hash_init/1`, `hash_update/2`, `hash_final/1`.
//!
//! - `crypto:strong_rand_bytes/1` -- fills N bytes via `ring::rand::SystemRandom`.
//!
//! - `crypto:exor/2` -- pairwise XOR of two equal-length binaries. Used by
//!   WebSocket mask handling and general crypto utilities.
//!   OTP source: `lib/crypto/c_src/math.c:do_exor`.
//!
//! - `crypto:hash_equals/2` -- constant-time comparison of two equal-length
//!   binaries (OTP 25+). Used by `Plug.Crypto` / `Phoenix.Token` to verify a
//!   recomputed MAC against a user-supplied token without a timing oracle.
//!   OTP source: `lib/crypto/c_src/hash_equals.c:hash_equals_nif`.
//!
//! ## OTP citations
//!
//! - `crypto:hash/2`: `lib/crypto/src/crypto.erl:hash/2`, C NIF `lib/crypto/c_src/hash.c`.
//! - `crypto:hash_xof/3`: `lib/crypto/src/crypto.erl:hash_xof/3`, C NIF `lib/crypto/c_src/hash.c`.
//! - `crypto:mac/4`: `lib/crypto/src/crypto.erl:mac/4`, C NIF `lib/crypto/c_src/mac.c`.
//! - `crypto:hash_init/1`: `lib/crypto/src/crypto.erl:hash_init/1`, C NIF `lib/crypto/c_src/hash.c`.
//! - `crypto:strong_rand_bytes/1`: `lib/crypto/src/crypto.erl:strong_rand_bytes/1`,
//!   C NIF `lib/crypto/c_src/rand.c:strong_rand_bytes_nif`.
//!
//! ## Layer
//!
//! Layer 6. Depends on `dreamvm-bif-traits` (layer 5), `dreamvm-resources` (layer 5),
//! `dreamvm-term` (layer 4), `dreamvm-error` (layer 5). No async, no I/O beyond
//! `ring::rand::SystemRandom`. Per ADR 0002.

mod backend;
mod cacerts;
mod cipher;
mod dispatch;
mod exor;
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
mod streaming;
mod supports;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
pub use pki::{decode_otp_certificate, decode_otp_certificate_deep};
