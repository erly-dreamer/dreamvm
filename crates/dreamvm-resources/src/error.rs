//! Error types for resource handles and owner-tracking registries.

use std::fmt;

/// Errors produced by [`crate::Resource`] and [`dreamvm_core_heap::cold_resources::ColdHandleId`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceError {
    /// The resource was already closed (via an explicit-close call on any
    /// clone) or its cold-table slot was retired.
    AlreadyClosed,

    /// The caller attempted to downcast a cold resource slot to a concrete type
    /// that does not match the type wrapped at construction time.
    TypeMismatch {
        /// The Rust type name the caller requested.
        expected: &'static str,
        /// The Rust type name stored in the resource.
        actual: &'static str,
    },

    /// The resource is poisoned: a thread panicked while holding the internal
    /// lock, so the wrapped value may be in a torn state.
    Poisoned,

    /// The resource handle was created by an older `dreamvm dev` `cdylib`
    /// generation whose memory layout (`layout_hash`) changed in `new_gen`.
    StaleDevResource {
        /// Logical resource type label.
        type_name: &'static str,
        /// `dylib_gen` that allocated the handle.
        old_gen: u32,
        /// Active `dylib_gen` whose layout hash changed.
        new_gen: u32,
    },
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
            Self::StaleDevResource {
                type_name,
                old_gen,
                new_gen,
            } => write!(
                f,
                "stale dev resource `{type_name}` from generation {old_gen} (current generation {new_gen} changed struct layout)"
            ),
        }
    }
}

impl std::error::Error for ResourceError {}

/// Why a resource owner capability could not be captured or used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceOwnerError {
    /// No BEAM process is running in the current scheduler slot.
    NoProcessContext,
    /// The VM captured by this owner capability has stopped.
    VmStopped,
    /// The owning process exited before the resource could be registered.
    OwnerExited,
    /// The supplied pid was not minted by this registry's VM.
    ForeignOwner,
}

impl fmt::Display for ResourceOwnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoProcessContext => write!(f, "no BEAM process is running in this context"),
            Self::VmStopped => write!(f, "the resource owner's VM has stopped"),
            Self::OwnerExited => write!(f, "the resource owner process has exited"),
            Self::ForeignOwner => write!(f, "the resource owner belongs to another VM"),
        }
    }
}

impl std::error::Error for ResourceOwnerError {}
