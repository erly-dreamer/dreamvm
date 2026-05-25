//! Blocking client for `erlang:process_info/1,2` and `erlang:processes/0`.
//!
//! Pairs with the sans-io codec in `rizer-process-info` per ADR 0017:
//! the codec owns the wire shapes and decoders; this crate owns the
//! connection-driving client. A tool builder calls
//! [`ProcessInfoClient::connect`] and gets typed values back without
//! hand-assembling RPC envelopes or per-item term decoding.
//!
//! See `docs/crates/rizer-process-info-blocking.md` for full scope,
//! behavioural guarantees, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
// Mirrors the codec crate: `ProcessInfoClientError::DecodeItem` holds an
// `Item` that may carry an arbitrary `Term`. See the codec's lib.rs
// for the rationale.
#![allow(clippy::result_large_err)]

mod client;
mod error;

pub use client::ProcessInfoClient;
pub use error::ProcessInfoClientError;
pub use rizer_erldist_blocking::Adapter;

// Re-export the sans-io sibling's typed shapes so live-client consumers
// do not need a second dep just to name `ProcessInfo`, `Item`, etc.
// Per ADR 0017's API-stability commitment the surface matches the
// pre-split `rizer-process-info`.
pub use rizer_process_info::{
    BinaryRef, DictionaryEntry, GarbageCollection, Item, LastCalls, LinkTarget, MaxHeapSize,
    MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo, ProcessInfoError,
    ProcessPriority, ProcessStatus, RpcEnvelope, StackFrame, StackFrameArity, Suspending,
    TermDescription,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;
