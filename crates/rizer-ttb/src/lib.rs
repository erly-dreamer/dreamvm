//! Read-only reader for OTP Trace Tool Builder (TTB) sessions.
//!
//! Composes [`rizer_trace_events`] (per-node binary trace files)
//! with a small `.ti` metadata-file parser and a timestamp-merge
//! pass.
//!
//! Layer 4 composition crate. Per-file parsers ([`parse_metadata`])
//! are sans-io. The session walker ([`open`]) uses `std::fs`
//! synchronously.
//!
//! See `docs/crates/rizer-ttb.md` for the full scope, format
//! details, and trust model.

#![forbid(unsafe_code)]

mod error;
mod metadata;
mod session;

pub use error::TtbError;
pub use metadata::{PidInfo, TtbMetadata, parse_metadata};
pub use session::{NodeEntry, NodeTraceEvent, TtbSession, open};

// Re-export the core trace-event type so consumers do not need to
// pull in rizer-trace-events directly.
pub use rizer_trace_events::TraceEvent;
