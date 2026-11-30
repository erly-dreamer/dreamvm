use std::fmt;
use std::net::{SocketAddr, TcpListener};
use std::time::Duration;

use crate::HandshakeIdentity;
use erly_symbols::NodeName;

use crate::blocking::connection::DistConnection;
use crate::blocking::error::DistBlockingError;
use crate::blocking::events::TimeoutStage;
use crate::blocking::handshake::run_acceptor_handshake_inner;
use crate::blocking::internal::{
    accept_before_deadline, deadline_after, is_timeout_error, validate_cookie,
};
use crate::blocking::options::{AcceptDecision, AcceptOptions};
use crate::check_ip::check_ip_for_peer_with_provider;

/// A listening Erlang distribution node that accepts incoming connections.
///
/// Created by [`crate::blocking::bind`]. Keeps the EPMD registration alive via the
/// held [`EpmdRegistration`](erly_epmd::blocking::EpmdRegistration); dropping `DistListener` deregisters the node.
///
/// Drive via [`DistListener::accept`] or [`DistListener::accept_with_timeout`].
pub struct DistListener {
    pub(crate) listener: TcpListener,
    pub(crate) local: HandshakeIdentity,
    pub(crate) cookie: String,
    pub(crate) options: AcceptOptions,
    /// Kept alive to maintain the EPMD registration.
    #[allow(dead_code)]
    pub(crate) epmd_reg: erly_epmd::blocking::EpmdRegistration,
    pub(crate) epmd_port: u16,
    pub(crate) accept_predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
}

impl fmt::Debug for DistListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DistListener")
            .field("local", &self.local)
            .field("epmd_port", &self.epmd_port)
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
    /// `send_name` frame) before any challenge handshake. Return one of
    /// the [`AcceptDecision`] variants to control what happens.
    ///
    /// Default: always [`AcceptDecision::Accept`].
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    ) {
        self.accept_predicate = predicate;
    }

    /// Accept the next incoming connection, waiting without a practical
    /// time bound: the arrival deadline is capped at the ~10-year horizon
    /// `deadline_after` substitutes when the requested duration overflows
    /// `Instant`'s representable range. The handshake that follows arrival
    /// has its own per-operation socket timeouts; see
    /// [`Self::accept_with_timeout`].
    pub fn accept(&mut self) -> Result<DistConnection, DistBlockingError> {
        self.accept_with_timeout(Duration::from_secs(u64::MAX / 2))
    }

    /// Accept the next incoming connection, waiting at most `timeout` for
    /// the TCP connection to arrive.
    ///
    /// The timeout bounds the arrival wait only. After a connection arrives,
    /// IP admission, the accept predicate, and the handshake run to
    /// completion under their own bounds: each handshake read and write is
    /// covered by [`AcceptOptions::handshake_timeout`], and the caller hooks
    /// own their duration.
    ///
    /// Returns `Err(Timeout { AcceptHandshakeRead })` if no connection arrives
    /// within the timeout.
    pub fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<DistConnection, DistBlockingError> {
        // Both accept methods take `&mut self`, so at most one accept is
        // ever in flight per listener; the configuration can still disable
        // acceptance outright.
        if self.options.max_simultaneous_handshakes == 0 {
            return Err(DistBlockingError::TooManyPendingHandshakes { limit: 0 });
        }

        self.run_accept(timeout)
    }

    fn run_accept(&self, timeout: Duration) -> Result<DistConnection, DistBlockingError> {
        let deadline = deadline_after(timeout);
        let (stream, peer_addr) =
            accept_before_deadline(&self.listener, deadline).map_err(|source| {
                if is_timeout_error(&source) {
                    DistBlockingError::Timeout {
                        stage: TimeoutStage::AcceptHandshakeRead,
                    }
                } else {
                    DistBlockingError::Accept { source }
                }
            })?;

        if self.options.check_ip
            && !check_ip_for_peer_with_provider(
                peer_addr.ip(),
                self.options.iface_provider.as_ref(),
            )
        {
            return Err(DistBlockingError::PeerOutsideLocalSubnet {
                peer: peer_addr.ip(),
            });
        }

        // Share the single canonical acceptor implementation with
        // DistListenerNoEpmd so flag accumulation, cookie validation,
        // timeout stages, and remainder handling cannot drift.
        run_acceptor_handshake_inner(
            stream,
            &self.local,
            &self.cookie,
            &self.options,
            &self.accept_predicate,
        )
    }
}

