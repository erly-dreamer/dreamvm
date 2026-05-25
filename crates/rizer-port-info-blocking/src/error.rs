//! Error type for the blocking `port_info` wrapper.
//!
//! Wraps `rizer_port_info::PortInfoError` (the sans-io codec error) and
//! adds the blocking-drive-loop failure modes: `Connect`, `Adapter`,
//! `RpcTimeout`, `NodeDown`. Additionally carries `PortDead` for the
//! `info` method, which is the typed signal that `port_info/1` returned
//! `undefined`. `BadRpc` is lifted to top level from the codec for
//! family uniformity (see `docs/stewardship/capability-family-shape.md`).

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
use rizer_etf::Term;
use rizer_port_info::PortInfoError;
use rizer_symbols::Port;

// ---------------------------------------------------------------------------
// PortInfoClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`PortInfoClient`](crate::PortInfoClient).
#[derive(Debug, thiserror::Error)]
pub enum PortInfoClientError {
    /// Connect / dist-handshake failure during
    /// [`PortInfoClient::connect`](crate::PortInfoClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: rizer_erldist_blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// Remote `{badrpc, Reason}` envelope -- the peer's `rex` worker
    /// surfaced an exit reason for the call (system_limit on spawn,
    /// code_server crash, peer-side `nodedown`, etc.). Lifted from
    /// `rizer_port_info::PortInfoError::BadRpc` so consumers can match
    /// remote-failure shapes at top level rather than through the
    /// `Codec(_)` wrapper. See `docs/stewardship/capability-family-shape.md`
    /// for the canonical lifted-BadRpc pattern across the `-blocking` family.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call we were waiting for.
        call: &'static str,
        /// The exit reason term from the `{badrpc, _}` envelope.
        reason: Box<Term>,
    },

    /// Codec error from the sans-io decoder (unexpected reply shape,
    /// malformed property list, wrong value type, etc.). `BadRpc` is
    /// lifted to its own top-level variant and does NOT flow through
    /// here.
    #[error(transparent)]
    Codec(PortInfoError),

    /// Round-trip exceeded the per-call timeout.
    #[error("rpc round-trip timed out for {call}")]
    RpcTimeout {
        /// The remote call we were waiting for.
        call: &'static str,
    },

    /// Dist channel closed before the reply arrived.
    #[error("dist channel went down before {call} completed")]
    NodeDown {
        /// The remote call we were waiting for.
        call: &'static str,
    },

    /// The port is not open; `erlang:port_info/1` returned `undefined`.
    ///
    /// Returned by [`PortInfoClient::info`](crate::PortInfoClient::info) when the
    /// port is dead. The `info_item` method returns `Ok(None)` for the same
    /// condition because a missing key's answer is the natural `None`.
    #[error("port {port} is dead (port_info returned undefined)")]
    PortDead {
        /// The port that was queried.
        port: Port,
    },

    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity (ADR 0012).
    ///
    /// [`HandshakeIdentity`]: rizer_erldist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(rizer_rpc::ZeroCreation),
}

impl From<PortInfoError> for PortInfoClientError {
    fn from(e: PortInfoError) -> Self {
        match e {
            PortInfoError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            other => Self::Codec(other),
        }
    }
}

impl rizer_rpc_blocking::BlockingError for PortInfoClientError {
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

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_symbols::Atom;

    fn known_atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).unwrap()
    }

    fn make_port() -> Port {
        Port::new(known_atom("nonode@nohost"), 1, 1)
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = PortInfoClientError::RpcTimeout {
            call: "erlang:ports",
        };
        assert!(err.to_string().contains("erlang:ports"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = PortInfoClientError::NodeDown {
            call: "erlang:port_info/1",
        };
        assert!(err.to_string().contains("erlang:port_info/1"));
    }

    #[test]
    fn port_dead_displays_port() {
        let err = PortInfoClientError::PortDead { port: make_port() };
        let msg = err.to_string();
        assert!(msg.contains("dead"), "{msg}");
        assert!(msg.contains("nonode@nohost"), "{msg}");
    }

    #[test]
    fn adapter_error_wraps_box() {
        #[derive(Debug)]
        struct MockErr;
        impl std::fmt::Display for MockErr {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "mock adapter failure")
            }
        }
        impl std::error::Error for MockErr {}

        let err = PortInfoClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = PortInfoClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }

    #[test]
    fn codec_error_is_transparent() {
        use rizer_etf::TermDescription;
        let codec_err = PortInfoError::UnexpectedReply {
            call: "erlang:ports",
            got: TermDescription::Atom("badrpc".to_owned()),
        };
        let live_err: PortInfoClientError = codec_err.into();
        let msg = live_err.to_string();
        assert!(msg.contains("erlang:ports"), "{msg}");
    }

    #[test]
    fn from_port_info_error_lifts_bad_rpc() {
        use rizer_otp_harness::mock::atom_term;
        let codec_err = PortInfoError::BadRpc {
            call: "erlang:ports",
            reason: Box::new(atom_term("nodedown")),
        };
        let live_err: PortInfoClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                PortInfoClientError::BadRpc {
                    call: "erlang:ports",
                    ..
                }
            ),
            "expected top-level BadRpc, got {live_err:?}"
        );
        assert!(
            live_err.to_string().contains("badrpc"),
            "error message should mention badrpc, got {live_err}"
        );
    }

    #[test]
    fn from_port_info_error_non_badrpc_goes_to_codec() {
        use rizer_etf::TermDescription;
        let codec_err = PortInfoError::UnexpectedReply {
            call: "erlang:ports",
            got: TermDescription::Atom("garbage".to_owned()),
        };
        let live_err: PortInfoClientError = codec_err.into();
        assert!(
            matches!(live_err, PortInfoClientError::Codec(_)),
            "expected Codec(UnexpectedReply), got {live_err:?}"
        );
    }
}
