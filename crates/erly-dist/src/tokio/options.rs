//! Connect and accept options for the tokio distribution adapter.

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use erly_symbols::NodeName;

use crate::tokio::error::DistTokioError;

/// Fallback horizon (~10 years) when `base + delta` exceeds the platform
/// `Instant` ceiling.
const MAX_DEADLINE_HORIZON: Duration = Duration::from_secs(60 * 60 * 24 * 365 * 10);

/// Add `delta` to `base`, clamping at [`MAX_DEADLINE_HORIZON`] if the sum
/// would exceed the platform `Instant` ceiling.
pub(crate) fn saturating_deadline(base: std::time::Instant, delta: Duration) -> std::time::Instant {
    base.checked_add(delta)
        .or_else(|| base.checked_add(MAX_DEADLINE_HORIZON))
        .unwrap_or(base)
}

/// Add `delta` to Tokio `base`, clamping at [`MAX_DEADLINE_HORIZON`] if the sum
/// would exceed the platform `Instant` ceiling.
pub(crate) fn saturating_tokio_deadline(
    base: ::tokio::time::Instant,
    delta: Duration,
) -> ::tokio::time::Instant {
    base.checked_add(delta)
        .or_else(|| base.checked_add(MAX_DEADLINE_HORIZON))
        .unwrap_or(base)
}

/// Whether `delta` can be added to both `std::time::Instant` (`now`) and
/// `tokio::time::Instant::now()` without overflowing.
pub(crate) fn is_representable_deadline(now: std::time::Instant, delta: Duration) -> bool {
    now.checked_add(delta).is_some() && ::tokio::time::Instant::now().checked_add(delta).is_some()
}

/// How the initiator resolves a simultaneous-connect `"alive"` status reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AliveResolution {
    /// Decline the takeover: reply `"false"` and fail with
    /// [`DistTokioError::ConnectionAliveDeclined`].
    #[default]
    Decline,
    /// Claim / replace the existing connection: reply `"true"` and
    /// continue the handshake normally.
    Replace,
}

/// Options for [`crate::tokio::connect`].
///
/// Use `ConnectOptions::default()` for OTP-compatible defaults.
#[derive(Clone)]
pub struct ConnectOptions {
    /// Address of the EPMD daemon to query.
    ///
    /// Default: `127.0.0.1:4369`.
    pub epmd_address: SocketAddr,
    /// Timeout for the TCP connect to the peer node.
    ///
    /// Default: 10 s.
    pub connect_timeout: Duration,
    /// Timeout for the handshake phase.
    ///
    /// Default: 10 s.
    pub handshake_timeout: Duration,
    /// How long without inbound data before the peer is declared dead.
    ///
    /// Default: 60 s. Matches OTP's `net_ticktime`.
    pub net_ticktime: Duration,
    /// Divisor controlling how often ticks are sent.
    ///
    /// `tick_interval = net_ticktime / tick_intensity`.
    /// Default: 4 (so ticks fire every 15 s by default).
    ///
    /// Must be in `4..=1000`.
    pub tick_intensity: u32,
    /// Maximum bytes allowed in the write buffer before backpressure.
    ///
    /// Default: 16 MiB.
    ///
    /// Minimum: one byte. Validation rejects a zero watermark because the
    /// pre-append refusal predicate (`pending >= watermark`) fires on an
    /// empty buffer and no message could ever be queued.
    pub max_pending_writes_bytes: usize,
    /// Backpressure warning threshold as a percentage of `max_pending_writes_bytes`.
    ///
    /// Default: 50. Must be in `1..=99` and strictly greater than
    /// `backpressure_recover_pct`.
    pub backpressure_warn_pct: u8,
    /// Backpressure recovery threshold as a percentage.
    ///
    /// Default: 25. Must be in `1..=99` and strictly less than
    /// `backpressure_warn_pct`.
    pub backpressure_recover_pct: u8,
    /// How to handle a simultaneous-connect `"alive"` status from the acceptor.
    ///
    /// Default: [`AliveResolution::Decline`].
    pub alive_resolution: AliveResolution,
    /// Decide whether to adopt a dynamic local name proposed by the acceptor.
    ///
    /// The callback runs synchronously after the `named:` status is validated
    /// and before any challenge reply is written. It must not block. Returning
    /// an error rejects the proposal and preserves that error as the source of
    /// [`DistTokioError::DynamicNameRejected`].
    ///
    /// Default: `None`, which accepts the proposal automatically.
    pub dynamic_name_admission: Option<DynamicNameAdmission>,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            epmd_address: SocketAddr::from(([127, 0, 0, 1], 4369)),
            connect_timeout: Duration::from_secs(10),
            handshake_timeout: Duration::from_secs(10),
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            max_pending_writes_bytes: 16 * 1024 * 1024,
            backpressure_warn_pct: 50,
            backpressure_recover_pct: 25,
            alive_resolution: AliveResolution::Decline,
            dynamic_name_admission: None,
        }
    }
}

