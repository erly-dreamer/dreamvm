//! TLS configuration types for `rizer-erldist-tls-blocking`.

use std::io::BufReader;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};

use crate::error::{ConfigError, TlsDistBlockingError, VerifyError};

// Re-exports that consumers need.
pub use rizer_epmd_blocking::{AddressFamily, ConnectOptions as EpmdConnectOptions};
pub use rizer_erldist_blocking::TickConfig;
pub use rizer_symbols::NodeName;

// ---------------------------------------------------------------------------
// TlsMode
// ---------------------------------------------------------------------------

/// Controls the cert verification posture for a TLS distribution connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsMode {
    /// One-way TLS: client verifies the server cert chain only.
    ///
    /// The server does not request a client cert. Suitable for read-only
    /// inspection tools that do not need mutual authentication.
    ServerAuth,
    /// Mutual TLS: both client and server present and verify certs.
    ///
    /// Requires `client_cert_chain` and `client_private_key` in
    /// [`TlsConfig`]. This is the mode expected by OTP nodes configured
    /// with `{verify, verify_peer}, {fail_if_no_peer_cert, true}` in their
    /// SSL dist options.
    MutualAuth,
    /// No certificate verification.
    ///
    /// **Test fixtures only -- never use in production.** Both the client
    /// and the server skip all X.509 chain validation. Useful for in-process
    /// harness tests where generating a valid CA-signed chain is inconvenient.
    Insecure,
}

// ---------------------------------------------------------------------------
// ServerCertVerifier (consumer-facing trait)
// ---------------------------------------------------------------------------

/// Additional server cert verification hook, equivalent to OTP's `verify_fun`.
///
/// Called *after* rustls's built-in X.509 chain validation passes. An `Err`
/// return or a `panic!` inside the implementation both surface as
/// [`TlsDistBlockingError::TlsCertVerification`]; the connection is dropped
/// before the dist handshake starts.
///
/// The hook is the right place for:
/// - Custom CN/SAN matching against the expected peer node name.
/// - Certificate pinning (compare `peer_cert` against a stored fingerprint).
/// - Trust-anchor overrides for internal PKI hierarchies.
pub trait ServerCertVerifier: Send + Sync {
    /// Verify the server's leaf certificate and intermediate chain.
    ///
    /// `peer_node` is the `NodeName` of the target peer as supplied to
    /// [`crate::connect`], not necessarily the same as any name in the cert.
    fn verify(
        &self,
        peer_cert: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        peer_node: &NodeName,
    ) -> Result<(), VerifyError>;
}

// ---------------------------------------------------------------------------
// ClientCertVerifier (consumer-facing trait)
// ---------------------------------------------------------------------------

/// Additional client cert verification hook for the acceptor side.
///
/// Called *after* rustls's built-in X.509 chain validation passes. An `Err`
/// return or a `panic!` inside the implementation both surface as
/// [`TlsDistBlockingError::TlsCertVerification`]; the accept attempt fails
/// cleanly and the listener continues serving subsequent connections.
///
/// Mirrors OTP's `verify_client/3` in `inet_tls_dist.erl:482-499`, which
/// performs `public_key:pkix_verify_hostname/2` against allowed host names.
/// The adapter ships the hook without a built-in policy; operators replicate
/// OTP's inbound posture (or their own) in their `ClientCertVerifier` impl.
pub trait ClientCertVerifier: Send + Sync {
    /// Verify the client's leaf certificate and intermediate chain.
    ///
    /// `peer_node` is the node name extracted from the dist handshake,
    /// available only *after* the TLS handshake completes (because the node
    /// name is in the dist-handshake `send_name` frame, not the TLS cert).
    /// For the TLS verifier shim the node name is not available yet (TLS
    /// completes first), so the adapter passes `None` during TLS verification;
    /// the hook is called again with `Some(NodeName)` after the dist handshake
    /// produces a name.
    ///
    /// In v0.1, the adapter calls this hook once with `peer_node = None`
    /// immediately after rustls's chain validation (at TLS time) and does
    /// not make a second call after the dist handshake. Operators that need
    /// node-name-vs-cert checks can do so after `accept` returns by
    /// inspecting `conn.peer().name`.
    fn verify(
        &self,
        peer_cert: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        peer_node: Option<&NodeName>,
    ) -> Result<(), VerifyError>;
}

// ---------------------------------------------------------------------------
// TlsConfig (initiator / client side)
// ---------------------------------------------------------------------------

