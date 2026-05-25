//! Blocking client for `code:all_loaded/0`, `code:which/1`,
//! `code:module_status/1`, `code:module_status_all/0`,
//! `code:get_path/0`, `code:get_mode/0`, `code:purge/1`, and
//! `code:soft_purge/1`.
//!
//! Pairs with the sans-io codec in `rizer-code` per ADR 0017: the
//! codec owns the wire shapes and decoders; this crate owns the
//! connection-driving client. A tool builder calls
//! [`CodeClient::connect`] and gets typed code-server information back
//! without hand-assembling RPC envelopes or per-reply term decoding.
//!
//! The eight BIFs span read-only inspection and destructive mutation.
//! `purge` and `soft_purge` are clearly labelled destructive in their
//! method doc-comments. `soft_purge` returns `SoftPurgeResult::BlockedByProcess`
//! (NOT an error) when a process is still using the old version.
//!
//! See `docs/crates/rizer-code-blocking.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_code_blocking::{CodeClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use rizer_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = CodeClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).unwrap();
//!
//! let modules = client.all_loaded().unwrap();
//! eprintln!("{} modules loaded", modules.len());
//!
//! client.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::CodeClient;
pub use error::CodeClientError;
pub use rizer_erldist_blocking::Adapter;

// Re-export the sans-io sibling's public surface so blocking-client consumers
// do not need a second dep just to name `CodeError`, `ModuleEntry`, etc.
// Per ADR 0017's API-stability commitment.
pub use rizer_code::{
    CodeError, CodeMode, ModuleEntry, ModuleSource, ModuleStatus, PurgeResult, RpcEnvelope,
    SoftPurgeResult, TermDescription, encode_all_loaded_call, encode_get_mode_call,
    encode_get_path_call, encode_module_status_all_call, encode_module_status_call,
    encode_purge_call, encode_soft_purge_call, encode_which_call, parse_all_loaded_reply,
    parse_get_mode_reply, parse_get_path_reply, parse_module_status_all_reply,
    parse_module_status_reply, parse_purge_reply, parse_soft_purge_reply, parse_which_reply,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;
