//! Source-bound plan input for one prepared-BIF scalar loop.
//!
//! The plan is only compiler input. The original Dispatcher remains the
//! authority for call selection, BIF cost, postludes, and owner settlement.

use core::mem::{offset_of, size_of};
use core::sync::atomic::AtomicU64;

use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction};
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout};
use dreamvm_native_statepoint::{
    PreparedEffectLoopOperation, PreparedEffectLoopPlan, PreparedEffectLoopRejection,
    PreparedEffectLoopTarget, prepare_prepared_effect_loop_plan,
};
use dreamvm_term::BifRef;

#[repr(C)]
pub(crate) struct PreparedEffectLoopRuntimePrefix {
    pub(crate) header: AbiHeader,
    pub(crate) callout: extern "C" fn(*mut ()) -> u32,
    pub(crate) code_epoch: *const AtomicU64,
    pub(crate) trace_generation: *const AtomicU64,
}

#[repr(C)]
pub(crate) struct PreparedEffectLoopCodePrefix {
    pub(crate) header: AbiHeader,
}

/// Pointer-free scalar receipt fields plus one opaque invocation-lender
/// reference. Register words remain in the original process X/Y banks.
#[repr(C)]
pub(crate) struct PreparedEffectLoopFramePrefix {
    pub(crate) header: AbiHeader,
    pub(crate) scope: *mut (),
    pub(crate) source_ordinal: u32,
    pub(crate) paid_debit: u32,
    /// Dispatcher count before this source's attempted step.
    pub(crate) slot_steps_before: u32,
    /// Dispatcher count after this source's attempted step.
    pub(crate) slot_steps: u32,
    pub(crate) fcalls: i32,
    pub(crate) counter: i64,
    pub(crate) logical_frame: u32,
    /// Current `gc_live`, with `u32::MAX` representing `None`.
    pub(crate) gc_live: u32,
    pub(crate) capacity_words: u64,
    pub(crate) occupied_words: u64,
    pub(crate) base_stack_words: u64,
    pub(crate) young_pressure: u32,
    pub(crate) yield_enabled: u32,
    pub(crate) callout_kind: u32,
    /// Generation snapshots captured while the original owner is held.
    pub(crate) expected_code_epoch: u64,
    pub(crate) expected_trace_generation: u64,
}

const _: [(); 48] = [(); size_of::<PreparedEffectLoopRuntimePrefix>()];
const _: [(); 8] = [(); core::mem::align_of::<PreparedEffectLoopRuntimePrefix>()];
const _: [(); 24] = [(); size_of::<PreparedEffectLoopCodePrefix>()];
const _: [(); 4] = [(); core::mem::align_of::<PreparedEffectLoopCodePrefix>()];
const _: [(); 128] = [(); size_of::<PreparedEffectLoopFramePrefix>()];
const _: [(); 8] = [(); core::mem::align_of::<PreparedEffectLoopFramePrefix>()];

#[derive(Debug, Clone, Copy)]
pub(crate) struct PreparedEffectLoopPrefixGeometry {
    pub(crate) runtime: AbiLayout,
    pub(crate) code: AbiLayout,
    pub(crate) frame: AbiLayout,
    pub(crate) callout: usize,
    pub(crate) code_epoch: usize,
    pub(crate) trace_generation: usize,
    pub(crate) scope: usize,
    pub(crate) source_ordinal: usize,
    pub(crate) paid_debit: usize,
    pub(crate) slot_steps_before: usize,
    pub(crate) slot_steps: usize,
    pub(crate) fcalls: usize,
    pub(crate) counter: usize,
    pub(crate) logical_frame: usize,
    pub(crate) gc_live: usize,
    pub(crate) capacity_words: usize,
    pub(crate) occupied_words: usize,
    pub(crate) base_stack_words: usize,
    pub(crate) young_pressure: usize,
    pub(crate) yield_enabled: usize,
    pub(crate) callout_kind: usize,
    pub(crate) expected_code_epoch: usize,
    pub(crate) expected_trace_generation: usize,
}

