//! TLS configuration types for the blocking TLS adapter ([`crate::blocking::tls`]).

use std::io::BufReader;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls_pki_types::pem::PemObject;

use crate::blocking::tls::error::{ConfigError, TlsDistBlockingError, VerifyError};

// Re-exports that callers need.
pub use crate::blocking::TickConfig;
pub use erly_epmd::blocking::{AddressFamily, ConnectOptions as EpmdConnectOptions};
pub use erly_symbols::NodeName;

// ---------------------------------------------------------------------------
// ServerCertVerifier (caller-facing trait)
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
    /// [`crate::blocking::tls::connect`], not necessarily the same as any name in the cert.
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
/// Invoked by the rustls `WebPkiClientVerifier` shim during the TLS
/// handshake, after rustls's built-in X.509 chain validation passes. An
/// `Err` return or a `panic!` inside the implementation both surface as
/// [`TlsDistBlockingError::TlsCertVerification`]; the accept attempt fails
/// cleanly and the listener continues serving subsequent connections.
///
/// Mirrors OTP's `verify_client/3` in `inet_tls_dist`, which
/// performs `public_key:pkix_verify_hostname/2` against allowed host names.
/// The adapter ships the hook without a built-in policy; operators replicate
/// OTP's inbound posture (or their own) in their `ClientCertVerifier` impl.
pub trait ClientCertVerifier: Send + Sync {
    /// Verify the client's leaf certificate and intermediate chain.
    ///
    /// `peer_node` is always `None`: the node name lives in the
    /// dist-handshake `send_name` frame, which arrives only after TLS
    /// completes. The hook fires inside the TLS handshake, so no node name
    /// is available yet. Operators needing node-name-vs-cert checks can
    /// inspect `conn.peer().name` after `accept` returns.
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
///
/// Each variant owns the data it needs; the type system makes invalid
/// combinations impossible by construction.
pub enum TlsClientMode {
    /// One-way TLS: client verifies the server cert chain only.
    ///
    /// Suitable for read-only inspection tools that do not need mutual
    /// authentication. `additional_verifier` is an optional operator hook
    /// layered on top of rustls's default X.509 chain check.
    ServerAuth {
        /// Trust anchor store for server cert chain validation.
        root_store: Arc<rustls::RootCertStore>,
        /// Optional extra verification hook (CN/SAN match, fingerprint pin).
        additional_verifier: Option<Arc<dyn ServerCertVerifier>>,
    },
    /// Mutual TLS: both client and server present and verify certs.
    ///
    /// Expected by OTP nodes configured with
    /// `{verify, verify_peer}, {fail_if_no_peer_cert, true}` in their
    /// SSL dist options.
    MutualAuth {
        /// Trust anchor store for server cert chain validation.
        root_store: Arc<rustls::RootCertStore>,
        /// Client certificate chain presented during the TLS handshake.
        client_cert_chain: Vec<CertificateDer<'static>>,
        /// Client private key matching `client_cert_chain`.
        client_private_key: PrivateKeyDer<'static>,
        /// Optional extra verification hook (CN/SAN match, fingerprint pin).
        additional_verifier: Option<Arc<dyn ServerCertVerifier>>,
    },
    /// No certificate verification.
    ///
    /// **Test fixtures only; never use in production.** Both the client
    /// and the server skip all X.509 chain validation. Useful for in-process
    /// harness tests where generating a valid CA-signed chain is inconvenient.
    Insecure,
}

impl std::fmt::Debug for TlsClientMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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

/// Verification posture for the acceptor (TlsListener) side.
///
/// Each variant owns the data it needs; the type system makes invalid
/// combinations impossible by construction.
pub enum TlsServerMode {
    /// Server presents its cert; clients do not authenticate via cert.
    ServerAuth,
    /// Server presents its cert AND verifies the client's cert.
    ///
    /// Both fields are required: MutualAuth's contract requires explicit
    /// policy. `client_cert_store` drives X.509 chain validation against
    /// known trust anchors; `client_cert_verifier` is the operator hook that
    /// runs after chain validation passes (hostname / SAN match, fingerprint
    /// pin, etc.). rustls has no implicit anchor for client certs, and
    /// silently installing an accept-anything verifier would defeat the mode,
    /// so the store and hook are both mandatory.
    MutualAuth {
        /// Trust anchor store used to validate the client cert chain.
        client_cert_store: Arc<rustls::RootCertStore>,
        /// Required client cert verification hook, called after chain
        /// validation passes.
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

impl std::fmt::Debug for TlsServerMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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
    /// Verification posture, owning the per-mode material.
    pub mode: TlsClientMode,
    /// Override the SNI hostname sent during the TLS handshake.
    ///
    /// By default the adapter uses the peer's host string extracted from
    /// the `NodeName`, mirroring OTP's `{server_name_indication, Host}`
    /// in `inet_tls_dist:do_setup/7`. Operators fronting TLS at a load
    /// balancer or testing against self-signed certs may need to override.
    pub server_name_override: Option<ServerName<'static>>,
    /// Allowed TLS protocol versions.
    ///
    /// Default for the config helpers: `[TLSv1.3, TLSv1.2]` (matching OTP's
    /// `inet_tls_dist` default). An empty list selects no protocols and is
    /// rejected by the config builders with [`ConfigError::InvalidPolicy`]
    /// rather than silently substituted.
    pub allowed_versions: Vec<&'static rustls::SupportedProtocolVersion>,
    /// Require the server to staple an OCSP response during the TLS handshake.
    ///
    /// When `true`, the server cert verifier rejects a server that does not
    /// include a stapled OCSP response in the `CertificateStatus` message.
    /// This is enforced in the custom `verify_server_cert` callback before the
    /// dist handshake starts.
    ///
    /// Only the authenticated modes ([`TlsClientMode::ServerAuth`] /
    /// [`TlsClientMode::MutualAuth`]) install a verifier, so this requirement
    /// is meaningful only there: combining it with
    /// [`TlsClientMode::Insecure`] is rejected by the config builders with
    /// [`ConfigError::InvalidPolicy`].
    ///
    /// Grounded in rustls 0.23's `ServerCertVerifier::verify_server_cert`
    /// signature, which receives `ocsp_response: &[u8]` and leaves enforcement
    /// to the verifier implementation.
    ///
    /// Default: `false`.
    pub require_ocsp_staple: bool,
}

impl std::fmt::Debug for TlsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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

/// TLS configuration for the acceptor (`TlsListener`) side.
pub struct TlsServerConfig {
    /// Verification posture, owning the per-mode material.
    pub mode: TlsServerMode,
    /// Server certificate chain in DER format.
    pub server_cert_chain: Vec<CertificateDer<'static>>,
    /// Server private key in DER format.
    pub server_private_key: PrivateKeyDer<'static>,
    /// Allowed TLS protocol versions.
    ///
    /// Default for the config helpers: `[TLSv1.3, TLSv1.2]` (matching OTP's
    /// `inet_tls_dist` default).
    pub allowed_versions: Vec<&'static rustls::SupportedProtocolVersion>,
    /// DER-encoded OCSP response to staple to the server's certificate.
    ///
    /// When `Some`, the response is attached to the server's `CertifiedKey`
    /// and sent to connecting clients as a `CertificateStatus` message during
    /// the TLS handshake. Clients that set `require_ocsp_staple = true` in
    /// their [`TlsConfig`] will require this field to be non-empty.
    ///
    /// Ignored under [`TlsServerMode::Insecure`], where stapling is not
    /// meaningful.
    ///
    /// Grounded in rustls 0.23's `ConfigBuilder::with_single_cert_with_ocsp`,
    /// which sets `CertifiedKey::ocsp = Some(ocsp)` on the server's certified key.
    ///
    /// Default: `None` (no staple).
    pub ocsp_response: Option<Vec<u8>>,
}

impl std::fmt::Debug for TlsServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsServerConfig")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// TlsConnectOptions
// ---------------------------------------------------------------------------

/// Options for [`crate::blocking::tls::connect`].
pub struct TlsConnectOptions {
    /// EPMD connection options (port, timeouts, address family).
    pub epmd: EpmdConnectOptions,
    /// TCP connect timeout, and the whole-handshake deadline for the
    /// client side of a connection (TCP connect, TLS negotiation, and the
    /// dist handshake share one deadline). Default: 10 s.
    ///
    /// The deadline is re-checked between TLS driver calls and each check
    /// refreshes the socket read/write timeout to the remaining budget, so
    /// the socket timeout is per operation. One `complete_io` call may
    /// itself perform several socket reads under the timeout installed on
    /// entry, so a slow-drip peer can overshoot the deadline by one such
    /// operation before the next check fires.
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

/// Options for [`crate::blocking::tls::TlsListener::accept`].
pub struct TlsAcceptOptions {
    /// Whole-handshake deadline for one accepted connection, covering TLS
    /// negotiation plus the dist handshake. Default: 30 s.
    ///
    /// The deadline is re-checked between TLS driver calls and each check
    /// refreshes the socket read/write timeout to the remaining budget, so
    /// the socket timeout is per operation. One `complete_io` call may
    /// itself perform several socket reads under the timeout installed on
    /// entry, so a slow-drip peer can overshoot the deadline by one such
    /// operation before the next check fires.
    pub accept_timeout: Duration,
    /// Tick configuration for the post-handshake connection.
    pub tick: TickConfig,
    /// TLS server configuration.
    pub tls: TlsServerConfig,
    /// Reject inbound connections whose peer IP is outside the listener's
    /// local subnet.
    ///
    /// Mirrors OTP's `check_ip/2` in `inet_tcp_dist` (shared
    /// between plaintext and TLS dist adapters in OTP). When `true`, the
    /// listener compares the peer's IP against the local interface's exact
    /// netmask using `if_addrs::get_if_addrs()`, mirroring OTP's bitwise
    /// `PeerIp band Netmask =:= ListenIp band Netmask` test.
    ///
    /// Default: `false` (matching OTP's default when `check_ip` env var is
    /// unset).
    pub check_ip: bool,
    /// Source of the local-interface list the `check_ip` filter scans.
    ///
    /// Defaults to `crate::blocking::system_iface_provider()`,
    /// which calls `if_addrs::get_if_addrs()`. Integration tests substitute
    /// a fake provider (returning a scripted interface list) to exercise
    /// the rejection path of the acceptor without spoofing the kernel's
    /// peer IP. Ignored when `check_ip == false`.
    pub iface_provider: crate::blocking::SharedIfaceProvider,
    /// Assign a concrete node identity to an inbound dynamic-name peer.
    ///
    /// Called when the connecting initiator sends `DFLAG_NAME_ME` (its local
    /// node name is `nonode@nohost`, the anonymous / test-node placeholder).
    /// The closure receives the `host` string extracted from the initiator's
    /// `send_name` frame and returns `Some((name, creation))` to accept the
    /// connection with that identity, or `None` to reject it with
    /// `not_allowed`.
    ///
    /// Mirrors `AcceptOptions::dynamic_name_assigner` in
    /// the plaintext adapter's verifier. Default: `None`, which rejects all
    /// dynamic-name inbound peers.
    ///
    /// Reference: OTP's `dist_util.erl` `recv_name/1` handling of
    /// `DFLAG_NAME_ME`.
    pub dynamic_name_assigner: Option<crate::blocking::DynamicNameAssigner>,
}

// ---------------------------------------------------------------------------
// PEM file helpers
// ---------------------------------------------------------------------------

/// Build a [`TlsConfig`] for `ServerAuth` from a CA PEM file.
///
/// Loads the CA bundle from `ca_pem` and builds a `TlsConfig` with
/// `allowed_versions = [TLSv1.3, TLSv1.2]` and `server_name_override = None`.
/// Callers wanting different defaults build `TlsConfig` by hand.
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
///
/// Loads the CA bundle from `ca_pem`, the client cert chain from `cert_pem`,
/// and the private key from `key_pem`. Sets
/// `allowed_versions = [TLSv1.3, TLSv1.2]` and `server_name_override = None`.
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
///
/// Loads the server cert chain from `cert_pem` and the private key from
/// `key_pem`. Sets `allowed_versions = [TLSv1.3, TLSv1.2]`. No client cert
/// verification.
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

/// Build a [`TlsServerConfig`] for `MutualAuth` from PEM files.
///
/// Loads the CA bundle for client cert chain validation from `ca_pem`, the
/// server cert chain from `cert_pem`, and the private key from `key_pem`.
/// `client_cert_verifier` is required; see the [`TlsServerMode`] docs for
/// why it is not optional.
pub fn tls_server_config_mutual_auth_from_pem_files(
    ca_pem: &Path,
    cert_pem: &Path,
    key_pem: &Path,
    client_cert_verifier: Arc<dyn ClientCertVerifier>,
) -> Result<TlsServerConfig, ConfigError> {
    let client_cert_store = Arc::new(load_ca_store(ca_pem)?);
    let chain = load_cert_chain(cert_pem)?;
    let key = load_private_key(key_pem)?;
    Ok(TlsServerConfig {
        mode: TlsServerMode::MutualAuth {
            client_cert_store,
            client_cert_verifier,
        },
        server_cert_chain: chain,
        server_private_key: key,
        allowed_versions: vec![&rustls::version::TLS13, &rustls::version::TLS12],
        ocsp_response: None,
    })
}

// ---------------------------------------------------------------------------
// In-memory PEM helpers
// ---------------------------------------------------------------------------
// These mirror the PEM file helpers above but read from caller-supplied bytes
// (environment variables, secrets managers, in-process generated material)
// via `io::Cursor` instead of a `File`.  The error type is the same
// `ConfigError`; `InvalidPemBytes` / `NoCertsInBytes` carry a label string
// instead of a `PathBuf` since there is no file path to report.
// ---------------------------------------------------------------------------

/// Build a [`TlsConfig`] for `ServerAuth` from CA PEM bytes.
///
/// Accepts a DER-encoded or PEM-encoded CA bundle supplied as raw bytes --
/// for example from an environment variable or a secrets manager.  Produces
/// the same `TlsConfig` as [`tls_config_server_auth_from_pem_files`] with
/// `allowed_versions = [TLSv1.3, TLSv1.2]`, `server_name_override = None`,
/// and `require_ocsp_staple = false`.
pub fn tls_config_server_auth_from_pem_bytes(ca_pem: &[u8]) -> Result<TlsConfig, ConfigError> {
    let root_store = parse_ca_store_from_bytes(ca_pem, "ca")?;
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

/// Build a [`TlsConfig`] for `MutualAuth` from PEM bytes.
///
/// `ca_pem`, `cert_pem`, and `key_pem` are caller-supplied PEM bytes.
/// Produces the same `TlsConfig` as [`tls_config_mutual_auth_from_pem_files`]
/// with `allowed_versions = [TLSv1.3, TLSv1.2]`, `server_name_override = None`,
/// and `require_ocsp_staple = false`.
pub fn tls_config_mutual_auth_from_pem_bytes(
    ca_pem: &[u8],
    cert_pem: &[u8],
    key_pem: &[u8],
) -> Result<TlsConfig, ConfigError> {
    let root_store = parse_ca_store_from_bytes(ca_pem, "ca")?;
    let client_cert_chain = parse_cert_chain_from_bytes(cert_pem, "cert")?;
    let client_private_key = parse_private_key_from_bytes(key_pem, "key")?;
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

/// Build a [`TlsServerConfig`] for `ServerAuth` from PEM bytes.
///
/// `cert_pem` and `key_pem` are caller-supplied PEM bytes.
/// Produces the same `TlsServerConfig` as
/// [`tls_server_config_server_auth_from_pem_files`] with
/// `allowed_versions = [TLSv1.3, TLSv1.2]` and `ocsp_response = None`.
pub fn tls_server_config_server_auth_from_pem_bytes(
    cert_pem: &[u8],
    key_pem: &[u8],
) -> Result<TlsServerConfig, ConfigError> {
    let chain = parse_cert_chain_from_bytes(cert_pem, "cert")?;
    let key = parse_private_key_from_bytes(key_pem, "key")?;
    Ok(TlsServerConfig {
        mode: TlsServerMode::ServerAuth,
        server_cert_chain: chain,
        server_private_key: key,
        allowed_versions: vec![&rustls::version::TLS13, &rustls::version::TLS12],
        ocsp_response: None,
    })
}

/// Build a [`TlsServerConfig`] for `MutualAuth` from PEM bytes.
///
/// `ca_pem`, `cert_pem`, and `key_pem` are caller-supplied PEM bytes.
/// `client_cert_verifier` is required; see the `TlsServerMode` docs.
/// Produces the same `TlsServerConfig` as
/// [`tls_server_config_mutual_auth_from_pem_files`] with
/// `allowed_versions = [TLSv1.3, TLSv1.2]` and `ocsp_response = None`.
pub fn tls_server_config_mutual_auth_from_pem_bytes(
    ca_pem: &[u8],
    cert_pem: &[u8],
    key_pem: &[u8],
    client_cert_verifier: Arc<dyn ClientCertVerifier>,
) -> Result<TlsServerConfig, ConfigError> {
    let client_cert_store = Arc::new(parse_ca_store_from_bytes(ca_pem, "ca")?);
    let chain = parse_cert_chain_from_bytes(cert_pem, "cert")?;
    let key = parse_private_key_from_bytes(key_pem, "key")?;
    Ok(TlsServerConfig {
        mode: TlsServerMode::MutualAuth {
            client_cert_store,
            client_cert_verifier,
        },
        server_cert_chain: chain,
        server_private_key: key,
        allowed_versions: vec![&rustls::version::TLS13, &rustls::version::TLS12],
        ocsp_response: None,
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
    // Accepts PKCS8, RSA, and EC private key PEM sections.
    let key = PrivateKeyDer::from_pem_reader(&mut reader).map_err(|e| ConfigError::InvalidPem {
        path: key_pem.to_owned(),
        source: e,
    })?;
    Ok(key)
}

fn parse_ca_store_from_bytes(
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

fn parse_cert_chain_from_bytes(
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

fn parse_private_key_from_bytes(
    bytes: &[u8],
    label: &'static str,
) -> Result<PrivateKeyDer<'static>, ConfigError> {
    let mut reader = BufReader::new(std::io::Cursor::new(bytes));
    PrivateKeyDer::from_pem_reader(&mut reader)
        .map_err(|e| ConfigError::InvalidPemBytes { label, source: e })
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
) -> Result<rustls::ClientConfig, TlsDistBlockingError> {
    use rustls::ClientConfig;

    validate_client_policy(tls)
        .map_err(|source| TlsDistBlockingError::TlsConfiguration { source })?;
    let versions = tls.allowed_versions.clone();

    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let make_client_builder = || {
        ClientConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&versions)
            .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                source: ConfigError::TlsConfig { source: e },
            })
    };

    let config = match &tls.mode {
        TlsClientMode::Insecure => {
            let verifier = Arc::new(crate::blocking::tls::verifier::NoOpServerVerifier);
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
            .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                source: ConfigError::VerifierBuild { source: e },
            })?;

            // Use CatchUnwindServerVerifier when an extra hook is present OR
            // when the caller requires OCSP stapling; the latter needs the
            // ocsp_response slice that only arrives in verify_server_cert.
            let verifier: Arc<dyn rustls::client::danger::ServerCertVerifier> =
                if additional_verifier.is_some() || tls.require_ocsp_staple {
                    Arc::new(crate::blocking::tls::verifier::CatchUnwindServerVerifier {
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
            .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                source: ConfigError::VerifierBuild { source: e },
            })?;

            let verifier: Arc<dyn rustls::client::danger::ServerCertVerifier> =
                if additional_verifier.is_some() || tls.require_ocsp_staple {
                    Arc::new(crate::blocking::tls::verifier::CatchUnwindServerVerifier {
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
                .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                    source: ConfigError::TlsConfig { source: e },
                })?
        }
    };

    Ok(config)
}

/// Build a [`rustls::ServerConfig`] from a [`TlsServerConfig`].
pub(crate) fn build_server_config(
    tls: &TlsServerConfig,
) -> Result<rustls::ServerConfig, TlsDistBlockingError> {
    use rustls::ServerConfig;

    // Same empty-policy rejection as the client builder: an empty allow-list
    // selects no protocols rather than a default.
    if tls.allowed_versions.is_empty() {
        return Err(TlsDistBlockingError::TlsConfiguration {
            source: ConfigError::InvalidPolicy {
                reason: "allowed_versions is empty; name at least one protocol version",
            },
        });
    }
    let versions = tls.allowed_versions.clone();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let make_server_builder = || {
        ServerConfig::builder_with_provider(Arc::clone(&provider))
            .with_protocol_versions(&versions)
            .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                source: ConfigError::TlsConfig { source: e },
            })
    };

    let config = match &tls.mode {
        TlsServerMode::Insecure => {
            let client_verifier = Arc::new(crate::blocking::tls::verifier::NoOpClientVerifier);
            // Insecure mode: OCSP stapling is not meaningful (test-only); ignore
            // ocsp_response and always use with_single_cert.
            make_server_builder()?
                .with_client_cert_verifier(client_verifier)
                .with_single_cert(
                    tls.server_cert_chain.clone(),
                    tls.server_private_key.clone_key(),
                )
                .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                    source: ConfigError::TlsConfig { source: e },
                })?
        }
        TlsServerMode::ServerAuth => {
            let builder = make_server_builder()?.with_no_client_auth();
            // Attach the OCSP staple when provided, using rustls 0.23's
            // with_single_cert_with_ocsp (sets CertifiedKey::ocsp = Some(ocsp)).
            if let Some(ocsp) = tls.ocsp_response.clone() {
                builder
                    .with_single_cert_with_ocsp(
                        tls.server_cert_chain.clone(),
                        tls.server_private_key.clone_key(),
                        ocsp,
                    )
                    .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                        source: ConfigError::TlsConfig { source: e },
                    })?
            } else {
                builder
                    .with_single_cert(
                        tls.server_cert_chain.clone(),
                        tls.server_private_key.clone_key(),
                    )
                    .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                        source: ConfigError::TlsConfig { source: e },
                    })?
            }
        }
        TlsServerMode::MutualAuth {
            client_cert_store,
            client_cert_verifier,
        } => {
            // Step 1: build the WebPki chain verifier from the operator's
            // trust store.  This mirrors what build_client_config does on the
            // initiator side: chain validation is always delegated to a real
            // WebPki verifier so the caller hook truly fires "after chain
            // validation passes," matching OTP's verify_client/3 model.
            let chain_verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
                Arc::clone(client_cert_store),
                Arc::clone(&provider),
            )
            .build()
            .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                source: ConfigError::VerifierBuild { source: e },
            })?;

            // Step 2: wrap both in CatchUnwindClientVerifier, which does
            // chain validation first and then calls the caller hook.
            let client_verifier: Arc<dyn rustls::server::danger::ClientCertVerifier> =
                Arc::new(crate::blocking::tls::verifier::CatchUnwindClientVerifier {
                    chain: chain_verifier,
                    extra: Arc::clone(client_cert_verifier),
                });

            let builder = make_server_builder()?.with_client_cert_verifier(client_verifier);

            if let Some(ocsp) = tls.ocsp_response.clone() {
                builder
                    .with_single_cert_with_ocsp(
                        tls.server_cert_chain.clone(),
                        tls.server_private_key.clone_key(),
                        ocsp,
                    )
                    .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                        source: ConfigError::TlsConfig { source: e },
                    })?
            } else {
                builder
                    .with_single_cert(
                        tls.server_cert_chain.clone(),
                        tls.server_private_key.clone_key(),
                    )
                    .map_err(|e| TlsDistBlockingError::TlsConfiguration {
                        source: ConfigError::TlsConfig { source: e },
                    })?
            }
        }
    };

    Ok(config)
}
