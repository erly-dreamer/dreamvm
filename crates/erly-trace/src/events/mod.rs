//! Parse OTP binary trace files written by `dbg:trace_port(file, ...)`.
//!
//! Reads the bytes produced by Erlang's `erlang:trace/3` together with
//! the file trace port driver, and yields fully decoded [`TraceEvent`]
//! values keyed on the identity types from [`erly_symbols`]. Each event
//! is a send, receive, call, spawn, exit, link, scheduler, GC, port,
//! sequential-trace, or drop notification, with per-tag payload fields
//! lifted into typed structs and enums.
//!
//! ## Quick start
//!
//! ```
//! use erly_etf::{encode_with_prefix, Term};
//! use erly_symbols::{Atom, Pid};
//! use erly_trace::events::{TraceEvent, TraceEventKind};
//! use std::str::FromStr;
//!
//! // Build the wire shape `{trace, Pid, call, {M, F, A}}`.
//! let pid = Pid::new(Atom::from_str("nonode@nohost").unwrap(), 1, 0, 1);
//! let term = Term::Tuple(vec![
//!     Term::Atom(Atom::known("trace")),
//!     Term::Pid(pid),
//!     Term::Atom(Atom::known("call")),
//!     Term::Tuple(vec![
//!         Term::Atom(Atom::known("lists")),
//!         Term::Atom(Atom::known("reverse")),
//!         Term::SmallInteger(1),
//!     ]),
//! ]);
//!
//! // Encode with the 131 version prefix and decode back as a typed event.
//! let bytes = encode_with_prefix(&term);
//! let event = erly_trace::events::decode_event(&bytes).unwrap();
//!
//! // The call event lifts the MFA into a typed field.
//! match event {
//!     TraceEvent::Trace(msg) => match msg.event {
//!         TraceEventKind::Call { mfa, .. } => {
//!             assert_eq!(mfa.module.as_str(), "lists");
//!             assert_eq!(mfa.function.as_str(), "reverse");
//!             assert_eq!(mfa.arity, 1);
//!         }
//!         other => panic!("expected Call, got {other:?}"),
//!     },
//!     other => panic!("expected Trace, got {other:?}"),
//! }
//! ```
//!
//! ## Background
//!
//! Erlang's `erlang:trace/3` switches tracing on for one or more
//! processes or ports, and the tracer writes its events somewhere.
//! The file trace port (`dbg:trace_port(file, Filename)`) writes a
//! stream of Op-framed records: each frame starts with a one-byte Op
//! followed by a big-endian `u32`. An Op==0 frame carries `Size`
//! bytes of ETF; an Op==1 frame has no body, and its `u32` is a
//! dropped-message count. This crate lifts that stream into typed
//! events; the per-tag tuple shapes are matched once here so callers
//! do not redo the sifting work.
//!
//! If you are coming from Rust and have not worked with Erlang tracing
//! before: think of this crate as the typed reader for a binary format
//! that `perf record` or `bpftrace` might produce for the BEAM, with
//! the difference that the events are Erlang terms (atoms, pids,
//! ports, references) rather than native counter samples.
//!
//! ## Main entry points
//!
//! - [`events`] - the convenience iterator. Decodes frames, runs ETF
//!   decode, and projects each term to a typed [`TraceEvent`]. Stops
//!   on the first error.
//! - [`event_stream`] - the resilient sibling. Yields
//!   [`StreamItem<TraceEvent>`] and scans past framing errors instead
//!   of halting.
//! - [`frames`] / [`iter_frames`] - lower-level iterators over raw
//!   [`Frame`] values without ETF decoding. Useful for tools that want
//!   byte offsets, drop counts, or unknown-tag diagnostics.
//! - [`parse_event`] - decodes a single [`erly_etf::Term`] into a
//!   typed [`TraceEvent`]. Pair with `erly_etf::decode_with_prefix`
//!   when you already have the body bytes.
//! - [`decode_event`] - one-shot decode of raw ETF body bytes (with
//!   the leading 131 version byte) into a typed event.
//! - [`probe`] - cheap structural check for whether a byte slice
//!   looks like a binary trace file. Useful for routing bytes to the
//!   right parser when a tool reads several BEAM formats.
//! - [`TraceEvent`], [`TraceEventKind`], [`TraceMessage`],
//!   [`SeqTraceMessage`] - the typed event tree.
//!
//! ## Related crates
//!
//! - [`erly_etf`] - decodes the per-frame ETF blobs this crate
//!   projects into typed events.
//! - [`erly_symbols`] - identity types (`Pid`, `Port`, `Atom`, `Ref`,
//!   `Mfa`) carried by trace events.
//! - `crate::fprof` - sibling reader for the fprof binary trace
//!   format. [`probe`] and `crate::fprof::probe` are mutually
//!   exclusive: a detection ladder that runs both never routes the
//!   same bytes to both parsers.
//! - `erly-storage` - reader for `disk_log` halt and wrap logs.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. The crate
//! consumes `&[u8]` and the [`Frames`] / [`Events`] iterators borrow
//! from the input slice. File I/O, mmap, and streaming-from-socket
//! belong to the caller.
//!
//! Read-only. Writing trace files is the trace port driver's job; this
//! crate parses what the emulator wrote. The reader targets the trace
//! tag set emitted by OTP 26 and later. Older dialects surface as
//! [`TraceError::UnknownTraceTag`] or [`TraceError::UnknownTraceShape`].
//!
//! The `serde` feature (off by default) adds `Serialize` and
//! `Deserialize` derives on the public event types. [`TraceError`] is
//! not serde-derived because errors are returned at the call site,
//! not persisted.

