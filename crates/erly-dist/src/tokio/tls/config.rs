//! TLS configuration types for the tokio TLS adapter ([`crate::tokio::tls`]).
//!
//! Mirrors [`crate::blocking::tls::config`] in public shape; differs in
//! that it owns no std::net / blocking I/O types.

use std::fmt;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use erly_symbols::NodeName;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls_pki_types::pem::PemObject;

// Re-export AliveResolution + DynamicNameAssigner from the plaintext tokio
// module so callers get one import path AND do not get a fork
// of the type alias (the closure type is identical; identity-type discipline
// per ADR 0004 applies even to `pub type` aliases).
pub use crate::tokio::{
    AliveResolution, DynamicNameAdmission, DynamicNameAdmissionError, DynamicNameAssigner,
};

// ---------------------------------------------------------------------------
// VerifyError
// ---------------------------------------------------------------------------

/// Error returned by caller-supplied cert verifier callbacks.
///
/// Carries a human-readable `reason` and an optional typed `source`. OTP's
/// `verify_fun` returns `{fail, Reason}` with an arbitrary term
/// (`inet_tls_dist.erl:482-499`), preserving structure; the `source` field is
/// the Rust analogue so a caller's typed verification cause survives the
/// error chain instead of being flattened to a string. Construct via
/// [`VerifyError::new`] (no cause) or [`VerifyError::with_source`] (typed
/// cause).
///
/// Also produced synthetically when a verifier panics: the panic payload is
/// not a typed `Error`, so it is rendered to a `String` and wrapped as
/// `"verifier panicked: ..."` via [`VerifyError::new`].
///
/// The `source` is held behind an `Arc` so `VerifyError` stays `Clone`: the
/// adapter recovers a `VerifyError` from the rustls error chain (see
/// `try_extract_verify_error`) by cloning the recovered value, and that clone
/// must carry the typed source forward rather than dropping it.
#[derive(Debug, Clone)]
pub struct VerifyError {
    /// Human-readable reason for the verification failure.
    pub reason: String,
    /// Optional typed cause, preserved through `Error::source`.
    source: Option<std::sync::Arc<dyn std::error::Error + Send + Sync + 'static>>,
}

impl VerifyError {
    /// Construct a `VerifyError` with no typed source.
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            source: None,
        }
    }

    /// Construct a `VerifyError` carrying a typed source cause.
    ///
    /// The source is preserved through [`std::error::Error::source`] so
    /// callers can downcast back to the original error type.
    pub fn with_source(
        reason: impl Into<String>,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            reason: reason.into(),
            source: Some(std::sync::Arc::new(source)),
        }
    }
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.reason)
    }
}

impl std::error::Error for VerifyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|s| s as &(dyn std::error::Error + 'static))
    }
}

// ---------------------------------------------------------------------------
// ServerCertVerifier (caller-facing trait)
// ---------------------------------------------------------------------------

/// Additional server cert verification hook, equivalent to OTP's `verify_fun`.
///
/// Called *after* rustls's built-in X.509 chain validation passes. An `Err`
/// return or a `panic!` inside the implementation both surface as
/// [`TlsDistTokioError::TlsCertVerification`](crate::tokio::tls::TlsDistTokioError::TlsCertVerification); the connection is dropped
/// before the dist handshake starts.
pub trait ServerCertVerifier: Send + Sync {
    /// Verify the server's leaf certificate and intermediate chain.
    ///
    /// `peer_node` is the `NodeName` of the target peer as supplied to
    /// [`crate::tokio::tls::connect`], not necessarily the same as any name in the cert.
    fn verify(
        &self,
        peer_cert: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        peer_node: &NodeName,
    ) -> Result<(), VerifyError>;
}

// ---------------------------------------------------------------------------
// ClientCertVerifier (caller-facing trait)
// ---------------------------------------------------------------------------

/// Additional client cert verification hook for the acceptor side.
///
/// Invoked after rustls's built-in X.509 chain validation passes, as soon as
/// the distribution handshake reveals the peer's node name (and before any
/// `challenge_ack` is sent). This binds the authenticated certificate to the
/// peer's claimed or assigned node name without acknowledging a rejected peer.
///
/// An `Err` return or a `panic!` inside the implementation both surface as
/// [`TlsDistTokioError::TlsCertVerification`](crate::tokio::tls::TlsDistTokioError::TlsCertVerification);
/// the connection is dropped before it is returned from
/// [`TlsDistListener::accept`](crate::tokio::tls::TlsDistListener::accept).
pub trait ClientCertVerifier: Send + Sync {
    /// Verify the client's leaf certificate and intermediate chain.
    ///
    /// `peer_node` is `Some` on the acceptor path and contains the final peer
    /// identity established by the distribution handshake. The optional form
    /// is retained so the trait has the same shape as the blocking TLS
    /// adapter.
    fn verify(
        &self,
        peer_cert: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        peer_node: Option<&NodeName>,
    ) -> Result<(), VerifyError>;
}