impl fmt::Debug for ConnectOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectOptions")
            .field("epmd_address", &self.epmd_address)
            .field("connect_timeout", &self.connect_timeout)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("net_ticktime", &self.net_ticktime)
            .field("tick_intensity", &self.tick_intensity)
            .field("max_pending_writes_bytes", &self.max_pending_writes_bytes)
            .field("backpressure_warn_pct", &self.backpressure_warn_pct)
            .field("backpressure_recover_pct", &self.backpressure_recover_pct)
            .field("alive_resolution", &self.alive_resolution)
            .field(
                "dynamic_name_admission",
                &self
                    .dynamic_name_admission
                    .as_ref()
                    .map(|_| "<admission callback>"),
            )
            .finish()
    }
}

impl ConnectOptions {
    /// Validate fields that have invariants not enforced by their types.
    pub(crate) fn validate(&self) -> Result<(), DistTokioError> {
        let intensity = self.tick_intensity;
        if !(4..=1000).contains(&intensity) {
            return Err(DistTokioError::InvalidConfig {
                reason: "tick_intensity must be in the range 4..=1000 per dist_util.erl",
            });
        }
        // Integer division: net_ticktime / tick_intensity rounds toward zero.
        // If net_ticktime < tick_intensity ms the result is Duration::ZERO,
        // which floods the peer with ticks on every poll iteration.
        // Require the computed interval to be at least 1ms.
        if self.net_ticktime / self.tick_intensity < Duration::from_millis(1) {
            return Err(DistTokioError::InvalidConfig {
                reason: "net_ticktime / tick_intensity must be at least 1ms; \
                         increase net_ticktime or decrease tick_intensity",
            });
        }
        if !is_representable_deadline(std::time::Instant::now(), self.net_ticktime) {
            return Err(DistTokioError::InvalidConfig {
                reason: "net_ticktime is too large to represent as a deadline instant",
            });
        }
        let warn = self.backpressure_warn_pct;
        let recover = self.backpressure_recover_pct;
        if !(1..=99).contains(&warn) || !(1..=99).contains(&recover) || warn <= recover {
            return Err(DistTokioError::InvalidConfig {
                reason: "backpressure_warn_pct must be in 1..=99 and strictly greater than backpressure_recover_pct",
            });
        }
        if self.max_pending_writes_bytes == 0 {
            return Err(DistTokioError::InvalidConfig {
                reason: "max_pending_writes_bytes must be at least 1; a zero watermark refuses every outbound message",
            });
        }
        Ok(())
    }

    /// Compute `tick_interval = net_ticktime / tick_intensity`.
    pub(crate) fn tick_interval(&self) -> Duration {
        self.net_ticktime / self.tick_intensity
    }
}

/// Error returned by an async wait-pending resolver.
pub type WaitPendingError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Future returned by a wait-pending resolver.
pub type WaitPendingFuture = Pin<Box<dyn Future<Output = Result<(), WaitPendingError>> + Send>>;

/// Hook called between challenge_reply validation and challenge_ack send in
/// the up_pending acceptor path.
pub type WaitPendingResolver = Arc<dyn Fn(NodeName) -> WaitPendingFuture + Send + Sync>;

