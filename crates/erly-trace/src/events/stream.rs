//! Streaming iterator with byte-level resync for corrupted trace files.
//!
//! The [`StreamItem`] enum distinguishes three outcomes:
//! - [`StreamItem::Event`]: a successfully decoded event.
//! - [`StreamItem::Error`]: a well-framed payload that failed to decode
//!   into a typed event. The iterator position advances past the bad
//!   frame and continues.
//! - [`StreamItem::Corruption`]: framing was lost entirely. The
//!   scanner advanced `bytes_skipped` bytes past the error position to
//!   find the next plausible frame header. The caller should treat the
//!   gap as a timing discontinuity (missing events, unknown duration).
//!
//! **`Error` vs `Corruption`**: the distinction matters to callers:
//!
//! - `Error` means the frame header was valid and the body was fully
//!   present, but the bytes inside did not decode into a recognised
//!   event. Position is known; no bytes are unaccounted for.
//! - `Corruption` means the framing itself was broken (truncated
//!   header, truncated body, or unknown op byte). An unknown number of
//!   bytes between the error point and the next found header may
//!   contain events we will never see. The caller should reset any
//!   per-process accumulated state.

use crate::events::error::TraceError;
use crate::events::frame::Frame;
use crate::events::parse;

const MAX_FRAME_SIZE: u32 = 16 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// An item yielded by the streaming iterators in this crate.
///
/// Generic over the event type `E` and the error type `Err`. The
/// default `Err = TraceError` keeps the framing-layer and event-layer
/// iterators unchanged: `StreamItem<Frame<'_>>` and
/// `StreamItem<TraceEvent>` both use `Err = TraceError`. The fprof
/// module (`crate::fprof`) sets `Err = FprofError` so per-frame fprof
/// projection failures surface as typed errors rather than being
/// silently swallowed.
#[derive(Debug, Clone)]
pub enum StreamItem<E, Err = TraceError> {
    /// A successfully decoded event.
    Event(E),

    /// Either a frame was valid at the framing layer but its payload
    /// did not decode into a typed event (the iterator advances past
    /// the bad frame and continues), or framing was lost and no resync
    /// candidate exists before end-of-input (the error is terminal and
    /// the iterator yields nothing further).
    Error(Err),

    /// Framing was lost. The scanner advanced `bytes_skipped` bytes
    /// forward from the error point to the next candidate frame
    /// header. Any events in the gap are unrecoverable.
    Corruption {
        /// Bytes skipped past the error point to reach the next
        /// candidate frame header. Always at least one: the header that
        /// failed cannot itself be accepted as a candidate. This counts
        /// bytes, not lost events.
        bytes_skipped: usize,
        /// The framing error that triggered the resync scan.
        cause: Err,
    },
}

// ---------------------------------------------------------------------------
// iter_frames: framing-layer streaming iterator
// ---------------------------------------------------------------------------

/// Streaming framing iterator with byte-level resync.
///
/// Yields [`StreamItem<Frame<'_>>`]. On framing error the scanner
/// looks for the next plausible frame header rather than halting.
///
/// Use [`crate::events::frames`] for the fail-fast framing iterator.
pub struct FrameStream<'a> {
    bytes: &'a [u8],
    pos: usize,
    /// Set once the scanner exhausted the input without finding a candidate.
    done: bool,
}

impl<'a> FrameStream<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            pos: 0,
            done: false,
        }
    }
}

