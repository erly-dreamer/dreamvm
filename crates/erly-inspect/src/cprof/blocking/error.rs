//! Error type for the live cprof wrapper.

use std::error::Error as StdError;

use crate::deps::erly_cprof::CprofError;
use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::deps::erly_rpc::SpawnNotNegotiated;
use erly_etf::Term;

use crate::cprof::blocking::wire::WireEncodeError;

/// Errors returned by [`CprofClient`](crate::cprof::blocking::CprofClient).
#[derive(Debug, thiserror::Error)]
pub enum CprofClientError {
    /// Connect / dist-handshake failure during
    /// [`CprofClient::connect`](crate::cprof::blocking::CprofClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    /// For the default [`DistConnection`] adapter this wraps a
    /// [`DistBlockingError`]; tests may surface their mock's own error
    /// type through the same variant.
    ///
    /// [`Adapter`]: crate::cprof::blocking::Adapter
    /// [`DistConnection`]: erly_dist::blocking::DistConnection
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
    /// Fired when a call that is expected to return a count integer
    /// (`start`, `stop`, `restart`) or the typed `analyse` shape
    /// returns something else. The offending term is boxed so the
    /// error variant stays small for the typical case where `Term` is
    /// large.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote function whose reply was malformed.
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay small.
        term: Box<Term>,
    },

    /// A `cprof:analyse/*` reply of the requested report family (the
    /// `{AllCallCount, ModList}` aggregate or the
    /// `{Mod, ModCallCount, FuncList}` single-module shape) whose inner
    /// module/function entries could not be parsed by `erly-cprof`. A
    /// reply of the wrong top-level or report-family shape surfaces as
    /// [`UnexpectedReply`](CprofClientError::UnexpectedReply) instead.
    #[error("decode failed for {call}: {source}")]
    Decode {
        /// The remote function whose reply could not be decoded.
        call: &'static str,
        /// The upstream decode error from `erly-cprof`.
        #[source]
        source: CprofError,
    },

    /// `sample` rejected the request client-side without sending any RPC:
    /// a zero-length window (`timer:sleep/1` would accept it but counts
    /// accrue between the separate `start` and `stop` RPCs, not only
    /// during the sleep), or `CprofScope::OnLoad`, whose scoped teardown
    /// cannot remove the breakpoints the window installs (see
    /// `CprofClient::sample`).
    #[error("invalid window for sample: {0}")]
    InvalidWindow(&'static str),

    /// Spawn was not negotiated for this connection but an erpc call
    /// was attempted.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),

    /// Wire-layer encoding failure. Surfaced when an argument cannot
    /// be expressed in the control's typed wire shape (e.g. an MFA
    /// arity above 255).
    #[error("wire encode failed: {0}")]
    WireEncode(#[from] WireEncodeError),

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

impl crate::deps::erly_rpc_blocking::BlockingError for CprofClientError {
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

impl From<SpawnNotNegotiated> for CprofClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        CprofClientError::SpawnNotNegotiated(e)
    }
}

impl From<CprofError> for CprofClientError {
    fn from(e: CprofError) -> Self {
        // CprofError variants map to Decode (call site supplies the label).
        // Direct From is used only in contexts where the call is known;
        // callers pass the label explicitly via Decode { call, source }.
        // This impl satisfies the brief's "From<CprofError>" requirement and
        // is usable in contexts where the call label is irrelevant.
        CprofClientError::Decode {
            call: "cprof:analyse",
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
        let err = CprofClientError::UnexpectedReply {
            call: "cprof:start/0",
            term: Box::new(Term::Atom(Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("cprof:start/0"), "{msg}");
    }

    #[test]
    fn decode_wraps_upstream_source() {
        let source = CprofError::InvalidShape {
            detail: "test".to_string(),
        };
        let err = CprofClientError::Decode {
            call: "cprof:analyse/0",
            source,
        };
        let msg = err.to_string();
        assert!(msg.contains("cprof:analyse/0"), "{msg}");
        let chained = StdError::source(&err).expect("Decode must expose its source");
        assert!(
            matches!(chained.downcast_ref::<CprofError>(), Some(CprofError::InvalidShape { detail }) if detail == "test"),
            "unexpected source: {chained}"
        );
    }

    #[test]
    fn invalid_window_displays_message() {
        let err = CprofClientError::InvalidWindow("sample requires a non-zero window");
        let msg = err.to_string();
        assert!(msg.contains("non-zero"), "{msg}");
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = CprofClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, CprofClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn from_cprof_error_becomes_decode() {
        let inner = CprofError::InvalidShape {
            detail: "from test".to_string(),
        };
        let err = CprofClientError::from(inner);
        assert!(matches!(err, CprofClientError::Decode { .. }));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = CprofClientError::RpcTimeout {
            call: "cprof:analyse/0",
        };
        assert!(err.to_string().contains("cprof:analyse/0"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = CprofClientError::NodeDown {
            call: "cprof:stop/0",
        };
        assert!(err.to_string().contains("cprof:stop/0"));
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

        let err = CprofClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = CprofClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }
}
