//! Error types for the distribution client layer.

use erly_symbols::NodeName;
use thiserror::Error;

/// Distribution-layer error.
///
/// Wraps protocol errors from `erly-erldist-tokio` and `erly-epmd-tokio` plus
/// DREAM-specific routing errors that have no erly analogue.
#[derive(Debug, Error)]
pub enum DistError {
    /// The original cookie authority cannot supply a protocol cookie.
    #[error("distribution cookie resolution failed: {0}")]
    CookieResolution(#[from] erly_erldist::CookieResolverError),
    /// The distribution handshake or connection failed.
    ///
    /// Wraps `erly_erldist_tokio::DistTokioError`.
    #[error("distribution connection error: {0}")]
    Connection(#[from] erly_erldist_tokio::DistTokioError),

    /// A TLS distribution connection or handshake failed.
    ///
    /// Wraps `erly_erldist_tls_tokio::TlsDistTokioError`. A peer presenting no
    /// certificate, or one not chaining to the configured CA, surfaces here as
    /// a TLS-handshake / cert-verification failure: the mutual-TLS node-auth
    /// rejection. A CA-valid client certificate whose CN/SAN does not match
    /// the node name claimed in the distribution handshake also surfaces here;
    /// the acceptor drops it before returning an established peer.
    #[error("TLS distribution connection error: {0}")]
    Tls(#[from] erly_erldist_tls_tokio::TlsDistTokioError),

    /// A dynamic handshake completed without retaining its admitted identity.
    ///
    /// The erly adapter must invoke the admission callback before sending the
    /// challenge reply. Reaching an established connection without that
    /// reservation would make safe VM-domain adoption impossible.
    #[error("dynamic distribution handshake completed without an identity reservation")]
    DynamicNameAdmissionMissing,

    /// A standalone dynamic client has no VM domain that can adopt its name.
    ///
    /// NameMe returns an exact local identity which must be committed before a
    /// connection can become routable. The node coordinator supplies that
    /// authority; standalone client maps deliberately reject this mode.
    #[error("dynamic distribution requires a VM identity adoption owner")]
    DynamicNameAdoptionOwnerRequired,

    /// A NameMe connection was used before its assigned identity was adopted.
    ///
    /// The completed handshake remains quarantined until its exact
    /// `(node, creation)` reservation is committed into a VM identity domain.
    /// No send, poll, routing, or flush operation is permitted before then.
    #[error("dynamic distribution connection is quarantined pending identity adoption")]
    DynamicNameAdoptionPending,

    /// The TLS configuration (cert / key / CA PEM material) could not be loaded.
    ///
    /// Raised when a configured PEM file is missing, unreadable, or contains no
    /// usable certificate / key. Surfaced at `connect`/`bind` time so a
    /// misconfiguration fails loudly rather than at the first handshake.
    #[error("TLS configuration error for {path}: {reason}")]
    TlsConfig {
        /// The PEM path that failed to load.
        path: String,
        /// Human-readable reason.
        reason: String,
    },

    /// EPMD lookup failed (node not found or daemon unreachable).
    #[error("EPMD error: {0}")]
    Epmd(#[from] erly_epmd_tokio::EpmdTokioError),

    /// The target PID was not found in the local process table.
    ///
    /// Per BEAM semantics this is silent for outbound SEND (dead-pid sends are
    /// no-ops). The error variant is exposed so callers that need diagnostics
    /// can distinguish the case. The send is fire-and-forget.
    #[error("local pid not found in process table: {pid}")]
    LocalPidNotFound {
        /// Display of the target pid.
        pid: String,
    },

    /// A connection was requested to a node that is not yet connected, and
    /// DREAM is operating in client-only mode (no EPMD resolution available).
    #[error("no connection to node '{node}' and auto-connect not available")]
    NoConnection {
        /// The target node name.
        node: NodeName,
    },

    /// The decoded control message carries a `to` pid that references a
    /// remote node; DREAM cannot route it locally.
    ///
    /// Relaying belongs to the node coordinator; a single connection cannot
    /// route this target locally, so it surfaces as an error.
    #[error("cannot route message to remote pid on node '{node}'")]
    RemoteRoutingNotSupported {
        /// The node the pid belongs to.
        node: NodeName,
    },

    /// An ETF term could not be converted to a DREAM `Term`.
    ///
    /// The distribution layer must translate `erly_etf::Term` representations
    /// (e.g. bignum, binary) into DREAM's subset. Unsupported shapes surface here
    /// rather than panicking.
    #[error("unsupported ETF term shape for conversion to DREAM Term: {reason}")]
    UnsupportedTermShape {
        /// Human-readable description of the unsupported shape.
        reason: &'static str,
    },

    /// A selected immutable carrier failed its sealed semantic projection.

    #[doc(hidden)]
    #[error("owned distribution term projection failed: {reason}")]
    OwnedTermProjection {
        /// Closed lower-boundary failure classification.
        reason: &'static str,
    },

    /// A peer node attempted to intern more atoms than the local table allows.
    ///
    /// Raised when `AtomTableError::CapExceeded` occurs during distribution
    /// frame decoding: a misbehaving or malicious peer could otherwise exhaust
    /// the atom table by sending frames containing many novel atom names.
    ///
    /// The distribution receive loop should close the connection cleanly when
    /// it sees this error, emitting a `tracing::warn!` with the peer name before
    /// doing so. This prevents a single flooded peer from bringing down the VM.
    #[error("atom table cap exceeded during distribution frame decoding")]
    AtomCapExceeded,

    /// An inbound term is outside what the receiver can represent.
    ///
    /// Raised when a decoded payload exhausts a representation bound or the
    /// node-entry quota. The carrying connection is closed rather than
    /// consuming the message without delivering it.
    #[error("inbound distribution term exceeds the receiver's representation limits")]
    InboundTermUnbuildable,

    /// Inbound event or relationship storage refused before publication.
    #[error("inbound distribution storage capacity exhausted")]
    InboundStorageCapacity,

    /// A prior decoded batch must finish before another batch can be admitted.
    #[error("an inbound distribution batch is already retained for retry")]
    InboundBatchPending,

    /// Inbound routing requires the canonical owning VM binding.
    #[error("inbound distribution connection has no VM owner binding")]
    InboundOwnerUnbound,

    /// A decoded source names another VM destination.
    #[error("inbound distribution retry belongs to another VM destination")]
    InboundDestinationChanged,

    /// The owning VM could not mint its local distribution controller.
    #[error("cannot bind distribution controller to owning VM: {0}")]
    ControllerIdentity(#[from] dreamvm_term::VmIdentityError),

    /// A source-erased wire identity had an invalid exact-current shape.
    ///
    /// This is a protocol failure, not an unsupported payload to skip: keeping
    /// the connection open would let later frames reuse ambiguous authority.
    #[error("invalid identity in distribution frame: {0}")]
    IdentityClassification(#[from] dreamvm_term::IdentityClassificationError),

    /// A control-field identity expected to target this VM classified as
    /// external (foreign or stale) instead.
    #[error("distribution control field {kind} is not an exact-current local identity: {value}")]
    NonLocalControlIdentity {
        /// Control-field kind.
        kind: &'static str,
        /// Canonical wire value for diagnostics.
        value: String,
    },

    /// A control-field identity that OTP requires to be external named this
    /// VM's exact current incarnation instead.
    #[error("distribution control field {kind} must be external: {value}")]
    UnexpectedLocalControlIdentity {
        /// Control-field role.
        kind: &'static str,
        /// Canonical wire value for diagnostics.
        value: String,
    },

    /// A relationship or exit control claimed a source owned by a different
    /// distribution peer.
    ///
    /// OTP binds these opcode-specific source fields to the connection's
    /// distribution entry. Other semantic sender fields are intentionally not
    /// subject to this check.
    #[error(
        "distribution {opcode} source belongs to '{actual}', but frame arrived from '{expected}'"
    )]
    PeerSourceMismatch {
        /// Distribution operation whose source is connection-bound.
        opcode: &'static str,
        /// Peer negotiated by the connection handshake.
        expected: NodeName,
        /// Node named by the control-message source pid.
        actual: String,
    },
}
