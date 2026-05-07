//! Validated `name@host` node identifier.

use std::fmt;
use std::sync::Arc;

/// A validated Erlang node name in the form `name@host`.
///
/// Stored as an `Arc<str>` for cheap cloning, plus the byte position of
/// the `@` separator so [`name`](NodeName::name) and
/// [`host`](NodeName::host) slices can be returned without re-scanning.
///
/// ## Validation rules
///
/// - Exactly one `@` must be present. Zero or two or more is an error.
/// - The `name` part (before `@`) must be non-empty.
/// - The `host` part (after `@`) must be non-empty.
/// - ASCII whitespace (`' '`, `'\t'`, `'\r'`, `'\n'`) is rejected anywhere
///   in the input. These characters cannot appear in a valid node name on
///   the wire.
/// - Everything else is permitted, including IPv6 literals (`name@[::1]`)
///   and IDN-style hostnames (`node@xn--example.com`). The brackets and
///   colons in IPv6 literals are accepted as raw bytes; we do not claim to
///   parse them further. This permissive stance reflects OTP's own behaviour:
///   the distribution protocol carries node names as atoms with no structural
///   constraint on the host portion beyond "it was a valid atom."
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct NodeName {
    raw: Arc<str>,
    /// Byte position of the `@` separator in `raw`.
    at: u32,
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
}

impl fmt::Display for NodeNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadAtCount => f.write_str("node name must contain exactly one `@`"),
            Self::EmptyName => f.write_str("node name's `name` part is empty"),
            Self::EmptyHost => f.write_str("node name's `host` part is empty"),
            Self::Whitespace => {
                f.write_str("node name contains ASCII whitespace, which is not permitted")
            }
        }
    }
}

impl std::error::Error for NodeNameError {}

impl NodeName {
    /// Parse a `name@host` string.
    ///
    /// # Errors
    ///
    /// See [`NodeNameError`] variants for the full set of failure modes.
    pub fn parse(input: &str) -> Result<Self, NodeNameError> {
        // Reject whitespace first so we give a clear error rather than a
        // confusing "bad @ count" for inputs like `"foo @bar"`.
        if input
            .bytes()
            .any(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            return Err(NodeNameError::Whitespace);
        }

        let at_pos = match input
            .bytes()
            .enumerate()
            .filter(|(_, b)| *b == b'@')
            .count()
        {
            1 => input
                .bytes()
                .position(|b| b == b'@')
                .expect("exactly one @"),
            _ => return Err(NodeNameError::BadAtCount),
        };

        if at_pos == 0 {
            return Err(NodeNameError::EmptyName);
        }
        if at_pos + 1 == input.len() {
            return Err(NodeNameError::EmptyHost);
        }

        Ok(Self {
            raw: Arc::from(input),
            at: at_pos as u32,
        })
    }

    /// The `name` part (before `@`).
    pub fn name(&self) -> &str {
        &self.raw[..self.at as usize]
    }

    /// The `host` part (after `@`).
    pub fn host(&self) -> &str {
        &self.raw[self.at as usize + 1..]
    }

    /// The full `name@host` string.
    pub fn as_str(&self) -> &str {
        &self.raw
    }
}

impl fmt::Display for NodeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}
