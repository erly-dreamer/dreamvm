use std::time::Duration;

use rizer_epmd_blocking::AddressFamily;

use crate::error::DistBlockingError;
use crate::tick::TickConfig;

/// Options for [`crate::connect`].
///
/// Use `ConnectOptions::default()` for OTP-compatible defaults, or construct
/// with field syntax for custom values.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// Options passed through to the EPMD `port_please` lookup.
    ///
    /// The `epmd.port` and `epmd.address` fields control which EPMD daemon
    /// is queried. Defaults to `rizer_epmd_blocking::ConnectOptions::default()`.
    pub epmd: rizer_epmd_blocking::ConnectOptions,
    /// Timeout for the initial TCP connect to the peer node.
    ///
    /// Default: 10 s.
    pub connect_timeout: Duration,
    /// Address-family preference for the TCP connect to the peer node.
    ///
    /// Default: `Auto`.
    pub address_family: AddressFamily,
    /// Pre-resolved address for the peer node.
    ///
    /// When `Some`, DNS resolution of `peer.host()` is skipped and this
    /// address is used directly. The address is still subject to
    /// `address_family` filtering.
    ///
    /// Default: `None`.
    pub address: Option<std::net::IpAddr>,
    /// Keepalive and write-buffer parameters.
    ///
    /// Default: `TickConfig::default()`.
    pub tick: TickConfig,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            epmd: rizer_epmd_blocking::ConnectOptions::default(),
            connect_timeout: Duration::from_secs(10),
            address_family: AddressFamily::Auto,
            address: None,
            tick: TickConfig::default(),
        }
    }
}

impl ConnectOptions {
    /// Validate fields that have invariants not enforced by their types.
    pub(crate) fn validate(&self) -> Result<(), DistBlockingError> {
        let intensity = self.tick.tick_intensity;
        if !(4..=1000).contains(&intensity) {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "tick_intensity must be in the range 4..=1000 per dist_util.erl",
            });
        }
        let warn = self.tick.backpressure_warn_pct;
        let recover = self.tick.backpressure_recover_pct;
        if !(1..=99).contains(&warn) || !(1..=99).contains(&recover) || warn <= recover {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "backpressure_warn_pct must be in 1..=99 and strictly greater than backpressure_recover_pct",
            });
        }
        Ok(())
    }
}

/// Options for [`crate::bind`].
#[derive(Debug, Clone)]
pub struct AcceptOptions {
    /// Options for the EPMD registration.
    pub epmd: rizer_epmd_blocking::ConnectOptions,
    /// Timeout for a single acceptor-side handshake.
    ///
    /// Default: 10 s.
    pub handshake_timeout: Duration,
    /// Keepalive and write-buffer parameters for accepted connections.
    ///
    /// Default: `TickConfig::default()`.
    pub tick: TickConfig,
    /// Maximum number of simultaneous in-progress acceptor handshakes.
    ///
    /// Default: 16.
    pub max_simultaneous_handshakes: u32,
}

impl Default for AcceptOptions {
    fn default() -> Self {
        Self {
            epmd: rizer_epmd_blocking::ConnectOptions::default(),
            handshake_timeout: Duration::from_secs(10),
            tick: TickConfig::default(),
            max_simultaneous_handshakes: 16,
        }
    }
}

impl AcceptOptions {
    /// Validate fields that have invariants not enforced by their types.
    pub(crate) fn validate(&self) -> Result<(), DistBlockingError> {
        let intensity = self.tick.tick_intensity;
        if !(4..=1000).contains(&intensity) {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "tick_intensity must be in the range 4..=1000 per dist_util.erl",
            });
        }
        let warn = self.tick.backpressure_warn_pct;
        let recover = self.tick.backpressure_recover_pct;
        if !(1..=99).contains(&warn) || !(1..=99).contains(&recover) || warn <= recover {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "backpressure_warn_pct must be in 1..=99 and strictly greater than backpressure_recover_pct",
            });
        }
        Ok(())
    }
}

/// The decision returned by an accept predicate.
///
/// Set via [`crate::DistListener::set_accept_predicate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptDecision {
    /// Accept the incoming connection normally.
    Accept,
    /// Refuse the connection (send status `nok`).
    Refuse,
    /// Accept but send status `ok_simultaneous` (simultaneous connect).
    AllowSimultaneous,
    /// Send status `not_allowed`.
    NotAllowed,
}