pub(crate) fn prepared_effect_loop_prefix_geometry() -> PreparedEffectLoopPrefixGeometry {
    PreparedEffectLoopPrefixGeometry {
        runtime: AbiLayout::of::<PreparedEffectLoopRuntimePrefix>(),
        code: AbiLayout::of::<PreparedEffectLoopCodePrefix>(),
        frame: AbiLayout::of::<PreparedEffectLoopFramePrefix>(),
        callout: offset_of!(PreparedEffectLoopRuntimePrefix, callout),
        code_epoch: offset_of!(PreparedEffectLoopRuntimePrefix, code_epoch),
        trace_generation: offset_of!(PreparedEffectLoopRuntimePrefix, trace_generation),
        scope: offset_of!(PreparedEffectLoopFramePrefix, scope),
        source_ordinal: offset_of!(PreparedEffectLoopFramePrefix, source_ordinal),
        paid_debit: offset_of!(PreparedEffectLoopFramePrefix, paid_debit),
        slot_steps_before: offset_of!(PreparedEffectLoopFramePrefix, slot_steps_before),
        slot_steps: offset_of!(PreparedEffectLoopFramePrefix, slot_steps),
        fcalls: offset_of!(PreparedEffectLoopFramePrefix, fcalls),
        counter: offset_of!(PreparedEffectLoopFramePrefix, counter),
        logical_frame: offset_of!(PreparedEffectLoopFramePrefix, logical_frame),
        gc_live: offset_of!(PreparedEffectLoopFramePrefix, gc_live),
        capacity_words: offset_of!(PreparedEffectLoopFramePrefix, capacity_words),
        occupied_words: offset_of!(PreparedEffectLoopFramePrefix, occupied_words),
        base_stack_words: offset_of!(PreparedEffectLoopFramePrefix, base_stack_words),
        young_pressure: offset_of!(PreparedEffectLoopFramePrefix, young_pressure),
        yield_enabled: offset_of!(PreparedEffectLoopFramePrefix, yield_enabled),
        callout_kind: offset_of!(PreparedEffectLoopFramePrefix, callout_kind),
        expected_code_epoch: offset_of!(PreparedEffectLoopFramePrefix, expected_code_epoch),
        expected_trace_generation: offset_of!(
            PreparedEffectLoopFramePrefix,
            expected_trace_generation
        ),
    }
}

pub(crate) fn prepared_effect_loop_provider_requirements()
-> dreamvm_native_code::ArtifactAbiRequirements {
    use dreamvm_native_code::{AbiRequirement, AbiVersion, HELPER_CATALOG_VERSION, NativeHelper};
    let geometry = prepared_effect_loop_prefix_geometry();
    let requirement = |kind, minimum_layout| AbiRequirement {
        kind,
        minimum_version: AbiVersion::new(2, 1),
        minimum_layout,
    };
    dreamvm_native_code::ArtifactAbiRequirements::new(
        requirement(AbiKind::RUNTIME_CTX, geometry.runtime),
        requirement(AbiKind::CODE_CTX, geometry.code),
        requirement(AbiKind::NATIVE_FRAME, geometry.frame),
        HELPER_CATALOG_VERSION,
        NativeHelper::COUNT as u32,
    )
}

pub(crate) fn prepared_effect_loop_layout_fingerprint() -> dreamvm_native_code::Fingerprint {
    use sha2::{Digest, Sha256};
    let geometry = prepared_effect_loop_prefix_geometry();
    let mut digest = Sha256::new();
    digest.update(b"DREAM.prepared-bif-effect-loop.provider-layout.v3\0");
    digest.update(ABI_MAGIC);
    for requirement in [
        prepared_effect_loop_provider_requirements().runtime_ctx(),
        prepared_effect_loop_provider_requirements().code_ctx(),
        prepared_effect_loop_provider_requirements().native_frame(),
    ] {
        for value in [
            u64::from(requirement.kind.get()),
            u64::from(requirement.minimum_version.major()),
            u64::from(requirement.minimum_version.minor()),
            u64::from(requirement.minimum_layout.size()),
            u64::from(requirement.minimum_layout.align()),
        ] {
            digest.update(value.to_le_bytes());
        }
    }
    for offset in [
        AbiHeader::magic_offset(),
        AbiHeader::kind_offset(),
        AbiHeader::version_offset(),
        AbiHeader::layout_offset(),
        geometry.callout,
        geometry.code_epoch,
        geometry.trace_generation,
        geometry.scope,
        geometry.source_ordinal,
        geometry.paid_debit,
        geometry.slot_steps_before,
        geometry.slot_steps,
        geometry.fcalls,
        geometry.counter,
        geometry.logical_frame,
        geometry.gc_live,
        geometry.capacity_words,
        geometry.occupied_words,
        geometry.base_stack_words,
        geometry.young_pressure,
        geometry.yield_enabled,
        geometry.callout_kind,
        geometry.expected_code_epoch,
        geometry.expected_trace_generation,
    ] {
        digest.update((offset as u64).to_le_bytes());
    }
    // Include the frame encoding and callout protocol, not only field offsets.
    // The owner treats the maximum gc_live value as None. Callout kind values
    // are private ABI 2.1 values and zero remains the only continuation.
    digest.update(b"systemv;entry(runtime,code,frame)->i32\0");
    digest.update(b"body(runtime,code,frame)->i32;boundary(runtime,frame)->i32\0");
    digest.update(b"runtime.callout(frame)->u32\0");
    digest.update(u32::MAX.to_le_bytes());
    digest.update([0, 1, 2, 3, 4, 5]);
    digest.update(b"frame:no-frame=0;open=slot-count\0");
    digest.update(b"one-step-per-source;standard-cost-fcalls-debit\0");
    digest.update(b"nonzero-owner-status-preserved;u32-max-is-protocol-failure\0");
    dreamvm_native_code::Fingerprint::new(digest.finalize().into())
}

