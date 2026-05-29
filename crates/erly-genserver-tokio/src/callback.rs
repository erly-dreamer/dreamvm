//! Reply types for [`AsyncGenServer`][crate::AsyncGenServer] callbacks.

use erly_etf::Term;

/// The reply returned by [`AsyncGenServer::handle_call`](crate::AsyncGenServer::handle_call).
pub enum CallReply<S> {
    /// Reply immediately and continue with the new state.
    ///
    /// `reply_term` is sent back to the caller via `Node::reply_gen_call`.
    Reply {
        /// The term to send back to the caller.
        reply_term: Term,
        /// The next state.
        state: S,
    },
    /// Defer the reply: hold the `GenCallEnvelope` and reply later via
    /// `Node::reply_gen_call`, continuing the drive loop with the new state.
    ///
    /// The drive loop does not send the reply; the callback is responsible for
    /// calling `node.reply_gen_call(&envelope, reply)` from any task.
    Defer {
        /// The envelope to reply to later.
        envelope: erly_node_tokio::GenCallEnvelope,
        /// The next state.
        state: S,
    },
    /// Stop the server after replying.
    Stop {
        /// The term to send back to the caller.
        reply_term: Term,
        /// The exit reason, delivered to `terminate`.
        reason: Term,
        /// The final state, delivered to `terminate`.
        state: S,
    },
}

/// The reply returned by [`AsyncGenServer::handle_cast`](crate::AsyncGenServer::handle_cast).
pub enum CastReply<S> {
    /// Continue with the new state.
    Continue {
        /// The next state.
        state: S,
    },
    /// Stop the server.
    Stop {
        /// The exit reason, delivered to `terminate`.
        reason: Term,
        /// The final state, delivered to `terminate`.
        state: S,
    },
}

/// The reply returned by [`AsyncGenServer::handle_info`](crate::AsyncGenServer::handle_info).
pub enum InfoReply<S> {
    /// Continue with the new state.
    Continue {
        /// The next state.
        state: S,
    },
    /// Stop the server.
    Stop {
        /// The exit reason, delivered to `terminate`.
        reason: Term,
        /// The final state, delivered to `terminate`.
        state: S,
    },
}
