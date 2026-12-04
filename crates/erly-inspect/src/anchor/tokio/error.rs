//! Error type for `erly_inspect::anchor::tokio`.
//!
//! Mirrors `erly_inspect::anchor::AnchorError` structurally, replacing the blocking
//! adapter error bound with the boxed `dyn Error + Send + Sync` approach used
//! by all tokio-tier capability crates (the adapter sends errors via the
//! `DriveError` pathway in `AsyncClient`, not through a generic parameter).
//!
//! Tokio-only variants added:
//! - `RpcTimeout` (local deadline: the `AsyncClient` drive timeout).
//! - `NodeDown` (dist channel closed before the reply arrived; async path).
//! - `DriverGone` (async driver task exited unexpectedly).
//!
//! `OrphanedInstall` is re-used from `erly_inspect::anchor` directly via re-export.

use std::error::Error as StdError;

use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use erly_etf::Term;

// Re-export so callers see the full anchor error vocabulary from one crate.
pub use crate::anchor::{ActionCountOverflow, AnchorError, CompanionError, OrphanState};
pub use crate::deps::erly_rpc::Status;
pub use erly_etf::TermDescription;

// ---------------------------------------------------------------------------
// AnchorTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`AsyncAnchorClient`](crate::anchor::tokio::AsyncAnchorClient).
///
/// Structurally mirrors [`crate::anchor::AnchorError`] with three tokio-specific
/// additions: [`RpcTimeout`](Self::RpcTimeout),
/// [`NodeDown`](Self::NodeDown), and [`DriverGone`](Self::DriverGone).
///
/// The `OrphanedInstall` / `OrphanState` semantics match the blocking
/// sibling: if the peer spawns the anchor process but the reply is lost, the
/// error carries what the Rust side last knew about the peer-side state.
#[derive(Debug, thiserror::Error)]
pub enum AnchorTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`AsyncAnchorClient::connect`](crate::anchor::tokio::AsyncAnchorClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// Companion library is missing, mismatched, or returned its own error.
    #[error("companion error: {0}")]
    Companion(#[source] CompanionError),

    /// The remote `rex` process returned `{badrpc, Reason}`.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in
    /// this shape (`rpc.erl::execute_call/3` lines 306-323 and
    /// `rpcify_exception/1` lines 540-563). Detected before any
    /// success-shape matching so that a `{badrpc, _}` envelope surfaces as
    /// `BadRpc` rather than being fabricated into a success or swallowed as
    /// `UnexpectedReply`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// Reply term did not match any expected shape.
    #[error("unexpected reply to {context}: {term:?}")]
    UnexpectedReply {
        /// The companion function whose reply was malformed.
        context: &'static str,
        /// Description of the reply term as received.
        term: TermDescription,
    },

    /// The `install_anchor` reply was lost mid-flight (the channel closed
    /// or the deadline expired). Whether the peer accepted the request and
    /// spawned the anchor process is not established from the Rust side;
    /// if it did, the peer-side process monitors the distribution channel
    /// and runs the registered actions when the channel goes down.
    /// [`OrphanState`] records what was actually observed.
    #[error(
        "install reply lost; peer-side anchor state unknown to this client; \
         orphan state: {last_known_state:?}"
    )]
    OrphanedInstall {
        /// What the Rust side last knew about the orphaned peer-side anchor.
        last_known_state: OrphanState,
    },

    /// The registered action count exceeds `i32::MAX`, the bound the
    /// local encoder converts through for the second arg of
    /// `cleanup_anchor/2`. The peer accepts any nonnegative integer;
    /// the bound is local to the Rust encoder, not a peer wire-width
    /// limit.
    #[error(transparent)]
    ActionCountOverflow(#[from] ActionCountOverflow),

    /// `cleanup_now` was called with a timeout shorter than the companion's
    /// reply window for the registered action count.
    ///
    /// Use [`crate::anchor::min_cleanup_timeout`] to compute the minimum sensible
    /// timeout.
    #[error(
        "cleanup_now timeout {provided:?} is shorter than the minimum {minimum:?} for \
         {action_count} actions"
    )]
    CleanupTimeoutTooShort {
        /// Number of cleanup actions registered at the time of the call.
        action_count: usize,
        /// Timeout the caller supplied.
        provided: std::time::Duration,
        /// Minimum timeout the caller should have supplied.
        minimum: std::time::Duration,
    },

    /// Spawn was not negotiated for this connection but an erpc call was
    /// attempted.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

    /// Round-trip exceeded the per-call timeout.
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// The companion function whose reply we were waiting for.
        call: &'static str,
    },

    /// Dist channel closed before the reply arrived.
    ///
    /// In the async tier, adapter send errors drain all pending wakers with
    /// `Status::Unknown` before the driver exits, so transport-level errors
    /// surface here rather than as `Adapter` (unlike the blocking sibling,
    /// which surfaces them as `Adapter`).
    ///
    /// `status` carries the [`erly_dist::rpc::Status`] at the point the channel
    /// closed: `Status::Pending` means the call was cancelled mid-flight;
    /// `Status::Unknown` means the channel closed before the reply state
    /// was recorded. Callers can distinguish the two for recovery logic.
    ///
    /// Boxed to prevent the `Status::Ready(Term)` payload from inflating
    /// the overall enum size; in practice only `Pending` and `Unknown`
    /// appear here (a `Ready` status would have been consumed as a
    /// successful reply and not surfaced as an error).
    #[error(
        "dist channel went down before {call} completed (rpc status: {status:?}, reason: {reason:?})"
    )]
    NodeDown {
        /// The companion function whose reply we were waiting for.
        call: &'static str,
        /// The `erly_dist::rpc::Status` at the point the channel was observed
        /// closed. Boxed to keep the variant size even.
        status: Box<Status>,
        /// The dist-layer close reason captured by the drive loop.
        reason: ClosedReason,
    },

    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity.
    ///
    /// [`HandshakeIdentity`]: erly_dist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(crate::deps::erly_rpc::ZeroCreation),

    /// The async driver task exited unexpectedly while the call was in flight.
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone {
        /// The companion function we were waiting for.
        call: &'static str,
    },
}

