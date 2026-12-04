//! Error types for `erly_inspect::anchor`.
//!
//! [`TermDescription`] is re-exported from `erly-etf` so callers
//! pattern-matching [`AnchorError::UnexpectedReply`] can name the type
//! without adding `erly-etf` as a direct dependency.

use crate::deps::erly_rpc::SpawnNotNegotiated;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// ActionFailure
// ---------------------------------------------------------------------------

/// One action that failed during a synchronous `cleanup_now` call.
///
/// The anchor process runs all actions regardless of individual failures
/// ("skip on failure, no short-circuit"). Each action that raises an
/// exception or times out produces one `ActionFailure` entry in
/// [`CompanionError::CleanupFailed`].
#[derive(Debug, Clone)]
pub struct ActionFailure {
    /// The action term as returned by the peer. The peer echoes the
    /// original action term so the caller can correlate with the
    /// registered action list.
    pub action: Term,
    /// The error reason the peer reported for this action.
    pub reason: Term,
}

pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// ActionCountOverflow
// ---------------------------------------------------------------------------

/// The registered action count exceeds `i32::MAX`, the bound this
/// crate's encoder converts through for the second arg of
/// `cleanup_anchor/2` (see [`crate::anchor::args_cleanup_anchor`],
/// which emits the count as a 32-bit ETF integer). The peer's
/// admission guard is broader: the companion accepts any
/// nonnegative integer (`is_integer(ActionCount), ActionCount >= 0`,
/// `erly_companion.erl`), so this bound is local to the Rust
/// encoder, not a peer wire-width limit. A silent truncation here
/// would either underflow or wrap to a tiny value, collapsing
/// the scaled reply timeout for what would actually be a huge
/// cleanup list.
///
/// In practice this is unreachable (registered action counts are
/// small), but the guard is documentation: the encoded count is a
/// 32-bit integer, not a `usize`. Returned by
/// [`crate::anchor::args_cleanup_anchor`] when its `action_count`
/// does not fit `i32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("action_count {action_count} exceeds i32::MAX")]
pub struct ActionCountOverflow {
    /// The `usize` value that did not fit in `i32`.
    pub action_count: usize,
}

// ---------------------------------------------------------------------------
// AnchorError
// ---------------------------------------------------------------------------

