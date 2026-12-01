//! Error type for the async trace tokio wrapper.
//!
//! Mirrors `erly_inspect::trace::blocking::TraceClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and the `BlockingError` impl
//! with `From<DriveError<A::Error>>` required by `AsyncClient`.

use std::error::Error as StdError;
use std::io;

use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::tracer_client::TracerError;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// TraceTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`TraceTokioClient`](crate::trace::tokio::TraceTokioClient) and
/// [`TraceTokioSession`](crate::trace::tokio::TraceTokioSession).
#[derive(Debug, thiserror::Error)]
pub enum TraceTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`TraceTokioClient::connect`](crate::trace::tokio::TraceTokioClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-session control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in
    /// this shape.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote function whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// Remote `dbg:tp` / `dbg:p` / `dbg:tracer` returned `{error, _}`.
    #[error("remote refused {call}: {reason:?}")]
    RemoteRefused {
        /// The remote function that refused.
        call: &'static str,
        /// The `Reason` term from the `{error, Reason}` reply.
        reason: Box<Term>,
    },

    /// A `{matched, Node, 0, Else}` 4-tuple appeared inside the
    /// `{ok, [...]}` reply from `dbg:tp` / `dbg:tpl` / `dbg:p`.
    #[error("trace pattern refused on {node:?} for {call}: {rpc_error:?}")]
    TracePatternRefused {
        /// The remote call (`dbg:tp`, `dbg:tpl`, or `dbg:p`).
        call: &'static str,
        /// The node on which the pattern application failed.
        node: Box<Term>,
        /// The error term from position 3 of the 4-tuple.
        rpc_error: Box<Term>,
    },

    /// Tracer-port TCP setup failed.
    #[error("could not connect to tracer port: {0}")]
    TracerListen(#[source] io::Error),

    /// Transport error on the trace stream.
    #[error("trace stream failed: {0}")]
    TraceStream(#[source] TracerError),

    /// Caller supplied a recipe we cannot serialise.
    #[error("invalid recipe: {0}")]
    InvalidRecipe(&'static str),

    /// Spawn was not negotiated for this connection but an erpc call
    /// was attempted.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

    /// Round-trip exceeded the per-call timeout.
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// The remote function whose reply we were waiting for.
        call: &'static str,
    },

    /// Dist channel closed before the reply arrived.
    #[error("dist channel went down before {call} completed ({reason:?})")]
    NodeDown {
        /// The remote function whose reply we were waiting for.
        call: &'static str,
        /// The dist-layer close reason captured by the drive loop.
        reason: ClosedReason,
    },

    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity.
    ///
    /// [`HandshakeIdentity`]: erly_dist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(#[source] ZeroCreation),

    /// The async driver task exited unexpectedly while the call was in flight.
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone {
        /// The remote call we were waiting for.
        call: &'static str,
    },
}

// ---------------------------------------------------------------------------
// From<DriveError<E>> -- required by AsyncClient<A, TraceTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for TraceTokioClientError
where
    E: StdError + Send + Sync + 'static,
{
    fn from(e: DriveError<E>) -> Self {
        match e {
            DriveError::Timeout { label, .. } => Self::RpcTimeout { call: label },
            DriveError::NodeDown { label, reason } => Self::NodeDown {
                call: label,
                reason,
            },
            DriveError::Adapter(e) => Self::Adapter(Box::new(e)),
            DriveError::DriverGone { label } => Self::DriverGone { call: label },
            DriveError::SpawnNotNegotiated { .. } => Self::SpawnNotNegotiated(SpawnNotNegotiated),
        }
    }
}

impl From<SpawnNotNegotiated> for TraceTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        TraceTokioClientError::SpawnNotNegotiated(e)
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

    /// A `HandshakeIdentity` with `creation == 0` must produce
    /// `TraceTokioClientError::ZeroCreation` via the same `.map_err` path
    /// used in `TraceTokioClient::connect`.
    #[test]
    fn zero_creation_identity_maps_to_zero_creation_error() {
        use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
        use crate::deps::erly_rpc::LocalCaller;
        use erly_symbols::NodeName;

        let local = HandshakeIdentity::new(
            NodeName::parse("erly@127.0.0.1").unwrap(),
            0,
            HandshakeRole::Initiator,
            DFlags::default(),
        );
        let result = LocalCaller::try_from(&local).map_err(TraceTokioClientError::ZeroCreation);
        assert!(
            matches!(result, Err(TraceTokioClientError::ZeroCreation(_))),
            "expected ZeroCreation error, got {result:?}"
        );
    }

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = TraceTokioClientError::UnexpectedReply {
            call: "dbg:tracer",
            term: Box::new(Term::Atom(erly_symbols::Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("dbg:tracer"), "{msg}");
    }

    #[test]
    fn badrpc_displays_call_name() {
        let err = TraceTokioClientError::BadRpc {
            call: "dbg:tracer",
            reason: Box::new(Term::Atom(erly_symbols::Atom::known("nodedown"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("dbg:tracer"), "{msg}");
        assert!(msg.contains("badrpc"), "{msg}");
    }

    #[test]
    fn remote_refused_displays_call_name() {
        let err = TraceTokioClientError::RemoteRefused {
            call: "dbg:tracer",
            reason: Box::new(Term::Atom(erly_symbols::Atom::known("already_started"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("dbg:tracer"), "{msg}");
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = TraceTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, TraceTokioClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn drive_spawn_not_negotiated_preserves_error_kind() {
        let drive_error = DriveError::<MockAsyncError>::SpawnNotNegotiated {
            label: "dbg:trace_port",
        };

        let error = TraceTokioClientError::from(drive_error);

        assert!(matches!(
            error,
            TraceTokioClientError::SpawnNotNegotiated(_)
        ));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = TraceTokioClientError::RpcTimeout { call: "dbg:tp" };
        assert!(err.to_string().contains("dbg:tp"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = TraceTokioClientError::NodeDown {
            call: "dbg:p",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("dbg:p"));
    }

    #[test]
    fn adapter_error_wraps_box() {
        #[derive(Debug)]
        struct MockErr;
        impl std::fmt::Display for MockErr {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "mock adapter err")
            }
        }
        impl std::error::Error for MockErr {}

        let err = TraceTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: TraceTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, TraceTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        let err: TraceTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, TraceTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = TraceTokioClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
