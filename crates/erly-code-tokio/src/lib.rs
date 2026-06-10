//! Async tokio client for `code:all_loaded/0`, `code:which/1`,
//! `code:module_status/1`, `code:module_status_all/0`, `code:get_path/0`,
//! `code:get_mode/0`, `code:purge/1`, and `code:soft_purge/1`.
//!
//! The async counterpart of `erly-code-blocking`. Wraps the same sans-io
//! codec (`erly-code`) via `AsyncClient` from `erly-rpc-tokio`.
//!
//! See `docs/crates/erly-code-tokio.md` for scope, DoD, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-tokio` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::CodeTokioClient;
pub use erly_erldist::AsyncAdapter;
pub use error::CodeTokioClientError;

// Re-export the sans-io sibling's public surface so consumers do not need a
// second dep just to name `CodeError`, `ModuleEntry`, etc.
pub use erly_code::{
    CodeError, CodeMode, ModuleEntry, ModuleSource, ModuleStatus, PurgeResult, RpcEnvelope,
    SoftPurgeResult, TermDescription, encode_all_loaded_call, encode_get_mode_call,
    encode_get_path_call, encode_module_status_all_call, encode_module_status_call,
    encode_purge_call, encode_soft_purge_call, encode_which_call, parse_all_loaded_reply,
    parse_get_mode_reply, parse_get_path_reply, parse_module_status_all_reply,
    parse_module_status_reply, parse_purge_reply, parse_soft_purge_reply, parse_which_reply,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::ConnectOptions;

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};
