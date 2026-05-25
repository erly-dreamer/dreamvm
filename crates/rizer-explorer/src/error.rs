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
        SessionError::NodeDown { reason } => {
            use rizer_erldist::NodeDownReason;
            let hypothesis = match reason {
                Some(NodeDownReason::ConnectionClosed) | None => {
                    "The local end of the TCP connection closed; the peer may have crashed \
                     or net_kernel may have dropped the connection."
                }
                Some(NodeDownReason::NetTickTimeout) => {
                    "The peer stopped responding within the net-tick timeout \
                     (no ticks for ~60s by default). The peer may be unresponsive, \
                     overloaded, or partitioned."
                }
                Some(NodeDownReason::SendNetTickFailed) => {
                    "Sending a net-tick frame failed locally; likely a TCP write error \
                     before the peer's state could be assessed."
                }
                Some(NodeDownReason::ConnectionSetupFailed) => {
                    "The connection failed during the handshake setup phase after a nodeup \
                     notification was already sent; the peer may have restarted mid-setup."
                }
            };
            CliError::io(format!(
                "remote node disconnected during the call ({reason:?}). {hypothesis}"
            ))
        }
        SessionError::BadRpc(term) => {
            // {badrpc, nodedown} is a connectivity failure, not an application error.
            // is_badrpc already strips the outer {badrpc, ...} envelope; the term
            // carried here is the Reason. A nodedown reason is the atom 'nodedown'.
            let msg = if matches!(&term, rizer_etf::Term::Atom(a) if a.as_str() == "nodedown") {
                "remote node became unreachable during the call (badrpc nodedown); \
                 check connectivity"
                    .to_owned()
            } else {
                format!("remote rex returned a badrpc error: {}", format_term(&term))
            };
            CliError::io(msg)
        }
        SessionError::BadReply { reason } => CliError::parse(format!(
            "could not parse the remote reply: {reason}. \
             This may indicate an OTP-version skew, a callee bug returning an \
             unexpected shape, or a transient state in the remote module."
        )),
        SessionError::Adapter(e) => CliError::io(format!("connection error: {e}")),
        SessionError::Cluster(e) => CliError::io(format!("cluster request error: {e}")),
    }
}
