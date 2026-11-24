//! Thin wrappers that call the blocking `erly_anchor` decoders and project
//! their [`AnchorError<_>`] into [`AnchorTokioClientError`].
//!
//! The companion reply shapes are identical for blocking and async; only the
//! error type differs. These wrappers centralise the projection so `client.rs`
//! does not litter `map_err(from_blocking)` on every decoder call.

use std::time::Duration;

use erly_etf::Term;
use erly_symbols::Pid;

use crate::anchor::tokio::error::{AnchorTokioClientError, from_blocking};

/// `std::io::Error` is a placeholder adapter-error type for the blocking
/// decoders: the decoders do not surface adapter errors, we only need the
/// type to satisfy the generic bound on `AnchorError<E>`.
type DummyErr = std::io::Error;

// The decoders below delegate to `crate::anchor::_decoding::*`, which each call
// `check_badrpc` before pattern-matching the success shape. The xtask
// badrpc-discipline gate does cross-crate static analysis only at the
// same-file/transitive-local-helper level, so the delegation across the crate
// boundary is invisible to it; the per-fn `erly-no-badrpc-check` exemption
// keeps the gate honest by surfacing the delegation explicitly.

// erly-no-badrpc-check: delegates to crate::anchor::_decoding::decode_version which calls check_badrpc
pub fn decode_version(reply: Term) -> Result<u32, AnchorTokioClientError> {
    crate::anchor::_decoding::decode_version::<DummyErr>(reply).map_err(from_blocking)
}

// erly-no-badrpc-check: delegates to crate::anchor::_decoding::decode_otp_release which calls check_badrpc
pub fn decode_otp_release(
    reply: Term,
    supported_range: (u32, u32),
) -> Result<u32, AnchorTokioClientError> {
    crate::anchor::_decoding::decode_otp_release::<DummyErr>(reply, supported_range)
        .map_err(from_blocking)
}

// erly-no-badrpc-check: delegates to crate::anchor::_decoding::decode_load_binary which calls check_badrpc
pub fn decode_load_binary(reply: Term) -> Result<(), AnchorTokioClientError> {
    crate::anchor::_decoding::decode_load_binary::<DummyErr>(reply).map_err(from_blocking)
}

// erly-no-badrpc-check: delegates to crate::anchor::_decoding::decode_install_anchor which calls check_badrpc
pub fn decode_install_anchor(reply: Term) -> Result<Pid, AnchorTokioClientError> {
    crate::anchor::_decoding::decode_install_anchor::<DummyErr>(reply).map_err(from_blocking)
}

// erly-no-badrpc-check: delegates to crate::anchor::_decoding::decode_update_anchor which calls check_badrpc
pub fn decode_update_anchor(reply: Term) -> Result<(), AnchorTokioClientError> {
    crate::anchor::_decoding::decode_update_anchor::<DummyErr>(reply).map_err(from_blocking)
}

// erly-no-badrpc-check: delegates to crate::anchor::_decoding::decode_ping_anchor which calls check_badrpc
pub fn decode_ping_anchor(reply: Term) -> Result<(), AnchorTokioClientError> {
    crate::anchor::_decoding::decode_ping_anchor::<DummyErr>(reply).map_err(from_blocking)
}

// erly-no-badrpc-check: delegates to crate::anchor::_decoding::decode_cleanup_anchor which calls check_badrpc
pub fn decode_cleanup_anchor(reply: Term, elapsed: Duration) -> Result<(), AnchorTokioClientError> {
    crate::anchor::_decoding::decode_cleanup_anchor::<DummyErr>(reply, elapsed)
        .map_err(from_blocking)
}

// erly-no-badrpc-check: delegates to crate::anchor::_decoding::decode_dismiss_anchor which calls check_badrpc
pub fn decode_dismiss_anchor(reply: Term) -> Result<(), AnchorTokioClientError> {
    crate::anchor::_decoding::decode_dismiss_anchor::<DummyErr>(reply).map_err(from_blocking)
}
