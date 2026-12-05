//! Validated `name@host` node identifier.

#[cfg(feature = "serde")]
use alloc::string::String;
use core::borrow::Borrow;
use core::fmt;
use core::hash::{Hash, Hasher};

use crate::Atom;

/// A validated Erlang node name in the form `name@host`.
///
/// Stored as an [`Atom`] for cheap cloning and zero-allocation conversion
/// at ETF boundaries, plus the byte position of the `@` separator so
/// [`name`](NodeName::name) and [`host`](NodeName::host) slices can be
/// returned without re-scanning.
///
/// Ordering is lexicographic on the canonical `name@host` string, matching
/// the natural sort order callers (fan-out, cluster diffing) expect.
///
/// ## Validation rules
///
/// - Exactly one `@` must be present. Zero or two or more is an error.
/// - The `name` part (before `@`) must be non-empty.
/// - The `host` part (after `@`) must be non-empty.
/// - ASCII whitespace (`' '`, `'\t'`, `'\r'`, `'\n'`) is rejected anywhere
///   in the input. These characters cannot appear in a valid node name on
///   the wire.
/// - Total length (codepoints, not bytes) is capped at 255: a node name
///   must fit in an [`Atom`](crate::Atom), and OTP caps atoms at 255
///   characters. Dist-protocol crates synthesise local pids stamped with
///   the node atom, and a longer name has no atom representation
///   (`Atom::from_utf8` rejects it with `AtomError::TooLong`).
/// - Everything else is permitted, including IPv6 literals (`name@[::1]`)
///   and IDN-style hostnames (`node@xn--example.com`). The brackets and
///   colons in IPv6 literals are accepted as raw bytes; we do not claim to
///   parse them further.
///
/// ## Why this is deliberately permissive
///
/// Validation here is intentionally broader than OTP's `is_node_name`
/// predicate (used at registration call sites in `dist.c`). OTP's
/// `is_node_name` restricts the name portion to `[a-zA-Z0-9_-]+` before
/// accepting a registration request; `NodeName` is a carrier type for
/// names already on the wire (and for names with non-ASCII characters,
/// IPv6 literals, and IDN hostnames that OTP's own nodes may carry).
/// Structural host parsing (RFC 952, RFC 5952) is out of scope: the
/// distribution protocol carries node names as atoms with no structural
/// constraint beyond "it was a valid atom."
///
/// With the `serde` feature, `NodeName` serializes as the raw
/// `name@host` string and deserializes via [`NodeName::parse`] so
/// the `name@host` invariant is enforced on deserialize.
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "String"))]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct NodeName {
    raw: Atom,
    /// Byte position of the `@` separator in `raw`.
    at: usize,
}

impl From<NodeName> for Atom {
    /// Recover the canonical node atom without validation or allocation.
    fn from(n: NodeName) -> Self {
        n.raw
    }
}

/// Serializes as the borrowed `name@host` slice. `serde(into = "String")`
/// would copy it into an owned `String` for every node name serialized.
#[cfg(feature = "serde")]
impl serde::Serialize for NodeName {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(feature = "serde")]
impl TryFrom<String> for NodeName {
    type Error = NodeNameError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        Self::parse(&s)
    }
}

/// Errors returned when constructing a [`NodeName`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeNameError {
    /// The input contained zero or more than one `@`.
    BadAtCount,
    /// The name part (before `@`) was empty.
    EmptyName,
    /// The host part (after `@`) was empty.
    EmptyHost,
    /// The input contained ASCII whitespace (`' '`, `'\t'`, `'\r'`, `'\n'`).
    Whitespace,
    /// The input exceeded OTP's 255-codepoint atom cap.
    TooLong,
}

impl fmt::Display for NodeNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadAtCount => f.write_str("node name must contain exactly one `@`"),
            Self::EmptyName => f.write_str("node name's `name` part is empty"),
            Self::EmptyHost => f.write_str("node name's `host` part is empty"),
            Self::Whitespace => f.write_str(
                "node name contains whitespace (`' '`, `'\\t'`, `'\\r'`, `'\\n'`), which is not permitted",
            ),
            Self::TooLong => f.write_str("node name exceeds OTP's 255-codepoint atom cap"),
        }
    }
}

impl core::error::Error for NodeNameError {}

impl NodeName {
    /// Parse a `name@host` string.
    ///
    /// # Errors
    ///
    /// See [`NodeNameError`] variants for the full set of failure modes.
    pub fn parse(input: &str) -> Result<Self, NodeNameError> {
        let at = validate(input)?;
        let raw = Atom::from_validated_str(input);
        Ok(Self { raw, at })
    }

