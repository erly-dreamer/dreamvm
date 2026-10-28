//! Scalar wire tags shared by the scoped transaction producer and lender.

/// Operation requested through the single ABI 3.5 operation thunk.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionOperationPhase {
    /// Qualify the interval's canonical Small inputs without mutating them.
    PrepareScalar = 0,
    /// Publish the completed ordered source prefix and scalar output.
    PublishPrefix = 1,
    /// Execute one sealed canonical frontier.
    ExecuteFrontier = 2,
}

impl TransactionOperationPhase {
    /// Decode a wire value, declining unknown phases before mutation.
    pub const fn from_wire(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::PrepareScalar),
            1 => Some(Self::PublishPrefix),
            2 => Some(Self::ExecuteFrontier),
            _ => None,
        }
    }
}

/// Outcome returned by the ABI 3.5 operation thunk.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionOperationResult {
    /// Completed with its successor source ordinal in the frame.
    Completed = 0,
    /// The scalar inputs have been qualified and prepared.
    Prepared = 1,
    /// Resume before the exact original source.
    BeforeSourceDeopt = 2,
    /// Yield under the original budget or step policy.
    Yield = 3,
    /// An epoch or observer change interrupts generated execution.
    Interrupt = 4,
    /// Canonical execution owns the next handoff.
    Handoff = 5,
    /// The canonical operation remains pending.
    Pending = 6,
    /// The original scope owns a terminal result.
    Terminal = 7,
    /// The original scope owns a caught panic for settlement.
    Panicked = 8,
}

impl TransactionOperationResult {
    /// Decode a wire value; unknown outcomes are protocol failures.
    pub const fn from_wire(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Completed),
            1 => Some(Self::Prepared),
            2 => Some(Self::BeforeSourceDeopt),
            3 => Some(Self::Yield),
            4 => Some(Self::Interrupt),
            5 => Some(Self::Handoff),
            6 => Some(Self::Pending),
            7 => Some(Self::Terminal),
            8 => Some(Self::Panicked),
            _ => None,
        }
    }
}
