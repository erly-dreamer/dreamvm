//! Error types for the RPC state machine.

use std::fmt;

/// Errors returned by the RPC encode path.
///
/// This enum covers programmer errors (see variants) rather than
/// wire-level errors. Wire-level errors (`rizer_erldist::DistError`) and
/// application-level timeout / nodedown handling live in the adapter tier
/// (`rizer-erldist-blocking`, phase 4), not here.
#[derive(Debug, Clone, PartialEq, Eq)]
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

    /// `erpc_call` / `erpc_cast` require `DFLAG_SPAWN` to have been
    /// negotiated during the underlying distribution handshake, but the
    /// `Rpc` state machine was constructed with `spawn_negotiated: false`.
    ///
    /// To use the erpc family, construct the state machine via
    /// `Rpc::new(local, true)` only when the underlying
    /// `Connection` has negotiated `DFLAG_SPAWN` (check
    /// `connection.negotiated_flags().contains(DFlag::Spawn)`).
    SpawnNotNegotiated,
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
            Self::SpawnNotNegotiated => {
                write!(
                    f,
                    "erpc requires DFLAG_SPAWN to be negotiated at handshake time; \
                     use Rpc::new with spawn_negotiated: true when the underlying \
                     Connection has negotiated that flag"
                )
            }
        }
    }
}

impl std::error::Error for RpcEncodeError {}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rpc_encode_error_clone_and_eq() {
        let a = RpcEncodeError::InvalidLocalCreation { creation: 0 };
        let b = a.clone();
        assert_eq!(a, b);

        let c = RpcEncodeError::SpawnNotNegotiated;
        let d = c.clone();
        assert_eq!(c, d);

        assert_ne!(a, c);
    }
}
