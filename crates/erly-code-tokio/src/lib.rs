//! Async tokio client for OTP `code` server queries and mutations.
//!
//! The async counterpart of `erly-code-blocking`. Wraps the same sans-io
//! codec ([`erly_code`]) and exposes the same typed API, but each method
//! is `async fn` driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_code_tokio::{
//!     CodeTokioClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_symbols::Atom;
//! use erly_symbols::NodeName;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = CodeTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! for entry in client.all_loaded().await? {
//!     eprintln!("module: {:?}", entry.module);
//! }
//!
//! let source = client.which(&Atom::known("lists")).await?;
//! eprintln!("lists source: {:?}", source);
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This crate mirrors `erly-code-blocking` method-for-method. The
//! difference is runtime: the blocking client owns a thread and blocks on
//! each call; this client drives the same codec over a tokio task and
//! awaits each call. Use this when your application is already tokio-based
//! and you want non-blocking BEAM introspection.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call(Node, code, all_loaded, [])` from inside a GenServer, where
//! the caller's process is free to handle other messages while the RPC is
//! in flight.
//!
//! ## Main entry points
//!
//! - [`CodeTokioClient`] - the async client handle. Construct via
//!   [`CodeTokioClient::connect`] (standalone) or
//!   [`CodeTokioClient::with_adapter`] (pre-existing transport).
//! - **Query methods** (all `async`): `all_loaded`, `which`,
//!   `module_status`, `module_status_all`, `get_path`, `get_mode`,
//!   `where_is_file`, `is_loaded`, `get_object_code`, `get_doc`,
//!   `get_doc_with_sources`, `modified_modules`, `get_debug_info`,
//!   `module_md5`, `get_chunk`, `clash`.
//! - **Mutation methods** (all `async`): `purge` (kills processes still
//!   running old code), `soft_purge` (refuses to purge when a process is
//!   still on the old version; returns `SoftPurgeResult::BlockedByProcess`),
//!   `add_path` / `add_patha` / `add_pathz`, bulk `add_paths` /
//!   `add_pathsa` / `add_pathsz`, `del_path` / `del_paths`, `set_path`,
//!   `replace_path` / `replace_path_cache`, `clear_cache`, `load_file`,
//!   `load_abs` / `load_abs2`, `load_binary`, `ensure_loaded`,
//!   `atomic_load`, `ensure_modules_loaded`, `delete`.
//! - `close` - async shutdown.
//!
//! The codec types are re-exported from [`erly_code`] so you do not need
//! a separate dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-code-blocking` - blocking sibling with the same API.
//! - `erly-code` - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public async
//! methods are cancellation-safe: dropping the future leaves the client
//! state consistent, though a cancellation mid-call may leave the peer-side
//! code server with an in-flight request that will eventually time out.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::CodeTokioClient;
pub use erly_erldist::AsyncAdapter;
pub use error::CodeTokioClientError;

// Re-export the sans-io sibling's public surface so callers do not need a
// second dep just to name `CodeError`, `ModuleEntry`, etc.
pub use erly_code::{
    AddPathOutcome, AtomicLoadErrorReason, AtomicLoadItem, AtomicLoadOutcome, CodeError, CodeMode,
    DebugInfo, DelPathOutcome, DeleteResult, DocOutcome, DocSource, EnsureModulesLoadedOutcome,
    LoadErrorReason, LoadOutcome, ModuleEntry, ModuleSource, ModuleStatus, ObjectCode, PathCache,
    PathNameOrDir, PurgeResult, ReplacePathOutcome, RpcEnvelope, SetPathOutcome, SoftPurgeResult,
    TermDescription, encode_add_path_cache_call, encode_add_path_call, encode_add_patha_cache_call,
    encode_add_patha_call, encode_add_paths_cache_call, encode_add_paths_call,
    encode_add_pathsa_cache_call, encode_add_pathsa_call, encode_add_pathsz_cache_call,
    encode_add_pathsz_call, encode_add_pathz_cache_call, encode_add_pathz_call,
    encode_all_loaded_call, encode_atomic_load_call, encode_clash_call, encode_clear_cache_call,
    encode_del_path_call, encode_del_paths_call, encode_delete_call, encode_ensure_loaded_call,
    encode_ensure_modules_loaded_call, encode_get_chunk_call, encode_get_debug_info_call,
    encode_get_doc_call, encode_get_doc_with_sources_call, encode_get_mode_call,
    encode_get_object_code_call, encode_get_path_call, encode_is_loaded_call, encode_load_abs_call,
    encode_load_abs2_call, encode_load_binary_call, encode_load_file_call,
    encode_modified_modules_call, encode_module_md5_call, encode_module_status_all_call,
    encode_module_status_call, encode_purge_call, encode_replace_path_cache_call,
    encode_replace_path_call, encode_set_path_cache_call, encode_set_path_call,
    encode_soft_purge_call, encode_where_is_file_call, encode_which_call, parse_add_path_reply,
    parse_add_patha_reply, parse_add_pathz_reply, parse_all_loaded_reply, parse_atomic_load_reply,
    parse_bulk_path_reply, parse_clash_reply, parse_clear_cache_reply, parse_del_path_reply,
    parse_delete_reply, parse_ensure_loaded_reply, parse_ensure_modules_loaded_reply,
    parse_get_chunk_reply, parse_get_debug_info_reply, parse_get_doc_reply, parse_get_mode_reply,
    parse_get_object_code_reply, parse_get_path_reply, parse_is_loaded_reply, parse_load_abs_reply,
    parse_load_abs2_reply, parse_load_binary_reply, parse_load_file_reply,
    parse_modified_modules_reply, parse_module_md5_reply, parse_module_status_all_reply,
    parse_module_status_reply, parse_purge_reply, parse_replace_path_reply, parse_set_path_reply,
    parse_soft_purge_reply, parse_where_is_file_reply, parse_which_reply,
};

// Re-export upstream dist / connection types callers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_rpc::{Rpc, ZeroCreation};
pub use erly_symbols::{Atom, NodeName};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `CodeTokioClientError::SpawnNotNegotiated` can name the type without
// adding `erly-rpc` as a direct dep.
pub use erly_rpc::SpawnNotNegotiated;
