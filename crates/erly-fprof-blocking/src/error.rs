//! Error type for the live fprof wrapper.

use std::error::Error as StdError;

use erly_erldist_blocking::DistBlockingError;
use erly_etf::Term;
use erly_fprof::FprofError;
use erly_rpc::SpawnNotNegotiated;
use erly_symbols::Pid;

/// Identity of the fprof server process in a [`ServerDown`] error.
///
/// `fprof:just_call/2` returns either `{'EXIT', Pid, Reason}` (when the
/// server died during the call) or `{'EXIT', fprof_server, noproc}` (when
/// the server was never registered -- `fprof.erl` lines 1547-1548 use
/// `?FPROF_SERVER`, the atom literal `fprof_server`, in slot 1 of the
/// EXIT tuple in that case). Both shapes are surfaced as
/// [`FprofClientError::ServerDown`] with this enum disambiguating which
/// arm fired.
///
/// [`ServerDown`]: FprofClientError::ServerDown
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FprofServerIdentity {
    /// The server process died during the call. `fprof.erl` lines
    /// 1572-1574: `{'EXIT', Pid, Reason}` where `Pid` is the live pid
    /// `just_call/2` had already resolved via `whereis(?FPROF_SERVER)`.
    Pid(Box<Pid>),
    /// The server was never registered. `fprof.erl` lines 1547-1548:
    /// `{'EXIT', ?FPROF_SERVER, noproc}` where `?FPROF_SERVER` is the
    /// atom literal `fprof_server` -- no pid is available because
    /// `whereis(fprof_server)` returned `undefined`.
    NotRegistered,
}

impl FprofServerIdentity {
    /// Construct a [`FprofServerIdentity::Pid`] from an owned [`Pid`].
    pub fn pid(pid: Pid) -> Self {
        Self::Pid(Box::new(pid))
    }
}

/// Errors returned by [`FprofClient`](crate::FprofClient).
#[derive(Debug, thiserror::Error)]
pub enum FprofClientError {
    /// Connect / dist-handshake failure during
    /// [`FprofClient::connect`](crate::FprofClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    /// For the default [`DistConnection`] adapter this wraps a
    /// [`DistBlockingError`]; tests may surface their mock's own error
    /// type through the same variant.
    ///
    /// [`Adapter`]: crate::Adapter
    /// [`DistConnection`]: erly_erldist_blocking::DistConnection
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote `rpc:call/4` returned a `{badrpc, Reason}` envelope
    /// indicating a remote-side failure (system_limit on spawn, code_server
    /// crash, node going down mid-call, etc.). Per OTP's
    /// `~/github/erlang/otp/lib/kernel/src/rpc.erl::rpcify_exception/1`
    /// lines 540-563.
    #[error("remote call returned {{badrpc, _}}: {call}: {reason:?}")]
    BadRpc {
        /// The call site name (e.g. "fprof:trace/1 start").
        call: &'static str,
        /// The badrpc reason term. Boxed so this variant stays the same
        /// size as the others.
        reason: Box<Term>,
    },

