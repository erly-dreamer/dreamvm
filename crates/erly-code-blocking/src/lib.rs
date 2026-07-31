//! Blocking client for OTP `code` queries and mutations.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! calls `code` BIFs with typed results. Owns the dist connection;
//! each method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_code_blocking::{
//!     CodeClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_symbols::Atom;
//! use erly_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = CodeClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let modules = client.all_loaded().unwrap();
//! eprintln!("{} modules loaded", modules.len());
//!
//! let source = client.which(&Atom::known("lists")).unwrap();
//! eprintln!("lists source: {:?}", source);
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking sibling in the `code` family. The sans-io
//! codec ([`erly_code`]) owns the wire shapes and reply parsers; this
//! crate owns the connection lifecycle and the request/reply round-trip.
//! You call [`CodeClient::connect`], invoke methods, and get typed
//! values back without hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, code, all_loaded, [])` from an Erlang shell,
//! except the reply is typed (`Vec<ModuleEntry>` rather than a raw list
//! of `{Module, Loaded}` tuples).
//!
//! If you need async rather than blocking, use `erly-code-tokio`. If
//! you need full protocol control (custom transport, pooling, etc.),
//! use the [`erly_code`] codec directly.
//!
//! ## Main entry points
//!
//! - [`CodeClient`] - the client handle. Construct via
//!   [`CodeClient::connect`] (standalone) or
//!   [`CodeClient::with_adapter`] (pre-existing transport).
//! - **Query methods**: `all_loaded`, `which`, `module_status`,
//!   `module_status_all`, `get_path`, `get_mode`, `where_is_file`,
//!   `is_loaded`, `get_object_code`, `get_doc`, `get_doc_with_sources`,
//!   `modified_modules`, `get_debug_info`, `module_md5`, `get_chunk`,
//!   `clash`.
//! - **Mutation methods**: `purge` (kills processes still running old
//!   code), `soft_purge` (refuses to purge when a process is still on
//!   the old version; returns `SoftPurgeResult::BlockedByProcess`),
//!   `add_path` / `add_patha` / `add_pathz`, bulk `add_paths` /
//!   `add_pathsa` / `add_pathsz`, `del_path` / `del_paths`, `set_path`,
//!   `replace_path` / `replace_path_cache`, `clear_cache`, `load_file`,
//!   `load_abs` / `load_abs2`, `load_binary`, `ensure_loaded`,
//!   `atomic_load`, `ensure_modules_loaded`, `delete`.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`erly_code::ModuleEntry`], [`erly_code::ModuleSource`],
//! [`erly_code::ModuleStatus`], [`erly_code::PurgeResult`], etc.) are
//! re-exported so you do not need a separate `erly-code` dependency for
//! the common cases.
//!
//! ## Related crates
//!
//! - `erly-code` - the sans-io codec. Use directly if you drive your
//!   own transport.
//! - `erly-code-tokio` - async tokio sibling with the same API shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call
//! blocks until the reply arrives or the configured timeout expires.
//! [`CodeClient`] is not `Clone`; share it via `Arc<Mutex<>>` if
//! multiple callers need access.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::CodeClient;
pub use erly_erldist_blocking::Adapter;
pub use error::CodeClientError;

// Re-export the sans-io sibling's public surface so blocking-client callers
// do not need a second dep just to name `CodeError`, `ModuleEntry`, etc.
// Per ADR 0017's API-stability commitment.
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
pub use erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_rpc::{Rpc, ZeroCreation};
pub use erly_symbols::{Atom, NodeName};
