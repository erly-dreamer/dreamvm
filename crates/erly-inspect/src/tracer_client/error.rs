//! Error type for the tracer client.

use std::io;

/// Errors produced by `TracerClient`.
#[derive(Debug, thiserror::Error)]
pub enum TracerError {
    /// Read source failure (TCP error, file truncation, ...).
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    /// Frame or event decode error from erly-trace-events.
    #[error("trace decode error: {0}")]
    Trace(#[from] crate::deps::erly_trace_events::TraceError),

    /// Frame Op byte was not 0 (term) or 1 (drop). The framing has no
    /// resync; the stream is unusable after this point.
    #[error("unknown frame op byte {op} (expected 0 or 1)")]
    UnknownFrameOp {
        /// The unrecognised Op byte.
        op: u8,
    },

    /// The declared frame body size exceeds the hard cap (64 MiB). A
    /// corrupted size field should not cause a multi-gigabyte allocation.
    #[error("oversized frame: declared body size {size} bytes exceeds the 64 MiB cap")]
    OversizedFrame {
        /// The declared size from the frame header.
        size: u32,
    },
}
