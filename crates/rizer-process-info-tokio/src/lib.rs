//! Async tokio client for `erlang:process_info/1,2` and `erlang:processes/0`.
//!
//! The async counterpart of `rizer-process-info-blocking`. Wraps the same
//! sans-io codec (`rizer-process-info`) via `AsyncClient` from `rizer-rpc-tokio`.
//!
//! See `docs/crates/rizer-process-info-tokio.md` for scope, DoD, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-tokio` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
// Mirrors the codec crate: `ProcessInfoTokioClientError::DecodeItem` holds an
// `Item` that may carry an arbitrary `Term`. See the codec's lib.rs for the rationale.
#![allow(clippy::result_large_err)]

mod client;
mod error;

pub use client::ProcessInfoTokioClient;
pub use error::ProcessInfoTokioClientError;
pub use rizer_erldist::AsyncAdapter;

// Re-export the sans-io sibling's typed shapes so live-client consumers
// do not need a second dep just to name `ProcessInfo`, `Item`, etc.
pub use rizer_process_info::{
    BinaryRef, DictionaryEntry, GarbageCollection, Item, LastCalls, LinkTarget, MaxHeapSize,
    MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo, ProcessInfoError,
    ProcessPriority, ProcessStatus, RpcEnvelope, StackFrame, StackFrameArity, Suspending,
    TermDescription,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_tokio::ConnectOptions;
