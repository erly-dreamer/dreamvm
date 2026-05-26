//! Shared construction error type for [`Pid`], [`Port`], and [`Ref`].
//!
//! [`NodeName`] has its own error type ([`NodeNameError`]) because its
//! failure modes are orthogonal to the identity-construction errors here.
//!
//! [`Pid`]: crate::Pid
//! [`Port`]: crate::Port
//! [`Ref`]: crate::Ref
//! [`NodeName`]: crate::NodeName
//! [`NodeNameError`]: crate::NodeNameError

use std::fmt;

/// Errors returned when constructing a [`Pid`], [`Port`], or [`Ref`].
///
/// `creation = 0` is **accepted** per ADR 0012: OTP emits it deliberately
/// for local-encoding fast paths and for non-distributed nodes that have
/// not started `net_kernel`. Decoders that reject creation=0 mistakenly
/// recast a valid wire-format value as a corruption indicator.
///
/// [`Pid`]: crate::Pid
/// [`Port`]: crate::Port
/// [`Ref`]: crate::Ref
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstructionError {
    /// `Ref::ids` must contain between 1 and 5 significant words
    /// (`1..=REF_MAX_IDS`). Zero words is structurally invalid; more than
    /// five exceeds the OTP-26 `DFLAG_V4_NC` maximum.
    InvalidRefLen,
}

impl fmt::Display for ConstructionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRefLen => {
                f.write_str("Ref ids length must be between 1 and 5 (REF_MAX_IDS)")
            }
        }
    }
}

impl std::error::Error for ConstructionError {}
