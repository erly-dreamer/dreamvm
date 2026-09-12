//! Closed term-family metadata used by the selected B5 storage kernel.
//!
//! This module owns no term, child slot, manifest, or migration adapter. Its
//! enums only keep the selected B5 family's exhaustive admission mapping and
//! descriptor record codes in one place.

#[cfg(test)]
const OWNER_DESCRIPTOR_FAMILY_DESIGN_ANCHOR: &str = "owner-descriptor-families-v1: 80:cons,81:big-int,82:float,83:ref,84:magic-ref,85:fun,86:port,87:resource,88:pid,89:tuple,8a:flat-map,8b:hamt-map,8c:binary,8d:bit-binary,8e:match-context,8f:native-record";

/// Logical term families admitted by the selected B5 storage kernel.
///
/// `Immediate` is deliberately separate because its word owns no storage.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MigrationTermFamily {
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

impl MigrationTermFamily {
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

    /// Closed owner-descriptor metadata code for this non-immediate family.
    ///
    /// These codes never enter execution or object-header storage. They name
    /// the selected B5 descriptor family mapping only.
    #[must_use]
    pub const fn owner_descriptor_code(self) -> Option<OwnerDescriptorFamilyCode> {
        match self {
            Self::Immediate => None,
            Self::Cons => Some(OwnerDescriptorFamilyCode::Cons),
            Self::BigInt => Some(OwnerDescriptorFamilyCode::BigInt),
            Self::Float => Some(OwnerDescriptorFamilyCode::Float),
            Self::Ref => Some(OwnerDescriptorFamilyCode::Ref),
            Self::MagicRef => Some(OwnerDescriptorFamilyCode::MagicRef),
            Self::Fun => Some(OwnerDescriptorFamilyCode::Fun),
            Self::Port => Some(OwnerDescriptorFamilyCode::Port),
            Self::Resource => Some(OwnerDescriptorFamilyCode::Resource),
            Self::Pid => Some(OwnerDescriptorFamilyCode::Pid),
            Self::Tuple => Some(OwnerDescriptorFamilyCode::Tuple),
            Self::FlatMap => Some(OwnerDescriptorFamilyCode::FlatMap),
            Self::HamtMap => Some(OwnerDescriptorFamilyCode::HamtMap),
            Self::Binary => Some(OwnerDescriptorFamilyCode::Binary),
            Self::BitBinary => Some(OwnerDescriptorFamilyCode::BitBinary),
            Self::MatchContext => Some(OwnerDescriptorFamilyCode::MatchContext),
            Self::NativeRecord => Some(OwnerDescriptorFamilyCode::NativeRecord),
        }
    }
}

/// Closed family metadata for the selected B5 descriptor mapping.
///
/// The numeric range is not part of `object-header-v1`. No value of this enum
/// can construct an execution or object-storage word.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OwnerDescriptorFamilyCode {
    /// Cons family.
    Cons = 0x80,
    /// Bignum family.
    BigInt = 0x81,
    /// Float family.
    Float = 0x82,
    /// Reference family.
    Ref = 0x83,
    /// Magic-reference family.
    MagicRef = 0x84,
    /// Fun family.
    Fun = 0x85,
    /// Port family.
    Port = 0x86,
    /// Resource family.
    Resource = 0x87,
    /// Pid family.
    Pid = 0x88,
    /// Tuple family.
    Tuple = 0x89,
    /// Flat-map family.
    FlatMap = 0x8a,
    /// HAMT-map family.
    HamtMap = 0x8b,
    /// Binary family.
    Binary = 0x8c,
    /// Bit-binary family.
    BitBinary = 0x8d,
    /// Match-context family.
    MatchContext = 0x8e,
    /// Native-record family.
    NativeRecord = 0x8f,
}

impl OwnerDescriptorFamilyCode {
    /// Every owner-descriptor family code in exact metadata order.
    pub const ALL: [Self; 16] = [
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

    /// Exact metadata code.
    #[must_use]
    pub const fn code(self) -> u8 {
        self as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_descriptor_codes_are_closed_metadata_outside_word_storage() {
        let design = include_str!("../../../docs/design/term/term-heap-kernel-migration.md");
        assert!(design.contains(OWNER_DESCRIPTOR_FAMILY_DESIGN_ANCHOR));

        let codes = OwnerDescriptorFamilyCode::ALL
            .into_iter()
            .map(OwnerDescriptorFamilyCode::code)
            .collect::<Vec<_>>();
        assert_eq!(codes, (0x80_u8..=0x8f).collect::<Vec<_>>());
        assert_eq!(MigrationTermFamily::Immediate.owner_descriptor_code(), None);

        let families = MigrationTermFamily::ALL
            .into_iter()
            .filter(|family| *family != MigrationTermFamily::Immediate)
            .collect::<Vec<_>>();
        assert_eq!(families.len(), OwnerDescriptorFamilyCode::ALL.len());
        for (family, code) in families.into_iter().zip(OwnerDescriptorFamilyCode::ALL) {
            assert_eq!(family.owner_descriptor_code(), Some(code));
        }
    }
}
