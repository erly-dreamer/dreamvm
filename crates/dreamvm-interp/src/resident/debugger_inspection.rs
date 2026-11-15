//! Target-local debugger answer construction under the original heap loan.

use crate::*;
use dreamvm_resources::DebuggerInspection;
use dreamvm_term::{BuiltTerm, TermBuildRootCohort, TermBuilder};

enum Function {
    Beam {
        module: Atom,
        function: Atom,
        arity: u32,
        line: Option<u32>,
    },
    Internal(&'static str),
}

enum Value {
    Root(usize),
    Atom(Atom),
    Arguments(Vec<usize>),
}

enum Slot {
    Value(Value),
    TooLarge(usize),
    Catch(Function),
}

struct Frame {
    function: Function,
    code: usize,
    slots: Vec<Slot>,
}

enum Slots {
    Y {
        base: usize,
        top: usize,
        depth: usize,
    },
    SavedX {
        start: usize,
        live: usize,
    },
    Empty,
}

struct FrameSource {
    function: Function,
    code: usize,
    slots: Slots,
}

enum Answer {
    Atom(&'static str),
    Count(usize),
    Slot(Option<Slot>),
    Frames(Vec<Frame>),
}

fn function_term<'build>(
    function: &Function,
    builder: &mut TermBuilder<'build>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    match function {
        Function::Internal(name) => builder.atom(Atom::known(name)),
        Function::Beam {
            module,
            function,
            arity,
            line,
        } => {
            let module = builder.atom(module.clone())?;
            let function = builder.atom(function.clone())?;
            let arity = builder.small(i64::from(*arity))?;
            let mfa = builder.tuple(&[module, function, arity])?;
            let line = match line {
                Some(line) => builder.small(i64::from(*line))?,
                None => builder.atom(Atom::known("undefined"))?,
            };
            builder.ordered_atom_map(&[(Atom::known("function"), mfa), (Atom::known("line"), line)])
        }
    }
}

fn root_term<'build>(
    ordinal: usize,
    builder: &mut TermBuilder<'build>,
    roots: TermBuildRootCohort<'build>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.existing(
        roots
            .get(ordinal)
            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
    )
}

fn slot_term<'build>(
    slot: &Slot,
    builder: &mut TermBuilder<'build>,
    roots: TermBuildRootCohort<'build>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let (tag, value) = match slot {
        Slot::TooLarge(words) => ("too_large", builder.unsigned_integer(*words as u64)?),
        Slot::Catch(function) => ("catch", function_term(function, builder)?),
        Slot::Value(value) => (
            "value",
            match value {
                Value::Root(ordinal) => root_term(*ordinal, builder, roots)?,
                Value::Atom(atom) => builder.atom(atom.clone())?,
                Value::Arguments(ordinals) => {
                    let mut list = builder.nil()?;
                    for ordinal in ordinals.iter().rev() {
                        let item = root_term(*ordinal, builder, roots)?;
                        list = builder.cons(item, list)?;
                    }
                    list
                }
            },
        ),
    };
    let tag = builder.atom(Atom::known(tag))?;
    builder.tuple(&[tag, value])
}

impl Answer {
    fn plan(self, pins: usize) -> Result<PreparedTermBuildPlan, ResidentStatelessBifFailure> {
        PreparedTermBuildPlan::build(pins, move |builder, roots| {
            let value = match &self {
                Self::Atom(atom) => builder.atom(Atom::known(atom))?,
                Self::Count(count) => builder.unsigned_integer(*count as u64)?,
                Self::Slot(None) => builder.atom(Atom::known("undefined"))?,
                Self::Slot(Some(slot)) => slot_term(slot, builder, roots)?,
                Self::Frames(frames) => {
                    let mut list = builder.nil()?;
                    for (ordinal, frame) in frames.iter().rev().enumerate() {
                        let mut slots = builder.nil()?;
                        for slot in frame.slots.iter().rev() {
                            let slot = slot_term(slot, builder, roots)?;
                            slots = builder.cons(slot, slots)?;
                        }
                        let code = builder.unsigned_integer(frame.code as u64)?;
                        let info = builder.ordered_atom_map(&[
                            (Atom::known("code"), code),
                            (Atom::known("slots"), slots),
                        ])?;
                        let function = function_term(&frame.function, builder)?;
                        let ordinal = builder.unsigned_integer(ordinal as u64)?;
                        let frame = builder.tuple(&[ordinal, function, info])?;
                        list = builder.cons(frame, list)?;
                    }
                    list
                }
            };
            builder.select_result(value)
        })
        .map_err(|_| ResidentStatelessBifFailure::TerminalInstall)
    }
}

