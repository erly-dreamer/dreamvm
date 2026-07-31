//! Substrate-generic decode and envelope-build logic for inbound
//! `erpc:call` / `erpc:cast` spawn requests.
//!
//! [`decode_erpc_request`] classifies an inbound `SPAWN_REQUEST` whose MFA
//! is `erpc:execute_call/4` or `erpc:execute_cast/3` into a typed
//! [`DecodedRequest`]. The [`build_outcome_term`] family turns a handler
//! [`ErpcOutcome`] into the OTP erpc exit-reason tuple the caller's
//! `erpc:call` unwraps.
//!
//! This crate holds the runtime-neutral half of the `erly-erpc-host`
//! family so the blocking and tokio bridges share one decode and
//! envelope path. The bridges own the runtime-specific dispatch
//! (crossbeam thread pool or `tokio::spawn`); everything that does
//! not depend on the runtime lives here.
//!
//! ## Related crates
//!
//! - `erly-erpc-host-blocking` - the blocking bridge (crossbeam thread pool).
//! - `erly-erpc-host-tokio` - the tokio bridge (`tokio::spawn`).
//! - `erly-node-substrate` - the [`NodeSubstrate`](erly_node_substrate::NodeSubstrate)
//!   trait both bridges drive.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod call;
mod decode;
mod outcome;

pub use call::ErpcCall;
pub use decode::{DecodedRequest, build_outcome_term, build_panic_term, decode_erpc_request};
pub use outcome::ErpcOutcome;

// The workspace vocabulary this crate's own public surface hands back,
// re-exported so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_node_substrate::SpawnRequest;
pub use erly_symbols::{Atom, Pid, Ref};