/// Errors returned by [`Anchor`](crate::anchor::Anchor) methods.
///
/// Generic over the adapter's error type `E` so the error chain is
/// typed end-to-end and callers can downcast to `E` when needed.
#[derive(Debug, thiserror::Error)]
pub enum AnchorError<E: std::error::Error + 'static> {
    /// Companion library is missing, mismatched, or returned its own
    /// error.
    #[error("companion error: {0}")]
    Companion(#[source] CompanionError),

    /// The remote `rex` process returned `{badrpc, Reason}`
    /// (`nodedown`, `undef` for an unloaded companion, `system_limit`
    /// on spawn, or a caught exception). Carries the call label and
    /// the raw reason term verbatim so callers can downcast for
    /// programmatic recovery.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in
    /// this shape (`rpc.erl::execute_call/3` lines 306-323 and
    /// `rpcify_exception/1` lines 540-563). Detected ahead of any
    /// success-shape matching by every `decode_*` reply function so that
    /// a `{badrpc, _}` envelope surfaces as `BadRpc` rather than being
    /// fabricated into a success or swallowed as `UnexpectedReply`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope (e.g.
        /// `erly_companion:install_anchor`).
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this
        /// variant stays the same size as the others.
        reason: Box<Term>,
    },

    /// `erly-dist` RPC did not complete cleanly (badrpc or node-not-connected).
    /// Carries the final [`erly_dist::rpc::Status`] at the point the RPC was
    /// abandoned. `Status::Unknown` means the dist channel closed before
    /// the reply arrived.
    ///
    /// A timeout is represented by [`AnchorError::Timeout`] (with the
    /// call label attached), not by this variant.
    #[error("rpc did not complete: {0:?}")]
    Rpc(crate::deps::erly_rpc::Status),

    /// The caller-side deadline expired before the companion replied.
    ///
    /// The RPC was cancelled before this error is returned; `Rpc::cancel`
    /// removes the pending entry and its alias-index entry, so a
    /// subsequent `poll` on the same id returns `Status::Unknown` (not
    /// `Status::Pending`). Callers distinguish "still waiting" from
    /// "gave up waiting" by matching this variant.
    #[error("rpc timed out waiting for reply to {call}")]
    Timeout {
        /// The companion function whose reply did not arrive in time
        /// (e.g. `erly_companion:ping_anchor`).
        call: &'static str,
    },

    /// Adapter-level transport failure surfaced verbatim.
    #[error("adapter transport failed: {0}")]
    Adapter(#[source] E),

    /// Spawn was not negotiated for this connection but the RPC layer
    /// needed it while building the install / update / ping / cleanup
    /// request. Standard `rex` RPC calls do not require spawn and do not
    /// trigger this.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

    /// Reply term did not match any expected shape. Carries the
    /// companion function whose reply was malformed and a description
    /// of the term that arrived.
    #[error("unexpected reply to {context}: {term:?}")]
    UnexpectedReply {
        /// The companion function whose reply was malformed (e.g.
        /// `erly_companion:install_anchor`).
        context: &'static str,
        /// Description of the reply term as received. Uses
        /// [`TermDescription`] from `erly-etf` so the type is
        /// canonical -- no local redefinition.
        term: TermDescription,
    },

    /// The `install_anchor` reply was lost mid-flight (the connection
    /// closed, the deadline expired, or the adapter failed locally).
    /// Whether the peer accepted the request and spawned the anchor
    /// process is not established from the Rust side; if it did, the
    /// peer-side process monitors the distribution channel and runs the
    /// registered actions when the channel goes down. [`OrphanState`]
    /// records what was actually observed.
    #[error(
        "install reply lost; peer-side anchor state unknown to this client; \
         orphan state: {last_known_state:?}"
    )]
    OrphanedInstall {
        /// What the Rust side knows about the peer-side process state.
        last_known_state: OrphanState,
    },

    /// The registered action count overflows `i32`, the 32-bit integer
    /// the local encoder emits on the wire. The peer's own admission
    /// guard is broader (any nonnegative integer), so this bound is
    /// local to the Rust encoder, not a peer wire-width limit. See
    /// [`ActionCountOverflow`].
    #[error(transparent)]
    ActionCountOverflow(#[from] ActionCountOverflow),

    /// `cleanup_now` was called with a timeout shorter than the
    /// companion's reply window for the registered action count.
    ///
    /// The companion's `reply_timeout_for(ActionCount)` is
    /// `ActionCount * 5_000 ms + 1_000 ms` (per-action cap +
    /// dispatch margin); a caller-side timeout shorter than this
    /// guarantees the caller times out before the companion can
    /// surface [`CompanionError::CleanupTimeoutStillRunning`].
    ///
    /// Use [`crate::anchor::min_cleanup_timeout`] to compute the minimum
    /// sensible timeout for a given action count.
    #[error(
        "cleanup_now timeout {provided:?} is shorter than the minimum {minimum:?} for \
         {action_count} actions"
    )]
    CleanupTimeoutTooShort {
        /// Number of cleanup actions registered at the time of the call.
        action_count: usize,
        /// Timeout the caller supplied.
        provided: std::time::Duration,
        /// Minimum timeout the caller should have supplied
        /// (`min_cleanup_timeout(action_count)`).
        minimum: std::time::Duration,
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

/// What the Rust side observed when the `install_anchor` reply was lost
/// mid-flight. Neither state establishes that the peer accepted the
/// request and spawned the anchor process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrphanState {
    /// The underlying connection was observed to drop before the reply
    /// arrived. Whether the peer spawned the anchor process is not
    /// established from the Rust side; if it did, the spawned process
    /// observed the same disconnect, and its registered actions have run
    /// (or are running).
    DisconnectFired,

    /// The reply receive timed out with no signal from the connection (or
    /// the adapter failed locally during the install drive). The peer-side
    /// anchor may or may not have been spawned; if it was, it is still
    /// alive and monitoring `LocalNode`, and it will run cleanup whenever
    /// the connection eventually drops.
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
    /// `erly-beam` matrix.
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

    /// `code:load_binary(erly_companion, _, <bytes>)` over rpc returned
    /// an error. Carries the peer's error term.
    #[error("companion load failed: {reason:?}")]
    CompanionLoadFailed {
        /// The error reason the peer returned from `code:load_binary/3`.
        reason: Term,
    },

    /// The peer already has an `erly_companion` loaded whose version is
    /// below the minimum this build accepts
    /// ([`MIN_COMPANION_VERSION`](crate::anchor::MIN_COMPANION_VERSION)).
    /// A peer version at or above the minimum is accepted unchanged;
    /// this error fires only when the reported version is too old. The
    /// existing module is left untouched: install probes the version
    /// before loading and aborts on a too-old peer rather than
    /// overwriting a working companion.
    #[error("companion version mismatch: peer has vsn {peer_vsn}, we need {our_vsn}")]
    CompanionVsnMismatch {
        /// The version number reported by the already-loaded companion.
        peer_vsn: u32,
        /// The version this build expects (`COMPANION_PROTOCOL_VSN`).
        our_vsn: u32,
    },

    /// The peer attempted to load the companion module but the module
    /// is not present afterwards: either the load failed silently or a
    /// concurrent code-purge raced it. Distinct from
    /// [`CompanionError::CompanionVsnMismatch`], which fires only when
    /// the peer reports a concrete version that differs from ours.
    ///
    /// Surfaces from the post-load re-probe arm of `Anchor::install`:
    /// the initial `erly_companion:version/0` probe returned
    /// `{badrpc, {'EXIT', {undef, _}}}` (module not loaded), the
    /// bundled `.beam` was sent via `code:load_binary/3` and the load
    /// reply reported `{module, erly_companion}`, but the follow-up
    /// version probe still returned the `undef` shape. No concrete
    /// `peer_vsn` is fabricated; the condition is "no version
    /// reported", not "wrong version reported."
    #[error("companion not loaded after load attempt; we need vsn {our_vsn}")]
    CompanionNotLoaded {
        /// The version this build expects (`COMPANION_PROTOCOL_VSN`).
        our_vsn: u32,
    },

    /// A `CleanupAction` shape passed the Rust-side type check but
    /// failed the companion's validation (`{error, {bad_action, Action}}`).
    /// The offending action term is preserved verbatim so callers can
    /// correlate it against their registered action list.
    #[error("companion rejected action: {reason} (offending: {offending_action:?})")]
    InvalidAction {
        /// Human-readable description of why the action was rejected.
        reason: &'static str,
        /// The offending action term from `{bad_action, Action}` --
        /// the second element of the 2-tuple the companion returned.
        /// Boxed to keep the variant the same size as its siblings.
        offending_action: Box<Term>,
    },

    /// Companion returned `{error, Reason}` with a reason term we
    /// forward verbatim. Covers `noproc`, `badarg`, and any
    /// other peer-side error not modelled by a more specific variant.
    #[error("peer-side companion error: {reason:?}")]
    PeerError {
        /// The `Reason` term from the `{error, Reason}` reply.
        reason: Term,
    },

    /// The peer's cleanup reply did not arrive within the budgeted window,
    /// but the cleanup may still be running on the peer.
    ///
    /// The companion's receive window for the cleanup reply expired
    /// before the anchor process sent its reply. The anchor process
    /// continues executing actions after the timeout fires; it completes
    /// and exits normally once all actions have run or hit their
    /// per-action cap.
    ///
    /// **Recovery**: this error is terminal for the result, not a retry
    /// prompt. The cleanup is one-shot on the peer: the anchor runs the
    /// remaining actions after the timeout fires and exits when done, so
    /// a second `cleanup_anchor` RPC (which carries a fresh reference)
    /// addresses a dead process and surfaces `noproc` rather than the
    /// original result. To observe liveness, save
    /// [`Anchor::anchor_pid`](crate::anchor::Anchor::anchor_pid) before
    /// calling `cleanup_now` and later send `ping_anchor/1` for that pid
    /// over a usable connection: `pong` means the cleanup is still
    /// running; `noproc` means the anchor exited, so its actions ran to
    /// completion or hit their per-action cap.
    #[error("cleanup reply timeout: peer may still be running actions (elapsed: {elapsed:?})")]
    CleanupTimeoutStillRunning {
        /// Approximate elapsed time at the point the timeout fired.
        elapsed: std::time::Duration,
    },

    /// The peer's cleanup reply arrived and reported that one or more
    /// actions failed.
    ///
    /// All registered actions were attempted ("skip on failure, no
    /// short-circuit"); each failure is reported as an [`ActionFailure`]
    /// pair. The anchor process has exited.
    ///
    /// **Recovery**: escalate. The cleanup will not succeed on a retry
    /// without intervention (e.g. the resource does not exist or the
    /// action target is misconfigured).
    #[error("cleanup completed with {count} action failure(s)", count = failures.len())]
    CleanupFailed {
        /// Each action that raised an exception or timed out on the peer.
        failures: Vec<ActionFailure>,
    },
}
