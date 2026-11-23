//! Synchronously drive a sans-io [`erly_rpc::Rpc`] to completion over a
//! blocking [`erly_erldist::Adapter`].
//!
//! This crate is the shared base for the per-family `-blocking` client
//! crates (`erly-supervisor-blocking`, `erly-net-kernel-blocking`, ...).
//! It owns the request/reply round-trip loop once and exposes it as
//! [`drive`], the [`BlockingClient<A, E>`](BlockingClient) handle, and the
//! [`BlockingError`] trait that each wrapper's error type implements.
//!
//! ## Quick start
//!
//! Most callers use a per-family wrapper, which embeds a
//! [`BlockingClient`] and adds typed query methods on top. Reach for this
//! crate directly only when you are writing a new wrapper or driving an
//! ad-hoc RPC by hand.
//!
//! Define a per-crate error type that implements [`BlockingError`], then
//! drive RPCs through [`BlockingClient::connect`] (or
//! [`BlockingClient::with_adapter`] for a pre-existing transport):
//!
//! ```no_run
//! use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_erldist_blocking::ConnectOptions;
//! use erly_etf::Term;
//! use erly_rpc::RpcEnvelope;
//! use erly_rpc_blocking::BlockingClient;
//! use erly_symbols::{Atom, NodeName};
//! # #[derive(Debug)]
//! # struct MyError;
//! # impl std::fmt::Display for MyError {
//! #     fn fmt(&self, _: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { Ok(()) }
//! # }
//! # impl std::error::Error for MyError {}
//! # impl erly_rpc_blocking::BlockingError for MyError {
//! #     fn from_connect(_: erly_erldist_blocking::DistBlockingError) -> Self { Self }
//! #     fn from_adapter(_: Box<dyn std::error::Error + Send + Sync>) -> Self { Self }
//! #     fn from_rpc_timeout(_: &'static str) -> Self { Self }
//! #     fn from_node_down(_: &'static str) -> Self { Self }
//! #     fn from_zero_creation(_: erly_rpc::ZeroCreation) -> Self { Self }
//! # }
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let mut client: BlockingClient<_, MyError> = BlockingClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let env = RpcEnvelope {
//!     module: Atom::known("erlang"),
//!     function: Atom::known("node"),
//!     args: Term::Nil,
//!     label: "erlang:node",
//! };
//! let _reply: Term = client.run_rpc(env).unwrap();
//! ```
//!
//! ## Background
//!
//! This crate fills the same slot for [`erly_rpc`] that
//! [`erly_erldist_blocking`] fills for [`erly_erldist`]: a sans-io state
//! machine on one layer, the synchronous loop that pumps it on the next.
//! [`erly_rpc::Rpc`] encodes call envelopes, ingests dist events, and
//! tracks the status of each pending call, but performs no I/O.
//! Completing one call requires a fixed loop: poll the adapter for
//! inbound events, feed them to the `Rpc`, drain and send whatever the
//! `Rpc` queued in response, then check the pending slot. That loop
//! lives once here, shared across the per-family `-blocking` clients.
//!
//! For a BEAM reader: each [`BlockingClient::run_rpc`] is the blocking
//! analogue of an Erlang `rpc:call(Node, M, F, A)`. It sends one
//! RPC envelope, then blocks until the correlated reply arrives, the
//! per-call deadline expires, or the peer drops.
//!
//! ## Main entry points
//!
//! - [`BlockingClient`] - the client handle. Generic over the adapter
//!   `A` (default `erly_erldist_blocking::DistConnection`) and the
//!   caller's error type `E: BlockingError`. Construct via
//!   [`BlockingClient::connect`] for a standalone TCP connection, or
//!   [`BlockingClient::with_adapter`] to reuse a pre-existing transport.
//! - [`BlockingError`] - the trait each per-family wrapper's error type
//!   implements so the shared client can build the standard failure
//!   variants (`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`,
//!   `ZeroCreation`).
//! - [`drive`] / [`DriveError`] - the underlying poll / drain / send /
//!   poll-status loop and its error type, for callers that need to drive
//!   a [`Rpc`] directly rather than going through
//!   [`BlockingClient`].
//! - [`RunRpcError`] - error wrapper returned by the
//!   `run_rpc_*_observing_send` variants, recording whether the initial
//!   request reached the adapter before the failure surfaced.
//!
//! ## Related crates
//!
//! - `erly-rpc` - the sans-io codec this crate drives. Use it directly
//!   if you drive your own transport.
//! - `erly-rpc-tokio` - the async sibling of this crate for tokio
//!   runtimes.
//! - `erly-erldist-blocking` - the dist connection this crate drives
//!   over by default (the `DistConnection` adapter and `ConnectOptions`).
//! - Per-family wrappers (`erly-supervisor-blocking`,
//!   `erly-net-kernel-blocking`, ...) - typed clients built on
//!   [`BlockingClient`] for a single OTP module's BIF surface.
//!
//! ## Runtime stance
//!
//! Blocking. Each [`BlockingClient::run_rpc`] blocks the calling thread
//! until the reply arrives, the per-call timeout expires (default
//! [`DEFAULT_RPC_TIMEOUT`]), or the dist channel closes. I/O happens
//! inside the caller-supplied adapter; this crate only orchestrates
//! the poll / drain / send sequence. Std-only; no tokio or async-std.
//!
//! Drives one call to completion per `run_rpc`. Multiplexing several
//! in-flight calls, or interleaving ordinary message processing with
//! RPC completion, is the caller's job between calls.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod blocking_error;
pub mod client;
mod drive;

pub use blocking_error::BlockingError;
pub use client::{BlockingClient, DEFAULT_RPC_TIMEOUT, RunRpcError};
pub use drive::{DriveError, drive};

// Re-export the types a wrapper crate is handed by this tier, so it does
// not also have to depend on erly-rpc / erly-erldist /
// erly-erldist-blocking / erly-etf / erly-symbols directly. Mirrors the
// block `erly-rpc-tokio` already carries for the async driver tier.
pub use erly_erldist::{Adapter, HandshakeIdentity, PeerInfo};
pub use erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};
pub use erly_etf::Term;
pub use erly_rpc::{PendingId, Rpc, RpcCall, RpcCast, RpcEnvelope, ZeroCreation};
pub use erly_symbols::{NodeName, Pid};
