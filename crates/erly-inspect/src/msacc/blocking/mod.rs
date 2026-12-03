//! Blocking client for OTP microstate accounting (`msacc`) snapshots.
//!
//! Connect to a BEAM node over the Erlang distribution protocol and call
//! `msacc:available/0`, `msacc:start/1`, and `msacc:stats/0` with typed
//! results. Each method is a synchronous round-trip; the client owns the
//! dist connection.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_inspect::msacc::blocking::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole, MsaccClient,
//! };
//! use erly_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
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
//!
//! ## Background
//!
//! Microstate accounting (msacc) is an OTP feature that records, per
//! scheduler thread, how much time is spent in each low-level state
//! (allocation, garbage collection, port I/O, scheduler sleep, and so
//! on). `msacc:start(Tmo)` enables accounting, blocks the caller for
//! `Tmo` milliseconds, then disables it; `msacc:stats/0` returns the
//! counters accumulated so far as a list of per-thread maps. Useful for
//! profiling a BEAM workload from outside the VM.
//!
//! This crate is the blocking sibling in the msacc family. The sans-io
//! codec (`erly_trace::msacc`) owns the term-to-typed-value parser; this crate
//! owns the connection lifecycle and the request/reply round-trip. You
//! call `MsaccClient::connect`, invoke methods, and get typed
//! [`MsaccData`] values back without hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, msacc, start, [100])` followed by
//! `rpc:call(Node, msacc, stats, [])` from an Erlang shell, except the
//! reply is typed ([`MsaccData`] rather than a raw list of maps).
//!
//! ## Main entry points
//!
//! - `MsaccClient` (feature `blocking`) - the client handle. Construct
//!   via `MsaccClient::connect` (standalone) or
//!   `MsaccClient::with_adapter` (pre-existing transport).
//! - `available` - probe whether the remote node has microstate
//!   accounting available.
//! - `sample(duration)` - run `msacc:start(duration)`, then read
//!   `msacc:stats/0`, and return the typed snapshot.
//! - `stats` - read the current counters without starting a window.
//! - `close` - shut down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`MsaccData`], [`MsaccThread`], [`MsaccCounter`],
//! etc.) are re-exported so you do not need a separate `erly-msacc`
//! dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-msacc` - the sans-io codec that parses `msacc:stats/0` replies
//!   into typed values. Use directly if you drive your own transport.
//! - `erly-msacc-tokio` - async tokio sibling with the same API shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client drives its dist connection synchronously on
//! the calling thread; each method call blocks until the reply arrives
//! or the configured timeout expires. `MsaccClient` is not `Clone`;
//! share it via `Arc<Mutex<>>` if multiple callers need access. For
//! `sample(duration)` the effective
//! round-trip deadline is the configured timeout plus `duration`,
//! because the remote BIF blocks for that long.
#[cfg(feature = "blocking")]
mod client;
#[cfg(feature = "blocking")]
mod error;
mod wire;

#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::Adapter;
#[cfg(feature = "blocking")]
pub use client::MsaccClient;
#[cfg(feature = "blocking")]
pub use error::MsaccClientError;

// Re-export erly-msacc public types so callers get the full typed
// output without needing a direct dep on erly-msacc.
pub use crate::deps::erly_msacc::{
    MsaccCounter, MsaccData, MsaccKind, MsaccState, MsaccThread, MsaccThreadType,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::ConnectOptions;

// Re-export the term and rpc-marker types carried by public error
// variants (`BadRpc { reason }`, `UnexpectedReply { term }`,
// `MsaccError::Etf`, `SpawnNotNegotiated`, `ZeroCreation`) so callers
// need no direct `erly-etf` / `erly-dist` dependency.
pub use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::{DecodeError, Term};

// The connection machinery a caller composes with, plus the codec error
// `MsaccClientError::Decode` sources: `DistConnection` is
// `MsaccClient`'s default adapter, `with_adapter` takes an `Rpc`, and
// `connect` a `NodeName`.
#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::{DistBlockingError, DistConnection};
pub use crate::deps::erly_msacc::MsaccError;
pub use crate::deps::erly_rpc::Rpc;
pub use erly_symbols::NodeName;

/// Internal encoding helpers and probe seams, exposed for tests only.
///
/// Production callers should not depend on this module: shape and
/// signatures may change without notice.
#[doc(hidden)]
pub mod _internals {
    #[cfg(feature = "blocking")]
    pub use crate::deps::erly_rpc_blocking::DEFAULT_RPC_TIMEOUT;
    #[cfg(feature = "blocking")]
    pub use crate::msacc::blocking::client::{duration_to_ms, sample_start_timeout};
    pub use crate::msacc::blocking::wire::{
        RpcEnvelope, encode_available_call, encode_start_call, encode_stats_call,
    };
}
