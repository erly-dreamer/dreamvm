//! Sans-io codec for `erlang:process_info/1,2` and
//! `erlang:processes/0`.
//!
//! This crate owns the wire encoders, reply decoders, the closed
//! 41-variant `Item` enum that mirrors OTP's `pi_args[]` table, the
//! typed reply shapes, and the codec error type. No I/O, no
//! `Adapter`, no connection management. The blocking client lives in
//! `erly-process-info-blocking` (ADR 0017's sans-io / blocking pair).
//!
//! See `docs/crates/erly-process-info.md` for full scope,
//! behavioural guarantees, performance budget, and test strategy.
//!
//! Layer 4 per `crates/xtask/src/main.rs::layer_map`. Same-layer DAG
//! over `erly-rpc` per ADR 0009. Sans-io per ADR 0002.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
// `ProcessInfoError::DecodeItem` (and the blocking wrapping
// `ProcessInfoClientError::DecodeItem`) contains an `Item` which can hold
// an arbitrary `Term` via the `DictionaryKey(Term)` variant. Boxing
// the `Item` would change the public API shape and complicate every
// match site. The error type is only ever stored ephemerally (not in
// hot-path collections), so the size is acceptable. The lint is
// suppressed crate-wide here and in `erly-process-info-blocking`.
#![allow(clippy::result_large_err)]

mod decoding;
mod encoding;
mod error;
mod items;
mod types;

pub use decoding::{parse_process_info_reply, parse_processes_reply};
pub use encoding::{
    RpcEnvelope, encode_process_info_call, encode_process_info_items_call, encode_processes_call,
};
pub use error::{ProcessInfoError, TermDescription};
pub use items::{Item, QueryForm};
pub use types::{
    BinaryRef, DictionaryEntry, GarbageCollection, LastCall, LastCalls, LinkTarget, MaxHeapSize,
    MessageQueueData, Mfa, MfaLocation, MonitorBy, MonitorTarget, ProcessInfo, ProcessPriority,
    ProcessStatus, StackFrame, StackFrameArity, Suspending,
};
