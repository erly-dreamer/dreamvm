//! Checked pending-work limits for one VM and its processes.

use std::fmt;
use std::num::NonZeroU64;
use std::sync::Mutex;

use arc_swap::ArcSwap;

/// A finite pending-work termination threshold.
///
/// A process exits when the selected pending count reaches this value. Zero
/// means "unbounded" only at legacy configuration boundaries. Once a limit
/// enters the process layer it is finite, non-zero, and fits in the signed
/// integer representation used by overflow reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PendingWorkLimit(NonZeroU64);

impl PendingWorkLimit {
    /// The largest accepted pending-work limit.
    pub const MAX: u64 = i64::MAX as u64;

    /// Check and construct a finite pending-work limit.
    pub const fn new(value: u64) -> Result<Self, PendingWorkLimitError> {
        match NonZeroU64::new(value) {
            Some(value) if value.get() <= Self::MAX => Ok(Self(value)),
            _ => Err(PendingWorkLimitError { value }),
        }
    }

    /// Return the configured limit.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

impl TryFrom<u64> for PendingWorkLimit {
    type Error = PendingWorkLimitError;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<PendingWorkLimit> for u64 {
    fn from(value: PendingWorkLimit) -> Self {
        value.get()
    }
}

impl From<PendingWorkLimit> for i64 {
    fn from(value: PendingWorkLimit) -> Self {
        i64::try_from(value.get())
            .expect("PendingWorkLimit construction guarantees an i64 representation")
    }
}

/// A value outside the finite pending-work-limit domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingWorkLimitError {
    value: u64,
}

impl PendingWorkLimitError {
    /// Return the rejected value.
    #[must_use]
    pub const fn value(self) -> u64 {
        self.value
    }
}

impl fmt::Display for PendingWorkLimitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "pending-work limit must be between 1 and {}, got {}",
            PendingWorkLimit::MAX,
            self.value
        )
    }
}

impl std::error::Error for PendingWorkLimitError {}

/// The pending-work counter selected by a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PendingWorkKind {
    /// Messages admitted to the process but not yet received.
    PendingMessages,
    /// Signals admitted to the process but not yet handled.
    PendingSignals,
}

impl fmt::Display for PendingWorkKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PendingMessages => f.write_str("pending-message"),
            Self::PendingSignals => f.write_str("pending-signal"),
        }
    }
}

/// Optional pending-work limits for a process.
///
/// `None` means unbounded on VM defaults and unconstrained on a process. The
/// same compact value can therefore describe either context
/// without sentinel integers or a wider policy object.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PendingWorkLimits {
    pending_messages: Option<PendingWorkLimit>,
    pending_signals: Option<PendingWorkLimit>,
}

impl PendingWorkLimits {
    /// Construct unbounded VM defaults or an unconstrained process policy.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending_messages: None,
            pending_signals: None,
        }
    }

    /// Return the pending-message limit, if finite.
    #[must_use]
    pub const fn pending_messages(self) -> Option<PendingWorkLimit> {
        self.pending_messages
    }

    /// Return the pending-signal limit, if finite.
    #[must_use]
    pub const fn pending_signals(self) -> Option<PendingWorkLimit> {
        self.pending_signals
    }

    /// Set the pending-message limit.
    #[must_use]
    pub const fn with_pending_messages(mut self, limit: PendingWorkLimit) -> Self {
        self.pending_messages = Some(limit);
        self
    }

    /// Check and set the pending-message limit from its integer form.
    pub fn try_with_pending_messages(mut self, limit: u64) -> Result<Self, PendingWorkLimitError> {
        self.pending_messages = Some(PendingWorkLimit::new(limit)?);
        Ok(self)
    }

    /// Set or clear the pending-message limit.
    #[must_use]
    pub const fn with_optional_pending_messages(mut self, limit: Option<PendingWorkLimit>) -> Self {
        self.pending_messages = limit;
        self
    }

    /// Set the pending-signal limit.
    #[must_use]
    pub const fn with_pending_signals(mut self, limit: PendingWorkLimit) -> Self {
        self.pending_signals = Some(limit);
        self
    }

    /// Check and set the pending-signal limit from its integer form.
    pub fn try_with_pending_signals(mut self, limit: u64) -> Result<Self, PendingWorkLimitError> {
        self.pending_signals = Some(PendingWorkLimit::new(limit)?);
        Ok(self)
    }

    /// Set or clear the pending-signal limit.
    #[must_use]
    pub const fn with_optional_pending_signals(mut self, limit: Option<PendingWorkLimit>) -> Self {
        self.pending_signals = limit;
        self
    }

    /// Return whether both fields inherit or are unbounded.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.pending_messages.is_none() && self.pending_signals.is_none()
    }

    /// Take the tighter finite value for each counter.
    #[must_use]
    pub fn tightened_with(self, other: Self) -> Self {
        Self {
            pending_messages: tighter(self.pending_messages, other.pending_messages),
            pending_signals: tighter(self.pending_signals, other.pending_signals),
        }
    }
}

