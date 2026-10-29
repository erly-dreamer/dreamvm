//! Shared exact-source frame and handler qualification.
use super::*;

impl Dispatcher<'_, '_, '_> {
    /// Check the source-relative shape against the current canonical frame.
    /// An unprovable frame or handler keeps the original bytecode source.
    pub(super) fn transaction_source_shape_matches(
        &self,
        plan: &dreamvm_native_statepoint::TransactionPlan,
        ordinal: u32,
        ip: usize,
        initialized: dreamvm_native_statepoint::InitializedIntegerWords,
    ) -> bool {
        use dreamvm_ir::FrameState;

        let Some(site) = plan.sites().get(ordinal as usize) else {
            return false;
        };
        let Some(state) = site.state else {
            return false;
        };
        if site.source.offset.index() != ip
            || site.source.function.module != self.cur_module.semantic_identity()
            || site.source.function != plan.execution().source
            || self.process.catch_stack.len() != self.process.module_catch_stack.len()
        {
            return false;
        }

        let base = match self.process.call_stack.last() {
            Some(frame)
                if frame.return_ip == APPLY_FUN_RETURN_SENTINEL
                    || frame.return_ip == TAIL_TRACE_RETURN_SENTINEL =>
            {
                return false;
            }
            Some(frame) => frame.caller_y_top,
            None => 0,
        };
        let frame_words = match state.frame {
            FrameState::NoFrame => 0,
            FrameState::Open { slots } => usize::from(slots),
        };
        if base.checked_add(frame_words) != Some(self.process.y_top) {
            return false;
        }

        let (required_x, required_y) = initialized.required_register_extents();
        if required_x > self.process.x_regs.len() || required_y > frame_words {
            return false;
        }

        let depth = self.process.call_stack.len();
        let local_handler = self
            .process
            .catch_stack
            .last()
            .zip(self.process.module_catch_stack.last())
            .filter(|(frame, _)| frame.stack_depth as usize == depth);
        match (state.active_handler, local_handler) {
            (None, None) => true,
            (Some(expected), Some((frame, owner))) => {
                let saved_slot =
                    (frame.y_stack_depth as usize).checked_sub(1 + usize::from(owner.y_register));
                let current_slot = self
                    .process
                    .y_top
                    .checked_sub(1 + usize::from(expected.tag));
                let restored_words = match expected.restore_frame {
                    FrameState::NoFrame => 0,
                    FrameState::Open { slots } => usize::from(slots),
                };
                owner.same_owner(self.cur_module.owner())
                    && saved_slot.is_some()
                    && saved_slot == current_slot
                    && base.checked_add(restored_words) == Some(frame.y_stack_depth as usize)
                    && self
                        .cur_module
                        .label_offsets
                        .get(&Label(frame.label))
                        .copied()
                        == Some(expected.target.index())
            }
            _ => false,
        }
    }
}
