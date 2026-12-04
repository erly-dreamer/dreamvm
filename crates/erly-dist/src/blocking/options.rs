use std::fmt;
use std::time::Duration;

use erly_epmd::blocking::AddressFamily;
use erly_symbols::NodeName;

use crate::blocking::error::DistBlockingError;
use crate::blocking::tick::TickConfig;

/// Closure called during the up_pending acceptor handshake between
/// challenge_reply validation and challenge_ack send. Use this to
/// coordinate with whatever tracks active per-peer connections
/// (a cluster client, an application-side registry, etc.) before allowing
/// the new connection to signal "ready" to the peer.
///
/// Mirrors OTP's `wait_pending/1` in `dist_util.erl:371-381`. OTP
/// blocks on a `{Kernel, pending}` reply from net_kernel; the erly
/// equivalent is this synchronous closure call inside the accept
/// loop. Returning `Err` aborts the handshake with the inner error.
pub type WaitPendingResolver =
    std::sync::Arc<dyn Fn(&NodeName) -> Result<(), std::io::Error> + Send + Sync>;

/// Assigns a concrete node identity to an inbound dynamic-name peer.
///
/// The assigned name is still passed through the listener accept predicate.
pub type DynamicNameAssigner =
    std::sync::Arc<dyn Fn(&str) -> Option<(NodeName, u32)> + Send + Sync>;

/// How the initiator resolves a simultaneous-connect `"alive"` status reply.
///
/// When the acceptor reports status `"alive"`, it is asking whether this
/// initiator wants to replace the existing connection. This enum controls
/// the answer.
///
/// Reference: `dist_util.erl` `recv_status_reply` ~line 1092; the
/// acceptor receives `"true"` (proceed / replace) or `"false"` (abort).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AliveResolution {
    /// Decline the takeover: reply `"false"` and fail with
    /// [`crate::blocking::DistBlockingError::ConnectionAliveDeclined`].
    ///
    /// This is the safe default: if you are not prepared to replace an
    /// existing connection, declining is the conservative choice and
    /// prevents a split-brain scenario where two logical connections to
    /// the same peer coexist.
    #[default]
    Decline,
    /// Claim / replace the existing connection: reply `"true"` and
    /// continue the handshake normally.
    ///
    /// Choose this when you want to re-establish a connection and are
    /// certain the peer side has moved on from the old one. The acceptor
    /// will proceed with the handshake and eventually drop the old
    /// connection.
    Replace,
}

/// Options for [`crate::blocking::connect`].
///
/// Use `ConnectOptions::default()` for OTP-compatible defaults, or construct
/// with field syntax for custom values.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    /// Options passed through to the EPMD `port_please` lookup.
    ///
    /// The `epmd.port` and `epmd.address` fields control which EPMD daemon
    /// is queried. Defaults to `erly_epmd::blocking::ConnectOptions::default()`.
    pub epmd: erly_epmd::blocking::ConnectOptions,
    /// Timeout for the initial TCP connect to the peer node.
    ///
    /// The handshake reuses this value as a per-operation bound: each
    /// blocking handshake-phase socket read and write is limited to it, so
    /// a stalled peer cannot hold the connect call indefinitely. The value
    /// bounds individual socket operations, not the whole handshake end
    /// to end.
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
    /// How to handle a simultaneous-connect `"alive"` status from the acceptor.
    ///
    /// Default: [`AliveResolution::Decline`] -- refuse the takeover and
    /// return `DistBlockingError::ConnectionAliveDeclined`. Set to
    /// [`AliveResolution::Replace`] to claim the existing connection and
    /// continue the handshake.
    pub alive_resolution: AliveResolution,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            epmd: erly_epmd::blocking::ConnectOptions::default(),
            connect_timeout: Duration::from_secs(10),
            address_family: AddressFamily::Auto,
            address: None,
            tick: TickConfig::default(),
            alive_resolution: AliveResolution::Decline,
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
        // Integer division rounds toward zero, so a tiny `net_ticktime`
        // computes a zero interval, which would fire a tick on every poll
        // slice. Same 1ms floor as `BlockingDistState::set_net_ticktime`.
        if self.tick.tick_interval() < Duration::from_millis(1) {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "net_ticktime / tick_intensity must be at least 1ms; \
                         increase net_ticktime or decrease tick_intensity",
            });
        }
        let warn = self.tick.backpressure_warn_pct;
        let recover = self.tick.backpressure_recover_pct;
        if !(1..=99).contains(&warn) || !(1..=99).contains(&recover) || warn <= recover {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "backpressure_warn_pct must be in 1..=99 and strictly greater than backpressure_recover_pct",
            });
        }
        if self.tick.max_pending_writes_bytes == 0 {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "max_pending_writes_bytes must be at least 1; a zero watermark refuses every outbound message",
            });
        }
        Ok(())
    }
}

