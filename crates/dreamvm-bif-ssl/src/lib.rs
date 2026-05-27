//! `dreamvm-bif-ssl`: rustls-backed `:ssl` API surface.
//!
//! ## What this crate is
//!
//! Provides the BIF surface consumed by OTP's `:ssl` application and
//! the `ssl_nif.so` native driver. Backed by `rustls` (no OpenSSL
//! dependency) for TLS 1.2 and TLS 1.3.
//!
//! The v0.4 target is the subset of `:ssl` needed by Phoenix's HTTPS
//! transport and its WebSocket upgrade path. Certificate validation and
//! client-side handshake are the primary requirements.
//!
//! Depends on `dreamvm-bif-asn1` (B3) for DER certificate parsing and
//! on `dreamvm-bif-inet` (A6) for the underlying TCP socket BIFs.
//!
//! ## Status (v0.4)
//!
//! Stub. Implementation lands in chunk C2, after B3 and A6. This crate
//! exists to register the workspace member and layer assignment ahead of
//! the implementation burst.
//!
//! ## Layer
//!
//! Layer 7. Depends on `dreamvm-bif-traits` (layer 5), `dreamvm-error`
//! (layer 5), `dreamvm-term` (layer 4), and will depend on
//! `dreamvm-bif-asn1` (layer 6) and `dreamvm-bif-inet` (layer 6) when
//! C2 lands. Layer 7 is correct: this crate sits above the pure-BIF
//! layer (6) because it composes two layer-6 BIF crates.
//!
//! ## Runtime stance
//!
//! I/O-bearing. TLS is inherently async. Per ADR 0002, the BIF surface
//! is sans-io but the backing handshake implementation uses async I/O
//! via the inet layer.

#[doc(hidden)]
pub fn stub_marker() {}
