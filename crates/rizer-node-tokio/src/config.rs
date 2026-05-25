use std::net::SocketAddr;
use std::time::Duration;

use rizer_symbols::NodeName;

use crate::error::NodeError;
use crate::mailbox::MailboxOverflowPolicy;
use crate::spawn::SpawnHandler;

/// Configuration for a [`crate::Node`] instance.
pub struct NodeConfig {
    /// Fully-qualified node name, e.g. `"rizer@127.0.0.1"`.
    pub name: NodeName,
    /// Shared cookie for dist authentication.
    pub cookie: String,
    /// Whether the node is visible or hidden to `nodes()`.
    pub mode: NodeMode,
    /// Address to bind the dist TCP listener on. Port 0 = OS-assigned.
    ///
    /// At v0.1 (Mode A only) this field is unused; Mode B/C will use it when
    /// the async acceptor handshake bug in rizer-erldist-tokio is fixed.
    pub bind: SocketAddr,
    /// Node creation counter. Must not be zero (ADR 0012).
    pub creation: u32,
    /// EPMD socket address for outbound connect EPMD lookups.
    ///
    /// Default: `127.0.0.1:4369`.
    pub epmd_address: std::net::SocketAddr,
    /// Optional consumer-supplied handler for inbound `SPAWN_REQUEST` messages.
    ///
    /// At v0.1 (Mode A only) this is unused; spawn requests only arrive on
    /// inbound connections (Mode B/C).
    pub spawn_handler: Option<Box<dyn SpawnHandler>>,
    /// Default mailbox overflow policy used by `subscribe`.
    pub mailbox_overflow_default: MailboxOverflowPolicy,
    /// Net tick time: the inactivity period after which a peer is considered
    /// dead. Default: 60 s (matching OTP's `net_ticktime` default).
    pub net_ticktime: Duration,
}

impl NodeConfig {
    /// Validate the configuration. Returns `Err` if any field violates an
    /// invariant. In particular, `creation == 0` is rejected (ADR 0012).
    pub fn validate(&self) -> Result<(), NodeError> {
        if self.creation == 0 {
            return Err(NodeError::InvalidConfig {
                reason: "creation must not be zero (ADR 0012)".to_string(),
            });
        }
        Ok(())
    }
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            name: NodeName::parse("rizer@127.0.0.1").expect("valid default node name"),
            cookie: "secret".to_owned(),
            mode: NodeMode::Hidden,
            bind: "127.0.0.1:0".parse().expect("valid default bind address"),
            creation: 1,
            epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], 4369)),
            spawn_handler: None,
            mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
            net_ticktime: Duration::from_secs(60),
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
