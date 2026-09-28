//! Process-independent decisions for a mailbox sweep.
//!
//! The process inbox owns messages, signal order, and selective receive state.
//! This crate carries only the decision to keep, remove, or forward a message;
//! it never owns a process-local term or a detached transfer value.
//!
//! ```
//! use dreamvm_mailbox::SweepAction;
//!
//! let keep: SweepAction<u32> = SweepAction::Keep;
//! let remove: SweepAction<u32> = SweepAction::Remove;
//! let forward: SweepAction<u32> = SweepAction::Forward(7);
//! assert_ne!(keep, remove);
//! assert_ne!(remove, forward);
//! ```

/// The action a mailbox sweep requests for one visited message.
///
/// The inbox owns the message and its receive-order position. A caller that
/// selects `Forward` routes the message through its normal delivery owner.
/// The generic target keeps this vocabulary independent of pid identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepAction<F> {
    /// Leave the message in place.
    Keep,
    /// Remove and retire the message.
    Remove,
    /// Remove and route the message to the named target.
    Forward(F),
}
