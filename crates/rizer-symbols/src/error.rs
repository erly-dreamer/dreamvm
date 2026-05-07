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
/// [`Pid`]: crate::Pid
/// [`Port`]: crate::Port
/// [`Ref`]: crate::Ref
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstructionError {
    /// `creation = 0` is reserved by OTP and must not be used for normal
    /// operations.  The value zero is used internally to represent an
    /// "unresolved" incarnation; constructing an identity with it would
    /// create a value that violates the OTP invariant that all identifiers
    /// from the same node incarnation share a non-zero creation.
    ReservedCreation,

    /// `Ref::ids` must contain between 1 and 5 significant words
    /// (`1..=REF_MAX_IDS`). Zero words is structurally invalid; more than
    /// five exceeds the OTP-26 `DFLAG_V4_NC` maximum.
    InvalidRefLen,
}

impl fmt::Display for ConstructionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReservedCreation => {
                f.write_str("creation value 0 is reserved by OTP and must not be used")
            }
            Self::InvalidRefLen => {
                f.write_str("Ref ids length must be between 1 and 5 (REF_MAX_IDS)")
            }
        }
    }
}

impl std::error::Error for ConstructionError {}
