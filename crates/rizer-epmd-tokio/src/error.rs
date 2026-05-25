//! Error type for the tokio EPMD adapter.

use thiserror::Error;

/// Stage at which the connection was closed unexpectedly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseStage {
    /// Connection closed before any reply bytes arrived.
    BeforeReply,
    /// Connection closed mid-reply (partial data received).
    MidReply,
}

impl std::fmt::Display for CloseStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforeReply => f.write_str("before reply"),
            Self::MidReply => f.write_str("mid-reply"),
        }
    }
}

/// Errors returned by the `rizer-epmd-tokio` adapter.
#[derive(Debug, Error)]
pub enum EpmdTokioError {
    /// TCP connect to the EPMD daemon failed.
    #[error("epmd connect to {addr} failed: {source}")]
    Connect {
        /// The address that was attempted.
        addr: std::net::SocketAddr,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Writing to the socket failed.
    #[error("epmd socket write failed: {0}")]
    Write(#[source] std::io::Error),

    /// Reading from the socket failed.
    #[error("epmd socket read failed: {0}")]
    Read(#[source] std::io::Error),

    /// The connection was closed unexpectedly.
    #[error("epmd connection closed {stage}")]
    Closed {
        /// When the closure was detected.
        stage: CloseStage,
    },

    /// The request could not be encoded; invalid caller input.
    ///
    /// This error fires before any bytes are sent to the daemon.
    /// Common causes: empty node name, name too long, NUL in name, request
    /// body too large.
    #[error("epmd request encode error: {0}")]
    Encode(#[source] rizer_epmd::EpmdError),

    /// The state machine rejected the reply bytes.
    #[error("epmd reply decode error: {0}")]
    Decode(#[source] rizer_epmd::EpmdError),

    /// EPMD rejected the registration (`raw_result != 0`).
    ///
    /// There is no socket to return; the daemon closed the connection.
    #[error(
        "EPMD rejected registration (raw_result={raw_result}); \
         likely a duplicate node name"
    )]
    RegistrationRejected {
        /// The raw non-zero result byte from the registration response.
        raw_result: u8,
    },

    /// The NAMES_RESP port field does not match the port we connected to.
    ///
    /// OTP's `get_epmd_port()` check in `erl_epmd.erl:664-671` cross-checks
    /// the 4-byte EPMD port header in the NAMES_RESP against the expected port
    /// and returns `{error, address}` on mismatch.
    #[error(
        "NAMES_RESP port field {got} does not match connected port {expected}; \
         response may be from a different EPMD instance"
    )]
    EpmdPortMismatch {
        /// The port value the daemon included in its NAMES_RESP header.
        got: u32,
        /// The port we connected to.
        expected: u16,
    },
}
