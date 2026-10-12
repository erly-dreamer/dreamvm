//! Closed native execution-product identity.

use crate::AbiVersion;

/// Closed native product identity for artifact inspection and selection.
///
/// The runtime recognizes this identity and rejects it before resolving a
/// provider or linked entry. Passive artifact validators retain its original
/// ABI metadata. The integer replacement still requires runtime admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NativeExecutionProduct {
    /// Retired owning-term product with historical native ABI 1.2 metadata.
    LegacyOwningAbi12,
    /// Selected execution-word integer product with native ABI 2.0.
    /// Invocation remains gated independently from artifact inspection.
    ExecutionWordIntegerAbi20,
    /// Scoped canonical term-control product with native ABI 3.0.
    /// Invocation remains gated independently from artifact inspection.
    ScopedTermControlAbi30,
    /// Source-derived scalar loop with a BIF-owned prepared effect and ABI 2.1.
    /// Invocation remains behind its direct default-off feature.
    PreparedBifEffectLoopAbi21,
}

impl NativeExecutionProduct {
    pub(crate) const LEGACY_OWNING_ABI12_DISCRIMINANT: u8 = 1;

    /// Native provider-prefix version belonging to this exact product.
    pub const fn abi_version(self) -> AbiVersion {
        match self {
            Self::LegacyOwningAbi12 => AbiVersion::new(1, 2),
            Self::ExecutionWordIntegerAbi20 => AbiVersion::new(2, 0),
            Self::ScopedTermControlAbi30 => AbiVersion::new(3, 0),
            Self::PreparedBifEffectLoopAbi21 => AbiVersion::new(2, 1),
        }
    }

    pub(crate) const fn artifact_discriminant(self) -> u8 {
        match self {
            Self::LegacyOwningAbi12 => Self::LEGACY_OWNING_ABI12_DISCRIMINANT,
            Self::ExecutionWordIntegerAbi20 => 2,
            Self::ScopedTermControlAbi30 => 3,
            Self::PreparedBifEffectLoopAbi21 => 8,
        }
    }

    pub(crate) const fn from_artifact_discriminant(discriminant: u8) -> Option<Self> {
        match discriminant {
            Self::LEGACY_OWNING_ABI12_DISCRIMINANT => Some(Self::LegacyOwningAbi12),
            2 => Some(Self::ExecutionWordIntegerAbi20),
            3 => Some(Self::ScopedTermControlAbi30),
            8 => Some(Self::PreparedBifEffectLoopAbi21),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn historical_product_retains_its_artifact_identity() {
        let product = NativeExecutionProduct::LegacyOwningAbi12;
        match product {
            NativeExecutionProduct::LegacyOwningAbi12 => {}
            NativeExecutionProduct::ExecutionWordIntegerAbi20
            | NativeExecutionProduct::ScopedTermControlAbi30
            | NativeExecutionProduct::PreparedBifEffectLoopAbi21 => {
                panic!("historical identity changed")
            }
        }
        assert_eq!(product.abi_version(), AbiVersion::new(1, 2));
        assert_eq!(product.artifact_discriminant(), 1);
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(1),
            Some(product)
        );
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(2),
            Some(NativeExecutionProduct::ExecutionWordIntegerAbi20),
            "selected integer product has its own exact persistent identity"
        );
        assert_eq!(
            NativeExecutionProduct::ScopedTermControlAbi30.artifact_discriminant(),
            3
        );
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(3),
            Some(NativeExecutionProduct::ScopedTermControlAbi30)
        );
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(4),
            None,
            "the rejected ABI 3.1 identity remains unrecognized"
        );
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(5),
            None,
            "the rejected ABI 3.2 identity remains unrecognized"
        );
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(6),
            None,
            "the rejected ABI 3.3 product remains unrecognized"
        );
        assert_eq!(NativeExecutionProduct::from_artifact_discriminant(7), None);
        assert_eq!(
            NativeExecutionProduct::PreparedBifEffectLoopAbi21.abi_version(),
            AbiVersion::new(2, 1)
        );
        assert_eq!(
            NativeExecutionProduct::PreparedBifEffectLoopAbi21.artifact_discriminant(),
            8
        );
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(8),
            Some(NativeExecutionProduct::PreparedBifEffectLoopAbi21)
        );
    }
}