// ---------------------------------------------------------------------------
// TlsClientMode
// ---------------------------------------------------------------------------

/// Verification posture for the initiator (connect) side.
pub enum TlsClientMode {
    /// One-way TLS: client verifies the server cert chain only.
    ServerAuth {
        /// Trust anchor store for server cert chain validation.
        root_store: Arc<rustls::RootCertStore>,
        /// Optional extra verification hook (CN/SAN match, fingerprint pin).
        additional_verifier: Option<Arc<dyn ServerCertVerifier>>,
    },
    /// Mutual TLS: both client and server present and verify certs.
    MutualAuth {
        /// Trust anchor store for server cert chain validation.
        root_store: Arc<rustls::RootCertStore>,
        /// Client certificate chain presented during the TLS handshake.
        client_cert_chain: Vec<CertificateDer<'static>>,
        /// Client private key matching `client_cert_chain`.
        client_private_key: PrivateKeyDer<'static>,
        /// Optional extra verification hook.
        additional_verifier: Option<Arc<dyn ServerCertVerifier>>,
    },
    /// No certificate verification.
    ///
    /// **Test fixtures only; never use in production.**
    Insecure,
}

impl fmt::Debug for TlsClientMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServerAuth { .. } => write!(f, "TlsClientMode::ServerAuth"),
            Self::MutualAuth { .. } => write!(f, "TlsClientMode::MutualAuth"),
            Self::Insecure => write!(f, "TlsClientMode::Insecure"),
        }
    }
}

// ---------------------------------------------------------------------------
// TlsServerMode
// ---------------------------------------------------------------------------

/// Verification posture for the acceptor (TlsDistListener) side.
pub enum TlsServerMode {
    /// Server presents its cert; clients do not authenticate via cert.
    ServerAuth,
    /// Server presents its cert AND verifies the client's cert.
    MutualAuth {
        /// Trust anchor store used to validate the client cert chain.
        client_cert_store: Arc<rustls::RootCertStore>,
        /// Required client cert verification hook.
        client_cert_verifier: Arc<dyn ClientCertVerifier>,
    },
    /// No client-cert verification.
    ///
    /// **Test fixtures only; never use in production.**
    Insecure,
}

impl Clone for TlsServerMode {
    fn clone(&self) -> Self {
        match self {
            Self::ServerAuth => Self::ServerAuth,
            Self::MutualAuth {
                client_cert_store,
                client_cert_verifier,
            } => Self::MutualAuth {
                client_cert_store: Arc::clone(client_cert_store),
                client_cert_verifier: Arc::clone(client_cert_verifier),
            },
            Self::Insecure => Self::Insecure,
        }
    }
}

impl fmt::Debug for TlsServerMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServerAuth => write!(f, "TlsServerMode::ServerAuth"),
            Self::MutualAuth { .. } => write!(f, "TlsServerMode::MutualAuth"),
            Self::Insecure => write!(f, "TlsServerMode::Insecure"),
        }
    }
}

// ---------------------------------------------------------------------------
// TlsConfig (initiator / client side)
// ---------------------------------------------------------------------------

/// TLS configuration for the initiator (`connect`) side.
pub struct TlsConfig {
    /// Verification posture.
    pub mode: TlsClientMode,
    /// Override the SNI hostname sent during the TLS handshake.
    ///
    /// By default the adapter uses the peer's host string extracted from
    /// the `NodeName`, mirroring OTP's `{server_name_indication, Host}`
    /// in `inet_tls_dist:do_setup/7`.
    pub server_name_override: Option<ServerName<'static>>,
    /// Allowed TLS protocol versions.
    ///
    /// Default for the config helpers and option defaults: `[TLSv1.3, TLSv1.2]`
    /// (matching OTP's `inet_tls_dist` default). An empty list selects no
    /// protocols and is rejected by the config builders with
    /// [`ConfigError::InvalidPolicy`] rather than silently substituted.
    pub allowed_versions: Vec<&'static rustls::SupportedProtocolVersion>,
    /// Require the server to staple an OCSP response during the TLS handshake.
    ///
    /// Only the authenticated modes ([`TlsClientMode::ServerAuth`] /
    /// [`TlsClientMode::MutualAuth`]) install a cert verifier, so this
    /// requirement is meaningful only there: combining it with
    /// [`TlsClientMode::Insecure`] is rejected by the config builders with
    /// [`ConfigError::InvalidPolicy`].
    ///
    /// Default: `false`.
    pub require_ocsp_staple: bool,
}

