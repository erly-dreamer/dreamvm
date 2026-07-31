//! Blocking client for OTP `net_kernel` queries.
//!
//! Connects to a BEAM node over the Erlang distribution protocol and calls
//! `net_kernel` BIFs with typed results. Owns the dist connection; each
//! method is a synchronous round-trip.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_net_kernel_blocking::{
//!     NetKernelClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole,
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
//! let mut client = NetKernelClient::connect(
//!     &local, &peer, "cookie", &ConnectOptions::default(),
//! ).unwrap();
//!
//! let node = client.nodename().unwrap();
//! eprintln!("remote node: {:?}", node);
//!
//! let state = client.get_state().unwrap();
//! eprintln!("started: {:?}", state.started);
//!
//! client.close();
//! ```
//!
//! ## Background
//!
//! This crate is the blocking sibling in the `net_kernel` family. The
//! sans-io codec ([`erly_net_kernel`]) owns the wire shapes and reply
//! parsers; this crate owns the connection lifecycle and the request/reply
//! round-trip. You call [`NetKernelClient::connect`], invoke methods, and
//! get typed values back without hand-assembling RPC envelopes.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! calling `rpc:call(Node, net_kernel, get_state, [])` from an Erlang
//! shell, except the reply is typed (a [`DistState`] struct rather than a
//! raw map).
//!
//! If you need async rather than blocking, use
//! `erly-net-kernel-tokio`. If you need full protocol control (custom
//! transport, pooling, etc.), use the [`erly_net_kernel`] codec directly.
//!
//! ## Main entry points
//!
//! - [`NetKernelClient`] - the client handle. Construct via
//!   [`NetKernelClient::connect`] (standalone) or
//!   [`NetKernelClient::with_adapter`] (pre-existing transport).
//! - `nodename`, `get_state`, `get_net_ticktime`, `allowed` - read-only
//!   distribution-state queries.
//! - `set_net_ticktime`, `allow`, `setopts` - distribution-state mutations.
//! - `close` - shuts down the connection.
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
//! - `erly-net-kernel` - the sans-io codec. Use directly if you drive your
//!   own transport.
//! - `erly-net-kernel-tokio` - async tokio sibling with the same API
//!   shape.
//!
//! ## Runtime stance
//!
//! Blocking. The client owns a TCP connection thread. Each method call
//! blocks until the reply arrives or the configured timeout expires.
//! [`NetKernelClient`] is not `Clone`; share it via `Arc<Mutex<>>` if
//! multiple callers need access.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::NetKernelClient;
pub use erly_erldist_blocking::Adapter;
pub use error::NetKernelClientError;

// Re-export the sans-io sibling's public surface so blocking-client callers
// do not need a second dep just to name the codec types.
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
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_blocking::{ConnectOptions, DistBlockingError, DistConnection};

// Re-export the workspace types this crate's own public surface hands
// back, so a caller does not need a second dependency to name
// something it was given.
pub use erly_etf::Term;
pub use erly_rpc::{Rpc, ZeroCreation};
pub use erly_symbols::{Atom, NodeName};
