//! Erlang atom with inline small-string and static-literal storage.

use alloc::string::String;
use alloc::sync::Arc;
use core::borrow::Borrow;
use core::cmp::Ordering;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::ops::Deref;
use core::str::FromStr;

/// Maximum UTF-8 byte length stored inline in [`Atom`] without heap allocation.
///
/// Kept at 22 bytes so `Atom` is 24 bytes on 64-bit targets (`1` discriminant
/// byte + `1` length byte + `22` payload bytes, matching the alignment and two
/// machine-word footprint of `&'static str` / `Arc<str>` plus tag).
const INLINE_CAP: usize = 22;

#[derive(Clone)]
enum AtomInner {
    Inline { len: u8, buf: [u8; INLINE_CAP] },
    Static(&'static str),
    Shared(Arc<str>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<Atom>() == 24);

/// Erlang atom (`24` bytes on 64-bit targets).
///
/// Atoms whose UTF-8 encoding fits in 22 bytes are stored inline with zero
/// heap allocation or atomic reference counting; static string literals
/// constructed via [`Atom::from_static`] borrow directly from `.rodata`;
/// longer dynamic atoms share an immutable `Arc<str>`. Equality,
/// ordering, and hashing are purely content-based across all three backing
/// representations. Storage and validity are separate constraints: which
/// representation backs the atom follows the UTF-8 byte length, while the
/// OTP cap of 255 characters (Unicode scalar values) applies to all of
/// them.
///
/// Atoms are constructed via [`Atom::from_static`], [`Atom::from_utf8`],
/// [`Atom::from_latin1`], [`Atom::known`], [`TryFrom<&str>`],
/// [`TryFrom<String>`], or [`FromStr`].
///
/// With the `serde` feature, an `Atom` serializes as a plain string and
/// deserializes via [`Atom::try_from`] so the 255-character cap is honoured on
/// deserialize.
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "String"))]
#[derive(Clone)]
pub struct Atom {
    inner: AtomInner,
}

impl fmt::Debug for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Atom")
            .field("inner", &self.as_str())
            .finish()
    }
}

