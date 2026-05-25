//! `CliError` and exit-code mapping.
//!
//! Exit codes:
//!   0  success
//!   1  I/O / connection / RPC failure
//!   2  bad CLI argument or environment
//!   3  target not found
//!   4  reply parse error

use std::fmt;

use crate::render::format_term;

/// Exit codes as constants.
pub const EXIT_SUCCESS: u8 = 0;
pub const EXIT_IO: u8 = 1;
pub const EXIT_USAGE: u8 = 2;
pub const EXIT_NOT_FOUND: u8 = 3;
pub const EXIT_PARSE: u8 = 4;

/// A typed CLI-level error carrying both the message and the exit code.
#[derive(Debug)]
pub struct CliError {
    /// Human-readable error message (written to stderr).
    pub message: String,
    /// Process exit code.
    pub code: u8,
}

impl CliError {
    /// Construct a connection / RPC failure (exit 1).
    pub fn io(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_IO,
        }
    }

    /// Construct a usage / argument error (exit 2).
    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_USAGE,
        }
    }

    /// Construct a "target not found" error (exit 3).
    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_NOT_FOUND,
        }
    }

    /// Construct a reply parse error (exit 4).
    pub fn parse(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            code: EXIT_PARSE,
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

/// Map a `SessionError<DistBlockingError>` to a `CliError`.
pub fn session_error_to_cli(
    e: rizer_cluster::SessionError<rizer_erldist_blocking::DistBlockingError>,
) -> CliError {
    use rizer_cluster::SessionError;
    use rizer_erldist_blocking::DistBlockingError;
    match e {
        SessionError::Adapter(DistBlockingError::AuthFailed { stage }) => CliError::io(format!(
            "authentication failed at {stage} stage (bad cookie). \
             Check --cookie / RIZER_COOKIE / ~/.erlang.cookie."
        )),
        SessionError::Timeout => {
            CliError::io("timed out waiting for reply. Try a larger --rpc-timeout.".to_owned())
        }
        SessionError::NodeDown { reason } => CliError::io(format!(
            "remote node disconnected during the call ({reason:?}). \
             The node may have crashed or net_kernel may have dropped the connection."
        )),
        SessionError::BadRpc(term) => CliError::io(format!(
            "remote rex returned a badrpc error: {}",
            format_term(&term)
        )),
        SessionError::BadReply { reason } => CliError::parse(format!(
            "could not parse the remote reply: {reason}. \
             This usually indicates an OTP-version skew."
        )),
        SessionError::Adapter(e) => CliError::io(format!("connection error: {e}")),
        SessionError::Cluster(e) => CliError::io(format!("cluster request error: {e}")),
    }
}
