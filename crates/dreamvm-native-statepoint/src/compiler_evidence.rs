//! Compiler-owned evidence the verifier joins against: dataflow roots, action and effect resolutions, and policy.

use dreamvm_ir::{ExecutionStatepoint, InstructionSource, InstructionSubsite, Register};

#[cfg(test)]
use crate::value::StatepointResidentSlot;

// @generated-imports
use crate::value::{
    StatepointEffectProtocol, StatepointInterruptRule, StatepointReductionRule,
    StatepointStorageLayout, StatepointSyncInput, StatepointSyncOutput, StatepointValue,
    StatepointValueLocation, StaticActionId, StaticEffectId,
};

/// Exact backend-dataflow register result before instruction definitions and
/// outcome commit at one whole-instruction semantic statepoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompilerDataflowRootResult {
    pub(crate) source: InstructionSource,
    pub(crate) subsite: InstructionSubsite,
    pub(crate) timing: CompilerDataflowRootTiming,
    pub(crate) roots: Vec<Register>,
}

/// Exact semantic phase owned by compiler dataflow roots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompilerDataflowRootTiming {
    /// Immediately before instruction definitions and outcome commit.
    BeforeInstruction,
}

#[cfg(test)]
impl CompilerDataflowRootResult {
    pub(crate) fn exact(statepoint: &ExecutionStatepoint, roots: impl Into<Vec<Register>>) -> Self {
        Self {
            source: statepoint.source,
            subsite: statepoint.subsite,
            timing: CompilerDataflowRootTiming::BeforeInstruction,
            roots: roots.into(),
        }
    }
}

/// Exact non-register dynamic term roots found by compiler liveness.
///
/// Every compiler-created live `TermWord`, including exception and helper
/// values, must be named here. V1 has no immediate/literal exclusion proof, so
/// every such value remains a mutable root. There is intentionally no
/// production constructor until the shared AOT/JIT liveness pass owns this
/// evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompilerAdditionalTermRootResult {
    pub(crate) source: InstructionSource,
    pub(crate) subsite: InstructionSubsite,
    pub(crate) roots: Box<[StatepointValue]>,
}

#[cfg(test)]
impl CompilerAdditionalTermRootResult {
    pub(crate) fn exact(
        statepoint: &ExecutionStatepoint,
        roots: impl Into<Box<[StatepointValue]>>,
    ) -> Self {
        Self {
            source: statepoint.source,
            subsite: statepoint.subsite,
            roots: roots.into(),
        }
    }
}

/// Compiler-supplied reconstruction details for one semantic CFG action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompilerActionReconstruction {
    /// Instruction-local ordinal of the exact IR action.
    pub(crate) action: StaticActionId,
    /// Logical values needed to reconstruct that action.
    pub(crate) materialize: Box<[StatepointValue]>,
}

#[cfg(test)]
impl CompilerActionReconstruction {
    pub(crate) fn exact(
        action: StaticActionId,
        materialize: impl Into<Box<[StatepointValue]>>,
    ) -> Self {
        Self {
            action,
            materialize: materialize.into(),
        }
    }
}

/// Compiler-supplied protocol for one exact semantic effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct CompilerEffectResolution {
    /// Subsite-local ordinal of the exact IR effect.
    pub(crate) effect: StaticEffectId,
    /// Protocol selected for the effect.
    pub(crate) protocol: StatepointEffectProtocol,
}

#[cfg(test)]
impl CompilerEffectResolution {
    pub(crate) const fn exact(effect: StaticEffectId, protocol: StatepointEffectProtocol) -> Self {
        Self { effect, protocol }
    }
}

/// Static storage bounds emitted by the compiler's allocation plan.
///
/// There is no production constructor until post-allocation lowering can
/// supply these facts from one shared AOT/JIT authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompilerStorageLayoutResolution {
    pub(crate) source: InstructionSource,
    pub(crate) subsite: InstructionSubsite,
    pub(crate) layout: StatepointStorageLayout,
}

#[cfg(test)]
impl CompilerStorageLayoutResolution {
    pub(crate) fn exact(
        statepoint: &ExecutionStatepoint,
        running_x_words: u32,
        activation_spill_words: u32,
        resident_slots: impl Into<Box<[StatepointResidentSlot]>>,
    ) -> Self {
        Self {
            source: statepoint.source,
            subsite: statepoint.subsite,
            layout: StatepointStorageLayout {
                running_x_words,
                activation_spill_words,
                resident_slots: resident_slots.into(),
            },
        }
    }
}

/// Exact synchronization inventory and its source/writer attribution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompilerSynchronizationResolution {
    pub(crate) source: InstructionSource,
    pub(crate) subsite: InstructionSubsite,
    pub(crate) inputs: Box<[StatepointSyncInput]>,
    pub(crate) outputs: Box<[StatepointSyncOutput]>,
}

#[cfg(test)]
impl CompilerSynchronizationResolution {
    pub(crate) fn exact(
        statepoint: &ExecutionStatepoint,
        inputs: impl Into<Box<[StatepointSyncInput]>>,
        outputs: impl Into<Box<[StatepointSyncOutput]>>,
    ) -> Self {
        Self {
            source: statepoint.source,
            subsite: statepoint.subsite,
            inputs: inputs.into(),
            outputs: outputs.into(),
        }
    }
}

/// Shared compiler-policy decision for reductions and interrupt coverage.
///
/// These choices cannot be inferred from an opcode or supplied as independent
/// flags. The sealed value binds both decisions to one exact statepoint. No
/// production constructor exists until the shared policy pass is implemented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompilerStatepointPolicy {
    pub(crate) source: InstructionSource,
    pub(crate) subsite: InstructionSubsite,
    pub(crate) reduction: StatepointReductionRule,
    pub(crate) interrupt: StatepointInterruptRule,
}

