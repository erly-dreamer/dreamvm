//! Erlang process identifier.

use core::cmp::Ordering;
use core::fmt;
use core::str::FromStr;

use crate::Atom;

/// An Erlang process identifier in the canonical `NEW_PID_EXT`
/// shape (tag 88).
///
/// `NEW_PID_EXT` with `DFLAG_BIG_CREATION` became the universal
/// canonical form in OTP 23, when `DFLAG_BIG_CREATION` was made
/// mandatory in the distribution handshake.
///
/// Producer crates widen narrower legacy encodings (`PID_EXT`,
/// tag 103) before constructing a [`Pid`]; this type carries
/// only the canonical form.
///
/// ## Invariants
///
/// - `creation` is `u32`; any value is accepted, and the value is part
///   of the pid's identity. It is carried verbatim across encodings;
///   its value does not identify an encoding path or origin, so
///   rejecting any value would recast a valid wire-format value as
///   corruption.
///
/// Ordering matches OTP term order: serial, id, node atom, then
/// node creation.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Pid {
    /// The originating node's atom.
    node: Atom,
    /// 32-bit big-endian unsigned identifier.
    id: u32,
    /// 32-bit big-endian unsigned serial.
    serial: u32,
    /// 32-bit big-endian unsigned creation. Zero is valid.
    creation: u32,
}

impl PartialOrd for Pid {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Pid {
    fn cmp(&self, other: &Self) -> Ordering {
        self.serial
            .cmp(&other.serial)
            .then_with(|| self.id.cmp(&other.id))
            .then_with(|| self.node.cmp(&other.node))
            .then_with(|| self.creation.cmp(&other.creation))
    }
}

impl Pid {
    /// Construct a [`Pid`] from its canonical OTP-26 fields.
    /// Total: every combination of inputs produces a [`Pid`].
    pub fn new(node: Atom, id: u32, serial: u32, creation: u32) -> Self {
        Self {
            node,
            id,
            serial,
            creation,
        }
    }

    /// Parse a [`Pid`] from the textual form found in `erl_crash.dump` files:
    /// `<NodeIndex.Id.Serial>`, e.g. `<0.42.0>`.
    ///
    /// The crash-dump text shape has no node atom and no creation field; this
    /// constructor supplies the erly-crashdump convention:
    /// - The `NodeIndex` slot (first component) is discarded: for local
    ///   non-distributed runs it is always `0`; for distributed nodes the
    ///   dump's node table maps index -> atom, which the caller resolves before
    ///   calling this function.
    /// - `node` is supplied by the caller (typically the `=node:Name` atom or
    ///   `nonode@nohost` for non-distributed nodes).
    /// - `creation = 1` (not 0): the text form carries no creation
    ///   field, so this parser stamps the fixed value 1. The value is
    ///   an identity field carried verbatim across encodings; it does
    ///   not mark the term's origin.
    ///
    /// Returns `None` if `text` does not match the expected shape
    /// (`<digits.digits.digits>`, no whitespace, no extra content).
    pub fn from_crashdump_text(text: &str, local_node: Atom) -> Option<Self> {
        // Must start with '<' and end with '>'.
        let inner = text.strip_prefix('<')?.strip_suffix('>')?;
        // Split on '.', expect exactly three components.
        let mut parts = inner.splitn(4, '.');
        let _node_index: u32 = parts.next()?.parse().ok()?;
        let id: u32 = parts.next()?.parse().ok()?;
        let serial: u32 = parts.next()?.parse().ok()?;
        // Ensure there is no fourth component (no extra dots).
        if parts.next().is_some() {
            return None;
        }
        Some(Self::new(local_node, id, serial, 1))
    }

    /// The originating node's atom.
    pub fn node(&self) -> &Atom {
        &self.node
    }

    /// The 32-bit process identifier.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The 32-bit serial number.
    pub fn serial(&self) -> u32 {
        self.serial
    }

    /// The 32-bit creation value, part of the pid's identity. The field
    /// is carried verbatim across encodings; its value does not identify
    /// an encoding path or origin.
    pub fn creation(&self) -> u32 {
        self.creation
    }
}

impl fmt::Display for Pid {
    /// Display as `<node.id.serial>` -- an erly-specific debug-friendly format
    /// showing the node atom, id, and serial. This is **not** byte-equal to OTP
    /// shell output: OTP prints `<channel.number.serial>` where `channel` is the
    /// atom-table index of the originating node name (0 for the local node; see
    /// erts/emulator/beam/erl_node_container_utils.h `dist_entry_channel_no`),
    /// with no node atom shown. The erly format is chosen for human-readability
    /// in tool output and log messages where the originating node name is more
    /// useful than an opaque numeric index.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{}.{}.{}>", self.node, self.id, self.serial)
    }
}

// ---------------------------------------------------------------------------
// Parse error
// ---------------------------------------------------------------------------

