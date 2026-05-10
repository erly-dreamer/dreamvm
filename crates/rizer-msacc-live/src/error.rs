//! Error type for the live msacc wrapper.

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
use rizer_etf::Term;
use rizer_msacc::MsaccError;
use rizer_rpc::RpcEncodeError;

/// Errors returned by [`MsaccLive`](crate::MsaccLive).
#[derive(Debug, thiserror::Error)]
pub enum MsaccLiveError {
    /// Connect / dist-handshake failure during
    /// [`MsaccLive::connect`](crate::MsaccLive::connect).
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

    /// `available()` returned false on the remote -- microstate
    /// accounting is disabled or unsupported. Distinguished from
    /// `UnexpectedReply` because it is operationally expected on
    /// nodes that boot without the runtime feature enabled.
    ///
    /// Reserved for future ergonomic wrappers that internalise the
    /// `available()` check; not surfaced from v0.1 public API.
    #[error("microstate accounting not available for {call}")]
    NotAvailable {
        /// The remote function that indicated unavailability.
        call: &'static str,
    },

    /// Caller passed a `duration` of zero to `sample`; the BIF would
    /// accept it but produce a zero-window snapshot, which is almost
    /// certainly not what the consumer intended. Validated client-side
    /// because the cost of one round-trip for a useless result is real.
    #[error("invalid window for sample: {0}")]
    InvalidWindow(&'static str),

    /// Local `Rpc` state machine refused the encoding (only fires for
    /// `creation == 0`, which the wire layer never produces).
    #[error("rpc encode failed: {0}")]
    RpcEncode(#[source] RpcEncodeError),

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
}

impl From<RpcEncodeError> for MsaccLiveError {
    fn from(e: RpcEncodeError) -> Self {
        MsaccLiveError::RpcEncode(e)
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
        let err = MsaccLiveError::UnexpectedReply {
            call: "msacc:available",
            term: Box::new(Term::Atom(known_atom("nope"))),
        };
        let msg = err.to_string();
        assert!(msg.contains("msacc:available"), "{msg}");
    }

    #[test]
    fn not_available_displays_call_name() {
        let err = MsaccLiveError::NotAvailable {
            call: "msacc:sample",
        };
        let msg = err.to_string();
        assert!(msg.contains("msacc:sample"), "{msg}");
    }

    #[test]
    fn decode_wraps_upstream_source() {
        let source = MsaccError::InvalidShape {
            detail: "test".to_string(),
        };
        let err = MsaccLiveError::Decode {
            call: "msacc:stats",
            source,
        };
        let msg = err.to_string();
        assert!(msg.contains("msacc:stats"), "{msg}");
    }

    #[test]
    fn invalid_window_displays_message() {
        let err = MsaccLiveError::InvalidWindow("sample requires a non-zero window");
        let msg = err.to_string();
        assert!(msg.contains("non-zero"), "{msg}");
    }

    #[test]
    fn rpc_encode_from_impl() {
        let inner = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let err = MsaccLiveError::from(inner);
        assert!(matches!(err, MsaccLiveError::RpcEncode(_)));
    }

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = MsaccLiveError::RpcTimeout {
            call: "msacc:available",
        };
        assert!(err.to_string().contains("msacc:available"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = MsaccLiveError::NodeDown {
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

        let err = MsaccLiveError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter err"));
    }
}
