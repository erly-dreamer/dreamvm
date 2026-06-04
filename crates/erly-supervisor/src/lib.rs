//! Sans-io codec for the OTP `supervisor` BIF surface.
//!
//! Query BIFs:
//! - `supervisor:which_children/1` -- list of all child specs and current
//!   process state for a given supervisor.
//! - `supervisor:count_children/1` -- four-counter summary of child specs
//!   and process states.
//! - `supervisor:get_childspec/2` -- retrieve a single child spec by id.
//! - `supervisor:get_callback_module/1` -- the supervisor's callback module.
//!
//! Mutating BIFs:
//! - `supervisor:start_child/2` -- add (and start) a child.
//! - `supervisor:restart_child/2`, `terminate_child/2`, `delete_child/2` --
//!   restart, stop, and remove a child by id.
//!
//! This crate owns the wire encoders, reply decoders, typed reply shapes,
//! and the codec error type. Pure functions over `erly_etf::Term`; no I/O,
//! no connection management, no `Adapter`.
//!
//! Consumers compose the codec with their own I/O strategy:
//!
//! - The blocking consumer: `erly-supervisor-blocking` calls the encoder, drives
//!   the round trip through a `erly-erldist-blocking` adapter, and feeds
//!   the reply back through the decoder.
//! - The sans-io consumer: `erly-cluster` may delegate to these encoders
//!   when the cluster session earns supervisor verbs.
//!
//! See `docs/crates/erly-supervisor.md` for full scope, behavioural
//! guarantees, performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-rpc` per ADR 0009. Sans-io per ADR 0002 (this crate is
//! foundation-tier for the supervisor codec).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod child_spec;
mod decoding;
mod encoding;
mod error;
mod types;

pub use child_spec::{ChildSpec, ChildSpecType, Modules, Restart, Shutdown};
pub use decoding::{
    parse_count_children_reply, parse_delete_child_reply, parse_get_callback_module_reply,
    parse_get_childspec_reply, parse_restart_child_reply, parse_start_child_reply,
    parse_terminate_child_reply, parse_which_children_reply,
};
pub use encoding::{
    RpcEnvelope, encode_count_children_call, encode_delete_child_call,
    encode_get_callback_module_call, encode_get_childspec_call, encode_restart_child_call,
    encode_start_child_call, encode_start_child_call_typed, encode_terminate_child_call,
    encode_which_children_call, sup_local, sup_pid,
};
pub use error::{SupervisorError, TermDescription};
pub use types::{
    ChildCounts, ChildInfo, ChildModules, ChildMutationReason, ChildState, ChildType,
    RestartChildOk, StartChildResult,
};