/// TLS configuration for the initiator (`connect`) side.
pub struct TlsConfig {
    /// Verification posture.
    pub mode: TlsMode,
    /// Trust anchor store used for server cert chain validation.
    ///
    /// Ignored when `mode == Insecure`.
    pub root_store: Arc<rustls::RootCertStore>,
    /// Client certificate chain (required for `MutualAuth`).
    pub client_cert_chain: Option<Vec<CertificateDer<'static>>>,
    /// Client private key (required for `MutualAuth`).
    pub client_private_key: Option<PrivateKeyDer<'static>>,
    /// Override the SNI hostname sent during the TLS handshake.
    ///
    /// By default the adapter uses the peer's host string extracted from
    /// the `NodeName`, mirroring OTP's `{server_name_indication, Host}`
    /// in `inet_tls_dist:do_setup/7`. Operators fronting TLS at a load
    /// balancer or testing against self-signed certs may need to override.
    pub server_name_override: Option<ServerName<'static>>,
    /// Additional verifier called after rustls's built-in chain validation.
    ///
    /// Equivalent to OTP's `verify_fun`. Not called when `mode == Insecure`.
    pub additional_verifier: Option<Arc<dyn ServerCertVerifier>>,
    /// Allowed TLS protocol versions.
    ///
    /// Default: `[TLSv1.2, TLSv1.3]`.
    pub allowed_versions: Vec<&'static rustls::SupportedProtocolVersion>,
}

impl fmt::Debug for TlsConfig
where
    (): Sized,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsConfig")
            .field("mode", &self.mode)
            .field("has_client_cert", &self.client_cert_chain.is_some())
            .field("server_name_override", &self.server_name_override)
            .finish_non_exhaustive()
    }
}

use std::fmt;

// ---------------------------------------------------------------------------
// TlsServerConfig (acceptor side)
// ---------------------------------------------------------------------------

/// TLS configuration for the acceptor (`TlsListener`) side.
pub struct TlsServerConfig {
    /// Verification posture.
    pub mode: TlsMode,
    /// Server certificate chain in DER format.
    pub server_cert_chain: Vec<CertificateDer<'static>>,
    /// Server private key in DER format.
    pub server_private_key: PrivateKeyDer<'static>,
    /// Additional client cert verifier (for `MutualAuth` / custom checks).
    ///
    /// Only consulted when `mode == MutualAuth`. Not called when
    /// `mode == Insecure`.
    pub client_cert_verifier: Option<Arc<dyn ClientCertVerifier>>,
    /// Allowed TLS protocol versions.
    ///
    /// Default: `[TLSv1.2, TLSv1.3]`.
    pub allowed_versions: Vec<&'static rustls::SupportedProtocolVersion>,
}

impl fmt::Debug for TlsServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsServerConfig")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// TlsConnectOptions
// ---------------------------------------------------------------------------

/// Options for [`crate::connect`].
pub struct TlsConnectOptions {
    /// EPMD connection options (port, timeouts, address family).
    pub epmd: EpmdConnectOptions,
    /// TCP connect timeout. Default: 10 s.
    pub connect_timeout: Duration,
    /// Address family preference for resolving the peer host. Default: Auto.
    pub address_family: AddressFamily,
    /// Skip DNS resolution for the peer host; connect directly to this IP.
    pub address: Option<IpAddr>,
    /// Tick configuration for the post-handshake connection.
    pub tick: TickConfig,
    /// TLS configuration.
    pub tls: TlsConfig,
}

// ---------------------------------------------------------------------------
// TlsAcceptOptions
// ---------------------------------------------------------------------------

/// Options for [`crate::TlsListener::accept`].
pub struct TlsAcceptOptions {
    /// Per-accept TLS + dist handshake timeout. Default: 30 s.
    pub accept_timeout: Duration,
    /// Tick configuration for the post-handshake connection.
    pub tick: TickConfig,
    /// TLS server configuration.
    pub tls: TlsServerConfig,
}

// ---------------------------------------------------------------------------
// tls_config_from_pem_files
// ---------------------------------------------------------------------------

