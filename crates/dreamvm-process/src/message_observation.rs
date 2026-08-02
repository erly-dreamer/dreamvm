//! Feature-gated process-table message-path observation.
//!
//! One [`ProcessTable`](crate::ProcessTable) owns one set of plain counters.
//! The table records only work it performs on its caller thread. Runtime owners
//! read or take a snapshot after that table's drive loop has stopped, then merge
//! stopped sibling snapshots. A transfer handoff means this table admitted work
//! to a channel or migration-stable producer. It is not an end-to-end delivery
//! completion, which belongs to the receiving scheduler or distribution owner.

use crate::{Process, ProcessStatus};

/// Target lifecycle state observed immediately before a mailbox enqueue.
///
/// Trap waits are split by mailbox eligibility because an ordinary I/O trap
/// must not wake for a message, while a native selective receive or fiber park
/// can explicitly request mailbox wakeups.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MailboxTargetState {
    /// Created but not yet scheduled.
    Created,
    /// Already runnable.
    Runnable,
    /// Currently running.
    Running,
    /// Parked in an ordinary BEAM receive and wake-eligible.
    Waiting,
    /// Trap-parked with mailbox wake eligibility enabled.
    TrapWaitingMailbox,
    /// Trap-parked on work unrelated to mailbox arrivals.
    TrapWaitingOther,
    /// Hibernated.
    Hibernated,
    /// Explicitly suspended.
    Suspended,
    /// Exit cleanup is in progress.
    Exiting,
    /// Exit cleanup is complete.
    Exited,
}

impl MailboxTargetState {
    const COUNT: usize = 10;

    /// Every state bucket in deterministic diagnostic order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::Created,
        Self::Runnable,
        Self::Running,
        Self::Waiting,
        Self::TrapWaitingMailbox,
        Self::TrapWaitingOther,
        Self::Hibernated,
        Self::Suspended,
        Self::Exiting,
        Self::Exited,
    ];

    const fn index(self) -> usize {
        self as usize
    }

    pub(crate) fn from_process(process: &Process) -> Self {
        match &process.status {
            ProcessStatus::Created => Self::Created,
            ProcessStatus::Runnable => Self::Runnable,
            ProcessStatus::Running => Self::Running,
            ProcessStatus::Waiting => Self::Waiting,
            ProcessStatus::TrapWaiting if process.trap_wants_mailbox => Self::TrapWaitingMailbox,
            ProcessStatus::TrapWaiting => Self::TrapWaitingOther,
            ProcessStatus::Hibernated => Self::Hibernated,
            ProcessStatus::Suspended => Self::Suspended,
            ProcessStatus::Exiting(_) => Self::Exiting,
            ProcessStatus::Exited => Self::Exited,
        }
    }

    const fn wake_eligible(self) -> bool {
        matches!(self, Self::Waiting | Self::TrapWaitingMailbox)
    }
}

/// A stopped process-table snapshot of local message-path work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MessageSnapshot {
    local_delivery_attempts: u64,
    resident_admissions: u64,
    transfer_handoffs: u64,
    dead_target_drops: u64,
    mailbox_enqueues: u64,
    io_reply_intercepts: u64,
    mailbox_target_states: [u64; MailboxTargetState::COUNT],
    payload_copy_operations: u64,
    token_label_copy_operations: u64,
    off_heap_detach_operations: u64,
}

impl MessageSnapshot {
    /// Concrete local-pid delivery attempts owned by this table.
    pub const fn local_delivery_attempts(self) -> u64 {
        self.local_delivery_attempts
    }

    /// Attempts admitted directly to a resident target.
    pub const fn resident_admissions(self) -> u64 {
        self.resident_admissions
    }

    /// Attempts admitted to a channel or migration-stable producer.
    ///
    /// A handoff is not a claim that the receiving scheduler completed
    /// delivery.
    pub const fn transfer_handoffs(self) -> u64 {
        self.transfer_handoffs
    }

    /// Attempts silently dropped because the concrete local target was absent.
    pub const fn dead_target_drops(self) -> u64 {
        self.dead_target_drops
    }

    /// Messages actually appended to a resident process mailbox.
    pub const fn mailbox_enqueues(self) -> u64 {
        self.mailbox_enqueues
    }

    /// I/O replies consumed by a resident trap slot instead of its mailbox.
    pub const fn io_reply_intercepts(self) -> u64 {
        self.io_reply_intercepts
    }

    /// Mailbox enqueues observed in one exact target state.
    pub const fn mailbox_target_state(self, state: MailboxTargetState) -> u64 {
        self.mailbox_target_states[state.index()]
    }

    /// Mailbox enqueues whose target was eligible to wake for that arrival.
    pub fn wake_eligible_mailbox_enqueues(self) -> u64 {
        MailboxTargetState::ALL
            .into_iter()
            .filter(|state| state.wake_eligible())
            .map(|state| self.mailbox_target_state(state))
            .fold(0, u64::saturating_add)
    }

    /// Payload `Term::copy_into` calls made for the observed send path.
    pub const fn payload_copy_operations(self) -> u64 {
        self.payload_copy_operations
    }

    /// Live sequence-token label `Term::copy_into` calls made with a payload.
    pub const fn token_label_copy_operations(self) -> u64 {
        self.token_label_copy_operations
    }