/// Assigns a concrete node identity to an inbound dynamic-name peer.
///
/// The assigned name is still passed through the listener accept predicate.
pub type DynamicNameAssigner = Arc<dyn Fn(&str) -> Option<(NodeName, u32)> + Send + Sync>;

/// Error returned by a dynamic local-name admission callback.
pub type DynamicNameAdmissionError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Synchronous admission callback for an acceptor-proposed local identity.
///
/// The callback receives the exact node name and creation from the wire. It
/// may accept by returning `Ok(())` or reject with a typed error. It cannot
/// substitute another identity because the distribution protocol has no retry
/// exchange after `named:`.
pub type DynamicNameAdmission =
    Arc<dyn Fn(&NodeName, u32) -> Result<(), DynamicNameAdmissionError> + Send + Sync + 'static>;

/// Decision returned by the accept predicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptDecision {
    /// Accept the incoming connection normally.
    Accept,
    /// Accept but send status `ok_simultaneous`.
    AllowSimultaneous,
    /// Refuse the connection (send status `nok`).
    Refuse,
    /// Send status `not_allowed`.
    NotAllowed,
    /// Enter the up_pending simultaneous-connect path.
    UpPending,
}

/// Options for [`crate::tokio::bind`].
#[derive(Clone)]
pub struct AcceptOptions {
    /// Await the inbound peer's cookie immediately before its challenge.
    /// Dropping the handshake drops this future without resuming its core.
    /// `None` keeps the construction cookie; a resolver returning `Some("")`
    /// selects ordinary authentication with the empty cookie.
    pub cookie_resolver: Option<crate::AcceptCookieResolver>,
    /// Address of the EPMD daemon for registration.
    ///
    /// Default: `127.0.0.1:4369`.
    pub epmd_address: SocketAddr,
    /// Timeout for a single acceptor-side handshake.
    ///
    /// Default: 10 s.
    pub handshake_timeout: Duration,
    /// How long without inbound data before the peer is declared dead.
    ///
    /// Default: 60 s.
    pub net_ticktime: Duration,
    /// Tick divisor.
    ///
    /// Default: 4.
    pub tick_intensity: u32,
    /// Maximum write-buffer bytes.
    ///
    /// Default: 16 MiB.
    ///
    /// Minimum: one byte. Validation rejects a zero watermark because the
    /// pre-append refusal predicate (`pending >= watermark`) fires on an
    /// empty buffer and no message could ever be queued.
    pub max_pending_writes_bytes: usize,
    /// Backpressure warn percentage.
    ///
    /// Default: 50.
    pub backpressure_warn_pct: u8,
    /// Backpressure recover percentage.
    ///
    /// Default: 25.
    pub backpressure_recover_pct: u8,
    /// Maximum simultaneous in-progress handshakes.
    ///
    /// Default: 16.
    pub max_simultaneous_handshakes: u32,
    /// Hook called before completing the up_pending path.
    ///
    /// Bounded by [`Self::handshake_timeout`]; exceeding it fails the handshake
    /// with [`DistTokioError::Timeout`].
    ///
    /// Default: `None`, which auto-resolves immediately.
    pub wait_pending_resolver: Option<WaitPendingResolver>,
    /// Assign a full name to an inbound dynamic-name peer.
    ///
    /// Default: `None`, which rejects dynamic-name inbound peers with
    /// `not_allowed`.
    pub dynamic_name_assigner: Option<DynamicNameAssigner>,
}

impl Default for AcceptOptions {
    fn default() -> Self {
        Self {
            cookie_resolver: None,
            epmd_address: SocketAddr::from(([127, 0, 0, 1], 4369)),
            handshake_timeout: Duration::from_secs(10),
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            max_pending_writes_bytes: 16 * 1024 * 1024,
            backpressure_warn_pct: 50,
            backpressure_recover_pct: 25,
            max_simultaneous_handshakes: 16,
            wait_pending_resolver: None,
            dynamic_name_assigner: None,
        }
    }
}

