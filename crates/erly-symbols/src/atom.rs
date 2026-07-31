//! Erlang atom backed by `Arc<str>`.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

/// Erlang atom backed by `Arc<str>`.
///
/// Cheap to clone (one atomic increment); equality and hashing
/// are content-based. Atoms are constructed via [`Atom::from_utf8`],
/// [`Atom::from_latin1`], [`Atom::known`], or the [`FromStr`] impl.
///
/// With the `serde` feature, an `Atom` serializes as a plain
/// string and deserializes via [`Atom::from_str`] so the
/// 255-character cap is honoured on deserialize.
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "String"))]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Atom {
    inner: Arc<str>,
}

/// Serializes as the borrowed name. `serde(into = "String")` would copy
/// the name into an owned `String` for every atom serialized; the atom
/// already holds it contiguously.
#[cfg(feature = "serde")]
impl serde::Serialize for Atom {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(feature = "serde")]
impl TryFrom<String> for Atom {
    type Error = AtomError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::from_str(&s)
    }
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
    pub(crate) fn from_validated_str(s: &str) -> Self {
        Self {
            inner: Arc::from(s),
        }
    }

    /// Construct an [`Atom`] from UTF-8 bytes (`ATOM_UTF8_EXT` or
    /// `SMALL_ATOM_UTF8_EXT`, tags 118 / 119).
    ///
    /// Returns `AtomError::InvalidUtf8` if the bytes are not valid UTF-8,
    /// and `AtomError::TooLong` if the decoded string contains more than
    /// 255 Unicode codepoints (OTP's cap is on characters, not bytes).
    pub fn from_utf8(bytes: &[u8]) -> Result<Self, AtomError> {
        let s = std::str::from_utf8(bytes).map_err(|_| AtomError::InvalidUtf8)?;
        if s.len() > 255 && s.chars().count() > 255 {
            return Err(AtomError::TooLong);
        }
        Ok(Self {
            inner: Arc::from(s),
        })
    }

    /// Construct an [`Atom`] from latin-1 bytes (deprecated
    /// `ATOM_EXT` / `SMALL_ATOM_EXT`, tags 100 / 115).
    ///
    /// Latin-1 decoding cannot fail (every byte in `0..=255` is a
    /// valid codepoint), but the OTP 255-character cap can. For latin-1
    /// input the character count equals the byte count, so this checks
    /// `bytes.len() <= 255` rather than walking codepoints.
    ///
    /// ## No `to_latin1()` inverse
    ///
    /// This crate stores atoms in UTF-8 (canonical form). Re-emitting
    /// `ATOM_EXT` wire bytes from a stored atom is `erly-etf`'s
    /// responsibility: OTP itself now emits `ATOM_UTF8_EXT` by default,
    /// and a UTF-8 atom with codepoints above U+00FF has no lossless
    /// latin-1 representation. Adding a `to_latin1()` here would be
    /// misleading -- callers with non-latin-1-range codepoints cannot
    /// round-trip. The wire-format encoding inverse lives in `erly-etf`.
    pub fn from_latin1(bytes: &[u8]) -> Result<Self, AtomError> {
        if bytes.len() > 255 {
            return Err(AtomError::TooLong);
        }
        if bytes.is_ascii() {
            return Self::from_utf8(bytes);
        }

        // Each latin-1 byte is a valid Unicode codepoint in the range
        // U+0000..=U+00FF. Bytes 0x00..=0x7F are ASCII and encode as a
        // single UTF-8 byte; bytes 0x80..=0xFF each become a 2-byte UTF-8
        // sequence. The input cap bounds the UTF-8 form to 510 bytes, so a
        // stack buffer avoids allocating a temporary String before the Arc.
        let mut utf8 = [0u8; 510];
        let mut len = 0;
        for &byte in bytes {
            if byte.is_ascii() {
                utf8[len] = byte;
                len += 1;
            } else {
                utf8[len] = 0b1100_0000 | (byte >> 6);
                utf8[len + 1] = 0b1000_0000 | (byte & 0b0011_1111);
                len += 2;
            }
        }
        let s = std::str::from_utf8(&utf8[..len])
            .expect("latin-1 to UTF-8 conversion produces valid UTF-8");
        Ok(Self {
            inner: Arc::from(s),
        })
    }

    /// Construct an [`Atom`] from a statically-known string literal.
    ///
    /// Convenience constructor for atom names known at compile time to
    /// fit OTP's 255-character cap (typically short keyword atoms like
    /// `"ok"`, `"reply"`, `"badrpc"`). Panics if the input exceeds the
    /// cap -- the contract is "the caller has pre-validated the
    /// length," so a violation is a programmer error, not a runtime
    /// concern.
    ///
    /// For user-supplied or wire-decoded input where the length cap
    /// is a real possibility, use [`Atom::from_utf8`] (fallible) or
    /// `s.parse::<Atom>()` via [`FromStr`] instead.
    pub fn known(s: &str) -> Self {
        Self::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
    }

    /// View the atom as a UTF-8 string slice.
    pub fn as_str(&self) -> &str {
        &self.inner
    }

    /// View the atom as raw UTF-8 bytes.
    pub fn as_bytes(&self) -> &[u8] {
        self.inner.as_bytes()
    }
}

impl FromStr for Atom {
    type Err = AtomError;

    /// Construct an [`Atom`] from a Rust string slice.
    ///
    /// Validates that the string does not exceed the OTP 255-character cap.
    /// A `str` is always valid UTF-8, so `InvalidUtf8` is never returned
    /// from this constructor.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() > 255 && s.chars().count() > 255 {
            return Err(AtomError::TooLong);
        }
        Ok(Self {
            inner: Arc::from(s),
        })
    }
}

impl fmt::Display for Atom {
    /// Display the atom as its bare string content.
    ///
    /// Note: when serialising back to Erlang source, atoms whose names
    /// contain characters outside `[a-z][a-zA-Z0-9_@]*` require
    /// single-quote wrapping (e.g. `'+'`, `'hello world'`). That
    /// quoting is an emission concern belonging to a pretty-printer or
    /// erly-etf, not to this foundation type. `Display` here gives the
    /// raw codepoints so callers can decide their own serialisation
    /// policy.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_builds_atom_from_literal() {
        let atom = Atom::known("ok");
        assert_eq!(atom.as_str(), "ok");
    }

    #[test]
    #[should_panic(expected = "statically-known atom fits the OTP cap")]
    fn known_panics_past_cap() {
        // 256 ASCII characters exceeds OTP's 255-character cap.
        let too_long: String = "a".repeat(256);
        let _ = Atom::known(&too_long);
    }
}
