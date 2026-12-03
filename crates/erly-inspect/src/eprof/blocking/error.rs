//! Error type for the eprof blocking client.

use std::error::Error as StdError;

use crate::deps::erly_eprof::EprofError;
use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::deps::erly_rpc::SpawnNotNegotiated;
use crate::file::FileError;
use erly_etf::Term;
use erly_symbols::Pid;

/// Errors returned by [`EprofClient`](crate::eprof::blocking::EprofClient).
#[derive(Debug, thiserror::Error)]
pub enum EprofClientError {
    /// Connect / dist-handshake failure during
    /// [`EprofClient::connect`](crate::eprof::blocking::EprofClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    /// For the default [`DistConnection`] adapter this wraps a
    /// [`DistBlockingError`]; a custom adapter surfaces its own error
    /// type through the same variant, which is why the source is held
    /// as a boxed trait object.
    ///
    /// [`Adapter`]: crate::eprof::blocking::Adapter
    /// [`DistConnection`]: erly_dist::blocking::DistConnection
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes, nodedown, and timeouts in this
    /// shape (`rpc.erl:306-323`, `rpc.erl:540-563`).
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
    /// Fine-grained callers can retry after calling `stop_profiling/0`.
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
    /// wildcard. The peer would reject it inside the eprof server after it
    /// has already changed tracing state, so the client refuses it before
    /// any RPC. Validated client-side; the static reason names the
    /// violated prefix rule.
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
    #[error("dist channel went down before {call} completed")]
    NodeDown {
        /// The remote function whose reply we were waiting for.
        call: &'static str,
    },
    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity.
    ///
    /// [`HandshakeIdentity`]: erly_dist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(crate::deps::erly_rpc::ZeroCreation),
}

impl crate::deps::erly_rpc_blocking::BlockingError for EprofClientError {
    fn from_connect(err: DistBlockingError) -> Self {
        Self::Connect(err)
    }
    fn from_adapter(err: Box<dyn StdError + Send + Sync>) -> Self {
        Self::Adapter(err)
    }
    fn from_rpc_timeout(call: &'static str) -> Self {
        Self::RpcTimeout { call }
    }
    fn from_node_down(call: &'static str) -> Self {
        Self::NodeDown { call }
    }
    fn from_zero_creation(source: crate::deps::erly_rpc::ZeroCreation) -> Self {
        Self::ZeroCreation(source)
    }
}

impl From<SpawnNotNegotiated> for EprofClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        EprofClientError::SpawnNotNegotiated(e)
    }
}

impl From<FileError> for EprofClientError {
    fn from(e: FileError) -> Self {
        EprofClientError::FileRead(e)
    }
}

impl From<EprofError> for EprofClientError {
    fn from(e: EprofError) -> Self {
        // EprofError variants map to Decode. Call site supplies the label;
        // this impl is used in contexts where the call is "eprof:analyze/2".
        EprofClientError::Decode {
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
    use erly_etf::Term;
    use erly_symbols::Atom;

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = EprofClientError::UnexpectedReply {
            call: "eprof:start_profiling/1",
            term: Box::new(Term::Atom(Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("eprof:start_profiling/1"), "{msg}");
    }

    #[test]
    fn decode_wraps_upstream_source() {
        let source = EprofError::Malformed {
            line: 1,
            detail: "test".to_string(),
        };
        let err = EprofClientError::Decode {
            call: "eprof:analyze/2",
            source,
        };
        let msg = err.to_string();
        assert!(msg.contains("eprof:analyze/2"), "{msg}");
    }

    #[test]
    fn invalid_window_displays_message() {
        let err = EprofClientError::InvalidWindow("sample requires a non-zero window");
        let msg = err.to_string();
        assert!(msg.contains("non-zero"), "{msg}");
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = EprofClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, EprofClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn from_eprof_error_becomes_decode() {
        let inner = EprofError::Malformed {
            line: 1,
            detail: "from test".to_string(),
        };
        let err = EprofClientError::from(inner);
        assert!(matches!(err, EprofClientError::Decode { .. }));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = EprofClientError::RpcTimeout {
            call: "eprof:analyze/2",
        };
        assert!(err.to_string().contains("eprof:analyze/2"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = EprofClientError::NodeDown {
            call: "eprof:stop_profiling/0",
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

        let err = EprofClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = EprofClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }

    #[test]
    fn nothing_to_analyze_displays() {
        let err = EprofClientError::NothingToAnalyze;
        assert!(err.to_string().contains("nothing_to_analyze"));
    }

    #[test]
    fn file_read_wraps_file_error() {
        use crate::file::{FileError, PosixError};
        let err = EprofClientError::FileRead(FileError::Posix {
            call: "file:read_file/1",
            reason: PosixError::Enoent,
        });
        let msg = err.to_string();
        assert!(msg.contains("file read failed"), "{msg}");
        assert!(msg.contains("enoent"), "{msg}");
    }

    #[test]
    fn file_read_utf8_displays() {
        let err = EprofClientError::FileReadUtf8;
        assert!(err.to_string().contains("UTF-8"), "{}", err);
    }

    #[test]
    fn from_file_error_becomes_file_read() {
        use crate::file::{FileError, PosixError};
        let fe = FileError::Posix {
            call: "file:read_file/1",
            reason: PosixError::Eacces,
        };
        let err = EprofClientError::from(fe);
        assert!(matches!(err, EprofClientError::FileRead(_)));
    }

    #[test]
    fn already_profiling_displays() {
        let err = EprofClientError::AlreadyProfiling;
        assert!(err.to_string().contains("already profiling"), "{}", err);
    }

    #[test]
    fn set_process_trace_failed_displays_pid() {
        let pid = Pid::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").unwrap(),
            1,
            0,
            0,
        );
        let err = EprofClientError::SetProcessTraceFailed { failed_pid: pid };
        let msg = err.to_string();
        assert!(msg.contains("set trace"), "{msg}");
    }
}
