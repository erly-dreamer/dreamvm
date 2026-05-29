//! TLS material for node-to-node distribution (v0.5 C5).
//!
//! DREAM's `-proto_dist inet_tls` equivalent: the inter-node handshake and the
//! dist frames run over a TLS-wrapped socket with mutual-TLS node
//! authentication. This module is the DREAM-facing *config seam* -- a
//! [`DistTlsConfig`] carries the PEM paths and verify posture, and builds the
//! `erly-erldist-tls-tokio` initiator ([`TlsConfig`]) and acceptor
//! ([`TlsServerConfig`]) configs the transport consumes.
//!
//! # The B2 seam
//!
//! At C5 the cert/key/CA material reaches the node via a TLS-config *API*
//! ([`DistTlsConfig::mutual_auth`] / [`DistTlsConfig::server_auth`]): the caller
//! supplies PEM paths and a verify posture. When B2 (the `dream.toml` `[dist]`
//! TLS section -> `VmConfig`) merges, it constructs exactly this `DistTlsConfig`
//! from the parsed config and threads it into `DistServer::with_tls` /
//! `DistClient::with_tls`. This module is therefore the single place B2 plugs
//! into -- the transport below never sees raw PEM paths, only the built rustls
//! configs.
//!
//! # Why DREAM builds the rustls configs itself
//!
//! `erly-erldist-tls-tokio` keeps its PEM-loading helpers
//! (`tls_config_*_from_pem_files`) in a private module, so they are not
//! reachable from a downstream crate. DREAM therefore loads the PEM material
//! (via `rustls-pemfile`) and constructs the public `TlsClientMode` /
//! `TlsServerMode` enums directly. This is a small, contained duplication of
//! parsing logic, not a fork of the TLS protocol.
//!
//! # OTP citation
//!
//! `lib/ssl/src/inet_tls_dist.erl`: the TLS distribution module runs the dist
//! handshake over an `ssl:connect` / `ssl:transport_accept` + `ssl:handshake`
//! socket. The `ssl_dist_opts` (`server`/`client` proplists in `sys.config`)
//! carry `certfile` / `keyfile` / `cacertfile` and `verify => verify_peer` /
//! `fail_if_no_peer_cert => true`, which together are OTP's mutual-TLS node
//! authentication. `inet_tls_dist:verify_client/3` / `verify_server/3`
//! (`:482-540`) are the `verify_fun` hooks layered atop the built-in X.509
//! chain validation -- the equivalent of the additional verifier callbacks
//! `erly-erldist-tls-tokio` exposes.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use erly_erldist_tls_tokio::{
    ClientCertVerifier, TlsClientMode, TlsConfig, TlsServerConfig, TlsServerMode, VerifyError,
};
use erly_symbols::NodeName;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::error::DistError;

/// How a node verifies the peer's certificate on a TLS dist connection.
///
/// Mirrors OTP's `ssl_dist_opts` `verify` posture: [`PeerVerifyMode::MutualAuth`]
/// is `verify => verify_peer` + `fail_if_no_peer_cert => true` on both ends
/// (each node presents a cert and verifies the other against the configured CA);
/// [`PeerVerifyMode::ServerAuth`] verifies only the acceptor's cert (one-way
/// TLS, no client-cert auth).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerVerifyMode {
    /// Mutual TLS: both ends present and verify certs against the CA. The
    /// production posture for a clustered DREAM deployment; a peer presenting
    /// no certificate or one not chaining to the configured CA is rejected at
    /// the TLS handshake, before the dist handshake begins.
    MutualAuth,
    /// One-way TLS: the initiator verifies the acceptor's cert; the acceptor
    /// does not require a client cert. Useful where node identity is asserted
    /// by another means (the cookie alone), or for an asymmetric trust model.
    ServerAuth,
}

