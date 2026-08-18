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
    fn assert_gc_field_contract(&self) {
        match self {
            Self::Created
            | Self::Runnable
            | Self::Running
            | Self::Waiting
            | Self::TrapWaitingMailbox
            | Self::TrapWaitingOther
            | Self::Hibernated
            | Self::Suspended
            | Self::Exiting
            | Self::Exited => {}
        }
    }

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

    #[doc(hidden)]
    pub fn from_process(process: &Process) -> Self {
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
    alias_stage_attempts: u64,
    alias_resident_stages: u64,
    alias_transfer_stages: u64,
    alias_dead_drops: u64,
    alias_signal_detach_operations: u64,
    alias_signal_detach_words: u64,
    alias_receiver_revalidations: u64,
    alias_conversions: u64,
    alias_conversion_drops: u64,
    alias_conversion_copy_operations: u64,
    alias_conversion_copy_words: u64,
    monitor_setups: u64,
    demonitor_operations: u64,
    alias_registrations: u64,
    alias_removals: u64,
    receive_timer_arms: u64,
    receive_timer_cancellations: u64,
    selective_receive_scans: u64,
    selective_receive_scan_hits: u64,
    selective_receive_removals: u64,
}

impl MessageSnapshot {
    fn assert_gc_field_contract(&self) {
        let Self {
            local_delivery_attempts,
            resident_admissions,
            transfer_handoffs,
            dead_target_drops,
            mailbox_enqueues,
            io_reply_intercepts,
            mailbox_target_states,
            payload_copy_operations,
            token_label_copy_operations,
            off_heap_detach_operations,
            alias_stage_attempts,
            alias_resident_stages,
            alias_transfer_stages,
            alias_dead_drops,
            alias_signal_detach_operations,
            alias_signal_detach_words,
            alias_receiver_revalidations,
            alias_conversions,
            alias_conversion_drops,
            alias_conversion_copy_operations,
            alias_conversion_copy_words,
            monitor_setups,
            demonitor_operations,
            alias_registrations,
            alias_removals,
            receive_timer_arms,
            receive_timer_cancellations,
            selective_receive_scans,
            selective_receive_scan_hits,
            selective_receive_removals,
        } = self;
        let _: &u64 = local_delivery_attempts;
        let _: &u64 = resident_admissions;
        let _: &u64 = transfer_handoffs;
        let _: &u64 = dead_target_drops;
        let _: &u64 = mailbox_enqueues;
        let _: &u64 = io_reply_intercepts;
        let _: &[u64; MailboxTargetState::COUNT] = mailbox_target_states;
        let _: &u64 = payload_copy_operations;
        let _: &u64 = token_label_copy_operations;
        let _: &u64 = off_heap_detach_operations;
        let _: &u64 = alias_stage_attempts;
        let _: &u64 = alias_resident_stages;
        let _: &u64 = alias_transfer_stages;
        let _: &u64 = alias_dead_drops;
        let _: &u64 = alias_signal_detach_operations;
        let _: &u64 = alias_signal_detach_words;
        let _: &u64 = alias_receiver_revalidations;
        let _: &u64 = alias_conversions;
        let _: &u64 = alias_conversion_drops;
        let _: &u64 = alias_conversion_copy_operations;
        let _: &u64 = alias_conversion_copy_words;
        let _: &u64 = monitor_setups;
        let _: &u64 = demonitor_operations;
        let _: &u64 = alias_registrations;
        let _: &u64 = alias_removals;
        let _: &u64 = receive_timer_arms;
        let _: &u64 = receive_timer_cancellations;
        let _: &u64 = selective_receive_scans;
        let _: &u64 = selective_receive_scan_hits;
        let _: &u64 = selective_receive_removals;
        let _: fn(&MailboxTargetState) = MailboxTargetState::assert_gc_field_contract;
    }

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

    /// Alias-message staging attempts after sender-side alias resolution.
    pub const fn alias_stage_attempts(self) -> u64 {
        self.alias_stage_attempts
    }

    /// Alias signals admitted directly to a resident owner.
    pub const fn alias_resident_stages(self) -> u64 {
        self.alias_resident_stages
    }

    /// Alias signals admitted to a sibling owner's stable producer.
    pub const fn alias_transfer_stages(self) -> u64 {
        self.alias_transfer_stages
    }

    /// Alias signals dropped because the resolved owner was no longer live.
    pub const fn alias_dead_drops(self) -> u64 {
        self.alias_dead_drops
    }

    /// Alias payload detach calls at resident or cross-scheduler admission.
    pub const fn alias_signal_detach_operations(self) -> u64 {
        self.alias_signal_detach_operations
    }

    /// Structural payload words visited by alias signal detach calls.
    pub const fn alias_signal_detach_words(self) -> u64 {
        self.alias_signal_detach_words
    }

    /// Receiver-side alias activity checks at signal conversion.
    pub const fn alias_receiver_revalidations(self) -> u64 {
        self.alias_receiver_revalidations
    }

