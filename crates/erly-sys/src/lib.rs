//! Sans-io codec for the OTP `sys` query surface.
//!
//! Covers the query-only BIFs:
//! - `sys:get_status/1` -- the status tuple for an OTP-behaviour process:
//!   pid, callback module, process dictionary, sys-state, parent, debug
//!   options, and the module-specific `Misc` payload.
//! - `sys:get_state/1` -- the state of the callback module, opaque `term()`.
//! - `sys:log/2` -- enable / disable / fetch the bounded log of system events
//!   the target process has recorded via `handle_debug/4`.
//! - `sys:statistics/2` -- enable / disable / fetch the per-process message
//!   and reduction counters.
//!
//! This crate owns the wire encoders, reply decoders, typed reply shapes,
//! and the codec error type. Pure functions over `erly_etf::Term`; no I/O,
//! no connection management, no `Adapter`.
//!
//! Consumers compose the codec with their own I/O strategy:
//!
//! - The blocking consumer: `erly-sys-blocking` calls the encoder, drives the round
//!   trip through a `erly-erldist-blocking` adapter, and feeds the reply back
//!   through the decoder.
//! - The sans-io consumer: `erly-cluster` may delegate to these encoders when
//!   the cluster session earns sys verbs.
//!
//! See `docs/crates/erly-sys.md` for full scope, behavioural guarantees,
//! performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-rpc` per ADR 0009. Sans-io per ADR 0002 (this crate is
//! foundation-tier for the sys codec).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoding;
mod encoding;
mod error;
mod types;

pub use decoding::{
    decode_datetime, parse_get_state_reply, parse_get_status_reply, parse_log_reply,
    parse_resume_reply, parse_statistics_reply, parse_suspend_reply,
};
pub use encoding::{
    RpcEnvelope, encode_get_state_call, encode_get_status_call, encode_log_call,
    encode_resume_call, encode_statistics_call, encode_suspend_call, name_local, name_pid,
};
pub use error::{SysError, TermDescription};
pub use types::{
    DateTime, LogFlag, LogReply, Statistics, StatisticsFlag, StatisticsReply, SysState, SysStatus,
};
