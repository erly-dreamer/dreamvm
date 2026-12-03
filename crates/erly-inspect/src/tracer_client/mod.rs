//! Stream typed OTP trace events from a `dbg:trace_client(ip, Port)` TCP
//! source.
//!
//! Connect to the IP trace port that Erlang's `dbg` tracer writes to,
//! read the Op/Size-framed bodies, and yield fully decoded [`TraceEvent`]
//! values as a blocking iterator. The reader is generic over any `Read`
//! source, so the same type drives a live `TcpStream`, a `BufReader<File>`,
//! or an in-memory `Cursor`.
//!
//! ## Quick start
//!
//! ```no_run
//! use erly_inspect::tracer_client::{connect, TraceEvent};
//!
//! // `dbg:trace_port(ip, 4711)` on the traced node sends frames here.
//! let mut client = connect("127.0.0.1:4711").unwrap();
//! while let Some(event) = client.next_event().unwrap() {
//!     match event {
//!         TraceEvent::Drop(n) => eprintln!("tracer dropped {n} messages"),
//!         other => eprintln!("{other:?}"),
//!     }
//! }
//! ```
//!
//! ## Background
//!
//! Erlang's `dbg` tracer can deliver its events to a TCP port via
//! `dbg:trace_port(ip, Port)`. The wire format is the same Op/Size framing
//! the file trace port uses: each frame is a one-byte Op (0 for an
//! ETF-encoded trace term, 1 for a dropped-message count) followed by a
//! big-endian `u32` size and `Size` bytes of body. `erly-trace-events` lifts
//! those bodies into typed events; this crate owns the socket, the framing
//! loop, and the iterator surface.
//!
//! If you are coming from the BEAM side: this is the Rust equivalent of
//! opening the IP trace port yourself and hand-reading the frames, except the
//! bodies come back as typed structs. A `{call, {M, F, A}}` trace tuple
//! becomes a [`TraceEvent`] with the module, function, and arity lifted into
//! an [`Mfa`], instead of a raw term you pattern-match by hand.
//!
//! ## Main entry points
//!
//! - [`TracerClient`] - the streaming reader, generic over `Read`. Construct
//!   directly over any reader with [`TracerClient::new`], or over a TCP
//!   connection via [`connect`] or [`TracerClientBuilder`].
//! - [`connect`] - open a TCP connection to the trace port and return a
//!   ready-to-iterate client.
//! - [`TracerClientBuilder`] - configure connect and per-read timeouts before
//!   opening the TCP connection.
//! - [`TracerClient::get_ref`], [`TracerClient::get_mut`], and
//!   [`TracerClient::into_inner`] - inspect, reconfigure, or recover the
//!   underlying reader.
//! - [`TracerClient::next_event`] - blocking pull of the next decoded event;
//!   the [`Iterator`] impl drives the same loop.
//! - [`TracerClient::next_event_resumable`] - blocking event read that
//!   retains partial frames across idle timeouts, identified by
//!   [`is_idle_timeout`].
//! - The event and payload types ([`TraceEvent`], [`TraceEventKind`], [`Mfa`],
//!   ...) are re-exported from `erly-trace-events` so you do not need a second
//!   dependency to match on results.
//!
//! ## Related crates
//!
//! - `erly-trace-events` - the format parser for the Op/Size frame and the
//!   ETF body. Use it directly when you already have the bytes (for example a
//!   file written by `dbg:trace_port(file, ...)`).
//! - `erly_inspect::trace::blocking` and `erly_inspect::trace::tokio` - higher-level,
//!   recipe-driven tracers that drive a remote node's `dbg` over the Erlang
//!   distribution protocol and feed the resulting IP trace port through this
//!   crate.
//!
//! ## Runtime stance and limitations
//!
//! Blocking. [`TracerClient`] blocks on the source's `read` call; there is no
//! async surface at this layer. For async tracing use `erly_inspect::trace::tokio`,
//! which drives this crate from one persistent blocking task per session.
//!
//! The framing has no resync: an unknown Op byte or a truncated header is
//! fatal and the reader stops. Declared frame bodies are capped at 64 MiB so
//! a corrupted size field cannot trigger a runaway allocation. The reader
//! keeps a single grow-only body buffer, so for high-throughput TCP sources
//! wrap the stream in `BufReader` to coalesce syscalls.
mod client;
mod error;

#[cfg(any(feature = "blocking", feature = "tokio"))]
pub(crate) use client::connect_with_timeout;
pub use client::{TracerClient, TracerClientBuilder, connect, is_idle_timeout};
pub use error::TracerError;

// Re-export the event types from erly-trace-events so callers do not need
// to depend on that crate directly. `EtfDecodeError` is also re-exported
// for callers matching on `TraceError::Etf(e)`.
pub use crate::deps::erly_trace_events::{
    EtfDecodeError, ExceptionClass, GcInfo, Mfa, PortRunningWhat, SendTarget, SeqEndpoint,
    SeqLabel, SeqSerial, SeqTraceInfo, SeqTraceMessage, Timestamp, TraceError, TraceEvent,
    TraceEventKind, TraceMessage, Tracee,
};