mod error;
mod event;
mod frame;
mod parse;
mod stream;

pub use error::TraceError;
pub use event::{
    ExceptionClass, GcInfo, Mfa, PortRunningWhat, ReceiveMessage, SendTarget, SeqEndpoint,
    SeqLabel, SeqSerial, SeqTraceInfo, SeqTraceMessage, Timestamp, TimestampUnit, TraceEvent,
    TraceEventKind, TraceMessage, Tracee,
};
pub use frame::{Frame, Frames};
pub use stream::{EventStream, FrameStream, StreamItem};

// Re-export the ETF decode error so callers matching on
// `TraceError::Etf(e)` can name the inner type without a direct dep on
// `erly-etf`.
pub use erly_etf::DecodeError as EtfDecodeError;

// The rest of the vocabulary the parsed events carry: `parse_event`
// takes a `Term`, `TraceError::UnknownTraceShape` carries a
// `TermDescription`, and the tracee / target / registered-name shapes
// are the `erly-symbols` identity types.
pub use erly_etf::{Term, TermDescription};
pub use erly_symbols::{Atom, NodeName, Pid, Port, Ref};

/// Iterate the binary file framing without ETF decoding.
///
/// Errors are per-frame: a malformed frame returns `Err(TraceError)` and
/// the iterator stops (no resync). Use [`iter_frames`] for the resilient
/// iterator that scans past framing errors.
pub fn frames(bytes: &[u8]) -> Frames<'_> {
    Frames::new(bytes)
}

/// Streaming framing iterator with byte-level resync.
///
/// Yields [`StreamItem<Frame<'_>>`]. On any framing error the scanner
/// searches for the next candidate frame header rather than halting.
/// Yields [`StreamItem::Corruption`] with the skipped-byte count when a
/// candidate is found, or [`StreamItem::Error`] if no candidate exists
/// before end-of-input.
///
/// Use [`frames`] for the fail-fast framing iterator.
pub fn iter_frames(bytes: &[u8]) -> FrameStream<'_> {
    FrameStream::new(bytes)
}

/// Decode a single `erly_etf::Term` into a typed `TraceEvent`.
///
/// Pure; never panics on user input. All error cases surface as
/// `Err(TraceError)`.
pub fn parse_event(term: erly_etf::Term) -> Result<TraceEvent, TraceError> {
    parse::parse_event(term)
}

/// Decode a single Op==0 frame body (raw ETF bytes including the 131
/// version prefix) directly into a typed `TraceEvent`.
///
/// Convenience for streaming callers that have already framed the
/// body and would otherwise have to call
/// [`erly_etf::decode_with_prefix`] themselves and re-wrap the error.
pub fn decode_event(body: &[u8]) -> Result<TraceEvent, TraceError> {
    let term = erly_etf::decode_with_prefix(body)?;
    parse::parse_event(term)
}

