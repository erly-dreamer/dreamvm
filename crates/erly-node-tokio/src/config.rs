use std::net::SocketAddr;
use std::time::Duration;

use erly_symbols::NodeName;

use crate::error::NodeError;
use crate::mailbox::MailboxOverflowPolicy;

/// Configuration for a [`crate::Node`] instance.
pub struct NodeConfig {
    /// Fully-qualified node name, e.g. `"erly@127.0.0.1"`.
    pub name: NodeName,
    /// Shared cookie for dist authentication.
    pub cookie: String,
    /// Whether the node is visible or hidden to `nodes()`.
    pub mode: NodeMode,
    /// Address to bind the dist TCP listener on. Port 0 = OS-assigned.
    pub bind: SocketAddr,
    /// Node creation counter. Must not be zero.
    pub creation: u32,
    /// EPMD socket address for outbound connect EPMD lookups.
    ///
    /// Default: `127.0.0.1:4369`.
    pub epmd_address: std::net::SocketAddr,
    /// Default mailbox overflow policy used by `subscribe`.
    pub mailbox_overflow_default: MailboxOverflowPolicy,
    /// Net tick time: the inactivity period after which a peer is considered
    /// dead. Default: 60 s (matching OTP's `net_ticktime` default).
    pub net_ticktime: Duration,
    /// Maximum number of outbound distribution messages queued per peer.
    ///
    /// The default is 64. A full queue makes non-blocking node operations
    /// return [`NodeError::OutboundQueueFull`](crate::NodeError::OutboundQueueFull)
    /// so the caller can yield and retry without unbounded memory growth.
    pub outbound_queue_capacity: usize,
    /// Auto-refuse stale inbound `SPAWN_REQUEST`s after this duration.
    ///
    /// `None` (the default) preserves OTP's unanswered-request behavior. With
    /// `Some(d)`, the peer drive tasks periodically refuse requests older than
    /// `d` with `system_limit`, bounding deferred reply state when a host fails
    /// to answer a surfaced spawn request.
    pub spawn_defer_timeout: Option<Duration>,
}

impl NodeConfig {
    /// Validate the configuration. Returns `Err` if any field violates an
    /// invariant. In particular, `creation == 0` is rejected, and the
    /// distribution cookie must be supplied explicitly.
    pub fn validate(&self) -> Result<(), NodeError> {
        if self.creation == 0 {
            return Err(NodeError::InvalidConfig {
                reason: "creation must not be zero (ADR 0012)".to_string(),
            });
        }
        if self.cookie.is_empty() {
            return Err(NodeError::InvalidConfig {
                reason: "cookie must be explicitly configured".to_string(),
            });
        }
        if self.outbound_queue_capacity == 0 {
            return Err(NodeError::InvalidConfig {
                reason: "outbound_queue_capacity must be greater than zero".to_string(),
            });
        }
        if let Some(timeout) = self.spawn_defer_timeout
            && (std::time::Instant::now().checked_add(timeout).is_none()
                || tokio::time::Instant::now().checked_add(timeout).is_none())
        {
            return Err(NodeError::InvalidConfig {
                reason: "spawn_defer_timeout is too large for platform timer deadlines".to_string(),
            });
        }
        Ok(())
    }
}

pub(crate) fn spawn_defer_sweep_period(timeout: Duration) -> Duration {
    (timeout / 4).max(Duration::from_millis(1))
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            name: NodeName::parse("erly@127.0.0.1").expect("valid default node name"),
            cookie: String::new(),
            mode: NodeMode::Hidden,
            bind: "127.0.0.1:0".parse().expect("valid default bind address"),
            creation: 1,
            epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], 4369)),
            mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
            net_ticktime: Duration::from_secs(60),
            outbound_queue_capacity: 64,
            spawn_defer_timeout: None,
        }
    }
}

/// Whether the node advertises itself to `nodes()` on peers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeMode {
    /// Hidden: `DFLAG_PUBLISHED = 0`. Not included in `nodes()` output on peers.
    Hidden,
    /// Visible: `DFLAG_PUBLISHED = 1`. Included in `nodes()` output on peers.
    Visible,
}
