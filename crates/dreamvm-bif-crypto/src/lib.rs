//! `dreamvm-bif-crypto`: `crypto:hash/2` and `crypto:strong_rand_bytes/1` BIFs.
//!
//! ## What this crate is
//!
//! Implements a curated subset of Erlang's `crypto` module. At v0.3, two BIFs
//! ship:
//!
//! - `crypto:hash/2` -- one-shot hash over a binary using a named algorithm.
//!   Algorithms: `sha` (canonical OTP SHA-1 atom), `sha256`, `sha512`,
//!   `sha1` (alias for `sha`), `md5`, `sha3_256`, `sha3_512`.
//!   `blake2b` returns `notsup` (deferred to v0.3+/v0.4 algorithm sweep).
//!   Uses `ring::digest` for SHA-family; `tiny-keccak` for SHA-3; `md-5` for MD5.
//!
//! - `crypto:strong_rand_bytes/1` -- fills N bytes via `ring::rand::SystemRandom`.
//!
//! ## Streaming hash (deferred)
//!
//! `crypto:hash_init/1`, `hash_update/2`, `hash_final/1` are deferred. Engineering
//! reason: streaming state requires a `Repr::Resource(ResourceRef)` variant added to
//! `dreamvm-term::Repr`. That addition forces match-arm updates across every crate
//! that pattern-matches on `Repr` (interp, sched, bif-erlang, bif-lists, bif-maps,
//! bif-jiffy, persistent-term, code-server, etc.). With v0.3's high in-flight chunk
//! count this is a coordination hazard. The streaming variant lands in a v0.3+
//! sub-chunk or at v0.4 when the Term refactor cycle is open.
//!
//! ## OTP citations
//!
//! - `crypto:hash/2`: OTP `lib/crypto/src/crypto.erl:hash/2`, C NIF in
//!   `lib/crypto/c_src/crypto.c:crypto_one_time_hash`.
//! - `crypto:strong_rand_bytes/1`: OTP `lib/crypto/src/crypto.erl:strong_rand_bytes/1`,
//!   C NIF in `lib/crypto/c_src/rand.c:strong_rand_bytes_nif`.
//!
//! ## Layer
//!
//! Layer 6. Depends on `dreamvm-bif-traits` (layer 5), `dreamvm-term` (layer 4),
//! `dreamvm-error` (layer 5). No async, no I/O beyond `ring::rand::SystemRandom`.
//! Per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod dispatch;
mod hash;
mod rand;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
