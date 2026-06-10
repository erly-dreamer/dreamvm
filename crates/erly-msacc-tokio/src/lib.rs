//! Async tokio client for `msacc:available/0`, `msacc:start/1`
//! (windowed sample), and `msacc:stats/0`.
//!
//! The async counterpart of `erly-msacc-blocking`. A tool builder calls
//! [`MsaccTokioClient::sample`] to run a controlled measurement window and
//! get back an [`MsaccData`] value, or [`MsaccTokioClient::stats`] for an
//! instantaneous read, without hand-assembling RPC envelopes or feeding
//! raw bytes through the static parser.
//!
//! See `docs/crates/erly-msacc-tokio.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-tokio` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;
mod wire;

pub use client::MsaccTokioClient;
pub use erly_erldist::AsyncAdapter;
pub use error::MsaccTokioClientError;

// Re-export erly-msacc public types so consumers get the full typed
// output without needing a direct dep on erly-msacc.
pub use erly_msacc::{
    MsaccCounter, MsaccData, MsaccKind, MsaccState, MsaccThread, MsaccThreadType,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::ConnectOptions;

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};

/// Internal encoding helpers and probe seams, exposed for tests only.
///
/// Production consumers should not depend on this module: shape and
/// signatures may change without notice.
#[doc(hidden)]
pub mod _internals {
    pub use crate::client::{duration_to_ms, sample_start_timeout};
    pub use crate::wire::{
        RpcEnvelope, encode_available_call, encode_start_call, encode_stats_call,
    };
    pub use erly_rpc_tokio::DEFAULT_RPC_TIMEOUT;
}
