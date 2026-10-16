//! Closed term-family metadata used by the selected B5 storage kernel.
//!
//! This module owns no term, child slot, manifest, or conversion adapter. Its
//! enum only keeps the selected B5 family's exhaustive admission mapping in
//! one place.

/// Logical term families admitted by the selected B5 storage kernel.
///
/// `Immediate` is deliberately separate because its word owns no storage.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermFamily {
    /// Small integer, atom, nil, or the internal non-value sentinel.
    Immediate,
    /// Cons cell.
    Cons,
    /// Arbitrary-precision integer.
    BigInt,
    /// Floating-point value.
    Float,
    /// Ordinary reference.
    Ref,
    /// Reference with a magic payload.
    MagicRef,
    /// Closure.
    Fun,
    /// Port identity.
    Port,
    /// Resource handle.
    Resource,
    /// Process identity.
    Pid,
    /// Tuple.
    Tuple,
    /// Flat map.
    FlatMap,
    /// Structurally shared HAMT map.
    HamtMap,
    /// Whole-byte binary.
    Binary,
    /// Bitstring window.
    BitBinary,
    /// Binary match cursor.
    MatchContext,
    /// Native-record value.
    NativeRecord,
}

impl TermFamily {
    /// Every family in stable B5 admission order.
    pub const ALL: [Self; 17] = [
        Self::Immediate,
        Self::Cons,
        Self::BigInt,
        Self::Float,
        Self::Ref,
        Self::MagicRef,
        Self::Fun,
        Self::Port,
        Self::Resource,
        Self::Pid,
        Self::Tuple,
        Self::FlatMap,
        Self::HamtMap,
        Self::Binary,
        Self::BitBinary,
        Self::MatchContext,
        Self::NativeRecord,
    ];
}
