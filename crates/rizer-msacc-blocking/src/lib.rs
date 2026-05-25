//! Typed blocking wrapper over `msacc:available/0`, `msacc:start/1`
//! (windowed sample), and `msacc:stats/0`.
//!
//! A tool builder calls [`MsaccClient::sample`] to run a controlled
//! measurement window and get back an [`MsaccData`] value -- the same
//! shape `rizer-msacc` produces from a saved-to-disk capture -- or
//! [`MsaccClient::stats`] for an instantaneous read, without hand-assembling
//! RPC envelopes or feeding raw bytes through the static parser.
//!
//! See `docs/crates/rizer-msacc-blocking.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use rizer_msacc_blocking::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole, MsaccClient,
//! };
//! use rizer_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = MsaccClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default()
//! ).unwrap();
//!
//! if client.available().unwrap() {
//!     let data = client.sample(Duration::from_millis(100)).unwrap();
//!     println!("threads: {}", data.threads().len());
//!
//!     let snap = client.stats().unwrap();
//!     println!("threads (snap): {}", snap.threads().len());
//! }
//!
//! client.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;
mod wire;

pub use client::MsaccClient;
pub use error::MsaccClientError;
pub use rizer_erldist_blocking::Adapter;

// Re-export rizer-msacc public types so consumers get the full typed
// output without needing a direct dep on rizer-msacc.
pub use rizer_msacc::{
    MsaccCounter, MsaccData, MsaccKind, MsaccState, MsaccThread, MsaccThreadType,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;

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
    pub use rizer_rpc_blocking::DEFAULT_RPC_TIMEOUT;
}
