//! Async tokio client for `erlang:process_info/1,2` and `erlang:processes/0`.
//!
//! The async counterpart of `erly-process-info-blocking`. Wraps the same
//! sans-io codec (`erly-process-info`) via `AsyncClient` from `erly-rpc-tokio`.
//!
//! See `docs/crates/erly-process-info-tokio.md` for scope, DoD, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-tokio` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
// Mirrors the codec crate: `ProcessInfoTokioClientError::DecodeItem` holds an
// `Item` that may carry an arbitrary `Term`. See the codec's lib.rs for the rationale.
#![allow(clippy::result_large_err)]

mod client;
mod error;

pub use client::ProcessInfoTokioClient;
pub use erly_erldist::AsyncAdapter;
pub use error::ProcessInfoTokioClientError;

// Re-export the sans-io sibling's typed shapes so live-client consumers
// do not need a second dep just to name `ProcessInfo`, `Item`, etc.
pub use erly_process_info::{
    BinaryRef, DictionaryEntry, GarbageCollection, Item, LastCalls, LinkTarget, MaxHeapSize,
    MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo, ProcessInfoError,
    ProcessPriority, ProcessStatus, RpcEnvelope, StackFrame, StackFrameArity, Suspending,
    TermDescription,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::ConnectOptions;

// Re-export `ShutdownResult` so consumers of `close()` can name the type
// without adding `erly-rpc-tokio` as a direct dep.
// Re-export `ClosedReason` so consumers pattern-matching `NodeDown { reason }`
// can name the type without a second import.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};
