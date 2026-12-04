//! Async `DistListener`: accepts inbound Erlang distribution connections.
//!
//! Created by [`crate::tokio::bind`]. Maintains the EPMD registration for the
//! node's lifetime via an [`EpmdRegistration`] held in the struct.
//!
//! Reference: `lib/kernel/src/inet_tcp_dist.erl` (acceptor loop).

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ::tokio::net::{TcpListener, TcpStream};
use ::tokio::sync::{OwnedSemaphorePermit, Semaphore};
use ::tokio::time;

use crate::HandshakeIdentity;
use erly_epmd::tokio::{EpmdClient, EpmdRegistration, RegisterRequest};
use erly_symbols::NodeName;

use crate::tokio::connection::DistConnection;
use crate::tokio::error::DistTokioError;
use crate::tokio::handshake::run_acceptor_handshake;
use crate::tokio::options::{AcceptDecision, AcceptOptions};

/// A listening Erlang distribution node that accepts incoming connections.
///
/// Created by [`crate::tokio::bind`]. Keeps the EPMD registration alive via the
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
    pub(crate) handshake_permits: Arc<Semaphore>,
}

impl fmt::Debug for DistListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DistListener")
            .field("local", &self.local)
            .field("epmd_port", &self.epmd_port)
            .field(
                "available_handshake_permits",
                &self.handshake_permits.available_permits(),
            )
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

    /// The creation value EPMD assigned to this registration.
    ///
    /// EPMD returns a fresh `creation` in the `ALIVE2_X_RESP` (or the legacy
    /// 16-bit `ALIVE2_RESP`) for every registration of a given node name, so a
    /// restarted node with the same name is distinguishable from its prior
    /// incarnation. [`bind`] adopts this value into the listener's
    /// [`HandshakeIdentity`], so every accepted connection advertises it and the
    /// resulting [`DistConnection::local_creation`] reflects it. This accessor
    /// exposes the same value for a caller that mints local pids, ports, or
    /// refs and must stamp them with the node's creation: the value the external
    /// term encoder writes into the `internal_pid_creation` field of `NEW_PID_EXT`
    /// when encoding a local pid.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/net_kernel.erl` `set_node(Node, Creation)` ->
    /// `erlang:setnode(Node, Creation)` adopts the EPMD-assigned creation as the
    /// node's own; `erts_internal:get_creation()` then returns it for the
    /// handshake (`lib/kernel/src/dist_util.erl` `send_challenge`) and the
    /// external encoding of local identities
    /// (`erts/emulator/beam/external.c` `enc_pid` / `NEW_PID_EXT`).
    pub fn creation(&self) -> u32 {
        self.local.creation()
    }

    /// Finalize the creation every subsequently accepted connection advertises.
    ///
    /// [`bind`] initially adopts EPMD's registration response. A node
    /// coordinator may need to choose a different final creation before the
    /// accept loop starts, for example after resolving a same-name
    /// incarnation collision. Call this before the first `accept*`; each
    /// accepted handshake clones the listener's current local identity.
    pub fn set_creation(&mut self, creation: u32) {
        self.local.set_creation(creation);
    }

    /// Set the accept predicate.
    ///
    /// The predicate is called with the peer's `NodeName` (parsed from the
    /// `send_name` frame) before the challenge handshake. Dynamic-name peers
    /// are checked after `dynamic_name_assigner` chooses the concrete name.
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    ) {
        self.accept_predicate = Arc::from(predicate);
    }

    /// Accept the next incoming connection, waiting indefinitely.
    pub async fn accept(&mut self) -> Result<DistConnection<TcpStream>, DistTokioError> {
        self.accept_handshake().await?.complete().await
    }

    /// Accept the next incoming connection, waiting at most `timeout`.
    ///
    /// Unlike [`accept_handshake`](Self::accept_handshake) (which fails
    /// immediately when all handshake permits are in use), this method waits
    /// up to `timeout` for both a permit to become available AND a TCP
    /// connection to arrive. Returns `Ok(None)` if the deadline elapses
    /// before either is ready.
    ///
    /// This is the right entry point for drivers that want bounded blocking
    /// on a quiet listener without polling in a tight loop.
    pub async fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<DistConnection<TcpStream>>, DistTokioError> {
        // acquire_owned waits until a permit is available; the outer timeout
        // covers the full wait (permit + TCP accept). This is the key
        // difference from accept_handshake, which uses try_acquire_owned and
        // returns TooManyPendingHandshakes immediately when permits are
        // exhausted.
        let handshake = match time::timeout(timeout, self.accept_with_permit()).await {
            Ok(result) => result?,
            Err(_elapsed) => return Ok(None),
        };
        handshake.complete().await.map(Some)
    }

    /// Inner helper for `accept_with_timeout`: acquires a permit via the
    /// blocking semaphore, then accepts the next TCP connection.
    async fn accept_with_permit(&mut self) -> Result<AcceptedDistHandshake, DistTokioError> {
        let permit = Arc::clone(&self.handshake_permits)
            .acquire_owned()
            .await
            .expect("DistListener: semaphore closed unexpectedly");
        let (stream, _peer_addr) = self
            .listener
            .accept()
            .await
            .map_err(DistTokioError::Accept)?;
        // OTP forces TCP_NODELAY on every distribution socket
        // (`inet_tcp_dist.erl:110-115`, `f_setopts_pre_nodeup`) and treats
        // the failure as fatal (`dist_util.erl:542`,
        // `{f_setopts_pre_nodeup_failed, Error}`). TCP-specific: applied here
        // at the listener boundary before the stream enters the generic
        // handshake driver.
        stream
            .set_nodelay(true)
            .map_err(|source| DistTokioError::SocketOption {
                option: "nodelay",
                source,
            })?;
        Ok(AcceptedDistHandshake {
            stream,
            local: self.local.clone(),
            cookie: self.cookie.clone(),
            options: self.options.clone(),
            accept_predicate: Arc::clone(&self.accept_predicate),
            _permit: permit,
        })
    }

    /// Accept the next TCP connection and return a pending handshake object.
    ///
    /// The returned object owns a handshake permit. Returns
    /// [`DistTokioError::TooManyPendingHandshakes`] immediately when all
    /// permits are in use (fail-fast). Callers such as a pool or node supervisor
    /// that want bounded blocking should use
    /// [`accept_with_timeout`](Self::accept_with_timeout) instead.
    pub async fn accept_handshake(&mut self) -> Result<AcceptedDistHandshake, DistTokioError> {
        let permit = Arc::clone(&self.handshake_permits)
            .try_acquire_owned()
            .map_err(|_| DistTokioError::TooManyPendingHandshakes {
                limit: self.options.max_simultaneous_handshakes,
            })?;
        let (stream, _peer_addr) = self
            .listener
            .accept()
            .await
            .map_err(DistTokioError::Accept)?;
        // TCP_NODELAY at the listener boundary; see `accept_with_permit`.
        stream
            .set_nodelay(true)
            .map_err(|source| DistTokioError::SocketOption {
                option: "nodelay",
                source,
            })?;

        Ok(AcceptedDistHandshake {
            stream,
            local: self.local.clone(),
            cookie: self.cookie.clone(),
            options: self.options.clone(),
            accept_predicate: Arc::clone(&self.accept_predicate),
            _permit: permit,
        })
    }
}

