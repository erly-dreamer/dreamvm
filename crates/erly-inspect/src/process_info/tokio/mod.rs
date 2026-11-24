//! Async tokio client for `erlang:process_info/1,2` and
//! `erlang:processes/0`.
//!
//! The async counterpart of `erly-process-info-blocking`. Wraps the same
//! sans-io codec ([`crate::process_info`]) and exposes the same typed API,
//! but each method is `async fn` driven over a tokio dist adapter.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::process_info::Item;
//! use erly_inspect::process_info::tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     ProcessInfoTokioClient,
//! };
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
//! let client = ProcessInfoTokioClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! let pids = client.list_processes().await?;
//! for pid in pids.into_iter().take(10) {
//!     let items = vec![Item::Status, Item::Memory, Item::MessageQueueLen];
//!     if let Some(info) = client.info_items(pid, &items).await? {
//!         eprintln!(
//!             "status={:?} memory={:?}b",
//!             info.status, info.memory,
//!         );
//!     }
//! }
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This crate mirrors `erly-process-info-blocking` method-for-method.
//! The difference is runtime: the blocking client owns a thread and
//! blocks on each call; this client drives the same codec over a tokio
//! task and awaits each call. Use this when your application is already
//! tokio-based and you want non-blocking BEAM introspection.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call/4` from inside a GenServer, where the caller's process is
//! free to handle other messages while the RPC is in flight.
//!
//! ## Main entry points
//!
//! - [`ProcessInfoTokioClient`] - the async client handle. Construct via
//!   [`ProcessInfoTokioClient::connect`] (standalone) or
//!   [`ProcessInfoTokioClient::with_adapter`] (pre-existing transport).
//! - [`ProcessInfoTokioClient::info`] - the default item set
//!   (`process_info/1`).
//! - [`ProcessInfoTokioClient::info_items`] - an explicit item subset
//!   (`process_info/2`).
//! - [`ProcessInfoTokioClient::list_processes`] - enumerate every live
//!   pid (`processes/0`).
//! - [`ProcessInfoTokioClient::process_flag_save_calls`] - set the
//!   `save_calls` flag on an explicit peer-local pid (`process_flag/3`),
//!   returning its previous value.
//! - `close` - async shutdown.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types are re-exported from [`crate::process_info`] so you do
//! not need a separate dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-process-info-blocking` - blocking sibling with the same API
//!   shape.
//! - `erly-process-info` - the sans-io codec shared by both clients.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public
//! async methods are cancellation-safe: dropping the future leaves the
//! client state consistent, though a cancellation mid-call may leave
//! the peer-side process with an in-flight request that will
//! eventually time out.
// Mirrors the codec crate: `ProcessInfoTokioClientError::DecodeItem` holds an
// `Item` that may carry an arbitrary `Term`. See the codec's lib.rs for the rationale.
#![allow(clippy::result_large_err)]

mod client;
mod error;

pub use crate::deps::erly_erldist::AsyncAdapter;
pub use client::ProcessInfoTokioClient;
pub use error::ProcessInfoTokioClientError;

// Re-export the sans-io sibling's typed shapes so live-client callers
// do not need a second dep just to name `ProcessInfo`, `Item`, etc.
//
// `LastCall` is here because it is the payload of `LastCalls::Enabled`:
// without it a caller cannot match the entries out of the `last_calls`
// result this crate hands back.
pub use crate::process_info::{
    BinaryRef, DictionaryEntry, GarbageCollection, Item, LastCall, LastCalls, LinkTarget,
    MaxHeapSize, MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo,
    ProcessInfoError, ProcessPriority, ProcessStatus, StackFrame, StackFrameArity, Suspending,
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
pub use erly_symbols::{NodeName, Pid};

// Re-export `ShutdownResult` so callers of `close()` can name the type
// without adding `erly-rpc-tokio` as a direct dep.
// Re-export `ClosedReason` so callers pattern-matching `NodeDown { reason }`
// can name the type without a second import.
pub use crate::deps::erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `SpawnNotNegotiated(_)` can name the type without adding `erly-rpc` as a
// direct dep.
pub use crate::deps::erly_rpc::SpawnNotNegotiated;
