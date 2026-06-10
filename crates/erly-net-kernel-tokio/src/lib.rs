//! Async tokio client for the OTP `net_kernel` query surface.
//!
//! Pairs with the sans-io codec in `erly-net-kernel` per ADR 0017: the
//! codec owns the wire shapes and decoders; this crate owns the async
//! connection-driving client. A tool builder calls
//! [`NetKernelClient::connect`] and gets typed values back without
//! hand-assembling RPC envelopes or per-reply term decoding.
//!
//! See `docs/crates/erly-net-kernel-tokio.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-tokio` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_net_kernel_tokio::{NetKernelClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_symbols::NodeName;
//!
//! # #[tokio::main]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let client = NetKernelClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).await?;
//!
//! let node = client.nodename().await?;
//! if let erly_net_kernel_tokio::NodeName::Named(a) = node {
//!     eprintln!("remote node: {}", a.as_str());
//! }
//!
//! client.close().await;
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::NetKernelClient;
pub use error::NetKernelClientError;

// Re-export the sans-io sibling's public surface so tokio-client consumers
// do not need a second dep just to name the codec types. Per ADR 0017's
// API-stability commitment.
pub use erly_net_kernel::{
    AllowedNodes, DistState, NameDomain, NameType, NetKernelError, NetTicktime, NodeName,
    RpcEnvelope, StartedKind, TermDescription, encode_allowed_call, encode_get_net_ticktime_call,
    encode_get_state_call, encode_nodename_call, parse_allowed_reply, parse_get_net_ticktime_reply,
    parse_get_state_reply, parse_nodename_reply,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{AsyncAdapter, DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_tokio::ConnectOptions;

// Re-export `ShutdownResult` and `ClosedReason` so consumers of `close()` /
// `NodeDown { reason, .. }` can name the types without adding `erly-rpc-tokio`
// as a direct dep.
pub use erly_rpc_tokio::{ClosedReason, ShutdownResult};
