//! erpc spawn-request handler hosted by `rizer-node-tokio`.
//!
//! See `docs/crates/rizer-erpc-host-tokio.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `rizer-node-tokio` (layer 7).
//!
//! # Status
//!
//! Mode A scaffolding only -- the handler returns
//! `Reply(default_refused())` until the async-acceptor unblock in
//! `rizer-erldist-tokio` enables Mode B/C participation. The pending
//! map and result-channel plumbing are structurally correct and will
//! pivot to `Defer(handle)` once inbound spawn requests reach the
//! tokio node. See `docs/process/plan.md` "Wave 2 / Wave 6" follow-up.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod call;
mod error;
mod host;

pub use call::ErpcCall;
pub use error::ErpcHostError;
pub use host::{ErpcEvent, ErpcHost};
