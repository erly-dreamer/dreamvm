//! OTP `rpc:call` / `rpc:cast` sans-io state machine.
//!
//! A single state machine, [`Rpc`], that encodes typed
//! `rpc:call(Node, M, F, A)` and `rpc:cast(Node, M, F, A)` requests into
//! the [`rizer_erldist::DistMessage`] shape `rizer-erldist` already
//! understands, and matches inbound [`rizer_erldist::DistEvent`] reply
//! messages back to the pending caller. Owns no sockets, no timers, no
//! runtime; the synchronous adapter (`rizer-erldist-blocking`, phase 4)
//! is what drives the underlying connection.
//!
//! See `docs/crates/rizer-rpc.md` for full scope, performance budget,
//! test strategy, wire-format references, and open questions.
//!
//! Layer 4 same-layer DAG above `rizer-erldist` per ADR 0009; sans-io per
//! ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod identity;
mod state;

pub use error::RpcEncodeError;
pub use identity::LocalCaller;
pub use state::{PendingId, Rpc, Status};