impl fmt::Debug for TlsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsConfig")
            .field("mode", &self.mode)
            .field("server_name_override", &self.server_name_override)
            .field("require_ocsp_staple", &self.require_ocsp_staple)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// TlsServerConfig (acceptor side)
// ---------------------------------------------------------------------------

/// TLS configuration for the acceptor (`TlsDistListener`) side.
pub struct TlsServerConfig {
    /// Verification posture.
    pub mode: TlsServerMode,
    /// Server certificate chain in DER format.
    pub server_cert_chain: Vec<CertificateDer<'static>>,
    /// Server private key in DER format.
    pub server_private_key: PrivateKeyDer<'static>,
    /// Allowed TLS protocol versions.
    ///
    /// Default for the config helpers and option defaults: `[TLSv1.3, TLSv1.2]`
    /// (matching OTP's `inet_tls_dist` default). An empty list selects no
    /// protocols and is rejected by the config builders with
    /// [`ConfigError::InvalidPolicy`] rather than silently substituted.
    pub allowed_versions: Vec<&'static rustls::SupportedProtocolVersion>,
    /// DER-encoded OCSP response to staple to the server's certificate.
    ///
    /// Default: `None` (no staple). Ignored under [`TlsServerMode::Insecure`],
    /// where stapling is not meaningful.
    pub ocsp_response: Option<Vec<u8>>,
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

/// Options for [`crate::tokio::tls::connect`].
pub struct TlsConnectOptions {
    /// Address of the EPMD daemon to query. Default: `127.0.0.1:4369`.
    pub epmd_address: std::net::SocketAddr,
    /// TCP connect timeout. Default: 10 s.
    pub connect_timeout: Duration,
    /// Handshake timeout. Default: 10 s.
    pub handshake_timeout: Duration,
    /// How long without inbound data before the peer is declared dead.
    ///
    /// Default: 60 s. Matches OTP's `net_ticktime`.
    pub net_ticktime: Duration,
    /// Divisor controlling how often ticks are sent. Default: 4.
    pub tick_intensity: u32,
    /// Maximum bytes allowed in the write buffer before backpressure. Default: 16 MiB.
    ///
    /// Minimum: one byte. Validation rejects a zero watermark because the
    /// pre-append refusal predicate (`pending >= watermark`) fires on an
    /// empty buffer and no message could ever be queued.
    pub max_pending_writes_bytes: usize,
    /// Backpressure warning threshold percentage. Default: 50.
    pub backpressure_warn_pct: u8,
    /// Backpressure recovery threshold percentage. Default: 25.
    pub backpressure_recover_pct: u8,
    /// TLS configuration.
    pub tls: TlsConfig,
    /// How the initiator resolves a simultaneous-connect `"alive"` status reply.
    ///
    /// OTP's `dist_util.erl:1070-1077` consults `is_pending(Kernel, Node)` to
    /// decide whether to accept (`true`) or decline (`false`) the takeover.
    /// This field exposes that decision to the caller.
    ///
    /// Default: [`AliveResolution::Decline`] (reject the simultaneous connect,
    /// producing [`crate::tokio::tls::error::TlsDistTokioError::ConnectionAliveDeclined`]).
    ///
    /// Set to [`AliveResolution::Replace`] to accept the takeover when the
    /// caller's connection tracker confirms the old connection is gone.
    pub alive_resolution: AliveResolution,
    /// Decide whether to adopt a dynamic local name proposed by the acceptor.
    ///
    /// The callback runs synchronously after the `named:` status is validated
    /// and before any challenge reply is written. It must not block. Returning
    /// an error rejects the proposal and preserves that error as the source of
    /// [`crate::tokio::tls::TlsDistTokioError::DynamicNameRejected`].
    ///
    /// Default: `None`, which accepts the proposal automatically.
    pub dynamic_name_admission: Option<DynamicNameAdmission>,
}

impl Default for TlsConnectOptions {
    /// The defaults are loopback test values: in particular the TLS mode is
    /// [`TlsClientMode::Insecure`] (no certificate verification, test
    /// fixtures only). Production callers must select an authenticated
    /// configuration via [`DistTlsConfig::mutual_auth`] or
    /// [`DistTlsConfig::server_auth`]; `build_client` turns those into the
    /// negotiated [`TlsConfig`].
    fn default() -> Self {
        Self {
            epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], 4369)),
            connect_timeout: Duration::from_secs(10),
            handshake_timeout: Duration::from_secs(10),
            net_ticktime: Duration::from_secs(60),
            tick_intensity: 4,
            max_pending_writes_bytes: 16 * 1024 * 1024,
            backpressure_warn_pct: 50,
            backpressure_recover_pct: 25,
            tls: TlsConfig {
                mode: TlsClientMode::Insecure,
                server_name_override: None,
                allowed_versions: vec![&rustls::version::TLS13, &rustls::version::TLS12],
                require_ocsp_staple: false,
            },
            alive_resolution: AliveResolution::Decline,
            dynamic_name_admission: None,
        }
    }
}

