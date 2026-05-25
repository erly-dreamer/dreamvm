//! Error type for `rizer-cover-blocking`.
//!
//! The canonical [`TermDescription`] type is re-exported from `rizer-etf`
//! per the project-level pitfall note -- no local redefinition.

use rizer_symbols::Atom;

pub use rizer_etf::TermDescription;

use crate::types::{CoverPath, CoverageMode};

/// Errors returned by [`crate::CoverSession`] and
/// [`crate::ClusterCoverSession`] methods.
#[allow(missing_docs)] // Struct fields within error variants are self-documenting.
#[derive(Debug, thiserror::Error)]
pub enum CoverClientError {
    /// Peer reported `coverage_support() = false` and the consumer asked for
    /// `CoverPath::Native` explicitly (or `Auto` resolved to no viable native
    /// path).
    #[error("native coverage not available on peer: {reason}")]
    CoverNotAvailable {
        /// Human-readable reason from the peer-side error term.
        reason: String,
    },

    /// Requested mode is not supported on the resolved path (e.g. `Branch` on
    /// `Native`, `Line` on `Native` for a module compiled without
    /// `[line_coverage]`).
    #[error("coverage mode {mode:?} is not supported on path {path:?}")]
    CoverModeUnsupported {
        /// The mode that was requested.
        mode: CoverageMode,
        /// The path that does not support it.
        path: CoverPath,
    },

    /// Form-patch path failed to recompile / reload a module.
    #[error("instrumentation failed for module {module}: {reason}")]
    InstrumentationFailed {
        /// The module that failed to instrument.
        module: Atom,
        /// Human-readable failure reason.
        reason: String,
    },

    /// Form-patch path needs `rizer_companion` for the beam-loading helpers;
    /// the companion library is absent on the peer.
    #[error("form-patch path requires rizer_companion: {reason}")]
    CompanionRequired {
        /// Static description of which step failed.
        reason: &'static str,
    },

    /// `AnchorPolicy::RequireAnchor` selected but the companion library is not
    /// on the peer's code path.
    #[error("anchor required but companion not available: {reason}")]
    AnchorRequired {
        /// Static description of why the anchor could not be installed.
        reason: &'static str,
    },

    /// Adapter-level transport failure.
    #[error("adapter error: {0}")]
    Adapter(String),

    /// The registered action count for an anchor `cleanup_anchor` RPC
    /// overflows `i32`, the wire width the companion expects.
    #[error(transparent)]
    ActionCountOverflow(#[from] rizer_anchor::ActionCountOverflow),

    /// The underlying connection did not negotiate `DFLAG_SPAWN`; erpc methods
    /// require it.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] rizer_rpc::SpawnNotNegotiated),

    /// Reply term did not match any expected shape for the driven BIF or cover
    /// RPC.
    #[error("unexpected reply in {context}: {term:?}")]
    UnexpectedReply {
        /// The BIF or RPC call whose reply was malformed.
        context: &'static str,
        /// Description of the unexpected term.
        term: TermDescription,
    },

    /// Per-peer cluster-session error surfaced from the fan-out layer.
    /// Carries a human-readable description; the raw `SessionError` is not
    /// kept because `SessionError<E>` only implements `Error` when `E: Error`.
    #[error("cluster session error: {0}")]
    Cluster(String),

    /// Form-patch path: module already instrumented by another cover-server
    /// session on the peer. Honour multi-tenancy.
    #[error("module {module} is already covered by another session")]
    AlreadyCovered {
        /// The module that is already covered.
        module: Atom,
    },

    /// `get_coverage/2` / equivalent called on a module that was never
    /// instrumented by this session.
    #[error("module {module} is not covered by this session")]
    NotCovered {
        /// The module that was not instrumented by this session.
        module: Atom,
    },

    /// The form-patch path has not been implemented yet (chunk B). Returned
    /// when `CoverPath::FormPatch` (or `Auto` resolving to `FormPatch`) is
    /// selected in chunk A.
    #[error("form-patch path deferred to chunk B: {reason}")]
    FormPatchDeferred {
        /// Static description of why form-patch was needed but not available.
        reason: &'static str,
    },

    /// `code:reset_coverage/1` returned `{error, Reason}`. Distinct from
    /// [`CoverClientError::CoverNotAvailable`], which covers the
    /// `coverage_support() = false` path only.
    #[error("reset_coverage failed: {reason}")]
    ResetFailed {
        /// Human-readable reason from the peer-side error term.
        reason: String,
    },
}