    /// Active alias signals converted into mailbox messages.
    pub const fn alias_conversions(self) -> u64 {
        self.alias_conversions
    }

    /// Inactive alias signals discarded at receiver conversion.
    pub const fn alias_conversion_drops(self) -> u64 {
        self.alias_conversion_drops
    }

    /// Receiver-home payload copies performed by alias conversion.
    pub const fn alias_conversion_copy_operations(self) -> u64 {
        self.alias_conversion_copy_operations
    }

    /// Structural payload words visited by alias conversion copies.
    pub const fn alias_conversion_copy_words(self) -> u64 {
        self.alias_conversion_copy_words
    }

    /// Resident-table process-monitor relationships successfully established.
    pub const fn monitor_setups(self) -> u64 {
        self.monitor_setups
    }

    /// Demonitor requests accepted for a live local observer.
    pub const fn demonitor_operations(self) -> u64 {
        self.demonitor_operations
    }

    /// Process aliases successfully registered by this table.
    pub const fn alias_registrations(self) -> u64 {
        self.alias_registrations
    }

    /// Active process aliases successfully removed by this table.
    pub const fn alias_removals(self) -> u64 {
        self.alias_removals
    }

    /// Receive-after timers successfully armed for resident processes.
    pub const fn receive_timer_arms(self) -> u64 {
        self.receive_timer_arms
    }

    /// Armed receive-after timers cancelled through their retained ref.
    pub const fn receive_timer_cancellations(self) -> u64 {
        self.receive_timer_cancellations
    }

    /// BEAM selective-receive candidate peeks.
    pub const fn selective_receive_scans(self) -> u64 {
        self.selective_receive_scans
    }

    /// Selective-receive peeks that found a candidate message.
    pub const fn selective_receive_scan_hits(self) -> u64 {
        self.selective_receive_scan_hits
    }

    /// Messages removed after a successful selective-receive match.
    pub const fn selective_receive_removals(self) -> u64 {
        self.selective_receive_removals
    }

    /// Total classified outcomes for the alias-staging attempt invariant.
    pub fn classified_alias_stage_outcomes(self) -> u64 {
        self.alias_resident_stages
            .saturating_add(self.alias_transfer_stages)
            .saturating_add(self.alias_dead_drops)
    }