/// Start a listening Erlang distribution node.
///
/// Binds `addr`, registers with EPMD, and returns a [`DistListener`].
/// The `DistListener` keeps the EPMD registration alive; dropping it
/// deregisters the node.
///
/// Validates `options` and the cookie's Latin-1 representation before any
/// I/O, so a listener that could never complete a handshake is neither bound
/// nor registered with EPMD.
pub fn bind(
    addr: SocketAddr,
    local: HandshakeIdentity,
    cookie: String,
    options: AcceptOptions,
) -> Result<DistListener, DistBlockingError> {
    options.validate()?;
    validate_cookie(&cookie)?;

    let listener =
        TcpListener::bind(addr).map_err(|source| DistBlockingError::Bind { addr, source })?;
    let actual_port = listener
        .local_addr()
        .map_err(|source| DistBlockingError::Bind { addr, source })?
        .port();

    let req =
        erly_epmd::blocking::RegisterRequest::new(local.node_name.name().to_owned(), actual_port);
    let epmd_reg = erly_epmd::blocking::register(&req, &options.epmd)
        .map_err(|source| DistBlockingError::EpmdRegister { source })?;

    Ok(DistListener {
        listener,
        local,
        cookie,
        epmd_port: actual_port,
        options,
        epmd_reg,
        accept_predicate: Box::new(|_| AcceptDecision::Accept),
    })
}

/// Test helper: bind without EPMD registration.
///
/// The public surface is always [`bind`]. This variant exists solely for
/// unit tests that need an acceptor without a running EPMD daemon.
///
/// **Not intended for production use.**
#[doc(hidden)]
pub fn bind_without_epmd(
    addr: SocketAddr,
    local: HandshakeIdentity,
    cookie: String,
    options: AcceptOptions,
) -> Result<DistListenerNoEpmd, DistBlockingError> {
    options.validate()?;
    validate_cookie(&cookie)?;

    let listener =
        TcpListener::bind(addr).map_err(|source| DistBlockingError::Bind { addr, source })?;
    let epmd_port = listener
        .local_addr()
        .map_err(|source| DistBlockingError::Bind { addr, source })?
        .port();

    Ok(DistListenerNoEpmd {
        listener,
        local,
        cookie,
        options,
        epmd_port,
        accept_predicate: Box::new(|_| AcceptDecision::Accept),
    })
}

/// Test-only listener variant without EPMD registration.
///
/// Returned by [`bind_without_epmd`]. Exposes the same accept interface as
/// [`DistListener`] but does not hold an [`EpmdRegistration`].
#[doc(hidden)]
pub struct DistListenerNoEpmd {
    listener: TcpListener,
    local: HandshakeIdentity,
    cookie: String,
    options: AcceptOptions,
    epmd_port: u16,
    accept_predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
}

impl fmt::Debug for DistListenerNoEpmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DistListenerNoEpmd")
            .field("local", &self.local)
            .field("epmd_port", &self.epmd_port)
            .finish_non_exhaustive()
    }
}

impl DistListenerNoEpmd {
    /// The local address the listener is bound to.
    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("DistListenerNoEpmd: listener still bound")
    }

    /// The port that would be registered with EPMD.
    pub fn epmd_registered_port(&self) -> u16 {
        self.epmd_port
    }

    /// Set the accept predicate.
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    ) {
        self.accept_predicate = predicate;
    }

    /// Accept the next incoming connection, waiting without a practical
    /// time bound: the arrival deadline is capped at the ~10-year horizon
    /// `deadline_after` substitutes for durations `Instant` cannot
    /// represent. The handshake that follows arrival has its own
    /// per-operation socket timeouts; see [`Self::accept_with_timeout`].
    pub fn accept(&mut self) -> Result<DistConnection, DistBlockingError> {
        self.accept_with_timeout(Duration::from_secs(u64::MAX / 2))
    }

    /// Accept the next incoming connection, waiting at most `timeout` for
    /// the TCP connection to arrive.
    ///
    /// As in [`DistListener::accept_with_timeout`], the timeout bounds the
    /// arrival wait only; after arrival the handshake proceeds under
    /// [`AcceptOptions::handshake_timeout`] per socket operation.
    pub fn accept_with_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<DistConnection, DistBlockingError> {
        if self.options.max_simultaneous_handshakes == 0 {
            return Err(DistBlockingError::TooManyPendingHandshakes { limit: 0 });
        }

        self.run_accept(timeout)
    }

    fn run_accept(&self, timeout: Duration) -> Result<DistConnection, DistBlockingError> {
        let deadline = deadline_after(timeout);
        let (stream, peer_addr) =
            accept_before_deadline(&self.listener, deadline).map_err(|source| {
                if is_timeout_error(&source) {
                    DistBlockingError::Timeout {
                        stage: TimeoutStage::AcceptHandshakeRead,
                    }
                } else {
                    DistBlockingError::Accept { source }
                }
            })?;

        if self.options.check_ip
            && !check_ip_for_peer_with_provider(
                peer_addr.ip(),
                self.options.iface_provider.as_ref(),
            )
        {
            return Err(DistBlockingError::PeerOutsideLocalSubnet {
                peer: peer_addr.ip(),
            });
        }

        // Delegate to a shared helper using the same logic as DistListener.
        run_acceptor_handshake_inner(
            stream,
            &self.local,
            &self.cookie,
            &self.options,
            &self.accept_predicate,
        )
    }
}
