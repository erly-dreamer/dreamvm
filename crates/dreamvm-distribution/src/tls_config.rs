//! TLS material for node-to-node distribution (v0.5 C5 + v0.6 CN/SAN pin).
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
//!
//! # CN/SAN pinning (v0.6)
//!
//! CA verification alone proves "this cert was issued by our CA". It does
//! *not* prove "this cert was issued for the specific node I am connecting
//! to". Without CN/SAN pinning, any node holding a CA-issued cert can
//! impersonate any cluster member. [`DistTlsConfig::node_name_pin`] enables
//! (default `true`) the additional verifier from [`cn_san_verifier`] that
//! checks the peer's cert CN/SAN against the expected node host. Setting
//! `node_name_pin = false` in `dream.toml`'s `[tls]` section disables the
//! pin with a one-time `tracing::warn!` at handshake time, to support
//! legacy deployments that share a single wildcard cert across all nodes.
//!
//! [`cn_san_verifier`]: crate::cn_san_verifier

use std::path::{Path, PathBuf};
use std::sync::Arc;

use erly_erldist_tls_tokio::{TlsClientMode, TlsConfig, TlsServerConfig, TlsServerMode};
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
///
/// # CN/SAN pinning (v0.6)
///
/// [`node_name_pin`](Self::node_name_pin) controls whether the peer's cert
/// Common Name (CN) or Subject Alternative Name (SAN) DNS entries are checked
/// against the expected node host at TLS handshake time. Default: `true`.
/// Set to `false` (via [`DistTlsConfig::with_node_name_pin`]) for legacy
/// deployments that share a wildcard cert -- a `tracing::warn!` is emitted
/// once per handshake to flag the reduced security posture.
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
    /// When `true` (the default), enforce that the peer's cert CN/SAN DNS
    /// entries match the expected node host at TLS handshake time. Prevents
    /// cert impersonation: any node holding a valid CA cert for a different
    /// node is rejected before the dist handshake begins.
    ///
    /// Set to `false` only for legacy deployments that cannot issue per-node
    /// certs. A `tracing::warn!` is emitted once per handshake when disabled
    /// so the reduced security posture is visible in logs.
    ///
    /// OTP ref: `inet_tls_dist.erl verify_fun` semantics -- OTP's
    /// `verify_client/3` and `verify_server/3` are the analogous hooks.
    node_name_pin: bool,
}

impl DistTlsConfig {
    /// Mutual-TLS config: both ends present and verify certs against `ca_pem`.
    ///
    /// The production clustered posture. `cert_pem` / `key_pem` are this node's
    /// own material (presented to peers); `ca_pem` is the trust anchor every
    /// legitimate peer's cert must chain to.
    ///
    /// CN/SAN pinning is **enabled** by default. Use
    /// [`with_node_name_pin(false)`](Self::with_node_name_pin) only if the
    /// deployment shares a wildcard cert across all nodes.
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
            node_name_pin: true,
        }
    }

    /// One-way TLS config: peers verify the acceptor's cert; no client-cert
    /// requirement.
    ///
    /// CN/SAN pinning is **enabled** by default (applied to the server cert
    /// the initiator verifies).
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
            node_name_pin: true,
        }
    }

    /// Override the CN/SAN pinning setting (default `true`).
    ///
    /// Pass `false` to disable the pin for legacy deployments. A
    /// `tracing::warn!` is emitted once per handshake when disabled.
    ///
    /// # Security note
    ///
    /// Disabling the pin means CA verification is the only node-identity
    /// check: any node holding a valid CA-issued cert can connect as any
    /// cluster member. Enable the pin whenever per-node certs are available.
    pub fn with_node_name_pin(mut self, enabled: bool) -> Self {
        self.node_name_pin = enabled;
        self
    }

    /// The configured verify posture.
    pub fn mode(&self) -> PeerVerifyMode {
        self.mode
    }

    /// Whether CN/SAN-to-node-name pinning is enabled.
    pub fn node_name_pin(&self) -> bool {
        self.node_name_pin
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
    ///
    /// When `node_name_pin` is `true`, a [`ServerSidePinVerifier`] is injected
    /// as `additional_verifier` so the acceptor's cert CN/SAN is checked
    /// against the expected node host. When `false`, a `tracing::warn!` flags
    /// the reduced security posture.
    pub(crate) fn build_client(&self) -> Result<TlsConfig, DistError> {
        use crate::cn_san_verifier::ServerSidePinVerifier;

        ensure_crypto_provider();

        let additional_verifier: Option<Arc<dyn erly_erldist_tls_tokio::ServerCertVerifier>> =
            if self.node_name_pin {
                Some(Arc::new(ServerSidePinVerifier))
            } else {
                tracing::warn!(
                    "TLS dist: node_name_pin = false -- CN/SAN-to-node-name check is DISABLED. \
                     Any node with a CA-issued cert can connect as any cluster member. \
                     OTP ref: inet_tls_dist.erl verify_fun. Enable pin for production safety."
                );
                None
            };

        let root_store = Arc::new(load_ca_store(&self.ca_pem)?);
        let mode = match self.mode {
            PeerVerifyMode::ServerAuth => TlsClientMode::ServerAuth {
                root_store,
                additional_verifier,
            },
            PeerVerifyMode::MutualAuth => TlsClientMode::MutualAuth {
                root_store,
                client_cert_chain: load_cert_chain(&self.cert_pem)?,
                client_private_key: load_private_key(&self.key_pem)?,
                additional_verifier,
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
    ///
    /// The [`ClientSidePinVerifier`] is always injected when `MutualAuth`; it
    /// passes through (peer_node is `None` at TLS time) but is the hook point
    /// for post-handshake pin checks. When `node_name_pin` is `false`, a
    /// `tracing::warn!` is emitted.
    pub(crate) fn build_server(&self) -> Result<TlsServerConfig, DistError> {
        use crate::cn_san_verifier::ClientSidePinVerifier;

        ensure_crypto_provider();

        if !self.node_name_pin {
            tracing::warn!(
                "TLS dist: node_name_pin = false -- CN/SAN-to-node-name check is DISABLED \
                 on the acceptor side. Any node with a CA-issued cert can impersonate any \
                 cluster member. OTP ref: inet_tls_dist.erl verify_client/3. \
                 Enable pin for production safety."
            );
        }

        let mode = match self.mode {
            PeerVerifyMode::ServerAuth => TlsServerMode::ServerAuth,
            PeerVerifyMode::MutualAuth => TlsServerMode::MutualAuth {
                client_cert_store: Arc::new(load_ca_store(&self.ca_pem)?),
                client_cert_verifier: Arc::new(ClientSidePinVerifier {
                    pin_enabled: self.node_name_pin,
                }),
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
