//! Fixed-home, non-signaling process-info owner query.
//!
//! The request carries only atom metadata. Its captured completion enters the
//! original caller's existing materialization purpose, never its mailbox.

use dreamvm_term::{OwnedTerm, Pid, PreparedTermBuildPlanTransfer};

/// One no-force query qualified by the actual stopped target owner.
pub struct ProcessInfoProbeRequest {
    /// Exact target address, interpreted only by the captured home.
    pub target: Pid,
    /// Original caller instruction, crosschecked at completion.
    pub resume_ip: usize,
    /// Already validated atom items in their original order.
    pub keys: Vec<erly_symbols::Atom>,
    /// Preserve the original singleton or list return shape.
    pub list_form: bool,
    /// Preserve the parser's registered-name omission policy.
    pub omit_absent_registered_name: bool,
    /// Original caller generation and control ingress.
    /// An unanswered queued request returns NeedSignal when its owner closes.
    pub completion: Option<crate::ResidentHostEffects>,
}

impl core::fmt::Debug for ProcessInfoProbeRequest {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ProcessInfoProbeRequest")
            .field("target", &self.target)
            .field("resume_ip", &self.resume_ip)
            .field("keys", &self.keys)
            .field("list_form", &self.list_form)
            .finish_non_exhaustive()
    }
}

/// Result of observing the actual target without consuming its accepted prefix.
#[allow(
    clippy::large_enum_variant,
    reason = "retain the existing move-only plan inline without another snapshot allocation or refusal"
)]
pub enum ProcessInfoProbeResult {
    /// Busy, moving or unavailable owner. The original invocation must use its
    /// ordinary ordered introspection signal, including all normal costs.
    NeedSignal,
    /// A complete immutable snapshot, including authoritative `undefined`.
    /// Caller allocation refusal retains these exact sources and plan.
    Ready {
        /// Sole detached result, promoted to immutable ownership before reply.
        owned: Option<Vec<OwnedTerm>>,
        /// Inert custody of the original existing-root installation plan.
        /// Only the actual caller restores it under its complete root inventory.
        plan: Option<PreparedTermBuildPlanTransfer>,
        /// Snapshot work authored by the ordinary selected builder. Missing
        /// targets return before item charging and retain `None`.
        work_reductions: Option<u32>,
        /// Detached reply retirement observation, reported at the original end.
        retirement_incident: bool,
    },
}

/// One original caller-generation-qualified completion.
pub struct ProcessInfoProbeCompletion {
    /// Exact target selected by the original invocation.
    pub target: Pid,
    /// Original caller instruction.
    pub resume_ip: usize,
    /// Detached result or ordinary signal fallback.
    pub result: ProcessInfoProbeResult,
}

impl core::fmt::Debug for ProcessInfoProbeCompletion {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ProcessInfoProbeCompletion")
            .field("target", &self.target)
            .field("resume_ip", &self.resume_ip)
            .field(
                "ready",
                &matches!(self.result, ProcessInfoProbeResult::Ready { .. }),
            )
            .finish_non_exhaustive()
    }
}

impl ProcessInfoProbeCompletion {
    /// Retire an uninstalled result after every resident and heap loan ends.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

impl Drop for ProcessInfoProbeRequest {
    fn drop(&mut self) {
        // Receiver retirement must not strand an admitted private caller wait.
        // This fallback owns no target snapshot, user term or heap authority.
        if let Some(completion) = self.completion.take() {
            let result = ProcessInfoProbeCompletion {
                target: self.target.clone(),
                resume_ip: self.resume_ip,
                result: ProcessInfoProbeResult::NeedSignal,
            };
            if let Err(rejected) =
                completion.send_recovering(crate::ResidentHostOp::ProcessInfoProbeCompleted(result))
            {
                rejected.into_op().reject_process_gone();
            }
        }
    }
}
