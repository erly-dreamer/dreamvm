//! Error types for `erly-release`.
//!
//! [`ReleaseError`] covers the tarball walker, `.rel` parsing, the typed
//! artifact accessors on [`crate::Release`], and the `RELEASES` registry.
//! A tarball error about a specific entry names that entry's path; gzip,
//! tar framing, and missing-file errors carry none. Errors from parsing
//! consulted source text (`.rel`, `RELEASES`) keep the typed
//! [`erly_etf::consult::ParseError`] with its source position; nested
//! artifact errors keep their own typed source.

use std::io;

use crate::appup::ApplicationStartType;
use erly_symbols::Atom;
use thiserror::Error;

/// Error returned by `crate::from_tarball_bytes` or [`crate::from_rel_term`]
/// when the input does not conform to the OTP release tarball or `.rel` grammar.
#[derive(Debug, Error)]
pub enum ReleaseError {
    /// Gzip decompression failed.
    ///
    /// The typed [`io::Error`] source is preserved so callers can inspect
    /// the kind (e.g. `UnexpectedEof` for a truncated stream vs `InvalidData`
    /// for a malformed header) without string-matching the message.
    /// Callers wanting to distinguish gzip-vs-raw archives do not need to
    /// inspect this; `decompress_if_gzip` auto-detects the magic bytes.
    #[error("gzip decode failed: {source}")]
    Gzip {
        /// The typed I/O error from `flate2`.
        #[source]
        source: io::Error,
    },

