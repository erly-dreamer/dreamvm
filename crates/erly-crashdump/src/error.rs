//! Parse and structural errors for crash dump reading.

use std::fmt;

/// Errors returned by [`crate::from_bytes`].
#[derive(Debug, Clone)]
pub enum CrashDumpError {
    /// Bytes are not valid UTF-8.
    InvalidUtf8 {
        /// Byte offset at which the UTF-8 sequence is invalid.
        offset: usize,
    },

    /// The first line of the input lacks the `=erl_crash_dump:`
    /// header prefix, or the header tag carries no version. A
    /// nonnumeric version is a [`CrashDumpError::SectionShape`]
    /// instead.
    MissingHeader,

    /// The dump format version is newer than this parser supports.
    UnsupportedVersion {
        /// Version string from the `=erl_crash_dump:<version>` tag.
        version: String,
        /// Maximum version this crate accepts.
        max_supported: &'static str,
    },

    /// A required header field (created, slogan, system_version, or
    /// triggering_thread) was absent and the dump is
    /// complete (has an `=end` marker). If the dump is truncated and
    /// the field was not reached before truncation, use
    /// `TruncatedAtRequiredField` instead.
    MissingHeaderField {
        /// Name of the missing field.
        field: &'static str,
    },

    /// A typed projection's value has a shape that means "this is not
    /// a crash dump" (e.g. the header `Atoms:` count is not a number or
    /// exceeds the safety cap, the dump version tag is not numeric).
    /// Per-line malformed values inside a section body are soft
    /// degradations instead; see [`crate::ParseWarning`].
    SectionShape {
        /// Section tag that contained the unexpected value.
        tag: &'static str,
        /// Line number within the section body (0 = first line).
        line: u32,
        /// Human-readable description of the shape mismatch.
        detail: String,
    },

    /// The dump was truncated (no `=end` marker) and the truncation
    /// prevented a required header field from being extracted.
    TruncatedAtRequiredField {
        /// Name of the required header field that was not reached.
        field: &'static str,
    },
}

impl fmt::Display for CrashDumpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUtf8 { offset } => {
                write!(f, "crash dump is not valid UTF-8 at byte offset {offset}")
            }
            Self::MissingHeader => {
                f.write_str("crash dump does not start with `=erl_crash_dump:N.N` header")
            }
            Self::UnsupportedVersion {
                version,
                max_supported,
            } => {
                write!(
                    f,
                    "crash dump version {version} is newer than supported version {max_supported}"
                )
            }
            Self::MissingHeaderField { field } => {
                write!(f, "crash dump header is missing required field `{field}`")
            }
            Self::SectionShape { tag, line, detail } => {
                write!(
                    f,
                    "crash dump section `{tag}` has unexpected shape at line {line}: {detail}"
                )
            }
            Self::TruncatedAtRequiredField { field } => {
                write!(
                    f,
                    "crash dump is truncated before required field `{field}` was emitted"
                )
            }
        }
    }
}

impl std::error::Error for CrashDumpError {}
