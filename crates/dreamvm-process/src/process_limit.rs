use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

/// A checked VM-wide process-count limit.
///
/// The limit includes every live BEAM and native process in the VM, including
/// runtime-owned helper processes. Separate VM instances have separate limits.
/// Rust embedders may choose a cap below the OTP launcher's `+P 1024` minimum;
/// the SDK value is a VM resource policy, not launcher-argument validation.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ProcessLimit(u32);

impl ProcessLimit {
    /// OTP's default process limit (`ERTS_DEFAULT_MAX_PROCESSES`).
    pub const DEFAULT: Self = Self(1_048_576);
    /// Largest process table supported by OTP's `+P` contract.
    pub const MAX: u32 = 134_217_727;

    /// Validate a finite process limit.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessLimitError`] when `limit` is zero or exceeds
    /// [`Self::MAX`].
    pub const fn new(limit: u32) -> Result<Self, ProcessLimitError> {
        if limit == 0 || limit > Self::MAX {
            Err(ProcessLimitError { limit })
        } else {
            Ok(Self(limit))
        }
    }

    /// Return the numeric process limit.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Default for ProcessLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u32> for ProcessLimit {
    type Error = ProcessLimitError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<ProcessLimit> for u32 {
    fn from(value: ProcessLimit) -> Self {
        value.get()
    }
}

/// Error returned when a process-count limit is not valid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ProcessLimitError {
    limit: u32,
}

impl ProcessLimitError {
    /// Return the rejected numeric limit.
    #[must_use]
    pub const fn limit(self) -> u32 {
        self.limit
    }
}

impl fmt::Display for ProcessLimitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the process limit must be between 1 and {}, got {}",
            ProcessLimit::MAX,
            self.limit
        )
    }
}

impl std::error::Error for ProcessLimitError {}

/// Shared admission state for every process table in one VM.
///
/// The high 32 bits hold the configured limit and the low 32 bits hold the
/// live reservation count. Keeping both in one compare-exchange word makes a
/// concurrent limit update atomic with spawn admission.
pub(crate) struct ProcessAdmission {
    state: AtomicU64,
    capacity_epoch: AtomicU64,
}

impl ProcessAdmission {
    /// Compile-time ownership contract for VM-wide process admission state.
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self {
            state,
            capacity_epoch,
        } = self;
        let _: &AtomicU64 = state;
        let _: &AtomicU64 = capacity_epoch;
    }

    pub(crate) fn new(limit: u32) -> Self {
        Self {
            state: AtomicU64::new(Self::pack(limit, 0)),
            capacity_epoch: AtomicU64::new(0),
        }
    }

    pub(crate) fn limit(&self) -> u32 {
        Self::unpack(self.state.load(Ordering::Acquire)).0
    }

    #[cfg(any(test, feature = "fault-inject", feature = "test-observability"))]
    pub(crate) fn count(&self) -> u32 {
        Self::unpack(self.state.load(Ordering::Acquire)).1
    }

    pub(crate) fn set_limit(&self, limit: u32) -> bool {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            let (old_limit, count) = Self::unpack(state);
            let creates_capacity = count >= old_limit && count < limit;
            match self.state.compare_exchange_weak(
                state,
                Self::pack(limit, count),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    if creates_capacity {
                        self.advance_capacity_epoch();
                    }
                    return creates_capacity;
                }
                Err(observed) => state = observed,
            }
        }
    }

    pub(crate) fn capacity_epoch(&self) -> u64 {
        self.capacity_epoch.load(Ordering::Acquire)
    }

    pub(crate) fn try_reserve(self: &std::sync::Arc<Self>) -> Option<ProcessAdmissionReservation> {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            let (limit, count) = Self::unpack(state);
            if count >= limit {
                return None;
            }
            match self.state.compare_exchange_weak(
                state,
                Self::pack(limit, count + 1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(ProcessAdmissionReservation {
                        admission: std::sync::Arc::clone(self),
                        active: true,
                    });
                }
                Err(observed) => state = observed,
            }
        }
    }

    pub(crate) fn release(&self) {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            let (limit, count) = Self::unpack(state);
            assert!(count > 0, "process admission count underflow");
            match self.state.compare_exchange_weak(
                state,
                Self::pack(limit, count - 1),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.advance_capacity_epoch();
                    return;
                }
                Err(observed) => state = observed,
            }
        }
    }

    fn advance_capacity_epoch(&self) {
        self.capacity_epoch
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |epoch| {
                epoch.checked_add(1)
            })
            .expect("process-capacity release epoch exhausted");
    }

    const fn pack(limit: u32, count: u32) -> u64 {
        ((limit as u64) << 32) | count as u64
    }

    const fn unpack(state: u64) -> (u32, u32) {
        ((state >> 32) as u32, state as u32)
    }
}

/// A transactional reservation in one VM's live-process count.
///
/// A fresh spawn commits the reservation once its process record and directory
/// generation are published. Dropping an uncommitted guard returns the slot.
pub(crate) struct ProcessAdmissionReservation {
    admission: std::sync::Arc<ProcessAdmission>,
    active: bool,
}

impl ProcessAdmissionReservation {
    /// Transfer responsibility for the count to a resident process table.
    pub(crate) fn commit(mut self) {
        self.active = false;
    }
}

impl Drop for ProcessAdmissionReservation {
    fn drop(&mut self) {
        if self.active {
            self.admission.release();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_limit_rejects_zero() {
        assert_eq!(ProcessLimit::new(0).unwrap_err().limit(), 0);
        assert_eq!(
            ProcessLimit::new(ProcessLimit::MAX + 1)
                .unwrap_err()
                .limit(),
            ProcessLimit::MAX + 1
        );
        assert_eq!(ProcessLimit::new(1).expect("one is finite").get(), 1);
        assert_eq!(
            ProcessLimit::new(ProcessLimit::MAX)
                .expect("maximum is finite")
                .get(),
            ProcessLimit::MAX
        );
    }

    #[test]
    fn admission_updates_limit_and_count_as_one_state() {
        let admission = std::sync::Arc::new(ProcessAdmission::new(2));
        let first = admission.try_reserve().expect("first reservation");
        let second = admission.try_reserve().expect("second reservation");
        assert!(admission.try_reserve().is_none());
        let full_epoch = admission.capacity_epoch();
        assert!(admission.set_limit(3));
        assert_eq!(admission.capacity_epoch(), full_epoch + 1);
        let third = admission.try_reserve().expect("third reservation");
        assert!(admission.try_reserve().is_none());
        drop(second);
        assert_eq!(admission.capacity_epoch(), full_epoch + 2);
        let replacement = admission.try_reserve().expect("released reservation");
        drop((first, third, replacement));
    }

    #[test]
    fn limit_epoch_moves_only_when_a_full_admission_gains_capacity() {
        let admission = std::sync::Arc::new(ProcessAdmission::new(2));
        let first = admission.try_reserve().expect("first reservation");
        let epoch = admission.capacity_epoch();
        assert!(!admission.set_limit(3));
        assert_eq!(admission.capacity_epoch(), epoch);
        let second = admission.try_reserve().expect("second reservation");
        let third = admission.try_reserve().expect("third reservation");
        let full_epoch = admission.capacity_epoch();
        assert!(!admission.set_limit(2));
        assert_eq!(admission.capacity_epoch(), full_epoch);
        assert!(admission.set_limit(4));
        assert_eq!(admission.capacity_epoch(), full_epoch + 1);
        drop((first, second, third));
    }
}
