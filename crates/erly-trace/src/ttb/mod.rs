//! Read OTP Trace Tool Builder (TTB) session directories into typed
//! trace events.
//!
//! Combines a `.ti` metadata-file parser ([`parse_metadata`]) with
//! [`crate::events`] (the per-node binary trace decoder) and a
//! timestamp-merge pass. Per-file decoding is sans-io; the directory
//! walkers use `std::fs` synchronously.
//!
//! ## Quick start
//!
//! ```no_run
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use erly_trace::ttb::open;
//!
//! // A directory fetched by `ttb:stop/0`. By default OTP names it
//! // `ttb_upload_<basename>-<yyyymmdd-hhmmss>`, where `<basename>` is
//! // the file name part of the `{file, File}` tracer option (so
//! // `logs/mytrace` gives `ttb_upload_mytrace-...`); this path is
//! // illustrative.
//! let session = open("ttb_upload_mytrace-20260101-120000")?;
//!
//! // Every node's events, merged in timestamp order (each node's
//! // own file order is preserved):
//! for event in session.read_merged()? {
//!     println!("{:?}", event);
//! }
//! # Ok(())
//! # }
//! ```
//!
//! ## Background
//!
//! OTP's Trace Tool Builder (`ttb`) records distributed traces from a
//! live BEAM cluster. A tracer is started with `ttb:tracer/2` (or
//! `ttb:start_trace/4`, which also sets patterns and flags), runs
//! against one or more nodes, and on `ttb:stop/0` writes a
//! session directory holding one `.ti` metadata sidecar and one
//! binary trace file per traced node. OTP's own tooling formats these
//! with `ttb:format/1`; this crate is the Rust reader for the same
//! artifacts.
//!
//! The `.ti` sidecar is a stream of self-framed Erlang external terms
//! carrying session config (notably the `node` name) and
//! pid-to-process-info records. The per-node trace file is the binary
//! item stream produced by `erlang:trace/3`. This crate decodes both
//! and joins the pid info captured at tracer setup to the events
//! emitted at runtime.
//!
//! If you are coming from Rust and have not worked with OTP: a TTB
//! session is to tracing what a combined pcap plus metadata file is
//! to network capture. The `.ti` file names the source node and
//! records which pid is which process; the trace file holds the
//! events in the order they fired.
//!
//! ## Opening a session
//!
//! Two entry points cover the common cases:
//!
//! - **Strict** ([`open`]): validates the `.ti` metadata and returns
//!   a typed [`TtbError`] when a sidecar fails to parse or name its
//!   node. A missing trace file does not block the open, and orphan
//!   and wrap issues stay recorded in the retained
//!   [`SessionIntegrity`] report rather than rejecting it; corrupt
//!   trace bytes surface when that trace is read
//!   ([`TtbSession::read_node`]). Use when the recording is
//!   known-good and any metadata-shape problem should fail fast.
//! - **Best-effort** ([`open_best_effort`]): returns a [`TtbSession`]
//!   holding only the readable nodes and attaches the full
//!   [`SessionIntegrity`] report (including broken nodes) via
//!   [`TtbSession::integrity`]. Use for forensic reads that must
//!   surface what is wrong rather than stop before analysis starts.
//!
//! Both share one walker ([`inspect`]), which visits every `.ti` file
//! without short-circuiting and is also the diagnostic entry point.
//!
//! ## Main entry points
//!
//! - [`open`] / [`open_best_effort`] / [`inspect`] / [`probe`]:
//!   directory-level entry points.
//! - [`TtbSession`]: the parsed session. Per-node reads
//!   ([`TtbSession::read_node`]), a timestamp-merged stream
//!   ([`TtbSession::read_merged`]), and pid-info lookup
//!   ([`TtbSession::resolve_pid`]). Pid lookup is indexed when the
//!   session opens, so it is suitable for enriching every event in a
//!   large trace.
//! - [`parse_metadata`]: pure decoder for a `.ti` byte slice, no I/O.
//!   Use directly when the sidecar bytes are already in hand.
//! - [`TtbMetadata`] / [`PidInfo`]: the typed `.ti` content.
//! - [`TraceEvent`]: re-exported from [`crate::events`]; the
//!   per-event type returned by the readers.
//! - [`TtbError`]: typed failures (I/O, metadata decode, trace decode).
//! - [`SessionIntegrity`] / [`NodeIntegrity`] / [`IntegrityIssue`]:
//!   the diagnostic report from [`inspect`].
//!
//! ## Related crates
//!
//! - [`crate::events`]: decodes the per-node binary trace files
//!   this crate reads. [`TraceEvent`] is re-exported so most callers
//!   do not need a direct dependency.
//! - `erly-etf`: decodes the Erlang external terms inside `.ti`
//!   frames.
//! - [`erly_symbols::Atom`] / [`erly_symbols::Pid`]: the identity
//!   types carried in metadata and events.
//!
//! ## Runtime stance and limitations
//!
//! Per-file decoding ([`parse_metadata`]) is sans-io: no sockets, no
//! runtime, no threads. The directory walkers ([`open`], [`inspect`],
//! [`probe`], [`open_best_effort`]) use `std::fs` synchronously, so
//! wrap them in your own threads for concurrent reads. There are no
//! async variants.
//!
//! Wrap-log (`.wrp` / `.idx`) multi-segment traces are detected and
//! reported via [`IntegrityIssue::UnsupportedWrapSegment`] but not
//! parsed; single-file traces are fully decoded.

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

// Re-export the full trace-event vocabulary so callers do not need to
// reach into [`crate::events`] directly. `NodeTraceEvent::event` is a
// `TraceEvent`, and destructuring it reaches `TraceMessage`,
// `TraceEventKind`, `Tracee`, `Timestamp`, and the per-kind payload
// types; re-exporting only `TraceEvent` left every one of those
// unnameable. `TraceError` is the boxed source of `TtbError::Trace`.
pub use crate::events::{
    ExceptionClass, GcInfo, Mfa, PortRunningWhat, ReceiveMessage, SendTarget, SeqEndpoint,
    SeqLabel, SeqSerial, SeqTraceInfo, SeqTraceMessage, Timestamp, TimestampUnit, TraceError,
    TraceEvent, TraceEventKind, TraceMessage, Tracee,
};

// Re-export the term and identity types carried by public fields and
// error variants (`TtbMetadata::{config, pid_info}`, `PidInfo`,
// `NodeTraceEvent::node`, `TtbError::{MetadataEtf, Trace, UnknownNode}`)
// so callers need no direct `erly-etf` / `erly-symbols` dependency.
pub use erly_etf::{DecodeError, Term};
pub use erly_symbols::{Atom, Pid};
