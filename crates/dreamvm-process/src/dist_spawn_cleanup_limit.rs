use std::fmt;

/// Maximum number of post-requester distributed-spawn cleanups retained by a VM.
///
/// A cleanup entry is needed only when a linked or monitored distributed spawn
/// remains in flight after its requester exits or abandons it. Reaching the
/// limit never evicts an older relationship: the connection which owns the new
/// relationship is quarantined and torn down so node-down processing resolves
/// the remote half instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DistributedSpawnCleanupLimit(u32);

impl DistributedSpawnCleanupLimit {
    /// Compile-time ownership contract for the scalar cleanup budget.
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self(limit) = self;
        let _: &u32 = limit;
    }

    /// Default VM-wide cleanup budget.
    pub const DEFAULT: Self = Self(4_096);

    /// Construct a non-zero cleanup budget.
    ///
    /// # Errors
    ///
    /// Returns [`DistributedSpawnCleanupLimitError`] when `limit` is zero.
    pub const fn new(limit: u32) -> Result<Self, DistributedSpawnCleanupLimitError> {
        if limit == 0 {
            Err(DistributedSpawnCleanupLimitError { limit })
        } else {
            Ok(Self(limit))
        }
    }

    /// Return the configured entry count.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

impl Default for DistributedSpawnCleanupLimit {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl fmt::Display for DistributedSpawnCleanupLimit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl TryFrom<u32> for DistributedSpawnCleanupLimit {
    type Error = DistributedSpawnCleanupLimitError;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<DistributedSpawnCleanupLimit> for u32 {
    fn from(value: DistributedSpawnCleanupLimit) -> Self {
        value.get()
    }
}

/// A distributed-spawn cleanup budget must retain at least one entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DistributedSpawnCleanupLimitError {
    limit: u32,
}

impl DistributedSpawnCleanupLimitError {
    /// Return the rejected numeric limit.
    #[must_use]
    pub const fn limit(self) -> u32 {
        self.limit
    }
}

impl fmt::Display for DistributedSpawnCleanupLimitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "the distributed-spawn cleanup limit must be greater than zero, got {}",
            self.limit
        )
    }
}

impl std::error::Error for DistributedSpawnCleanupLimitError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_is_rejected() {
        assert_eq!(
            DistributedSpawnCleanupLimit::new(0),
            Err(DistributedSpawnCleanupLimitError { limit: 0 })
        );
    }
}
