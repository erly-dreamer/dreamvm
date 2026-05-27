//! `dreamvm-bif-pg`: client-side `pg` group membership BIFs.
//!
//! ## What this crate is
//!
//! Provides the BIF surface for OTP's `:pg` (process groups) module,
//! consuming `erly-pg-tokio` for the pg protocol. At v0.4 the scope is
//! client-side membership only: DREAM joins and leaves pg groups hosted
//! on a C BEAM peer (not DREAM hosting pg groups for others, which
//! defers to v0.5 visible-node distribution).
//!
//! The open question in plan.md: confirm during C3 buildout that
//! client-only-against-C-BEAM-host is the correct v0.4 scope.
//!
//! ## Status (v0.4)
//!
//! Stub. Implementation lands in chunk C3. This crate exists to register
//! the workspace member and layer assignment ahead of the implementation
//! burst.
//!
//! ## Layer
//!
//! Layer 8. Depends on distribution-layer crates (layer 8) and
//! foundation BIF crates (layers 4-5). Sits at layer 8 because it
//! requires the distribution infrastructure to reach a C BEAM pg host.
//!
//! ## Runtime stance
//!
//! Async. pg membership events arrive via the distribution channel.
//! Per ADR 0002, the BIF surface is sans-io but the backing membership
//! protocol is async.

#[doc(hidden)]
pub fn stub_marker() {}
