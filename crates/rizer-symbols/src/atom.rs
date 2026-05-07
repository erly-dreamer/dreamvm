//! Erlang atom backed by `Arc<str>`.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

/// Erlang atom backed by `Arc<str>`.
///
/// Cheap to clone (one atomic increment); equality and hashing
/// are content-based. See the crate scope doc for construction
/// rules and the performance budget.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[allow(dead_code)] // field populated when constructors land in item 3.
pub struct Atom {
    inner: Arc<str>,
}

/// Errors returned when constructing an [`Atom`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomError {
    /// Bytes claimed as UTF-8 are not valid UTF-8.
    InvalidUtf8,
    /// Atom exceeds OTP's 255-character cap.
    TooLong,
}

impl fmt::Display for AtomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUtf8 => f.write_str("atom bytes are not valid UTF-8"),
            Self::TooLong => f.write_str("atom exceeds OTP's 255-character cap"),
        }
    }
}

impl std::error::Error for AtomError {}

impl Atom {
    /// Construct an [`Atom`] from UTF-8 bytes (`ATOM_UTF8_EXT` or
    /// `SMALL_ATOM_UTF8_EXT`, tags 118 / 119).
    pub fn from_utf8(_bytes: &[u8]) -> Result<Self, AtomError> {
        todo!("phase 1, item 3")
    }

    /// Construct an [`Atom`] from latin-1 bytes (deprecated
    /// `ATOM_EXT` / `SMALL_ATOM_EXT`, tags 100 / 115).
    ///
    /// Latin-1 decoding cannot fail (every byte in `0..=255` is a
    /// valid codepoint), but the OTP 255-character cap can.
    pub fn from_latin1(_bytes: &[u8]) -> Result<Self, AtomError> {
        todo!("phase 1, item 3")
    }

    /// View the atom as a UTF-8 string slice.
    pub fn as_str(&self) -> &str {
        todo!("phase 1, item 3")
    }

    /// View the atom as raw UTF-8 bytes.
    pub fn as_bytes(&self) -> &[u8] {
        todo!("phase 1, item 3")
    }
}

impl FromStr for Atom {
    type Err = AtomError;

    fn from_str(_s: &str) -> Result<Self, Self::Err> {
        todo!("phase 1, item 3")
    }
}

impl fmt::Display for Atom {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!("phase 1, item 3")
    }
}
