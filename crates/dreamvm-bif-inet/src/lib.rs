//! `dreamvm-bif-inet`: `gen_tcp`, `inet`, and `socket` BIFs for HTTP/HTTPS transport.
//!
//! ## What this crate is
//!
//! Provides the TCP listener and socket BIFs that OTP's `:gen_tcp`,
//! `:inet`, and `:socket` modules expose to BEAM programs. At v0.4 the
//! target surface is the subset needed for inbound HTTP/HTTPS connections
//! as exercised by Phoenix's HTTP transport.
//!
//! The layer-7-callable-from-layer-6 erly consumption shape (whether to
//! consume an erly host-tier-1 crate or `tokio::net` directly) is an
//! open question resolved at chunk A6 build time. See plan.md Open
//! questions. If no fitting erly crate exists, the decision lands in
//! erly first per the "Working on erly directly" pattern.
//!
//! ## Status (v0.4)
//!
//! Stub. Implementation lands in chunk A6. This crate exists to register
//! the workspace member and layer assignment ahead of the implementation
//! burst.
//!
//! ## Layer
//!
//! Layer 6 (initial assignment; may adjust to 7 at A6 if the tokio
//! runtime dependency is direct rather than via an erly adapter). Depends
//! on `dreamvm-term` (layer 4), `dreamvm-error` (layer 5),
//! `dreamvm-bif-traits` (layer 5).
//!
//! ## Runtime stance
//!
//! I/O-bearing. TCP sockets are inherently async. Per ADR 0002, the
//! BIF surface is sans-io (terms in, terms out) but the backing
//! implementation requires async I/O via tokio or an erly adapter.

#[doc(hidden)]
pub fn stub_marker() {}