/// Streaming event iterator with byte-level resync.
///
/// Yields [`StreamItem<TraceEvent>`].
///
/// - [`StreamItem::Event`]: successfully decoded trace event.
/// - [`StreamItem::Error`]: a well-framed payload that failed ETF
///   decode or typed-event projection (the iterator continues), or a
///   terminal framing error with no resync candidate; see
///   [`StreamItem::Error`].
/// - [`StreamItem::Corruption`]: framing was lost; the scanner found
///   the next candidate frame header. Treat the gap as a timing
///   discontinuity.
///
/// Use [`events`] for the fail-fast convenience iterator.
pub fn event_stream(bytes: &[u8]) -> EventStream<'_> {
    EventStream::new(bytes)
}

/// Convenience iterator: frames + ETF decode + typed projection.
///
/// `Drop` frames (Op==1) surface as [`TraceEvent::Drop`]. In-band
/// `{drop, N}` terms surface as `TraceEvent::Drop(N)`. Errors at either
/// layer surface as `Err(TraceError)`; the iterator stops on the first
/// error.
pub fn events(bytes: &[u8]) -> Events<'_> {
    Events {
        frames: Frames::new(bytes),
        done: false,
    }
}

/// Test whether `bytes` look like an OTP binary trace file.
///
/// Returns `true` when the bytes are structurally consistent with the
/// Op-framed binary trace format written by `dbg:trace_port(file, ...)`:
///
/// - **Op==0 frame**: first byte is `0x00`; the 4-byte big-endian size
///   field is nonzero and at most 16 MiB (the same cap the resync
///   scanner uses) and covers every prefix byte the probe inspects;
///   the ETF body begins at offset 5 with the version
///   byte `0x83` (131, `VERSION_MAGIC`). When the body opens with
///   `SMALL_TUPLE_EXT` (104) at arity >= 4 -- a shape generic trace
///   tuples share with fprof's call records -- the body is decoded and
///   rejected only when it is fprof's `{trace_ts, Pid, call, MFA,
///   {cp, _}, TS}` record; the `{cp, _}` annotation is fprof's own
///   match-spec message action (`fprof.erl trace_on/3`) and never
///   appears in a plain trace session. Ordinary `{trace, ...}` /
///   `{trace_ts, ...}` files of any arity probe `true`.
/// - **Op==1 frame**: first byte is `0x01`; the 4-byte size field is
///   the drop count (no body follows). An Op==1 opener is a plain
///   trace file -- unless the bytes are a `disk_log` segment, whose
///   magic `<<1,2,3,4>>` (`kernel/src/disk_log.hrl ?LOGMAGIC`) shares
///   the `0x01` lead byte; those probe `false` so a detection ladder
///   routes them to the disk-log reader.
///
/// Any input that `crate::fprof::probe` would accept is rejected here,
/// and vice versa, so a detection ladder that runs both probes never
/// routes the same bytes to both parsers.
///
/// False positives are bugs. False negatives on structurally degenerate
/// but technically valid inputs are acceptable (e.g. a truncated frame
/// body whose fprof-vs-generic content check cannot run).
///
/// # Byte layout
///
/// ```text
/// Op-0: [0x00] [size:u32be] [0x83] [tag] ...
/// Op-1: [0x01] [drop_count:u32be]
/// ```
///
/// This function never panics and never calls [`parse_event`] or
/// [`frames`]. For the shared arity-4-or-wider tuple shape it decodes at
/// most the first frame body (bounded by the same 16 MiB cap).
pub fn probe(bytes: &[u8]) -> bool {
    // ETF version byte: 131 decimal = 0x83.
    const ETF_VERSION: u8 = 0x83;
    // SMALL_TUPLE_EXT (104) -- the shape family shared with fprof.
    const SMALL_TUPLE_EXT: u8 = 104;
    // Size cap matching the resync scanner (16 MiB).
    const MAX_FRAME_SIZE: u32 = 16 * 1024 * 1024;

    if bytes.is_empty() {
        return false;
    }
    let op = bytes[0];
    match op {
        0x00 => {
            // Op==0: need at least the 5-byte header + ETF version + ETF tag.
            if bytes.len() < 7 {
                return false;
            }
            let size = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
            if size == 0 || size > MAX_FRAME_SIZE {
                return false;
            }
            // The declared body must cover every byte this probe
            // inspects: the version byte at offset 5 and the tag at
            // offset 6 (plus the tuple arity at offset 7 below) all
            // belong to the frame body, so a header declaring fewer
            // body bytes than it inspects is not structurally
            // consistent.
            if size < 2 {
                return false;
            }
            if bytes[5] != ETF_VERSION {
                return false;
            }
            let tag = bytes[6];
            if tag == SMALL_TUPLE_EXT {
                if bytes.len() < 8 || size < 3 {
                    return false;
                }
                if bytes[7] < 4 {
                    // Too short to be an fprof call record: generic trace
                    // tuple territory.
                    return true;
                }
                // Arity >= 4 is shared with fprof call records; decide on
                // content. A truncated or undecodable body is a false
                // negative by contract.
                let body = bytes.get(5..5 + size as usize).unwrap_or(&[]);
                match erly_etf::decode_with_prefix(body) {
                    Ok(term) => !is_fprof_call_record(&term),
                    Err(_) => false,
                }
            } else {
                true
            }
        }
        0x01 => {
            // Op==1: drop notification. The size field carries the drop count
            // (any u32 is valid); we just need the full 5-byte header. The
            // disk_log segment magic ?LOGMAGIC = <<1,2,3,4>>
            // (kernel/src/disk_log.hrl) shares this lead byte and must not
            // be claimed here.
            bytes.len() >= 5 && bytes[1..4] != [0x02, 0x03, 0x04]
        }
        _ => false,
    }
}

