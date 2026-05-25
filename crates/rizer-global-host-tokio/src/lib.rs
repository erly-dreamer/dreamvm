//! Local `global` name registry hosted by `rizer-node-tokio`.
//!
//! [`GlobalHost`] maintains a local name registry in the style of OTP's
//! `global` module. It supports `register_name`, `unregister_name`,
//! `whereis_name`, and `send` on the local node.
//!
//! # Local-only limitation
//!
//! The full OTP `global` protocol maintains a cluster-wide registry via a
//! distributed lock-set protocol. This crate is local-node only. See
//! `docs/crates/rizer-global-host-tokio.md` Out-of-scope for the deferred
//! trigger.
//!
//! # Drive loop
//!
//! ```ignore
//! use rizer_global_host_tokio::GlobalHost;
//!
//! let node = Node::new(config)?;
//! let mut global = GlobalHost::new();
//!
//! let name = atom("my_service");
//! let (pid, _mb) = node.spawn_local(opts).await;
//! global.register_name(name, pid)?;
//!
//! // Look up:
//! let found = global.whereis_name(&name);
//! ```
//!
//! Layer 8 per `crates/xtask/src/main.rs::layer_map`. Depends on
//! `rizer-node-tokio` (layer 7). See
//! `docs/crates/rizer-global-host-tokio.md` for full scope.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod error;
mod host;

pub use error::GlobalHostError;
pub use host::GlobalHost;
