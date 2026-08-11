//! Feature-gated scheduler-local fast-resume decision observation.
//!
//! The scheduler records one attempt at each inline fast-resume gate, followed
//! by either one acceptance or the exact first guardrail that declined it.
//! Counters are plain scheduler-owned integers. A runtime owner reads or takes
//! them only after the scheduler has stopped, then merges sibling snapshots.
//! The type-erased `unsafe-jit` in-region probe is outside this contract.

/// The first guardrail that declined one inline fast-resume attempt.
///
/// Variant order follows the decision order in the scheduler. The order is not
/// a policy contract; names are the durable diagnostic vocabulary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FastResumeDeclineReason {
    /// Another process is runnable on this scheduler.
    RunnableProcess,
    /// The bounded continuation burst reached its limit.
    ContinuationBurstLimit,
    /// This scheduler is draining an orderly halt.
    HaltDrain,
    /// A process requested a halt that has not yet been applied.
    PendingHalt,
    /// The VM-wide halt latch is pending.
    VmHalt,
    /// Native resource finalizers need a normal scheduler boundary.
    NativeFinalizer,
    /// A timer is due on this scheduler.
    DueTimer,
    /// The process table contains staged wakeups.
    StagedWakeup,
    /// A parked trap is ready for a scheduler poll.
    PendingTrap,
    /// A process-local OS signal subscription still needs arming.
    PendingSignalArm,
    /// At least one socket is registered, even if it is idle.
    RegisteredSocket,
    /// A native message awaits process-owned delivery.
    NativeMessageDelivery,
    /// A port has pending messages.
    PendingPortMessage,
    /// An IP tracer port is installed.
    IpTracer,
    /// At least one port is open.
    OpenPort,
    /// A scheduler-owned Rust host is installed.
    RustHost,
    /// The scheduler-owned nonresident file-device service is installed.
    FileDeviceService,
    /// A native apply result route remains live.
    ApplyResultRoute,
    /// The distribution inbox contains work.
    DistributionInbox,
    /// The cross-scheduler inbox contains work.
    SchedulerInbox,
    /// An autoload preparation completed off-scheduler.
    AutoloadCompletion,
    /// The explicit code-operation inbox contains work.
    CodeOperationInbox,
    /// The VM OS-signal inbox contains work.
    OsSignal,
    /// A module trace is pending.
    ModuleTrace,
    /// An explicit code operation is active anywhere in the VM.
    CodeOperation,
    /// Microstate accounting is enabled.
    MicrostateAccounting,
    /// Scheduler wall-time accounting is enabled.
    SchedulerWallTime,
    /// System profiling is active.
    SystemProfile,
    /// A system monitor feature is active.
    SystemMonitor,
}

impl FastResumeDeclineReason {
    const COUNT: usize = 29;

    /// Every decline reason in diagnostic display order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::RunnableProcess,
        Self::ContinuationBurstLimit,
        Self::HaltDrain,
        Self::PendingHalt,
        Self::VmHalt,
        Self::NativeFinalizer,
        Self::DueTimer,
        Self::StagedWakeup,
        Self::PendingTrap,
        Self::PendingSignalArm,
        Self::RegisteredSocket,
        Self::NativeMessageDelivery,
        Self::PendingPortMessage,
        Self::IpTracer,
        Self::OpenPort,
        Self::RustHost,
        Self::FileDeviceService,
        Self::ApplyResultRoute,
        Self::DistributionInbox,
        Self::SchedulerInbox,
        Self::AutoloadCompletion,
        Self::CodeOperationInbox,
        Self::OsSignal,
        Self::ModuleTrace,
        Self::CodeOperation,
        Self::MicrostateAccounting,
        Self::SchedulerWallTime,
        Self::SystemProfile,
        Self::SystemMonitor,
    ];

    const fn index(self) -> usize {
        self as usize
    }
}

/// A stopped-scheduler snapshot of inline fast-resume decisions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FastResumeSnapshot {
    attempts: u64,
    accepts: u64,
    declines: [u64; FastResumeDeclineReason::COUNT],
}

impl FastResumeSnapshot {
    /// Fast-resume gate evaluations.
    pub const fn attempts(self) -> u64 {
        self.attempts
    }

    /// Gate evaluations that found the scheduler world quiet.
    pub const fn accepts(self) -> u64 {
        self.accepts
    }

    /// Gate evaluations declined first by `reason`.
    pub const fn declines(self, reason: FastResumeDeclineReason) -> u64 {
        self.declines[reason.index()]
    }

    /// Merge another stopped scheduler's snapshot into this aggregate.
    pub fn merge_from(&mut self, other: Self) {
        self.attempts = self.attempts.saturating_add(other.attempts);
        self.accepts = self.accepts.saturating_add(other.accepts);
        for reason in FastResumeDeclineReason::ALL {
            let index = reason.index();
            self.declines[index] = self.declines[index].saturating_add(other.declines[index]);
        }
    }

    /// Total declined attempts across every first-reason bucket.
    pub fn declined(self) -> u64 {
        self.declines
            .iter()
            .copied()
            .fold(0, u64::saturating_add)
    }
}

/// Mutable counters owned exclusively by one scheduler thread.
#[derive(Debug, Default)]
pub(crate) struct FastResumeCounters {
    snapshot: FastResumeSnapshot,
}

impl FastResumeCounters {
    #[inline]
    pub(crate) fn record_attempt(&mut self) {
        self.snapshot.attempts = self.snapshot.attempts.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_accept(&mut self) {
        self.snapshot.accepts = self.snapshot.accepts.saturating_add(1);
    }

    #[inline]
    pub(crate) fn record_decline(&mut self, reason: FastResumeDeclineReason) {
        let count = &mut self.snapshot.declines[reason.index()];
        *count = count.saturating_add(1);
    }

    pub(crate) const fn snapshot(&self) -> FastResumeSnapshot {
        self.snapshot
    }

    pub(crate) fn take(&mut self) -> FastResumeSnapshot {
        std::mem::take(&mut self.snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopped_scheduler_snapshots_merge_by_exact_reason() {
        let mut left = FastResumeCounters::default();
        left.record_attempt();
        left.record_decline(FastResumeDeclineReason::RegisteredSocket);
        let mut right = FastResumeCounters::default();
        right.record_attempt();
        right.record_accept();

        let mut merged = left.snapshot();
        merged.merge_from(right.snapshot());

        assert_eq!(merged.attempts(), 2);
        assert_eq!(merged.accepts(), 1);
        assert_eq!(merged.declined(), 1);
        assert_eq!(
            merged.declines(FastResumeDeclineReason::RegisteredSocket),
            1
        );
    }
}
