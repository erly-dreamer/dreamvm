use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum FprofError {
    #[error("filesystem read of {path:?} failed: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// Boxed: `rizer_trace_events::TraceError` is a large enum
    /// (>128 bytes); inlining inflates every `Result<T,
    /// FprofError>` for `clippy::result_large_err`.
    #[error("framing decode at frame {frame_index}: {source}")]
    Framing {
        frame_index: usize,
        #[source]
        source: Box<rizer_trace_events::TraceError>,
    },

    #[error("ETF decode at frame {frame_index}: {source}")]
    Etf {
        frame_index: usize,
        #[source]
        source: rizer_etf::DecodeError,
    },

    #[error("frame {frame_index} term has invalid shape: {detail}")]
    FrameShape { frame_index: usize, detail: String },

    #[error("frame {frame_index} field `{field}` has invalid shape: {detail}")]
    FieldShape {
        frame_index: usize,
        field: &'static str,
        detail: String,
    },
}
