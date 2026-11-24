//! Blocking client for OTP `erlang:process_info/1,2` and
//! `erlang:processes/0`.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and
//! calls the process-info BIFs with typed results. Owns the dist
//! connection; each method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::process_info::Item;
//! use erly_inspect::process_info::blocking::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
//!     ProcessInfoClient,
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
//!
//! let mut client = ProcessInfoClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let pids = client.list_processes().unwrap();
//! for pid in pids.into_iter().take(10) {
//!     let items = vec![Item::Status, Item::Memory, Item::MessageQueueLen];
//!     if let Some(info) = client.info_items(pid, &items).unwrap() {
//!         eprintln!(
//!             "status={:?} memory={:?}b",
//!             info.status, info.memory,
//!         );
//!     }
//! }
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking sibling in the process-info family. The
//! sans-io codec ([`crate::process_info`]) owns the wire shapes and reply
//! parsers; this crate owns the connection lifecycle and the
//! request/reply round-trip. You call [`ProcessInfoClient::connect`],
//! invoke methods, and get typed values back without hand-assembling
//! RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, erlang, process_info, [Pid])` from an Erlang
//! shell, except the reply is typed (a [`ProcessInfo`] struct rather
//! than a raw proplist).
//!
//! If you need async rather than blocking, use
//! `erly-process-info-tokio`. If you need full protocol control
//! (custom transport, pooling, etc.), use the [`crate::process_info`]
//! codec directly.
//!
//! ## Main entry points
//!
//! - [`ProcessInfoClient`] - the client handle. Construct via
//!   [`ProcessInfoClient::connect`] (standalone) or
//!   [`ProcessInfoClient::with_adapter`] (pre-existing transport).
//! - [`ProcessInfoClient::info`] - the default item set
//!   (`process_info/1`).
//! - [`ProcessInfoClient::info_items`] - an explicit item subset
//!   (`process_info/2`).
//! - [`ProcessInfoClient::list_processes`] - enumerate every live pid
//!   (`processes/0`).
//! - [`ProcessInfoClient::process_flag_save_calls`] - set the
//!   `save_calls` flag on an explicit peer-local pid (`process_flag/3`),
//!   returning its previous value.
//! - `close` - shuts down the connection.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`crate::process_info::Item`], [`ProcessInfo`],
//! [`crate::process_info::ProcessInfoError`], etc.) are re-exported so
//! you do not need a separate `erly-process-info` dependency for the
//! common cases.
//!
//! ## Related crates
//!
//! - `erly-process-info` - the sans-io codec. Use directly if you
//!   drive your own transport.
//! - `erly-process-info-tokio` - async tokio sibling with the same API
//!   shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call
//! blocks until the reply arrives or the configured timeout expires.
//! [`ProcessInfoClient`] is not `Clone`; share it via `Arc<Mutex<>>` if
//! multiple callers need access.
// Mirrors the codec crate: `ProcessInfoClientError::DecodeItem` holds an
// `Item` that may carry an arbitrary `Term`. See the codec's lib.rs
// for the rationale.
#![allow(clippy::result_large_err)]

mod client;
mod error;

pub use crate::deps::erly_erldist_blocking::Adapter;
pub use client::ProcessInfoClient;
pub use error::ProcessInfoClientError;

// Re-export the sans-io sibling's typed shapes so live-client callers
// do not need a second dep just to name `ProcessInfo`, `Item`, etc.
// Per ADR 0017's API-stability commitment the surface matches the
// pre-split `erly-process-info`.
//
// `LastCall` is here because it is the payload of `LastCalls::Enabled`:
// without it a caller cannot match the entries out of the `last_calls`
// result this crate hands back.
pub use crate::process_info::{
    BinaryRef, DictionaryEntry, GarbageCollection, Item, LastCall, LastCalls, LinkTarget,
    MaxHeapSize, MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo,
    ProcessInfoError, ProcessPriority, ProcessStatus, StackFrame, StackFrameArity, Suspending,
    TermDescription,
};

// Re-export upstream dist / connection types callers compose with.
pub use crate::deps::erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use crate::deps::erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use crate::deps::erly_rpc::{Rpc, ZeroCreation};
pub use erly_etf::Term;
pub use erly_symbols::{NodeName, Pid};
