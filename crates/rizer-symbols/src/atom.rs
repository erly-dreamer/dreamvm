//! Hash-consed Erlang atom.

use std::fmt;

/// Hash-consed Erlang atom with validated UTF-8 backing.
///
/// Cheap to clone, hash, and compare. See the crate scope doc for
/// the construction rules and the performance budget.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Atom {
    // Stub representation. Phase 1 item 3 replaces this with the
    // concrete interned form (u32 hash-cons handle or Arc<str>)
    // once the interner-shape open question is resolved.
    _stub: (),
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
    /// `ATOM_EXT` / `SMALL_ATOM_EXT`, tags 100 / 115). Infallible:
    /// every byte in `0..=255` is a valid latin-1 codepoint and
    /// decodes losslessly into UTF-8.
    pub fn from_latin1(_bytes: &[u8]) -> Self {
        todo!("phase 1, item 3")
    }

    /// Construct an [`Atom`] from a string slice.
    ///
    /// Infallible: a valid `&str` is always valid UTF-8 by the
    /// type's own invariant.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(_s: &str) -> Self {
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

impl fmt::Display for Atom {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!("phase 1, item 3")
    }
}
