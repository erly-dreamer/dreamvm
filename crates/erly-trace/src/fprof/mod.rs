//! Parse OTP fprof binary trace files (`fprof.trace`) into a typed
//! event stream and aggregate them into a per-function timing table.
//!
//! `fprof:trace/2` writes a binary trace file recording every call,
//! return, scheduling switch, spawn, exit, and garbage collection on
//! the traced processes. This crate reads those bytes into typed
//! [`FprofEvent`] values and offers an [`FprofAnalysis`] aggregation
//! that mirrors `fprof:analyse/1`'s `{totals, true}` output.
//!
//! ## Quick start
//!
//! ```no_run
//! let profile = erly_trace::fprof::open("fprof.trace").unwrap();
//! for event in profile.events() {
//!     println!("{event:?}");
//! }
//!
//! // Aggregate into the per-MFA {cnt, acc, own} table that
//! // `fprof:analyse/1` produces.
//! let analysis =
//!     erly_trace::fprof::FprofAnalysis::compute(profile.events()).unwrap();
//! for (mfa, timing) in analysis.iter_mfa() {
//!     println!("{mfa:?}: cnt={} acc={} own={}",
//!         timing.cnt, timing.acc, timing.own);
//! }
//! ```
//!
//! ## Background
//!
//! An fprof trace file is a sequence of frames. Each frame is a 5-byte
//! header (an op byte plus a 4-byte big-endian size). An Op==0 frame
//! carries an ETF-encoded body: a `trace_ts` tuple
//! (`{trace_ts, Pid, Tag, ..., Timestamp}`) holding one traced event.
//! An Op==1 frame has no body; its size word is a dropped-message
//! count. The fprof dialect's distinctive shape is the call record
//! `{trace_ts, Pid, call, MFA, {cp, Caller}, TS}`, which carries a
//! `{cp, _}` annotation a plain trace file does not produce.
//!
//! If you are coming from Rust: `fprof` is Erlang/OTP's call-graph
//! profiler. `fprof:trace/2` starts tracing, `fprof:trace(stop)` stops
//! it and writes the binary trace file, and `fprof:analyse/1` reads
//! the file back and prints a per-function timing table. This crate
//! is the read-and-aggregate side in Rust; it does not write trace
//! files and cannot start a trace.
//!
//! ## Main entry points
//!
//! - [`open`] - read and parse a trace file from disk into an
//!   [`FprofProfile`].
//! - [`parse`] - parse trace bytes already in memory. Sans-io.
//! - [`iter_events`] - streaming iterator over trace bytes; yields
//!   events one at a time and resynchronises after framing corruption.
//! - [`probe`] - cheap byte-level check for whether a slice starts
//!   with an fprof frame. Useful when routing bytes between parsers.
//! - [`FprofProfile`] - the parsed profile. Walk via
//!   [`FprofProfile::events`] or infer trace flags via
//!   [`FprofProfile::observed_flags`].
//! - [`FprofEvent`] - the typed event enum (call, return_to, in, out,
//!   gc, spawn, exit, ...).
//! - [`FprofAnalysis`] / [`MfaTiming`] - per-MFA `{cnt, acc, own}`
//!   aggregation replicating `fprof:analyse/1`.
//! - [`FprofError`] - typed errors for each failure mode.
//!
//! ## Related crates
//!
//! - [`crate::events`] - the binary framing layer this crate
//!   composes. Re-exports [`StreamItem`], [`Timestamp`], and
//!   [`ExceptionClass`] so callers need no direct dep on it.
//! - [`erly_etf`] - decodes the ETF body of each frame.
//! - [`erly_symbols`] - the identity types ([`erly_symbols::Pid`],
//!   [`erly_symbols::Mfa`], [`erly_symbols::Atom`]) carried by events.
//!
//! ## Runtime stance and limitations
//!
//! [`parse`], [`iter_events`], and [`probe`] are sans-io: no sockets,
//! no runtime, no threads. [`open`] uses `std::fs` synchronously to
//! read the file. Read-only: this crate decodes trace files, it does
//! not write them.
//!
//! Timing aggregation handles only `NowStyle` timestamps (the only
//! kind `fprof:trace/2` writes). Monotonic and strict-monotonic
//! timestamps advance the call stack but contribute no time to
//! OWN/ACC. Unknown `trace_ts` tags surface as [`FprofEvent::Unknown`]
//! rather than producing an error, so a trace containing a tag this
//! crate does not model is still readable. The envelope is checked
//! before that fallback: a tuple needs an atom tag, a `trace_ts` tuple
//! needs at least four elements, and for a pid tracee the inner tag
//! must be an atom and the trailing timestamp must decode. A frame
//! failing those checks is an error, not [`FprofEvent::Unknown`].

mod analysis;
mod error;
mod event;
mod flags;
mod parse;
mod profile;
mod stream;

pub use analysis::{FprofAnalysis, MfaTiming};
pub use error::{FprofAnalysisError, FprofError};
pub use event::{FprofEvent, FprofMfaArgs, GcKind};
pub use flags::ObservedFlags;
pub use profile::{FprofProfile, open, parse};
pub use stream::EventStream;

