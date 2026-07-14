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

/// Stage at which a timeout occurred.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutStage {
    /// Timeout during TCP connect.
    Connect,
    /// Timeout during socket read or EOF wait.
    Read,
}

impl std::fmt::Display for TimeoutStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connect => f.write_str("connect"),
            Self::Read => f.write_str("read"),
        }
    }
}

/// Errors returned by the `erly-epmd-tokio` adapter.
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
    #[error("epmd socket write failed: {source}")]
    Write {
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Reading from the socket failed.
    #[error("epmd socket read failed: {source}")]
    Read {
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// The connection was closed unexpectedly.
    #[error("epmd connection closed {stage}")]
    Closed {
        /// When the closure was detected.
        stage: CloseStage,
    },

    /// A deadline elapsed before the daemon responded.
    ///
    /// OTP's `erl_epmd.erl` installs a 10-second `after` clause on every
    /// reply-wait receive (lines 514, 563, 586, 635). This crate applies the
    /// same per-reply deadline to the TCP connect and every reply read.
    #[error("epmd {stage} timed out")]
    Timeout {
        /// Which stage timed out.
        stage: TimeoutStage,
    },

    /// The request could not be encoded; invalid caller input.
    ///
    /// This error fires before any bytes are sent to the daemon.
    /// Common causes: empty node name, name too long, NUL in name, request
    /// body too large.
    #[error("epmd request encode error: {0}")]
    Encode(#[source] erly_epmd::EpmdError),

    /// The state machine rejected the reply bytes.
    #[error("epmd reply decode error: {0}")]
    Decode(#[source] erly_epmd::EpmdError),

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
