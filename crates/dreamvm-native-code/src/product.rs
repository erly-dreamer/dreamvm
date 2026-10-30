//! Closed native execution-product identity.

use crate::AbiVersion;

/// Closed native product identity for artifact inspection and selection.
///
/// Artifact inspection preserves exact product and ABI identity. Integer
/// invocation requires the selected service binding, completed machine-code
/// proof and original runtime loan. Retired integer ABI 2.0 is rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NativeExecutionProduct {
    /// Retired owning-term product with historical native ABI 1.2 metadata.
    LegacyOwningAbi12,
    /// Selected execution-word integer product with bounded machine-child ABI 2.1.
    /// Invocation remains gated independently from artifact inspection.
    ExecutionWordIntegerMachineChildAbi21,
    /// Experimental integer product with a scoped scalar binary callback.
    ExecutionWordIntegerScalarBinaryAbi22,
    /// Scoped canonical term-control product with native ABI 3.0.
    /// Invocation remains gated independently from artifact inspection.
    ScopedTermControlAbi30,
    /// Scoped canonical transaction product with native ABI 3.5.
    ScopedTransactionAbi35,
}

impl NativeExecutionProduct {
    pub(crate) const LEGACY_OWNING_ABI12_DISCRIMINANT: u8 = 1;

    /// Native provider-prefix version belonging to this exact product.
    pub const fn abi_version(self) -> AbiVersion {
        match self {
            Self::LegacyOwningAbi12 => AbiVersion::new(1, 2),
            Self::ExecutionWordIntegerMachineChildAbi21 => AbiVersion::new(2, 1),
            Self::ExecutionWordIntegerScalarBinaryAbi22 => AbiVersion::new(2, 2),
            Self::ScopedTermControlAbi30 => AbiVersion::new(3, 0),
            Self::ScopedTransactionAbi35 => AbiVersion::new(3, 5),
        }
    }

    pub(crate) const fn is_execution_word_integer(self) -> bool {
        matches!(
            self,
            Self::ExecutionWordIntegerMachineChildAbi21
                | Self::ExecutionWordIntegerScalarBinaryAbi22
        )
    }

    pub(crate) const fn artifact_discriminant(self) -> u8 {
        match self {
            Self::LegacyOwningAbi12 => Self::LEGACY_OWNING_ABI12_DISCRIMINANT,
            Self::ExecutionWordIntegerMachineChildAbi21 => 10,
            Self::ExecutionWordIntegerScalarBinaryAbi22 => 12,
            Self::ScopedTermControlAbi30 => 3,
            Self::ScopedTransactionAbi35 => 11,
        }
    }

    pub(crate) const fn from_artifact_discriminant(discriminant: u8) -> Option<Self> {
        match discriminant {
            Self::LEGACY_OWNING_ABI12_DISCRIMINANT => Some(Self::LegacyOwningAbi12),
            10 => Some(Self::ExecutionWordIntegerMachineChildAbi21),
            12 => Some(Self::ExecutionWordIntegerScalarBinaryAbi22),
            3 => Some(Self::ScopedTermControlAbi30),
            11 => Some(Self::ScopedTransactionAbi35),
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
            NativeExecutionProduct::ExecutionWordIntegerMachineChildAbi21 => {
                panic!("the historical product must remain selected")
            }
            NativeExecutionProduct::ScopedTermControlAbi30
            | NativeExecutionProduct::ScopedTransactionAbi35
            | NativeExecutionProduct::ExecutionWordIntegerScalarBinaryAbi22 => {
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
            None,
            "the retired ABI 2.0 identity remains unrecognized"
        );
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(10),
            Some(NativeExecutionProduct::ExecutionWordIntegerMachineChildAbi21)
        );
        assert_eq!(
            NativeExecutionProduct::ExecutionWordIntegerMachineChildAbi21.abi_version(),
            AbiVersion::new(2, 1)
        );
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(12),
            Some(NativeExecutionProduct::ExecutionWordIntegerScalarBinaryAbi22)
        );
        assert_eq!(
            NativeExecutionProduct::ExecutionWordIntegerScalarBinaryAbi22.abi_version(),
            AbiVersion::new(2, 2)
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
        assert_eq!(NativeExecutionProduct::from_artifact_discriminant(9), None);
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(11),
            Some(NativeExecutionProduct::ScopedTransactionAbi35)
        );
        assert_eq!(
            NativeExecutionProduct::ScopedTransactionAbi35.abi_version(),
            AbiVersion::new(3, 5)
        );
        assert_eq!(
            NativeExecutionProduct::from_artifact_discriminant(8),
            None,
            "the rejected prepared-effect product remains unrecognized"
        );
    }
}
