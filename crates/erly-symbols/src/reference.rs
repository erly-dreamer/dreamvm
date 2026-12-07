//! Erlang reference (`make_ref/0`).

#[cfg(feature = "serde")]
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::str::FromStr;

use crate::ConstructionError;
use crate::atom_quoting::parse_display_atom_name;
use crate::{Atom, AtomError, write_atom_name};

/// Maximum number of `id` words a [`Ref`] can carry.
///
/// History (verified against OTP source):
/// - OTP 19: `NEWER_REFERENCE_EXT` (tag 90) and `DFLAG_BIG_CREATION`
///   introduced (conditional); `ERTS_MAX_REF_NUMBERS` was 3.
/// - OTP 23: `DFLAG_BIG_CREATION` made mandatory; encoding always uses
///   tag 90. `ERTS_MAX_REF_NUMBERS` still 3 (external.c:66).
/// - OTP 24: `DFLAG_V4_NC` introduced; `ERTS_MAX_REF_NUMBERS` raised
///   from 3 to 5 to support alias-pid-refs.
/// - OTP 26: `DFLAG_V4_NC` made mandatory (`DFLAG_DIST_MANDATORY_26`).
pub const REF_MAX_IDS: usize = 5;

/// An Erlang reference in the canonical OTP-26
/// `NEWER_REFERENCE_EXT` shape (tag 90) under `DFLAG_V4_NC`.
///
/// ## Invariants
///
/// - `creation` is `u32`; any value is accepted, and the value is part
///   of the reference's identity. It is carried verbatim across
///   encodings; its value does not identify an encoding path or
///   origin, so rejecting any value would recast a valid wire-format
///   value as corruption.
/// - `len` is in `1..=REF_MAX_IDS`. [`Ref::new`] rejects 0 or > 5 with
///   [`ConstructionError::InvalidRefLen`].
/// - `ids[len..]` (the storage slots beyond the encoded word count) are
///   **always zero**.
///   [`Ref::new`] zero-initialises the tail before storing it.
/// - Value identity follows Erlang exact equality: `node` and `creation`
///   must match, and trailing zero ID words do not distinguish values.
///   The encoded word count is still retained because OTP uses it when
///   classifying some references on decode.
///
/// The fixed-size `[u32; REF_MAX_IDS]` array keeps the type allocation-free.
///
/// With the `serde` feature, `Ref` deserializes through `RefRepr` so the
/// `1..=REF_MAX_IDS` invariant on `ids.len()` is enforced via
/// [`Ref::new`]. Serialization writes the same three fields directly.
#[derive(Clone)]
#[cfg_attr(feature = "serde", derive(serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "RefRepr"))]
pub struct Ref {
    /// The originating node's atom.
    node: Atom,
    /// 32-bit big-endian unsigned creation. Zero is valid.
    creation: u32,
    /// Up to [`REF_MAX_IDS`] uninterpreted 32-bit words.
    /// Slots `ids[len..]` are always zero.
    ids: [u32; REF_MAX_IDS],
    /// Number of encoded words in `ids`, in `1..=REF_MAX_IDS`.
    len: u8,
}

/// Deserialize shape for [`Ref`]. Private to the `serde` feature so
/// callers see a flat view carrying the encoded `ids` slice (identity
/// itself normalizes trailing zero words; see [`Ref`]'s invariants);
/// deserialize routes through [`Ref::new`] to enforce the
/// `1..=REF_MAX_IDS` length invariant.
#[cfg(feature = "serde")]
#[derive(serde::Deserialize)]
struct RefRepr {
    node: Atom,
    creation: u32,
    ids: Vec<u32>,
}

/// Serializes the same three fields `RefRepr` carries, writing `ids` as
/// the borrowed significant slice. Routing through `serde(into =
/// "RefRepr")` would allocate a `Vec<u32>` for every reference
/// serialized, purely to hand the same words to the serializer.
#[cfg(feature = "serde")]
impl serde::Serialize for Ref {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct as _;

        let mut state = serializer.serialize_struct("Ref", 3)?;
        state.serialize_field("node", &self.node)?;
        state.serialize_field("creation", &self.creation)?;
        state.serialize_field("ids", self.ids())?;
        state.end()
    }
}

#[cfg(feature = "serde")]
impl TryFrom<RefRepr> for Ref {
    type Error = ConstructionError;

    fn try_from(r: RefRepr) -> Result<Self, Self::Error> {
        Self::new(r.node, r.creation, &r.ids)
    }
}