/// A source plan whose exact call site is the selected prepared counters BIF.
///
/// No module words, process references, or BIF capability are retained here.
pub(crate) struct PreparedEffectLoopDraft {
    plan: PreparedEffectLoopPlan,
    effect_bif: BifRef,
    /// Exact bound source instructions, retained as a small immutable worker
    /// input. CLIF Context construction happens only after build admission.
    instructions: Box<[(dreamvm_ir::InstructionSource, Instruction)]>,
}

impl PreparedEffectLoopDraft {
    /// Build and bind the complete source plan against this module and BIF
    /// table. Every operation and the selected callback are checked again at
    /// the consumer boundary before lowering.
    pub(crate) fn prepare(
        module: &DreamModule,
        function: &FunctionIr,
        bifs: &BifTable,
    ) -> Result<Self, PreparedEffectLoopError> {
        let plan = prepare_prepared_effect_loop_plan(module, function, bifs)
            .map_err(PreparedEffectLoopError::Source)?;
        let binding = plan
            .execution()
            .bind(module)
            .map_err(|_| PreparedEffectLoopError::Binding)?;
        if binding.function().entry != function.entry
            || binding.function().arity != function.arity
            || plan.sites().is_empty()
        {
            return Err(PreparedEffectLoopError::Binding);
        }

        // `plan.entry()` is the function entry instruction, which can include
        // a label/marker prefix before the zero-count guard. The body follows
        // that complete source graph and must not assume the guard is ordinal
        // zero.
        let shape = plan.shape();
        let ordinal_is = |ordinal: u32, expected: PreparedEffectLoopOperation| {
            plan.sites()
                .get(ordinal as usize)
                .is_some_and(|site| site.ordinal == ordinal && site.operation == expected)
        };
        if !ordinal_is(shape.effect_call, PreparedEffectLoopOperation::CallExt)
            || !ordinal_is(
                shape.small_decrement,
                PreparedEffectLoopOperation::SmallSubtract,
            )
            || !ordinal_is(shape.allocate, PreparedEffectLoopOperation::Allocate)
            || !ordinal_is(shape.deallocate, PreparedEffectLoopOperation::Deallocate)
            || !ordinal_is(shape.backedge, PreparedEffectLoopOperation::CallOnly)
            || !ordinal_is(shape.base_return, PreparedEffectLoopOperation::Return)
        {
            return Err(PreparedEffectLoopError::Binding);
        }

        let mut instructions = Vec::new();
        instructions
            .try_reserve_exact(plan.sites().len())
            .map_err(|_| PreparedEffectLoopError::Binding)?;
        let mut effect_count = 0usize;
        let mut effect_bif = None;
        for (ordinal, site) in plan.sites().iter().enumerate() {
            if usize::try_from(site.ordinal).ok() != Some(ordinal) {
                return Err(PreparedEffectLoopError::Binding);
            }
            let instruction = binding
                .resolve_instruction(site.source)
                .ok_or(PreparedEffectLoopError::Binding)?;
            if !operation_matches(site.operation, instruction) {
                return Err(PreparedEffectLoopError::Binding);
            }
            instructions.push((site.source, instruction.clone()));
            if site.ordinal == shape.effect_call {
                let Instruction::CallExt { arity, dest } = instruction else {
                    return Err(PreparedEffectLoopError::Binding);
                };
                if *arity != plan.call_target().arity() || dest.arity != plan.call_target().arity()
                {
                    return Err(PreparedEffectLoopError::Binding);
                }
                let bif = dest.bif_ref().ok_or(PreparedEffectLoopError::SelectedBif)?;
                let target = plan.call_target();
                if target.source() != site.source
                    || target.module() != "counters"
                    || target.function() != "add"
                    || target.arity() != 3
                    || !bifs.is_selected_counters_add(bif)
                    || !bifs
                        .selected_nonreplayable_fixed_return_atom(bif)
                        .is_some_and(|atom| atom.as_str() == "ok")
                {
                    return Err(PreparedEffectLoopError::SelectedBif);
                }
                effect_count += 1;
                effect_bif = Some(bif);
            }
        }
        if effect_count != 1 {
            return Err(PreparedEffectLoopError::Binding);
        }

        let roots = plan.resource_root_recipe();
        if roots.argument != shape.resource_argument
            || roots.call_frame != plan.sites()[shape.effect_call as usize].pre_frame
            || roots.before_call_registers == 0
            || roots.after_call_registers == 0
            || roots.before_tail_registers == 0
            || usize::from(roots.tail_argument) >= plan.tail_arguments().len()
            || !matches!(
                plan.sites()[shape.effect_call as usize].success,
                Some(PreparedEffectLoopTarget::Site(_))
            )
        {
            return Err(PreparedEffectLoopError::Binding);
        }

        Ok(Self {
            plan,
            effect_bif: effect_bif.ok_or(PreparedEffectLoopError::Binding)?,
            instructions: instructions.into_boxed_slice(),
        })
    }

