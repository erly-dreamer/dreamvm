//! Error type for the live instrument wrapper.
//!
//! Combines transport-level failures (`Connect`, `Adapter`,
//! `RpcTimeout`, `NodeDown`, `BadRpc`) with instrument-specific
//! outcomes: `NotEnabled` when the VM was not started with allocator
//! instrumentation, `Decode` when `erly-instrument` could not parse
//! the reply, and `UnexpectedReply` for shapes outside the expected
//! `{ok, _}` / `{error, not_enabled}` envelope.

use std::error::Error as StdError;

use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::deps::erly_instrument::InstrumentError;
use crate::deps::erly_rpc::SpawnNotNegotiated;
use erly_etf::Term;

/// Errors returned by [`InstrumentClient`](crate::instrument::blocking::InstrumentClient).
#[derive(Debug, thiserror::Error)]
pub enum InstrumentClientError {
    /// Connect / dist-handshake failure during
    /// [`InstrumentClient::connect`](crate::instrument::blocking::InstrumentClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: crate::instrument::blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// RPC reply was an unexpected shape (not `{{ok, _}}` or
    /// `{{error, not_enabled}}`).
    #[error("unexpected reply to {call}: {term:?}")]
    UnexpectedReply {
        /// The remote function whose reply was malformed
        /// (e.g. `instrument:allocations`).
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay
        /// small (the [`Term`] graph can be arbitrarily large).
        term: Box<Term>,
    },

    /// Remote BIF returned `{{error, not_enabled}}`; no allocator
    /// instances responded with histograms for the requested types.
    /// Operationally expected; the caller toggles `+M<S>atags` (or
    /// equivalent) and retries.
    #[error("instrument BIF not enabled for {call}")]
    NotEnabled {
        /// The remote function that returned not_enabled.
        call: &'static str,
    },

    /// `{{ok, Term}}` reply could not be decoded by `erly-instrument`.
    /// Wraps the upstream error so the caller can match on the
    /// underlying decode failure.
    #[error("decode failed for {call}: {source}")]
    Decode {
        /// The remote function whose reply could not be decoded.
        call: &'static str,
        /// The upstream decode error.
        #[source]
        source: InstrumentError,
    },

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in
    /// this shape (`lib/kernel/src/rpc.erl::rpcify_exception/1`).
    /// Surfaces remote-side failures like `system_limit`, nodedown, or
    /// a BIF crash.
    #[error("remote call returned {{badrpc, _}}: {call}: {reason:?}")]
    BadRpc {
        /// The remote function whose call returned `{badrpc, Reason}`.
        call: &'static str,
        /// The `Reason` extracted from the `{badrpc, Reason}` tuple.
        /// Boxed so error variants stay small (the [`Term`] graph can
        /// be arbitrarily large).
        reason: Box<Term>,
    },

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

impl crate::deps::erly_rpc_blocking::BlockingError for InstrumentClientError {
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

impl From<SpawnNotNegotiated> for InstrumentClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        InstrumentClientError::SpawnNotNegotiated(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unexpected_reply_displays_call_name() {
        let err = InstrumentClientError::UnexpectedReply {
            call: "instrument:allocations",
            term: Box::new(Term::Atom(erly_symbols::Atom::known("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("instrument:allocations"), "{msg}");
    }

    #[test]
    fn not_enabled_displays_call_name() {
        let err = InstrumentClientError::NotEnabled {
            call: "instrument:allocations",
        };
        let msg = err.to_string();
        assert!(msg.contains("instrument:allocations"), "{msg}");
    }

    #[test]
    fn decode_wraps_upstream_source() {
        let source = InstrumentError::NotEnabled;
        let err = InstrumentClientError::Decode {
            call: "instrument:carriers",
            source,
        };
        let msg = err.to_string();
        assert!(msg.contains("instrument:carriers"), "{msg}");
    }

    #[test]
    fn badrpc_displays_call_name_and_reason() {
        let err = InstrumentClientError::BadRpc {
            call: "instrument:allocations",
            reason: Box::new(Term::Atom(erly_symbols::Atom::known("nodedown"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("instrument:allocations"), "{msg}");
    }

    #[test]
    fn spawn_not_negotiated_from_impl() {
        let err = InstrumentClientError::from(SpawnNotNegotiated);
        assert!(matches!(err, InstrumentClientError::SpawnNotNegotiated(_)));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = InstrumentClientError::RpcTimeout {
            call: "instrument:allocations",
        };
        assert!(err.to_string().contains("instrument:allocations"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = InstrumentClientError::NodeDown {
            call: "instrument:carriers",
        };
        assert!(err.to_string().contains("instrument:carriers"));
    }

    #[test]
    fn connect_displays_inner_error() {
        let err = InstrumentClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }

    #[test]
    fn zero_creation_displays_call_name() {
        use crate::deps::erly_rpc_blocking::BlockingError;
        let err = InstrumentClientError::from_zero_creation(crate::deps::erly_rpc::ZeroCreation);
        let msg = err.to_string();
        assert!(msg.contains("zero creation"), "{msg}");
    }

    #[test]
    fn spawn_not_negotiated_displays_call_name() {
        let err = InstrumentClientError::SpawnNotNegotiated(SpawnNotNegotiated);
        let msg = err.to_string();
        assert!(msg.contains("spawn flag not negotiated"), "{msg}");
    }

    #[test]
    fn adapter_error_wraps_box() {
        #[derive(Debug)]
        struct MockErr;
        impl std::fmt::Display for MockErr {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "mock")
            }
        }
        impl std::error::Error for MockErr {}

        let err = InstrumentClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock"));
    }
}
