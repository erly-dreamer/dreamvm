//! Cookie-file read and validation errors.

use std::fmt;
use std::io;

/// Errors returned by [`crate::read_default`] and
/// [`crate::read_from_path`]. Mirrors OTP's `auth.erl` reject paths
/// (`check_attributes/4` and `check_cookie/2` + `check_cookie1/2`).
#[derive(Debug)]
pub enum CookieError {
    /// Cookie file did not exist (`io::ErrorKind::NotFound`).
    NotFound,
    /// Any other filesystem error opening or reading the file.
    Io {
        /// Underlying IO error.
        source: io::Error,
    },
    /// File exists but the resolved target is not a regular file
    /// (directory, FIFO, etc.). Symlinks are followed before this
    /// check -- a symlink pointing at a regular file with owner-only
    /// permissions is accepted. Mirrors OTP's `check_attributes`
    /// regular-file guard, which operates on the stat-resolved type.
    NotRegularFile {
        /// What kind of non-regular file was found.
        kind: FileKind,
    },
    /// On Unix, the file's mode has group or other access bits set
    /// (`mode & 0o077 != 0`). OTP refuses cookies with broader-than-
    /// owner-only permissions. Windows skips this variant per OTP's
    /// `os:type()` branch.
    BadPermissions {
        /// Raw mode bits as reported by the filesystem.
        mode: u32,
    },
    /// File is empty or contains only trailing whitespace.
    EmptyCookie,
    /// Body byte that is not a printable ASCII character
    /// (`0x20..=0x7E`) and is not one of OTP's allowed trailing-
    /// whitespace bytes (`\n`, `\r`, space).
    BadCharacter {
        /// The offending byte.
        byte: u8,
        /// Position in the file (0-based).
        position: usize,
    },
    /// Cookie body validates per OTP rules but `Atom::from_utf8`
    /// rejects (atom-name length cap from `erly-symbols`).
    AtomConstruction {
        /// Underlying atom-construction error.
        source: erly_symbols::AtomError,
    },
    /// Neither `$HOME` nor `$XDG_CONFIG_HOME` is set, so no cookie
    /// path can be derived.
    ///
    /// This is `erly-cookie`'s resilience choice for an input OTP
    /// does not survive: OTP's `auth:read_cookie/0` computes the
    /// XDG path *first* via `filename:basedir(user_config,
    /// "erlang")`, and with both env vars unset that call exits in
    /// `filename:basedir_join_home/1` (a failing
    /// `{ok,[[Home]]} = init:get_argument(home)` match at
    /// `filename.erl:1475`) before `auth.erl` ever reaches its
    /// later `"No home for cookie file"` branch (`auth.erl:475`).
    /// We surface a typed error instead of crashing. Distinct from
    /// `NotFound`, which means the file is absent at a known path.
    NoHomeAndNoXdg,
}

/// Diagnostic enum for the [`CookieError::NotRegularFile`] variant.
///
/// Describes the resolved target type seen after following any symlinks.
/// The `Symlink` variant does not appear here because symlinks are resolved
/// via `fs::metadata` (stat) before the type check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileKind {
    /// Directory.
    Directory,
    /// Named pipe / FIFO.
    Fifo,
    /// Anything else; the string is best-effort diagnostic.
    Other(String),
}

impl fmt::Display for CookieError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("cookie file does not exist"),
            Self::Io { source } => write!(f, "cookie file IO error: {source}"),
            Self::NotRegularFile { kind } => {
                write!(f, "cookie file is not a regular file: {kind:?}")
            }
            Self::BadPermissions { mode } => write!(
                f,
                "cookie file mode {mode:#o} grants group or other access; \
                 OTP requires owner-only (mode & 0o077 == 0)"
            ),
            Self::EmptyCookie => f.write_str("cookie file is empty or only whitespace"),
            Self::BadCharacter { byte, position } => write!(
                f,
                "cookie file contains non-printable byte {byte:#04x} at position {position}"
            ),
            Self::AtomConstruction { source } => {
                write!(f, "cookie body rejected by Atom constructor: {source}")
            }
            Self::NoHomeAndNoXdg => {
                f.write_str("cannot locate cookie file: neither $HOME nor $XDG_CONFIG_HOME is set")
            }
        }
    }
}

impl std::error::Error for CookieError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source } => Some(source),
            Self::AtomConstruction { source } => Some(source),
            _ => None,
        }
    }
}
