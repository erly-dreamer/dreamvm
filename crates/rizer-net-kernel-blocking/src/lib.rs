//! Blocking client for the OTP `net_kernel` query surface.
//!
//! Pairs with the sans-io codec in `rizer-net-kernel` per ADR 0017: the
//! codec owns the wire shapes and decoders; this crate owns the
//! connection-driving client. A tool builder calls
//! [`NetKernelClient::connect`] and gets typed values back without
//! hand-assembling RPC envelopes or per-reply term decoding.
//!
//! See `docs/crates/rizer-net-kernel-blocking.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_net_kernel_blocking::{NetKernelClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use rizer_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("rizer@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = NetKernelClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).unwrap();
//!
//! let node = client.nodename().unwrap();
//! if let rizer_net_kernel_blocking::NodeName::Named(a) = node {
//!     eprintln!("remote node: {}", a.as_str());
//! }
//!
//! let state = client.get_state().unwrap();
//! eprintln!("started: {:?}", state.started);
//!
//! let ticktime = client.get_net_ticktime().unwrap();
//! eprintln!("ticktime: {:?}", ticktime);
//!
//! let allowed = client.allowed().unwrap();
//! eprintln!("allowed: {:?}", allowed);
//!
//! client.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::NetKernelClient;
pub use error::NetKernelClientError;
pub use rizer_erldist_blocking::Adapter;

// Re-export the sans-io sibling's public surface so blocking-client consumers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment.
pub use rizer_net_kernel::{
    AllowedNodes, DistState, NameDomain, NameType, NetKernelError, NetTicktime, NodeName,
    RpcEnvelope, StartedKind, TermDescription, encode_allowed_call, encode_get_net_ticktime_call,
    encode_get_state_call, encode_nodename_call, parse_allowed_reply, parse_get_net_ticktime_reply,
    parse_get_state_reply, parse_nodename_reply,
};

// Re-export upstream dist / connection types consumers compose with.
pub use rizer_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use rizer_erldist_blocking::ConnectOptions;
