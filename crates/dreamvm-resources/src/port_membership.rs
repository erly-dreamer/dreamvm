//! Borrowed observation of the original canonical committed port index.

/// Read-only capability supplied by the existing canonical port-ID owner.
/// This capability owns no membership or socket resource itself.
#[doc(hidden)]
pub trait SelectedPortMembership: Send + Sync {
    /// Observe whether the original local numeric port is committed.
    fn is_live(&self, id: u64) -> bool;
    /// Snapshot actual endpoints in the same canonical committed index.
    /// No current-owner mirror or scheduler-home routing is involved.
    #[allow(
        clippy::result_unit_err,
        reason = "the borrowed membership capability reports only retryable storage refusal"
    )]
    fn linked_ports(&self, owner: &dreamvm_term::Pid) -> Result<Vec<dreamvm_term::Port>, ()>;
}
