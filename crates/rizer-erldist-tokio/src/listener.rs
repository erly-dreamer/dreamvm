//! Async `DistListener` -- accepts inbound Erlang distribution connections.
//!
//! Created by [`crate::bind`]. Maintains the EPMD registration for the
//! node's lifetime via an [`EpmdRegistration`] held in the struct.
//!
//! Reference: `lib/kernel/src/inet_tcp_dist.erl` (acceptor loop).

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpListener;
use tokio::time;

use rizer_epmd_tokio::{EpmdClient, EpmdRegistration, RegisterRequest};
use rizer_erldist::HandshakeIdentity;
use rizer_symbols::NodeName;

use crate::connection::DistConnection;
use crate::error::DistTokioError;
use crate::handshake::run_acceptor_handshake;
use crate::options::{AcceptDecision, AcceptOptions};

/// A listening Erlang distribution node that accepts incoming connections.
///
/// Created by [`crate::bind`]. Keeps the EPMD registration alive via the
/// held [`EpmdRegistration`]; dropping `DistListener` deregisters the node.
///
/// Drive via [`DistListener::accept`] or [`DistListener::accept_with_timeout`].
pub struct DistListener {
    pub(crate) listener: TcpListener,
    pub(crate) local: HandshakeIdentity,
    pub(crate) cookie: String,
    pub(crate) options: AcceptOptions,
    /// Kept alive to maintain the EPMD registration.
    #[allow(dead_code)]
    pub(crate) epmd_reg: EpmdRegistration,
    pub(crate) epmd_port: u16,
    pub(crate) accept_predicate: Arc<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    pub(crate) pending_handshakes: u32,
}

impl fmt::Debug for DistListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DistListener")
            .field("local", &self.local)
            .field("epmd_port", &self.epmd_port)
            .field("pending_handshakes", &self.pending_handshakes)
            .finish_non_exhaustive()
    }
}

