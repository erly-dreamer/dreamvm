//! Sans-io codec for `erlang:ports/0`, `erlang:port_info/1`, and
//! `erlang:port_info/2`.
//!
//! This crate owns the wire encoders, reply decoders, the closed `Item`
//! enum for the well-known `port_info/2` keys, the typed reply shapes, and
//! the codec error type. Pure functions over `rizer_etf::Term`; no I/O, no
//! connection management, no `Adapter`.
//!
//! Consumers compose the codec with their own I/O strategy:
//!
//! - The blocking consumer: `rizer-port-info-blocking` calls the encoders,
//!   drives the round trips through a `rizer-erldist-blocking` adapter, and
//!   feeds replies back through the decoders.
//! - Any sans-io consumer that wants to enumerate ports and inspect them
//!   without owning a connection.
//!
//! See `docs/crates/rizer-port-info.md` for full scope, behavioural
//! guarantees, performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-rpc` per ADR 0009. Sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;
mod item;
mod types;

pub use decoding::{parse_port_info_item_reply, parse_port_info_reply, parse_ports_reply};
pub use encoding::{
    RpcEnvelope, encode_port_info_call_all, encode_port_info_call_item, encode_ports_call,
};
pub use error::{PortInfoError, TermDescription};
pub use item::Item;
pub use types::{Locking, PortInfo, PortInfoItem};
