//! Streaming iterator for fprof trace files.
//!
//! [`iter_events`] drives [`rizer_trace_events::iter_frames`] for byte-level
//! resync and layers fprof-dialect ETF decode on top.  Each item is a
//! [`StreamItem<FprofEvent, FprofError>`]:
//!
//! - [`StreamItem::Event`]: a decoded fprof event.
//! - [`StreamItem::Error`]: a well-framed body that failed ETF decode OR whose
//!   fprof-dialect projection failed (structural errors like `FrameShape` /
//!   `FieldShape`).  The iterator continues from the next frame.
//!   Note: unrecognised tags (unknown `trace_ts` event kinds) still surface as
//!   [`FprofEvent::Unknown`] for forward-compatibility; only structural failures
//!   on *known* tag shapes surface as `StreamItem::Error`.
//! - [`StreamItem::Corruption`]: framing was lost; the scanner found the next
//!   candidate frame header.  Treat as a timing discontinuity.
//!
//! Use [`crate::parse`] for the eager `Vec<FprofEvent>` convenience path.

use rizer_trace_events::{Frame, StreamItem};

use crate::error::FprofError;
use crate::event::FprofEvent;
use crate::parse::parse_event;

/// Streaming event iterator over a fprof trace byte slice.
///
/// Yields [`StreamItem<FprofEvent, FprofError>`].  Drives
/// [`rizer_trace_events::iter_frames`] for the binary framing layer with
/// byte-level resync, and layers fprof-dialect ETF decode on top.
///
/// Per-frame framing errors are wrapped in [`FprofError::Framing`]; ETF
/// decode errors in [`FprofError::Etf`]; structural fprof projection failures
/// in [`FprofError::FrameShape`] or [`FprofError::FieldShape`].  Unknown
/// `trace_ts` tags (forward-compat hatch) still surface as
/// [`FprofEvent::Unknown`].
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
    type Item = StreamItem<FprofEvent, FprofError>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.frames.next()? {
            // Framing was lost: wrap the cause as FprofError::Framing and
            // pass the Corruption marker through.
            StreamItem::Corruption {
                bytes_skipped,
                cause,
            } => Some(StreamItem::Corruption {
                bytes_skipped,
                cause: FprofError::Framing {
                    frame_index: self.frame_index,
                    source: Box::new(cause),
                },
            }),

            // A framing-layer error with no resync candidate: wrap and pass through.
            StreamItem::Error(e) => Some(StreamItem::Error(FprofError::Framing {
                frame_index: self.frame_index,
                source: Box::new(e),
            })),

            // Op==1 drop frame.
            StreamItem::Event(Frame::Drop { dropped }) => {
                self.frame_index += 1;
                Some(StreamItem::Event(FprofEvent::Drop { dropped }))
            }

            // Op==0 term frame: ETF decode then fprof projection.
            StreamItem::Event(Frame::Term { payload }) => {
                let idx = self.frame_index;
                self.frame_index += 1;

                // ETF decode failure: surface as StreamItem::Error(FprofError::Etf).
                let term = match rizer_etf::decode_with_prefix(payload) {
                    Ok(t) => t,
                    Err(e) => {
                        return Some(StreamItem::Error(FprofError::Etf {
                            frame_index: idx,
                            source: e,
                        }));
                    }
                };

                // fprof projection: structural failures surface as
                // StreamItem::Error(FprofError); unknown tags surface as
                // FprofEvent::Unknown (forward-compatibility hatch).
                match parse_event(term, idx) {
                    Ok(ev) => Some(StreamItem::Event(ev)),
                    Err(e) => Some(StreamItem::Error(e)),
                }
            }
        }
    }
}