impl TlsConnectOptions {
    pub(crate) fn validate(&self) -> Result<(), crate::tokio::tls::error::TlsDistTokioError> {
        let intensity = self.tick_intensity;
        if !(4..=1000).contains(&intensity) {
            return Err(crate::tokio::tls::error::TlsDistTokioError::InvalidConfig {
                reason: "tick_intensity must be in the range 4..=1000 per dist_util.erl",
            });
        }
        if self.net_ticktime / intensity < Duration::from_millis(1) {
            return Err(crate::tokio::tls::error::TlsDistTokioError::InvalidConfig {
                reason: "net_ticktime / tick_intensity must be at least 1ms; increase net_ticktime or decrease tick_intensity",
            });
        }
        if !crate::tokio::options::is_representable_deadline(
            std::time::Instant::now(),
            self.net_ticktime,
        ) {
            return Err(crate::tokio::tls::error::TlsDistTokioError::InvalidConfig {
                reason: "net_ticktime is too large to represent as a deadline instant",
            });
        }
        let warn = self.backpressure_warn_pct;
        let recover = self.backpressure_recover_pct;
        if !(1..=99).contains(&warn) || !(1..=99).contains(&recover) || warn <= recover {
            return Err(crate::tokio::tls::error::TlsDistTokioError::InvalidConfig {
                reason: "backpressure_warn_pct must be in 1..=99 and strictly greater than backpressure_recover_pct",
            });
        }
        if self.max_pending_writes_bytes == 0 {
            return Err(crate::tokio::tls::error::TlsDistTokioError::InvalidConfig {
                reason: "max_pending_writes_bytes must be at least 1; a zero watermark refuses every outbound message",
            });
        }
        Ok(())
    }

    pub(crate) fn tick_interval(&self) -> Duration {
        self.net_ticktime / self.tick_intensity
    }
}

// ---------------------------------------------------------------------------
// ConfigError
// ---------------------------------------------------------------------------

