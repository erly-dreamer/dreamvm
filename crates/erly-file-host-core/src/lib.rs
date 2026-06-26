//! Substrate-generic local file-server host (runtime-neutral core).
//!
//! `erly-file-host-core` is the server-side counterpart to `erly-file`:
//! where `erly-file` lets a Rust tool *call out* to a remote BEAM node's
//! `file` module, this crate lets a Rust-side BEAM node *be* the thing that
//! answers `file:` / `prim_file:` requests against its own local filesystem.
//!
//! The host is generic over [`erly_node_substrate::NodeSubstrate`] (ADR 0034)
//! and is never bound to a concrete `erly-node`. BYO-runtime consumers
//! (e.g. DREAM) implement `NodeSubstrate` once and get the file host for free.
//!
//! ## Quick start
//!
//! ```ignore
//! use erly_file_host_core::{FileHost, FileHostConfig, FileRoot};
//!
//! let root = FileRoot::new(std::path::PathBuf::from("/srv/beam"));
//! let config = FileHostConfig::default(); // read-only
//! let mut host = FileHost::with_substrate(&mut substrate, root, config)?;
//!
//! // In the drive loop:
//! host.handle_event(&mut substrate, event)?;
//! ```
//!
//! See `docs/crates/erly-file-host-core.md` for full scope, design notes,
//! and out-of-scope classification.
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Generic over
//! `erly_node_substrate::NodeSubstrate` (ADR 0034); never bound to a concrete
//! Node. Shared by `erly-file-host-blocking` / `erly-file-host-tokio` and
//! consumed directly by BYO-substrate runtimes (DREAM).

// `deny` (not `forbid`) so the single audited libc FFI in `fs_ops`
// (`broken_down_time`, the `gmtime_r` / `localtime_r` call that renders
// `{time, local | universal}` calendar tuples) can carry a precisely-scoped
// `#[allow(unsafe_code)]`. Every other module stays unsafe-free.
#![deny(unsafe_code)]
#![warn(missing_docs)]

mod config;
mod device;
mod encoding;
mod error;
pub mod fs_ops;
mod host;
pub mod posix;
mod request;

pub use config::{FileHostConfig, FileRoot};
pub use device::apply_result_message;
pub use error::FileHostError;
pub use host::FileHost;