    /// Validate and retain an existing node-name atom.
    ///
    /// This is the allocation-free construction path for node names already
    /// decoded from ETF. The returned value shares the atom's backing storage.
    ///
    /// # Errors
    ///
    /// See [`NodeNameError`] variants for the full set of failure modes.
    pub fn from_atom(atom: Atom) -> Result<Self, NodeNameError> {
        let at = validate(atom.as_str())?;
        Ok(Self { raw: atom, at })
    }

    /// View the full node name as its canonical atom.
    pub fn as_atom(&self) -> &Atom {
        &self.raw
    }

    /// The `name` part (before `@`).
    pub fn name(&self) -> &str {
        &self.raw.as_str()[..self.at]
    }

    /// The `host` part (after `@`).
    pub fn host(&self) -> &str {
        &self.raw.as_str()[self.at + 1..]
    }

    /// The full `name@host` string.
    pub fn as_str(&self) -> &str {
        self.raw.as_str()
    }
}

fn validate(input: &str) -> Result<usize, NodeNameError> {
    // Find the separator and reject whitespace in one byte pass. Keep
    // scanning after a second `@` so whitespace retains error precedence.
    let mut at_pos = None;
    let mut multiple_at = false;
    for (index, byte) in input.bytes().enumerate() {
        if matches!(byte, b' ' | b'\t' | b'\r' | b'\n') {
            return Err(NodeNameError::Whitespace);
        }
        if byte == b'@' {
            if at_pos.is_some() {
                multiple_at = true;
            } else {
                at_pos = Some(index);
            }
        }
    }

    // Cap at the OTP atom limit (255 codepoints). A node name that
    // exceeds this cannot be encoded as an atom, which downstream
    // dist-protocol code requires. At most 255 bytes proves at most
    // 255 codepoints; longer UTF-8 input only needs to find a 256th.
    if input.len() > 255 && input.chars().nth(255).is_some() {
        return Err(NodeNameError::TooLong);
    }

    let at_pos = match (at_pos, multiple_at) {
        (Some(at), false) => at,
        _ => return Err(NodeNameError::BadAtCount),
    };

    if at_pos == 0 {
        return Err(NodeNameError::EmptyName);
    }
    if at_pos + 1 == input.len() {
        return Err(NodeNameError::EmptyHost);
    }

    Ok(at_pos)
}

impl fmt::Display for NodeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.raw.as_str())
    }
}

impl Hash for NodeName {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // `at` is derived uniquely from validated `raw`. Hash only the
        // canonical string so `Borrow<str>` lookups obey HashMap's contract.
        self.raw.as_str().hash(state);
    }
}

impl Borrow<str> for NodeName {
    fn borrow(&self) -> &str {
        self.raw.as_str()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::vec;

    use super::*;

    fn nn(s: &str) -> NodeName {
        NodeName::parse(s).unwrap()
    }

    #[test]
    fn ord_is_lexicographic_on_canonical_string() {
        let mut names = vec![nn("zebra@host"), nn("alpha@host"), nn("alpha@aardvark")];
        names.sort();
        assert_eq!(
            names,
            vec![nn("alpha@aardvark"), nn("alpha@host"), nn("zebra@host")]
        );
    }

    #[test]
    fn hashmap_lookup_borrows_the_canonical_string() {
        let mut nodes = HashMap::new();
        nodes.insert(nn("peer@host"), 42);

        assert_eq!(nodes.get("peer@host"), Some(&42));
        assert_eq!(nodes.get("other@host"), None);
    }

    #[test]
    fn from_atom_retains_backing_storage() {
        // Shared (> 22 bytes) and Static atoms keep their exact backing slice
        // pointer across move; Inline atoms (<= 22 bytes) avoid heap allocation.
        let shared = Atom::known("peer_with_long_hostname@cluster.example.internal");
        let shared_ptr = shared.as_str().as_ptr();
        let node = NodeName::from_atom(shared).expect("valid node atom");
        assert_eq!(node.as_atom().as_str().as_ptr(), shared_ptr);

        let static_atom = Atom::from_static("peer@host");
        let static_ptr = static_atom.as_str().as_ptr();
        let static_node = NodeName::from_atom(static_atom).expect("valid static node atom");
        assert_eq!(static_node.as_atom().as_str().as_ptr(), static_ptr);

        let inline_node = NodeName::from_atom(Atom::known("peer@host")).expect("valid inline atom");
        assert_eq!(inline_node.as_str(), "peer@host");
    }

    #[test]
    fn into_atom_retains_backing_storage() {
        let node = nn("peer_with_long_hostname@cluster.example.internal");
        let original = node.as_atom().as_str().as_ptr();

        let atom: Atom = node.into();

        assert_eq!(
            atom.as_str(),
            "peer_with_long_hostname@cluster.example.internal"
        );
        assert_eq!(atom.as_str().as_ptr(), original);
    }
}
