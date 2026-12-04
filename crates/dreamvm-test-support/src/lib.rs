//! Internal workspace test fixtures, private EPMD guard (the `epmd` feature),
//! and OTP node harness (the `otp-harness` feature).
//!
//! Test-only (`publish = false`); depend on this crate only in
//! `[dev-dependencies]` (or workspace-internal `xtask`).

#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

pub mod fixtures;

#[cfg(feature = "epmd")]
pub mod epmd;

#[cfg(feature = "otp-harness")]
pub mod otp_harness;