/// Whether a decoded term is fprof's call record
/// `{trace_ts, Pid, call, MFA, {cp, Caller}, TS}`.
///
/// The `{cp, _}` annotation is installed by fprof's fixed match spec
/// (`lib/tools/src/fprof.erl trace_on/3`), so a plain `dbg` session never
/// produces it. Both [`probe`] and `crate::fprof::probe` route on this
/// predicate, which is what keeps them mutually exclusive.
pub(crate) fn is_fprof_call_record(term: &Term) -> bool {
    match term {
        Term::Tuple(elements) if elements.len() == 6 => {
            matches!(elements.first(), Some(Term::Atom(a)) if a.as_str() == "trace_ts")
                && matches!(elements.get(2), Some(Term::Atom(a)) if a.as_str() == "call")
                && matches!(elements.get(4), Some(Term::Tuple(cp)) if cp.len() == 2
                    && matches!(cp.first(), Some(Term::Atom(a)) if a.as_str() == "cp"))
        }
        _ => false,
    }
}

/// Iterator returned by [`events`].
pub struct Events<'a> {
    frames: Frames<'a>,
    done: bool,
}

impl<'a> Iterator for Events<'a> {
    type Item = Result<TraceEvent, TraceError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let frame = self.frames.next()?;
        match frame {
            Err(e) => {
                self.done = true;
                Some(Err(e))
            }
            Ok(Frame::Drop { dropped }) => Some(Ok(TraceEvent::Drop(dropped))),
            Ok(Frame::Term { payload }) => {
                let term = match erly_etf::decode_with_prefix(payload) {
                    Ok(t) => t,
                    Err(e) => {
                        self.done = true;
                        return Some(Err(TraceError::Etf(e)));
                    }
                };
                let result = parse::parse_event(term);
                if result.is_err() {
                    self.done = true;
                }
                Some(result)
            }
        }
    }
}

/// The fail-fast contract is that the first error is terminal: `done`
/// latches, and the underlying [`Frames`] also parks at end-of-input on
/// its own errors. Stating it on the type makes it part of the type,
/// so adaptors that need fusing (`.flatten()`, `.zip()`,
/// `Iterator::fuse` as a no-op) can do so soundly.
impl std::iter::FusedIterator for Events<'_> {}
