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
}

impl ProcessAdmission {
    /// Compile-time ownership contract for VM-wide process admission state.
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self { state } = self;
        let _: &AtomicU64 = state;
    }

    pub(crate) fn new(limit: u32) -> Self {
        Self {
            state: AtomicU64::new(Self::pack(limit, 0)),
        }
    }

    pub(crate) fn limit(&self) -> u32 {
        Self::unpack(self.state.load(Ordering::Acquire)).0
    }

    #[cfg(feature = "fault-inject")]
    pub(crate) fn count(&self) -> u32 {
        Self::unpack(self.state.load(Ordering::Acquire)).1
    }

    pub(crate) fn set_limit(&self, limit: u32) {
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            let (_, count) = Self::unpack(state);
            match self.state.compare_exchange_weak(
                state,
                Self::pack(limit, count),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(observed) => state = observed,
            }
        }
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
        self.release_many(1);
    }

    pub(crate) fn release_many(&self, released: u32) {
        if released == 0 {
            return;
        }
        let mut state = self.state.load(Ordering::Acquire);
        loop {
            let (limit, count) = Self::unpack(state);
            assert!(count >= released, "process admission count underflow");
            match self.state.compare_exchange_weak(
                state,
                Self::pack(limit, count - released),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(observed) => state = observed,
            }
        }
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
/// A fresh spawn commits the reservation once its process record is resident.
/// Migration uses the same guard to retain the existing count while a record is
/// between scheduler tables. Dropping an uncommitted guard returns the slot.
pub(crate) struct ProcessAdmissionReservation {
    admission: std::sync::Arc<ProcessAdmission>,
    active: bool,
}

/// Cloneable access to one VM's process-admission domain.
///
/// Runtime adapters use this handle when an off-scheduler operation must
/// reserve a process slot before it publishes a pid. The permit is completed
/// only when the owning process table installs the corresponding record.
#[doc(hidden)]
#[derive(Clone)]
pub struct ProcessAdmissionHandle {
    admission: std::sync::Arc<ProcessAdmission>,
}

impl ProcessAdmissionHandle {
    pub(crate) fn new(admission: std::sync::Arc<ProcessAdmission>) -> Self {
        Self { admission }
    }

    /// Try to reserve one process slot without publishing process state.
    #[must_use]
    pub fn try_reserve(&self) -> Option<ProcessAdmissionPermit> {
        self.admission
            .try_reserve()
            .map(|reservation| ProcessAdmissionPermit { reservation })
    }
}

/// An admission slot reserved before its process record is installed.
///
/// Dropping an unused permit returns the slot. Installation consumes it and
/// transfers responsibility to the destination [`crate::ProcessTable`].
#[doc(hidden)]
pub struct ProcessAdmissionPermit {
    reservation: ProcessAdmissionReservation,
}

impl ProcessAdmissionPermit {
    pub(crate) fn belongs_to(&self, admission: &std::sync::Arc<ProcessAdmission>) -> bool {
        self.reservation.belongs_to(admission)
    }

    pub(crate) fn commit(self) {
        self.reservation.commit();
    }
}

impl ProcessAdmissionReservation {
    /// Guard a reservation which is already included in the shared count.
    ///
    /// Migration removes a process from one table before another table can seat
    /// it. This guard owns that in-transit count without incrementing it again.
    pub(crate) fn existing(admission: std::sync::Arc<ProcessAdmission>) -> Self {
        Self {
            admission,
            active: true,
        }
    }

    pub(crate) fn belongs_to(&self, admission: &std::sync::Arc<ProcessAdmission>) -> bool {
        std::sync::Arc::ptr_eq(&self.admission, admission)
    }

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
        admission.set_limit(3);
        let third = admission.try_reserve().expect("third reservation");
        assert!(admission.try_reserve().is_none());
        drop(second);
        let replacement = admission.try_reserve().expect("released reservation");
        drop((first, third, replacement));
    }

    #[test]
    fn unused_public_permit_returns_its_slot() {
        let admission = std::sync::Arc::new(ProcessAdmission::new(1));
        let handle = ProcessAdmissionHandle::new(std::sync::Arc::clone(&admission));

        let permit = handle.try_reserve().expect("only slot is available");
        assert!(
            handle.try_reserve().is_none(),
            "a live permit must consume its process slot"
        );

        drop(permit);
        assert!(
            handle.try_reserve().is_some(),
            "cancelling before installation must return the slot"
        );
    }
}