impl<'a> Iterator for FrameStream<'a> {
    type Item = StreamItem<Frame<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }

        let remaining = self.bytes.len() - self.pos;
        if remaining == 0 {
            self.done = true;
            return None;
        }

        if remaining < 5 {
            let error = TraceError::TruncatedFrameHeader { remaining };
            let scan_start = self.pos;
            self.pos = self.bytes.len();
            return match resync(self.bytes, scan_start, error) {
                Some((candidate_pos, corruption_item)) => {
                    self.pos = candidate_pos;
                    Some(corruption_item)
                }
                None => {
                    self.done = true;
                    // No resync candidate found before end-of-input.  Surface
                    // the original framing error and stop.
                    let error = TraceError::TruncatedFrameHeader { remaining };
                    Some(StreamItem::Error(error))
                }
            };
        }

        let op = self.bytes[self.pos];
        let size = u32::from_be_bytes([
            self.bytes[self.pos + 1],
            self.bytes[self.pos + 2],
            self.bytes[self.pos + 3],
            self.bytes[self.pos + 4],
        ]);

        match op {
            0 => {
                let size_usize = size as usize;
                let body_remaining = self.bytes.len() - (self.pos + 5);
                if size_usize > body_remaining {
                    let error = TraceError::TruncatedFrameBody {
                        declared_size: size,
                        remaining: body_remaining,
                    };
                    let scan_start = self.pos;
                    self.pos = self.bytes.len();
                    return match resync(self.bytes, scan_start, error) {
                        Some((candidate_pos, corruption_item)) => {
                            self.pos = candidate_pos;
                            Some(corruption_item)
                        }
                        None => {
                            self.done = true;
                            let error = TraceError::TruncatedFrameBody {
                                declared_size: size,
                                remaining: body_remaining,
                            };
                            Some(StreamItem::Error(error))
                        }
                    };
                }
                let body_start = self.pos + 5;
                let payload = &self.bytes[body_start..body_start + size_usize];
                self.pos = body_start + size_usize;
                Some(StreamItem::Event(Frame::Term { payload }))
            }
            1 => {
                self.pos += 5;
                Some(StreamItem::Event(Frame::Drop { dropped: size }))
            }
            _ => {
                let error = TraceError::UnknownFrameOp { op };
                let scan_start = self.pos;
                self.pos = self.bytes.len();
                match resync(self.bytes, scan_start, error) {
                    Some((candidate_pos, corruption_item)) => {
                        self.pos = candidate_pos;
                        Some(corruption_item)
                    }
                    None => {
                        self.done = true;
                        let error = TraceError::UnknownFrameOp { op };
                        Some(StreamItem::Error(error))
                    }
                }
            }
        }
    }
}

/// `done` latches on every path that returns `None`, and the
/// end-of-input path sets it before returning, so the scanner never
/// resumes once exhausted. Stating it on the type lets adaptors that
/// need fusing rely on it.
impl std::iter::FusedIterator for FrameStream<'_> {}

// ---------------------------------------------------------------------------
// EventStream: full event-level streaming iterator
// ---------------------------------------------------------------------------

/// Streaming event iterator with byte-level resync.
///
/// Yields [`StreamItem<crate::events::TraceEvent>`].
///
/// - [`StreamItem::Event`]: successfully decoded trace event.
/// - [`StreamItem::Error`]: a well-framed body that failed ETF decode
///   or typed event projection (the iterator continues), or a terminal
///   framing error with no resync candidate; see [`StreamItem::Error`].
/// - [`StreamItem::Corruption`]: framing was lost; the scanner found
///   the next candidate frame header and continues from there.
///
/// Use [`crate::events::events`] for the fail-fast convenience iterator.
pub struct EventStream<'a> {
    frames: FrameStream<'a>,
}

impl<'a> EventStream<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self {
            frames: FrameStream::new(bytes),
        }
    }
}

impl<'a> Iterator for EventStream<'a> {
    type Item = StreamItem<crate::events::event::TraceEvent>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.frames.next()? {
            StreamItem::Corruption {
                bytes_skipped,
                cause,
            } => Some(StreamItem::Corruption {
                bytes_skipped,
                cause,
            }),
            StreamItem::Error(e) => Some(StreamItem::Error(e)),
            StreamItem::Event(Frame::Drop { dropped }) => Some(StreamItem::Event(
                crate::events::event::TraceEvent::Drop(dropped),
            )),
            StreamItem::Event(Frame::Term { payload }) => {
                // ETF decode failure is a per-frame Error (well-framed, bad payload).
                let term = match erly_etf::decode_with_prefix(payload) {
                    Ok(t) => t,
                    Err(e) => return Some(StreamItem::Error(TraceError::Etf(e))),
                };
                // Typed-event-projection failure is also a per-frame Error.
                match parse::parse_event(term) {
                    Ok(ev) => Some(StreamItem::Event(ev)),
                    Err(e) => Some(StreamItem::Error(e)),
                }
            }
        }
    }
}

/// Inherited from the [`FrameStream`] it wraps: `next` short-circuits
/// on the inner `None` and holds no state of its own.
impl std::iter::FusedIterator for EventStream<'_> {}

// ---------------------------------------------------------------------------
// Resync scanner (ADR 0020)
// ---------------------------------------------------------------------------

/// Plausibility test for a slice starting at a prospective Op==0 term
/// header: nonzero body length at most `MAX_FRAME_SIZE` whose body
/// fits the input, followed by the ETF version prefix byte. Requires
/// at least 6 bytes so the version byte is in bounds.
fn plausible_term_header(bytes: &[u8]) -> bool {
    if bytes.len() < 6 || bytes[0] != 0x00 {
        return false;
    }
    let size = u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]);
    size > 0 && size <= MAX_FRAME_SIZE && size as usize + 5 <= bytes.len() && bytes[5] == 0x83
}

