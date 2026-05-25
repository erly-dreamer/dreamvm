//! Async tokio client for `msacc:available/0`, `msacc:start/1`
//! (windowed sample), and `msacc:stats/0`.
//!
//! The async counterpart of `rizer-msacc-blocking`. A tool builder calls
//! [`MsaccTokioClient::sample`] to run a controlled measurement window and
//! get back an [`MsaccData`] value, or [`MsaccTokioClient::stats`] for an
//! instantaneous read, without hand-assembling RPC envelopes or feeding
//! raw bytes through the static parser.
//!
//! See `docs/crates/rizer-msacc-tokio.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-tokio` (also layer 5) per ADR 0009.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;
mod wire;

pub use client::MsaccTokioClient;
pub use error::MsaccTokioClientError;
pub use rizer_erldist::AsyncAdapter;

// Re-export rizer-msacc public types so consumers get the full typed
// output without needing a direct dep on rizer-msacc.
pub use rizer_msacc::{
    MsaccCounter, MsaccData, MsaccKind, MsaccState, MsaccThread, MsaccThreadType,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_tokio::ConnectOptions;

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
    pub use rizer_rpc_tokio::DEFAULT_RPC_TIMEOUT;
}
