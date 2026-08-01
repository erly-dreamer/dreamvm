//! Blocking client for OTP `sys` queries and mutations.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and calls
//! `sys` BIFs with typed results. Owns the dist connection; each method is a
//! synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_sys_blocking::{
//!     SysClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//! };
//! use erly_sys::name_local;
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
//! let name = name_local(Atom::known("code_server"));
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
//! ([`erly_sys`]) owns the wire shapes and reply parsers; this crate owns the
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
//! the [`erly_sys`] codec directly.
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
//! - `get_status_many` - batched `get_status` over owned names.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`SysStatus`], [`Statistics`], etc.) are re-exported so
//! you do not need a separate `erly-sys` dependency for the common cases.
//!
//! ## Related crates
//!
//! - `erly-sys` - the sans-io codec. Use directly if you drive your own
//!   transport.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call blocks
//! until the reply arrives or the configured timeout expires. [`SysClient`]
//! is not `Clone`; share it via `Arc<Mutex<>>` if multiple callers need
//! access.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::SysClient;
pub use erly_erldist_blocking::Adapter;
pub use error::SysClientError;

// Re-export the sans-io sibling's public surface so live-client callers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment.
//
// `DateTime` is here because it is the type of `Statistics::start_time`
// and `Statistics::current_time`: without it a caller cannot name a
// field of the `StatisticsReply` this crate hands back.
pub use erly_sys::{
    DateTime, LogFlag, LogReply, RpcEnvelope, Statistics, StatisticsFlag, StatisticsReply,
    SysError, SysState, SysStatus, SysTimeout, TermDescription, TraceFlag, encode_change_code_call,
    encode_change_code_with_timeout_call, encode_get_log_call, encode_get_state_call,
    encode_get_state_with_timeout_call, encode_get_status_call,
    encode_get_status_with_timeout_call, encode_log_call, encode_log_with_timeout_call,
    encode_no_debug_call, encode_no_debug_with_timeout_call, encode_remove_call,
    encode_remove_with_timeout_call, encode_resume_call, encode_resume_with_timeout_call,
    encode_statistics_call, encode_statistics_with_timeout_call, encode_suspend_call,
    encode_suspend_with_timeout_call, encode_terminate_call, encode_terminate_with_timeout_call,
    encode_trace_call, encode_trace_with_timeout_call, name_local, name_pid,
    parse_change_code_reply, parse_get_log_reply, parse_get_state_reply, parse_get_status_reply,
    parse_log_reply, parse_no_debug_reply, parse_remove_reply, parse_resume_reply,
    parse_statistics_reply, parse_suspend_reply, parse_terminate_reply, parse_trace_reply,
};

// Re-export upstream dist / connection types callers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_rpc::{Rpc, ZeroCreation};
pub use erly_symbols::{Atom, NodeName};
