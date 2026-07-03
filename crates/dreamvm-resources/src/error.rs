//! `ResourceError` -- error type for resource operations.

use std::fmt;

/// Errors produced by `Resource<T>` and `ResourceRef` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceError {
    /// The resource was already closed (via an explicit-close call on any
    /// clone). Subsequent operations on any surviving clone observe this error.
    ///
    /// Corresponds to OTP's behaviour when calling a BIF on an already-released
    /// `enif_make_resource` handle.
    AlreadyClosed,

    /// The caller attempted to downcast a `ResourceRef` to a concrete type
    /// that does not match the type that was wrapped at construction time.
    ///
    /// The `expected` field names the type the caller requested; `actual` names
    /// the type stored in the resource (as returned by
    /// `std::any::type_name::<T>()`).
    TypeMismatch {
        /// The Rust type name the caller requested.
        expected: &'static str,
        /// The Rust type name stored in the resource.
        actual: &'static str,
    },

    /// The resource is **poisoned**: a thread panicked while holding the
    /// internal lock, so the wrapped value may be in a torn / half-updated
    /// state. Access is refused rather than handing back possibly-corrupt data
    /// (NIF-3 P3: a poisoned resource behaves as a dead resource -- a defined
    /// error, never undefined behaviour).
    ///
    /// A poisoned resource is also observably closed (`is_closed()` is `true`),
    /// so callers that only branch on closed-ness need no new arm.
    Poisoned,
}

impl fmt::Display for ResourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyClosed => write!(f, "resource already closed"),
            Self::TypeMismatch { expected, actual } => {
                write!(
                    f,
                    "resource type mismatch: expected {expected}, got {actual}"
                )
            }
            Self::Poisoned => write!(f, "resource poisoned (a holder panicked)"),
        }
    }
}

impl std::error::Error for ResourceError {}
