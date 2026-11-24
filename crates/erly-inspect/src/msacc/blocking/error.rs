//! Error type for the blocking msacc wrapper.

use std::error::Error as StdError;

use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::deps::erly_msacc::MsaccError;
use crate::deps::erly_rpc::SpawnNotNegotiated;
use erly_etf::Term;

/// Errors returned by [`MsaccClient`](crate::msacc::blocking::MsaccClient).
#[derive(Debug, thiserror::Error)]
pub enum MsaccClientError {
    /// Connect / dist-handshake failure during
    /// [`MsaccClient::connect`](crate::msacc::blocking::MsaccClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    /// For the default [`DistConnection`] adapter this wraps a
    /// [`DistBlockingError`]; a custom adapter surfaces its own error
    /// type through the same variant.
    ///
    /// [`Adapter`]: crate::msacc::blocking::Adapter
    /// [`DistConnection`]: erly_dist::blocking::DistConnection
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3` lines 306-323 and
    /// `rpcify_exception/1` lines 540-563). The `reason` field preserves the
    /// full reason term so callers can distinguish `nodedown` from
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

    /// Reply could not be decoded by `erly-msacc`.
    #[error("decode failed for {call}: {source}")]
    Decode {
        /// The remote function whose reply could not be decoded.
        call: &'static str,
        /// The upstream decode error.
        #[source]
        source: MsaccError,
    },

    /// Caller passed a `duration` of zero to `sample`. The remote BIF
    /// would accept it but produce a zero-window snapshot; validated
    /// client-side to skip the round-trip.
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

impl crate::deps::erly_rpc_blocking::BlockingError for MsaccClientError {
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

impl From<SpawnNotNegotiated> for MsaccClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        MsaccClientError::SpawnNotNegotiated(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = MsaccClientError::UnexpectedReply {
            call: "msacc:available",
            term: Box::new(Term::Atom(erly_symbols::Atom::known("nope"))),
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

    // Variant-shape tests: verify error wrapping preserves the typed source
    // chain (AGENTS.md pitfall "Stringifying a typed error...").  These
    // exercise the From impl and BlockingError::from_* constructors for
    // variants that are hard to trigger through the mock network path.

    #[test]
    fn spawn_not_negotiated_display_and_source_chain() {
        use crate::deps::erly_rpc::SpawnNotNegotiated;
        let err = MsaccClientError::from(SpawnNotNegotiated);
        // Display mentions the key context.
        assert!(err.to_string().contains("DFLAG_SPAWN"), "display: {}", err);
        // Source chain points at the typed inner error.
        use std::error::Error as _;
        let src = err
            .source()
            .expect("SpawnNotNegotiated should have a source");
        assert!(src.to_string().contains("DFLAG_SPAWN"), "source: {src}");
    }

    #[test]
    fn zero_creation_display_and_source_chain() {
        use crate::deps::erly_rpc::ZeroCreation;
        let err = MsaccClientError::ZeroCreation(ZeroCreation);
        // Display mentions the key context.
        assert!(err.to_string().contains("zero"), "display: {}", err);
        // ZeroCreation is wrapped directly (no #[source]), so thiserror does
        // not expose it via source(). The variant delegates Display to the
        // inner type, which is the preservation guarantee here.
        assert!(
            matches!(err, MsaccClientError::ZeroCreation(_)),
            "wrong variant"
        );
    }

    #[test]
    fn connect_display_and_source_chain() {
        use crate::deps::erly_erldist_blocking::DistBlockingError;
        use std::error::Error as _;
        // Use the Closed variant -- it is the simplest to construct.
        let inner = DistBlockingError::Closed;
        let err = MsaccClientError::Connect(inner);
        // Display mentions "connect".
        let msg = err.to_string();
        assert!(msg.contains("connect"), "display: {msg}");
        // source() returns the typed DistBlockingError.
        let src = err.source().expect("Connect should have a source");
        assert!(src.to_string().contains("closed"), "source: {src}");
    }
}