fn function_at(
    owner: &ExecutionModuleDispatchBorrow,
    ip: usize,
    returning: bool,
) -> Result<Function, ResidentStatelessBifFailure> {
    let source_ip = if returning {
        ip.checked_sub(1)
            .ok_or(ResidentStatelessBifFailure::Dispatch)?
    } else {
        ip
    };
    let module = owner.module();
    let function = module
        .function_at_ip(source_ip)
        .ok_or(ResidentStatelessBifFailure::Dispatch)?;
    Ok(Function::Beam {
        module: owner.atom(module.name).atom().clone(),
        function: owner.atom(function.name).atom().clone(),
        arity: function.arity,
        line: module
            .line_map
            .location_at_ip_borrowed(source_ip)
            .map(|(_, line)| line),
    })
}

// The retained activated generation owns an immutable instruction buffer.
// This is its actual virtual instruction coordinate, never a fabricated native
// address and never accepted as an input pointer by the runtime.
fn instruction_code(
    owner: &ExecutionModuleDispatchBorrow,
    ip: usize,
) -> Result<usize, ResidentStatelessBifFailure> {
    let instructions = &owner.module().instructions;
    let selected_ip = if ip >= instructions.len() {
        ip.saturating_sub(1)
    } else {
        ip
    };
    instructions
        .get(selected_ip)
        .map(|instruction| core::ptr::from_ref(instruction).addr())
        .ok_or(ResidentStatelessBifFailure::Dispatch)
}

fn pin_slot(
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    word: ProcessWord,
    maximum_words: usize,
    pins: &mut Vec<dreamvm_term::RegionSetPinnedTerm>,
) -> Result<Slot, ResidentStatelessBifFailure> {
    let (words, pin) = scope
        .with_term_ref(word, |value| {
            let words = value
                .flat_copy_words()
                .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?;
            let words = usize::try_from(words)
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            let pin = if words <= maximum_words {
                Some(
                    value
                        .pin()
                        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?,
                )
            } else {
                None
            };
            Ok::<_, ResidentStatelessBifFailure>((words, pin))
        })
        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)??;
    match pin {
        None => Ok(Slot::TooLarge(words)),
        Some(pin) => {
            pins.try_reserve(1)
                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
            let ordinal = pins.len();
            pins.push(pin);
            Ok(Slot::Value(Value::Root(ordinal)))
        }
    }
}

