//! `dreamvm-bif-asn1`: BER/DER TLV encode/decode BIFs for `:public_key`.
//!
//! ## What this crate is
//!
//! Provides the three BIF entry points that OTP's `asn1rt_nif.so` NIF
//! normally supplies:
//!
//! - `asn1rt_nif:encode_per_complete/1` -- pack a PER bit-stream binary.
//! - `asn1rt_nif:decode_ber_tlv/1` -- decode one BER TLV from a binary.
//! - `asn1rt_nif:encode_ber_tlv/1` -- encode a TLV tree to a binary.
//!
//! These three functions cover the BIF surface exercised by OTP's `:public_key`
//! application for X.509 certificate parsing and `:ssl` certificate validation.
//!
//! ## Backing-crate choice: hand-rolled
//!
//! The OTP NIF output format is highly specific: tags are encoded as unsigned
//! integers with class bits shifted into the upper 18 bits, values are either
//! raw binaries (primitive) or Erlang lists of nested TLV tuples (constructed).
//! Mapping from any existing Rust ASN.1 library back to that exact term shape
//! would cost more code than implementing the codec directly from the OTP C
//! source (`asn1_erl_nif.c`). The implementation is transcribed directly from
//! the C NIF, line-cited throughout. No external ASN.1 dependency is pulled.
//!
//! `asn1-rs` 0.7.1 is available in the cargo registry but would require a
//! non-trivial shim layer; `rasn` is not in the registry. Neither is justified
//! for the narrow TLV-tree BIF surface. If a future chunk needs schema-driven
//! decoding, the choice can be revisited then.
//!
//! ## Layer
//!
//! Layer 6. Depends on `dreamvm-term` (layer 4), `dreamvm-error` (layer 5),
//! `dreamvm-bif-traits` (layer 5), `dreamvm-bif-macro` (layer 5).
//! Does not depend on `dreamvm-interp`; the dependency flows the other way.
//! Sans-io: pure data conversion, no I/O, no async. Per ADR 0002.
//!
//! ## OTP citations
//!
//! All codec logic is cited against
//! `lib/asn1/c_src/asn1_erl_nif.c` (OTP 29.0.1).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod ber;
mod dispatch;
mod iolist;
mod per;

pub use dispatch::{BIF_REGISTRY, BifEntry, BifFn, BifTable};