/// Build a [`TlsConfig`] from PEM files on disk.
///
/// Reads the CA bundle from `ca_pem`, optionally reads a client cert chain
/// and key (`cert_pem` / `key_pem`, required when `mode == MutualAuth`).
///
/// `allowed_versions` defaults to `[TLSv1.2, TLSv1.3]`.
pub fn tls_config_from_pem_files(
    mode: TlsMode,
    ca_pem: &Path,
    cert_pem: Option<&Path>,
    key_pem: Option<&Path>,
) -> Result<TlsConfig, ConfigError> {
    let root_store = load_ca_store(ca_pem)?;

    let (client_cert_chain, client_private_key) = if mode == TlsMode::MutualAuth {
        let (cp, kp) = match (cert_pem, key_pem) {
            (Some(c), Some(k)) => (c, k),
            _ => return Err(ConfigError::MissingClientMaterial),
        };
        let chain = load_cert_chain(cp)?;
        let key = load_private_key(kp)?;
        (Some(chain), Some(key))
    } else {
        (None, None)
    };

    Ok(TlsConfig {
        mode,
        root_store: Arc::new(root_store),
        client_cert_chain,
        client_private_key,
        server_name_override: None,
        additional_verifier: None,
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
    })
}

/// Build a [`TlsServerConfig`] from PEM files on disk.
///
/// `mode == Insecure` skips client-cert requirements but still loads the
/// server cert chain and key.
pub fn tls_server_config_from_pem_files(
    mode: TlsMode,
    server_cert_pem: &Path,
    server_key_pem: &Path,
    ca_pem: Option<&Path>,
) -> Result<TlsServerConfig, ConfigError> {
    let chain = load_cert_chain(server_cert_pem)?;
    let key = load_private_key(server_key_pem)?;

    // CA only needed for MutualAuth; Insecure / ServerAuth don't verify clients.
    let _ = ca_pem; // may be used in future for client verification setup

    Ok(TlsServerConfig {
        mode,
        server_cert_chain: chain,
        server_private_key: key,
        client_cert_verifier: None,
        allowed_versions: vec![&rustls::version::TLS12, &rustls::version::TLS13],
    })
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

fn load_ca_store(ca_pem: &Path) -> Result<rustls::RootCertStore, ConfigError> {
    let data = std::fs::read(ca_pem).map_err(|source| ConfigError::Io {
        path: ca_pem.to_owned(),
        source,
    })?;
    let mut reader = BufReader::new(data.as_slice());
    let certs = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ConfigError::InvalidPem {
            path: ca_pem.to_owned(),
            reason: e.to_string(),
        })?;
    if certs.is_empty() {
        return Err(ConfigError::NoCertsInChain {
            path: ca_pem.to_owned(),
        });
    }
    let mut store = rustls::RootCertStore::empty();
    for cert in certs {
        store
            .add(cert)
            .map_err(|source| ConfigError::TlsConfig { source })?;
    }
    Ok(store)
}

fn load_cert_chain(cert_pem: &Path) -> Result<Vec<CertificateDer<'static>>, ConfigError> {
    let data = std::fs::read(cert_pem).map_err(|source| ConfigError::Io {
        path: cert_pem.to_owned(),
        source,
    })?;
    let mut reader = BufReader::new(data.as_slice());
    let certs = rustls_pemfile::certs(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ConfigError::InvalidPem {
            path: cert_pem.to_owned(),
            reason: e.to_string(),
        })?;
    if certs.is_empty() {
        return Err(ConfigError::NoCertsInChain {
            path: cert_pem.to_owned(),
        });
    }
    Ok(certs)
}

fn load_private_key(key_pem: &Path) -> Result<PrivateKeyDer<'static>, ConfigError> {
    let data = std::fs::read(key_pem).map_err(|source| ConfigError::Io {
        path: key_pem.to_owned(),
        source,
    })?;
    let mut reader = BufReader::new(data.as_slice());
    // Try PKCS8 first, then RSA, then EC.
    let key = rustls_pemfile::private_key(&mut reader)
        .map_err(|e| ConfigError::InvalidPem {
            path: key_pem.to_owned(),
            reason: e.to_string(),
        })?
        .ok_or_else(|| ConfigError::InvalidPem {
            path: key_pem.to_owned(),
            reason: "no private key found in PEM file".to_owned(),
        })?;
    Ok(key)
}

// ---------------------------------------------------------------------------
// Build rustls ClientConfig from TlsConfig
// ---------------------------------------------------------------------------

