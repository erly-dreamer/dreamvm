//! Blocking client for OTP's call-count profiler (`cprof`).
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! drives `cprof:start/*`, `cprof:pause/*`, `cprof:analyse/*`,
//! `cprof:stop/0`, and `cprof:restart/0` with typed results. Owns the
//! dist connection; each
//! method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use std::time::Duration;
//! use erly_inspect::cprof::blocking::{
//!     ConnectOptions, CprofClient, CprofScope, DFlags, HandshakeIdentity,
//!     HandshakeRole,
//! };
//! use erly_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = CprofClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! // One-shot measurement window: start, sleep on the remote, analyse, stop.
//! let analysis = client.sample(
//!     &CprofScope::All,
//!     Duration::from_millis(200),
//! ).unwrap();
//! eprintln!("total calls: {}", analysis.total_call_count());
//!
//! // Or drive the steps individually for longer profiling passes.
//! let my_mod = Atom::known("my_module");
//! client.start(&CprofScope::Module(my_mod.clone())).unwrap();
//! // ... trigger work on the remote ...
//! let next = client.analyse_module(&my_mod, 1).unwrap();
//! client.stop().unwrap();
//! eprintln!("total calls: {}", next.total_call_count());
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! `cprof` is Erlang/OTP's call-count profiler. While counters are
//! active it bumps a per-function counter on every call, with near-zero
//! runtime overhead and no timing or call-graph data. This crate is the
//! blocking sibling in the cprof family: this crate owns the request
//! builders (`cprof::blocking::wire`), the connection lifecycle, and the
//! request/reply round-trip; `erly_trace::cprof` (the `erly-trace`
//! crate) owns the analyse-reply parser.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, cprof, start, [])` from an Erlang shell, then
//! `timer:sleep/1`, then `cprof:analyse/0`, except the reply is typed
//! ([`CprofAnalysis`] rather than a raw Erlang term).
//!
//! For async profiling use `erly_inspect::cprof::tokio` (feature
//! `tokio`). For a custom transport or pooling, implement the
//! [`Adapter`](crate::cprof::blocking::Adapter) trait and construct the
//! client via [`CprofClient::with_adapter`]; parse recorded
//! `cprof:analyse` output offline with `erly_trace::cprof`.
//!
//! ## Main entry points
//!
//! - [`CprofClient`] - the client handle. Construct via
//!   [`CprofClient::connect`] (standalone TCP) or
//!   [`CprofClient::with_adapter`] (pre-existing transport).
//! - [`CprofClient::sample`] - ergonomic one-shot measurement window
//!   (start, sleep on the remote, analyse, stop).
//! - [`CprofClient::start`] / [`CprofClient::pause`] /
//!   [`CprofClient::analyse`] / [`CprofClient::analyse_limit`] /
//!   [`CprofClient::analyse_module`] / [`CprofClient::stop`] /
//!   [`CprofClient::stop_scoped`] / [`CprofClient::restart`] /
//!   [`CprofClient::restart_scoped`] - fine-grained controls for
//!   multi-step passes.
//! - [`CprofScope`] - the argument vocabulary for `cprof:start/*`.
//! - `close` / `set_rpc_timeout` / `rpc_timeout` - connection and
//!   timeout control.
//!
//! The codec types ([`CprofAnalysis`], [`CprofModule`], [`CprofError`])
//! are re-exported so you do not need a direct `erly-trace` dependency
//! for the common cases.
//!
//! ## Related crates
//!
//! - `erly-trace` (`cprof` module) - the sans-io codec. Use directly if
//!   you drive your own transport or parse recorded `cprof:analyse`
//!   output offline.
//! - `erly_inspect::cprof::tokio` - async tokio sibling with the same
//!   API shape (feature `tokio`).
//!
//! ## Runtime stance
//!
//! Blocking. The client drives its dist connection synchronously on the
//! calling thread; each method call blocks until the reply arrives or
//! the configured timeout expires. [`CprofClient`] is not `Clone`;
//! share it via `Arc<Mutex<>>` if multiple callers need access.
#[cfg(feature = "blocking")]
mod client;
#[cfg(feature = "blocking")]
mod error;
mod scope;
mod wire;

#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::Adapter;
#[cfg(feature = "blocking")]
pub use client::CprofClient;
#[cfg(feature = "blocking")]
pub use error::CprofClientError;
pub use scope::CprofScope;
pub use wire::WireEncodeError;

// Re-export erly-trace cprof public types so callers get the full typed
// output without needing a direct dep on erly-trace.
pub use crate::deps::erly_cprof::{CprofAnalysis, CprofError, CprofFunction, CprofModule};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::ConnectOptions;

// Re-export the term, identity, and rpc-marker types carried by public
// fields and error variants (`BadRpc { reason }`, `UnexpectedReply
// { term }`, `CprofError::Etf`, `CprofScope::Module`,
// `CprofFunction::mfa`, `SpawnNotNegotiated`, `ZeroCreation`) so callers
// pattern-matching them need no direct `erly-etf` / `erly-symbols` /
// `erly-dist` dependency.
pub use crate::deps::erly_rpc::{SpawnNotNegotiated, ZeroCreation};
pub use erly_etf::{DecodeError, Term};
pub use erly_symbols::{Atom, Mfa};

// The connection machinery a caller composes with: `DistConnection` is
// `CprofClient`'s default adapter, `with_adapter` takes an `Rpc`,
// `connect` a `NodeName`, and `CprofClientError::Connect` carries the
// dist error.
#[cfg(feature = "blocking")]
pub use crate::deps::erly_erldist_blocking::{DistBlockingError, DistConnection};
pub use crate::deps::erly_rpc::Rpc;
pub use erly_symbols::NodeName;

/// Internal encoding helpers and probe seams.
///
/// Used by this crate's blocking and Tokio clients, and exposed so
/// integration tests can drive the same seams. Not a supported
/// surface: shape and signatures may change without notice.
#[doc(hidden)]
pub mod _internals {
    pub use crate::cprof::blocking::wire::{
        RpcEnvelope, encode_analyse0_call, encode_analyse1_call, encode_analyse2_call,
        encode_pause_call, encode_restart_call, encode_restart_scoped_call, encode_sleep_call,
        encode_start_call, encode_stop_call, encode_stop_scoped_call,
    };
    #[cfg(feature = "blocking")]
    pub use crate::deps::erly_rpc_blocking::DEFAULT_RPC_TIMEOUT;

    /// Compute the per-call timeout for the `timer:sleep/1` leg of `sample`.
    pub fn sample_sleep_timeout(duration: std::time::Duration) -> std::time::Duration {
        std::time::Duration::from_secs(5).saturating_add(duration)
    }

    /// Convert a `Duration` to milliseconds, rounding up so any non-zero
    /// duration produces a non-zero ms value.
    pub fn duration_to_ms(d: std::time::Duration) -> u64 {
        let ms_u128 = d.as_nanos().div_ceil(1_000_000);
        if ms_u128 > u64::MAX as u128 {
            u64::MAX
        } else {
            ms_u128 as u64
        }
    }
}
