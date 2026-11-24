//! Error type for the live `file` wrapper.
//!
//! Wraps `erly_inspect::file::FileError` (the sans-io codec error) and adds the
//! live-drive-loop failure modes: `Connect`, `Adapter`, `RpcTimeout`,
//! `NodeDown`. `FileError::BadRpc` is lifted to a top-level `BadRpc`
//! variant so capability clients expose a uniform remote-failure shape.

use std::error::Error as StdError;

use crate::deps::erly_erldist_blocking::DistBlockingError;
use crate::file::FileError;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// FileClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`FileClient`](crate::file::blocking::FileClient).
#[derive(Debug, thiserror::Error)]
pub enum FileClientError {
    /// Connect / dist-handshake failure during
    /// [`FileClient::connect`](crate::file::blocking::FileClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: erly_dist::blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// The remote node wrapped the reply in a `{badrpc, Reason}` envelope.
    ///
    /// OTP's `rpc:call/4` wraps remote crashes and nodedown failures in this
    /// shape (`rpc.erl::execute_call/3` lines 306-323). Propagated from
    /// `erly_inspect::file::FileError::BadRpc`.
    #[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
    BadRpc {
        /// The remote call that returned the badrpc envelope.
        call: &'static str,
        /// The reason term from `{badrpc, Reason}`. Boxed to keep size even.
        reason: Box<Term>,
    },

    /// Codec error from the sans-io decoder (unexpected reply shape,
    /// posix error, file-too-large, malformed file_info, etc.).
    #[error(transparent)]
    Codec(FileError),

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
    /// The caller-supplied [`HandshakeIdentity`] carried `creation == 0`,
    /// which is not a valid distribution-tier caller identity.
    ///
    /// [`HandshakeIdentity`]: erly_dist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(crate::deps::erly_rpc::ZeroCreation),
}

impl crate::deps::erly_rpc_blocking::BlockingError for FileClientError {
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

impl From<FileError> for FileClientError {
    fn from(e: FileError) -> Self {
        match e {
            FileError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            other => Self::Codec(other),
        }
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::PosixError;
    use dreamvm_test_support::otp_harness::mock::atom_term;
    use erly_etf::TermDescription;

    #[test]
    fn rpc_timeout_displays_call_name() {
        let err = FileClientError::RpcTimeout {
            call: "file:read_file/1",
        };
        assert!(err.to_string().contains("file:read_file/1"));
    }

    #[test]
    fn node_down_displays_call_name() {
        let err = FileClientError::NodeDown {
            call: "file:list_dir/1",
        };
        assert!(err.to_string().contains("file:list_dir/1"));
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

        let err = FileClientError::Adapter(Box::new(MockErr));
        assert!(err.to_string().contains("mock adapter failure"));
    }

    #[test]
    fn connect_error_displays_source_message() {
        let err = FileClientError::Connect(DistBlockingError::Closed);
        let msg = err.to_string();
        assert!(msg.contains("dist connect failed"), "{msg}");
    }

    #[test]
    fn codec_error_is_transparent() {
        let codec_err = FileError::Posix {
            call: "file:read_file/1",
            reason: PosixError::Enoent,
        };
        let live_err: FileClientError = codec_err.into();
        let msg = live_err.to_string();
        assert!(msg.contains("enoent"), "{msg}");
    }

    #[test]
    fn codec_unexpected_reply_is_transparent() {
        let codec_err = FileError::UnexpectedReply {
            call: "file:list_dir/1",
            got: TermDescription::Atom("badrpc".to_owned()),
        };
        let live_err: FileClientError = codec_err.into();
        let msg = live_err.to_string();
        assert!(msg.contains("file:list_dir/1"), "{msg}");
    }

    #[test]
    fn from_file_error_lifts_bad_rpc() {
        let codec_err = FileError::BadRpc {
            call: "file:read_file/1",
            reason: Box::new(atom_term("nodedown")),
        };
        let live_err: FileClientError = codec_err.into();
        match live_err {
            FileClientError::BadRpc { call, reason } => {
                assert_eq!(call, "file:read_file/1");
                assert_eq!(*reason, atom_term("nodedown"));
            }
            other => panic!("expected BadRpc, got {other:?}"),
        }
    }

    #[test]
    fn from_file_error_non_badrpc_goes_to_codec() {
        let codec_err = FileError::Posix {
            call: "file:list_dir/1",
            reason: PosixError::Enoent,
        };
        let live_err: FileClientError = codec_err.into();
        assert!(
            matches!(
                live_err,
                FileClientError::Codec(FileError::Posix {
                    call: "file:list_dir/1",
                    reason: PosixError::Enoent,
                })
            ),
            "expected Codec(Posix(Enoent)), got {live_err:?}"
        );
    }
}
