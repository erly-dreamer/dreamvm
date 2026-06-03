//! Read-only reader for OTP fprof binary trace files.
//!
//! Composes [`erly_trace_events::frames`] for the binary file
//! framing (5-byte header + ETF body, defined by `dbg.erl`'s
//! `read_term/2` at lines 2667-2693) and decodes the
//! fprof-dialect terms (the `{cp, CP}` annotation on call
//! records is fprof-specific) locally.
//!
//! Layer 3 composition crate. [`parse`] is sans-io; [`open`]
//! uses `std::fs` synchronously.
//!
//! See `docs/crates/erly-fprof.md` for the full scope, format
//! details, and trust model.
//!
//! ## Quick start
//!
//! ```no_run
//! let profile = erly_fprof::open("fprof.trace").unwrap();
//! for event in profile.events() {
//!     println!("{event:?}");
//! }
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod analysis;
mod error;
mod event;
mod flags;
mod parse;
mod profile;
mod stream;

pub use analysis::{FprofAnalysis, MfaTiming};
pub use error::{FprofAnalysisError, FprofError};
pub use event::{FprofEvent, FprofMfa, FprofMfaArgs, GcKind};
pub use flags::ObservedFlags;
pub use profile::{FprofProfile, open, parse};
pub use stream::EventStream;

// Re-export canonical types from erly-trace-events so consumers do
// not need a direct dep on that crate.
pub use erly_trace_events::{ExceptionClass, StreamItem, Timestamp};

/// Test whether `bytes` look like an OTP fprof binary trace file.
///
/// Returns `true` when the bytes are structurally consistent with a trace
/// file written by `fprof:trace/2`. The check is a bounded structural
/// inspection of the first frame only; it never calls [`parse`] or [`open`].
///
/// The fprof discriminator (per ADR 0018) is the shape of the first Op==0
/// frame's ETF body:
///
/// - Op byte must be `0x00` (fprof always opens with a call record, never
///   with an Op==1 drop frame).
/// - 4-byte big-endian size field must be nonzero and at most 16 MiB.
/// - ETF body starts at offset 5 with version byte `0x83`.
/// - ETF tag at offset 6 must be `SMALL_TUPLE_EXT` (104,
///   `erts/emulator/beam/external.h`).
/// - Arity byte at offset 7 must be >= 4, consistent with
///   `{trace, Pid, Tag, ...}` (4-arity) and `{trace_ts, Pid, Tag, ..., TS}`
///   (5-arity or 6-arity for fprof's `{cp, CP}` call records).
///
/// Any input accepted here is rejected by `erly_trace_events::probe` and
/// vice versa (mutual exclusion within the op-framed family, ADR 0018).
///
/// False positives are bugs. False negatives on structurally degenerate
/// inputs are acceptable (per ADR 0018).
///
/// # Byte layout
///
/// ```text
/// Op-0: [0x00] [size:u32be] [0x83] [tag=104] [arity>=4] ...
/// ```
///
/// This function never panics, never allocates, and never calls [`parse`].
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
    // fprof always opens with an Op==0 frame (a call record); Op==1 is a drop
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
    // Arity >= 4 matches {trace, Pid, Tag, ...} and {trace_ts, ...} shapes.
    bytes[7] >= 4
}

/// Streaming iterator over a fprof trace byte slice.
///
/// Yields [`StreamItem<FprofEvent, FprofError>`]:
/// - [`StreamItem::Event`]: a decoded fprof event.
/// - [`StreamItem::Error`]: a well-framed body that failed ETF decode or whose
///   fprof-dialect projection failed with a structural error (`FrameShape` /
///   `FieldShape`).  The iterator continues from the next frame.
/// - [`StreamItem::Corruption`]: framing was lost; the scanner found the next
///   candidate frame header.  Treat the gap as a timing discontinuity.
///
/// Unrecognised `trace_ts` tags (unknown event kinds) still surface as
/// [`FprofEvent::Unknown`] for forward-compatibility.  Only structural failures
/// on *known* tag shapes surface as `StreamItem::Error`.
///
/// Use [`parse`] for the eager `Vec<FprofEvent>` convenience path.
pub fn iter_events(bytes: &[u8]) -> EventStream<'_> {
    EventStream::new(bytes)
}
