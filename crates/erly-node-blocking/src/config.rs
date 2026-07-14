use std::net::SocketAddr;
use std::time::Duration;

use erly_symbols::NodeName;

use crate::error::NodeError;
use crate::global::GlobalStrategy;
use crate::mailbox::MailboxOverflowPolicy;
use crate::system::SystemMessageHandler;

/// Configuration for a [`crate::node::Node`] instance.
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
    /// EPMD connection options used during listener registration.
    ///
    /// Controls which EPMD daemon the node registers with (port, address).
    /// Defaults to `erly_epmd_blocking::ConnectOptions::default()`, which
    /// connects to `localhost:4369` unless `ERL_EPMD_PORT` / `ERL_EPMD_ADDRESS`
    /// are set. Tests that spin up a per-test epmd set this to the fixture port
    /// so the node and the fixture share the same EPMD instance.
    pub epmd: erly_epmd_blocking::ConnectOptions,
    /// How to respond to `global` protocol messages from peers.
    pub global_strategy: GlobalStrategy,
    /// How to respond to `net_kernel` queries from peers.
    pub net_kernel_strategy: NetKernelStrategy,
    /// Optional consumer-supplied handler for `sys`-protocol system messages.
    pub system_message_handler: Option<Box<dyn SystemMessageHandler>>,
    /// Default mailbox overflow policy used by `subscribe`.
    pub mailbox_overflow_default: MailboxOverflowPolicy,
    /// Net tick time: the inactivity period after which a peer is considered
    /// dead. Default: 60 s (matching OTP's `net_ticktime` default).
    ///
    /// Threaded through to [`erly_erldist_blocking::ConnectOptions::tick`] and
    /// [`erly_erldist_blocking::AcceptOptions::tick`] so the operator's setting
    /// actually controls the tick behaviour at the connection layer.
    ///
    /// Reference: `dist_util.erl` tick convention; OTP `net_ticktime` kernel
    /// application env var default is 60 s.
    pub net_ticktime: Duration,
    /// Optional TLS accept configuration.
    ///
    /// When `Some`, [`crate::node::Node::start`] binds a TLS listener instead of
    /// a plaintext listener and all inbound connections use TLS. OTP's
    /// `proto_dist` is node-wide and homogeneous; mixing TLS and plaintext peers
    /// on the same node is not supported (and not what OTP does). When `None`
    /// (the default), the node uses plaintext TCP distribution.
    ///
    /// The design uses an enum-over-generics listener (plaintext or TLS) and
    /// performs EPMD registration on the Node side when TLS is enabled, so the
    /// registration lifetime matches the listener's.
    pub tls: Option<erly_erldist_tls_blocking::TlsAcceptOptions>,

    /// Optional TLS outbound connect configuration.
    ///
    /// When `Some`, [`crate::node::Node::connect`] and
    /// [`crate::node::Node::connect_at_addr`] use TLS for outbound connections.
    /// Must be set alongside `tls` (accept) when the node uses TLS distribution;
    /// OTP's `proto_dist` is node-wide and homogeneous -- both inbound and
    /// outbound use the same transport. When `None` (the default), outbound
    /// connections use plaintext TCP.
    ///
    /// The inbound (`tls`) and outbound (`tls_connect`) configs are intentionally
    /// separate types because TLS server config (`TlsAcceptOptions`) and TLS
    /// client config (`TlsConnectOptions`) carry different certificate shapes.
    ///
    /// Set `tls_connect.tick.net_ticktime` to match `net_ticktime` so the
    /// outbound connection's tick interval is consistent with the node's
    /// configured net_ticktime. The `tick` in `TlsConnectOptions` is used as-is
    /// by `Node::connect` and `Node::connect_at_addr`.
    pub tls_connect: Option<erly_erldist_tls_blocking::TlsConnectOptions>,

    /// Auto-refuse stale stashed `SPAWN_REQUEST`s after this duration.
    ///
    /// When `None` (the default), inbound `SPAWN_REQUEST`s that the consumer
    /// never replies to accumulate in the stash indefinitely. The requesting
    /// peer's `spawn_request` / `erpc:call` will hang until its own timeout
    /// fires or the peer disconnects (which prunes the stash entry via
    /// `on_peer_disconnect`). This matches OTP for an unanswered
    /// `spawn_request`.
    ///
    /// When `Some(d)`, each poll sweeps the stash and auto-refuses any entry
    /// older than `d` with `SpawnResponse::refused_system_limit()` (reason atom
    /// `system_limit`). The sweep runs at most once per `d/4` to avoid
    /// iterating the stash on every tight-loop poll cycle. Set `d` to a value
    /// shorter than the peer's own `?DIST_SPAWN_REQUEST_TIMEOUT` (~5 s default
    /// in OTP) to ensure a clean Refused reply reaches the peer before it
    /// times out on its own.
    ///
    /// This is a Rust-side ergonomic, not an OTP fidelity requirement: OTP
    /// nodes that receive an unanswered spawn request rely on the initiator's
    /// own timeout, not a responder-side refuse.
    pub spawn_defer_timeout: Option<Duration>,
}

impl NodeConfig {
    /// Validate the configuration. Returns `Err` if any field violates an
    /// invariant. In particular, `creation == 0` is rejected: identity
    /// types accept creation=0 for decoding messages from old peers, but a
    /// node registering itself with creation=0 is invalid.
    pub fn validate(&self) -> Result<(), NodeError> {
        if self.creation == 0 {
            return Err(NodeError::InvalidConfig {
                reason: "creation must not be zero; a node registering itself with creation=0 is invalid".to_string(),
            });
        }
        Ok(())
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

/// How to handle peer-initiated `net_kernel` queries.
pub enum NetKernelStrategy {
    /// Respond to peer queries with stubs reflecting our actual peer registry.
    Participate,
    /// Ignore peer-initiated net_kernel queries beyond what the handshake settles.
    Minimal,
}