impl Ref {
    /// Construct a [`Ref`] from its canonical OTP-26 fields.
    ///
    /// `ids` must contain between 1 and [`REF_MAX_IDS`] (inclusive) words.
    /// The supplied `ids.len()` is preserved exactly; trailing zero words
    /// are NOT stripped. This is load-bearing for OTP's alias-pid-refs
    /// (`ERTS_PID_REF_NUMBERS = 5` on 64-bit OTP), where the 5th word
    /// encodes the upper 32 bits of the alias's owner pid and is often
    /// zero for small pids. OTP's `erts_pid_ref_lookup` rejects refs
    /// whose `len != ERTS_PID_REF_NUMBERS`, so wire round-trip MUST
    /// preserve the word count exactly.
    ///
    /// The encoded shape and value identity are deliberately distinct.
    /// Two references with the same node, creation, and ID words after
    /// removing trailing zeros compare equal even when their encoded word
    /// counts differ. For example, `[1, 2]` and `[1, 2, 0, 0, 0]` are equal
    /// references that re-encode to different wire bytes.
    ///
    /// # Errors
    ///
    /// - [`ConstructionError::InvalidRefLen`] if `ids.is_empty()` or
    ///   `ids.len() > REF_MAX_IDS`.
    pub fn new(node: Atom, creation: u32, ids: &[u32]) -> Result<Self, ConstructionError> {
        if ids.is_empty() || ids.len() > REF_MAX_IDS {
            return Err(ConstructionError::InvalidRefLen);
        }
        let mut stored = [0u32; REF_MAX_IDS];
        stored[..ids.len()].copy_from_slice(ids);
        Ok(Self {
            node,
            creation,
            ids: stored,
            len: ids.len() as u8,
        })
    }

    /// The originating node's atom.
    pub fn node(&self) -> &Atom {
        &self.node
    }

    /// The 32-bit creation value, part of the reference's identity. The
    /// field is carried verbatim across encodings; its value does not
    /// identify an encoding path or origin.
    pub fn creation(&self) -> u32 {
        self.creation
    }

    /// The encoded ID words. Length is in `1..=REF_MAX_IDS`.
    ///
    /// Trailing slots in the internal storage array are zeroed and not
    /// included in this slice.
    pub fn ids(&self) -> &[u32] {
        &self.ids[..self.len as usize]
    }
}

// ---------------------------------------------------------------------------
// Manual PartialEq, Eq, Hash, PartialOrd, Ord, Debug
//
// OTP's exact equality and term order normalize trailing zero ID words
// (`utils.c`, `eq`'s `ref_common` and `erts_cmp_compound`'s `ref_common`).
// The encoded word count must not participate in Rust value identity.
//
// Because `ids[len..]` is always zero (enforced by `Ref::new`), comparing
// the full `[u32; REF_MAX_IDS]` arrays directly is equivalent to comparing
// the trailing-zero-normalized words. Two refs that differ only in encoded
// word count share the same internal array, so full-array eq, hash, and
// reversed-array ord all agree with OTP's normalized comparison without an
// explicit normalization pass.
//
// Clone is derived: `[u32; REF_MAX_IDS]` is `Copy` so the derived Clone is
// identical to a field-by-field manual clone.
// ---------------------------------------------------------------------------

impl PartialEq for Ref {
    fn eq(&self, other: &Self) -> bool {
        self.node == other.node && self.creation == other.creation && self.ids == other.ids
    }
}

impl Eq for Ref {}

impl Hash for Ref {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.node.hash(state);
        self.creation.hash(state);
        self.ids.hash(state);
    }
}

impl PartialOrd for Ref {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Ref {
    fn cmp(&self, other: &Self) -> Ordering {
        self.node
            .cmp(&other.node)
            .then_with(|| self.creation.cmp(&other.creation))
            .then_with(|| {
                // OTP compares reference words from the highest index
                // down (`utils.c`, `erts_cmp_compound`'s `ref_common`:
                // `for (i = alen - 1; i >= 0; i--)`). Both arrays are
                // `REF_MAX_IDS` long with an always-zero tail, so a
                // reversed lexicographic compare is that same walk.
                self.ids.iter().rev().cmp(other.ids.iter().rev())
            })
    }
}

impl fmt::Debug for Ref {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ref")
            .field("node", &self.node)
            .field("creation", &self.creation)
            .field("ids", &self.ids())
            .finish()
    }
}