/// Candidate test for a slice starting at a prospective frame header
/// of either op. Used to judge whether the bytes after an over-cap
/// drop-count header look like a plausible frame boundary. Op `0x01`
/// needs only the 5-byte header.
fn plausible_frame_start(bytes: &[u8]) -> bool {
    bytes.len() >= 5 && (bytes[0] == 0x01 || plausible_term_header(bytes))
}

/// Scan forward from `scan_start` for the next plausible frame
/// header. A candidate is accepted when all of the following hold:
///
/// 1. The byte at `p` is `0x00` or `0x01`.
/// 2. For Op `0x00`, the four bytes at `p+1..p+5` decode as a
///    big-endian `u32` body length at most `MAX_FRAME_SIZE` (16 MiB).
///    For Op `0x01` the word is a drop *count*, not a length, and any
///    `u32` is accepted, because the main scanner accepts every drop
///    count (`Frame::Drop`) and the recovery heuristic must not be
///    stricter than the path it resumes into.
/// 3. For Op `0x00`: the declared body fits within the remaining bytes
///    (`p + 5 + size <= input.len()`).
/// 4. For Op `0x00`: the byte at `p + 5` is `0x83` (ETF version
///    prefix). This one-byte probe eliminates the majority of
///    false-positive frame starts mid-payload without a full ETF
///    decode attempt.
/// 5. For Op `0x01` with an over-cap count: no plausible term header
///    may start inside the candidate's own 5-byte span (a real frame
///    header there outranks the junk drop candidate that overlaps
///    it), and the header must end the input or be followed by a
///    plausible frame boundary. Both extra checks reject the common
///    stray-`0x01`-with-huge-tail-word false candidate that would
///    otherwise swallow the following real frame.
///
/// Returns `Some((candidate_pos, StreamItem::Corruption { bytes_skipped, cause }))`
/// on success, or `None` if no candidate was found before end-of-input.
///
/// The plausibility bound is a heuristic to reduce false-positive
/// frame starts, not a protocol limit or security cap: the main
/// scanner accepts a frame of any declared size, and a send or receive
/// event carrying a large message term can exceed it. Only a resync
/// scan applies the bound, so it skips a genuine larger frame as
/// corruption.
fn resync<E>(bytes: &[u8], scan_start: usize, cause: TraceError) -> Option<(usize, StreamItem<E>)> {
    let mut p = scan_start;
    while p + 5 <= bytes.len() {
        let op = bytes[p];
        if op != 0x00 && op != 0x01 {
            p += 1;
            continue;
        }

        let size = u32::from_be_bytes(bytes[p + 1..p + 5].try_into().unwrap());
        if op == 0x01 {
            if size <= MAX_FRAME_SIZE {
                // Drop-count header: the word is a count, not a body
                // length. Accept it like the main scanner does.
                let bytes_skipped = p - scan_start;
                return Some((
                    p,
                    StreamItem::Corruption {
                        bytes_skipped,
                        cause,
                    },
                ));
            }
            // Over-cap drop count: any count is valid in a well-formed
            // file, but mid-corruption a stray `0x01` with a huge tail
            // word is a common false candidate that would swallow the
            // start of the following real frame. Prefer a plausible
            // term header that starts inside the candidate's own span,
            // and otherwise accept only when the header ends the
            // input or a plausible frame boundary follows.
            let overlaps_term_header =
                ((p + 1)..(p + 5)).any(|q| plausible_term_header(&bytes[q..]));
            let after = p + 5;
            if !overlaps_term_header
                && (after == bytes.len() || plausible_frame_start(&bytes[after..]))
            {
                let bytes_skipped = p - scan_start;
                return Some((
                    p,
                    StreamItem::Corruption {
                        bytes_skipped,
                        cause,
                    },
                ));
            }
            p += 1;
            continue;
        }
        if size > MAX_FRAME_SIZE {
            p += 1;
            continue;
        }

        if op == 0x00 {
            let body_start = p + 5;
            let body_end = body_start + size as usize;
            if body_end > bytes.len() {
                p += 1;
                continue;
            }
            // Cheap ETF version-prefix probe.
            if size == 0 || bytes[body_start] != 0x83 {
                p += 1;
                continue;
            }
        }

        // Candidate accepted.
        let bytes_skipped = p - scan_start;
        return Some((
            p,
            StreamItem::Corruption {
                bytes_skipped,
                cause,
            },
        ));
    }
    None
}
