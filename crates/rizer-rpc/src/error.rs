//! Error types for the RPC state machine.

use std::fmt;

/// Errors returned by the RPC encode path.
///
/// This enum covers only "couldn't synthesise a valid Pid / Reference" --
/// a programmer error if `creation == 0` slipped past `LocalCaller`
/// construction. It is not expected to fire in practice when the caller
/// faithfully passes the creation value negotiated by the underlying
/// handshake.
///
/// Wire-level errors (`rizer_erldist::DistError`) and application-level
/// timeout / nodedown handling live in the adapter tier
/// (`rizer-erldist-blocking`, phase 4), not here.
#[derive(Debug)]
pub enum RpcEncodeError {
    /// The `LocalCaller::creation` field is zero.
    ///
    /// `creation == 0` is the `dist.h` "no creation" sentinel and is
    /// rejected by `rizer-symbols`' `Pid` and `Reference` constructors.
    /// The `Rpc` state machine validates this at `Rpc::new` time so the
    /// error surfaces early rather than at first `call`.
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
                     (zero is the dist.h 'no creation' sentinel)"
                )
            }
        }
    }
}

impl std::error::Error for RpcEncodeError {}
