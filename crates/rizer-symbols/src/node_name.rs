//! Validated `name@host` node identifier.

use std::fmt;
use std::sync::Arc;

/// A validated Erlang node name in the form `name@host`.
///
/// Stored as an `Arc<str>` for cheap cloning, plus the byte
/// position of the `@` separator so the `name` and `host`
/// slices can be returned without re-scanning.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[allow(dead_code)] // fields populated when parse() lands.
pub struct NodeName {
    raw: Arc<str>,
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
    /// The host contained a forbidden character (whitespace or
    /// non-printable).
    InvalidHostChar,
}

impl fmt::Display for NodeNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadAtCount => f.write_str("node name must contain exactly one `@`"),
            Self::EmptyName => f.write_str("node name's `name` part is empty"),
            Self::EmptyHost => f.write_str("node name's `host` part is empty"),
            Self::InvalidHostChar => {
                f.write_str("node name's `host` contains a forbidden character")
            }
        }
    }
}

impl std::error::Error for NodeNameError {}

impl NodeName {
    /// Parse a `name@host` string.
    pub fn parse(_input: &str) -> Result<Self, NodeNameError> {
        todo!("phase 1, NodeName item")
    }

    /// The `name` part (before `@`).
    pub fn name(&self) -> &str {
        todo!("phase 1, NodeName item")
    }

    /// The `host` part (after `@`).
    pub fn host(&self) -> &str {
        todo!("phase 1, NodeName item")
    }

    /// The full `name@host` string.
    pub fn as_str(&self) -> &str {
        todo!("phase 1, NodeName item")
    }
}

impl fmt::Display for NodeName {
    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result {
        todo!("phase 1, NodeName item")
    }
}
