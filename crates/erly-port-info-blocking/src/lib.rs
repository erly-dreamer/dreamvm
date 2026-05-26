//! Blocking client for `erlang:ports/0`, `erlang:port_info/1`, and
//! `erlang:port_info/2`.
//!
//! Pairs with the sans-io codec in `erly-port-info` per ADR 0017: the
//! codec owns the wire shapes and decoders; this crate owns the
//! connection-driving client. A tool builder calls
//! [`PortInfoClient::connect`] and gets typed port information back without
//! hand-assembling RPC envelopes or per-reply term decoding.
//!
//! See `docs/crates/erly-port-info-blocking.md` for full scope, behavioural
//! guarantees, performance budget, test strategy, and design notes.
//!
//! Layer 5 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-erldist-blocking` (also layer 5) per ADR 0009.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_port_info_blocking::{PortInfoClient, ConnectOptions, DFlags, HandshakeIdentity, HandshakeRole};
//! use erly_symbols::NodeName;
//!
//! let local = HandshakeIdentity::new(
//!     NodeName::parse("erly@127.0.0.1").unwrap(),
//!     1,
//!     HandshakeRole::Initiator,
//!     DFlags::default(),
//! );
//! let peer = NodeName::parse("target@127.0.0.1").unwrap();
//! let mut client = PortInfoClient::connect(&local, &peer, "cookie", &ConnectOptions::default()).unwrap();
//!
//! let ports = client.ports().unwrap();
//! for p in &ports {
//!     eprintln!("port: {p}");
//! }
//!
//! client.close();
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::PortInfoClient;
pub use erly_erldist_blocking::Adapter;
pub use error::PortInfoClientError;

// Re-export the sans-io sibling's public surface so blocking-client consumers
// do not need a second dep just to name `PortInfoError`, `Item`, `PortInfo`,
// `PortInfoItem`, `Locking`, etc. Per ADR 0017's API-stability commitment.
pub use erly_port_info::{
    Item, Locking, PortInfo, PortInfoError, PortInfoItem, RpcEnvelope, TermDescription,
    encode_port_info_call_all, encode_port_info_call_item, encode_ports_call,
    parse_port_info_item_reply, parse_port_info_reply, parse_ports_reply,
};

// Re-export upstream dist / connection types consumers compose with.
pub use erly_erldist::{DFlags, HandshakeIdentity, HandshakeRole, PeerInfo};
pub use erly_erldist_blocking::ConnectOptions;