    pub(crate) fn plan(&self) -> &PreparedEffectLoopPlan {
        &self.plan
    }

    pub(crate) const fn effect_bif(&self) -> BifRef {
        self.effect_bif
    }

    pub(crate) fn instructions(&self) -> &[(dreamvm_ir::InstructionSource, Instruction)] {
        &self.instructions
    }

    pub(crate) fn source_snapshot_bytes(&self) -> Option<u64> {
        // The plan moves into SelectedPacket and is accounted there. This
        // value covers only the separately owned source snapshot, so finish
        // accounting does not count the plan twice.
        let instruction_bytes = self.instructions.len().checked_mul(core::mem::size_of::<(
            dreamvm_ir::InstructionSource,
            Instruction,
        )>())?;
        let literal_bytes =
            self.instructions
                .iter()
                .try_fold(0usize, |bytes, (_, instruction)| {
                    let boxes = literal_box_count(instruction);
                    let payload = usize::from(boxes)
                        .checked_mul(core::mem::size_of::<dreamvm_ir::ModuleValue>())?;
                    bytes.checked_add(payload)
                })?;
        u64::try_from(instruction_bytes.checked_add(literal_bytes)?).ok()
    }

    pub(crate) fn into_parts(self) -> (PreparedEffectLoopPlan, BifRef) {
        (self.plan, self.effect_bif)
    }
}

/// Count the fixed-size `ModuleValue` payload allocations cloned into the
/// source snapshot. `ModuleValue` is `Copy` and contains only scalar loci, so
/// these boxes do not clone module term images or other variable-size data.
fn literal_box_count(instruction: &Instruction) -> u8 {
    use dreamvm_ir::Operand;
    let is_literal = |operand: &Operand| u8::from(matches!(operand, Operand::Literal(_)));
    match instruction {
        Instruction::Move { src, .. } | Instruction::IsInteger { src, .. } => is_literal(src),
        Instruction::IsEqExact { a, b, .. }
        | Instruction::IsGe { a, b, .. }
        | Instruction::IsLt { a, b, .. }
        | Instruction::GcBif2 { a, b, .. } => is_literal(a) + is_literal(b),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::literal_box_count;
    use dreamvm_ir::{Instruction, ModuleValue, Operand, Register};

    #[test]
    fn source_snapshot_counts_each_cloned_literal_payload() {
        let instruction = Instruction::GcBif2 {
            fail: dreamvm_ir::Label::NO_FAIL,
            live: 1,
            bif: dreamvm_term::BifRef::new(0),
            a: Operand::Literal(Box::new(ModuleValue::Small(1))),
            b: Operand::Register(Register::X(0)),
            dst: Register::X(0),
        };

        assert_eq!(literal_box_count(&instruction), 1);
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PreparedEffectLoopError {
    #[error("prepared-effect source plan rejected the function")]
    Source(#[source] PreparedEffectLoopRejection),
    #[error("prepared-effect source binding did not match its exact plan")]
    Binding,
    #[error("prepared-effect target is not the selected fixed-result counters BIF")]
    SelectedBif,
}

fn operation_matches(operation: PreparedEffectLoopOperation, instruction: &Instruction) -> bool {
    use Instruction as I;
    use PreparedEffectLoopOperation as O;
    matches!(
        (operation, instruction),
        (
            O::Marker,
            I::FuncInfo { .. } | I::Label { .. } | I::Line { .. } | I::DebugLine { .. }
        ) | (O::Move, I::Move { .. })
            | (
                O::Guard(_),
                I::IsEqExact { .. } | I::IsInteger { .. } | I::IsGe { .. } | I::IsLt { .. }
            )
            | (O::Allocate, I::Allocate { .. })
            | (O::CallExt, I::CallExt { .. })
            | (O::SmallSubtract, I::GcBif2 { .. })
            | (O::Deallocate, I::Deallocate { .. })
            | (O::CallOnly, I::CallOnly { .. })
            | (O::Return, I::Return)
            | (O::Jump, I::Jump { .. })
    )
}
