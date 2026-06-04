//! Thin wrappers that call the blocking `erly_anchor` decoders and project
//! their [`AnchorError<_>`] into [`AnchorTokioClientError`].
//!
//! The companion reply shapes are identical for blocking and async; only the
//! error type differs. These wrappers centralise the projection so `client.rs`
//! does not litter `map_err(from_blocking)` on every decoder call.

use std::time::Duration;

use erly_etf::Term;
use erly_symbols::Pid;

use crate::error::{AnchorTokioClientError, from_blocking};

/// `std::io::Error` is a placeholder adapter-error type for the blocking
/// decoders -- the decoders do not surface adapter errors; we only need the
/// type to satisfy the generic bound on `AnchorError<E>`.
type DummyErr = std::io::Error;

pub fn decode_version(reply: Term) -> Result<u32, AnchorTokioClientError> {
    erly_anchor::_decoding::decode_version::<DummyErr>(reply).map_err(from_blocking)
}

pub fn decode_otp_release(
    reply: Term,
    supported_range: (u32, u32),
) -> Result<u32, AnchorTokioClientError> {
    erly_anchor::_decoding::decode_otp_release::<DummyErr>(reply, supported_range)
        .map_err(from_blocking)
}

pub fn decode_load_binary(reply: Term) -> Result<(), AnchorTokioClientError> {
    erly_anchor::_decoding::decode_load_binary::<DummyErr>(reply).map_err(from_blocking)
}

pub fn decode_install_anchor(reply: Term) -> Result<Pid, AnchorTokioClientError> {
    erly_anchor::_decoding::decode_install_anchor::<DummyErr>(reply).map_err(from_blocking)
}

pub fn decode_update_anchor(reply: Term) -> Result<(), AnchorTokioClientError> {
    erly_anchor::_decoding::decode_update_anchor::<DummyErr>(reply).map_err(from_blocking)
}

pub fn decode_ping_anchor(reply: Term) -> Result<(), AnchorTokioClientError> {
    erly_anchor::_decoding::decode_ping_anchor::<DummyErr>(reply).map_err(from_blocking)
}

pub fn decode_cleanup_anchor(reply: Term, elapsed: Duration) -> Result<(), AnchorTokioClientError> {
    erly_anchor::_decoding::decode_cleanup_anchor::<DummyErr>(reply, elapsed).map_err(from_blocking)
}

pub fn decode_dismiss_anchor(reply: Term) -> Result<(), AnchorTokioClientError> {
    erly_anchor::_decoding::decode_dismiss_anchor::<DummyErr>(reply).map_err(from_blocking)
}
