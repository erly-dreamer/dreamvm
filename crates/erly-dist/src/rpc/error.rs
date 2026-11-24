//! Error types for the RPC state machine.

use std::fmt;

/// Returned by `erpc_call`, `erpc_call_with_options`, and `erpc_cast` when
/// `DFLAG_SPAWN` was not negotiated during the underlying distribution
/// handshake.
///
/// The `Rpc` state machine was constructed with `spawn_negotiated: false`.
/// To use the erpc family, construct the state machine via
/// `Rpc::new(local, true)` only when the underlying `Connection` has
/// negotiated `DFLAG_SPAWN` (check
/// `connection.negotiated_flags().contains(DFlag::Spawn)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpawnNotNegotiated;

impl fmt::Display for SpawnNotNegotiated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "erpc methods require DFLAG_SPAWN negotiated at handshake; \
             this Rpc was constructed with spawn_negotiated=false"
        )
    }
}

impl std::error::Error for SpawnNotNegotiated {}
