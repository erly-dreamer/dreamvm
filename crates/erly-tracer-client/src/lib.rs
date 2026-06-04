//! Live streaming trace consumer for the OTP `dbg:trace_client(ip, ...)` wire
//! format.
//!
//! See `docs/crates/erly-tracer-client.md` for scope, performance budget,
//! test strategy, and design notes.
//!
//! This crate is layer 4 per ADR 0001 and depends on `erly-trace-events`
//! (layer 3) for the typed event shape and wire-format oracle.  Per ADR 0008's
//! adapter-crate carve-out no separate oracle file is required here; the
//! trace-events oracle covers the wire shape.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_tracer_client::connect;
//!
//! let mut client = connect("127.0.0.1:4711").unwrap();
//! for event in &mut client {
//!     println!("{:?}", event.unwrap());
//! }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod client;
mod error;

pub use client::{TracerClient, TracerClientBuilder, connect};
pub use error::TracerError;

// Re-export the event types from erly-trace-events so consumers do not need
// to depend on that crate directly. `EtfDecodeError` is also re-exported
// for consumers matching on `TraceError::Etf(e)`.
pub use erly_trace_events::{
    EtfDecodeError, ExceptionClass, GcInfo, Mfa, PortRunningWhat, SendTarget, SeqEndpoint,
    SeqLabel, SeqSerial, SeqTraceInfo, SeqTraceMessage, Timestamp, TraceError, TraceEvent,
    TraceEventKind, TraceMessage, Tracee,
};
