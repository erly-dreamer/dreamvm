//! Strictly interior operations. Service and error ownership stays canonical.

use crate::*;
use dreamvm_code_server::PackedOpcode;

impl Dispatcher<'_, '_, '_> {
    /// Run compact, zero-debit instructions while all original boundaries are
    /// inactive. Every marker keeps its own canonical IP and step observation.
    /// A miss leaves its instruction untouched for the original loop.
    #[inline(never)]
    pub(super) fn run_turn(
        &mut self,
        module: &ExecutionModuleDispatchBorrow,
        ip: &mut usize,
        fcalls: &mut i32,
        steps: &mut u32,
    ) -> Result<bool, DispatchStop> {
        #[cfg(feature = "scoped-transaction-jit")]
        if self.transaction_entry_hint.is_some() {
            return Ok(false);
        }
        let mut executed = false;
        let bytecode = module.activated_module().bytecode();
        loop {
            if *fcalls <= 1
                || *steps >= SLOT_STEP_CAP - 1
                || self.process.gates.bits() != 0
                || dreamvm_gc::young_alloc_pressure()
            {
                return Ok(executed);
            }
            let Some(instruction) = bytecode.instruction(*ip) else {
                return Ok(executed);
            };
            let opcode = instruction.opcode();
            match opcode {
                PackedOpcode::Label | PackedOpcode::Line => {
                    if module.activated_module().is_coverage_instrumented()
                        || self.process.debugger_entry_pending()
                    {
                        return Ok(executed);
                    }
                }
                PackedOpcode::MoveXX
                | PackedOpcode::MoveXY
                | PackedOpcode::MoveYX
                | PackedOpcode::MoveYY => {
                    let source = instruction.source();
                    let destination = instruction.destination();
                    let source_is_y = matches!(opcode, PackedOpcode::MoveYX | PackedOpcode::MoveYY);
                    let destination_is_y =
                        matches!(opcode, PackedOpcode::MoveXY | PackedOpcode::MoveYY);
                    let word = if source_is_y {
                        if source >= self.process.y_top {
                            return Ok(executed);
                        }
                        self.process.y_stack[self.process.y_top - 1 - source]
                    } else {
                        let Some(word) = self.process.x_regs.get(source) else {
                            return Ok(executed);
                        };
                        *word
                    };
                    if destination_is_y {
                        if destination >= self.process.y_top {
                            return Ok(executed);
                        }
                        self.process.y_stack[self.process.y_top - 1 - destination] = word;
                    } else {
                        let Some(slot) = self.process.x_regs.get_mut(destination) else {
                            return Ok(executed);
                        };
                        *slot = word;
                    }
                }
                PackedOpcode::ColdIr => return Ok(executed),
            }
            self.process.gates.expire_debugger_x_context();
            *ip += 1;
            *steps += 1;
            #[cfg(feature = "test-observability")]
            {
                dispatch_observation::note_instruction();
                dispatch_observation::note_packed_instruction();
            }
            executed = true;
            self.finish_successful_instruction_postlude_fast(ip, fcalls)?;
        }
    }
}