impl fmt::Display for Ref {
    /// Display as `#Ref<node.id0.id1...>` -- an erly-specific debug-friendly
    /// format showing the node atom followed by the id words in [`Ref::ids`]
    /// (encoded) order. This is **not** byte-equal to OTP shell output, which
    /// diverges on both fields:
    ///
    /// - OTP leads with the node *channel number*, not the node atom: the
    ///   atom-table index of the originating node name, or 0 for the local
    ///   node (`erts/emulator/beam/erl_node_container_utils.h`
    ///   `dist_entry_channel_no`). The node name itself is never shown.
    /// - OTP prints the id words from the highest index down to zero
    ///   (`erts/emulator/beam/erl_printf_term.c`, the `REF_DEF` arm loops
    ///   `for (i = ref_no_numbers(wobj)-1; i >= 0; i--)`); erly prints them
    ///   in encoded order so `Display` agrees with [`Ref::ids`], [`Debug`],
    ///   and the wire layout. `erlang:ref_to_list/1` and `io_lib:write/1`
    ///   both route through that same printer.
    ///
    /// [`FromStr`] parses this erly form, not OTP's. The format is chosen
    /// for human-readability in tool output and log messages, where the
    /// originating node name is more useful than an opaque numeric index.
    ///
    /// [`Debug`]: fmt::Debug
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("#Ref<")?;
        write_atom_name(f, self.node.as_str())?;
        for word in self.ids() {
            write!(f, ".{word}")?;
        }
        f.write_str(">")
    }
}

// ---------------------------------------------------------------------------
// Parse error
// ---------------------------------------------------------------------------

/// Errors returned when parsing a [`Ref`] from its display string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefParseError {
    /// The input does not match the `#Ref<node.id0[.id1...]>` shape.
    Format,
    /// The node atom string is not a valid [`Atom`].
    InvalidNode(AtomError),
    /// An id word is not a valid `u32`.
    InvalidId(core::num::ParseIntError),
    /// More than [`REF_MAX_IDS`] id words were supplied. Absent or empty
    /// id text is [`RefParseError::Format`] instead.
    InvalidLen(ConstructionError),
}

impl fmt::Display for RefParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Format => f.write_str("ref string must have the form `#Ref<node.id0[.id1...]>`"),
            Self::InvalidNode(e) => write!(f, "invalid node atom: {e}"),
            Self::InvalidId(e) => write!(f, "id word is not a valid u32: {e}"),
            Self::InvalidLen(e) => write!(f, "invalid ids length: {e}"),
        }
    }
}

impl core::error::Error for RefParseError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::InvalidNode(e) => Some(e),
            Self::InvalidId(e) => Some(e),
            Self::InvalidLen(e) => Some(e),
            Self::Format => None,
        }
    }
}

/// Parse a [`Ref`] from the erly display form `#Ref<node.id0[.id1...]>`.
///
/// The `creation` field is not preserved in the display form; the parsed
/// [`Ref`] carries `creation = 0`.
///
/// The node is parsed as an Erlang source-form atom. Quoting therefore makes
/// dotted node names unambiguous: `#Ref<'node@127.0.0.1'.42>` preserves the
/// complete node atom rather than treating address octets as id words.
///
/// Like [`Mfa`](crate::Mfa), this reader accepts every [`Atom`] in the display
/// domain, including node names containing U+FFFE or U+FFFF, so it parses
/// everything the `Display` form emits.
impl FromStr for Ref {
    type Err = RefParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        // Must start with `#Ref<` and end with `>`.
        let inner = s
            .strip_prefix("#Ref<")
            .and_then(|t| t.strip_suffix('>'))
            .ok_or(RefParseError::Format)?;

        if inner.is_empty() {
            return Err(RefParseError::Format);
        }

        let (node_str, remainder) = parse_display_atom_name(inner).ok_or(RefParseError::Format)?;
        let ids_str = remainder
            .strip_prefix('.')
            .filter(|ids| !ids.is_empty())
            .ok_or(RefParseError::Format)?;
        // A `Ref` carries at most `REF_MAX_IDS` words, so the id list
        // parses into the same fixed-size buffer `Ref::new` copies from.
        let mut ids = [0u32; REF_MAX_IDS];
        let mut len = 0;
        for word in ids_str.split('.') {
            if len == REF_MAX_IDS {
                return Err(RefParseError::InvalidLen(ConstructionError::InvalidRefLen));
            }
            ids[len] = word.parse::<u32>().map_err(RefParseError::InvalidId)?;
            len += 1;
        }

        let node: Atom = node_str.parse().map_err(RefParseError::InvalidNode)?;
        Ref::new(node, 0, &ids[..len]).map_err(RefParseError::InvalidLen)
    }
}
