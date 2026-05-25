//! code_server host crate for `rizer-node-tokio`.
//!
//! See `docs/crates/rizer-code-host-tokio.md` for full scope.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `rizer-node-tokio` (layer 7).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;
mod module_table;

pub use error::CodeHostError;
pub use host::{CodeHost, CodeHostEvent};
pub use module_table::ModuleEntry;
