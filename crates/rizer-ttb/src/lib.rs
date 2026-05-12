//! Read-only reader for OTP Trace Tool Builder (TTB) sessions.
//!
//! Composes [`rizer_trace_events`] (per-node binary trace files)
//! with a small `.ti` metadata-file parser and a timestamp-merge
//! pass.
//!
//! Two open paths are provided:
//!
//! - **Strict** ([`open`]): returns a clean `TtbSession` or a typed
//!   error. The right shape for programmatic readers of known-good
//!   recordings.
//! - **Best-effort** ([`open_best_effort`]): returns a `TtbSession`
//!   with only the readable nodes; the full [`SessionIntegrity`]
//!   report (including broken nodes) is attached via
//!   [`TtbSession::integrity`]. The right shape for forensic tools
//!   that need to surface what's wrong rather than fail before
//!   analysis starts.
//!
//! Both paths share one walker ([`inspect`]). See
//! `docs/crates/rizer-ttb.md` for the full scope, format details,
//! and trust model.
//!
//! Layer 4 composition crate. Per-file parsers ([`parse_metadata`])
//! are sans-io. The session walker ([`open`]) uses `std::fs`
//! synchronously.

#![forbid(unsafe_code)]

mod error;
pub mod integrity;
mod metadata;
mod session;

pub use error::TtbError;
pub use integrity::{
    IntegrityIssue, NodeIntegrity, SessionIntegrity, inspect, open_best_effort, probe,
};
pub use metadata::{PidInfo, TtbMetadata, parse_metadata};
pub use session::{NodeEntry, NodeTraceEvent, TtbSession, open};

// Re-export the core trace-event type so consumers do not need to
// pull in rizer-trace-events directly.
pub use rizer_trace_events::TraceEvent;