/// Error produced by TLS configuration helpers.
#[derive(Debug)]
pub enum ConfigError {
    /// File I/O failed reading a PEM file.
    Io {
        /// Path that caused the failure.
        path: std::path::PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// The PEM data at `path` could not be parsed.
    InvalidPem {
        /// Path that caused the failure.
        path: std::path::PathBuf,
        /// Typed PEM parser error.
        source: rustls_pki_types::pem::Error,
    },
    /// The PEM file exists and is valid PEM but contains no certificates.
    NoCertsInChain {
        /// Path that was parsed.
        path: std::path::PathBuf,
    },
    /// The PEM bytes supplied in memory could not be parsed.
    InvalidPemBytes {
        /// Human-readable label for the source.
        label: &'static str,
        /// Typed PEM parser error.
        source: rustls_pki_types::pem::Error,
    },
    /// The PEM bytes supplied in memory are valid PEM but contain no certificates.
    NoCertsInBytes {
        /// Human-readable label for the source.
        label: &'static str,
    },
    /// rustls's WebPki verifier builder rejected the configured root store.
    VerifierBuild {
        /// Underlying rustls verifier-builder error.
        source: rustls::server::VerifierBuilderError,
    },
    /// rustls rejected the TLS configuration.
    TlsConfig {
        /// Underlying rustls error.
        source: rustls::Error,
    },
    /// A TLS policy combination the builder cannot honour: an empty
    /// `allowed_versions` list, or `require_ocsp_staple` under an
    /// unauthenticated mode where no verifier runs to enforce it.
    InvalidPolicy {
        /// What the configuration requested and why the builder rejected it.
        reason: &'static str,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "I/O error reading {}: {source}", path.display())
            }
            Self::InvalidPem { path, source } => {
                write!(f, "invalid PEM at {}: {source}", path.display())
            }
            Self::NoCertsInChain { path } => {
                write!(f, "no certificates found in {}", path.display())
            }
            Self::InvalidPemBytes { label, source } => {
                write!(f, "invalid PEM in {label} bytes: {source}")
            }
            Self::NoCertsInBytes { label } => {
                write!(f, "no certificates found in {label} bytes")
            }
            Self::VerifierBuild { source } => {
                write!(f, "rustls WebPki verifier build failed: {source}")
            }
            Self::TlsConfig { source } => {
                write!(f, "rustls configuration error: {source}")
            }
            Self::InvalidPolicy { reason } => {
                write!(f, "invalid TLS policy configuration: {reason}")
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::InvalidPem { source, .. } => Some(source),
            Self::InvalidPemBytes { source, .. } => Some(source),
            Self::VerifierBuild { source } => Some(source),
            Self::TlsConfig { source } => Some(source),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Build rustls ClientConfig from TlsConfig
// ---------------------------------------------------------------------------

/// Validate the client TLS policy combinations the builder cannot honour.
///
/// Called by [`build_client_config`] as the gate that turns an empty
/// version policy or a contradictory OCSP requirement into a typed
/// configuration error before any rustls config is built.
pub(crate) fn validate_client_policy(tls: &TlsConfig) -> Result<(), ConfigError> {
    // An empty allow-list selects no protocols, which rustls cannot build
    // against; rejecting it here keeps the policy honest instead of silently
    // substituting a default the caller did not ask for.
    if tls.allowed_versions.is_empty() {
        return Err(ConfigError::InvalidPolicy {
            reason: "allowed_versions is empty; name at least one protocol version",
        });
    }
    // `require_ocsp_staple` is enforced by the custom cert verifier, which
    // only the authenticated modes install; under Insecure there is no
    // verifier, so the requirement could never be honoured.
    if tls.require_ocsp_staple && matches!(tls.mode, TlsClientMode::Insecure) {
        return Err(ConfigError::InvalidPolicy {
            reason: "require_ocsp_staple is meaningless with TlsClientMode::Insecure, \
                     which installs no server cert verifier",
        });
    }
    Ok(())
}

/// Build a [`rustls::ClientConfig`] from a [`TlsConfig`].
pub(crate) fn build_client_config(
    tls: &TlsConfig,
    verifier_node: NodeName,
) -> Result<rustls::ClientConfig, crate::tokio::tls::error::TlsDistTokioError> {
    use rustls::ClientConfig;

    validate_client_policy(tls)
        .map_err(crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration)?;
    let versions = tls.allowed_versions.clone();

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let make_client_builder = || {
        ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&versions)
            .map_err(|e| {
                crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                    ConfigError::TlsConfig { source: e },
                )
            })
    };

    let config = match &tls.mode {
        TlsClientMode::Insecure => {
            let verifier = Arc::new(crate::tokio::tls::verifier::NoOpServerVerifier);
            make_client_builder()?
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth()
        }
        TlsClientMode::ServerAuth {
            root_store,
            additional_verifier,
        } => {
            let inner_verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
                Arc::clone(root_store),
                Arc::clone(&provider),
            )
            .build()
            .map_err(|e| {
                crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                    ConfigError::VerifierBuild { source: e },
                )
            })?;

            let verifier: Arc<dyn rustls::client::danger::ServerCertVerifier> =
                if additional_verifier.is_some() || tls.require_ocsp_staple {
                    Arc::new(crate::tokio::tls::verifier::CatchUnwindServerVerifier {
                        inner: inner_verifier,
                        extra: additional_verifier.clone(),
                        peer_node: verifier_node,
                        require_ocsp_staple: tls.require_ocsp_staple,
                    })
                } else {
                    inner_verifier
                };

            make_client_builder()?
                .dangerous()
                .with_custom_certificate_verifier(verifier)
                .with_no_client_auth()
        }
        TlsClientMode::MutualAuth {
            root_store,
            client_cert_chain,
            client_private_key,
            additional_verifier,
        } => {
            let inner_verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
                Arc::clone(root_store),
                Arc::clone(&provider),
            )
            .build()
            .map_err(|e| {
                crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                    ConfigError::VerifierBuild { source: e },
                )
            })?;

            let verifier: Arc<dyn rustls::client::danger::ServerCertVerifier> =
                if additional_verifier.is_some() || tls.require_ocsp_staple {
                    Arc::new(crate::tokio::tls::verifier::CatchUnwindServerVerifier {
                        inner: inner_verifier,
                        extra: additional_verifier.clone(),
                        peer_node: verifier_node,
                        require_ocsp_staple: tls.require_ocsp_staple,
                    })
                } else {
                    inner_verifier
                };

            let builder = make_client_builder()?
                .dangerous()
                .with_custom_certificate_verifier(verifier);

            builder
                .with_client_auth_cert(client_cert_chain.clone(), client_private_key.clone_key())
                .map_err(|e| {
                    crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                        ConfigError::TlsConfig { source: e },
                    )
                })?
        }
    };

    Ok(config)
}

