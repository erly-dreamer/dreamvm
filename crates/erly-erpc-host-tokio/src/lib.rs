//! erpc spawn-request handler hosted by `erly-node-tokio`.
//!
//! See `docs/crates/erly-erpc-host-tokio.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `erly-node-tokio` (layer 7).
//!
//! # Status
//!
//! Mode A scaffolding only -- the handler returns
//! `Reply(default_refused())` until `erly-node-tokio` enables Mode B/C
//! participation. The pending map and result-channel plumbing are
//! structurally correct and will pivot to `Defer(handle)` once inbound
//! spawn requests reach the tokio node. See `docs/process/plan.md`.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod call;
mod error;
mod host;

pub use call::ErpcCall;
pub use error::ErpcHostError;
pub use host::{ErpcEvent, ErpcHost};