impl fmt::Debug for AcceptOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcceptOptions")
            .field(
                "cookie_resolver",
                &self.cookie_resolver.as_ref().map(|_| "<resolver>"),
            )
            .field("epmd_address", &self.epmd_address)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("net_ticktime", &self.net_ticktime)
            .field("tick_intensity", &self.tick_intensity)
            .field("max_pending_writes_bytes", &self.max_pending_writes_bytes)
            .field("backpressure_warn_pct", &self.backpressure_warn_pct)
            .field("backpressure_recover_pct", &self.backpressure_recover_pct)
            .field(
                "max_simultaneous_handshakes",
                &self.max_simultaneous_handshakes,
            )
            .field(
                "wait_pending_resolver",
                &self.wait_pending_resolver.as_ref().map(|_| "<resolver>"),
            )
            .field(
                "dynamic_name_assigner",
                &self.dynamic_name_assigner.as_ref().map(|_| "<assigner>"),
            )
            .finish()
    }
}

impl AcceptOptions {
    /// Validate fields that have invariants not enforced by their types.
    pub(crate) fn validate(&self) -> Result<(), DistTokioError> {
        let intensity = self.tick_intensity;
        if !(4..=1000).contains(&intensity) {
            return Err(DistTokioError::InvalidConfig {
                reason: "tick_intensity must be in the range 4..=1000 per dist_util.erl",
            });
        }
        // Same tick-interval floor check as ConnectOptions::validate.
        if self.net_ticktime / self.tick_intensity < Duration::from_millis(1) {
            return Err(DistTokioError::InvalidConfig {
                reason: "net_ticktime / tick_intensity must be at least 1ms; \
                         increase net_ticktime or decrease tick_intensity",
            });
        }
        if !is_representable_deadline(std::time::Instant::now(), self.net_ticktime) {
            return Err(DistTokioError::InvalidConfig {
                reason: "net_ticktime is too large to represent as a deadline instant",
            });
        }
        if usize::try_from(self.max_simultaneous_handshakes)
            .ok()
            .is_none_or(|n| n > ::tokio::sync::Semaphore::MAX_PERMITS)
        {
            return Err(DistTokioError::InvalidConfig {
                reason: "max_simultaneous_handshakes exceeds tokio Semaphore::MAX_PERMITS",
            });
        }
        let warn = self.backpressure_warn_pct;
        let recover = self.backpressure_recover_pct;
        if !(1..=99).contains(&warn) || !(1..=99).contains(&recover) || warn <= recover {
            return Err(DistTokioError::InvalidConfig {
                reason: "backpressure_warn_pct must be in 1..=99 and strictly greater than backpressure_recover_pct",
            });
        }
        if self.max_pending_writes_bytes == 0 {
            return Err(DistTokioError::InvalidConfig {
                reason: "max_pending_writes_bytes must be at least 1; a zero watermark refuses every outbound message",
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_reject_zero_write_watermark() {
        let connect = ConnectOptions {
            max_pending_writes_bytes: 0,
            ..Default::default()
        };
        assert!(matches!(
            connect.validate(),
            Err(DistTokioError::InvalidConfig { .. })
        ));

        let accept = AcceptOptions {
            max_pending_writes_bytes: 0,
            ..Default::default()
        };
        assert!(matches!(
            accept.validate(),
            Err(DistTokioError::InvalidConfig { .. })
        ));

        // One byte is the supported minimum.
        let connect = ConnectOptions {
            max_pending_writes_bytes: 1,
            ..Default::default()
        };
        connect.validate().expect("one-byte watermark is valid");
    }

    #[test]
    fn options_reject_unrepresentable_net_ticktime() {
        let connect = ConnectOptions {
            net_ticktime: Duration::MAX,
            ..Default::default()
        };
        assert!(matches!(
            connect.validate(),
            Err(DistTokioError::InvalidConfig { .. })
        ));

        let accept = AcceptOptions {
            net_ticktime: Duration::MAX,
            ..Default::default()
        };
        assert!(matches!(
            accept.validate(),
            Err(DistTokioError::InvalidConfig { .. })
        ));
    }
}
