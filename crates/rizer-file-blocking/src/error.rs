//! Error type for the live `file` wrapper.
//!
//! Wraps `rizer_file::FileError` (the sans-io codec error) and adds the
//! live-drive-loop failure modes: `Connect`, `Adapter`, `RpcTimeout`,
//! `NodeDown`.

use std::error::Error as StdError;

use rizer_erldist_blocking::DistBlockingError;
use rizer_file::FileError;

// ---------------------------------------------------------------------------
// FileClientError
// ---------------------------------------------------------------------------

/// Errors returned by [`FileClient`](crate::FileClient).
#[derive(Debug, thiserror::Error)]
pub enum FileClientError {
    /// Connect / dist-handshake failure during
    /// [`FileClient::connect`](crate::FileClient::connect).
    #[error("dist connect failed: {0}")]
    Connect(#[source] DistBlockingError),

    /// Mid-call control-plane error from the underlying [`Adapter`].
    ///
    /// [`Adapter`]: rizer_erldist_blocking::Adapter
    #[error("control-plane adapter failed: {0}")]
    Adapter(#[source] Box<dyn StdError + Send + Sync>),

    /// Codec error from the sans-io decoder (unexpected reply shape,
    /// posix error, file-too-large, malformed file_info, etc.).
    #[error(transparent)]
    Codec(#[from] FileError),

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
    /// which is not a valid distribution-tier caller identity (ADR 0012).
    ///
    /// [`HandshakeIdentity`]: rizer_erldist::HandshakeIdentity
    #[error("handshake identity has zero creation: {0}")]
    ZeroCreation(rizer_rpc::ZeroCreation),
}

impl rizer_rpc_blocking::BlockingError for FileClientError {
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
    use rizer_etf::TermDescription;
    use rizer_file::PosixError;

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
}
