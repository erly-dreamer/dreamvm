//! Streaming iterator for fprof trace files.
//!
//! [`iter_events`] drives [`rizer_trace_events::iter_frames`] for byte-level
//! resync and layers fprof-dialect ETF decode on top.  Each item is a
//! [`StreamItem<FprofEvent>`]:
//!
//! - [`StreamItem::Event`]: a decoded fprof event.
//! - [`StreamItem::Error`]: a well-framed body that failed ETF decode.  The
//!   iterator continues from the next frame.  Per-frame fprof projection
//!   failures for unrecognised shapes surface as [`FprofEvent::Unknown`] rather
//!   than `Error`, consistent with fprof's existing forward-compatibility
//!   design.
//! - [`StreamItem::Corruption`]: framing was lost; the scanner found the next
//!   candidate frame header.  Treat as a timing discontinuity.
//!
//! Use [`crate::parse`] for the eager `Vec<FprofEvent>` convenience path.

use rizer_trace_events::{Frame, StreamItem};

use crate::event::FprofEvent;
use crate::parse::parse_event;

/// Streaming event iterator over a fprof trace byte slice.
///
/// Yields [`StreamItem<FprofEvent>`].  Drives
/// [`rizer_trace_events::iter_frames`] for the binary framing layer with
/// byte-level resync, and layers fprof-dialect ETF decode on top.
pub struct EventStream<'a> {
    frames: rizer_trace_events::FrameStream<'a>,
    frame_index: usize,
}

impl<'a> EventStream<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self {
            frames: rizer_trace_events::iter_frames(bytes),
            frame_index: 0,
        }
    }
}

impl<'a> Iterator for EventStream<'a> {
    type Item = StreamItem<FprofEvent>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.frames.next()? {
            // Framing was lost: pass the Corruption marker through unchanged.
            StreamItem::Corruption {
                bytes_skipped,
                cause,
            } => Some(StreamItem::Corruption {
                bytes_skipped,
                cause,
            }),

            // A framing-layer error with no resync candidate: pass through.
            StreamItem::Error(e) => Some(StreamItem::Error(e)),

            // Op==1 drop frame.
            StreamItem::Event(Frame::Drop { dropped }) => {
                self.frame_index += 1;
                Some(StreamItem::Event(FprofEvent::Drop { dropped }))
            }

            // Op==0 term frame: ETF decode then fprof projection.
            StreamItem::Event(Frame::Term { payload }) => {
                let idx = self.frame_index;
                self.frame_index += 1;

                // ETF decode failure is a well-framed-body error.  Surface as
                // StreamItem::Error so the consumer knows a frame was present
                // but undecodable.
                let term = match rizer_etf::decode_with_prefix(payload) {
                    Ok(t) => t,
                    Err(e) => {
                        return Some(StreamItem::Error(rizer_trace_events::TraceError::Etf(e)));
                    }
                };

                // fprof projection failure: surface as Unknown for forward
                // compatibility (unknown tags, port-tracee events, etc.).
                // Genuine structural failures (empty tuple, non-atom tag) also
                // end up here; they are rare and the Unknown variant preserves
                // the raw term for diagnostics.
                let ev = match parse_event(term.clone(), idx) {
                    Ok(ev) => ev,
                    Err(_) => FprofEvent::Unknown { term },
                };
                Some(StreamItem::Event(ev))
            }
        }
    }
}
