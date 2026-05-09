//! Error types for the RPC state machine.

use std::fmt;

/// Errors returned by the RPC encode path.
///
/// This enum covers only "couldn't synthesise a valid Pid / Reference" --
/// a programmer error if `creation == 0` slipped past `LocalCaller`
/// construction (see [`InvalidLocalCreation`] for the protocol
/// reasoning). It is not expected to fire in practice when the caller
/// faithfully passes the creation value negotiated by the underlying
/// handshake.
///
/// [`InvalidLocalCreation`]: RpcEncodeError::InvalidLocalCreation
///
/// Wire-level errors (`rizer_erldist::DistError`) and application-level
/// timeout / nodedown handling live in the adapter tier
/// (`rizer-erldist-blocking`, phase 4), not here.
#[derive(Debug)]
pub enum RpcEncodeError {
    /// The `LocalCaller::creation` field is zero.
    ///
    /// `creation == 0` marks a pre-distribution / local-encoding
    /// pid (see ADR 0012). Such a pid cannot be replied to over
    /// distribution: the remote `gen_server` would route the
    /// `{Tag, Reply}` message via the distribution layer, which
    /// keys delivery on a process's current node-incarnation
    /// creation; `creation == 0` would not match any live
    /// incarnation on the local node. The `Rpc` state machine
    /// validates this at `Rpc::new` time so the error surfaces
    /// early rather than at first `call`.
    InvalidLocalCreation {
        /// The invalid creation value that was supplied.
        creation: u32,
    },
}

impl fmt::Display for RpcEncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLocalCreation { creation } => {
                write!(
                    f,
                    "LocalCaller::creation is {creation}; must be non-zero \
                     for distributed RPC (zero is the local-encoding \
                     marker per ADR 0012 and is not deliverable)"
                )
            }
        }
    }
}

impl std::error::Error for RpcEncodeError {}