impl DistListener {
    /// The local address the listener is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("DistListener: listener still bound")
    }

    /// The port registered with EPMD.
    pub fn epmd_registered_port(&self) -> u16 {
        self.epmd_port
    }

    /// Set the accept predicate.
    ///
    /// The predicate is called with the peer's `NodeName` (parsed from the
    /// `send_name` frame) before the challenge handshake.
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    ) {
        self.accept_predicate = Arc::from(predicate);
    }

    /// Accept the next incoming connection, waiting indefinitely.
    pub async fn accept(&mut self) -> Result<DistConnection, DistTokioError> {
        self.accept_with_timeout_inner(None).await
    }

    /// Accept the next incoming connection, waiting at most `timeout`.
    ///
    /// Returns `Ok(None)` if `timeout` elapses before a connection arrives.
    pub async fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<DistConnection>, DistTokioError> {
        match time::timeout(timeout, self.accept_with_timeout_inner(None)).await {
            Ok(result) => result.map(Some),
            Err(_elapsed) => Ok(None),
        }
    }

    async fn accept_with_timeout_inner(
        &mut self,
        _explicit_timeout: Option<Duration>,
    ) -> Result<DistConnection, DistTokioError> {
        if self.pending_handshakes >= self.options.max_simultaneous_handshakes {
            // Busy-wait is wrong but the contract is per-call serial accept;
            // rizer-node-tokio will spawn one task per accept. Returning an
            // error here lets the caller retry or back off.
            return Err(DistTokioError::InvalidConfig {
                reason: "too many simultaneous handshakes; caller should retry",
            });
        }

        self.pending_handshakes += 1;
        let result = self.run_accept().await;
        self.pending_handshakes = self.pending_handshakes.saturating_sub(1);
        result
    }

    async fn run_accept(&mut self) -> Result<DistConnection, DistTokioError> {
        let (stream, _peer_addr) = self
            .listener
            .accept()
            .await
            .map_err(DistTokioError::Accept)?;

        let predicate = Arc::clone(&self.accept_predicate);
        run_acceptor_handshake(
            stream,
            &self.local,
            &self.cookie,
            &self.options,
            predicate.as_ref(),
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// bind
// ---------------------------------------------------------------------------

/// Bind a distribution listener and register with EPMD.
///
/// Binds a `TcpListener` on `options.listen_addr` (or any free port when
/// port 0 is specified), registers the node name with the EPMD daemon at
/// `options.epmd_address`, and returns a [`DistListener`].
///
/// # Registration
///
/// The EPMD registration is kept alive for the `DistListener`'s lifetime.
/// `Drop` closes the registration socket, which causes EPMD to unregister
/// the node.
pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: AcceptOptions,
) -> Result<DistListener, DistTokioError> {
    options.validate()?;

    let listener = TcpListener::bind(listen_addr)
        .await
        .map_err(|e| DistTokioError::Bind {
            addr: listen_addr,
            source: e,
        })?;

    let actual_port = listener
        .local_addr()
        .map_err(|e| DistTokioError::Bind {
            addr: listen_addr,
            source: e,
        })?
        .port();

    let epmd_client = EpmdClient::new(options.epmd_address);
    let request = RegisterRequest {
        name: local.node_name.name().to_owned(),
        port: actual_port,
        node_type: rizer_epmd_tokio::NodeType::Normal,
        protocol: rizer_epmd_tokio::Protocol::TcpIpv4,
        highest_version: rizer_epmd_tokio::OUR_DIST_HIGH,
        lowest_version: rizer_epmd_tokio::OUR_DIST_LOW,
        extra: vec![],
    };

    let epmd_reg = epmd_client
        .register(&request)
        .await
        .map_err(DistTokioError::EpmdRegister)?;

    Ok(DistListener {
        listener,
        local: local.clone(),
        cookie: cookie.to_owned(),
        options,
        epmd_reg,
        epmd_port: actual_port,
        accept_predicate: Arc::new(|_| AcceptDecision::Accept),
        pending_handshakes: 0,
    })
}

/// Bind a distribution listener **without** EPMD registration.
///
/// Useful for testing or for nodes that manage EPMD registration externally.
/// The returned `DistListener`'s `epmd_registered_port()` returns the actual
/// bound port, but no registration exists.
///
/// **Not intended for production use** unless EPMD is managed externally.
#[doc(hidden)]
pub async fn bind_without_epmd(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: AcceptOptions,
) -> Result<DistListenerNoEpmd, DistTokioError> {
    options.validate()?;

    let listener = TcpListener::bind(listen_addr)
        .await
        .map_err(|e| DistTokioError::Bind {
            addr: listen_addr,
            source: e,
        })?;

    let actual_port = listener
        .local_addr()
        .map_err(|e| DistTokioError::Bind {
            addr: listen_addr,
            source: e,
        })?
        .port();

    Ok(DistListenerNoEpmd {
        listener,
        local: local.clone(),
        cookie: cookie.to_owned(),
        options,
        actual_port,
        accept_predicate: Arc::new(|_| AcceptDecision::Accept),
        pending_handshakes: 0,
    })
}

/// A distribution listener without an EPMD registration.
///
/// Created by [`bind_without_epmd`]. Useful for testing or external EPMD management.
pub struct DistListenerNoEpmd {
    pub(crate) listener: TcpListener,
    pub(crate) local: HandshakeIdentity,
    pub(crate) cookie: String,
    pub(crate) options: AcceptOptions,
    pub(crate) actual_port: u16,
    pub(crate) accept_predicate: Arc<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    pub(crate) pending_handshakes: u32,
}

impl DistListenerNoEpmd {
    /// The local address the listener is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("DistListenerNoEpmd: listener still bound")
    }

    /// The actual port bound.
    pub fn listen_port(&self) -> u16 {
        self.actual_port
    }

    /// Set the accept predicate.
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    ) {
        self.accept_predicate = Arc::from(predicate);
    }

    /// Accept the next incoming connection.
    pub async fn accept(&mut self) -> Result<DistConnection, DistTokioError> {
        self.pending_handshakes += 1;
        let result = self.run_accept().await;
        self.pending_handshakes = self.pending_handshakes.saturating_sub(1);
        result
    }

    async fn run_accept(&mut self) -> Result<DistConnection, DistTokioError> {
        let (stream, _peer_addr) = self
            .listener
            .accept()
            .await
            .map_err(DistTokioError::Accept)?;

        let predicate = Arc::clone(&self.accept_predicate);
        run_acceptor_handshake(
            stream,
            &self.local,
            &self.cookie,
            &self.options,
            predicate.as_ref(),
        )
        .await
    }
}