/// Errors returned when parsing a [`Pid`] from its display string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PidParseError {
    /// The input does not match the `<node.id.serial>` shape.
    Format,
    /// The node atom string is not a valid [`Atom`].
    InvalidNode(crate::AtomError),
    /// The `id` field is not a valid `u32`.
    InvalidId(core::num::ParseIntError),
    /// The `serial` field is not a valid `u32`.
    InvalidSerial(core::num::ParseIntError),
}

impl fmt::Display for PidParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format => f.write_str("pid string must have the form `<node.id.serial>`"),
            Self::InvalidNode(e) => write!(f, "invalid node atom: {e}"),
            Self::InvalidId(e) => write!(f, "id field is not a valid u32: {e}"),
            Self::InvalidSerial(e) => write!(f, "serial field is not a valid u32: {e}"),
        }
    }
}

impl core::error::Error for PidParseError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::InvalidNode(e) => Some(e),
            Self::InvalidId(e) => Some(e),
            Self::InvalidSerial(e) => Some(e),
            Self::Format => None,
        }
    }
}

/// Parse a [`Pid`] from the erly display form `<node.id.serial>`.
///
/// The `creation` field is not preserved in the display form; the parsed
/// [`Pid`] carries `creation = 0`.
impl FromStr for Pid {
    type Err = PidParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Must start with '<' and end with '>'.
        let inner = s
            .strip_prefix('<')
            .and_then(|t| t.strip_suffix('>'))
            .ok_or(PidParseError::Format)?;

        // The format is `node.id.serial`. The node atom is displayed raw
        // (Atom::Display emits the raw string with no quoting), so it may
        // itself contain dots (e.g. a hostname like `foo@host.example.com`).
        // Locate the last two '.' to isolate the numeric suffix.
        let last_dot = inner.rfind('.').ok_or(PidParseError::Format)?;
        let serial_str = &inner[last_dot + 1..];
        let rest = &inner[..last_dot];
        let second_dot = rest.rfind('.').ok_or(PidParseError::Format)?;
        let id_str = &rest[second_dot + 1..];
        let node_str = &rest[..second_dot];

        if node_str.is_empty() {
            return Err(PidParseError::Format);
        }

        let node: Atom = node_str.parse().map_err(PidParseError::InvalidNode)?;
        let id: u32 = id_str.parse().map_err(PidParseError::InvalidId)?;
        let serial: u32 = serial_str.parse().map_err(PidParseError::InvalidSerial)?;

        Ok(Pid::new(node, id, serial, 0))
    }
}

#[cfg(test)]
mod tests {
    use std::string::ToString;

    use super::*;

    #[test]
    fn pid_round_trips_through_display_and_parse() {
        // creation is not preserved in the display form; parse produces 0.
        let node = Atom::known("foo@host");
        let p = Pid::new(node.clone(), 42, 1, 3);
        let displayed = p.to_string();
        let parsed: Pid = displayed.parse().expect("parses");
        // Verify fields that ARE encoded in the display form.
        assert_eq!(parsed.node(), &node);
        assert_eq!(parsed.id(), 42);
        assert_eq!(parsed.serial(), 1);
        // creation is zeroed by parse (not in the display form).
        assert_eq!(parsed.creation(), 0);
    }

    #[test]
    fn pid_round_trips_with_dotted_hostname() {
        // Node atoms may contain dots (e.g. a FQDN host part).
        let node = Atom::known("mynode@host.example.com");
        let p = Pid::new(node.clone(), 100, 5, 1);
        let parsed: Pid = p.to_string().parse().expect("parses dotted hostname");
        assert_eq!(parsed.node(), &node);
        assert_eq!(parsed.id(), 100);
        assert_eq!(parsed.serial(), 5);
    }

    #[test]
    fn pid_parse_rejects_bad_input() {
        assert!(matches!(
            "not_a_pid".parse::<Pid>(),
            Err(PidParseError::Format)
        ));
        assert!(matches!("<>".parse::<Pid>(), Err(PidParseError::Format)));
        assert!(matches!(
            "<foo@host.1>".parse::<Pid>(),
            Err(PidParseError::Format)
        ));
    }

    #[test]
    fn pid_parse_error_display() {
        let e = "bad".parse::<Pid>().unwrap_err();
        assert!(!e.to_string().is_empty());
    }

    #[test]
    fn pid_parse_error_preserves_typed_source() {
        // InvalidId and InvalidSerial carry the ParseIntError as source.
        let e = "<node@host.notanumber.0>".parse::<Pid>().unwrap_err();
        assert!(
            matches!(e, PidParseError::InvalidId(_)),
            "expected InvalidId, got {e:?}"
        );
        assert!(
            std::error::Error::source(&e).is_some(),
            "source must be preserved"
        );

        let e2 = "<node@host.0.notanumber>".parse::<Pid>().unwrap_err();
        assert!(
            matches!(e2, PidParseError::InvalidSerial(_)),
            "expected InvalidSerial, got {e2:?}"
        );
        assert!(std::error::Error::source(&e2).is_some());
    }
}