// Re-export canonical types from `erly-trace`'s `events` module so callers do
// not need to import them from `crate::events` directly.
pub use crate::events::{ExceptionClass, StreamItem, Timestamp};

// Re-export the identity types carried by public event fields so
// callers pattern-matching on FprofEvent / FprofMfaArgs can name
// them without a direct dep on erly-symbols.
pub use erly_symbols::{Atom, Mfa, Pid};

// Re-export the term types carried by public fields and variants
// (`FprofEvent::{Gc, Exception, Exit, Unknown}`, `FprofMfaArgs::Args`,
// `FprofError::Etf`) so callers need no direct `erly-etf` dependency.
pub use erly_etf::{DecodeError, Term};

// `FprofError::Framing` sources the trace-file framing error.
pub use crate::events::TraceError;

/// Test whether `bytes` look like an OTP fprof binary trace file.
///
/// Returns `true` when the bytes are structurally consistent with a trace
/// file written by `fprof:trace/2`. The check inspects the first frame only;
/// it never calls [`parse`] or [`open`].
///
/// The fprof discriminator is the content of the first op-0 frame's ETF body:
///
/// - Op byte must be `0x00` (fprof always opens with a term record, never
///   with an op-1 drop frame).
/// - 4-byte big-endian size field must be nonzero and at most 16 MiB, and
///   the whole body must be present.
/// - The body decodes as ETF (version byte `0x83`).
/// - The decoded term is fprof's call record
///   `{trace_ts, Pid, call, MFA, {cp, Caller}, TS}`. The `{cp, _}` element
///   is fprof's own match-spec message action
///   (`fprof.erl trace_on/3: [{'_', [], [{message, {{cp, {caller}}}}]}]`),
///   so it is definitive producer evidence. Every fprof capture committed
///   under `tests/fixtures/fprof/` opens with one.
///
/// Any input accepted here is rejected by `crate::events::probe` and
/// vice versa, so the two probes partition the op-framed trace family.
///
/// False positives are bugs. False negatives on structurally degenerate
/// inputs are acceptable: a file whose first record is a non-call fprof
/// event (`in`, `out`, spawn, GC, or a verbose-mode send) has no
/// first-frame fprof evidence and is left to the generic trace reader,
/// which decodes the same frames.
///
/// # Byte layout
///
/// ```text
/// op-0: [0x00] [size:u32be] [0x83] [tag=104] [arity=6] ...
/// ```
///
/// This function never panics and never calls [`parse`]. It decodes at
/// most the first frame body (bounded by the same 16 MiB cap the resync
/// scanner uses).
pub fn probe(bytes: &[u8]) -> bool {
    // ETF version byte per OTP external.h:84.
    const ETF_VERSION: u8 = 0x83;
    // SMALL_TUPLE_EXT per OTP external.h.
    const SMALL_TUPLE_EXT: u8 = 104;
    // Size cap matching the ADR 0020 resync scanner (16 MiB).
    const MAX_FRAME_SIZE: u32 = 16 * 1024 * 1024;

    // Need at least: op(1) + size(4) + etf_version(1) + etf_tag(1) + arity(1) = 8 bytes.
    if bytes.len() < 8 {
        return false;
    }
    // fprof always opens with an Op==0 frame (a term record); Op==1 is a drop
    // notification, which only plain trace files ever have as their first frame.
    if bytes[0] != 0x00 {
        return false;
    }
    let size = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    if size == 0 || size > MAX_FRAME_SIZE {
        return false;
    }
    if bytes[5] != ETF_VERSION {
        return false;
    }
    if bytes[6] != SMALL_TUPLE_EXT {
        return false;
    }
    let body = bytes.get(5..5 + size as usize).unwrap_or(&[]);
    match erly_etf::decode_with_prefix(body) {
        Ok(term) => crate::events::is_fprof_call_record(&term),
        Err(_) => false,
    }
}

/// Streaming iterator over an fprof trace byte slice.
///
/// Returns an [`EventStream`] that yields
/// [`StreamItem<FprofEvent, FprofError>`]:
/// - [`StreamItem::Event`]: a decoded fprof event.
/// - [`StreamItem::Error`]: either a well-framed body that failed ETF
///   decode or fprof-dialect projection with a structural error
///   ([`FprofError::FrameShape`] / [`FprofError::FieldShape`]; the
///   iterator continues from the next frame), or a framing error with
///   no resync candidate ([`FprofError::Framing`], terminal: the
///   underlying scanner is exhausted and later polls return `None`).
/// - [`StreamItem::Corruption`]: framing was lost; the scanner found the
///   next candidate frame header. Treat the gap as a timing
///   discontinuity.
///
/// Unrecognised `trace_ts` tags surface as [`FprofEvent::Unknown`]
/// once the frame passes the envelope checks described in the
/// [module documentation](self).
///
/// Use [`parse`] for the eager `Vec<FprofEvent>` convenience path.
pub fn iter_events(bytes: &[u8]) -> EventStream<'_> {
    EventStream::new(bytes)
}
