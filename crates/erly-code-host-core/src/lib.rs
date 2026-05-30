//! Substrate-generic `code_server` host for the BEAM distribution protocol.
//!
//! `erly-code-host-core` is the runtime-neutral core of the `erly-code-host`
//! family. It provides [`CodeHost<M>`] -- a `code_server` host generic over
//! any [`NodeSubstrate`](erly_node_substrate::NodeSubstrate) -- together with
//! [`ModuleEntry`], [`CodeHostError`], and [`CodeHostEvent`].
//!
//! BYO-substrate runtimes (DREAM) consume this crate directly. The thin
//! runtime bridges (`erly-code-host-blocking`, `erly-code-host-tokio`) wrap
//! it for `erly-node-blocking` and `erly-node-tokio` consumers.
//!
//! See `docs/crates/erly-code-host-core.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly-node-substrate` (layer 6); **never bound to a concrete Node**.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod module_table;

pub use error::CodeHostError;
pub use host::{CodeHost, CodeHostEvent};
pub use module_table::ModuleEntry;
