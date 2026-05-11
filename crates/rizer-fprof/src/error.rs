use std::path::PathBuf;

/// Errors produced by `rizer-fprof` parsing.
#[derive(Debug, thiserror::Error)]
pub enum FprofError {
    /// Filesystem read failed.
    #[error("filesystem read of {path:?} failed: {source}")]
    Io {
        /// Path that could not be read.
        path: PathBuf,
        #[source]
        /// Underlying I/O error.
        source: std::io::Error,
    },

    /// Framing-layer error forwarded from `rizer-trace-events`.
    ///
    /// Boxed: `rizer_trace_events::TraceError` is a large enum
    /// (>128 bytes); inlining inflates every `Result<T,
    /// FprofError>` for `clippy::result_large_err`.
    #[error("framing decode at frame {frame_index}: {source}")]
    Framing {
        /// Zero-based index of the frame that failed.
        frame_index: usize,
        #[source]
        /// Underlying framing error.
        source: Box<rizer_trace_events::TraceError>,
    },

    /// ETF decode of a frame body failed.
    #[error("ETF decode at frame {frame_index}: {source}")]
    Etf {
        /// Zero-based index of the frame that failed.
        frame_index: usize,
        #[source]
        /// Underlying ETF decode error.
        source: rizer_etf::DecodeError,
    },

    /// A frame's top-level term had an invalid or unrecognised shape.
    #[error("frame {frame_index} term has invalid shape: {detail}")]
    FrameShape {
        /// Zero-based index of the frame that failed.
        frame_index: usize,
        /// Human-readable description of the unexpected shape.
        detail: String,
    },

    /// A field within a recognised event tuple had an unexpected shape.
    #[error("frame {frame_index} field `{field}` has invalid shape: {detail}")]
    FieldShape {
        /// Zero-based index of the frame that failed.
        frame_index: usize,
        /// Name of the field whose shape was wrong (e.g. `"call.cp"`).
        field: &'static str,
        /// Human-readable description of the unexpected shape.
        detail: String,
    },
}
