use std::path::PathBuf;

use erly_symbols::Pid;

/// Errors produced by [`crate::FprofAnalysis::compute`].
///
/// The analysis state machine mirrors OTP's `fprof:trace_handler/4`
/// (`fprof.erl:2345-2547`).  OTP throws `{inconsistent_trace_data,
/// Module, Line, Context}` for trace shapes that cannot arise in a
/// well-formed fprof trace file but may appear in non-fprof trace
/// streams passed to this parser.  `FprofAnalysisError::InconsistentTrace`
/// maps those throw sites to a typed error so callers can fail-fast
/// rather than silently producing wrong OWN/ACC attribution.
#[derive(Debug, thiserror::Error)]
pub enum FprofAnalysisError {
    /// The trace stream contains an event whose stack state is
    /// inconsistent with what OTP's `fprof` state machine allows.
    ///
    /// OTP's `trace_handler/4` throws `{inconsistent_trace_data,
    /// Module, Line, Context}` at these sites; we surface that as a
    /// typed error instead.
    ///
    /// Typical cause: a non-fprof trace file fed to this parser, or
    /// a `Call` / `ReturnTo` / `In` / `GcEnd` event that arrives
    /// while the per-pid stack is in an unexpected state (suspended,
    /// garbage-collecting, or a non-suspend top on a scheduling `in`
    /// event).
    #[error(
        "inconsistent trace data for pid {pid:?} at {context}: \
         stack top is {stack_top}"
    )]
    InconsistentTrace {
        /// The pid whose stack was in an inconsistent state.
        pid: Pid,
        /// Short description of which OTP check was violated.
        /// Mirrors the `?MODULE:?LINE` context from OTP's throw.
        context: &'static str,
        /// Display name of the stack-top entry that was unexpected.
        stack_top: String,
    },
}

/// Errors produced by `erly-fprof` parsing.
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

    /// Framing-layer error forwarded from `erly-trace-events`.
    ///
    /// Boxed: `erly_trace_events::TraceError` is a large enum
    /// (>128 bytes); inlining inflates every `Result<T,
    /// FprofError>` for `clippy::result_large_err`.
    #[error("framing decode at frame {frame_index}: {source}")]
    Framing {
        /// Zero-based index of the frame that failed.
        frame_index: usize,
        #[source]
        /// Underlying framing error.
        source: Box<erly_trace_events::TraceError>,
    },

    /// ETF decode of a frame body failed.
    #[error("ETF decode at frame {frame_index}: {source}")]
    Etf {
        /// Zero-based index of the frame that failed.
        frame_index: usize,
        #[source]
        /// Underlying ETF decode error.
        source: erly_etf::DecodeError,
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
