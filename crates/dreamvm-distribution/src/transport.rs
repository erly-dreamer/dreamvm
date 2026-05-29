//! The per-peer distribution transport: plaintext or TLS (v0.5 C5).
//!
//! [`PeerConnection`](crate::PeerConnection) wraps one of two erly distribution
//! connections behind the [`DistTransport`] enum:
//!
//! - [`DistTransport::Plain`] -- `erly_erldist_tokio::DistConnection`, the
//!   plaintext TCP transport C1/C2 ship.
//! - [`DistTransport::Tls`] -- `erly_erldist_tls_tokio::TlsDistConnection`, the
//!   TLS-wrapped transport this chunk adds (`-proto_dist inet_tls` equivalent).
//!
//! Both run the *identical* dist handshake + ETF codec from `erly-erldist`;
//! they differ only in whether the bytes ride a raw `TcpStream` or a
//! `tokio-rustls` stream. Wrapping them in one enum means the router, the
//! per-connection link/monitor tables, and the node coordinator's pool drive a
//! TLS peer and a plaintext peer through exactly the same code path -- the only
//! difference is which arm a `connect`/`accept` produced. Both adapters
//! implement `erly_erldist::AsyncAdapter`, but DREAM's drive surface also needs
//! the inherent `peer()` / `close()` / (plaintext-only) `poll_with_timeout`
//! methods, which live outside that trait, so the enum delegates explicitly
//! rather than boxing a `dyn AsyncAdapter`.
//!
//! # `poll_with_timeout` and the TLS transport
//!
//! The plaintext `DistConnection` exposes `poll_with_timeout(read_window)` so
//! the C4 concurrent-drive loop can gather a quiet peer with a short read
//! window. `TlsDistConnection` exposes only the `AsyncAdapter::poll`, which
//! reads for up to one tick interval. So for a TLS peer, [`DistTransport::poll_with_timeout`]
//! falls back to the full-tick `poll`: correctness is preserved (events and
//! ticks are still serviced) but the short-window responsiveness optimisation
//! does not apply. A TLS peer in a concurrent `join_all` therefore behaves like
//! the pre-C4 sequential read for its own future; since each peer's gather runs
//! concurrently this does not stall *other* peers, only delays this peer's own
//! empty-poll return to a tick interval. Threading a `poll_with_timeout` onto
//! the TLS adapter is an erly follow-up tracked in the scope doc.
//!
//! # OTP citation
//!
//! `lib/ssl/src/inet_tls_dist.erl` vs `lib/kernel/src/inet_tcp_dist.erl`: OTP
//! selects the distribution transport module by `-proto_dist` (`inet_tcp` vs
//! `inet_tls`); both drive the same `dist_util` handshake + `erlang:dist_ctrl_*`
//! frame path over their respective sockets. `DistTransport` is the Rust
//! analogue of that per-connection transport selection.

use std::time::Duration;

use erly_erldist_tls_tokio::{TlsDistConnection, TlsDistListener};
use erly_erldist_tokio::{
    AsyncAdapter, DFlags, DistConnection, DistEvent, DistListener, DistMessage,
};

use crate::error::DistError;

/// A live distribution transport to one peer: plaintext or TLS.
///
/// Both connection types are large (a plaintext `DistConnection` is ~460 bytes;
/// `TlsDistConnection` carries the rustls state on top), so both variants are
/// boxed -- the enum and therefore every `PeerConnection` stays one pointer wide
/// regardless of transport, and neither variant dwarfs the other.
pub enum DistTransport {
    /// Plaintext TCP distribution (C1/C2).
    Plain(Box<DistConnection>),
    /// TLS-wrapped distribution (C5).
    Tls(Box<TlsDistConnection>),
}

impl DistTransport {
    /// Send a distribution control message over the transport.
    pub async fn send(&mut self, msg: DistMessage) -> Result<(), DistError> {
        match self {
            DistTransport::Plain(c) => c.send(msg).await.map_err(DistError::from),
            DistTransport::Tls(c) => c.send(msg).await.map_err(DistError::from),
        }
    }

    /// Poll for the next batch of decoded events, blocking up to one tick
    /// interval on a quiet peer (the single-peer drive path).
    pub async fn poll(&mut self) -> Result<Vec<DistEvent>, DistError> {
        match self {
            DistTransport::Plain(c) => c.poll().await.map_err(DistError::from),
            DistTransport::Tls(c) => c.poll().await.map_err(DistError::from),
        }
    }

    /// Poll for events with a bounded inbound-read window.
    ///
    /// The plaintext transport honours `read_timeout` so the concurrent
    /// multi-peer driver yields a quiet peer promptly. The TLS transport has no
    /// timeout-bounded poll on the erly side yet, so it falls back to the
    /// full-tick [`poll`](Self::poll) -- see the module docs.
    pub async fn poll_with_timeout(
        &mut self,
        read_timeout: Duration,
    ) -> Result<Vec<DistEvent>, DistError> {
        match self {
            DistTransport::Plain(c) => c
                .poll_with_timeout(read_timeout)
                .await
                .map_err(DistError::from),
            DistTransport::Tls(c) => c.poll().await.map_err(DistError::from),
        }
    }

