//! Scalar outcomes of a canonical-state native run.

/// Result of a source-bound helper or a generated child invocation.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanonicalRunOutcome {
    /// The source completed and generated control may continue.
    Continue = 0,
    /// The real child frame and entry have been committed.
    CallReady = 1,
    /// The matching caller's real frame has been restored and settled.
    ReturnRestored = 2,
    /// Resume at the original source before it was paid.
    BeforeSource = 3,
    /// The original execution budget or step policy requires a yield.
    Yield = 4,
    /// An observer or code generation change requires a boundary.
    Interrupt = 5,
    /// Canonical execution owns the committed handoff.
    Handoff = 6,
    /// The original operation remains pending.
    Pending = 7,
    /// The original execution scope owns a terminal result.
    Terminal = 8,
    /// A caught panic is awaiting settlement outside the lender.
    Panicked = 9,
    /// A committed tail target is ready after the current machine frame ends.
    TailReady = 10,
    /// An impossible or unknown protocol input was rejected.
    ProtocolError = u32::MAX,
}

impl CanonicalRunOutcome {
    /// Decode a wire outcome, rejecting unknown values.
    pub const fn from_wire(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Continue),
            1 => Some(Self::CallReady),
            2 => Some(Self::ReturnRestored),
            3 => Some(Self::BeforeSource),
            4 => Some(Self::Yield),
            5 => Some(Self::Interrupt),
            6 => Some(Self::Handoff),
            7 => Some(Self::Pending),
            8 => Some(Self::Terminal),
            9 => Some(Self::Panicked),
            10 => Some(Self::TailReady),
            u32::MAX => Some(Self::ProtocolError),
            _ => None,
        }
    }
}