/// Options for [`crate::blocking::bind`].
#[derive(Clone)]
pub struct AcceptOptions {
    /// Options for the EPMD registration.
    pub epmd: erly_epmd::blocking::ConnectOptions,
    /// Socket read/write timeout applied to each I/O step of an
    /// acceptor-side handshake.
    ///
    /// The value is installed on the accepted stream and bounds each
    /// individual handshake read and write; it is not a deadline spanning
    /// the whole handshake. The accept predicate and `wait_pending_resolver`
    /// hooks run outside these socket timeouts and own their duration.
    ///
    /// Default: 10 s.
    pub handshake_timeout: Duration,
    /// Keepalive and write-buffer parameters for accepted connections.
    ///
    /// Default: `TickConfig::default()`.
    pub tick: TickConfig,
    /// Maximum number of simultaneous in-progress acceptor handshakes.
    ///
    /// Both accept methods take `&mut self`, so a listener runs at most one
    /// accept at a time; the value therefore acts as an on/off gate, and
    /// `0` rejects every accept with
    /// [`DistBlockingError::TooManyPendingHandshakes`].
    ///
    /// Default: 16.
    pub max_simultaneous_handshakes: u32,
    /// Hook called between challenge_reply validation and challenge_ack
    /// send in the up_pending acceptor path. See `WaitPendingResolver`.
    ///
    /// Default: `None`. The blocking adapter then auto-resolves
    /// immediately -- correct for single-connection clients but loses
    /// OTP's split-brain protection. Cluster builders accepting on a
    /// shared listener with `AcceptDecision::UpPending` should set this
    /// to a closure that confirms the old per-peer connection is dead
    /// before returning `Ok`.
    pub wait_pending_resolver: Option<WaitPendingResolver>,
    /// Assign a full name to an inbound dynamic-name peer.
    ///
    /// Default: `None`, which rejects dynamic-name inbound peers with
    /// `not_allowed`.
    pub dynamic_name_assigner: Option<DynamicNameAssigner>,
    /// Reject inbound connections whose peer IP is outside the listener's
    /// local subnet.
    ///
    /// Mirrors OTP's `application:get_env(check_ip)` / `check_ip/2` in
    /// `inet_tcp_dist.erl:559-589`. When `true`, the listener compares the
    /// peer's IP against the local interface's network using the exact
    /// netmask reported by `if_addrs::get_if_addrs()`, mirroring OTP's
    /// bitwise `PeerIp band Netmask =:= ListenIp band Netmask` test.
    ///
    /// If the listener is bound to a wildcard address (`0.0.0.0` / `::`)
    /// and no matching interface is found, the check permits the connection
    /// (same permissive fallback OTP uses when `inet:getif/1` returns an
    /// unexpected shape).
    ///
    /// Default: `false` (matching OTP's default when `check_ip` env var is
    /// unset).
    pub check_ip: bool,
    /// Source of the local-interface list the `check_ip` filter scans.
    ///
    /// Defaults to [`crate::blocking::system_iface_provider`], which calls
    /// `if_addrs::get_if_addrs()`. Integration tests substitute a fake
    /// provider (returning a scripted interface list) to exercise the
    /// rejection path of the acceptor without spoofing the kernel's
    /// peer IP. Ignored when `check_ip == false`.
    pub iface_provider: crate::check_ip::SharedIfaceProvider,
}

