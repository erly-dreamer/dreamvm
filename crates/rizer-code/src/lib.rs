//! Sans-io codec for `code:all_loaded/0`, `code:which/1`,
//! `code:module_status/0`, `code:module_status/1` (single and list forms),
//! `code:get_path/0`, `code:get_mode/0`, `code:purge/1`, and
//! `code:soft_purge/1`.
//!
//! This crate owns the wire encoders, reply decoders, the typed reply
//! shapes, and the codec error type. Pure functions over `rizer_etf::Term`;
//! no I/O, no connection management, no `Adapter`.
//!
//! The nine BIF surfaces span read-only inspection and destructive mutation.
//! All are encoded and decoded here; the `-live` sibling `rizer-code-blocking`
//! drives the RPC round trips and exposes the live client with
//! clearly-labelled destructive methods.
//!
//! Consumers compose the codec with their own I/O strategy:
//!
//! - The live consumer: `rizer-code-blocking` calls the encoders, drives the
//!   round trips through a `rizer-erldist-blocking` adapter, and feeds
//!   replies back through the decoders.
//! - Any sans-io consumer that wants to query code-server state without
//!   owning a connection.
//!
//! See `docs/crates/rizer-code.md` for full scope, behavioural
//! guarantees, performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `rizer-rpc` per ADR 0009. Sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;
mod types;

pub use decoding::{
    parse_all_loaded_reply, parse_get_mode_reply, parse_get_path_reply,
    parse_module_status_all_reply, parse_module_status_list_reply, parse_module_status_reply,
    parse_purge_reply, parse_soft_purge_reply, parse_which_reply,
};
pub use encoding::{
    RpcEnvelope, encode_all_loaded_call, encode_get_mode_call, encode_get_path_call,
    encode_module_status_all_call, encode_module_status_call, encode_module_status_list_call,
    encode_purge_call, encode_soft_purge_call, encode_which_call,
};
pub use error::{CodeError, TermDescription};
pub use types::{CodeMode, ModuleEntry, ModuleSource, ModuleStatus, PurgeResult, SoftPurgeResult};
