//! Control-plane adapter trait.
//!
//! Abstracts over `rizer_erldist_blocking::DistConnection` so the
//! `ProcessInfoLive` lifecycle can be exercised in unit tests with a
//! mock that records sent envelopes.

use std::time::Duration;

use rizer_erldist_blocking::{DistBlockingError, DistConnection, DistEvent, DistMessage};

/// A blocking control-plane adapter.
///
/// Implemented for [`DistConnection`] (production) and a test-only
/// recording mock (in `tests/`). The trait surface is the minimum
/// `ProcessInfoLive` needs to drive `rizer-rpc`.
pub trait Adapter {
    /// Errors this adapter can produce.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Encode and send a distribution message.
    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;

    /// Receive available events, blocking for at most `timeout`.
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, Self::Error>;
}

impl Adapter for DistConnection {
    type Error = DistBlockingError;

    fn send(&mut self, msg: DistMessage) -> Result<(), DistBlockingError> {
        DistConnection::send(self, msg)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, DistBlockingError> {
        DistConnection::poll(self, timeout)
    }
}
