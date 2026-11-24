//! Error type for the async fprof tokio wrapper.
//!
//! Mirrors `erly-fprof-blocking::FprofClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and the `BlockingError` impl
//! with `From<DriveError<A::Error>>` required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_fprof::FprofError;
use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::fprof::blocking::FprofServerIdentity;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// FprofTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`FprofTokioClient`](crate::fprof::tokio::FprofTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum FprofTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`FprofTokioClient::connect`](crate::fprof::tokio::FprofTokioClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote `rpc:call/4` returned a `{badrpc, Reason}` envelope
    /// indicating a remote-side failure (system_limit on spawn, code_server
    /// crash, node going down mid-call, etc.).
    #[error("remote call returned {{badrpc, _}}: {call}: {reason:?}")]
    BadRpc {
        /// The call site name (e.g. "fprof:trace/1 start").
        call: &'static str,
        /// The badrpc reason term. Boxed so this variant stays small.
        reason: Box<Term>,
    },

    /// fprof returned a documented `{error, Reason}` contract value.
    ///
    /// `fprof:trace/1` and `fprof:profile/0,1` are specified to return
    /// `ok | {error, Reason} | {'EXIT', Pid, Reason}`. This variant
    /// covers the `{error, Reason}` leg: documented reasons such as
    /// `already_tracing`, `not_tracing`, `already_profiling`,
    /// `profiling_file`, `not_profiling`, `not_supported`, `empty_trace`,
    /// `unknown_request`, and file-open failures. These are the
    /// function's contract, not malformed replies, so they get their
    /// own variant rather than collapsing into
    /// [`UnexpectedReply`](Self::UnexpectedReply). The reason stays a
    /// [`Term`] because fprof's reason set is open. The `{'EXIT', Pid,
    /// Reason}` leg is surfaced as [`ServerDown`](Self::ServerDown); it
    /// is a plain return value from `fprof:just_call/2`, not an Erlang
    /// exception, so `rpc:call/4` does not wrap it in `{badrpc, _}`.
    #[error("fprof operation {call} failed: {reason:?}")]
    OperationFailed {
        /// The call site name (e.g. "fprof:trace/1 start").
        call: &'static str,
        /// The documented `{error, Reason}` reason term. Boxed so this
        /// variant stays the same size as the others.
        reason: Box<Term>,
    },

    /// The fprof server process was down when the call was made.
    ///
    /// `fprof:just_call/2` returns one of two `{'EXIT', _, _}` shapes,
    /// disambiguated by [`FprofServerIdentity`]:
    ///
    /// - `{'EXIT', fprof_server, noproc}` when the server is not
    ///   registered; OTP emits the atom literal `fprof_server`, not a
    ///   pid. Surfaces as [`FprofServerIdentity::NotRegistered`].
    /// - `{'EXIT', Pid, Reason}` when the server dies during the call.
    ///   Surfaces as [`FprofServerIdentity::Pid`].
    ///
    /// This is a plain return value from `fprof:just_call/2`, not an
    /// Erlang exception, so `rpc:call/4` passes it through unwrapped.
    /// Restart the fprof server before retrying.
    #[error("fprof server {server:?} is down: {reason:?}")]
    ServerDown {
        /// Identity of the unavailable server: either a concrete pid
        /// (server died mid-call) or [`FprofServerIdentity::NotRegistered`]
        /// (server was never registered; OTP emitted the atom literal
        /// `fprof_server` in slot 1 of the EXIT tuple).
        server: FprofServerIdentity,
        /// The reason for the server being unavailable (e.g. `noproc`,
        /// `killed`, `normal`). Boxed so this variant stays small.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape.
    ///
    /// Fired when a call expected to return `ok` returns something other
    /// than `ok` or the documented `{error, Reason}` contract leg.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote function whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// `erly-fprof::parse` could not decode the trace file.
    #[error("fprof decode failed: {0}")]
    Decode(#[source] FprofError),

    /// Caller passed an empty trace filename to `sample` or `trace_start`.
    #[error("invalid trace filename: {0}")]
    InvalidFilename(&'static str),

    /// Caller passed a `duration` of zero to `sample`.
    #[error("invalid window for sample: {0}")]
    InvalidWindow(&'static str),

    /// Spawn was not negotiated for this connection but an erpc call
    /// was attempted.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

    /// Round-trip exceeded the per-call timeout (window-aware for `sample`).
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
    ZeroCreation(crate::deps::erly_rpc::ZeroCreation),

    /// The async driver task exited unexpectedly while the call was in flight.
    #[error("async driver task ended unexpectedly during {call}")]
    DriverGone {
        /// The remote call we were waiting for.
        call: &'static str,
    },
}

// ---------------------------------------------------------------------------
// From<DriveError<E>> -- required by AsyncClient<A, FprofTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for FprofTokioClientError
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
            DriveError::SpawnNotNegotiated { label: _ } => {
                Self::SpawnNotNegotiated(SpawnNotNegotiated)
            }
        }
    }
}

impl From<SpawnNotNegotiated> for FprofTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        FprofTokioClientError::SpawnNotNegotiated(e)
    }
}

impl From<FprofError> for FprofTokioClientError {
    fn from(e: FprofError) -> Self {
        FprofTokioClientError::Decode(e)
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

    #[test]
    fn bad_rpc_displays_call_name_and_badrpc() {
        let err = FprofTokioClientError::BadRpc {
            call: "fprof:trace/1 start",
            reason: Box::new(Term::Atom(erly_symbols::Atom::known("nodedown"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("fprof:trace/1 start"), "{msg}");
        assert!(msg.contains("badrpc"), "{msg}");
    }

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = FprofTokioClientError::UnexpectedReply {
            call: "fprof:trace/1",
            term: Box::new(Term::Atom(erly_symbols::Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("fprof:trace/1"), "{msg}");
    }

    #[test]
    fn operation_failed_displays_call_and_reason() {
        let err = FprofTokioClientError::OperationFailed {
            call: "fprof:trace/1 start",
            reason: Box::new(Term::Atom(erly_symbols::Atom::known("already_tracing"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("fprof:trace/1 start"), "{msg}");
        assert!(msg.contains("already_tracing"), "{msg}");
    }

    #[test]
    fn invalid_window_displays_message() {
        let err = FprofTokioClientError::InvalidWindow("sample requires a non-zero window");
        let msg = err.to_string();
        assert!(msg.contains("non-zero"), "{msg}");
    }

    #[test]
    fn invalid_filename_displays_message() {
        let err = FprofTokioClientError::InvalidFilename("trace filename must not be empty");
        let msg = err.to_string();
        assert!(msg.contains("trace filename"), "{msg}");
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = FprofTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, FprofTokioClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = FprofTokioClientError::RpcTimeout {
            call: "fprof:trace/1",
        };
        assert!(err.to_string().contains("fprof:trace/1"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = FprofTokioClientError::NodeDown {
            call: "fprof:profile/0",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("fprof:profile/0"));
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

        let err = FprofTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: FprofTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, FprofTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        let err: FprofTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, FprofTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: FprofTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, FprofTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = FprofTokioClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
