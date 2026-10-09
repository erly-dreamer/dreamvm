//! Before-instruction reconstruction for the real integer recursion emitter.
//! No outgoing action, exception result or operation effect is synthesized.

use super::{
    IntegerRecursionInitialization, IntegerRecursionParentSchema, StatepointLocation,
    StatepointLocationMutability, StatepointValue, StatepointValueLocation,
    StatepointValueRepresentation,
};
use dreamvm_ir::{
    CompilerExecutionIr, FrameState, InstructionReachability, InstructionSource, Register,
};
use thiserror::Error;

/// Actual compiler publication and reload inventory of an unexecuted instruction.
///
/// The owning emitter validates stores, reload branches and any paid subtraction
/// against its actual code before this narrow producer consumes the declaration.
/// These fields themselves grant no certificate or runtime debit permission.
pub struct IntegerRecursionBeforeInstructionEmission<'emission> {
    /// Exact original instruction being resumed.
    pub source: InstructionSource,
    /// Actual current-word stores at every cold exit of this source.
    pub locations: &'emission [StatepointValueLocation],
    /// Actual generated reload registers for this source.
    pub reload: &'emission [Register],
    /// Exact debit already emitted, or absent before any debit.
    pub paid_reductions: Option<u32>,
}

/// Why exact before-instruction reconstruction cannot be certified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum IntegerRecursionBeforeInstructionRejection {
    /// Member proofs or the parent component bind different execution IR.
    #[error("before-instruction reconstruction requires the exact member IR")]
    Binding,
    /// The source, frame or register shape exceeds the initial integer product.
    #[error("before-instruction reconstruction has unsupported semantic state")]
    Semantic,
    /// Actual materialization and reload differ from the sealed initialization proof.
    #[error("before-instruction word publication or reload is incomplete")]
    Publication,
    /// A source repeats or its claimed paid debit is zero.
    #[error("before-instruction source or debit phase is invalid")]
    Phase,
    /// Bounded certificate control storage could not be admitted.
    #[error("before-instruction schema control storage could not be reserved")]
    Allocation,
    /// Runtime current-bank extents do not match the certified layout.
    #[error("before-instruction runtime current-bank extent is invalid")]
    Extent,
}

/// Checked debit phase of this original, still unexecuted instruction.
///
/// Private construction binds the exact source and emitted charge. Runtime
/// must join it to the real exit, binding lease and RunLease before minting an
/// interpreter debit permit. This static receipt cannot execute or skip debit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntegerRecursionInstructionDebit {
    source: InstructionSource,
    paid_reductions: Option<u32>,
}
impl IntegerRecursionInstructionDebit {
    /// Exact original instruction to which this phase belongs.
    pub const fn source(self) -> InstructionSource {
        self.source
    }
    /// Already paid reductions, or absent when original execution owes its debit.
    pub const fn paid_reductions(self) -> Option<u32> {
        self.paid_reductions
    }
}

/// Complete current-word layout for one unexecuted original instruction.
/// All term-role locations are writable; uninitialized Y is not a root.
#[derive(Debug)]
pub struct IntegerRecursionBeforeInstructionSite {
    source: InstructionSource,
    roots: Vec<StatepointValueLocation>,
    frame_words: u16,
    debit: IntegerRecursionInstructionDebit,
}
impl IntegerRecursionBeforeInstructionSite {
    /// Original bytecode instruction; no action or exception result has executed.
    pub const fn source(&self) -> InstructionSource {
        self.source
    }
    /// Exact initialized current-word root and reconstruction locations.
    pub fn roots(&self) -> &[StatepointValueLocation] {
        &self.roots
    }
    /// Exact original Y frame extent, including any uninitialized NonValue slot.
    pub const fn frame_words(&self) -> u16 {
        self.frame_words
    }
    /// Checked static debit phase to join beside the real runtime exit.
    pub const fn debit(&self) -> IntegerRecursionInstructionDebit {
        self.debit
    }
}

/// Exact before-instruction current frames joined to repeated parked parents.
///
/// This transient certificate borrows complete semantic IR. It supplies no
/// fingerprint, term-word ownership, code binding, runtime debit permit or
/// invocation authority. Original exception behavior is deferred to bytecode
/// re-execution; outgoing actions are still available in the borrowed IR.
pub struct IntegerRecursionBeforeInstructionSchema<'execution> {
    execution: &'execution [CompilerExecutionIr],
    sites: Vec<IntegerRecursionBeforeInstructionSite>,
    parents: IntegerRecursionParentSchema<'execution>,
}

