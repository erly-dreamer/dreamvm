//! Async tokio client for OTP `code` server queries and mutations.
//!
//! The async counterpart of `crate::code::blocking`. Wraps the same sans-io
//! codec ([`crate::code`]) and exposes the same typed API, but each method
//! is `async fn` driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::code::tokio::{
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
//! let client = CodeTokioClient::connect(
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
//! This crate mirrors `crate::code::blocking` method-for-method. The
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
//! - **Mutation methods** (all `async`): `purge` (kills processes holding a
//!   direct reference to the old code), `soft_purge` (refuses to purge while
//!   a process still holds such a reference; returns
//!   `SoftPurgeResult::BlockedByProcess`),
//!   `add_path` / `add_patha` / `add_pathz`, bulk `add_paths` /
//!   `add_pathsa` / `add_pathsz`, `del_path` / `del_paths`, `set_path`,
//!   `replace_path` / `replace_path_cache`, `clear_cache`, `load_file`,
//!   `load_abs` / `load_abs2`, `load_binary`, `ensure_loaded`,
//!   `atomic_load`, `ensure_modules_loaded`, `delete`.
//! - `close` - async shutdown.
//!
//! The codec types are re-exported from [`crate::code`] so you do not need
//! a separate dependency for the common cases.
//!
//! ## Related modules
//!
//! - `crate::code::blocking` - blocking sibling with the same API
//!   (feature `blocking`).
//! - [`crate::code`] - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public async
//! methods are cancellation-safe locally: dropping the future leaves the
//! client state consistent, and the driver retires the pending call so a
//! late reply is discarded instead of surfacing. Cancellation does not
//! reach the peer: OTP has no remote cancellation, so a request that was
//! already sent may still be executing there. It may complete later (the
//! mutation then lands) or never complete at all (for example when a
//! peer-side `-on_load` hook waits on a message that never arrives).
//! Treat a dropped call as having unknown peer-side state.
mod client;
mod error;

pub use crate::deps::erly_erldist::AsyncAdapter;
pub use client::CodeTokioClient;
pub use error::CodeTokioClientError;

// Re-export the sans-io sibling's typed shapes so callers do not need a
// second dep just to name `CodeError`, `ModuleEntry`, etc. The codec's
// `encode_*` / `parse_*` functions are not forwarded: driving the codec by
// hand means importing them from the [`crate::code`] module deliberately.
pub use crate::code::{
    AddPathOutcome, AtomicLoadErrorReason, AtomicLoadItem, AtomicLoadOutcome, CodeError, CodeMode,
    DebugInfo, DelPathOutcome, DeleteResult, DocOutcome, DocSource, EnsureModulesLoadedOutcome,
    LoadErrorReason, LoadOutcome, ModuleEntry, ModuleSource, ModuleStatus, ObjectCode, PathCache,
    PathNameOrDir, PurgeResult, ReplacePathOutcome, SetPathOutcome, SoftPurgeResult,
    TermDescription,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-dist`
// as a direct dep.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `CodeTokioClientError::SpawnNotNegotiated` can name the type without
// adding `erly-dist` as a direct dep.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;
