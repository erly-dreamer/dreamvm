//! Streaming iterator for fprof trace files.
//!
//! [`iter_events`] drives [`crate::events::iter_frames`] for
//! byte-level resync and layers fprof-dialect ETF decode on top. Each
//! item is a [`StreamItem<FprofEvent, FprofError>`]; the per-variant
//! outcomes are documented on [`iter_events`].
//!
//! Use [`crate::fprof::parse`] for the eager `Vec<FprofEvent>` convenience path.

use crate::events::{Frame, StreamItem};

use crate::fprof::error::FprofError;
use crate::fprof::event::FprofEvent;
use crate::fprof::parse::parse_event;

/// Streaming event iterator over an fprof trace byte slice.
///
/// Yields [`StreamItem<FprofEvent, FprofError>`]. Drives
/// [`crate::events::iter_frames`] for the binary framing layer with
/// byte-level resync, and layers fprof-dialect ETF decode on top.
///
/// Per-frame framing errors are wrapped in [`FprofError::Framing`]; ETF
/// decode errors in [`FprofError::Etf`]; structural fprof projection
/// failures in [`FprofError::FrameShape`] or [`FprofError::FieldShape`].
/// Unknown `trace_ts` tags surface as [`FprofEvent::Unknown`] once the
/// frame passes the envelope checks in the [`crate::fprof`] module
/// documentation.
pub struct EventStream<'a> {
    frames: crate::events::FrameStream<'a>,
    frame_index: usize,
}

impl<'a> EventStream<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self {
            frames: crate::events::iter_frames(bytes),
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
                let term = match erly_etf::decode_with_prefix(payload) {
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
