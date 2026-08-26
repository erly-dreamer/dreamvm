//! Scheduler-owned execution state for one BEAM process.
//!
//! [`Task`] combines interpreter state with the immutable code generation and
//! scheduling metadata needed to run a process. The resident store co-owns it
//! with the process lifecycle record, so heap, mailbox, links, monitors, flags,
//! and status are not duplicated here. `dreamvm-sched` is the layer that
//! composes those records because the process and interpreter crates do not
//! depend on each other.

use std::sync::Arc;

use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_interp::{ProcessImpl, SchedulingPolicy};
use dreamvm_term::Pid;

/// Typed scheduler destination retained by one hidden on-load coordinator.
pub(crate) enum OnLoadCoordinatorDestination {
    CodeService {
        operation: crate::code_service::OperationId,
    },
    Autoload {
        module: erly_symbols::Atom,
        intent: crate::autoload::FlightId,
    },
}

/// How the hidden coordinator reached its resident terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OnLoadCoordinatorTerminalOutcome {
    /// The hidden bytecode returned after its private finish intercept.
    Returned,
    /// Process teardown interrupted the hidden bytecode or a purge trap.
    Terminated,
}

/// Root-free scheduler effect detached before one coordinator resident closes.
///
/// The effect deliberately carries no term, executable owner, lease, purge
/// token, or resident pointer. Scheduler auxiliary work may retain it across a
/// transient process-admission refusal without extending process or code
/// liveness.
pub(crate) struct OnLoadCoordinatorTerminalEffect {
    pub(crate) destination: OnLoadCoordinatorDestination,
    pub(crate) module: erly_symbols::Atom,
    pub(crate) phase: dreamvm_interp::OnLoadCoordinatorPhase,
    pub(crate) outcome: OnLoadCoordinatorTerminalOutcome,
    /// `+P` release epoch observed before the last failed recovery admission.
    ///
    /// This is retry control only. It retains neither a seat nor a process.
    pub(crate) retry_after_capacity_epoch: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OnLoadCoordinatorTerminalAction {
    Settle,
    MarkFailedThenRecover,
    RecoverFailedPurge,
}

impl OnLoadCoordinatorTerminalEffect {
    pub(crate) fn action(&self) -> OnLoadCoordinatorTerminalAction {
        match (self.phase, self.outcome) {
            (dreamvm_interp::OnLoadCoordinatorPhase::PublishReady, _)
            | (dreamvm_interp::OnLoadCoordinatorPhase::FailedTerminal, _)
            | (
                dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                OnLoadCoordinatorTerminalOutcome::Returned,
            ) => OnLoadCoordinatorTerminalAction::Settle,
            (dreamvm_interp::OnLoadCoordinatorPhase::CallingHook, _) => {
                OnLoadCoordinatorTerminalAction::MarkFailedThenRecover
            }
            (
                dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                OnLoadCoordinatorTerminalOutcome::Terminated,
            ) => OnLoadCoordinatorTerminalAction::RecoverFailedPurge,
        }
    }
}

/// Per-process execution state co-owned by a resident body.
///
/// The resident store selects a runnable BEAM resident and lends its task and
/// process together for one scheduler slot. Lifecycle state (status, mailbox,
/// links, monitors, flags) remains canonical in that resident's `Process`;
/// `Task<P>` holds only the execution-side state needed for the slot.
pub struct Task<P: SchedulingPolicy> {
    /// Canonical pid used to correlate the task with its lifecycle record.
    pub(crate) pid: Pid,

    /// Interpreter execution state: registers, call stack, IP, reduction
    /// counter. Mutated exclusively by `Dispatcher::run()` during a slot.
    pub interp: ProcessImpl<P>,

    /// The loaded module this task executes against.
    ///
    /// Tasks from the same code generation share this immutable value. Loading
    /// a new generation replaces the registry entry without changing tasks
    /// that still execute the old generation.
    pub(crate) module: Arc<ActivatedExecutionModule>,

    /// Whether `system_profile(runnable_procs)` currently counts this task as
    /// active.
    ///
    /// OTP emits a `{profile, Pid, active|inactive, ...}` message only at a
    /// true runnable-to-non-runnable transition, not on every context switch
    /// (`profile_runnable_proc` in `erl_process.c`). This edge state suppresses
    /// a false inactive/active pair when reduction exhaustion re-enqueues a
    /// process that remains runnable.
    ///
    /// Emit sites first check whether runnable-process profiling is enabled, so
    /// ordinary scheduling does not read or update this field.
    pub(crate) profile_runnable: bool,

    /// Original typed operation destination, absent from ordinary processes.
    pub(crate) on_load_destination: Option<OnLoadCoordinatorDestination>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effect(
        phase: dreamvm_interp::OnLoadCoordinatorPhase,
        outcome: OnLoadCoordinatorTerminalOutcome,
    ) -> OnLoadCoordinatorTerminalEffect {
        OnLoadCoordinatorTerminalEffect {
            destination: OnLoadCoordinatorDestination::CodeService { operation: 7 },
            module: erly_symbols::Atom::from_utf8(b"on_load_terminal_test").expect("test atom"),
            phase,
            outcome,
            retry_after_capacity_epoch: None,
        }
    }

