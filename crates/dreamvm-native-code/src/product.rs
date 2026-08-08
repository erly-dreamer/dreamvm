//! Closed native execution-product identity.

use crate::AbiVersion;

/// Exact generated/runtime semantic product selected for native execution.
///
/// Product equality is stronger than ABI prefix compatibility. A concrete
/// provider layout may be checked only after both sides select this same
/// product. Native ABI major 2 and the `ExecutionWordV1` family remain names
/// reserved by ADR 0042; neither is representable by this enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NativeExecutionProduct {
    /// Current owning-term execution path with the native ABI 1.2 contract.
    LegacyOwningAbi12,
}

impl NativeExecutionProduct {
    pub(crate) const LEGACY_OWNING_ABI12_DISCRIMINANT: u8 = 1;

    /// Native provider-prefix version belonging to this exact product.
    pub const fn abi_version(self) -> AbiVersion {
        match self {
            Self::LegacyOwningAbi12 => AbiVersion::new(1, 2),
        }
    }

    pub(crate) const fn artifact_discriminant(self) -> u8 {
        match self {
            Self::LegacyOwningAbi12 => Self::LEGACY_OWNING_ABI12_DISCRIMINANT,
        }
    }

    pub(crate) const fn from_artifact_discriminant(discriminant: u8) -> Option<Self> {
        match discriminant {
            Self::LEGACY_OWNING_ABI12_DISCRIMINANT => Some(Self::LegacyOwningAbi12),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_owning_is_the_only_executable_product() {
        let product = NativeExecutionProduct::LegacyOwningAbi12;
        match product {
            NativeExecutionProduct::LegacyOwningAbi12 => {}
        }
        assert_eq!(product.abi_version(), AbiVersion::new(1, 2));
        assert_eq!(product.artifact_discriminant(), 1);
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(1),
            Some(product)
        );
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(2),
            None,
            "reserved ABI-2 and execution-word names have no persistent product"
        );
    }
}
