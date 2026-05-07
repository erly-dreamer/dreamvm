//! Erlang reference (`make_ref/0`).

use crate::Atom;

/// Maximum number of `id` words a [`Ref`] can carry, per the
/// OTP 26 `DFLAG_V4_NC` widening of `NEWER_REFERENCE_EXT`.
pub const REF_MAX_IDS: usize = 5;

/// An Erlang reference in the canonical OTP-26
/// `NEWER_REFERENCE_EXT` shape (tag 90) under `DFLAG_V4_NC`.
///
/// `len` is in `1..=REF_MAX_IDS`; only the first `len` entries
/// of `ids` are significant. The fixed-size array keeps the type
/// allocation-free.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Ref {
    /// The originating node's atom.
    pub node: Atom,
    /// 32-bit big-endian unsigned creation. Zero is reserved.
    pub creation: u32,
    /// Up to [`REF_MAX_IDS`] uninterpreted 32-bit words.
    pub ids: [u32; REF_MAX_IDS],
    /// Number of significant words in `ids`, in `1..=REF_MAX_IDS`.
    pub len: u8,
}