    #[test]
    fn abnormal_hook_death_enters_failed_purge_recovery() {
        assert_eq!(
            effect(
                dreamvm_interp::OnLoadCoordinatorPhase::CallingHook,
                OnLoadCoordinatorTerminalOutcome::Terminated,
            )
            .action(),
            OnLoadCoordinatorTerminalAction::MarkFailedThenRecover,
        );
    }

    #[test]
    fn death_during_failed_purge_reenters_after_token_drop() {
        assert_eq!(
            effect(
                dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                OnLoadCoordinatorTerminalOutcome::Terminated,
            )
            .action(),
            OnLoadCoordinatorTerminalAction::RecoverFailedPurge,
        );
        assert_eq!(
            effect(
                dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
                OnLoadCoordinatorTerminalOutcome::Returned,
            )
            .action(),
            OnLoadCoordinatorTerminalAction::Settle,
        );
    }

    #[test]
    fn publication_and_close_or_stale_terminals_settle_once() {
        for phase in [
            dreamvm_interp::OnLoadCoordinatorPhase::PublishReady,
            dreamvm_interp::OnLoadCoordinatorPhase::FailedTerminal,
        ] {
            assert_eq!(
                effect(phase, OnLoadCoordinatorTerminalOutcome::Terminated).action(),
                OnLoadCoordinatorTerminalAction::Settle,
            );
        }
    }

    #[test]
    fn capacity_retry_control_cannot_change_terminal_semantics() {
        let mut retained = effect(
            dreamvm_interp::OnLoadCoordinatorPhase::PurgingFailed,
            OnLoadCoordinatorTerminalOutcome::Terminated,
        );
        let action = retained.action();
        retained.retry_after_capacity_epoch = Some(41);
        assert_eq!(retained.action(), action);
    }
}

/// Scheduler task fields admitted to one process-GC inventory.
#[doc(hidden)]
pub(crate) struct TaskGcRootParts<'roots, P: SchedulingPolicy> {
    /// Interpreter-owned execution roots.
    pub(crate) interp: &'roots mut ProcessImpl<P>,
    /// Proof that the remaining task fields are identity or metadata only.
    pub(crate) detached: TaskDetachedRootAuthority,
}

/// Owner-minted proof for scheduler task fields outside interpreter state.
///
/// The token is sealed inside this module. [`Task::split_gc_roots`] mints it
/// only after exhaustively destructuring the owning task record.
#[doc(hidden)]
pub(crate) struct TaskDetachedRootAuthority {
    _private: (),
}

impl TaskDetachedRootAuthority {
    pub(crate) fn retain(&self) {}
}

impl<P: SchedulingPolicy> Task<P> {
    /// Create a new task.
    ///
    /// The caller must set `interp.ip` to the entry offset before admitting the
    /// task and process together to the resident store.
    ///
    /// Lifecycle state for this process lives in the co-owned resident body;
    /// `Task` does not own a `Process` copy.
    pub(crate) fn new(
        pid: Pid,
        interp: ProcessImpl<P>,
        module: Arc<ActivatedExecutionModule>,
    ) -> Self {
        Self {
            pid,
            interp,
            module,
            profile_runnable: false,
            on_load_destination: None,
        }
    }

    /// Split this task at the scheduler's process-GC ownership seam.
    ///
    /// The exhaustive pattern prevents a future term-bearing task field from
    /// sitting beside `interp` without an explicit inventory decision.
    pub(crate) fn split_gc_roots(&mut self) -> TaskGcRootParts<'_, P> {
        let Self {
            pid,
            interp,
            module,
            profile_runnable,
            on_load_destination,
        } = self;
        let _: &Pid = pid;
        let _: &Arc<ActivatedExecutionModule> = module;
        let _: &bool = profile_runnable;
        let _: &Option<OnLoadCoordinatorDestination> = on_load_destination;
        TaskGcRootParts {
            interp,
            detached: TaskDetachedRootAuthority { _private: () },
        }
    }

    /// Detach the sole scheduler effect owed by a hidden coordinator terminal.
    ///
    /// Every task-terminal path calls this before closing the resident. Taking
    /// the destination makes settlement one-shot even if teardown itself is
    /// observed through more than one scheduler boundary.
    pub(crate) fn take_on_load_terminal_effect(
        &mut self,
        outcome: OnLoadCoordinatorTerminalOutcome,
    ) -> Option<OnLoadCoordinatorTerminalEffect> {
        self.on_load_destination.as_ref()?;
        let state = self
            .interp
            .on_load_coordinator()
            .expect("a typed on-load destination retains scalar coordinator state");
        let module = state.module().clone();
        let phase = state.phase();
        let destination = self
            .on_load_destination
            .take()
            .expect("validated on-load destination remains installed");
        Some(OnLoadCoordinatorTerminalEffect {
            destination,
            module,
            phase,
            outcome,
            retry_after_capacity_epoch: None,
        })
    }
}