    /// `OffHeapTerm::detach` calls made for an observed transfer or I/O slot.
    pub const fn off_heap_detach_operations(self) -> u64 {
        self.off_heap_detach_operations
    }

    /// Total classified outcomes for the local-delivery attempt invariant.
    pub fn classified_local_delivery_outcomes(self) -> u64 {
        self.resident_admissions
            .saturating_add(self.transfer_handoffs)
            .saturating_add(self.dead_target_drops)
    }

    /// Merge another stopped table's snapshot into this aggregate.
    pub fn merge_from(&mut self, other: Self) {
        self.local_delivery_attempts = self
            .local_delivery_attempts
            .saturating_add(other.local_delivery_attempts);
        self.resident_admissions = self
            .resident_admissions
            .saturating_add(other.resident_admissions);
        self.transfer_handoffs = self
            .transfer_handoffs
            .saturating_add(other.transfer_handoffs);
        self.dead_target_drops = self
            .dead_target_drops
            .saturating_add(other.dead_target_drops);
        self.mailbox_enqueues = self.mailbox_enqueues.saturating_add(other.mailbox_enqueues);
        self.io_reply_intercepts = self
            .io_reply_intercepts
            .saturating_add(other.io_reply_intercepts);
        for state in MailboxTargetState::ALL {
            let index = state.index();
            self.mailbox_target_states[index] = self.mailbox_target_states[index]
                .saturating_add(other.mailbox_target_states[index]);
        }
        self.payload_copy_operations = self
            .payload_copy_operations
            .saturating_add(other.payload_copy_operations);
        self.token_label_copy_operations = self
            .token_label_copy_operations
            .saturating_add(other.token_label_copy_operations);
        self.off_heap_detach_operations = self
            .off_heap_detach_operations
            .saturating_add(other.off_heap_detach_operations);
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum LocalDeliveryOutcome {
    ResidentAdmission,
    TransferHandoff,
    DeadTargetDrop,
}

/// Mutable counters owned exclusively by one process table's caller thread.
#[derive(Debug, Default)]
pub(crate) struct MessageCounters {
    snapshot: MessageSnapshot,
}

impl MessageCounters {
    #[inline]
    pub(crate) fn record_local_delivery(&mut self, outcome: LocalDeliveryOutcome) {
        self.snapshot.local_delivery_attempts =
            self.snapshot.local_delivery_attempts.saturating_add(1);
        match outcome {
            LocalDeliveryOutcome::ResidentAdmission => {
                self.snapshot.resident_admissions =
                    self.snapshot.resident_admissions.saturating_add(1);
            }
            LocalDeliveryOutcome::TransferHandoff => {
                self.snapshot.transfer_handoffs = self.snapshot.transfer_handoffs.saturating_add(1);
            }
            LocalDeliveryOutcome::DeadTargetDrop => {
                self.snapshot.dead_target_drops = self.snapshot.dead_target_drops.saturating_add(1);
            }
        }
    }

    #[inline]
    pub(crate) fn record_mailbox_enqueue(&mut self, state: MailboxTargetState) {
        self.snapshot.mailbox_enqueues = self.snapshot.mailbox_enqueues.saturating_add(1);
        let count = &mut self.snapshot.mailbox_target_states[state.index()];
        *count = count.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_io_reply_intercept(&mut self) {
        self.snapshot.io_reply_intercepts = self.snapshot.io_reply_intercepts.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_payload_copy(&mut self) {
        self.snapshot.payload_copy_operations =
            self.snapshot.payload_copy_operations.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_token_label_copy(&mut self) {
        self.snapshot.token_label_copy_operations =
            self.snapshot.token_label_copy_operations.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_off_heap_detach(&mut self) {
        self.snapshot.off_heap_detach_operations =
            self.snapshot.off_heap_detach_operations.saturating_add(1);
    }

    pub(crate) const fn snapshot(&self) -> MessageSnapshot {
        self.snapshot
    }

    pub(crate) fn take(&mut self) -> MessageSnapshot {
        std::mem::take(&mut self.snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_snapshots_merge_without_losing_the_attempt_invariant() {
        let mut left = MessageCounters::default();
        left.record_local_delivery(LocalDeliveryOutcome::ResidentAdmission);
        left.record_mailbox_enqueue(MailboxTargetState::Waiting);
        left.record_payload_copy();
        let mut right = MessageCounters::default();
        right.record_local_delivery(LocalDeliveryOutcome::TransferHandoff);
        right.record_local_delivery(LocalDeliveryOutcome::DeadTargetDrop);

        let mut merged = left.snapshot();
        merged.merge_from(right.snapshot());

        assert_eq!(merged.local_delivery_attempts(), 3);
        assert_eq!(merged.classified_local_delivery_outcomes(), 3);
        assert_eq!(merged.resident_admissions(), 1);
        assert_eq!(merged.transfer_handoffs(), 1);
        assert_eq!(merged.dead_target_drops(), 1);
        assert_eq!(merged.mailbox_enqueues(), 1);
        assert_eq!(merged.wake_eligible_mailbox_enqueues(), 1);
        assert_eq!(merged.payload_copy_operations(), 1);
    }
}
