//! Error types for `erly-project-probe`.

use std::io;
use std::path::PathBuf;

use thiserror::Error;

use super::types::ToolKind;

/// Errors from the subprocess wrappers.
#[derive(Debug, Error)]
pub enum ProbeError {
    /// Could not spawn the build tool. Tool not on PATH, or underlying OS
    /// error.
    #[error("could not spawn `{tool}`: {source}")]
    Spawn { tool: ToolKind, source: io::Error },

    /// Build tool exited non-zero. The tool's stdout and stderr are included
    /// for diagnosis.
    #[error("`{tool}` exited {}: {stderr}", code.map(|c| c.to_string()).unwrap_or_else(|| "with signal".into()))]
    NonZeroExit {
        tool: ToolKind,
        code: Option<i32>,
        stdout: String,
        stderr: String,
    },

    /// rebar3 returned exit 0 but stdout was empty after stripping progress
    /// lines. Its way of saying "this is not a rebar3 project" (distinct from
    /// "no deps in this project" because the project app line is always
    /// emitted when rebar3 finds a project).
    #[error("not a rebar3 project at {root:?}")]
    NotARebar3Project { root: PathBuf },

    /// Tool output did not parse against our expected grammar. Includes line
    /// number (1-based) and a detail string for diagnosis.
    #[error("`{tool}` parse error at line {line}: {detail}")]
    Parse {
        tool: ToolKind,
        line: usize,
        detail: String,
    },
}

/// Errors from the pure (sans-subprocess) parsers. Holds the same payload as
/// `ProbeError::Parse` so callers can call pure parsers in tests without
/// spawning anything.
#[derive(Debug, Error)]
#[error("`{tool}` parse error at line {line}: {detail}")]
pub struct ParseError {
    pub tool: ToolKind,
    pub line: usize,
    pub detail: String,
}

/// Decode a successful run's stdout for parsing.
///
/// The parsers read names, versions, and paths out of this text, so bytes
/// that are not UTF-8 surface as a parse error at their line rather than
/// being replaced with U+FFFD.
pub(super) fn decode_stdout(tool: ToolKind, stdout: Vec<u8>) -> Result<String, ProbeError> {
    String::from_utf8(stdout).map_err(|e| {
        let valid = &e.as_bytes()[..e.utf8_error().valid_up_to()];
        ProbeError::Parse {
            tool,
            line: 1 + valid.iter().filter(|&&b| b == b'\n').count(),
            detail: "output is not valid UTF-8".into(),
        }
    })
}

impl From<ParseError> for ProbeError {
    fn from(e: ParseError) -> Self {
        ProbeError::Parse {
            tool: e.tool,
            line: e.line,
            detail: e.detail,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_utf8_stdout_is_a_parse_error_at_its_line() {
        let err = decode_stdout(ToolKind::Mix, b"my_app\n|-- bad\xff\n".to_vec()).unwrap_err();
        assert!(
            matches!(
                err,
                ProbeError::Parse {
                    tool: ToolKind::Mix,
                    line: 2,
                    ..
                }
            ),
            "got {err:?}"
        );
    }
}