/// Build a [`rustls::ServerConfig`] from a [`TlsServerConfig`].
pub(crate) fn build_server_config(
    tls: TlsServerConfig,
) -> Result<rustls::ServerConfig, crate::tokio::tls::error::TlsDistTokioError> {
    use rustls::ServerConfig;

    // Same empty-policy rejection as the client builder: an empty allow-list
    // selects no protocols rather than a default.
    if tls.allowed_versions.is_empty() {
        return Err(
            crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                ConfigError::InvalidPolicy {
                    reason: "allowed_versions is empty; name at least one protocol version",
                },
            ),
        );
    }
    let versions = tls.allowed_versions.clone();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let make_server_builder = || {
        ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&versions)
            .map_err(|e| {
                crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                    ConfigError::TlsConfig { source: e },
                )
            })
    };

    let config = match tls.mode {
        TlsServerMode::Insecure => {
            let client_verifier = Arc::new(crate::tokio::tls::verifier::NoOpClientVerifier);
            // Insecure mode: OCSP stapling is not meaningful (test-only); ignore
            // ocsp_response and always use with_single_cert.
            make_server_builder()?
                .with_client_cert_verifier(client_verifier)
                .with_single_cert(tls.server_cert_chain, tls.server_private_key)
                .map_err(|e| {
                    crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                        ConfigError::TlsConfig { source: e },
                    )
                })?
        }
        TlsServerMode::ServerAuth => {
            let builder = make_server_builder()?.with_no_client_auth();
            if let Some(ocsp) = tls.ocsp_response {
                builder
                    .with_single_cert_with_ocsp(tls.server_cert_chain, tls.server_private_key, ocsp)
                    .map_err(|e| {
                        crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                            ConfigError::TlsConfig { source: e },
                        )
                    })?
            } else {
                builder
                    .with_single_cert(tls.server_cert_chain, tls.server_private_key)
                    .map_err(|e| {
                        crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                            ConfigError::TlsConfig { source: e },
                        )
                    })?
            }
        }
        TlsServerMode::MutualAuth {
            client_cert_store,
            client_cert_verifier: _,
        } => {
            let chain_verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                client_cert_store,
                Arc::clone(&provider),
            )
            .build()
            .map_err(|e| {
                crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                    ConfigError::VerifierBuild { source: e },
                )
            })?;

            let builder = make_server_builder()?.with_client_cert_verifier(chain_verifier);

            if let Some(ocsp) = tls.ocsp_response {
                builder
                    .with_single_cert_with_ocsp(tls.server_cert_chain, tls.server_private_key, ocsp)
                    .map_err(|e| {
                        crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                            ConfigError::TlsConfig { source: e },
                        )
                    })?
            } else {
                builder
                    .with_single_cert(tls.server_cert_chain, tls.server_private_key)
                    .map_err(|e| {
                        crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration(
                            ConfigError::TlsConfig { source: e },
                        )
                    })?
            }
        }
    };

    Ok(config)
}

// ---------------------------------------------------------------------------
// PEM file helpers
// ---------------------------------------------------------------------------

/// Build a [`TlsConfig`] for `ServerAuth` from a CA PEM file.
pub fn tls_config_server_auth_from_pem_files(ca_pem: &Path) -> Result<TlsConfig, ConfigError> {
    let root_store = load_ca_store(ca_pem)?;
    Ok(TlsConfig {
        mode: TlsClientMode::ServerAuth {
            root_store: Arc::new(root_store),
            additional_verifier: None,
        },
        server_name_override: None,
        allowed_versions: vec![&rustls::version::TLS13, &rustls::version::TLS12],
        require_ocsp_staple: false,
    })
}

/// Build a [`TlsConfig`] for `MutualAuth` from PEM files.
pub fn tls_config_mutual_auth_from_pem_files(
    ca_pem: &Path,
    cert_pem: &Path,
    key_pem: &Path,
) -> Result<TlsConfig, ConfigError> {
    let root_store = load_ca_store(ca_pem)?;
    let client_cert_chain = load_cert_chain(cert_pem)?;
    let client_private_key = load_private_key(key_pem)?;
    Ok(TlsConfig {
        mode: TlsClientMode::MutualAuth {
            root_store: Arc::new(root_store),
            client_cert_chain,
            client_private_key,
            additional_verifier: None,
        },
        server_name_override: None,
        allowed_versions: vec![&rustls::version::TLS13, &rustls::version::TLS12],
        require_ocsp_staple: false,
    })
}

/// Build a [`TlsServerConfig`] for `ServerAuth` from PEM files.
pub fn tls_server_config_server_auth_from_pem_files(
    cert_pem: &Path,
    key_pem: &Path,
) -> Result<TlsServerConfig, ConfigError> {
    let chain = load_cert_chain(cert_pem)?;
    let key = load_private_key(key_pem)?;
    Ok(TlsServerConfig {
        mode: TlsServerMode::ServerAuth,
        server_cert_chain: chain,
        server_private_key: key,
        allowed_versions: vec![&rustls::version::TLS13, &rustls::version::TLS12],
        ocsp_response: None,
    })
}

