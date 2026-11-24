#![forbid(unsafe_code)]

//! Checked scheduler counts for an embedded BEAM VM.

/// Largest scheduler set DREAM accepts for one VM.
///
/// This is the same bound accepted by the command-line runtime. Keeping one
/// limit avoids configurations that work through one entry point but not the
/// other.
pub const MAX_SCHEDULERS: usize = 1024;

/// Total and initially-online scheduler counts for one VM.
///
/// A topology always satisfies `1 <= online <= total <= 1024`. Offline
/// schedulers still have worker threads and run queues; BEAM scheduler-control
/// operations may bring them online later.
#[must_use = "apply the scheduler topology to VmConfig"]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SchedulerTopology {
    total: u16,
    online: u16,
}

impl SchedulerTopology {
    /// One scheduler, online from startup.
    pub const fn single() -> Self {
        Self {
            total: 1,
            online: 1,
        }
    }

    /// Build a topology in which every scheduler starts online.
    ///
    /// # Errors
    ///
    /// Returns [`SchedulerTopologyError::TotalOutOfRange`] unless `total` is in
    /// `1..=1024`.
    pub fn new(total: usize) -> Result<Self, SchedulerTopologyError> {
        Self::with_online(total, total)
    }

    /// Build a topology with explicit total and initially-online counts.
    ///
    /// # Errors
    ///
    /// Returns [`SchedulerTopologyError`] when the total is outside
    /// `1..=1024`, the online count is zero, or the online count exceeds the
    /// total.
    pub fn with_online(total: usize, online: usize) -> Result<Self, SchedulerTopologyError> {
        if !(1..=MAX_SCHEDULERS).contains(&total) {
            return Err(SchedulerTopologyError::TotalOutOfRange { total });
        }
        if online == 0 {
            return Err(SchedulerTopologyError::OnlineIsZero);
        }
        if online > total {
            return Err(SchedulerTopologyError::OnlineExceedsTotal { online, total });
        }

        Ok(Self {
            total: total as u16,
            online: online as u16,
        })
    }

    /// Number of scheduler workers in the VM.
    pub const fn total(self) -> usize {
        self.total as usize
    }

    /// Number of scheduler workers initially allowed to run process work.
    pub const fn online(self) -> usize {
        self.online as usize
    }
}

impl Default for SchedulerTopology {
    fn default() -> Self {
        Self::single()
    }
}

impl TryFrom<usize> for SchedulerTopology {
    type Error = SchedulerTopologyError;

    fn try_from(total: usize) -> Result<Self, Self::Error> {
        Self::new(total)
    }
}

/// Invalid scheduler counts for one VM.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SchedulerTopologyError {
    /// The total was zero or exceeded [`MAX_SCHEDULERS`].
    #[error("scheduler total must be between 1 and {MAX_SCHEDULERS}, got {total}")]
    TotalOutOfRange {
        /// Rejected total.
        total: usize,
    },
    /// No scheduler was initially online.
    #[error("online scheduler count must be at least 1")]
    OnlineIsZero,
    /// More schedulers were online than existed in the set.
    #[error("online scheduler count {online} exceeds scheduler total {total}")]
    OnlineExceedsTotal {
        /// Rejected initially-online count.
        online: usize,
        /// Validated total count.
        total: usize,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_total_and_online_counts() {
        assert_eq!(SchedulerTopology::new(4).unwrap().online(), 4);
        assert_eq!(SchedulerTopology::with_online(8, 3).unwrap().online(), 3);
        assert_eq!(
            SchedulerTopology::new(0),
            Err(SchedulerTopologyError::TotalOutOfRange { total: 0 })
        );
        assert_eq!(
            SchedulerTopology::new(MAX_SCHEDULERS + 1),
            Err(SchedulerTopologyError::TotalOutOfRange {
                total: MAX_SCHEDULERS + 1,
            })
        );
        assert_eq!(
            SchedulerTopology::with_online(4, 0),
            Err(SchedulerTopologyError::OnlineIsZero)
        );
        assert_eq!(
            SchedulerTopology::with_online(4, 5),
            Err(SchedulerTopologyError::OnlineExceedsTotal {
                online: 5,
                total: 4,
            })
        );
    }

    #[test]
    fn accepts_the_supported_upper_bound() {
        let topology = SchedulerTopology::with_online(MAX_SCHEDULERS, 1).unwrap();
        assert_eq!(topology.total(), MAX_SCHEDULERS);
    }
}
