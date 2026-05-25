//! Error type for the blocking msacc wrapper.

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
use rizer_etf::Term;
use rizer_msacc::MsaccError;
use rizer_rpc::SpawnNotNegotiated;

/// Errors returned by [`MsaccClient`](crate::MsaccClient).
#[derive(Debug, thiserror::Error)]
pub enum MsaccClientError {
    /// Connect / dist-handshake failure during
    /// [`MsaccClient::connect`](crate::MsaccClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    /// For the default [`DistConnection`] adapter this wraps a
    /// [`DistBlockingError`]; tests may surface their mock's own error
    /// type through the same variant.
    ///
    /// [`Adapter`]: crate::Adapter
    /// [`DistConnection`]: rizer_erldist_blocking::DistConnection
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3` lines 306-323 and
    /// `rpcify_exception/1` lines 550-563). The `reason` field preserves the
    /// full reason term so consumers can distinguish `nodedown` from
    /// `{'EXIT', system_limit}` and other crash shapes.
    #[error("remote call returned {{badrpc, _}}: {call}: {reason:?}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed so this variant
        /// stays the same size as the others.
        reason: Box<Term>,
    },

    /// RPC reply was an unexpected shape.
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote function whose reply was malformed
        /// (e.g. `msacc:available`).
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay
        /// small (the [`Term`] graph can be arbitrarily large).
        term: Box<Term>,
    },

    /// Reply could not be decoded by `rizer-msacc`.
    #[error("decode failed for {call}: {source}")]
    Decode {
        /// The remote function whose reply could not be decoded.
        call: &'static str,
        /// The upstream decode error.
        #[source]
        source: MsaccError,
    },

    /// Caller passed a `duration` of zero to `sample`; the BIF would
    /// accept it but produce a zero-window snapshot, which is almost
    /// certainly not what the consumer intended. Validated client-side
    /// because the cost of one round-trip for a useless result is real.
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
    /// [`HandshakeIdentity`]: rizer_erldist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(rizer_rpc::ZeroCreation),
}

impl rizer_rpc_blocking::BlockingError for MsaccClientError {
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
    fn from_zero_creation(source: rizer_rpc::ZeroCreation) -> Self {
        Self::ZeroCreation(source)
    }
}

impl From<SpawnNotNegotiated> for MsaccClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        MsaccClientError::SpawnNotNegotiated(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known_atom(s: &str) -> rizer_symbols::Atom {
        rizer_symbols::Atom::from_utf8(s.as_bytes()).unwrap()
    }

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = MsaccClientError::UnexpectedReply {
            call: "msacc:available",
            term: Box::new(Term::Atom(known_atom("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("msacc:available"), "{msg}");
    }

    #[test]
    fn decode_wraps_upstream_source() {
        let source = MsaccError::InvalidShape {
            detail: "test".to_string(),
        };
        let err = MsaccClientError::Decode {
            call: "msacc:stats",
            source,
        };
        let msg = err.to_string();
        assert!(msg.contains("msacc:stats"), "{msg}");
    }

    #[test]
    fn invalid_window_displays_message() {
        let err = MsaccClientError::InvalidWindow("sample requires a non-zero window");
        let msg = err.to_string();
        assert!(msg.contains("non-zero"), "{msg}");
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = MsaccClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, MsaccClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = MsaccClientError::RpcTimeout {
            call: "msacc:available",
        };
        assert!(err.to_string().contains("msacc:available"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = MsaccClientError::NodeDown {
            call: "msacc:stats",
        };
        assert!(err.to_string().contains("msacc:stats"));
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

        let err = MsaccClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }
}