/// TLS material + verify posture for node-to-node distribution.
///
/// Built from on-disk PEM files (the B2 seam: `dream.toml`'s `[dist]` TLS
/// section produces this). Each node uses the *same* `DistTlsConfig` for both
/// its acceptor (`DistServer`) and its initiator (`DistClient`) sides, so the
/// CA / cert / key are configured once per node.
#[derive(Debug, Clone)]
pub struct DistTlsConfig {
    /// Verify posture (mutual vs one-way).
    mode: PeerVerifyMode,
    /// This node's certificate chain (PEM). Presented on both the acceptor and
    /// (in `MutualAuth`) the initiator side.
    cert_pem: PathBuf,
    /// This node's private key (PEM) matching `cert_pem`.
    key_pem: PathBuf,
    /// The CA bundle (PEM) used to verify the peer's certificate chain. Both
    /// the acceptor's client-cert verifier and the initiator's server-cert
    /// verifier validate against this trust anchor set.
    ca_pem: PathBuf,
}

impl DistTlsConfig {
    /// Mutual-TLS config: both ends present and verify certs against `ca_pem`.
    ///
    /// The production clustered posture. `cert_pem` / `key_pem` are this node's
    /// own material (presented to peers); `ca_pem` is the trust anchor every
    /// legitimate peer's cert must chain to.
    pub fn mutual_auth(
        cert_pem: impl Into<PathBuf>,
        key_pem: impl Into<PathBuf>,
        ca_pem: impl Into<PathBuf>,
    ) -> Self {
        Self {
            mode: PeerVerifyMode::MutualAuth,
            cert_pem: cert_pem.into(),
            key_pem: key_pem.into(),
            ca_pem: ca_pem.into(),
        }
    }

    /// One-way TLS config: peers verify the acceptor's cert; no client-cert
    /// requirement.
    pub fn server_auth(
        cert_pem: impl Into<PathBuf>,
        key_pem: impl Into<PathBuf>,
        ca_pem: impl Into<PathBuf>,
    ) -> Self {
        Self {
            mode: PeerVerifyMode::ServerAuth,
            cert_pem: cert_pem.into(),
            key_pem: key_pem.into(),
            ca_pem: ca_pem.into(),
        }
    }

    /// The configured verify posture.
    pub fn mode(&self) -> PeerVerifyMode {
        self.mode
    }

    /// TLS protocol versions DREAM dist negotiates.
    ///
    /// TLS 1.3 preferred, TLS 1.2 accepted -- matching the cluster target. (OTP
    /// `inet_tls_dist` defaults to TLS 1.2; DREAM also offers 1.3 since both
    /// ends are DREAM/erly under our control.)
    fn versions() -> Vec<&'static rustls::SupportedProtocolVersion> {
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    }

    /// Build the initiator-side ([`DistClient`](crate::client::DistClient))
    /// rustls config: verify the acceptor's cert against the CA, and (in
    /// `MutualAuth`) present this node's own cert.
    pub(crate) fn build_client(&self) -> Result<TlsConfig, DistError> {
        ensure_crypto_provider();
        let root_store = Arc::new(load_ca_store(&self.ca_pem)?);
        let mode = match self.mode {
            PeerVerifyMode::ServerAuth => TlsClientMode::ServerAuth {
                root_store,
                additional_verifier: None,
            },
            PeerVerifyMode::MutualAuth => TlsClientMode::MutualAuth {
                root_store,
                client_cert_chain: load_cert_chain(&self.cert_pem)?,
                client_private_key: load_private_key(&self.key_pem)?,
                additional_verifier: None,
            },
        };
        Ok(TlsConfig {
            mode,
            server_name_override: None,
            allowed_versions: Self::versions(),
            require_ocsp_staple: false,
        })
    }

    /// Build the acceptor-side ([`DistServer`](crate::server::DistServer))
    /// rustls config: always present this node's cert, and (in `MutualAuth`)
    /// require + verify the initiator's client cert against the CA.
    pub(crate) fn build_server(&self) -> Result<TlsServerConfig, DistError> {
        ensure_crypto_provider();
        let mode = match self.mode {
            PeerVerifyMode::ServerAuth => TlsServerMode::ServerAuth,
            PeerVerifyMode::MutualAuth => TlsServerMode::MutualAuth {
                client_cert_store: Arc::new(load_ca_store(&self.ca_pem)?),
                client_cert_verifier: Arc::new(AcceptChainVerified),
            },
        };
        Ok(TlsServerConfig {
            mode,
            server_cert_chain: load_cert_chain(&self.cert_pem)?,
            server_private_key: load_private_key(&self.key_pem)?,
            allowed_versions: Self::versions(),
            ocsp_response: None,
        })
    }
}

