//! Error types for `rizer-anchor`.
//!
//! The canonical [`TermDescription`] type is re-exported from `rizer-etf`
//! per AGENTS.md's pitfall note -- no local redefinition.

use rizer_etf::Term;
use rizer_rpc::SpawnNotNegotiated;
use rizer_symbols::Pid;

pub use rizer_etf::TermDescription;

// ---------------------------------------------------------------------------
// AnchorError
// ---------------------------------------------------------------------------

/// Errors returned by [`Anchor`](crate::Anchor) methods.
///
/// Generic over the adapter's error type `E` so the error chain is
/// typed end-to-end and consumers can downcast to `E` when needed.
#[derive(Debug, thiserror::Error)]
pub enum AnchorError<E: std::error::Error + 'static> {
    /// Companion library is missing, mismatched, or returned its own
    /// error.
    #[error("companion error: {0}")]
    Companion(#[source] CompanionError),

    /// `rizer-rpc` did not complete cleanly (badrpc, timeout,
    /// node-not-connected). Carries the final [`rizer_rpc::Status`]
    /// at the point the RPC was abandoned.
    #[error("rpc did not complete: {0:?}")]
    Rpc(rizer_rpc::Status),

    /// Adapter-level transport failure surfaced verbatim.
    #[error("adapter transport failed: {0}")]
    Adapter(#[source] E),

    /// Spawn was not negotiated for this connection but an erpc call
    /// was attempted when building the install / update / ping /
    /// cleanup RPC. The wire layer never triggers this for standard
    /// RPC calls (ADR 0012).
    #[error("rpc encode failed: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

    /// Reply term did not match any expected shape. Carries the
    /// companion function whose reply was malformed and a description
    /// of the term that arrived.
    #[error("unexpected reply to {context}: {term:?}")]
    UnexpectedReply {
        /// The companion function whose reply was malformed (e.g.
        /// `rizer_companion:install_anchor`).
        context: &'static str,
        /// Description of the reply term as received. Uses
        /// [`TermDescription`] from `rizer-etf` so the type is
        /// canonical -- no local redefinition.
        term: TermDescription,
    },

    /// The companion accepted `install_anchor` and spawned the
    /// peer-side process, but the reply path failed before the Rust
    /// side observed `{ok, AnchorPid}`. The peer-side anchor is alive
    /// (or has already run its cleanup on disconnect) and is untracked
    /// from the Rust side. See *Install failure semantics* in the scope
    /// doc.
    #[error("install completed on peer but reply was lost; orphan state: {last_known_state:?}")]
    OrphanedInstall {
        /// Spawned pid, if it could be extracted from a partial reply.
        /// `None` if the reply never arrived in a parseable form.
        likely_anchor_pid: Option<Pid>,
        /// What the Rust side knows about the peer-side process state.
        last_known_state: OrphanState,
    },
}

impl<E: std::error::Error + 'static> From<SpawnNotNegotiated> for AnchorError<E> {
    fn from(e: SpawnNotNegotiated) -> Self {
        AnchorError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// OrphanState
// ---------------------------------------------------------------------------

/// What the Rust side last knew about the orphaned peer-side anchor
/// process when `install` failed mid-flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrphanState {
    /// The underlying connection was observed to drop before the reply
    /// timeout fired. The peer-side anchor's `{nodedown, _}` has fired
    /// (or is about to); the registered actions have run (or are
    /// running).
    DisconnectFired,

    /// The reply receive timed out with no signal from the connection.
    /// The peer-side anchor may still be alive and monitoring
    /// `LocalNode`; it will run cleanup whenever the connection
    /// eventually drops.
    Unknown,
}

// ---------------------------------------------------------------------------
// CompanionError
// ---------------------------------------------------------------------------

/// Errors originating from the peer-side companion library or from
/// the companion-loading sequence.
#[derive(Debug, thiserror::Error)]
pub enum CompanionError {
    /// The peer's OTP major version falls outside the bundled
    /// `rizer-companion-beams` matrix.
    #[error(
        "peer OTP major {saw} is outside the bundled companion range \
         ({} - {})",
        range.0,
        range.1
    )]
    PeerOtpUnsupported {
        /// The OTP major version the peer reported.
        saw: u32,
        /// Inclusive range of OTP major versions the bundled matrix
        /// covers `(min, max)`.
        range: (u32, u32),
    },

    /// `code:load_binary(rizer_companion, _, <bytes>)` over rpc returned
    /// an error. Carries the peer's error term.
    #[error("companion load failed: {reason:?}")]
    CompanionLoadFailed {
        /// The error reason the peer returned from `code:load_binary/3`.
        reason: Term,
    },

    /// The peer already had a `rizer_companion` loaded with a different
    /// `vsn` than this build ships, and the peer refused to overwrite it.
    #[error("companion version mismatch: peer has vsn {peer_vsn}, we need {our_vsn}")]
    CompanionVsnMismatch {
        /// The version number reported by the already-loaded companion.
        peer_vsn: u32,
        /// The version this build expects (`COMPANION_PROTOCOL_VSN`).
        our_vsn: u32,
    },

    /// A `CleanupAction` shape passed the Rust-side type check but
    /// failed the companion's validation (`{error, {bad_action, _}}`).
    #[error("companion rejected action: {reason}")]
    InvalidAction {
        /// Human-readable description of why the action was rejected.
        reason: &'static str,
    },

    /// Companion returned `{error, Reason}` with a reason term we
    /// forward verbatim. Covers `noproc`, `timeout`, `badarg`, and any
    /// other peer-side error.
    #[error("peer-side companion error: {reason:?}")]
    PeerError {
        /// The `Reason` term from the `{error, Reason}` reply.
        reason: Term,
    },
}