    /// The bytes handed to `crate::from_tarball_bytes` start with the gzip
    /// magic header (`\x1f\x8b`), but that function requires the
    /// **already-decompressed** tar bytes.
    ///
    /// `from_tarball_bytes` cannot auto-decompress: the returned
    /// [`crate::Release`] borrows the input slice, so the function has no
    /// owned buffer to hold a locally-decompressed copy.  Call
    /// `crate::decompress_if_gzip` first and pass its result (a `Cow` the
    /// caller keeps alive).  This variant turns what would otherwise be a
    /// cryptic [`Tar`](ReleaseError::Tar) parse failure into an actionable
    /// error.
    #[error(
        "input starts with the gzip magic header (\\x1f\\x8b); \
         from_tarball_bytes requires decompressed tar bytes -- \
         call decompress_if_gzip first and pass its result"
    )]
    GzipNotDecompressed,

    /// Gzip decompression produced more bytes than the caller's limit.
    ///
    /// Only `crate::decompress_if_gzip_limited` returns this. The gzip
    /// format carries no trustworthy uncompressed size (the `ISIZE` trailer
    /// is modulo 2^32 and sits *after* the data), so the bound has to be a
    /// caller policy rather than something read out of the stream.
    #[error("gzip output exceeded the {limit}-byte limit")]
    GzipOutputTooLarge {
        /// The limit the caller passed, in bytes.
        limit: usize,
    },

    /// Tar archive walking failed.
    ///
    /// The typed [`io::Error`] source is preserved so callers can inspect
    /// the kind without string-matching.  The `tar` crate wraps its internal
    /// `TarError` into an `io::Error` (preserving the kind) before returning.
    /// Also used by `slice_of` when a header claims a byte range beyond the
    /// archive length.
    #[error("tar walking failed: {source}")]
    Tar {
        /// The typed I/O error from the `tar` crate, or a bounds-check error
        /// when a header claims a byte range beyond the archive.
        #[source]
        source: io::Error,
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

    /// The `.rel` file's bytes could not be parsed as Erlang source text.
    ///
    /// OTP's `systools:make_tar/2,3` copies the `.rel` file verbatim into
    /// the tarball as Erlang source text (a period-terminated term in
    /// `file:consult/1` format), not as ETF.  This error surfaces when
    /// `erly_etf::consult::parse_term` rejects the bytes.
    ///
    /// The typed [`erly_etf::consult::ParseError`] is preserved so callers can
    /// inspect the source position (`line`, `col`) and failure kind without
    /// string-parsing the message.
    #[error("source-text parse of .rel file failed: {source}")]
    RelSourceDecode {
        /// The structured parse error, including source position.
        source: erly_etf::consult::ParseError,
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

    /// A mandatory OTP core application (`kernel` or `stdlib`) was present in
    /// the `.rel` application list but with a start type other than
    /// `permanent`.
    ///
    /// OTP's `systools_make:mandatory_applications/4` throws
    /// `{error, {mandatory_app, App, Type}}` when the resolved start type for
    /// `kernel` or `stdlib` is anything other than `permanent`.  See
    /// `lib/sasl/src/systools_make.erl`, `mandatory_applications/4`, lines
    /// 547-550.
    #[error(
        "mandatory core application {app} must have start type permanent, \
         got {start_type:?}"
    )]
    RelMandatoryAppType {
        /// The application atom (`kernel` or `stdlib`).
        app: Atom,
        /// The non-permanent start type that was found.
        start_type: ApplicationStartType,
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
    /// This crate never writes to disk, but downstream callers that use our
    /// exposed path strings as filesystem paths must not encounter `..`. Rejecting
    /// at the parser boundary is cheap insurance against caller foot-guns.
    #[error("path traversal attempt in tarball: {path:?}")]
    PathTraversal {
        /// The offending path as found in the tar header.
        path: String,
    },

    /// `from_rel_source_bytes` failed in the `erly_etf::consult` layer (lex / parse
    /// of the source-text input).
    ///
    /// The typed [`erly_etf::consult::ParseError`] is preserved so callers can
    /// inspect the source position (`line`, `col`) and failure kind without
    /// string-parsing the message.
    #[error("source-text parse error: {source}")]
    SourceParse {
        /// The structured parse error, including source position and kind.
        source: erly_etf::consult::ParseError,
    },

    /// A typed [`crate::Release::boot`] or [`crate::Release::script`] accessor
    /// failed to parse the boot-script bytes via `boot_script`.
    ///
    /// The typed [`crate::boot_script::BootScriptError`] is preserved so callers
    /// can inspect the structured failure (ETF decode, source-text parse, or
    /// structural shape) without string-parsing the message.
    #[error("boot-script parse failed: {source}")]
    BootScript {
        /// The structured boot-script error.
        #[source]
        source: crate::boot_script::BootScriptError,
    },

    /// The typed [`crate::Release::relup`] accessor failed to parse the
    /// `relup` source bytes via `erly_release::relup`.
    ///
    /// The typed [`crate::relup::RelupError`] is preserved so callers can
    /// inspect the structured failure without string-parsing the message.
    #[error("relup parse failed: {source}")]
    Relup {
        /// The structured relup error.
        #[source]
        source: crate::relup::RelupError,
    },

    /// The typed [`crate::ApplicationDir::app`] accessor failed to parse the
    /// `<App>.app` source bytes via `erly_release::app_resource`.
    ///
    /// The typed [`crate::app_resource::AppResourceError`] is preserved so
    /// callers can inspect the structured failure without string-parsing the
    /// message.
    #[error("app-resource parse failed: {source}")]
    AppResource {
        /// The structured app-resource error.
        #[source]
        source: crate::app_resource::AppResourceError,
    },

    /// The typed [`crate::Release::sys_config`] accessor failed to parse the
    /// `sys.config` bytes via `erly_release::config`.
    ///
    /// The typed [`crate::config::SysConfigError`] is preserved so callers can
    /// inspect the structured failure (term parse, empty file, trailing term,
    /// bad shape) without string-parsing the message.
    ///
    /// A `sys.config.src` entry occupies the same `sys_config_bytes` slot. OTP
    /// does not expand it: a release tool outside OTP turns `sys.config.src`
    /// into the final `sys.config` after unpacking. The `.src` bytes are parsed
    /// as-is: a placeholder inside a quoted string such as `"${VAR}"` survives
    /// as literal text, and a template that is not valid Erlang source
    /// surfaces here as a parse error.
    #[error("sys.config parse failed: {source}")]
    SysConfig {
        /// The structured `sys.config` error.
        #[source]
        source: crate::config::SysConfigError,
    },

    /// The typed [`crate::Release::vm_args`] accessor failed to parse the
    /// `vm.args` bytes via `erly_release::config`.
    ///
    /// The typed [`crate::config::VmArgsError`] is preserved so callers can
    /// inspect the structured failure (invalid UTF-8, malformed flag) without
    /// string-parsing the message.
    #[error("vm.args parse failed: {source}")]
    VmArgs {
        /// The structured `vm.args` error.
        #[source]
        source: crate::config::VmArgsError,
    },

    /// A filesystem operation in the `RELEASES` registry reader / writer
    /// failed (`read_releases`, `write_releases`, `write_releases_atomic`,
    /// `ensure_releases`).
    ///
    /// The failed operation and target path identify the stage (read,
    /// write, probe, stage, commit, or publish); the typed [`io::Error`]
    /// source is preserved so callers can inspect the kind (`NotFound`,
    /// `PermissionDenied`, ...) without string-matching.
    #[error("RELEASES registry {op} on {} failed: {source}", path.display())]
    Io {
        /// The failed operation: `"read"`, `"write"`, `"probe"`, `"stage"`,
        /// `"commit"`, or `"publish"`.
        op: &'static str,
        /// The filesystem path the operation targeted.
        path: std::path::PathBuf,
        /// The typed I/O error from `std::fs` or the staging writer.
        #[source]
        source: io::Error,
    },

    /// The bytes of a `RELEASES` file could not be parsed as a single
    /// `file:consult/1` term.
    ///
    /// OTP's `release_handler` writes `RELEASES` with `do_write_release/3` as
    /// a leading `%% coding: utf-8` comment plus one period-terminated term;
    /// it reads it back with `file:consult/1`. This error surfaces when
    /// `erly_etf::consult::parse_term` rejects the bytes.
    ///
    /// The typed [`erly_etf::consult::ParseError`] is preserved so callers can
    /// inspect the source position and failure kind.
    #[error("RELEASES source-text parse failed: {source}")]
    ReleasesSourceDecode {
        /// The structured parse error, including source position.
        source: erly_etf::consult::ParseError,
    },

    /// The term in a `RELEASES` file did not match the registry shape: a
    /// proper list of `{release, Name, Vsn, ErtsVsn, [{Lib, Vsn, Dir}],
    /// Status}` 6-tuples.
    ///
    /// The shape mirrors `-record(release, {name, vsn, erts_vsn, libs, status})`
    /// at `release_handler.erl:285`.
    #[error("malformed RELEASES term: {detail}")]
    ReleasesMalformed {
        /// Human-readable description of the structural problem.
        detail: String,
    },
}
