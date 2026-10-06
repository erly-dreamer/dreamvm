//! Borrowed observation of the original canonical committed port index.

/// Read-only capability supplied by the existing canonical port-ID owner.
/// This capability owns no membership or socket resource itself.
#[doc(hidden)]
pub trait SelectedPortMembership: Send + Sync {
    /// Observe whether the original local numeric port is committed.
    fn is_live(&self, id: u64) -> bool;
}
