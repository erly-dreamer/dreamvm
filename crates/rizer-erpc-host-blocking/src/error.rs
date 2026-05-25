//! Error types for `rizer-erpc-host-blocking`.

use rizer_symbols::Atom;

/// Errors returned by [`ErpcHost`](crate::ErpcHost) operations.
#[derive(Debug, thiserror::Error)]
pub enum ErpcHostError {
    /// A `Node` operation failed (pid allocation, exit signal delivery).
    #[error("node error: {0}")]
    Node(#[from] rizer_node_blocking::NodeError),

    /// The thread pool is shut down; the host can no longer accept requests.
    #[error("erpc host thread pool is shut down")]
    PoolShutdown,

    /// A spawn request arrived for an MFA that is not `erpc:execute_call/4`.
    ///
    /// The host accepts only `erpc:execute_call/4` requests. Any other MFA
    /// is refused with `system_limit`. This error is informational; it is
    /// reported to the consumer as a [`crate::ErpcEvent::UnknownMfa`] event
    /// rather than a fatal error.
    #[error("unexpected MFA {module}:{function}/{arity} (expected erpc:execute_call/4)")]
    UnexpectedMfa {
        /// Module atom.
        module: Atom,
        /// Function atom.
        function: Atom,
        /// Arity.
        arity: u32,
    },
}
