//! Async tokio client for OTP `net_kernel` queries.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and calls
//! `net_kernel` BIFs with typed results, each method an async round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_net_kernel_tokio::{
//!     ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole, NetKernelClient,
//! };
//! use erly_symbols::NodeName;
//!
//! # async fn run() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//!
//! let client = NetKernelClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).await?;
//!
//! let node = client.nodename().await?;
//! eprintln!("remote node: {:?}", node);
//!
//! let state = client.get_state().await?;
//! eprintln!("started: {:?}", state.started);
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! This crate is the async sibling in the `net_kernel` family. The sans-io
//! codec ([`erly_net_kernel`]) owns the wire shapes and reply parsers; this
//! crate owns the async connection lifecycle and the request/reply round-trip.
//! You call [`NetKernelClient::connect`], await methods, and get typed values
//! back without hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is like calling
//! `rpc:call(Node, net_kernel, get_state, [])` from inside a GenServer, where
//! the caller's process is free to handle other messages while the RPC is in
//! flight, except the reply is typed (a [`DistState`] struct rather than a
//! raw map).
//!
//! If you need blocking rather than async, use `erly-net-kernel-blocking`. If
//! you need full protocol control (custom transport, pooling, etc.), use the
//! [`erly_net_kernel`] codec directly.
//!
//! ## Main entry points
//!
//! - [`NetKernelClient`] - the async client handle. Construct via
//!   [`NetKernelClient::connect`] (standalone) or
//!   [`NetKernelClient::with_adapter`] (pre-existing transport).
//! - `nodename`, `get_state`, `get_net_ticktime`, `allowed` - read-only
//!   distribution-state queries (all `async`).
//! - `set_net_ticktime`, `allow`, `setopts` - distribution-state mutations
//!   (async).
//! - `close` - async shutdown.
//! - `set_rpc_timeout` / `rpc_timeout` - per-client timeout control.
//!
//! The codec types ([`NetKernelNodeName`] -- the `nodename/0` reply enum,
//! aliased so the root's plain `NodeName` stays the dist identity type --
//! [`DistState`], [`AllowedNodes`],
//! [`NetTicktime`], [`NetTicktimeChange`], [`AllowOutcome`],
//! [`SetoptsOutcome`], the [`InetOpt`] argument model, etc.) are
//! re-exported so you do not need a separate `erly-net-kernel` dependency
//! for the common cases.
//!
//! ## Related crates
//!
//! - `erly-net-kernel` - the sans-io codec shared by both clients.
//! - `erly-net-kernel-blocking` - blocking sibling with the same API shape.
//!
//! ## Runtime stance
//!
//! Tokio. The client drives a per-peer background task. All public async
//! methods are cancellation-safe: dropping the future leaves the client state
//! consistent, though a cancellation mid-call may leave the peer-side
//! `net_kernel` gen_server with an in-flight request that will eventually
//! time out.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::NetKernelClient;
pub use error::NetKernelClientError;

// Re-export the sans-io sibling's public surface so tokio-client callers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment.
pub use erly_net_kernel::{
    Active, AllowOutcome, AllowedNodes, Deliver, DistState, InetOpt, Linger, Mode, NameDomain,
    NameType, NetKernelError, NetTicktime, NetTicktimeChange, NodeName as NetKernelNodeName,
    Packet, Pid, RpcEnvelope, SendTimeout, SetoptsOutcome, StartedKind, TermDescription,
    encode_allow_call, encode_allowed_call, encode_dflag_unicode_io_call,
    encode_get_net_ticktime_call, encode_get_state_call, encode_nodename_call,
    encode_set_net_ticktime_call, encode_setopts_call, parse_allow_reply, parse_allowed_reply,
    parse_dflag_unicode_io_reply, parse_get_net_ticktime_reply, parse_get_state_reply,
    parse_nodename_reply, parse_set_net_ticktime_reply, parse_setopts_reply,
};

// Re-export upstream dist / connection types callers compose with.
pub use erly_erldist::{AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::{ConnectOptions, DistTokioError};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_rpc::{Rpc, ZeroCreation};
pub use erly_symbols::{Atom, NodeName};

// Re-export `ShutdownResult` and `ClosedReason` so callers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};

// Re-export `SpawnNotNegotiated` so callers pattern-matching
// `NetKernelClientError::SpawnNotNegotiated` can name the type without
// adding `erly-rpc` as a direct dep.
pub use erly_rpc::SpawnNotNegotiated;
