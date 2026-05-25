//! Sans-io codec for the OTP `global` name-registration module.
//!
//! Covers the query-only surface:
//! - `global:registered_names/0` -- list of all globally-registered names
//!   in the cluster.
//! - `global:whereis_name/1` -- the pid currently registered under a given
//!   name, or `undefined`.
//!
//! This crate owns the wire encoders, reply decoders, typed reply shapes,
//! and the codec error type. Pure functions over `rizer_etf::Term`; no I/O,
//! no connection management, no `Adapter`.
//!
//! Consumers compose the codec with their own I/O strategy:
//!
//! - The blocking consumer: `rizer-global-blocking` calls the encoder, drives the
//!   round trip through a `rizer-erldist-blocking` adapter, and feeds the
//!   reply back through the decoder.
//! - The sans-io consumer: `rizer-cluster` may delegate to these encoders
//!   when the cluster session earns global-name verbs.
//!
//! See `docs/crates/rizer-global.md` for full scope, behavioural guarantees,
//! performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-rpc` per ADR 0009. Sans-io per ADR 0002 (this crate is
//! foundation-tier for the global codec).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;

pub use decoding::{parse_registered_names_reply, parse_whereis_name_reply};
pub use encoding::{RpcEnvelope, encode_registered_names_call, encode_whereis_name_call};
pub use error::GlobalError;