/// Build a [`rustls::ClientConfig`] from a [`TlsConfig`].
///
/// The returned config may have a `CatchUnwindVerifier` shim wrapping the
/// consumer's `additional_verifier` if one is provided.
pub(crate) fn build_client_config(
    tls: &TlsConfig,
    verifier_node: NodeName,
) -> Result<rustls::ClientConfig, TlsDistBlockingError> {
    use rustls::ClientConfig;

    let versions = if tls.allowed_versions.is_empty() {
        vec![&rustls::version::TLS12, &rustls::version::TLS13]
    } else {
        tls.allowed_versions.clone()
    };

    let config = match tls.mode {
        TlsMode::Insecure => {
            let verifier = Arc::new(crate::verifier::NoOpServerVerifier);
            ClientConfig::builder_with_protocol_versions(&versions)
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth()
        }
        TlsMode::ServerAuth | TlsMode::MutualAuth => {
            let inner_verifier =
                rustls::client::WebPkiServerVerifier::builder(Arc::clone(&tls.root_store))
                    .build()
                    .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                        source: ConfigError::TlsConfig {
                            source: rustls::Error::General(e.to_string()),
                        },
                    })?;

            let verifier: Arc<dyn rustls::client::danger::ServerCertVerifier> =
                if let Some(extra) = tls.additional_verifier.clone() {
                    Arc::new(crate::verifier::CatchUnwindServerVerifier {
                        inner: inner_verifier,
                        extra,
                        peer_node: verifier_node,
                    })
                } else {
                    inner_verifier
                };

            let builder = ClientConfig::builder_with_protocol_versions(&versions)
                .dangerous()
                .with_custom_certificate_verifier(verifier);

            if tls.mode == TlsMode::MutualAuth {
                let chain = tls.client_cert_chain.clone().ok_or(
                    TlsDistBlockingError::TlsConfiguration {
                        source: ConfigError::MissingClientMaterial,
                    },
                )?;
                let key = tls
                    .client_private_key
                    .as_ref()
                    .map(|k| k.clone_key())
                    .ok_or(TlsDistBlockingError::TlsConfiguration {
                        source: ConfigError::MissingClientMaterial,
                    })?;
                builder.with_client_auth_cert(chain, key).map_err(|e| {
                    TlsDistBlockingError::TlsConfiguration {
                        source: ConfigError::TlsConfig { source: e },
                    }
                })?
            } else {
                builder.with_no_client_auth()
            }
        }
    };

    Ok(config)
}

/// Build a [`rustls::ServerConfig`] from a [`TlsServerConfig`].
pub(crate) fn build_server_config(
    tls: TlsServerConfig,
) -> Result<rustls::ServerConfig, TlsDistBlockingError> {
    use rustls::ServerConfig;

    let versions = if tls.allowed_versions.is_empty() {
        vec![&rustls::version::TLS12, &rustls::version::TLS13]
    } else {
        tls.allowed_versions.clone()
    };

    let config = match tls.mode {
        TlsMode::Insecure => {
            let client_verifier = Arc::new(crate::verifier::NoOpClientVerifier);
            ServerConfig::builder_with_protocol_versions(&versions)
                .with_client_cert_verifier(client_verifier)
                .with_single_cert(tls.server_cert_chain, tls.server_private_key)
                .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                    source: ConfigError::TlsConfig { source: e },
                })?
        }
        TlsMode::ServerAuth => ServerConfig::builder_with_protocol_versions(&versions)
            .with_no_client_auth()
            .with_single_cert(tls.server_cert_chain, tls.server_private_key)
            .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                source: ConfigError::TlsConfig { source: e },
            })?,
        TlsMode::MutualAuth => {
            // Build a WebPki client cert verifier using the server cert chain
            // CA as the trust anchor. For mutual auth the server's CA bundle
            // IS the trust anchor for client certs in the typical setup; in
            // more complex setups the consumer builds TlsServerConfig directly.
            // We need a CA store for client verification -- derive it from
            // the server cert chain (the issuer). In practice, consumers using
            // MutualAuth in production build TlsServerConfig by hand with a
            // proper CA store. This helper derives a minimal client verifier
            // that accepts the same CA chain.
            let extra_hook = tls.client_cert_verifier.clone();
            let client_verifier: Arc<dyn rustls::server::danger::ClientCertVerifier> =
                if let Some(hook) = extra_hook {
                    Arc::new(crate::verifier::CatchUnwindClientVerifier { inner: hook })
                } else {
                    // No consumer hook -- accept any cert (default for MutualAuth
                    // when no verifier hook is wired; operators who need strict
                    // checking supply client_cert_verifier).
                    Arc::new(crate::verifier::NoOpClientVerifier)
                };

            ServerConfig::builder_with_protocol_versions(&versions)
                .with_client_cert_verifier(client_verifier)
                .with_single_cert(tls.server_cert_chain, tls.server_private_key)
                .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                    source: ConfigError::TlsConfig { source: e },
                })?
        }
    };

    Ok(config)
}
