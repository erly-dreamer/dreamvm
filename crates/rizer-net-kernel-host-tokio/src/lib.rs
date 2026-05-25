//! `net_kernel` query host for `rizer-node-tokio`.
//!
//! [`NetKernelHost`] is the async counterpart of `rizer-net-kernel-host-blocking`.
//! At v0.1 `rizer-node-tokio` ships Mode A only (initiator-only; no inbound
//! connections). Inbound `net_kernel` queries from peers only arrive on
//! inbound dist connections (Mode B/C), so this crate's active surface
//! is deferred until Mode B/C lands.
//!
//! The crate ships now so:
//!
//! 1. Consumer code can depend on it unconditionally today.
//! 2. The deferred surface is documented in the scope doc with clear
//!    engineering reasons.
//! 3. The type stubs exist for the upgrade path.
//!
//! # Out of scope at v0.1
//!
//! - Classifying `NodeEvent` variants for net_kernel queries -- the tokio
//!   node does not emit them (Mode A only). Trigger: Mode B/C inbound
//!   connection support lands in `rizer-node-tokio`.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `rizer-node-tokio` (layer 7). See
//! `docs/crates/rizer-net-kernel-host-tokio.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;

pub use error::NetKernelHostError;
pub use host::NetKernelHost;