impl Default for AcceptOptions {
    fn default() -> Self {
        Self {
            epmd: erly_epmd::blocking::ConnectOptions::default(),
            handshake_timeout: Duration::from_secs(10),
            tick: TickConfig::default(),
            max_simultaneous_handshakes: 16,
            wait_pending_resolver: None,
            dynamic_name_assigner: None,
            check_ip: false,
            iface_provider: crate::check_ip::system_iface_provider(),
        }
    }
}

impl fmt::Debug for AcceptOptions {
    // Manual Debug to avoid printing Arc<dyn Fn> (not Debug).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcceptOptions")
            .field("epmd", &self.epmd)
            .field("handshake_timeout", &self.handshake_timeout)
            .field("tick", &self.tick)
            .field(
                "max_simultaneous_handshakes",
                &self.max_simultaneous_handshakes,
            )
            .field(
                "wait_pending_resolver",
                &self
                    .wait_pending_resolver
                    .as_ref()
                    .map(|_| "<WaitPendingResolver>"),
            )
            .field(
                "dynamic_name_assigner",
                &self
                    .dynamic_name_assigner
                    .as_ref()
                    .map(|_| "<DynamicNameAssigner>"),
            )
            .field("check_ip", &self.check_ip)
            .field("iface_provider", &"<dyn IfaceProvider>")
            .finish()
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
        // Integer division rounds toward zero, so a tiny `net_ticktime`
        // computes a zero interval, which would fire a tick on every poll
        // slice. Same 1ms floor as `BlockingDistState::set_net_ticktime`.
        if self.tick.tick_interval() < Duration::from_millis(1) {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "net_ticktime / tick_intensity must be at least 1ms; \
                         increase net_ticktime or decrease tick_intensity",
            });
        }
        let warn = self.tick.backpressure_warn_pct;
        let recover = self.tick.backpressure_recover_pct;
        if !(1..=99).contains(&warn) || !(1..=99).contains(&recover) || warn <= recover {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "backpressure_warn_pct must be in 1..=99 and strictly greater than backpressure_recover_pct",
            });
        }
        if self.tick.max_pending_writes_bytes == 0 {
            return Err(DistBlockingError::InvalidTickConfig {
                reason: "max_pending_writes_bytes must be at least 1; a zero watermark refuses every outbound message",
            });
        }
        Ok(())
    }
}

/// The decision returned by an accept predicate.
///
/// Set via [`crate::blocking::DistListener::set_accept_predicate`].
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
    /// Enter the up_pending simultaneous-connect path.
    ///
    /// Used when an existing connection from the peer is still alive and a
    /// new inbound connection arrives simultaneously. The acceptor sends
    /// `send_status("alive")` to ask the initiator whether to proceed, then
    /// waits for `"true"` (continue) or `"false"` (abort).
    ///
    /// On `"true"`: the handshake continues with `send_challenge`.
    /// On `"false"`: returns [`crate::blocking::DistBlockingError::PeerAbortedAlive`].
    ///
    /// Reference: `dist_util.erl` `mark_pending/1` ~line 326-368,
    /// `up_pending` branch, and `do_alive/1` ~line 385-388.
    UpPending,

    /// Silently drop the connection without sending any status frame.
    ///
    /// Models OTP's `mark_pending -> already_pending` outcome
    /// (`dist_util.erl:361-364`), where `mark_pending/1` reentry finds the
    /// node already marked pending and bails via `?shutdown(Node)` -- the
    /// socket is closed with no `send_status` call. This is distinct from
    /// [`Refuse`](Self::Refuse), which sends `nok`, and
    /// [`NotAllowed`](Self::NotAllowed), which sends `not_allowed`: those put
    /// a status byte on the wire so the initiator learns *why* it was
    /// rejected, whereas `already_pending` just disappears.
    ///
    /// A caller returns this when it wants OTP's silent-close semantics
    /// (e.g. it is already mid-handshake with the same peer on another
    /// socket and wants the duplicate to vanish exactly as OTP would).
    ///
    /// Reference: `dist_util.erl:361-364` (`already_pending -> ?shutdown(Node)`).
    AlreadyPending,
}