    /// The capability flags negotiated at handshake time.
    pub fn negotiated_flags(&self) -> DFlags {
        match self {
            DistTransport::Plain(c) => c.negotiated_flags(),
            DistTransport::Tls(c) => c.negotiated_flags(),
        }
    }

    /// The peer's creation number (from its `PeerInfo`).
    pub fn peer_creation(&self) -> u32 {
        match self {
            DistTransport::Plain(c) => c.peer().creation,
            DistTransport::Tls(c) => c.peer().creation,
        }
    }

    /// The peer's node name string.
    pub fn peer_name(&self) -> String {
        match self {
            DistTransport::Plain(c) => c.peer().name.to_string(),
            DistTransport::Tls(c) => c.peer().name.to_string(),
        }
    }

    /// Whether this transport is TLS-protected (diagnostics / tests).
    pub fn is_tls(&self) -> bool {
        matches!(self, DistTransport::Tls(_))
    }

    /// Gracefully close the connection (consumes the transport).
    pub async fn close(self) -> Result<(), DistError> {
        match self {
            DistTransport::Plain(c) => c.close().await.map_err(DistError::from),
            DistTransport::Tls(c) => c.close().await.map_err(DistError::from),
        }
    }
}

impl From<DistConnection> for DistTransport {
    fn from(c: DistConnection) -> Self {
        DistTransport::Plain(Box::new(c))
    }
}

impl From<TlsDistConnection> for DistTransport {
    fn from(c: TlsDistConnection) -> Self {
        DistTransport::Tls(Box::new(c))
    }
}

/// A bound, EPMD-registered distribution listener: plaintext or TLS.
///
/// The acceptor-side analogue of [`DistTransport`]: it wraps either erly
/// listener type and exposes the transport-blind accept surface the node
/// coordinator drives. Each `accept` yields a [`DistTransport`] whose arm
/// matches the listener's, so an accepted TLS peer and an accepted plaintext
/// peer both flow into the same `PeerConnection`. Like the erly listeners, this
/// *holds* the EPMD registration for its lifetime; dropping it deregisters the
/// node.
pub enum DistListenerHandle {
    /// A plaintext TCP listener (C1/C2).
    Plain(Box<DistListener>),
    /// A TLS listener (C5).
    Tls(Box<TlsDistListener>),
}

impl DistListenerHandle {
    /// The port registered with EPMD.
    pub fn epmd_registered_port(&self) -> u16 {
        match self {
            DistListenerHandle::Plain(l) => l.epmd_registered_port(),
            DistListenerHandle::Tls(l) => l.epmd_registered_port(),
        }
    }

    /// The creation value EPMD assigned to this node at registration.
    ///
    /// `bind` adopts the EPMD-assigned creation into the listener's handshake
    /// identity (so accepted connections advertise it); this accessor surfaces
    /// the same value to the node coordinator (`dreamvm-node`). It is the
    /// creation a peer embeds in pids/ports/refs minted for this node, so the
    /// peer can tell a reference from this incarnation apart from one minted by a
    /// prior incarnation of the same node name.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/net_kernel.erl` `set_node(Node, Creation)` ->
    /// `erlang:setnode(Node, Creation)` adopts the `erl_epmd:register_node/3`
    /// creation as the node's own; `erts/emulator/beam/external.c` `enc_pid`
    /// writes it into `NEW_PID_EXT` (and the `NEWER_REFERENCE_EXT` /
    /// `NEW_PORT_EXT` siblings carry it likewise).
    pub fn creation(&self) -> u32 {
        match self {
            DistListenerHandle::Plain(l) => l.creation(),
            DistListenerHandle::Tls(l) => l.creation(),
        }
    }

    /// Whether this listener accepts TLS connections.
    pub fn is_tls(&self) -> bool {
        matches!(self, DistListenerHandle::Tls(_))
    }

    /// Accept and fully establish the next inbound connection (TLS handshake,
    /// if applicable, then the dist acceptor handshake).
    pub async fn accept(&mut self) -> Result<DistTransport, DistError> {
        match self {
            DistListenerHandle::Plain(l) => Ok(l.accept().await?.into()),
            DistListenerHandle::Tls(l) => Ok(l.accept().await?.into()),
        }
    }

    /// Accept the next inbound connection, waiting at most `timeout`.
    ///
    /// `Ok(None)` if `timeout` elapses before a connection arrives.
    pub async fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<DistTransport>, DistError> {
        match self {
            DistListenerHandle::Plain(l) => {
                Ok(l.accept_with_timeout(timeout).await?.map(Into::into))
            }
            DistListenerHandle::Tls(l) => Ok(l.accept_with_timeout(timeout).await?.map(Into::into)),
        }
    }
}

impl From<DistListener> for DistListenerHandle {
    fn from(l: DistListener) -> Self {
        DistListenerHandle::Plain(Box::new(l))
    }
}

impl From<TlsDistListener> for DistListenerHandle {
    fn from(l: TlsDistListener) -> Self {
        DistListenerHandle::Tls(Box::new(l))
    }
}
