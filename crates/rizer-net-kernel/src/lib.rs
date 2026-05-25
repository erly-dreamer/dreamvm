//! Sans-io codec for the OTP `net_kernel` query surface.
//!
//! Covers four query BIFs:
//! - `net_kernel:nodename/0` -- returns the remote node's atom name.
//! - `net_kernel:get_state/0` -- returns the distribution state map
//!   (available since OTP 25.0).
//! - `net_kernel:get_net_ticktime/0` -- returns the current net tick
//!   time in seconds, or whether a change is in progress.
//! - `net_kernel:allowed/0` -- returns the list of explicitly allowed
//!   nodes (exported since OTP 26.0, documented since OTP 28.0).
//!
//! This crate owns the wire encoders, reply decoders, typed reply shapes,
//! and the codec error type. Pure functions over `rizer_etf::Term`; no I/O,
//! no connection management, no `Adapter`.
//!
//! Consumers compose the codec with their own I/O strategy:
//!
//! - The blocking consumer: `rizer-net-kernel-blocking` calls the encoder, drives
//!   the round trip through a `rizer-erldist-blocking` adapter, and feeds
//!   the reply back through the decoder.
//! - The sans-io consumer: `rizer-cluster` or similar, when its session
//!   surface widens to include `net_kernel` queries.
//!
//! See `docs/crates/rizer-net-kernel.md` for full scope, behavioural
//! guarantees, performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-rpc` per ADR 0009. Sans-io per ADR 0002 (this crate is
//! foundation-tier for the `net_kernel` codec).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;
mod types;

pub use decoding::{
    parse_allowed_reply, parse_get_net_ticktime_reply, parse_get_state_reply, parse_nodename_reply,
};
pub use encoding::{
    RpcEnvelope, encode_allowed_call, encode_get_net_ticktime_call, encode_get_state_call,
    encode_nodename_call,
};
pub use error::{NetKernelError, TermDescription};
pub use types::{
    AllowedNodes, DistState, NameDomain, NameType, NetTicktime, NodeName, StartedKind,
};
