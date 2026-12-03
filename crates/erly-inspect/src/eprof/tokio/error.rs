//! Error type for the async eprof tokio wrapper.
//!
//! Mirrors `erly-eprof-blocking::EprofClientError`, replacing
//! `DistBlockingError` with `DistTokioError` and the `BlockingError` impl
//! with `From<DriveError<A::Error>>` required by `AsyncClient`.

use std::error::Error as StdError;

use crate::deps::erly_eprof::EprofError;
use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::deps::erly_rpc_tokio::{ClosedReason, DriveError};
use crate::file::FileError;
use erly_etf::Term;
use erly_symbols::Pid;

// ---------------------------------------------------------------------------
// EprofTokioClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`EprofTokioClient`](crate::eprof::tokio::EprofTokioClient).
#[derive(Debug, thiserror::Error)]
pub enum EprofTokioClientError {
    /// Connect / dist-handshake failure during
    /// [`EprofTokioClient::connect`](crate::eprof::tokio::EprofTokioClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] crate::deps::erly_erldist_tokio::DistTokioError),

    /// Mid-call control-plane error from the underlying [`AsyncAdapter`].
    ///
    /// [`AsyncAdapter`]: erly_dist::AsyncAdapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes, nodedown, and timeout
    /// failures in this shape (`rpc.erl:306-323`, `rpc.erl:540-563`).
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape.
    ///
    /// Fired when a call returns a shape that does not match the
    /// documented OTP return value. The offending term is boxed so
    /// the error variant stays small for the typical case where
    /// `Term` is large.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote function whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// `eprof:analyze/*` output could not be decoded by `erly-eprof`.
    ///
    /// The text was retrieved but did not match the expected eprof
    /// analysis format.
    #[error("decode failed for {call}: {source}")]
    Decode {
        /// The remote function whose reply could not be decoded.
        call: &'static str,
        /// The upstream decode error from `erly-eprof`.
        #[source]
        source: EprofError,
    },

