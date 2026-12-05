//! Blocking client for OTP `code` queries and mutations.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! calls `code` functions with typed results. Owns the dist connection;
//! each method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::code::blocking::{
//!     Atom, CodeClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole, NodeName,
//! };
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
//! codec ([`crate::code`]) owns the wire shapes and reply parsers; this
//! crate owns the connection lifecycle and the request/reply round-trip.
//! You call [`CodeClient::connect`], invoke methods, and get typed
//! values back without hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, code, all_loaded, [])` from an Erlang shell,
//! except the reply is typed (`Vec<ModuleEntry>` rather than a raw list
//! of `{Module, Loaded}` tuples).
//!
//! If you need async rather than blocking, use `crate::code::tokio`
//! (enable this crate's `tokio` feature). If
//! you need full protocol control (custom transport, pooling, etc.),
//! use the [`crate::code`] codec directly.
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
//!   `replace_path`, `clear_cache`, `load_file`,
//!   `load_abs` / `load_abs2`, `load_binary`, `ensure_loaded`,
//!   `atomic_load`, `ensure_modules_loaded`, `delete`. The add, `set_path`,
//!   and `replace_path` mutations also have explicit-cache counterparts
//!   taking a [`crate::code::PathCache`] flag: `add_path_cache`,
//!   `add_patha_cache`, `add_pathz_cache`, `add_paths_cache`,
//!   `add_pathsa_cache`, `add_pathsz_cache`, `set_path_cache`, and
//!   `replace_path_cache` (`del_path` / `del_paths` have none).
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`crate::code::ModuleEntry`], [`crate::code::ModuleSource`],
//! [`crate::code::ModuleStatus`], [`crate::code::PurgeResult`], etc.) are
//! re-exported so you do not need to reach into the [`crate::code`] codec
//! module for the common cases.
//!
//! ## Related modules
//!
//! - [`crate::code`] - the sans-io codec. Use directly if you drive your
//!   own transport.
//! - `crate::code::tokio` - async tokio sibling with the same API shape
//!   (enable this crate's `tokio` feature).
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call
//! blocks until the reply arrives or the per-call timeout expires; that
//! timeout is a reply-wait budget (see [`CodeClient::rpc_timeout`]) and
//! does not cover the initial send. [`CodeClient`] is not `Clone`; share
//! it via `Arc<Mutex<>>` if multiple callers need access.
mod client;
mod error;

pub use crate::deps::erly_erldist_blocking::Adapter;
pub use client::CodeClient;
pub use error::CodeClientError;

// Re-export the sans-io sibling's typed shapes so blocking-client callers
// do not need a second import just to name `CodeError`, `ModuleEntry`, etc.
// Per ADR 0017's API-stability commitment. The codec's `encode_*` /
// `parse_*` functions are not forwarded: driving the codec by hand means
// importing them from the [`crate::code`] module deliberately.
pub use crate::code::{
    AddPathOutcome, AtomicLoadErrorReason, AtomicLoadItem, AtomicLoadOutcome, CodeError, CodeMode,
    DebugInfo, DelPathOutcome, DeleteResult, DocOutcome, DocSource, EnsureModulesLoadedOutcome,
    LoadErrorReason, LoadOutcome, ModuleEntry, ModuleSource, ModuleStatus, ObjectCode, PathCache,
    PathNameOrDir, PurgeResult, ReplacePathOutcome, SetPathOutcome, SoftPurgeResult,
    TermDescription,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName};
