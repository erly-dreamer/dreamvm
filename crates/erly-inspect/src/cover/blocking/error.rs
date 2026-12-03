//! Error type for `erly_inspect::cover::blocking`.
//!
//! [`TermDescription`] is re-exported from `erly-etf` so callers can name the
//! type behind [`CoverClientError::UnexpectedReply`] without a direct
//! `erly-etf` dependency.

use erly_etf::Term;
use erly_symbols::Atom;

pub use erly_etf::TermDescription;

use crate::cover::blocking::types::{CoverPath, CoverageMode};

/// Errors returned by [`crate::cover::blocking::CoverSession`] and
/// [`crate::cover::blocking::ClusterCoverSession`] methods.
#[allow(missing_docs)] // Struct fields within error variants are self-documenting.
#[derive(Debug, thiserror::Error)]
pub enum CoverClientError {
    /// Peer reported `coverage_support() = false` and the caller asked for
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

    /// `AnchorPolicy::RequireAnchor` selected but the anchor could not be
    /// installed. This covers every [`crate::anchor::AnchorError`] shape the
    /// install drive can produce: the companion library absent or
    /// version-mismatched, an incomplete anchor RPC, a reply deadline, an
    /// orphaned mid-install failure, and remote `{badrpc, _}` envelopes.
    /// The static `reason` names which of those fired; callers who need the
    /// typed cause install through the direct
    /// [`crate::anchor::Anchor`] API instead, which retains it.
    #[error("anchor install failed: {reason}")]
    AnchorRequired {
        /// Static description of why the anchor could not be installed.
        reason: &'static str,
    },

    /// The peer's anchor cleanup reply arrived and reported that one or
    /// more registered actions failed. All registered actions were
    /// attempted; each failure is reported as an
    /// [`ActionFailure`](crate::anchor::ActionFailure) pair and the peer's
    /// anchor process has exited. The session's `Drop` fallback still
    /// fires after this error, mirroring every other `end()` failure.
    #[error(
        "anchor cleanup completed with {count} action failure(s)",
        count = failures.len()
    )]
    CleanupFailed {
        /// The per-action failures the peer reported.
        failures: Vec<crate::anchor::ActionFailure>,
    },

    /// The anchor cleanup reply window expired before the anchor
    /// responded; the peer may still be running actions. The session's
    /// `Drop` fallback still fires after this error.
    #[error(
        "anchor cleanup reply timeout: peer may still be running actions (elapsed: {elapsed:?})"
    )]
    CleanupTimeoutStillRunning {
        /// Approximate elapsed time at the point the timeout fired.
        elapsed: std::time::Duration,
    },

    /// The peer's companion rejected an anchor operation with
    /// `{error, Reason}` (for example `noproc` when the anchor process
    /// is already gone). `call` names the companion operation so cleanup
    /// diagnostics stay specific to cleanup; the original reason term is
    /// preserved.
    #[error("companion error in {call}: {{error, {reason:?}}}")]
    AnchorOperationFailed {
        /// The companion operation whose reply failed.
        call: &'static str,
        /// The `Reason` term from the `{error, Reason}` reply.
        reason: Box<Term>,
    },

    /// Adapter-level transport failure.
    ///
    /// The typed source is boxed and preserved so callers can downcast or
    /// walk the source chain.
    #[error("adapter error: {source}")]
    Adapter {
        /// The typed adapter error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync + 'static>,
    },

    /// The registered action count for an anchor `cleanup_anchor` RPC
    /// overflows `i32`, the wire width the companion expects.
    #[error(transparent)]
    ActionCountOverflow(#[from] crate::anchor::ActionCountOverflow),

    /// The underlying connection did not negotiate `DFLAG_SPAWN`; erpc methods
    /// require it.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] crate::deps::erly_rpc::SpawnNotNegotiated),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope
    /// that does not map to a cover-specific outcome.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3`). The full reason term is preserved so
    /// callers can retry or report against a uniform top-level shape. The
    /// cover-specific badrpc envelopes (`coverage_support/0` undef ->
    /// [`CoverClientError::CoverageSupportUndef`], `get_coverage/2` badarg ->
    /// [`CoverClientError::NotCovered`], `elixir_erl` undef ->
    /// [`CoverClientError::InstrumentationFailed`]) are surfaced as their
    /// dedicated variants before this catch-all fires.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// The caller-side deadline expired before the peer replied. No reply
    /// term was observed for `context`, so there is no shape to describe;
    /// distinct from [`CoverClientError::UnexpectedReply`], which is for a
    /// reply that arrived with the wrong shape.
    #[error("peer reply to {context} timed out")]
    Timeout {
        /// The BIF or RPC call whose reply did not arrive in time.
        context: &'static str,
    },

    /// The distribution channel closed before the peer replied. No reply
    /// term was observed for `context`; distinct from
    /// [`CoverClientError::UnexpectedReply`], which is for a reply that
    /// arrived with the wrong shape.
    #[error("dist channel went down before {context} completed")]
    NodeDown {
        /// The BIF or RPC call that was in flight when the channel closed.
        context: &'static str,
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
    /// The typed source is boxed so callers can downcast or walk the source
    /// chain; the concrete per-peer error type is captured at the call site
    /// where it is known to satisfy `Error + Send + Sync`.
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

    /// Form-patch path: the module's loaded code differs from the object
    /// file on the peer's code path. Uncovering restores that object file,
    /// so covering the module would end with different code running than
    /// before; it is refused and nothing changes on the peer.
    #[error("module {module} is running code that differs from its object file on the code path")]
    LoadedCodeDiffers {
        /// The module whose running code differs.
        module: Atom,
    },

    /// Form-patch path without an anchor: the request to instrument
    /// `module` went out but its reply never came back, so the peer may or
    /// may not be running the instrumented module. Nothing is rolled back,
    /// because reloading code blindly could replace code another party
    /// loaded meanwhile.
    #[error("instrumentation of module {module} has an unknown outcome: {source}")]
    InstrumentationUncertain {
        /// The module whose instrumentation outcome is unknown.
        module: Atom,
        /// Why the outcome is unknown.
        #[source]
        source: Box<CoverClientError>,
    },

    /// `code:get_coverage/2` (native path) rejected the module with
    /// `badarg` on the peer: the peer cannot currently report coverage for
    /// it. OTP raises `badarg` when the module is not loaded, was not
    /// loaded with coverage enabled, or does not provide the requested
    /// level; the reply carries only the module name, with no
    /// session provenance. Snapshot callers skip such modules.
    #[error("peer cannot report coverage for module {module} (code:get_coverage/2 raised badarg)")]
    NotCovered {
        /// The module whose coverage read the peer rejected.
        module: Atom,
    },

    /// The form-patch instrumentation path is unavailable for the requested
    /// mode or peer.
    #[error("form-patch path unavailable: {reason}")]
    FormPatchDeferred {
        /// Static description of why form-patch was needed but not available.
        reason: &'static str,
    },

    /// Received a `{badrpc, {'EXIT', {undef, _}}}` reply from
    /// `code:coverage_support/0`. Consistent with a peer predating OTP 27,
    /// though the reply shape alone cannot identify the cause or peer
    /// version. Callers should inspect the peer version or switch to
    /// [`CoverPath::FormPatch`].
    #[error(
        "code:coverage_support/0 is undefined on peer (OTP < 27?); \
         native path requires OTP 27+"
    )]
    CoverageSupportUndef,
}