/// Join actual cold-word publication to the shared sealed initialization proof.
///
/// Every source must retain all initialized X0/X1 and active Y0 roles. Other
/// initialized registers, handlers and frames reject. The compiler's actual
/// debit supplies policy; this producer never invents a cost from an opcode.
///
/// # Errors
/// Rejects foreign proofs, unsupported state, duplicate sources, incomplete
/// stores/reloads and bounded control-storage refusal.
pub fn verify_integer_recursion_before_instruction_schema<'execution>(
    execution: &'execution [CompilerExecutionIr],
    initialization: &[IntegerRecursionInitialization],
    parents: IntegerRecursionParentSchema<'execution>,
    emissions: &[IntegerRecursionBeforeInstructionEmission<'_>],
) -> Result<
    IntegerRecursionBeforeInstructionSchema<'execution>,
    IntegerRecursionBeforeInstructionRejection,
> {
    use IntegerRecursionBeforeInstructionRejection as Error;
    parents.bind(execution).map_err(|_| Error::Binding)?;
    if initialization.len() != execution.len() || emissions.len() > 4096 {
        return Err(Error::Binding);
    }
    for (proof, ir) in initialization.iter().zip(execution) {
        if proof.execution() != ir {
            return Err(Error::Binding);
        }
    }
    let mut sites = Vec::new();
    sites
        .try_reserve_exact(emissions.len())
        .map_err(|_| Error::Allocation)?;
    for emission in emissions {
        if sites
            .iter()
            .any(|site: &IntegerRecursionBeforeInstructionSite| site.source == emission.source)
            || emission.paid_reductions == Some(0)
        {
            return Err(Error::Phase);
        }
        let member = execution
            .iter()
            .position(|ir| ir.source == emission.source.function)
            .ok_or(Error::Binding)?;
        let node = execution[member]
            .instruction(emission.source.offset)
            .filter(|node| node.source == emission.source)
            .ok_or(Error::Binding)?;
        let InstructionReachability::Reachable(state) = &node.reachability else {
            return Err(Error::Semantic);
        };
        let frame_words = match state.frame {
            FrameState::NoFrame => 0,
            FrameState::Open { slots: 1 } => 1,
            _ => return Err(Error::Semantic),
        };
        if state.active_handler.is_some() {
            return Err(Error::Semantic);
        }
        let initialized = initialization[member]
            .at(emission.source)
            .ok_or(Error::Binding)?;
        for index in 0..128 {
            if (index >= 2 && initialized.contains(Register::X(index)))
                || (index >= frame_words && initialized.contains(Register::Y(index)))
            {
                return Err(Error::Semantic);
            }
        }
        if node
            .term_uses()
            .iter()
            .any(|register| !initialized.contains(*register))
        {
            return Err(Error::Publication);
        }
        let mut roots = Vec::new();
        roots.try_reserve_exact(3).map_err(|_| Error::Allocation)?;
        for register in [Register::X(0), Register::X(1), Register::Y(0)] {
            if !initialized.contains(register) || (register == Register::Y(0) && frame_words == 0) {
                continue;
            }
            roots.push(StatepointValueLocation {
                value: StatepointValue::TermRegister(register),
                location: match register {
                    Register::X(index) => StatepointLocation::RunningXBank { index },
                    Register::Y(_) => StatepointLocation::ActivationWordSpill {
                        word: 0,
                        representation: StatepointValueRepresentation::TermWord,
                        mutability: StatepointLocationMutability::Writable,
                    },
                },
            });
        }
        if emission.locations != roots
            || emission.reload.len() != roots.len()
            || emission
                .reload
                .iter()
                .zip(&roots)
                .any(|(register, value)| value.value != StatepointValue::TermRegister(*register))
        {
            return Err(Error::Publication);
        }
        sites.push(IntegerRecursionBeforeInstructionSite {
            source: emission.source,
            roots,
            frame_words,
            debit: IntegerRecursionInstructionDebit {
                source: emission.source,
                paid_reductions: emission.paid_reductions,
            },
        });
    }
    Ok(IntegerRecursionBeforeInstructionSchema {
        execution,
        sites,
        parents,
    })
}

impl IntegerRecursionBeforeInstructionSchema<'_> {
    /// Exact semantic rebound; equal source bytes alone do not establish binding.
    pub fn bind(
        &self,
        execution: &[CompilerExecutionIr],
    ) -> Result<(), IntegerRecursionBeforeInstructionRejection> {
        if self.execution == execution {
            Ok(())
        } else {
            Err(IntegerRecursionBeforeInstructionRejection::Binding)
        }
    }
    /// Certified repeated parked-parent component.
    pub const fn parents(&self) -> &IntegerRecursionParentSchema<'_> {
        &self.parents
    }
    /// Independent exact source and actual current-bank extent verification.
    /// A later term-owner loan must qualify the resulting root locations.
    pub fn verify_current_frame(
        &self,
        source: InstructionSource,
        running_x_words: usize,
        spill_words: usize,
    ) -> Result<&IntegerRecursionBeforeInstructionSite, IntegerRecursionBeforeInstructionRejection>
    {
        if running_x_words != 2 || spill_words != 1 {
            return Err(IntegerRecursionBeforeInstructionRejection::Extent);
        }
        self.sites
            .iter()
            .find(|site| site.source == source)
            .ok_or(IntegerRecursionBeforeInstructionRejection::Binding)
    }
}
