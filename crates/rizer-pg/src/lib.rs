//! Sans-io codec for the OTP `pg` process-groups module.
//!
//! Covers the query-only surface:
//! - `pg:which_groups/1` -- list of groups known to the scope (may include
//!   transiently-empty groups in multi-node clusters; see scope doc).
//! - `pg:get_members/2` -- list of pids across the cluster for a group.
//! - `pg:get_local_members/2` -- list of pids on the peer node for a group.
//!
//! This crate owns the wire encoders, reply decoders, typed reply shapes,
//! and the codec error type. Pure functions over `rizer_etf::Term`; no I/O,
//! no connection management, no `Adapter`.
//!
//! Consumers compose the codec with their own I/O strategy:
//!
//! - The blocking consumer: `rizer-pg-blocking` calls the encoder, drives the
//!   round trip through a `rizer-erldist-blocking` adapter, and feeds the
//!   reply back through the decoder.
//! - The sans-io consumer: `rizer-cluster` may delegate to these encoders
//!   when the cluster session earns process-groups verbs.
//!
//! See `docs/crates/rizer-pg.md` for full scope, behavioural guarantees,
//! performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-rpc` per ADR 0009. Sans-io per ADR 0002 (this crate is
//! foundation-tier for the pg codec).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;

pub use decoding::{parse_get_members_reply, parse_which_groups_reply};
// `get_local_members` and `get_members` share the identical wire shape;
// the same decoder serves both (see docs/crates/rizer-pg.md, Crate-wide shape).
pub use decoding::parse_get_members_reply as parse_get_local_members_reply;
pub use encoding::{
    RpcEnvelope, default_scope, encode_get_local_members_call, encode_get_members_call,
    encode_which_groups_call,
};
pub use error::{PgError, TermDescription};
