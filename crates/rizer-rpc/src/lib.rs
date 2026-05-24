//! OTP `rpc:call` / `rpc:cast` / `erpc:call` / `erpc:cast` sans-io state machine.
//!
//! A single state machine, [`Rpc`], that encodes typed RPC requests into the
//! [`rizer_erldist::DistMessage`] shape `rizer-erldist` already understands,
//! and matches inbound [`rizer_erldist::DistEvent`] reply messages back to
//! the pending caller. Owns no sockets, no timers, no runtime; the synchronous
//! adapter (`rizer-erldist-blocking`, phase 4) is what drives the underlying
//! connection.
//!
//! Three request families:
//!
//! - **Legacy rex path** (`call`, `block_call`, `call_with_gleader`,
//!   `block_call_with_gleader`, `cast`): routes through the `rex` gen_server
//!   via `RegSend`; reply arrives as `AliasSend` or `Send`.
//! - **Custom-target path** (`server_call`, `gen_server_call`): direct send to a
//!   named process or pid; reply shapes differ per verb.
//! - **Modern erpc path** (`erpc_call`, `erpc_call_with_options`, `erpc_cast`):
//!   routes through `SpawnRequest`; requires `DFLAG_SPAWN` negotiated at
//!   handshake. Reply arrives via `MonitorPExit` / `PayloadMonitorPExit`.
//!
//! See `docs/crates/rizer-rpc.md` for full scope, performance budget,
//! test strategy, wire-format references, and open questions.
//!
//! Layer 4 same-layer DAG above `rizer-erldist` per ADR 0009; sans-io per
//! ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod envelope;
mod error;
mod helpers;
mod identity;
mod state;

pub use envelope::RpcEnvelope;
pub use error::SpawnNotNegotiated;
pub use helpers::is_badrpc;
pub use identity::{LocalCaller, ZeroCreation};
pub use state::{ErpcOptions, ErpcReply, GenServerTarget, GleaderSlot, PendingId, Rpc, Status};
