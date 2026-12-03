use std::path::PathBuf;

use erly_symbols::Atom;

/// Typed failures from reading a TTB session: filesystem reads,
/// `.ti` metadata decode failures, missing config keys, and per-node
/// trace decode failures.
#[derive(Debug, thiserror::Error)]
pub enum TtbError {
    #[error("filesystem read of {path:?} failed: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("TTB session at {root:?} has no .ti metadata files")]
    NoNodes { root: PathBuf },

    #[error(
        "TTB metadata frame at offset {offset} declares {declared} bytes but only {remaining} remain"
    )]
    MetadataTruncated {
        offset: usize,
        declared: usize,
        remaining: usize,
    },

    #[error("TTB metadata ETF decode at offset {offset}: {source}")]
    MetadataEtf {
        offset: usize,
        #[source]
        source: erly_etf::DecodeError,
    },

    /// A `.ti` metadata file failed to parse, tagged with the sidecar
    /// path that produced it. `source` is the underlying parse error
    /// (`MetadataTruncated`, `MetadataEtf`, or `MetadataFrameShape`)
    /// raised by the direct parse path; the wrapper carries the path
    /// because the bare parse variants have no file context.
    #[error("TTB metadata parse failed for {path:?}")]
    MetadataParse {
        path: PathBuf,
        #[source]
        source: Box<TtbError>,
    },

    #[error("TTB metadata frame at offset {offset} has unrecognised shape: {detail}")]
    MetadataFrameShape { offset: usize, detail: String },

    #[error(
        "TTB metadata at {path:?} has no usable `node` key (key absent, or its value is not an atom)"
    )]
    NodeKeyMissing { path: PathBuf },

    #[error("trace decode for node `{node}`: {source}")]
    Trace {
        node: Atom,
        // Boxed: crate::events::TraceError is a large enum
        // (>128 bytes); inlining inflates every Result<T, TtbError>
        // for clippy::result_large_err.
        #[source]
        source: Box<crate::events::TraceError>,
    },

    #[error("unknown node: `{name}`")]
    UnknownNode { name: Atom },
}
