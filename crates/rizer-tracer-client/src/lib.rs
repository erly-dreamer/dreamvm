//! Live streaming trace consumer for the OTP `dbg:trace_client(ip, ...)` wire
//! format.
//!
//! See `docs/crates/rizer-tracer-client.md` for scope, performance budget,
//! test strategy, and design notes.
//!
//! This crate is layer 4 per ADR 0001 and depends on `rizer-trace-events`
//! (layer 3) for the typed event shape and wire-format oracle.  Per ADR 0008's
//! adapter-crate carve-out no separate oracle file is required here; the
//! trace-events oracle covers the wire shape.
//!
//! ## Quick start
//!
//! ```no_run
//! use rizer_tracer_client::connect;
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

pub use client::{TracerClient, connect};
pub use error::TracerError;

// Re-export the event types from rizer-trace-events so consumers do not need
// to depend on that crate directly.
pub use rizer_trace_events::{
    ExceptionClass, GcInfo, Mfa, MfaArgs, PortRunningWhat, SendTarget, SeqEndpoint, SeqLabel,
    SeqSerial, SeqTraceInfo, SeqTraceMessage, Timestamp, TraceError, TraceEvent, TraceEventKind,
    TraceMessage, Tracee,
};

// Re-export the ETF decode error so consumers matching on
// `TraceError::Etf(e)` can name the inner error without taking a direct
// dep on `rizer-etf`.
pub use rizer_etf::DecodeError as EtfDecodeError;
