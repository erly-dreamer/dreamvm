//! QUIC distribution listeners (`QuicDistListener` with EPMD registration and
//! `QuicDistListenerNoEpmd` for direct UDP addressing).

use std::fmt;
use std::net::SocketAddr;
use std::sync::Arc;

use crate::HandshakeIdentity;
use crate::tokio::tls::ClientCertVerifier;
use erly_epmd::tokio::{EpmdClient, EpmdRegistration, RegisterRequest};

use crate::tokio::quic::config::{QuicAcceptOptions, build_quic_server_config};
use crate::tokio::quic::connection::QuicDistConnection;
use crate::tokio::quic::error::QuicDistError;
use crate::tokio::quic::handshake::run_acceptor_handshake;

/// A listening multi-stream QUIC Erlang distribution node registered with EPMD.
pub struct QuicDistListener {
    inner: QuicDistListenerNoEpmd,
    #[allow(dead_code)]
    epmd_reg: EpmdRegistration,
    epmd_port: u16,
}

impl fmt::Debug for QuicDistListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicDistListener")
            .field("local", &self.inner.local)
            .field("local_addr", &self.local_addr())
            .field("epmd_port", &self.epmd_port)
            .finish_non_exhaustive()
    }
}

impl QuicDistListener {
    /// Bound local UDP socket address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.inner.local_addr()
    }

    /// Port registered with EPMD.
    #[must_use]
    pub fn epmd_registered_port(&self) -> u16 {
        self.epmd_port
    }

    /// Current local creation value advertised to accepted peers.
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.inner.creation()
    }

    /// Override the creation value advertised to subsequently accepted peers.
    pub fn set_creation(&mut self, creation: u32) {
        self.inner.set_creation(creation);
    }

    /// Accept the next incoming multi-stream QUIC distribution connection.
    pub async fn accept(&mut self) -> Result<QuicDistConnection, QuicDistError> {
        self.inner.accept().await
    }
}

/// A listening multi-stream QUIC Erlang distribution endpoint without EPMD
/// registration (used by direct-address clusters and loopback integration tests).
pub struct QuicDistListenerNoEpmd {
    endpoint: quinn::Endpoint,
    pub(crate) local: HandshakeIdentity,
    cookie: String,
    options: QuicAcceptOptions,
    post_handshake_verifier: Option<Arc<dyn ClientCertVerifier>>,
}

impl fmt::Debug for QuicDistListenerNoEpmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuicDistListenerNoEpmd")
            .field("local", &self.local)
            .field("local_addr", &self.local_addr())
            .finish_non_exhaustive()
    }
}

impl Drop for QuicDistListenerNoEpmd {
    fn drop(&mut self) {
        // Stop accepting new QUIC handshakes while keeping already-accepted
        // `QuicDistConnection`s alive on the shared UDP endpoint driver.
        self.endpoint.set_server_config(None);
    }
}

impl QuicDistListenerNoEpmd {
    /// Bound local UDP socket address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.endpoint
            .local_addr()
            .expect("QuicDistListenerNoEpmd endpoint remains bound")
    }

    /// Current local creation value advertised to accepted peers.
    #[must_use]
    pub fn creation(&self) -> u32 {
        self.local.creation()
    }

    /// Override the creation value advertised to subsequently accepted peers.
    pub fn set_creation(&mut self, creation: u32) {
        self.local.set_creation(creation);
    }

    /// Accept the next incoming multi-stream QUIC distribution connection,
    /// verifying TLS 1.3 credentials, Stream 0 distribution handshake, and
    /// post-handshake client-certificate CN/SAN pinning when configured.
    pub async fn accept(&mut self) -> Result<QuicDistConnection, QuicDistError> {
        let incoming = self.endpoint.accept().await.ok_or(QuicDistError::Closed)?;
        let connecting = incoming.accept()?;
        run_acceptor_handshake(
            self.endpoint.clone(),
            connecting,
            &self.local,
            &self.cookie,
            &self.options,
            self.post_handshake_verifier.as_ref(),
        )
        .await
    }
}

/// Bind a QUIC UDP listener at `listen_addr` and register the node's port with EPMD.
pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: QuicAcceptOptions,
) -> Result<QuicDistListener, QuicDistError> {
    let mut inner = bind_without_epmd(local, cookie, listen_addr, options).await?;
    let bound_port = inner.local_addr().port();

    let epmd = EpmdClient::new(inner.options.epmd_address);
    let req = RegisterRequest::new(local.node_name.name(), bound_port);
    let reg = epmd
        .register(&req)
        .await
        .map_err(QuicDistError::EpmdRegister)?;
    inner.set_creation(reg.creation());

    Ok(QuicDistListener {
        inner,
        epmd_reg: reg,
        epmd_port: bound_port,
    })
}

/// Bind a QUIC UDP listener at `listen_addr` without contacting EPMD.
pub async fn bind_without_epmd(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: QuicAcceptOptions,
) -> Result<QuicDistListenerNoEpmd, QuicDistError> {
    options.validate()?;
    let (server_cfg, post_handshake_verifier) =
        build_quic_server_config(&options.tls, &options.transport)?;
    let endpoint = quinn::Endpoint::server(server_cfg, listen_addr).map_err(|source| {
        QuicDistError::EndpointBind {
            addr: listen_addr,
            source,
        }
    })?;

    Ok(QuicDistListenerNoEpmd {
        endpoint,
        local: local.clone(),
        cookie: cookie.to_owned(),
        options,
        post_handshake_verifier,
    })
}
