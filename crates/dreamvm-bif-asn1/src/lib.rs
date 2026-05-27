//! `dreamvm-bif-asn1`: DER encode/decode BIFs for `:public_key`.
//!
//! ## What this crate is
//!
//! Provides the BIF surface consumed by OTP's `:public_key` application
//! and the ASN.1 compiler-generated modules. DER (Distinguished Encoding
//! Rules) is used throughout TLS certificate handling, key storage, and
//! the `:ssl` API surface that `dreamvm-bif-ssl` builds on.
//!
//! At v0.4 the target surface is the ASN.1 NIF BIFs that OTP's
//! `asn1rt_nif.so` normally provides: `asn1rt_nif:encode_per/2`,
//! `asn1rt_nif:decode_per/3`, `asn1rt_nif:encode_ber_tlv/2`,
//! `asn1rt_nif:decode_ber_tlv/2`. Backed by a pure-Rust DER/BER
//! implementation (no OpenSSL dependency).
//!
//! Depends on `Repr::BigInt` (v0.4 P2): certificate serial numbers and
//! RSA key components are arbitrary-precision integers.
//!
//! ## Status (v0.4)
//!
//! Stub. Implementation lands in chunk B3, after P2 (`Repr::BigInt`)
//! is available. This crate exists to register the workspace member
//! and layer assignment ahead of the implementation burst.
//!
//! ## Layer
//!
//! Layer 6. Depends on `dreamvm-term` (layer 4), `dreamvm-error`
//! (layer 5), `dreamvm-bif-traits` (layer 5). Does not depend on
//! `dreamvm-interp` or anything above layer 6.
//!
//! ## Runtime stance
//!
//! Sans-io. Pure data conversion; no I/O, no async. Per ADR 0002.

#[doc(hidden)]
pub fn stub_marker() {}
