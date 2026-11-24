//! Binary file framing for OTP trace files.
//!
//! The format is defined by `dbg`'s `read_term/2`: each frame begins
//! with a 5-byte header `[Op, S0, S1, S2, S3]` where
//! `Size = S0<<24 | S1<<16 | S2<<8 | S3` (big-endian u32).
//! - Op 0: `Size` bytes of ETF follow.
//! - Op 1: no body; `Size` is a drop count.

use crate::events::error::TraceError;

/// One frame from the binary trace file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Frame<'a> {
    /// Op==0: the body is `Size` bytes of ETF.
    Term {
        /// The raw ETF payload bytes, borrowed from the input.
        #[cfg_attr(feature = "serde", serde(borrow))]
        payload: &'a [u8],
    },
    /// Op==1: a drop-count notification. No body.
    Drop {
        /// Number of trace messages that were dropped.
        dropped: u32,
    },
}

/// Iterator over the binary file framing.
pub struct Frames<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Frames<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }
}

impl<'a> Iterator for Frames<'a> {
    type Item = Result<Frame<'a>, TraceError>;

    fn next(&mut self) -> Option<Self::Item> {
        let remaining = self.bytes.len() - self.pos;
        if remaining == 0 {
            return None;
        }
        if remaining < 5 {
            self.pos = self.bytes.len();
            return Some(Err(TraceError::TruncatedFrameHeader { remaining }));
        }

        let op = self.bytes[self.pos];
        let size = u32::from_be_bytes([
            self.bytes[self.pos + 1],
            self.bytes[self.pos + 2],
            self.bytes[self.pos + 3],
            self.bytes[self.pos + 4],
        ]);
        self.pos += 5;

        match op {
            0 => {
                let size_usize = size as usize;
                let body_remaining = self.bytes.len() - self.pos;
                if size_usize > body_remaining {
                    self.pos = self.bytes.len();
                    Some(Err(TraceError::TruncatedFrameBody {
                        declared_size: size,
                        remaining: body_remaining,
                    }))
                } else {
                    let payload = &self.bytes[self.pos..self.pos + size_usize];
                    self.pos += size_usize;
                    Some(Ok(Frame::Term { payload }))
                }
            }
            1 => Some(Ok(Frame::Drop { dropped: size })),
            op => {
                self.pos = self.bytes.len();
                Some(Err(TraceError::UnknownFrameOp { op }))
            }
        }
    }
}

/// Every error arm parks `pos` at end-of-input, and `pos == len` yields
/// `None` for good, so the iterator never resumes after returning
/// `None`. Stating it on the type lets adaptors that need fusing rely
/// on it.
impl std::iter::FusedIterator for Frames<'_> {}
