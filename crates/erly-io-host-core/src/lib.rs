//! Substrate-generic `io_protocol` group-leader host for the BEAM distribution
//! protocol.
//!
//! `erly-io-host-core` is the runtime-neutral core of the `erly-io-host`
//! family. It provides [`IoHost<M, S>`] -- an io_protocol group-leader host
//! generic over any [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) --
//! together with [`IoSink`], [`IoRequest`], and [`IoHostError`].
//!
//! BYO-substrate runtimes (DREAM) consume this crate directly. The thin
//! runtime bridges (`erly-io-host-blocking`, `erly-io-host-tokio`) wrap it
//! for `erly-node-blocking` and `erly-node-tokio` consumers.
//!
//! See `docs/crates/erly-io-host-core.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly-node-substrate` (layer 6); **never bound to a concrete Node**.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod protocol;

pub use error::IoHostError;
pub use host::{IoHost, IoSink};
pub use protocol::IoRequest;