/// A client-cert verifier that accepts any certificate which already passed
/// rustls's built-in CA-chain validation.
///
/// rustls's `WebPkiClientVerifier` rejects a peer whose cert does not chain to
/// the configured CA *before* this hook runs, so a wrong-CA / no-cert peer is
/// already refused at that layer -- this is the OTP `verify_fun` seam, which
/// DREAM does not further constrain at C5 (the CA gate is the node-auth check).
/// CN/SAN-to-node-name pinning is a later hardening item.
#[derive(Debug)]
struct AcceptChainVerified;

impl ClientCertVerifier for AcceptChainVerified {
    fn verify(
        &self,
        _peer_cert: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _peer_node: Option<&NodeName>,
    ) -> Result<(), VerifyError> {
        Ok(())
    }
}

/// Install the `ring` rustls `CryptoProvider` as the process default.
///
/// rustls 0.23 requires a process-level `CryptoProvider`; DREAM links `ring`
/// (matching `erly-erldist-tls-tokio`), so install it before building any
/// config that constructs a rustls `ClientConfig`/`ServerConfig` via the
/// version-pinned builder. `install_default` is idempotent (a no-op once set),
/// so calling it on every config build is safe and keeps DREAM -- not ambient
/// crate-feature resolution -- in charge of provider selection. Mirrors the
/// pattern in `dreamvm-bif-ssl::tls`.
fn ensure_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

// ---------------------------------------------------------------------------
// PEM loaders
// ---------------------------------------------------------------------------

fn load_cert_chain(path: &Path) -> Result<Vec<CertificateDer<'static>>, DistError> {
    let data = std::fs::read(path).map_err(|e| io_err(path, e))?;
    let certs = rustls_pemfile::certs(&mut data.as_slice())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| io_err(path, e))?;
    if certs.is_empty() {
        return Err(empty_pem_err(path, "certificate"));
    }
    Ok(certs)
}

fn load_private_key(path: &Path) -> Result<PrivateKeyDer<'static>, DistError> {
    let data = std::fs::read(path).map_err(|e| io_err(path, e))?;
    rustls_pemfile::private_key(&mut data.as_slice())
        .map_err(|e| io_err(path, e))?
        .ok_or_else(|| empty_pem_err(path, "private key"))
}

fn load_ca_store(path: &Path) -> Result<RootCertStore, DistError> {
    let data = std::fs::read(path).map_err(|e| io_err(path, e))?;
    let certs = rustls_pemfile::certs(&mut data.as_slice())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| io_err(path, e))?;
    let mut store = RootCertStore::empty();
    let (added, _ignored) = store.add_parsable_certificates(certs);
    if added == 0 {
        return Err(empty_pem_err(path, "CA certificate"));
    }
    Ok(store)
}

fn io_err(path: &Path, source: std::io::Error) -> DistError {
    DistError::TlsConfig {
        path: path.display().to_string(),
        reason: source.to_string(),
    }
}

fn empty_pem_err(path: &Path, what: &str) -> DistError {
    DistError::TlsConfig {
        path: path.display().to_string(),
        reason: format!("no {what} found in PEM"),
    }
}