// ---------------------------------------------------------------------------
// From<DriveError<E>> -- required by AsyncClient<A, AnchorTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for AnchorTokioClientError
where
    E: StdError + Send + Sync + 'static,
{
    fn from(e: DriveError<E>) -> Self {
        match e {
            DriveError::Timeout { label, .. } => Self::RpcTimeout { call: label },
            // Transport-level nodedown: the async driver drained all pending
            // wakers with Status::Unknown before the driver exited, so the
            // rpc::Status at the point of closure is Unknown.
            DriveError::NodeDown { label, reason } => Self::NodeDown {
                call: label,
                status: Box::new(Status::Unknown),
                reason,
            },
            DriveError::Adapter(e) => Self::Adapter(Box::new(e)),
            DriveError::DriverGone { label } => Self::DriverGone { call: label },
            DriveError::SpawnNotNegotiated { label: _ } => {
                Self::SpawnNotNegotiated(SpawnNotNegotiated)
            }
        }
    }
}

impl From<SpawnNotNegotiated> for AnchorTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        AnchorTokioClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// Mapping from blocking AnchorError -> AnchorTokioClientError
// ---------------------------------------------------------------------------

/// Convert a blocking [`AnchorError<E>`] (from shared codec helpers) into an
/// [`AnchorTokioClientError`].
///
/// Used inside the async client methods which call blocking codec/decoding
/// helpers and need to project their errors into the tokio error space.
///
/// `AnchorError::Rpc(_)`, `AnchorError::Timeout`, and `AnchorError::Adapter(_)`
/// are not produced by the shared decoders (`erly_inspect::anchor::_decoding::*`), which
/// are pure term parsers; those variants only arise in the blocking
/// `Anchor`'s `drive_pending` (see `erly_inspect::anchor::anchor::drive_pending`). The
/// tokio client never calls `drive_pending`; it uses
/// `AsyncClient::run_rpc_with_timeout` and the [`DriveError`] -> tokio-error
/// path, so those arms are unreachable here. They are folded into the
/// catch-all `unreachable!` rather than enumerated to keep the match focused
/// on what the decoders actually emit.
pub(crate) fn from_blocking<E>(e: AnchorError<E>) -> AnchorTokioClientError
where
    E: StdError + Send + Sync + 'static,
{
    match e {
        AnchorError::Companion(c) => AnchorTokioClientError::Companion(c),
        AnchorError::BadRpc { call, reason } => AnchorTokioClientError::BadRpc { call, reason },
        AnchorError::SpawnNotNegotiated(e) => AnchorTokioClientError::SpawnNotNegotiated(e),
        AnchorError::UnexpectedReply { context, term } => {
            AnchorTokioClientError::UnexpectedReply { context, term }
        }
        AnchorError::OrphanedInstall { last_known_state } => {
            AnchorTokioClientError::OrphanedInstall { last_known_state }
        }
        AnchorError::ActionCountOverflow(e) => AnchorTokioClientError::ActionCountOverflow(e),
        AnchorError::CleanupTimeoutTooShort {
            action_count,
            provided,
            minimum,
        } => AnchorTokioClientError::CleanupTimeoutTooShort {
            action_count,
            provided,
            minimum,
        },
        // The decoders in `crate::anchor::_decoding::*` are pure term parsers and
        // never produce these variants; they only arise in blocking-only
        // drive paths the tokio client does not exercise. If one ever reaches
        // here, the shared decoder's contract has changed and the projection
        // needs to be revisited.
        AnchorError::Rpc(_) | AnchorError::Timeout { .. } | AnchorError::Adapter(_) => {
            unreachable!(
                "blocking-only AnchorError variant surfaced from a shared \
                 decoder; tokio client never calls drive_pending"
            )
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::erly_rpc_tokio::ClosedReason;
    use dreamvm_test_support::otp_harness::mock_async::MockAsyncError;
    use erly_etf::Term;
    use erly_symbols::Atom;

    #[test]
    fn unexpected_reply_displays_context() {
        let err = AnchorTokioClientError::UnexpectedReply {
            context: "erly_companion:ping_anchor",
            term: erly_etf::describe_term(&Term::Atom(Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("erly_companion:ping_anchor"), "{msg}");
    }

    #[test]
    fn badrpc_displays_call_and_reason() {
        let err = AnchorTokioClientError::BadRpc {
            call: "erly_companion:install_anchor",
            reason: Box::new(Term::Atom(Atom::known("undef"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("erly_companion:install_anchor"), "{msg}");
    }

    #[test]
    fn rpc_timeout_displays_call() {
        let err = AnchorTokioClientError::RpcTimeout {
            call: "erly_companion:cleanup_anchor",
        };
        assert!(err.to_string().contains("erly_companion:cleanup_anchor"));
    }

    #[test]
    fn node_down_displays_call() {
        let err = AnchorTokioClientError::NodeDown {
            call: "erly_companion:ping_anchor",
            status: Box::new(Status::Unknown),
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("erly_companion:ping_anchor"));
    }

    #[test]
    fn node_down_displays_status() {
        let err = AnchorTokioClientError::NodeDown {
            call: "erly_companion:ping_anchor",
            status: Box::new(Status::Pending),
            reason: ClosedReason::ConnectionClosed,
        };
        let msg = err.to_string();
        assert!(msg.contains("Pending"), "{msg}");
    }

    #[test]
    fn driver_gone_displays_call() {
        let err = AnchorTokioClientError::DriverGone {
            call: "erly_companion:dismiss_anchor",
        };
        assert!(err.to_string().contains("erly_companion:dismiss_anchor"));
    }

    #[test]
    fn cleanup_timeout_too_short_displays() {
        let err = AnchorTokioClientError::CleanupTimeoutTooShort {
            action_count: 3,
            provided: std::time::Duration::from_secs(1),
            minimum: std::time::Duration::from_secs(16),
        };
        let msg = err.to_string();
        assert!(msg.contains("cleanup_now"), "{msg}");
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        let err: AnchorTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: std::time::Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, AnchorTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down_unknown() {
        let err: AnchorTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        // status is Box<Status>, so we dereference inside the pattern
        assert!(
            matches!(
                err,
                AnchorTokioClientError::NodeDown { ref status, .. } if **status == Status::Unknown
            ),
            "expected NodeDown(Unknown), got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_adapter_wraps_box() {
        let err: AnchorTokioClientError =
            DriveError::<MockAsyncError>::Adapter(MockAsyncError("test")).into();
        assert!(matches!(err, AnchorTokioClientError::Adapter(_)));
    }

    #[test]
    fn from_drive_error_driver_gone() {
        let err: AnchorTokioClientError =
            DriveError::<MockAsyncError>::DriverGone { label: "test" }.into();
        assert!(matches!(err, AnchorTokioClientError::DriverGone { .. }));
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: AnchorTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, AnchorTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn action_count_overflow_from_impl() {
        let inner = ActionCountOverflow {
            action_count: usize::MAX,
        };
        let err = AnchorTokioClientError::from(inner);
        assert!(matches!(
            err,
            AnchorTokioClientError::ActionCountOverflow(_)
        ));
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = AnchorTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, AnchorTokioClientError::SpawnNotNegotiated(_)));
    }
}
