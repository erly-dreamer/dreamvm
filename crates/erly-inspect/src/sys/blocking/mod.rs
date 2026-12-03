//! Blocking client for OTP `sys` queries and mutations.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and calls
//! `sys` module operations with typed results. Owns the dist connection;
//! each method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::sys::blocking::{
//!     SysClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_inspect::sys::name_local;
//! use erly_symbols::{Atom, NodeName};
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client = SysClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! // `kernel_sup` is a stock OTP gen_server implementing both `get_status`
//! // and `get_state` (special processes like `code_server` reject `get_state`).
//! let name = name_local(Atom::known("kernel_sup"));
//!
//! let status = client.get_status(name.clone()).unwrap();
//! eprintln!("module={} state={:?}", status.module.as_str(), status.sys_state);
//!
//! let state = client.get_state(name).unwrap();
//! eprintln!("state={state:?}");
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking sibling in the `sys` family. The sans-io codec
//! ([`crate::sys`]) owns the wire shapes and reply parsers; this crate owns the
//! connection lifecycle and the request/reply round-trip. You call
//! [`SysClient::connect`], invoke methods, and get typed values back without
//! hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, sys, get_status, [Name])` from an Erlang shell,
//! except the reply is typed (a [`SysStatus`] struct rather than a nested
//! proplist).
//!
//! If you need full protocol control (custom transport, pooling, etc.), use
//! the [`crate::sys`] codec directly.
//!
//! ## Main entry points
//!
//! - [`SysClient`] - the client handle. Construct via
//!   [`SysClient::connect`] (standalone) or [`SysClient::with_adapter`]
//!   (pre-existing transport).
//! - `get_status`, `get_state`, `get_log` - introspection queries.
//! - `trace`, `trace_with_timeout` - event-printing controls.
//! - `log`, `statistics` - debug-state control and retrieval.
//! - `suspend`, `resume` - process suspension and resumption.
//! - `terminate` - orders the target process to exit.
//! - `no_debug` - cancels all debugging for the target process.
//! - `change_code` - hot-code-swap via `Module:system_code_change/4`.
//! - `remove` - removes a previously-installed debug function by `FuncId`.
//! - `get_status_many` - sequential `get_status` over owned names, one
//!   `Result` per name.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`SysStatus`], [`Statistics`], etc.) are re-exported
//! for the common cases.
//!
//! ## Related modules
//!
//! - [`crate::sys`] - the sans-io codec. Use directly if you drive your
//!   own transport.
//!
//! ## Runtime stance
//!
//! Blocking. The client drives its dist connection synchronously on the
//! calling thread; each method call blocks until the reply arrives or the
//! configured timeout expires. [`SysClient`] is not `Clone`; share it via
//! `Arc<Mutex<>>` if multiple callers need access.
mod client;
mod error;

pub use crate::deps::erly_erldist_blocking::Adapter;
pub use client::SysClient;
pub use error::SysClientError;

// Re-export the sans-io sibling's typed shapes so blocking-client callers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment. The codec's `encode_*` / `parse_*` functions
// and the `name_local` / `name_pid` term builders are not forwarded:
// reaching for them means using the `crate::sys` codec module
// deliberately.
//
// `DateTime` is here because it is the type of `Statistics::start_time`
// and `Statistics::current_time`: without it a caller cannot name a
// field of the `StatisticsReply` this crate hands back.
pub use crate::sys::{
    DateTime, LogFlag, LogReply, Statistics, StatisticsFlag, StatisticsReply, SysError, SysState,
    SysStatus, SysTimeout, TermDescription, TraceFlag,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::{Atom, NodeName};