impl ProcessImpl {
    pub(crate) fn debugger_x_count(
        &self,
        process_bifs: &ProcessBifTable,
    ) -> Result<usize, ResidentStatelessBifFailure> {
        if self.direct_tail_return_pending
            || self.terminate_on_resume
            || self.resume_via_sentinel_return
            || self.cold.completed_return.is_some()
            || self
                .cold
                .parked_direct_process_bif_trap
                .as_ref()
                .is_some_and(|h| h.stage == ParkedResidentProcessBifTrapStage::Returned)
        {
            return Ok(1);
        }
        if self.native_local_call.active.is_some()
            && let Some(bank) = self.native_local_call.bank.as_ref()
            && bank.frozen
        {
            // Frozen liveness is a mask, while the debugger names an X
            // prefix. Holes below its highest live index are canonical nil.
            let extent = (u8::BITS - bank.live_x.leading_zeros()) as usize;
            if extent > bank.x.len() {
                return Err(ResidentStatelessBifFailure::Dispatch);
            }
            return Ok(extent);
        }
        if let Some((_, arguments)) = self.inspected_stateless_bif_call()? {
            return Ok(arguments.len());
        }
        if let Some((_, arguments)) = self.inspected_process_bif_prebody(process_bifs)? {
            return Ok(arguments.len());
        }
        if let Some(wrapper) = self.yielding_bif.as_ref()
            && let Some(origin) = wrapper.origin.as_ref()
        {
            return Ok(origin.arguments.len());
        }
        if let Some(holder) = self.gates.resident_stateless_bif().as_ref()
            && (holder.terminal.is_some()
                || holder.once_terminal.is_some()
                || holder.exception.is_some())
        {
            return Ok(holder.arguments.len());
        }
        if let Some(completion) = self.cold.pending_process_bif_completion.as_ref() {
            return Ok(completion.call.argument_count);
        }
        if self.hibernate_park == Some(HibernateParkKind::Mfa) {
            return Ok(3);
        }
        let owner = self
            .dispatch_module
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::Dispatch)?
            .dispatch_borrow();
        if let Some(entry) = &self.gates.admitted_beam_call_entry()
            && entry.ip == self.ip
            && self
                .dispatch_module
                .as_ref()
                .is_some_and(|owner| Arc::ptr_eq(&entry.owner, &owner.record))
        {
            return Ok(entry.arity as usize);
        }
        if let Some(context) = &self.gates.debugger_x_context()
            && context.ip == self.ip
            && self
                .dispatch_module
                .as_ref()
                .is_some_and(|owner| Arc::ptr_eq(&context.owner, &owner.record))
        {
            return Ok(context.live);
        }
        let mut ip = self.ip;
        while let Some(instruction) = owner.module().instructions.get(ip) {
            match instruction {
                Instruction::Label { .. } | Instruction::Line { .. } => ip += 1,
                Instruction::Allocate { live, .. } | Instruction::AllocateHeap { live, .. } => {
                    return Ok(*live as usize);
                }
                Instruction::TestHeap { live, .. }
                | Instruction::GcBif1 { live, .. }
                | Instruction::GcBif2 { live, .. }
                | Instruction::GcBif3 { live, .. }
                | Instruction::DebugLine { live, .. } => return Ok(*live as usize),
                Instruction::Call { arity, .. }
                | Instruction::CallOnly { arity, .. }
                | Instruction::CallExt { arity, .. }
                | Instruction::CallExtOnly { arity, .. } => return Ok(*arity as usize),
                Instruction::CallFun2 { arity, fun_reg }
                | Instruction::CallFun2Last { arity, fun_reg, .. } => {
                    let x_extra = match fun_reg {
                        Register::X(reg) => *reg as usize + 1,
                        Register::Y(_) => 0,
                    };
                    return Ok((*arity as usize).max(x_extra));
                }
                Instruction::Apply { arity } | Instruction::ApplyLast { arity, .. } => {
                    return Ok((*arity as usize) + 2);
                }
                Instruction::CallFun { arity } | Instruction::CallFunLast { arity, .. } => {
                    return Ok((*arity as usize) + 1);
                }
                Instruction::Return => return Ok(1),
                Instruction::LoopRec { .. }
                | Instruction::Wait { .. }
                | Instruction::WaitTimeout { .. } => return Ok(0),
                _ => break,
            }
        }
        if let Some(hint) = self.gc_live_hint {
            return Ok((hint as usize).min(self.x_regs.len()));
        }
        if let Some(function) = owner.module().function_at_ip(self.ip) {
            let entry_ip = owner
                .module()
                .label_offsets
                .get(&function.entry)
                .copied()
                .unwrap_or(0);
            for check_ip in (entry_ip..=self.ip).rev() {
                if let Some(instruction) = owner.module().instructions.get(check_ip) {
                    match instruction {
                        Instruction::Allocate { live, .. }
                        | Instruction::AllocateHeap { live, .. } => {
                            return Ok((*live as usize).min(self.x_regs.len()));
                        }
                        Instruction::TestHeap { live, .. }
                        | Instruction::GcBif1 { live, .. }
                        | Instruction::GcBif2 { live, .. }
                        | Instruction::GcBif3 { live, .. }
                        | Instruction::DebugLine { live, .. } => {
                            return Ok((*live as usize).min(self.x_regs.len()));
                        }
                        _ => {}
                    }
                }
            }
            return Ok((function.arity as usize).min(self.x_regs.len()));
        }
        Err(ResidentStatelessBifFailure::DebuggerContextUnavailable)
    }

    fn debugger_x_slot(
        &self,
        process_bifs: &ProcessBifTable,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        index: usize,
        maximum_words: usize,
        pins: &mut Vec<dreamvm_term::RegionSetPinnedTerm>,
    ) -> Result<Option<Slot>, ResidentStatelessBifFailure> {
        if index >= self.debugger_x_count(process_bifs)? {
            return Ok(None);
        }
        if let Some(holder) = self.cold.completed_return.as_ref() {
            if index == 0 {
                return pin_slot(scope, holder.root, maximum_words, pins).map(Some);
            }
            return Ok(None);
        }
        if self.direct_tail_return_pending
            || self.terminate_on_resume
            || self.resume_via_sentinel_return
            || self
                .cold
                .parked_direct_process_bif_trap
                .as_ref()
                .is_some_and(|h| h.stage == ParkedResidentProcessBifTrapStage::Returned)
        {
            if index == 0 {
                let word = *self
                    .x_regs
                    .first()
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                return pin_slot(scope, word, maximum_words, pins).map(Some);
            }
            return Ok(None);
        }
        if self.native_local_call.active.is_some()
            && let Some(bank) = self.native_local_call.bank.as_ref()
            && bank.frozen
        {
            let word = *bank
                .x
                .get(index)
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            return pin_slot(scope, word, maximum_words, pins).map(Some);
        }
        if let Some((_, arguments)) = self.inspected_stateless_bif_call()? {
            return pin_slot(scope, arguments[index], maximum_words, pins).map(Some);
        }
        if let Some((_, arguments)) = self.inspected_process_bif_prebody(process_bifs)? {
            return pin_slot(scope, arguments[index], maximum_words, pins).map(Some);
        }
        if let Some(wrapper) = self.yielding_bif.as_ref()
            && let Some(origin) = wrapper.origin.as_ref()
        {
            let root_id = *origin
                .arguments
                .get(index)
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            let word = wrapper
                .roots
                .word(root_id)
                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
            return pin_slot(scope, word, maximum_words, pins).map(Some);
        }
        if let Some(holder) = self.gates.resident_stateless_bif().as_ref()
            && (holder.terminal.is_some()
                || holder.once_terminal.is_some()
                || holder.exception.is_some())
        {
            let word = *holder
                .arguments
                .get(index)
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            return pin_slot(scope, word, maximum_words, pins).map(Some);
        }
        if let Some(completion) = self.cold.pending_process_bif_completion.as_ref() {
            let word = match completion.call.materialized_target {
                Some(_) => {
                    let holder = self
                        .gates
                        .resident_stateless_bif()
                        .as_ref()
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                    *holder
                        .arguments
                        .get(index)
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?
                }
                None => *self
                    .x_regs
                    .get(index)
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?,
            };
            return pin_slot(scope, word, maximum_words, pins).map(Some);
        }
        if self.hibernate_park != Some(HibernateParkKind::Mfa) {
            let word = self
                .x_regs
                .get(index)
                .copied()
                .ok_or(ResidentStatelessBifFailure::Dispatch)?;
            return pin_slot(scope, word, maximum_words, pins).map(Some);
        }
        let owner = self
            .dispatch_module
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::Dispatch)?
            .dispatch_borrow();
        let function = owner
            .module()
            .function_at_ip(self.ip)
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        match index {
            0 => Ok(Some(Slot::Value(Value::Atom(
                owner.atom(owner.module().name).atom().clone(),
            )))),
            1 => Ok(Some(Slot::Value(Value::Atom(
                owner.atom(function.name).atom().clone(),
            )))),
            2 => {
                let arguments = self
                    .x_regs
                    .get(..function.arity as usize)
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                let mut words = arguments
                    .len()
                    .checked_mul(2)
                    .ok_or(ResidentStatelessBifFailure::HolderAllocation)?;
                for argument in arguments {
                    let size = scope
                        .with_term_ref(*argument, |value| value.flat_copy_words())
                        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
                        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?;
                    words = words
                        .checked_add(
                            usize::try_from(size)
                                .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?,
                        )
                        .ok_or(ResidentStatelessBifFailure::HolderAllocation)?;
                }
                if words > maximum_words {
                    return Ok(Some(Slot::TooLarge(words)));
                }
                let mut ordinals = Vec::new();
                ordinals
                    .try_reserve_exact(arguments.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                pins.try_reserve(arguments.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                for argument in arguments {
                    let pin = scope
                        .with_term_ref(*argument, |value| value.pin())
                        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?
                        .map_err(|_| ResidentStatelessBifFailure::ForeignOperand)?;
                    ordinals.push(pins.len());
                    pins.push(pin);
                }
                Ok(Some(Slot::Value(Value::Arguments(ordinals))))
            }
            _ => Err(ResidentStatelessBifFailure::Dispatch),
        }
    }

    fn debugger_frame_slots(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        base: usize,
        top: usize,
        depth: usize,
        maximum_words: usize,
        pins: &mut Vec<dreamvm_term::RegionSetPinnedTerm>,
    ) -> Result<Vec<Slot>, ResidentStatelessBifFailure> {
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(
                top.checked_sub(base)
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?,
            )
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        for index in (base..top).rev() {
            let handler = self.catch_stack.iter().zip(&self.module_catch_stack).find(
                |(frame, continuation)| {
                    frame.stack_depth as usize == depth
                        && (frame.y_stack_depth as usize)
                            .checked_sub(usize::from(continuation.y_register) + 1)
                            == Some(index)
                },
            );
            let slot = if let Some((frame, continuation)) = handler {
                let owner = ExecutionModuleDispatchBorrow(continuation.owner.0.clone());
                let handler_ip = resolve_label(owner.module(), Label(frame.label))
                    .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
                Slot::Catch(function_at(&owner, handler_ip, false)?)
            } else {
                pin_slot(
                    scope,
                    *self
                        .y_stack
                        .get(index)
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?,
                    maximum_words,
                    pins,
                )?
            };
            slots.push(slot);
        }
        Ok(slots)
    }

    fn debugger_frame_sources(&self) -> Result<Vec<FrameSource>, ResidentStatelessBifFailure> {
        let mut owner = self
            .dispatch_module
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::Dispatch)?
            .dispatch_borrow();
        let mut ip = self.ip;
        let mut returning = (self.yielding_bif.is_some() && self.ip > 0)
            || self.direct_tail_return_pending
            || self.terminate_on_resume
            || self.resume_via_sentinel_return
            || self.cold.completed_return.is_some()
            || self
                .cold
                .parked_direct_process_bif_trap
                .as_ref()
                .is_some_and(|h| h.stage == ParkedResidentProcessBifTrapStage::Returned);
        let mut top = self.y_top;
        let mut frames = Vec::new();
        frames
            .try_reserve(self.call_stack.len().saturating_mul(2).saturating_add(2))
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        if self.hibernate_park == Some(HibernateParkKind::Mfa) {
            frames.push(FrameSource {
                function: Function::Beam {
                    module: Atom::known("erlang"),
                    function: Atom::known("hibernate"),
                    arity: 3,
                    line: None,
                },
                code: instruction_code(&owner, ip)?,
                slots: Slots::Empty,
            });
        } else {
            let mut terminal_barrier = false;
            for (depth, frame) in self.call_stack.iter().enumerate().rev() {
                let base = frame
                    .debugger_saved_x()
                    .map_or(frame.caller_y_top, |bank| bank.start + bank.live);
                frames.push(FrameSource {
                    function: function_at(&owner, ip, returning)?,
                    code: instruction_code(&owner, ip)?,
                    slots: Slots::Y {
                        base,
                        top,
                        depth: depth + 1,
                    },
                });
                if frame.return_ip == APPLY_FUN_RETURN_SENTINEL {
                    terminal_barrier = true;
                    break;
                }
                if let Some(bank) = frame.debugger_saved_x() {
                    frames.push(FrameSource {
                        function: Function::Internal("<breakpoint>"),
                        code: Dispatcher::op_return as *const () as usize,
                        slots: Slots::SavedX {
                            start: bank.start,
                            live: bank.live,
                        },
                    });
                }
                if let Some(module) = &frame.return_module {
                    owner = module.dispatch_borrow();
                }
                ip = frame.return_ip;
                top = frame.caller_y_top;
                returning = true;
            }
            if !terminal_barrier {
                frames.push(FrameSource {
                    function: function_at(&owner, ip, returning)?,
                    code: instruction_code(&owner, ip)?,
                    slots: Slots::Y {
                        base: 0,
                        top,
                        depth: 0,
                    },
                });
            }
        }
        frames.push(FrameSource {
            function: Function::Internal("<terminate process normally>"),
            code: Dispatcher::return_terminal as *const () as usize,
            slots: Slots::Empty,
        });
        Ok(frames)
    }

    fn debugger_source_slot(
        &self,
        source: &Slots,
        index: usize,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        maximum_words: usize,
        pins: &mut Vec<dreamvm_term::RegionSetPinnedTerm>,
    ) -> Result<Option<Slot>, ResidentStatelessBifFailure> {
        match *source {
            Slots::Empty => Ok(None),
            Slots::SavedX { start, live } => {
                if index >= live {
                    return Ok(None);
                }
                let word = *self
                    .y_stack
                    .get(start + index)
                    .ok_or(ResidentStatelessBifFailure::Dispatch)?;
                pin_slot(scope, word, maximum_words, pins).map(Some)
            }
            Slots::Y { base, top, depth } => {
                if index
                    >= top
                        .checked_sub(base)
                        .ok_or(ResidentStatelessBifFailure::Dispatch)?
                {
                    return Ok(None);
                }
                // Read only the requested slot; another large Y value is not
                // copied merely because a nearby slot was inspected.
                self.debugger_frame_slots(
                    scope,
                    top - index - 1,
                    top - index,
                    depth,
                    maximum_words,
                    pins,
                )
                .map(|mut values| values.pop())
            }
        }
    }

    /// Prepare a debugger answer without releasing the original target loan.
    ///
    /// # Errors
    /// Rejects stale code/slot ownership or refusal to prepare the complete
    /// answer and its exact pins. No query publishes a partial result.
    pub fn prepare_debugger_inspection(
        &self,
        process_bifs: &ProcessBifTable,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        query: DebuggerInspection,
        suspended: bool,
        pins: &mut Vec<dreamvm_term::RegionSetPinnedTerm>,
    ) -> Result<PreparedTermBuildPlan, ResidentStatelessBifFailure> {
        if !suspended {
            return Answer::Atom("running").plan(pins.len());
        }
        let answer = match query {
            DebuggerInspection::XCount => Answer::Count(self.debugger_x_count(process_bifs)?),
            DebuggerInspection::XRegister {
                index,
                maximum_words,
            } => Answer::Slot(self.debugger_x_slot(
                process_bifs,
                scope,
                index,
                maximum_words,
                pins,
            )?),
            DebuggerInspection::StackSlot {
                frame,
                slot,
                maximum_words,
            } => {
                let frames = self.debugger_frame_sources()?;
                let selected = frames
                    .len()
                    .checked_sub(frame + 1)
                    .and_then(|index| frames.get(index));
                Answer::Slot(match selected {
                    None => None,
                    Some(frame) => {
                        self.debugger_source_slot(&frame.slots, slot, scope, maximum_words, pins)?
                    }
                })
            }
            DebuggerInspection::StackFrames { maximum_words } => {
                let sources = self.debugger_frame_sources()?;
                let mut frames = Vec::new();
                frames
                    .try_reserve_exact(sources.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                for source in sources {
                    let count = match source.slots {
                        Slots::Empty => 0,
                        Slots::SavedX { live, .. } => live,
                        Slots::Y { base, top, .. } => top
                            .checked_sub(base)
                            .ok_or(ResidentStatelessBifFailure::Dispatch)?,
                    };
                    let mut slots = Vec::new();
                    slots
                        .try_reserve_exact(count)
                        .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                    for index in 0..count {
                        slots.push(
                            self.debugger_source_slot(
                                &source.slots,
                                index,
                                scope,
                                maximum_words,
                                pins,
                            )?
                            .ok_or(ResidentStatelessBifFailure::Dispatch)?,
                        );
                    }
                    frames.push(Frame {
                        function: source.function,
                        code: source.code,
                        slots,
                    });
                }
                Answer::Frames(frames)
            }
        };
        answer.plan(pins.len())
    }
}