/// How a node verifies peer certificates on TLS distribution links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerVerifyMode {
    /// Mutual TLS (`verify_peer` + `fail_if_no_peer_cert` on both sides).
    MutualAuth,
    /// One-way TLS: initiator verifies the acceptor's server certificate; the
    /// acceptor does not require a client certificate.
    ServerAuth,
}

/// Unified PEM-file TLS configuration for both initiator ([`TlsConfig`]) and
/// acceptor ([`TlsServerConfig`]) sides of a clustered node, with default-on
/// X.509 CN/SAN node-name pinning ([`crate::tokio::tls::cn_san_verifier`]).
#[derive(Debug, Clone)]
pub struct DistTlsConfig {
    mode: PeerVerifyMode,
    cert_pem: std::path::PathBuf,
    key_pem: std::path::PathBuf,
    ca_pem: std::path::PathBuf,
    node_name_pin: bool,
}

impl DistTlsConfig {
    /// Mutual-TLS configuration: both initiator and acceptor present
    /// `cert_pem`/`key_pem` and verify peers against `ca_pem`, with CN/SAN
    /// node-name pinning enabled by default.
    #[must_use]
    pub fn mutual_auth(
        cert_pem: impl Into<std::path::PathBuf>,
        key_pem: impl Into<std::path::PathBuf>,
        ca_pem: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self {
            mode: PeerVerifyMode::MutualAuth,
            cert_pem: cert_pem.into(),
            key_pem: key_pem.into(),
            ca_pem: ca_pem.into(),
            node_name_pin: true,
        }
    }

    /// One-way server-auth TLS configuration: the acceptor presents
    /// `cert_pem`/`key_pem` and the initiator verifies it against `ca_pem`,
    /// with CN/SAN node-name pinning enabled by default.
    #[must_use]
    pub fn server_auth(
        cert_pem: impl Into<std::path::PathBuf>,
        key_pem: impl Into<std::path::PathBuf>,
        ca_pem: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self {
            mode: PeerVerifyMode::ServerAuth,
            cert_pem: cert_pem.into(),
            key_pem: key_pem.into(),
            ca_pem: ca_pem.into(),
            node_name_pin: true,
        }
    }

    /// Enable or disable post-chain CN/SAN-to-node-name pinning (default: `true`).
    #[must_use]
    pub fn with_node_name_pin(mut self, enabled: bool) -> Self {
        self.node_name_pin = enabled;
        self
    }

    /// Configured peer-verification posture.
    #[must_use]
    pub fn mode(&self) -> PeerVerifyMode {
        self.mode
    }

    /// Whether CN/SAN-to-node-name pinning is enabled.
    #[must_use]
    pub fn node_name_pin(&self) -> bool {
        self.node_name_pin
    }

    /// Path to this node's certificate chain PEM file.
    #[must_use]
    pub fn cert_pem(&self) -> &Path {
        &self.cert_pem
    }

    /// Path to this node's private key PEM file.
    #[must_use]
    pub fn key_pem(&self) -> &Path {
        &self.key_pem
    }

    /// Path to the trust-anchor CA bundle PEM file.
    #[must_use]
    pub fn ca_pem(&self) -> &Path {
        &self.ca_pem
    }