    /// The `file:read_file/1` call returned an error or unexpected shape.
    ///
    /// `eprof:analyze/2` was called but the resulting temp file could not
    /// be read. Wraps [`crate::file::FileError`] directly so callers can
    /// match on typed POSIX variants (`FileError::Posix { reason, .. }`),
    /// size-cap violations, or unexpected reply shapes without string
    /// comparison.
    #[error("file read failed: {0}")]
    FileRead(#[source] FileError),

    /// The `file:read_file/1` reply was `{ok, Binary}` but the binary
    /// is not valid UTF-8.
    ///
    /// eprof opens the report file with an explicit `{encoding, utf8}`
    /// option (`eprof.erl` `logfile` handler) and formats the analysis
    /// into it, so the bytes should be UTF-8. This client-side check
    /// remains an independent validation of what `file:read_file/1`
    /// returned; if it is not valid UTF-8, the log content is unusable.
    #[error("eprof log is not valid UTF-8")]
    FileReadUtf8,

    /// `eprof:analyze/2` returned `nothing_to_analyze`.
    ///
    /// Profiling ran successfully but no call-time data was collected.
    /// Possible causes: `start_profiling` was called with an empty
    /// rootset that matched no running processes, or no traced
    /// function was called during the measurement window.
    #[error("nothing_to_analyze: profiling window produced no data")]
    NothingToAnalyze,

    /// `eprof:start_profiling/2` returned `{error, already_profiling}`.
    ///
    /// The eprof gen_server is already running a profiling session.
    /// OTP `eprof.erl:424-425`: `handle_call({profile_start, ...},
    /// _From, #state{ profiling = true } = S)` returns this.
    ///
    /// Fine-grained callers can retry after calling `stop_profiling`.
    #[error("eprof:start_profiling/2 rejected: already profiling")]
    AlreadyProfiling,

    /// `eprof:start_profiling/2` returned
    /// `{error, {set_process_trace_failed, FailedPid}}`.
    ///
    /// `erlang:trace/3` could not be set on `failed_pid` during the
    /// rootset trace-setup sweep. OTP `eprof.erl:449-451, 470-474`:
    /// `set_process_trace/3` returns `{false, FailedPid}` when a pid
    /// in the rootset exits between the start call and the trace-set.
    ///
    /// The failed pid is preserved so callers can decide whether to
    /// retry with an updated rootset or abort.
    #[error("eprof:start_profiling/2 failed: could not set trace on {failed_pid:?}")]
    SetProcessTraceFailed {
        /// The pid that `erlang:trace/3` could not be applied to.
        failed_pid: Pid,
    },

    /// Caller passed a `duration` of zero to `sample`; the BIF would
    /// accept it but the profiling window would capture nothing useful.
    /// Validated client-side to save a round-trip.
    #[error("invalid window for sample: {0}")]
    InvalidWindow(&'static str),

    /// Caller passed an [`EprofPattern`](crate::eprof::blocking::EprofPattern)
    /// OTP's `trace_pattern` rejects: a specified component after a
    /// wildcard. Validated client-side before any RPC; the static reason
    /// names the violated prefix rule.
    #[error("invalid trace pattern: {0}")]
    InvalidPattern(&'static str),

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
    ///
    /// Note: in the async tier, adapter send errors drain all pending wakers
    /// with `Status::Unknown` before the driver exits, so transport-level
    /// errors surface as `NodeDown` rather than `Adapter` (unlike the blocking
    /// sibling, which surfaces them as `Adapter`).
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
// From<DriveError<E>> -- required by AsyncClient<A, EprofTokioClientError>
// ---------------------------------------------------------------------------

impl<E> From<DriveError<E>> for EprofTokioClientError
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

impl From<SpawnNotNegotiated> for EprofTokioClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        EprofTokioClientError::SpawnNotNegotiated(e)
    }
}

impl From<FileError> for EprofTokioClientError {
    fn from(e: FileError) -> Self {
        EprofTokioClientError::FileRead(e)
    }
}

impl From<EprofError> for EprofTokioClientError {
    fn from(e: EprofError) -> Self {
        EprofTokioClientError::Decode {
            call: "eprof:analyze/2",
            source: e,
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
    fn unexpected_reply_displays_call_name() {
        let err = EprofTokioClientError::UnexpectedReply {
            call: "eprof:start_profiling/2",
            term: Box::new(Term::Atom(Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("eprof:start_profiling/2"), "{msg}");
    }

    #[test]
    fn decode_wraps_upstream_source() {
        let source = EprofError::Malformed {
            line: 1,
            detail: "test".to_string(),
        };
        let err = EprofTokioClientError::Decode {
            call: "eprof:analyze/2",
            source,
        };
        let msg = err.to_string();
        assert!(msg.contains("eprof:analyze/2"), "{msg}");
    }

    #[test]
    fn invalid_window_displays_message() {
        let err = EprofTokioClientError::InvalidWindow("sample requires a non-zero window");
        let msg = err.to_string();
        assert!(msg.contains("non-zero"), "{msg}");
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = EprofTokioClientError::RpcTimeout {
            call: "eprof:analyze/2",
        };
        assert!(err.to_string().contains("eprof:analyze/2"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = EprofTokioClientError::NodeDown {
            call: "eprof:stop_profiling/0",
            reason: ClosedReason::ConnectionClosed,
        };
        assert!(err.to_string().contains("eprof:stop_profiling/0"));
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

        let err = EprofTokioClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }

    #[test]
    fn connect_error_displays_source_message() {
        use crate::deps::erly_erldist_tokio::DistTokioError;
        let err = EprofTokioClientError::Connect(DistTokioError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }

    #[test]
    fn nothing_to_analyze_displays() {
        let err = EprofTokioClientError::NothingToAnalyze;
        assert!(err.to_string().contains("nothing_to_analyze"));
    }

    #[test]
    fn file_read_wraps_file_error() {
        use crate::file::{FileError, PosixError};
        let err = EprofTokioClientError::FileRead(FileError::Posix {
            call: "file:read_file/1",
            reason: PosixError::Enoent,
        });
        let msg = err.to_string();
        assert!(msg.contains("file read failed"), "{msg}");
        assert!(msg.contains("enoent"), "{msg}");
    }

    #[test]
    fn file_read_utf8_displays() {
        let err = EprofTokioClientError::FileReadUtf8;
        assert!(err.to_string().contains("UTF-8"), "{}", err);
    }

    #[test]
    fn from_file_error_becomes_file_read() {
        use crate::file::{FileError, PosixError};
        let fe = FileError::Posix {
            call: "file:read_file/1",
            reason: PosixError::Eacces,
        };
        let err = EprofTokioClientError::from(fe);
        assert!(matches!(err, EprofTokioClientError::FileRead(_)));
    }

    #[test]
    fn already_profiling_displays() {
        let err = EprofTokioClientError::AlreadyProfiling;
        assert!(err.to_string().contains("already profiling"), "{}", err);
    }

    #[test]
    fn set_process_trace_failed_displays_pid() {
        let pid = Pid::new(Atom::from_utf8(b"nonode@nohost").unwrap(), 1, 0, 0);
        let err = EprofTokioClientError::SetProcessTraceFailed { failed_pid: pid };
        let msg = err.to_string();
        assert!(msg.contains("set trace"), "{msg}");
    }

    #[test]
    fn from_eprof_error_becomes_decode() {
        let inner = EprofError::Malformed {
            line: 1,
            detail: "from test".to_string(),
        };
        let err = EprofTokioClientError::from(inner);
        assert!(matches!(err, EprofTokioClientError::Decode { .. }));
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = EprofTokioClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, EprofTokioClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn from_drive_error_timeout_maps_to_rpc_timeout() {
        use std::time::Duration;
        let err: EprofTokioClientError = DriveError::<MockAsyncError>::Timeout {
            label: "test",
            timeout: Duration::from_secs(1),
        }
        .into();
        assert!(
            matches!(err, EprofTokioClientError::RpcTimeout { .. }),
            "expected RpcTimeout, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_node_down_maps_to_node_down() {
        let err: EprofTokioClientError = DriveError::<MockAsyncError>::NodeDown {
            label: "test",
            reason: ClosedReason::ConnectionClosed,
        }
        .into();
        assert!(
            matches!(err, EprofTokioClientError::NodeDown { .. }),
            "expected NodeDown, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_driver_gone_maps_to_driver_gone() {
        let err: EprofTokioClientError =
            DriveError::<MockAsyncError>::DriverGone { label: "test" }.into();
        assert!(
            matches!(err, EprofTokioClientError::DriverGone { call: "test" }),
            "expected DriverGone, got {err:?}"
        );
    }

    #[test]
    fn from_drive_error_spawn_not_negotiated_maps_to_spawn_not_negotiated() {
        let err: EprofTokioClientError =
            DriveError::<MockAsyncError>::SpawnNotNegotiated { label: "erpc_call" }.into();
        assert!(
            matches!(err, EprofTokioClientError::SpawnNotNegotiated(_)),
            "expected SpawnNotNegotiated, got {err:?}"
        );
    }
}
