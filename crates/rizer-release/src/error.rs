//! Error types for `rizer-release`.
//!
//! All variants surface structural problems in the tarball or `.rel` term.
//! No source positions -- tarball entries have paths, not line numbers.

use rizer_symbols::Atom;
use thiserror::Error;

/// Error returned by [`crate::from_tarball_bytes`] or [`crate::from_rel_term`]
/// when the input does not conform to the OTP release tarball or `.rel` grammar.
#[derive(Debug, Error)]
pub enum ReleaseError {
    /// Gzip decompression failed.
    ///
    /// The underlying `flate2` message is captured in `detail` for human
    /// diagnosis. Callers wanting to distinguish gzip-vs-raw archives do not
    /// need to inspect this; `from_tarball_bytes` auto-detects the magic bytes.
    #[error("gzip decode failed: {detail}")]
    Gzip {
        /// Human-readable description from `flate2`.
        detail: String,
    },

    /// Tar archive walking failed.
    #[error("tar walking failed: {detail}")]
    Tar {
        /// Human-readable description from the `tar` crate.
        detail: String,
    },

    /// The tarball did not contain any `releases/<Vsn>/<Name>.rel` file.
    #[error("tarball contains no .rel file under releases/<Vsn>/")]
    RelFileMissing,

    /// The tarball contained more than one `.rel` file under `releases/<Vsn>/`.
    #[error("tarball contains multiple .rel files: {paths:?}")]
    RelFileAmbiguous {
        /// Paths of all `.rel` files found.
        paths: Vec<String>,
    },

    /// The `.rel` file's bytes could not be decoded as ETF.
    #[error("ETF decode of .rel file failed: {detail}")]
    RelEtfDecode {
        /// Human-readable description of the ETF decode failure.
        detail: String,
    },

    /// The `.rel` file's term shape did not match the documented form
    /// `{release, {Name, Vsn}, {erts, EVsn}, [Applications]}`.
    #[error("malformed .rel term: {detail}")]
    RelMalformed {
        /// Human-readable description of the structural problem.
        detail: String,
    },

    /// The `.rel` file's application list was missing a mandatory OTP core
    /// application (`kernel` or `stdlib`).
    #[error("mandatory core application missing from .rel: {app}")]
    RelMissingCoreApp {
        /// The missing application atom (`kernel` or `stdlib`).
        app: Atom,
    },

    /// A path under `lib/` did not match the `lib/<App>-<Vsn>/` pattern, or
    /// the `<App>` / `<Vsn>` parts could not be parsed from the directory name.
    #[error("bad lib path {path:?}: {detail}")]
    BadLibPath {
        /// The raw tarball path that could not be classified.
        path: String,
        /// Human-readable description of the parse failure.
        detail: String,
    },

    /// A `.beam` filename could not be parsed as `<Module>.beam`.
    #[error("bad BEAM path {path:?}: {detail}")]
    BadBeamPath {
        /// The raw tarball path.
        path: String,
        /// Human-readable description of the parse failure.
        detail: String,
    },

    /// Two tarball entries claimed the same role (e.g. two `.boot` files,
    /// or two `<App>-<Vsn>/ebin/<App>.app` files for the same application).
    ///
    /// `paths` always contains exactly two elements: the first entry seen and
    /// the conflicting entry.
    #[error("duplicate entry for role {role:?}: {paths:?}")]
    DuplicatePath {
        /// Short label for the role that was duplicated.
        role: &'static str,
        /// The two tarball paths that claimed the same role: `[first, duplicate]`.
        paths: Vec<String>,
    },

    /// The tarball contained `releases/<RelVsn>/...` for two or more distinct
    /// `RelVsn` values. A release tarball is for exactly one release.
    #[error("ambiguous release version in tarball; found: {vsns:?}")]
    AmbiguousReleaseVsn {
        /// The first two distinct release versions encountered. The walker
        /// stops at the second to keep failure cheap; tarballs with three or
        /// more distinct versions surface here with the first conflict pair.
        vsns: Vec<String>,
    },

    /// A path in the tarball was not valid UTF-8.
    #[error("non-UTF-8 path in tarball: {detail}")]
    NonUtf8Path {
        /// Human-readable description (typically the lossy representation).
        detail: String,
    },

    /// A path in the tarball escaped the archive root via `..` segments or
    /// an absolute path. Always rejected regardless of output format.
    ///
    /// This crate never writes to disk, but downstream consumers that use our
    /// exposed path strings as filesystem paths must not encounter `..`. Rejecting
    /// at the parser boundary is cheap insurance against consumer foot-guns.
    #[error("path traversal attempt in tarball: {path:?}")]
    PathTraversal {
        /// The offending path as found in the tar header.
        path: String,
    },

    /// `from_rel_source_bytes` failed at the rizer-erl-term layer (lex / parse
    /// of the source-text input). The detail string carries the source position
    /// and rizer-erl-term's diagnostic.
    #[error("source-text parse error: {detail}")]
    SourceParse {
        /// Human-readable message including line/column from rizer-erl-term.
        detail: String,
    },
}