    /// fprof returned a documented `{error, Reason}` contract value.
    ///
    /// `fprof:trace/1` and `fprof:profile/0,1` are specified to return
    /// `ok | {error, Reason} | {'EXIT', Pid, Reason}` (`fprof.erl`). The
    /// `{error, Reason}` leg carries documented reasons such as
    /// `already_tracing`, `not_tracing`, `already_profiling`,
    /// `profiling_file`, `not_profiling`, `not_supported`, `empty_trace`,
    /// `unknown_request`, and file-open failures -- these are the
    /// function's contract, not malformed replies, so they get their own
    /// variant rather than collapsing into
    /// [`UnexpectedReply`](Self::UnexpectedReply). The reason stays a
    /// [`Term`] because fprof's reason set is open (`result/1` wraps
    /// arbitrary reasons). The `{'EXIT', Pid, Reason}` leg is surfaced as
    /// [`ServerDown`](Self::ServerDown); it is a plain return value from
    /// `fprof:just_call/2`, not an Erlang exception, so `rpc:call/4` does
    /// NOT wrap it in `{badrpc, _}`.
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
    ///   registered (`fprof.erl` lines 1547-1548) -- `?FPROF_SERVER` is
    ///   the atom literal `fprof_server`, not a pid. Surfaces as
    ///   [`FprofServerIdentity::NotRegistered`].
    /// - `{'EXIT', Pid, Reason}` when the server dies during the call
    ///   (lines 1572-1574). Surfaces as [`FprofServerIdentity::Pid`].
    ///
    /// This is a plain return value, not an Erlang exception, so
    /// `rpc:call/4` passes it through unwrapped -- `{badrpc, _}` is not
    /// involved. Consumers should attempt to restart the fprof server
    /// before retrying.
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
    /// Fired when a call expected to return `ok` (or `{ok, _}` for
    /// `fprof:start/0`) returns something other than `ok` or the
    /// documented `{error, Reason}` contract leg. The offending term is
    /// boxed so the error variant stays small.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote function whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// `erly-fprof::parse` could not decode the trace file.
    ///
    /// Reserved for callers that obtain the remote trace file (via NFS,
    /// scp, or similar) and pass it to `erly_fprof::open` / `parse`
    /// themselves. The [`From<FprofError>`] impl converts transparently
    /// for callers composing `erly-fprof-blocking` and `erly-fprof` in a
    /// single pipeline.
    #[error("fprof decode failed: {0}")]
    Decode(#[source] FprofError),

    /// Caller passed an empty trace filename to `sample` or `trace_start`;
    /// an empty path is rejected client-side to save a round-trip.
    #[error("invalid trace filename: {0}")]
    InvalidFilename(&'static str),

    /// Caller passed a `duration` of zero to `sample`; the profiling
    /// window would capture nothing useful. Validated client-side to
    /// save a round-trip.
    #[error("invalid window for sample: {0}")]
    InvalidWindow(&'static str),

    /// Spawn was not negotiated for this connection but an erpc call
    /// was attempted (ADR 0012).
    #[error("rpc encode failed: {0}")]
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
    /// which is not a valid distribution-tier caller identity (ADR 0012).
    ///
    /// [`HandshakeIdentity`]: erly_erldist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(erly_rpc::ZeroCreation),
}

impl From<SpawnNotNegotiated> for FprofClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        FprofClientError::SpawnNotNegotiated(e)
    }
}

impl From<FprofError> for FprofClientError {
    fn from(e: FprofError) -> Self {
        FprofClientError::Decode(e)
    }
}

impl erly_rpc_blocking::BlockingError for FprofClientError {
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
    fn from_zero_creation(source: erly_rpc::ZeroCreation) -> Self {
        Self::ZeroCreation(source)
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
    fn bad_rpc_displays_call_name_and_badrpc() {
        let err = FprofClientError::BadRpc {
            call: "fprof:trace/1 start",
            reason: Box::new(Term::Atom(Atom::known("nodedown"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("fprof:trace/1 start"), "{msg}");
        assert!(msg.contains("badrpc"), "{msg}");
    }

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = FprofClientError::UnexpectedReply {
            call: "fprof:trace/1",
            term: Box::new(Term::Atom(Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("fprof:trace/1"), "{msg}");
    }

    #[test]
    fn operation_failed_displays_call_and_reason() {
        let err = FprofClientError::OperationFailed {
            call: "fprof:trace/1 start",
            reason: Box::new(Term::Atom(Atom::known("already_tracing"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("fprof:trace/1 start"), "{msg}");
        assert!(msg.contains("already_tracing"), "{msg}");
    }

    #[test]
    fn invalid_window_displays_message() {
        let err = FprofClientError::InvalidWindow("sample requires a non-zero window");
        let msg = err.to_string();
        assert!(msg.contains("non-zero"), "{msg}");
    }

    #[test]
    fn invalid_filename_displays_message() {
        let err = FprofClientError::InvalidFilename("trace filename must not be empty");
        let msg = err.to_string();
        assert!(msg.contains("trace filename"), "{msg}");
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = FprofClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, FprofClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = FprofClientError::RpcTimeout {
            call: "fprof:trace/1",
        };
        assert!(err.to_string().contains("fprof:trace/1"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = FprofClientError::NodeDown {
            call: "fprof:profile/0",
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

        let err = FprofClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = FprofClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