// ---------------------------------------------------------------------------
// bind
// ---------------------------------------------------------------------------

/// Bind a distribution listener and register with EPMD.
///
/// Binds a `TcpListener` on `listen_addr` (or any free port when port 0 is
/// specified), registers the node name with the EPMD daemon at
/// `options.epmd_address`, and returns a [`DistListener`].
///
/// # Registration
///
/// The EPMD registration is kept alive for the `DistListener`'s lifetime.
/// `Drop` closes the registration socket, which causes EPMD to unregister
/// the node.
///
/// Validates `options` and the cookie's Latin-1 representation before any
/// I/O, so a listener that could never complete a handshake is neither bound
/// nor registered with EPMD.
pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: AcceptOptions,
) -> Result<DistListener, DistTokioError> {
    options.validate()?;
    validate_listener_cookie(cookie)?;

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
        node_type: erly_epmd::tokio::NodeType::Normal,
        protocol: erly_epmd::tokio::Protocol::TcpIpv4,
        highest_version: erly_epmd::tokio::OUR_DIST_HIGH,
        lowest_version: erly_epmd::tokio::OUR_DIST_LOW,
        extra: vec![],
    };

    let epmd_reg = epmd_client
        .register(&request)
        .await
        .map_err(DistTokioError::EpmdRegister)?;

    // Adopt the EPMD-assigned creation into the local identity. EPMD hands back
    // a fresh creation on every registration of a node name; the node must use
    // it as its own creation so that pids/ports/refs it mints carry the current
    // incarnation's value and a peer can tell a stale reference (from a prior
    // incarnation of the same node name) apart from a live one. This mirrors
    // OTP's `net_kernel:set_node(Node, Creation)` ->
    // `erlang:setnode(Node, Creation)`, which sets the node's creation to the
    // value `erl_epmd:register_node/3` returned. The caller's `local.creation`
    // (typically a placeholder, since the assigned value is unknown until after
    // registration) is overwritten here.
    let mut local = local.clone();
    local.set_creation(epmd_reg.creation());

    let handshake_permits = Arc::new(Semaphore::new(options.max_simultaneous_handshakes as usize));

    Ok(DistListener {
        listener,
        local,
        cookie: cookie.to_owned(),
        options,
        epmd_reg,
        epmd_port: actual_port,
        accept_predicate: Arc::new(|_| AcceptDecision::Accept),
        handshake_permits,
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
    validate_listener_cookie(cookie)?;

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

    let handshake_permits = Arc::new(Semaphore::new(options.max_simultaneous_handshakes as usize));

    Ok(DistListenerNoEpmd {
        listener,
        local: local.clone(),
        cookie: cookie.to_owned(),
        options,
        actual_port,
        accept_predicate: Arc::new(|_| AcceptDecision::Accept),
        handshake_permits,
    })
}

/// Reject a cookie that has no Latin-1 encoding, and so no OTP digest.
fn validate_listener_cookie(cookie: &str) -> Result<(), DistTokioError> {
    match cookie.chars().find(|ch| u32::from(*ch) > 0xFF) {
        Some(ch) => Err(DistTokioError::CookieNotLatin1 {
            codepoint: u32::from(ch),
        }),
        None => Ok(()),
    }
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
    pub(crate) handshake_permits: Arc<Semaphore>,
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
    ///
    /// The predicate is called with static peers before the challenge
    /// handshake and with dynamic-name peers after `dynamic_name_assigner`
    /// chooses the concrete name.
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    ) {
        self.accept_predicate = Arc::from(predicate);
    }

    /// The creation counter every accepted connection will advertise.
    ///
    /// See [`DistListener::creation`] for the full role. On the no-EPMD path
    /// the value starts as whatever [`bind_without_epmd`]'s caller supplied
    /// (a bind-time placeholder when EPMD is managed externally); a custom
    /// `-epmd_module` registration adopts the registrar's assigned creation
    /// via [`set_creation`](Self::set_creation).
    pub fn creation(&self) -> u32 {
        self.local.creation()
    }

    /// Adopt the creation assigned by an external registrar.
    ///
    /// [`bind_without_epmd`] cannot reach a real EPMD, so the listener is
    /// bound with a placeholder creation. When distribution runs under a
    /// custom `-epmd_module`, the module's `register_node/3` returns the
    /// authoritative `{ok, Creation}`; stamping it here makes every
    /// subsequently-accepted inbound handshake advertise the registered
    /// creation instead of the placeholder, matching the EPMD-backed
    /// [`bind`] path (which adopts it internally at registration time).
    ///
    /// Must be called BEFORE the accept loop consumes `local`; each
    /// `accept*` clones `self.local` into the handshake, so a later change
    /// only affects connections accepted after the call.
    ///
    /// # OTP citation
    ///
    /// `lib/kernel/src/net_kernel.erl` `set_node(Node, Creation)` adopts the
    /// creation the EPMD callback (`erl_epmd:register_node/3`, or the
    /// `-epmd_module` replacement) returned; `erts_internal:get_creation()`
    /// then serves it to `dist_util:send_challenge` and the external term
    /// encoder (`NEW_PID_EXT`).
    pub fn set_creation(&mut self, creation: u32) {
        self.local.set_creation(creation);
    }

    /// Accept the next incoming connection.
    pub async fn accept(&mut self) -> Result<DistConnection<TcpStream>, DistTokioError> {
        self.accept_handshake().await?.complete().await
    }

    /// Accept the next incoming connection, waiting at most `timeout`.
    ///
    /// Unlike [`accept_handshake`](Self::accept_handshake) (which fails
    /// immediately when all handshake permits are in use), this method waits
    /// up to `timeout` for both a permit to become available AND a TCP
    /// connection to arrive. Returns `Ok(None)` if the deadline elapses
    /// before either is ready.
    pub async fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<DistConnection<TcpStream>>, DistTokioError> {
        let handshake = match time::timeout(timeout, self.accept_with_permit()).await {
            Ok(result) => result?,
            Err(_elapsed) => return Ok(None),
        };
        handshake.complete().await.map(Some)
    }

    /// Inner helper for `accept_with_timeout`: acquires a permit via the
    /// blocking semaphore, then accepts the next TCP connection.
    async fn accept_with_permit(&mut self) -> Result<AcceptedDistHandshake, DistTokioError> {
        let permit = Arc::clone(&self.handshake_permits)
            .acquire_owned()
            .await
            .expect("DistListenerNoEpmd: semaphore closed unexpectedly");
        let (stream, _peer_addr) = self
            .listener
            .accept()
            .await
            .map_err(DistTokioError::Accept)?;
        // TCP_NODELAY at the listener boundary; see DistListener counterpart.
        stream
            .set_nodelay(true)
            .map_err(|source| DistTokioError::SocketOption {
                option: "nodelay",
                source,
            })?;
        Ok(AcceptedDistHandshake {
            stream,
            local: self.local.clone(),
            cookie: self.cookie.clone(),
            options: self.options.clone(),
            accept_predicate: Arc::clone(&self.accept_predicate),
            _permit: permit,
        })
    }

    /// Accept the next TCP connection and return a pending handshake object.
    ///
    /// Returns [`DistTokioError::TooManyPendingHandshakes`] immediately when
    /// all permits are in use (fail-fast).
    pub async fn accept_handshake(&mut self) -> Result<AcceptedDistHandshake, DistTokioError> {
        let permit = Arc::clone(&self.handshake_permits)
            .try_acquire_owned()
            .map_err(|_| DistTokioError::TooManyPendingHandshakes {
                limit: self.options.max_simultaneous_handshakes,
            })?;
        let (stream, _peer_addr) = self
            .listener
            .accept()
            .await
            .map_err(DistTokioError::Accept)?;
        // TCP_NODELAY at the listener boundary; see DistListener counterpart.
        stream
            .set_nodelay(true)
            .map_err(|source| DistTokioError::SocketOption {
                option: "nodelay",
                source,
            })?;

        Ok(AcceptedDistHandshake {
            stream,
            local: self.local.clone(),
            cookie: self.cookie.clone(),
            options: self.options.clone(),
            accept_predicate: Arc::clone(&self.accept_predicate),
            _permit: permit,
        })
    }
}

/// A TCP connection accepted by a dist listener whose handshake has not yet
/// completed.
pub struct AcceptedDistHandshake {
    stream: ::tokio::net::TcpStream,
    local: HandshakeIdentity,
    cookie: String,
    options: AcceptOptions,
    accept_predicate: Arc<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    _permit: OwnedSemaphorePermit,
}

impl AcceptedDistHandshake {
    /// Complete the dist acceptor handshake.
    pub async fn complete(self) -> Result<DistConnection<TcpStream>, DistTokioError> {
        run_acceptor_handshake(
            self.stream,
            &self.local,
            &self.cookie,
            &self.options,
            self.accept_predicate.as_ref(),
        )
        .await
    }
}