fn tighter(
    left: Option<PendingWorkLimit>,
    right: Option<PendingWorkLimit>,
) -> Option<PendingWorkLimit> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(limit), None) | (None, Some(limit)) => Some(limit),
        (None, None) => None,
    }
}

/// VM-local pending-work defaults shared by sibling process tables.
///
/// Reads are lock-free. Writes are rare configuration changes and publish one
/// coherent two-limit snapshot.
pub struct PendingWorkDefaultsStore {
    current: ArcSwap<PendingWorkLimits>,
    writer: Mutex<()>,
}

impl PendingWorkDefaultsStore {
    /// Construct an unbounded store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            current: ArcSwap::from_pointee(PendingWorkLimits::new()),
            writer: Mutex::new(()),
        }
    }

    /// Read the current VM-wide defaults.
    #[must_use]
    pub fn get(&self) -> PendingWorkLimits {
        **self.current.load()
    }

    /// Replace both defaults as one snapshot.
    pub fn set(&self, limits: PendingWorkLimits) {
        let _guard = self
            .writer
            .lock()
            .expect("pending-work defaults writer poisoned");
        self.current.store(std::sync::Arc::new(limits));
    }

    /// Set or clear one VM-wide default.
    pub fn set_limit(&self, kind: PendingWorkKind, limit: Option<PendingWorkLimit>) {
        self.with_mut(|limits| {
            *limits = match kind {
                PendingWorkKind::PendingMessages => limits.with_optional_pending_messages(limit),
                PendingWorkKind::PendingSignals => limits.with_optional_pending_signals(limit),
            };
        });
    }

    /// Update the current snapshot under the writer lock.
    fn with_mut<R>(&self, update: impl FnOnce(&mut PendingWorkLimits) -> R) -> R {
        let _guard = self
            .writer
            .lock()
            .expect("pending-work defaults writer poisoned");
        let mut next = **self.current.load();
        let result = update(&mut next);
        self.current.store(std::sync::Arc::new(next));
        result
    }

    /// Resolve effective limits for process-local constraints.
    #[must_use]
    pub fn effective(&self, process_limits: PendingWorkLimits) -> PendingWorkLimits {
        self.get().tightened_with(process_limits)
    }
}

impl Default for PendingWorkDefaultsStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limit(value: u64) -> PendingWorkLimit {
        PendingWorkLimit::new(value).expect("valid test limit")
    }

    #[test]
    fn pending_work_limit_accepts_exact_checked_domain() {
        assert_eq!(std::mem::size_of::<Option<PendingWorkLimit>>(), 8);
        assert_eq!(std::mem::size_of::<PendingWorkLimits>(), 16);
        assert_eq!(PendingWorkLimit::new(1).unwrap().get(), 1);
        assert_eq!(
            i64::from(PendingWorkLimit::new(PendingWorkLimit::MAX).unwrap()),
            i64::MAX
        );
        assert_eq!(PendingWorkLimit::new(0).unwrap_err().value(), 0);
        assert_eq!(
            PendingWorkLimit::new(PendingWorkLimit::MAX + 1)
                .unwrap_err()
                .value(),
            PendingWorkLimit::MAX + 1
        );
    }

    #[test]
    fn integer_builders_apply_the_same_checked_domain() {
        let limits = PendingWorkLimits::new()
            .try_with_pending_messages(10)
            .unwrap()
            .try_with_pending_signals(20)
            .unwrap();
        assert_eq!(limits.pending_messages(), PendingWorkLimit::new(10).ok());
        assert_eq!(limits.pending_signals(), PendingWorkLimit::new(20).ok());
        assert_eq!(
            PendingWorkLimits::new()
                .try_with_pending_messages(0)
                .unwrap_err()
                .value(),
            0
        );
    }

    #[test]
    fn effective_limits_take_the_tighter_vm_or_process_constraint() {
        let unbounded = PendingWorkLimits::new();
        let finite = PendingWorkLimits::new()
            .with_pending_messages(limit(100))
            .with_pending_signals(limit(50));
        let process_limits = PendingWorkLimits::new()
            .with_pending_messages(limit(200))
            .with_pending_signals(limit(25));

        assert_eq!(unbounded.tightened_with(process_limits), process_limits);
        assert_eq!(finite.tightened_with(PendingWorkLimits::new()), finite);
        assert_eq!(
            finite.tightened_with(process_limits).pending_messages(),
            Some(limit(100))
        );
        assert_eq!(
            finite.tightened_with(process_limits).pending_signals(),
            Some(limit(25))
        );
    }
}
