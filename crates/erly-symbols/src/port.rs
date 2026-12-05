//! Erlang port identifier.

use core::cmp::Ordering;
use core::fmt;
use core::str::FromStr;

use crate::Atom;

/// An Erlang port identifier in the canonical OTP-26
/// `V4_PORT_EXT` shape (tag 120).
///
/// Producer crates widen narrower legacy encodings
/// (`NEW_PORT_EXT`, tag 89) before constructing a [`Port`].
///
/// ## Invariants
///
/// - `creation` is `u32`; any value is accepted, and the value is part
///   of the port's identity. It is carried verbatim across encodings;
///   its value does not identify an encoding path or origin, so
///   rejecting any value would recast a valid wire-format value as
///   corruption.
///
/// Ordering matches OTP term order: node atom, node creation,
/// then port id.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Port {
    /// The originating node's atom.
    node: Atom,
    /// 64-bit big-endian unsigned identifier.
    id: u64,
    /// 32-bit big-endian unsigned creation. Zero is valid.
    creation: u32,
}

impl PartialOrd for Port {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Port {
    fn cmp(&self, other: &Self) -> Ordering {
        self.node
            .cmp(&other.node)
            .then_with(|| self.creation.cmp(&other.creation))
            .then_with(|| self.id.cmp(&other.id))
    }
}

impl Port {
    /// Construct a [`Port`] from its canonical OTP-26 fields.
    /// Total: every combination of inputs produces a [`Port`].
    pub fn new(node: Atom, id: u64, creation: u32) -> Self {
        Self { node, id, creation }
    }

    /// The originating node's atom.
    pub fn node(&self) -> &Atom {
        &self.node
    }

    /// The 64-bit port identifier.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The 32-bit creation value, part of the port's identity. The field
    /// is carried verbatim across encodings; its value does not identify
    /// an encoding path or origin.
    pub fn creation(&self) -> u32 {
        self.creation
    }
}

impl fmt::Display for Port {
    /// Display as `#Port<node.id>` -- an erly-specific debug-friendly format
    /// showing the node atom and id. This is **not** byte-equal to OTP shell
    /// output: OTP prints `#Port<channel.id>` where `channel` is the
    /// atom-table index of the originating node name (0 for the local node),
    /// with no node atom shown. The erly format is chosen for human-
    /// readability in tool output and log messages where the originating node
    /// name is more useful than an opaque numeric index.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#Port<{}.{}>", self.node, self.id)
    }
}

// ---------------------------------------------------------------------------
// Parse error
// ---------------------------------------------------------------------------

/// Errors returned when parsing a [`Port`] from its display string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortParseError {
    /// The input does not match the `#Port<node.id>` shape.
    Format,
    /// The node atom string is not a valid [`Atom`].
    InvalidNode(crate::AtomError),
    /// The `id` field is not a valid `u64`.
    InvalidU64(core::num::ParseIntError),
}

impl fmt::Display for PortParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format => f.write_str("port string must have the form `#Port<node.id>`"),
            Self::InvalidNode(e) => write!(f, "invalid node atom: {e}"),
            Self::InvalidU64(e) => write!(f, "id field is not a valid u64: {e}"),
        }
    }
}

impl core::error::Error for PortParseError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::InvalidNode(e) => Some(e),
            Self::InvalidU64(e) => Some(e),
            Self::Format => None,
        }
    }
}

/// Parse a [`Port`] from the erly display form `#Port<node.id>`.
///
/// The `creation` field is not preserved in the display form; the parsed
/// [`Port`] carries `creation = 0`.
impl FromStr for Port {
    type Err = PortParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Must start with `#Port<` and end with `>`.
        let inner = s
            .strip_prefix("#Port<")
            .and_then(|t| t.strip_suffix('>'))
            .ok_or(PortParseError::Format)?;

        // The format is `node.id`. The node atom may contain dots, so locate
        // the last '.' to split off the numeric id.
        let last_dot = inner.rfind('.').ok_or(PortParseError::Format)?;
        let id_str = &inner[last_dot + 1..];
        let node_str = &inner[..last_dot];

        if node_str.is_empty() {
            return Err(PortParseError::Format);
        }

        let node: Atom = node_str.parse().map_err(PortParseError::InvalidNode)?;
        let id: u64 = id_str.parse().map_err(PortParseError::InvalidU64)?;

        Ok(Port::new(node, id, 0))
    }
}

#[cfg(test)]
mod tests {
    use std::string::ToString;

    use super::*;

    #[test]
    fn port_round_trips_through_display_and_parse() {
        // creation is not preserved in the display form; parse produces 0.
        let node = Atom::known("foo@host");
        let p = Port::new(node.clone(), 12345, 7);
        let displayed = p.to_string();
        let parsed: Port = displayed.parse().expect("parses");
        assert_eq!(parsed.node(), &node);
        assert_eq!(parsed.id(), 12345);
        // creation is zeroed by parse (not in the display form).
        assert_eq!(parsed.creation(), 0);
    }

    #[test]
    fn port_round_trips_with_dotted_hostname() {
        let node = Atom::known("mynode@host.example.com");
        let p = Port::new(node.clone(), 99, 1);
        let parsed: Port = p.to_string().parse().expect("parses dotted hostname");
        assert_eq!(parsed.node(), &node);
        assert_eq!(parsed.id(), 99);
    }

    #[test]
    fn port_parse_rejects_bad_input() {
        assert!("not_a_port".parse::<Port>().is_err());
        assert!("#Port<>".parse::<Port>().is_err());
        assert!("<foo@host.1>".parse::<Port>().is_err());
    }

    #[test]
    fn port_parse_error_display() {
        let e = "bad".parse::<Port>().unwrap_err();
        assert!(!e.to_string().is_empty());
    }

    #[test]
    fn port_parse_error_preserves_typed_source() {
        let e = "#Port<node@host.notanumber>".parse::<Port>().unwrap_err();
        assert!(
            matches!(e, PortParseError::InvalidU64(_)),
            "expected InvalidU64, got {e:?}"
        );
        assert!(
            std::error::Error::source(&e).is_some(),
            "ParseIntError source must be preserved"
        );
    }
}