    fn versions() -> Vec<&'static rustls::SupportedProtocolVersion> {
        vec![&rustls::version::TLS13, &rustls::version::TLS12]
    }

    /// Load PEM files and build the initiator [`TlsConfig`] (preferring TLS 1.3
    /// with TLS 1.2 fallback).
    pub fn build_client(&self) -> Result<TlsConfig, ConfigError> {
        static SERVER_SIDE_PIN_VERIFIER: std::sync::OnceLock<Arc<dyn ServerCertVerifier>> =
            std::sync::OnceLock::new();
        let additional_verifier: Option<Arc<dyn ServerCertVerifier>> = if self.node_name_pin {
            Some(Arc::clone(SERVER_SIDE_PIN_VERIFIER.get_or_init(|| {
                Arc::new(crate::tokio::tls::cn_san_verifier::ServerSidePinVerifier)
            })))
        } else {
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

    /// Load PEM files and build the acceptor [`TlsServerConfig`] (preferring
    /// TLS 1.3 with TLS 1.2 fallback).
    pub fn build_server(&self) -> Result<TlsServerConfig, ConfigError> {
        let mode = match self.mode {
            PeerVerifyMode::ServerAuth => TlsServerMode::ServerAuth,
            PeerVerifyMode::MutualAuth => TlsServerMode::MutualAuth {
                client_cert_store: Arc::new(load_ca_store(&self.ca_pem)?),
                client_cert_verifier: Arc::new(
                    crate::tokio::tls::cn_san_verifier::ClientSidePinVerifier::new(
                        self.node_name_pin,
                    ),
                ),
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

    /// Build a ready-to-connect [`rustls::ClientConfig`] bound to `peer_node`
    /// (including [`crate::tokio::tls::cn_san_verifier::ServerSidePinVerifier`] when
    /// `node_name_pin` is enabled).
    pub fn build_rustls_client_config(
        &self,
        peer_node: NodeName,
    ) -> Result<Arc<rustls::ClientConfig>, crate::tokio::tls::error::TlsDistTokioError> {
        let tls = self
            .build_client()
            .map_err(crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration)?;
        build_client_config(&tls, peer_node).map(Arc::new)
    }

    /// Build a ready-to-accept [`rustls::ServerConfig`].
    ///
    /// Note: when `mode` is [`PeerVerifyMode::MutualAuth`] and `node_name_pin`
    /// is `true`, callers driving raw `TlsAcceptor` streams outside
    /// [`crate::tokio::tls::TlsDistListener`] must also call
    /// [`crate::tokio::tls::verify_node_name_pin`] on the peer's leaf certificate once the
    /// distribution handshake reveals `peer_node`.
    pub fn build_rustls_server_config(
        &self,
    ) -> Result<Arc<rustls::ServerConfig>, crate::tokio::tls::error::TlsDistTokioError> {
        let tls = self
            .build_server()
            .map_err(crate::tokio::tls::error::TlsDistTokioError::TlsConfiguration)?;
        build_server_config(tls).map(Arc::new)
    }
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
    let certs = CertificateDer::pem_reader_iter(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ConfigError::InvalidPem {
            path: ca_pem.to_owned(),
            source: e,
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
    let certs = CertificateDer::pem_reader_iter(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ConfigError::InvalidPem {
            path: cert_pem.to_owned(),
            source: e,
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
    PrivateKeyDer::from_pem_reader(&mut reader).map_err(|e| ConfigError::InvalidPem {
        path: key_pem.to_owned(),
        source: e,
    })
}

pub(crate) fn parse_ca_store_from_bytes(
    bytes: &[u8],
    label: &'static str,
) -> Result<rustls::RootCertStore, ConfigError> {
    let mut reader = BufReader::new(std::io::Cursor::new(bytes));
    let certs = CertificateDer::pem_reader_iter(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ConfigError::InvalidPemBytes { label, source: e })?;
    if certs.is_empty() {
        return Err(ConfigError::NoCertsInBytes { label });
    }
    let mut store = rustls::RootCertStore::empty();
    for cert in certs {
        store
            .add(cert)
            .map_err(|source| ConfigError::TlsConfig { source })?;
    }
    Ok(store)
}

pub(crate) fn parse_cert_chain_from_bytes(
    bytes: &[u8],
    label: &'static str,
) -> Result<Vec<CertificateDer<'static>>, ConfigError> {
    let mut reader = BufReader::new(std::io::Cursor::new(bytes));
    let certs = CertificateDer::pem_reader_iter(&mut reader)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| ConfigError::InvalidPemBytes { label, source: e })?;
    if certs.is_empty() {
        return Err(ConfigError::NoCertsInBytes { label });
    }
    Ok(certs)
}

pub(crate) fn parse_private_key_from_bytes(
    bytes: &[u8],
    label: &'static str,
) -> Result<PrivateKeyDer<'static>, ConfigError> {
    let mut reader = BufReader::new(std::io::Cursor::new(bytes));
    PrivateKeyDer::from_pem_reader(&mut reader)
        .map_err(|e| ConfigError::InvalidPemBytes { label, source: e })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failed PEM load must not install a process-wide crypto provider.
    ///
    /// The conversion helpers used to install the ring provider as the
    /// process default before attempting the fallible file loads, so a
    /// failed build left a global behind. The rustls builders supply their
    /// provider directly, so no global is needed at any point.
    #[test]
    fn failed_config_build_does_not_install_a_process_crypto_provider() {
        let config = DistTlsConfig::server_auth(
            "/nonexistent/erly-dist-test-cert.pem",
            "/nonexistent/erly-dist-test-key.pem",
            "/nonexistent/erly-dist-test-ca.pem",
        );
        assert!(
            config.build_client().is_err(),
            "missing PEM files must fail the build"
        );
        assert!(
            rustls::crypto::CryptoProvider::get_default().is_none(),
            "a failed config build must not install a process-wide crypto provider"
        );
    }
}