impl PartialEq for Atom {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl Eq for Atom {}

impl PartialEq<str> for Atom {
    #[inline]
    fn eq(&self, other: &str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialEq<&str> for Atom {
    #[inline]
    fn eq(&self, other: &&str) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl PartialOrd for Atom {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Atom {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        // UTF-8 byte order equals Unicode scalar-value lexicographic order.
        self.as_bytes().cmp(other.as_bytes())
    }
}

impl Hash for Atom {
    #[inline]
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl Deref for Atom {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Atom {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<[u8]> for Atom {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.as_bytes()
    }
}

impl Borrow<str> for Atom {
    #[inline]
    fn borrow(&self) -> &str {
        self.as_str()
    }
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

impl TryFrom<&str> for Atom {
    type Error = AtomError;

    fn try_from(s: &str) -> Result<Self, Self::Error> {
        Self::from_str(s)
    }
}

impl TryFrom<String> for Atom {
    type Error = AtomError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        if exceeds_char_cap(&s) {
            return Err(AtomError::TooLong);
        }
        if s.len() <= INLINE_CAP {
            Ok(Self::from_validated_str(&s))
        } else {
            Ok(Self {
                inner: AtomInner::Shared(Arc::from(s)),
            })
        }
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

impl core::error::Error for AtomError {}

const fn count_utf8_chars(bytes: &[u8]) -> usize {
    let mut i = 0;
    let mut chars = 0;
    while i < bytes.len() {
        if (bytes[i] & 0b1100_0000) != 0b1000_0000 {
            chars += 1;
        }
        i += 1;
    }
    chars
}

/// Whether `s` exceeds OTP's atom cap of 255 characters (Unicode scalar
/// values). The cheap byte-length check short-circuits the scalar walk
/// for the common case; a multi-byte string can stay under the cap even
/// when its byte length passes 255.
#[inline]
fn exceeds_char_cap(s: &str) -> bool {
    s.len() > 255 && s.chars().nth(255).is_some()
}

impl Atom {
    #[inline]
    pub(crate) fn from_validated_str(s: &str) -> Self {
        if s.len() <= INLINE_CAP {
            let mut buf = [0u8; INLINE_CAP];
            buf[..s.len()].copy_from_slice(s.as_bytes());
            Self {
                inner: AtomInner::Inline {
                    len: s.len() as u8,
                    buf,
                },
            }
        } else {
            Self {
                inner: AtomInner::Shared(Arc::from(s)),
            }
        }
    }

    /// Construct an [`Atom`] at compile time or runtime from a `'static`
    /// string slice without copying or heap allocation.
    ///
    /// # Panics
    ///
    /// Panics (at compile time in `const` context, or at runtime) if `s`
    /// exceeds OTP's 255-character atom cap.
    #[inline]
    pub const fn from_static(s: &'static str) -> Self {
        if s.len() > 255 && count_utf8_chars(s.as_bytes()) > 255 {
            panic!("statically-known atom fits the OTP cap");
        }
        Self {
            inner: AtomInner::Static(s),
        }
    }

    /// Construct an [`Atom`] from UTF-8 bytes (`ATOM_UTF8_EXT` or
    /// `SMALL_ATOM_UTF8_EXT`, tags 118 / 119).
    ///
    /// Returns `AtomError::InvalidUtf8` if the bytes are not valid UTF-8,
    /// and `AtomError::TooLong` if the decoded string contains more than
    /// 255 Unicode codepoints (OTP's cap is on characters, not bytes).
    pub fn from_utf8(bytes: &[u8]) -> Result<Self, AtomError> {
        let s = core::str::from_utf8(bytes).map_err(|_| AtomError::InvalidUtf8)?;
        if exceeds_char_cap(s) {
            return Err(AtomError::TooLong);
        }
        Ok(Self::from_validated_str(s))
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
        // stack buffer avoids allocating a temporary String before storage.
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
        let s = core::str::from_utf8(&utf8[..len])
            .expect("latin-1 to UTF-8 conversion produces valid UTF-8");
        Ok(Self::from_validated_str(s))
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
    /// Prefer [`Atom::from_static`] when `s` is `'static` or used in a
    /// `const` item. For user-supplied or wire-decoded input where the
    /// length cap is a real possibility, use [`Atom::from_utf8`]
    /// (fallible) or `s.parse::<Atom>()` via [`FromStr`] instead.
    #[inline]
    pub fn known(s: &str) -> Self {
        Self::from_utf8(s.as_bytes()).expect("statically-known atom fits the OTP cap")
    }

    /// View the atom as a UTF-8 string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.inner {
            AtomInner::Inline { len, buf } => core::str::from_utf8(&buf[..usize::from(*len)])
                .expect("AtomInner::Inline invariant: validated UTF-8"),
            AtomInner::Static(s) => s,
            AtomInner::Shared(s) => s,
        }
    }

    /// View the atom as raw UTF-8 bytes.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        match &self.inner {
            AtomInner::Inline { len, buf } => &buf[..usize::from(*len)],
            AtomInner::Static(s) => s.as_bytes(),
            AtomInner::Shared(s) => s.as_bytes(),
        }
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
        if exceeds_char_cap(s) {
            return Err(AtomError::TooLong);
        }
        Ok(Self::from_validated_str(s))
    }
}

impl fmt::Display for Atom {
    /// Display the atom as its bare string content.
    ///
    /// Note: deciding whether a name can be emitted as a bare atom in
    /// Erlang source, and quoting or escaping it when it cannot, is an
    /// emission concern belonging to a pretty-printer or
    /// erly-etf, not to this foundation type. The quoting predicate is
    /// [`crate::is_bare_atom_name`]; the source-form writers are
    /// [`crate::write_atom_name`] / [`crate::push_atom_name`].
    /// `Display` here gives the raw codepoints so callers can decide
    /// their own serialisation policy.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use std::string::ToString;

    use super::*;

    const CONST_OK: Atom = Atom::from_static("ok");

    #[test]
    fn known_builds_atom_from_literal() {
        let atom = Atom::known("ok");
        assert_eq!(atom.as_str(), "ok");
        assert_eq!(atom, CONST_OK);
        assert_eq!(&*atom, "ok");
        assert_eq!(atom.as_ref() as &str, "ok");
        let mut map = HashMap::new();
        map.insert(CONST_OK, 7);
        assert_eq!(map.get("ok"), Some(&7));
        assert_eq!(map.get(&atom), Some(&7));
    }

    #[test]
    #[should_panic(expected = "statically-known atom fits the OTP cap")]
    fn known_panics_past_cap() {
        // 256 ASCII characters exceeds OTP's 255-character cap.
        let too_long: String = "a".repeat(256);
        let _ = Atom::known(&too_long);
    }

    #[test]
    fn inline_static_and_shared_representations_agree() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(std::mem::size_of::<Atom>(), 24);

        // Boundary at 22 bytes (inline) vs 23 bytes (shared) vs static.
        let inline_22 = Atom::from_utf8(b"abcdefghijklmnopqrstuv").unwrap();
        let static_22 = Atom::from_static("abcdefghijklmnopqrstuv");
        assert_eq!(inline_22, static_22);
        assert_eq!(inline_22.cmp(&static_22), Ordering::Equal);

        let shared_23 = Atom::try_from("abcdefghijklmnopqrstuvw".to_string()).unwrap();
        let static_23 = Atom::from_static("abcdefghijklmnopqrstuvw");
        assert_eq!(shared_23, static_23);
        // Content hashing must agree across the shared/static boundary too.
        let hash = |atom: &Atom| {
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            core::hash::Hash::hash(atom, &mut hasher);
            hasher.finish()
        };
        assert_eq!(hash(&shared_23), hash(&static_23));
        assert!(inline_22 < shared_23);

        // 255 two-byte UTF-8 chars = 510 bytes, valid under OTP's 255-char cap.
        const MULTIBYTE_255: &str = "éééééééééééééééééééééééééééééééééééééééééééééééééé\
                                     éééééééééééééééééééééééééééééééééééééééééééééééééé\
                                     éééééééééééééééééééééééééééééééééééééééééééééééééé\
                                     éééééééééééééééééééééééééééééééééééééééééééééééééé\
                                     éééééééééééééééééééééééééééééééééééééééééééééééééé\
                                     ééééé";
        const CONST_MB: Atom = Atom::from_static(MULTIBYTE_255);
        assert_eq!(CONST_MB.chars().count(), 255);
        assert_eq!(Atom::try_from(MULTIBYTE_255).unwrap(), CONST_MB);
    }
}