    /// Total classified outcomes for receiver-side alias revalidation.
    pub fn classified_alias_revalidation_outcomes(self) -> u64 {
        self.alias_conversions
            .saturating_add(self.alias_conversion_drops)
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
        self.alias_stage_attempts = self
            .alias_stage_attempts
            .saturating_add(other.alias_stage_attempts);
        self.alias_resident_stages = self
            .alias_resident_stages
            .saturating_add(other.alias_resident_stages);
        self.alias_transfer_stages = self
            .alias_transfer_stages
            .saturating_add(other.alias_transfer_stages);
        self.alias_dead_drops = self.alias_dead_drops.saturating_add(other.alias_dead_drops);
        self.alias_signal_detach_operations = self
            .alias_signal_detach_operations
            .saturating_add(other.alias_signal_detach_operations);
        self.alias_signal_detach_words = self
            .alias_signal_detach_words
            .saturating_add(other.alias_signal_detach_words);
        self.alias_receiver_revalidations = self
            .alias_receiver_revalidations
            .saturating_add(other.alias_receiver_revalidations);
        self.alias_conversions = self
            .alias_conversions
            .saturating_add(other.alias_conversions);
        self.alias_conversion_drops = self
            .alias_conversion_drops
            .saturating_add(other.alias_conversion_drops);
        self.alias_conversion_copy_operations = self
            .alias_conversion_copy_operations
            .saturating_add(other.alias_conversion_copy_operations);
        self.alias_conversion_copy_words = self
            .alias_conversion_copy_words
            .saturating_add(other.alias_conversion_copy_words);
        self.monitor_setups = self.monitor_setups.saturating_add(other.monitor_setups);
        self.demonitor_operations = self
            .demonitor_operations
            .saturating_add(other.demonitor_operations);
        self.alias_registrations = self
            .alias_registrations
            .saturating_add(other.alias_registrations);
        self.alias_removals = self.alias_removals.saturating_add(other.alias_removals);
        self.receive_timer_arms = self
            .receive_timer_arms
            .saturating_add(other.receive_timer_arms);
        self.receive_timer_cancellations = self
            .receive_timer_cancellations
            .saturating_add(other.receive_timer_cancellations);
        self.selective_receive_scans = self
            .selective_receive_scans
            .saturating_add(other.selective_receive_scans);
        self.selective_receive_scan_hits = self
            .selective_receive_scan_hits
            .saturating_add(other.selective_receive_scan_hits);
        self.selective_receive_removals = self
            .selective_receive_removals
            .saturating_add(other.selective_receive_removals);
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum LocalDeliveryOutcome {
    ResidentAdmission,
    TransferHandoff,
    DeadTargetDrop,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum AliasStageOutcome {
    Resident,
    Transfer,
    DeadDrop,
}

/// Mutable counters owned exclusively by one process table's caller thread.
#[derive(Debug, Default)]
pub(crate) struct MessageCounters {
    snapshot: MessageSnapshot,
}

impl MessageCounters {
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self { snapshot } = self;
        let _: &MessageSnapshot = snapshot;
        let _: fn(&MessageSnapshot) = MessageSnapshot::assert_gc_field_contract;
    }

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

    #[inline]
    pub(crate) fn record_alias_stage(&mut self, outcome: AliasStageOutcome) {
        self.snapshot.alias_stage_attempts = self.snapshot.alias_stage_attempts.saturating_add(1);
        match outcome {
            AliasStageOutcome::Resident => {
                self.snapshot.alias_resident_stages =
                    self.snapshot.alias_resident_stages.saturating_add(1);
            }
            AliasStageOutcome::Transfer => {
                self.snapshot.alias_transfer_stages =
                    self.snapshot.alias_transfer_stages.saturating_add(1);
            }
            AliasStageOutcome::DeadDrop => {
                self.snapshot.alias_dead_drops = self.snapshot.alias_dead_drops.saturating_add(1);
            }
        }
    }

    #[inline]
    #[cfg(feature = "unsafe-arena")]
    pub(crate) fn record_alias_signal_detach(&mut self, words: u64) {
        self.snapshot.alias_signal_detach_operations = self
            .snapshot
            .alias_signal_detach_operations
            .saturating_add(1);
        self.snapshot.alias_signal_detach_words = self
            .snapshot
            .alias_signal_detach_words
            .saturating_add(words);
    }

    #[inline]
    pub(crate) fn record_alias_revalidation(&mut self, converted: bool, words: u64) {
        self.snapshot.alias_receiver_revalidations =
            self.snapshot.alias_receiver_revalidations.saturating_add(1);
        if converted {
            self.snapshot.alias_conversions = self.snapshot.alias_conversions.saturating_add(1);
            self.snapshot.alias_conversion_copy_operations = self
                .snapshot
                .alias_conversion_copy_operations
                .saturating_add(1);
            self.snapshot.alias_conversion_copy_words = self
                .snapshot
                .alias_conversion_copy_words
                .saturating_add(words);
        } else {
            self.snapshot.alias_conversion_drops =
                self.snapshot.alias_conversion_drops.saturating_add(1);
        }
    }

    #[inline]
    pub(crate) fn record_monitor_setup(&mut self) {
        self.snapshot.monitor_setups = self.snapshot.monitor_setups.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_demonitor(&mut self) {
        self.snapshot.demonitor_operations = self.snapshot.demonitor_operations.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_alias_registration(&mut self) {
        self.snapshot.alias_registrations = self.snapshot.alias_registrations.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_alias_removal(&mut self) {
        self.snapshot.alias_removals = self.snapshot.alias_removals.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_receive_timer_arm(&mut self) {
        self.snapshot.receive_timer_arms = self.snapshot.receive_timer_arms.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_receive_timer_cancellation(&mut self) {
        self.snapshot.receive_timer_cancellations =
            self.snapshot.receive_timer_cancellations.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_selective_receive_scan(&mut self, found: bool) {
        self.snapshot.selective_receive_scans =
            self.snapshot.selective_receive_scans.saturating_add(1);
        if found {
            self.snapshot.selective_receive_scan_hits =
                self.snapshot.selective_receive_scan_hits.saturating_add(1);
        }
    }

    #[inline]
    pub(crate) fn record_selective_receive_removal(&mut self) {
        self.snapshot.selective_receive_removals =
            self.snapshot.selective_receive_removals.saturating_add(1);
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
        right.record_alias_stage(AliasStageOutcome::Transfer);
        right.record_alias_stage(AliasStageOutcome::DeadDrop);
        right.record_alias_revalidation(true, 12);
        right.record_alias_revalidation(false, 0);
        right.record_selective_receive_scan(true);
        right.record_selective_receive_scan(false);
        right.record_selective_receive_removal();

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
        assert_eq!(merged.alias_stage_attempts(), 2);
        assert_eq!(merged.classified_alias_stage_outcomes(), 2);
        assert_eq!(merged.alias_transfer_stages(), 1);
        assert_eq!(merged.alias_dead_drops(), 1);
        assert_eq!(merged.alias_receiver_revalidations(), 2);
        assert_eq!(merged.classified_alias_revalidation_outcomes(), 2);
        assert_eq!(merged.alias_conversions(), 1);
        assert_eq!(merged.alias_conversion_drops(), 1);
        assert_eq!(merged.alias_conversion_copy_operations(), 1);
        assert_eq!(merged.alias_conversion_copy_words(), 12);
        assert_eq!(merged.selective_receive_scans(), 2);
        assert_eq!(merged.selective_receive_scan_hits(), 1);
        assert_eq!(merged.selective_receive_removals(), 1);
    }
}
