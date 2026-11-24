//! Error type for the blocking tracer.

use std::io;

use std::error::Error as StdError;

#[cfg(feature = "blocking")]
use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
use crate::tracer_client::TracerError;
use erly_etf::Term;

/// Errors returned by [`TraceClient`](crate::trace::blocking::TraceClient) and
/// [`TraceSession`](crate::trace::blocking::TraceSession).
#[derive(Debug, thiserror::Error)]
pub enum TraceClientError {
    /// Connect / dist-handshake failure during [`TraceClient::connect`](crate::trace::blocking::TraceClient::connect).
    #[cfg(feature = "blocking")]
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),
    /// Mid-session control-plane error from the underlying [`Adapter`].
    /// For the default [`DistConnection`] adapter this wraps a
    /// [`DistBlockingError`]; tests may surface their mock's own error
    /// type through the same variant.
    ///
    /// [`Adapter`]: crate::trace::blocking::Adapter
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
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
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
        /// The remote function whose reply was malformed (e.g. `dbg:tracer`).
        call: &'static str,
        /// The reply term as received. Boxed so error variants stay
        /// small (the [`Term`] graph can be arbitrarily large).
        term: Box<Term>,
    },
    /// Remote `dbg:tp` / `dbg:p` / `dbg:tracer` returned `{error, _}`.
    #[error("remote refused {call}: {reason:?}")]
    RemoteRefused {
        /// The remote function that refused (e.g. `dbg:tracer`).
        call: &'static str,
        /// The `Reason` term from the `{error, Reason}` reply.
        /// Boxed so error variants stay small.
        reason: Box<Term>,
    },
    /// A `{matched, Node, 0, Else}` 4-tuple appeared inside the
    /// `{ok, [...]}` reply from `dbg:tp` / `dbg:tpl` / `dbg:p`.
    ///
    /// OTP's `dbg:do_tp_on_nodes` (dbg.erl lines 656-665) produces this
    /// shape when the per-node `trace:function/4` call fails. The caller
    /// would otherwise see a successful return with zero matching patterns,
    /// masking the failure entirely.
    #[error("trace pattern refused on {node:?} for {call}: {rpc_error:?}")]
    TracePatternRefused {
        /// The remote call (`dbg:tp`, `dbg:tpl`, or `dbg:p`).
        call: &'static str,
        /// The node on which the pattern application failed.
        node: Box<Term>,
        /// The error term from position 3 of the 4-tuple.
        rpc_error: Box<Term>,
    },
    /// Tracer-port TCP setup failed (could not connect to the listen
    /// port the remote node reported).
    #[error("could not connect to tracer port: {0}")]
    TracerListen(#[source] io::Error),
    /// Transport on the trace stream.
    #[error("trace stream failed: {0}")]
    TraceStream(#[source] TracerError),
    /// Caller supplied a recipe we cannot serialise (e.g. a
    /// `Pattern::Raw` with a non-list body, or an invariant-violating
    /// `Limits` configuration).
    #[error("invalid recipe: {0}")]
    InvalidRecipe(&'static str),
    /// Spawn was not negotiated for this connection but an erpc call
    /// was attempted.
    #[error("spawn flag not negotiated: {0}")]
    SpawnNotNegotiated(#[source] SpawnNotNegotiated),
    /// The remote node closed the dist connection or the alias-reply
    /// was never seen, so the RPC can no longer be matched.
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// The remote function whose reply we were waiting for.
        call: &'static str,
    },
    /// `Rpc::poll` returned `Status::Unknown` mid-session, indicating
    /// the dist channel went down between sending and receiving.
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
    ZeroCreation(#[source] ZeroCreation),
}

impl From<SpawnNotNegotiated> for TraceClientError {
    fn from(e: SpawnNotNegotiated) -> Self {
        TraceClientError::SpawnNotNegotiated(e)
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
    use crate::deps::erly_rpc::LocalCaller;
    use erly_symbols::NodeName;

    /// A `HandshakeIdentity` with `creation == 0` must produce
    /// `TraceClientError::ZeroCreation` via the same `.map_err` path used in
    /// `TraceClient::connect`.
    ///
    /// Full `connect` cannot run without a real EPMD / peer, so we exercise
    /// the conversion logic directly. It is the exact expression used in
    /// `session.rs`.
    #[test]
    fn zero_creation_identity_maps_to_zero_creation_error() {
        let local = HandshakeIdentity::new(
            NodeName::parse("erly@127.0.0.1").unwrap(),
            0, // zero creation -- the case we guard against
            HandshakeRole::Initiator,
            DFlags::default(),
        );
        let result = LocalCaller::try_from(&local).map_err(TraceClientError::ZeroCreation);
        assert!(
            matches!(result, Err(TraceClientError::ZeroCreation(_))),
            "expected ZeroCreation error, got {result:?}"
        );
    }

    /// `ZeroCreation` displays a human-readable message.
    #[test]
    fn zero_creation_error_displays_message() {
        let err = TraceClientError::ZeroCreation(ZeroCreation);
        let msg = err.to_string();
        assert!(
            msg.contains("zero creation"),
            "expected 'zero creation' in message, got: {msg}"
        );
    }
}
