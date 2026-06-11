//! Error type for `erly-cover-blocking`.
//!
//! The canonical [`TermDescription`] type is re-exported from `erly-etf`
//! per the project-level pitfall note -- no local redefinition.

use erly_etf::Term;
use erly_symbols::Atom;

pub use erly_etf::TermDescription;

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

    /// Form-patch path needs `erly_companion` for the beam-loading helpers;
    /// the companion library is absent on the peer.
    #[error("form-patch path requires erly_companion: {reason}")]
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
    ///
    /// The typed source is boxed and preserved so consumers can downcast or
    /// walk the source chain. Previously stringified; widened to keep the
    /// chain intact.
    #[error("adapter error: {source}")]
    Adapter {
        /// The typed adapter error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },

    /// The registered action count for an anchor `cleanup_anchor` RPC
    /// overflows `i32`, the wire width the companion expects.
    #[error(transparent)]
    ActionCountOverflow(#[from] erly_anchor::ActionCountOverflow),

    /// The underlying connection did not negotiate `DFLAG_SPAWN`; erpc methods
    /// require it.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] erly_rpc::SpawnNotNegotiated),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope
    /// that does not map to a special cover outcome.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3`). The full reason term is preserved so
    /// consumers can write cross-capability retry logic against the uniform
    /// top-level `BadRpc` convention. The special cover badrpc shapes
    /// (`coverage_support/0` undef -> [`CoverClientError::CoverageSupportUndef`],
    /// `get_coverage/2` badarg -> [`CoverClientError::NotCovered`],
    /// `elixir_erl` undef -> [`CoverClientError::InstrumentationFailed`]) are
    /// discriminated before this catch-all and keep their dedicated variants.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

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
    ///
    /// The typed source is boxed so consumers can downcast or walk the source
    /// chain. The boxing sidesteps the `SessionError<E>: Error only when
    /// E: Error` bound; the concrete `E` is captured at the call site where
    /// it is known to satisfy `Error + Send + Sync`.
    #[error("cluster session error: {source}")]
    Cluster {
        /// The typed cluster error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },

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

    /// `code:coverage_support/0` is not exported on the peer, indicating the
    /// peer runs an OTP version older than 27. The minimum supported peer OTP
    /// version for the native path is 27.0 (see `mise.toml`). Surfaced via a
    /// `{badrpc, {'EXIT', {undef, _}}}` reply. Callers should inspect the peer
    /// version or switch to `CoverPath::FormPatch`.
    #[error(
        "code:coverage_support/0 is undefined on peer (OTP < 27?); \
         native path requires OTP 27+"
    )]
    CoverageSupportUndef,
}
