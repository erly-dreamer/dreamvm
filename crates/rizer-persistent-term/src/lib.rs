//! Sans-io codec for the OTP `persistent_term` query surface.
//!
//! Covers the read-only BIFs:
//! - `persistent_term:get/0` -- returns all stored key-value pairs as a list
//!   of `{Key, Value}` 2-tuples.
//! - `persistent_term:get/1` -- returns the value for a key; maps the
//!   `badarg` EXIT shape (key absent) to `None`.
//! - `persistent_term:get/2` -- returns the value for a key or a supplied
//!   default; never raises.
//! - `persistent_term:info/0` -- returns memory and count statistics as a
//!   typed `PersistentTermInfo` struct.
//!
//! This crate owns the wire encoders, reply decoders, typed reply shapes,
//! and the codec error type. Pure functions over `rizer_etf::Term`; no I/O,
//! no connection management, no `Adapter`.
//!
//! Consumers compose the codec with their own I/O strategy:
//!
//! - The blocking consumer: `rizer-persistent-term-blocking` calls the encoder,
//!   drives the round trip through a `rizer-erldist-blocking` adapter, and
//!   feeds the reply back through the decoder.
//!
//! See `docs/crates/rizer-persistent-term.md` for full scope, behavioural
//! guarantees, performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-rpc` per ADR 0009. Sans-io per ADR 0002 (this crate is
//! foundation-tier for the persistent_term codec).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;
mod types;

pub use decoding::{
    parse_get_all_reply, parse_get_default_reply, parse_get_reply, parse_info_reply,
};
pub use encoding::{
    RpcEnvelope, encode_get_all_call, encode_get_call, encode_get_default_call, encode_info_call,
};
pub use error::{PersistentTermError, TermDescription};
pub use types::PersistentTermInfo;