#[cfg(test)]
impl CompilerStatepointPolicy {
    pub(crate) const fn exact(
        statepoint: &ExecutionStatepoint,
        reduction: StatepointReductionRule,
        interrupt: StatepointInterruptRule,
    ) -> Self {
        Self {
            source: statepoint.source,
            subsite: statepoint.subsite,
            reduction,
            interrupt,
        }
    }
}

/// Compiler-supplied exception reconstruction policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompilerExceptionResolution {
    pub(crate) kind: CompilerExceptionResolutionKind,
}

// Whole-operation evidence constructors stay absent until their compiler
// authorities land; the verifier already handles both kinds.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CompilerExceptionResolutionKind {
    /// The compiler explicitly finds no exception reconstruction at the site.
    NotApplicable,
    /// The compiler supplies the exact values used to reconstruct an
    /// exception action.
    Reconstruct {
        /// Exact exception materialization inventory.
        materialize: Box<[StatepointValue]>,
    },
}

#[cfg(test)]
impl CompilerExceptionResolution {
    pub(crate) const fn not_applicable() -> Self {
        Self {
            kind: CompilerExceptionResolutionKind::NotApplicable,
        }
    }

    pub(crate) fn reconstruct(materialize: impl Into<Box<[StatepointValue]>>) -> Self {
        Self {
            kind: CompilerExceptionResolutionKind::Reconstruct {
                materialize: materialize.into(),
            },
        }
    }
}

/// Incomplete compiler result presented to the fail-closed verifier.
///
/// Every optional field distinguishes "the compiler proved an empty set" from
/// "the producer has not supplied this fact." The verifier never fills an
/// absent inventory with a conservative approximation.
///
/// Private fields plus the absence of general-purpose constructors keep this
/// type unconstructible outside its owning analyses. The narrow liveness audit
/// constructs it beside the real backend-dataflow producer with every other
/// evidence family absent. Later producers must follow that pattern rather
/// than exposing builders or setters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatepointCompilerResult {
    pub(crate) statepoint: ExecutionStatepoint,
    pub(crate) backend_dataflow: Option<CompilerDataflowRootResult>,
    pub(crate) additional_term_roots: Option<CompilerAdditionalTermRootResult>,
    pub(crate) storage: Option<CompilerStorageLayoutResolution>,
    pub(crate) materialize: Option<Box<[StatepointValue]>>,
    pub(crate) synchronization: Option<CompilerSynchronizationResolution>,
    pub(crate) reload: Option<Box<[StatepointValue]>>,
    pub(crate) locations: Option<Box<[StatepointValueLocation]>>,
    pub(crate) actions: Option<Box<[CompilerActionReconstruction]>>,
    pub(crate) effects: Option<Box<[CompilerEffectResolution]>>,
    pub(crate) policy: Option<CompilerStatepointPolicy>,
    pub(crate) exception: Option<CompilerExceptionResolution>,
}

#[cfg(test)]
impl StatepointCompilerResult {
    pub(crate) fn new(statepoint: ExecutionStatepoint) -> Self {
        Self {
            statepoint,
            backend_dataflow: None,
            additional_term_roots: None,
            storage: None,
            materialize: None,
            synchronization: None,
            reload: None,
            locations: None,
            actions: None,
            effects: None,
            policy: None,
            exception: None,
        }
    }

    pub(crate) fn with_backend_dataflow(mut self, roots: CompilerDataflowRootResult) -> Self {
        self.backend_dataflow = Some(roots);
        self
    }

    pub(crate) fn with_additional_term_roots(
        mut self,
        roots: CompilerAdditionalTermRootResult,
    ) -> Self {
        self.additional_term_roots = Some(roots);
        self
    }

    pub(crate) fn with_storage(mut self, storage: CompilerStorageLayoutResolution) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Supply the exact materialization inventory and its canonical locations.
    pub(crate) fn with_materialization(
        mut self,
        values: impl Into<Box<[StatepointValue]>>,
        locations: impl Into<Box<[StatepointValueLocation]>>,
    ) -> Self {
        self.materialize = Some(values.into());
        self.locations = Some(locations.into());
        self
    }

    /// Supply exact runtime input and output synchronization inventories.
    pub(crate) fn with_synchronization(
        mut self,
        synchronization: CompilerSynchronizationResolution,
    ) -> Self {
        self.synchronization = Some(synchronization);
        self
    }

    /// Supply the exact continue-edge reload inventory.
    pub(crate) fn with_reload(mut self, values: impl Into<Box<[StatepointValue]>>) -> Self {
        self.reload = Some(values.into());
        self
    }

    /// Supply one reconstruction result for every semantic action.
    pub(crate) fn with_actions(
        mut self,
        actions: impl Into<Box<[CompilerActionReconstruction]>>,
    ) -> Self {
        self.actions = Some(actions.into());
        self
    }

    /// Supply one protocol result for every semantic effect at this subsite.
    pub(crate) fn with_effects(
        mut self,
        effects: impl Into<Box<[CompilerEffectResolution]>>,
    ) -> Self {
        self.effects = Some(effects.into());
        self
    }

    pub(crate) fn with_policy(mut self, policy: CompilerStatepointPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Supply the explicit exception reconstruction decision.
    pub(crate) fn with_exception(mut self, exception: CompilerExceptionResolution) -> Self {
        self.exception = Some(exception);
        self
    }
}
