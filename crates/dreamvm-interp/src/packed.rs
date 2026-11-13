//! Strictly interior operations. Service and error ownership stays canonical.

use crate::*;
use dreamvm_code_server::{PackedOpcode, PackedValueSource};

impl Dispatcher<'_, '_, '_> {
    /// Run compact interior instructions while all original boundaries are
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
        // Only successful, nonmoving local work enters this burst. Heap
        // checks peek at the shared capacity predicate before any request can
        // arm pressure. Coverage and call observers remain live checks.
        if self.process.gates.bits() != 0
            || dreamvm_gc::young_alloc_pressure()
            || self.process.debugger_entry_pending()
        {
            return Ok(false);
        }
        if *fcalls <= 1
            || *steps >= SLOT_STEP_CAP - 1
            || module
                .activated_module()
                .bytecode()
                .instruction(*ip)
                .is_none_or(|instruction| instruction.opcode() == PackedOpcode::ColdIr)
        {
            return Ok(false);
        }
        let context = self.proc_ctx.as_ref().and_then(|ctx| ctx.term_context);
        match context {
            Some(context) => context.with_current_scope(|scope| {
                self.run_turn_in_scope(module, ip, fcalls, steps, Some(scope))
            }),
            None => self.run_turn_in_scope(module, ip, fcalls, steps, None),
        }
    }

    #[inline(never)]
    fn run_turn_in_scope(
        &mut self,
        module: &ExecutionModuleDispatchBorrow,
        ip: &mut usize,
        fcalls: &mut i32,
        steps: &mut u32,
        mut terms: Option<&mut dreamvm_gc::ProcessTermScope<'_>>,
    ) -> Result<bool, DispatchStop> {
        let mut executed = false;
        loop {
            // A writer can arm pressure. Stop before opening another reader
            // or executing the next original source.
            if self.process.gates.bits() != 0
                || dreamvm_gc::young_alloc_pressure()
                || self.process.debugger_entry_pending()
                || *fcalls <= 1
                || *steps >= SLOT_STEP_CAP - 1
            {
                return Ok(executed);
            }
            let building = module
                .activated_module()
                .bytecode()
                .instruction(*ip)
                .is_some_and(|instruction| {
                    matches!(
                        instruction.opcode(),
                        PackedOpcode::PutList | PackedOpcode::PutTuple
                    )
                });
            let advanced = if building {
                false
            } else {
                match terms.as_deref_mut() {
                    Some(scope) => scope.with_term_read_loan(|reader| {
                        self.run_turn_with_read_loan(module, ip, fcalls, steps, Some(reader))
                    })?,
                    None => self.run_turn_with_read_loan(module, ip, fcalls, steps, None)?,
                }
            };
            executed |= advanced;
            // The immutable reader is gone before a possible writer opens.
            // Recheck entry controls when Return exposes another continuation.
            if self.process.gates.bits() != 0
                || dreamvm_gc::young_alloc_pressure()
                || self.process.debugger_entry_pending()
                || *fcalls <= 1
                || *steps >= SLOT_STEP_CAP - 1
            {
                return Ok(executed);
            }
            if !self.run_turn_build_one(module, ip, fcalls, steps, terms.as_deref_mut())? {
                return Ok(executed);
            }
            executed = true;
        }
    }

    #[inline(never)]
    fn run_turn_build_one(
        &mut self,
        module: &ExecutionModuleDispatchBorrow,
        ip: &mut usize,
        fcalls: &mut i32,
        steps: &mut u32,
        terms: Option<&mut dreamvm_gc::ProcessTermScope<'_>>,
    ) -> Result<bool, DispatchStop> {
        let bytecode = module.activated_module().bytecode();
        let Some(instruction) = bytecode.instruction(*ip) else {
            return Ok(false);
        };
        let opcode = instruction.opcode();
        if !matches!(opcode, PackedOpcode::PutList | PackedOpcode::PutTuple) {
            return Ok(false);
        }
        let literal_vm_matches = self.proc_ctx.as_ref().is_some_and(|ctx| {
            module
                .activated_module()
                .belongs_to_vm(ctx.services.identity_domain())
        });
        if !literal_vm_matches || self.process.resident_operand.is_some() {
            return Ok(false);
        }
        let destination = if opcode == PackedOpcode::PutList {
            instruction.cons_destination()
        } else {
            instruction.first_register()
        };
        if !self.packed_destination_exists(destination) {
            return Ok(false);
        }
        let Some(scope) = terms else {
            return Ok(false);
        };
        let built = if opcode == PackedOpcode::PutList {
            let Some(head) = instruction
                .cons_source(false)
                .and_then(|source| self.packed_build_word(bytecode, source))
            else {
                return Ok(false);
            };
            let Some(tail) = instruction
                .cons_source(true)
                .and_then(|source| self.packed_build_word(bytecode, source))
            else {
                return Ok(false);
            };
            scope.with_young_cursor(|cursor| cursor.alloc_cons(head, tail))
        } else {
            let Some(sources) = bytecode.tuple_operands(instruction.target()) else {
                return Ok(false);
            };
            let mut words = smallvec::SmallVec::<[ProcessWord; 8]>::new();
            if words.try_reserve(sources.len()).is_err() {
                return Ok(false);
            }
            for &source in sources {
                let Some(word) = self.packed_build_word(bytecode, source) else {
                    return Ok(false);
                };
                words.push(word);
            }
            scope.with_young_cursor(|cursor| cursor.alloc_tuple_from_slice(&words))
        };
        let Ok(Some(word)) = built else {
            return Ok(false);
        };
        self.publish_packed_register(destination, word);

        *ip += 1;
        *steps += 1;
        #[cfg(feature = "test-observability")]
        {
            dispatch_observation::note_instruction();
            dispatch_observation::note_packed_instruction();
        }
        self.finish_successful_instruction_postlude_fast(ip, fcalls)?;
        Ok(true)
    }

    #[inline(never)]
    fn run_turn_with_read_loan(
        &mut self,
        module: &ExecutionModuleDispatchBorrow,
        ip: &mut usize,
        fcalls: &mut i32,
        steps: &mut u32,
        terms: Option<&dreamvm_term::RegionSetTermReadLoan<'_>>,
    ) -> Result<bool, DispatchStop> {
        let small_arithmetic_ready = self.selected_small_arithmetic_ready();
        let debugger_entry_pending = self.process.debugger_entry_pending();
        let literal_vm_matches = self.proc_ctx.as_ref().is_some_and(|ctx| {
            module
                .activated_module()
                .belongs_to_vm(ctx.services.identity_domain())
        });
        let plain_local_entries = !Self::module_may_intercept(module.module_name().as_str())
            && !matches!(module.module_name().as_str(), "code" | "erts_internal")
            && !self
                .bif_table
                .has_local_native_module(module.module_name().as_str());
        let mut executed = false;
        // Unlike context construction, a successful non-scalar owner read
        // establishes this burst's actual domain/geometry admission.
        let mut immediate_domain_qualified = false;
        let bytecode = module.activated_module().bytecode();
        loop {
            if *fcalls <= 1 || *steps >= SLOT_STEP_CAP - 1 {
                return Ok(executed);
            }
            let Some(instruction) = bytecode.instruction(*ip) else {
                return Ok(executed);
            };
            let opcode = instruction.opcode();
            let mut next_ip = *ip + 1;
            let mut check_pressure = false;
            let mut stop_burst = false;
            match opcode {
                PackedOpcode::Label | PackedOpcode::Line => {
                    if module.activated_module().is_coverage_instrumented()
                        || debugger_entry_pending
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
                PackedOpcode::MoveImmX | PackedOpcode::MoveImmY => {
                    if !literal_vm_matches
                        || terms.is_none()
                        || self.process.resident_operand.is_some()
                    {
                        return Ok(executed);
                    }
                    let destination = if opcode == PackedOpcode::MoveImmX {
                        Register::X(instruction.destination() as u16)
                    } else {
                        Register::Y(instruction.destination() as u16)
                    };
                    if !self.packed_destination_exists(destination) {
                        return Ok(executed);
                    }
                    let Some(word) = bytecode.immediate(instruction.source()) else {
                        return Ok(executed);
                    };
                    self.publish_packed_register(destination, word);
                }
                PackedOpcode::GetList | PackedOpcode::GetHd | PackedOpcode::GetTl => {
                    let first = instruction.second_register();
                    let second = instruction.third_register();
                    if !self.packed_destination_exists(first)
                        || (opcode == PackedOpcode::GetList
                            && !self.packed_destination_exists(second))
                    {
                        return Ok(executed);
                    }
                    let Some(mut source) = self.packed_register_word(instruction.first_register())
                    else {
                        return Ok(executed);
                    };
                    let Some(terms) = terms else {
                        return Ok(executed);
                    };
                    let mut head = self.process.nil_word;
                    if terms.project_list_cell_into(&mut source, &mut head)
                        != Ok(dreamvm_term::RegionSetResidentListCell::Cons)
                    {
                        return Ok(executed);
                    }
                    match opcode {
                        PackedOpcode::GetHd => self.publish_packed_register(first, head),
                        PackedOpcode::GetTl => self.publish_packed_register(first, source),
                        _ => {
                            // Canonical head-then-tail order also covers aliasing.
                            self.publish_packed_register(first, head);
                            self.publish_packed_register(second, source);
                        }
                    }
                }
                PackedOpcode::GetTupleElement => {
                    let destination = instruction.second_register();
                    if !self.packed_destination_exists(destination) {
                        return Ok(executed);
                    }
                    let Some(source) = self.packed_register_word(instruction.first_register())
                    else {
                        return Ok(executed);
                    };
                    let Some(terms) = terms else {
                        return Ok(executed);
                    };
                    let mut output = self.process.nil_word;
                    if terms.project_tuple_element_into(source, instruction.third(), &mut output)
                        != Ok(true)
                    {
                        // Empty tuple and malformed inputs retain the exact
                        // canonical error distinction and before-write state.
                        return Ok(executed);
                    }
                    self.publish_packed_register(destination, output);
                }
                PackedOpcode::IsInteger
                | PackedOpcode::IsNil
                | PackedOpcode::IsAtom
                | PackedOpcode::IsTuple
                | PackedOpcode::IsNonemptyList
                | PackedOpcode::IsList
                | PackedOpcode::IsMap
                | PackedOpcode::IsBinary => {
                    let Some(word) = self.packed_register_word(instruction.first_register()) else {
                        return Ok(executed);
                    };
                    let Some(terms) = terms else {
                        return Ok(executed);
                    };
                    let Some(class) =
                        Self::packed_class(word, terms, &mut immediate_domain_qualified)
                    else {
                        return Ok(executed);
                    };
                    let passed = match opcode {
                        PackedOpcode::IsInteger => matches!(class, LexicalTermClass::Integer),
                        PackedOpcode::IsNil => matches!(class, LexicalTermClass::Nil),
                        PackedOpcode::IsAtom => matches!(class, LexicalTermClass::Atom),
                        PackedOpcode::IsTuple => matches!(class, LexicalTermClass::Tuple { .. }),
                        PackedOpcode::IsNonemptyList => matches!(class, LexicalTermClass::ListCell),
                        PackedOpcode::IsList => {
                            matches!(class, LexicalTermClass::Nil | LexicalTermClass::ListCell)
                        }
                        PackedOpcode::IsMap => matches!(class, LexicalTermClass::Map { .. }),
                        _ => {
                            matches!(class, LexicalTermClass::Binary { bit_len } if bit_len.is_multiple_of(8))
                        }
                    };
                    if !passed {
                        next_ip = instruction.target();
                    }
                }
                PackedOpcode::IsEqExact
                | PackedOpcode::IsNeExact
                | PackedOpcode::IsEqExactImm
                | PackedOpcode::IsNeExactImm => {
                    let Some(terms) = terms else {
                        return Ok(executed);
                    };
                    let Some(left) = self.packed_register_word(instruction.first_register()) else {
                        return Ok(executed);
                    };
                    let constant = matches!(
                        opcode,
                        PackedOpcode::IsEqExactImm | PackedOpcode::IsNeExactImm
                    );
                    let right = if constant {
                        if !literal_vm_matches {
                            return Ok(executed);
                        }
                        bytecode.immediate(instruction.destination())
                    } else {
                        self.packed_register_word(instruction.second_register())
                    };
                    let Some(right) = right else {
                        return Ok(executed);
                    };
                    if !Self::packed_exact_immediate(
                        left,
                        constant && left == right,
                        terms,
                        &mut immediate_domain_qualified,
                    ) || (!constant
                        && !Self::packed_exact_immediate(
                            right,
                            false,
                            terms,
                            &mut immediate_domain_qualified,
                        ))
                    {
                        // Compound and malformed operands retain the original
                        // root qualification and exact-equality continuation.
                        return Ok(executed);
                    }
                    let equal =
                        matches!(opcode, PackedOpcode::IsEqExact | PackedOpcode::IsEqExactImm);
                    if (left == right) != equal {
                        next_ip = instruction.third();
                    }
                }
                PackedOpcode::Swap => {
                    let left = instruction.first_register();
                    let right = instruction.second_register();
                    if !self.packed_destination_exists(left)
                        || !self.packed_destination_exists(right)
                    {
                        return Ok(executed);
                    }
                    let (Some(left_word), Some(right_word)) = (
                        self.packed_register_word(left),
                        self.packed_register_word(right),
                    ) else {
                        return Ok(executed);
                    };
                    self.publish_packed_register(left, right_word);
                    self.publish_packed_register(right, left_word);
                }
                PackedOpcode::IsTaggedTuple => {
                    if !literal_vm_matches {
                        return Ok(executed);
                    }
                    let (Some((arity, tag, fail)), Some(word), Some(scope)) = (
                        bytecode.tagged_tuple_guard(instruction.target()),
                        self.packed_register_word(instruction.first_register()),
                        terms,
                    ) else {
                        return Ok(executed);
                    };
                    let Ok(Ok(passed)) = scope.with_term_ref(word, |term| {
                        term.is_tagged_tuple(arity as usize, module.atom(tag))
                    }) else {
                        return Ok(executed);
                    };
                    if !passed {
                        next_ip = fail as usize;
                    }
                }
                PackedOpcode::PutList | PackedOpcode::PutTuple => return Ok(executed),
                PackedOpcode::SelectVal | PackedOpcode::SelectTupleArity => {
                    let Some(terms) = terms else {
                        return Ok(executed);
                    };
                    let Some(word) = self.packed_register_word(instruction.first_register()) else {
                        return Ok(executed);
                    };
                    let key = if opcode == PackedOpcode::SelectVal {
                        if self.process.resident_select_val.is_some() {
                            return Ok(executed);
                        }
                        if !literal_vm_matches
                            || !Self::packed_qualified_immediate(
                                word,
                                terms,
                                &mut immediate_domain_qualified,
                            )
                        {
                            return Ok(executed);
                        }
                        dreamvm_term::execution_word_proof().execution_bits(word)
                    } else {
                        let Some(class) =
                            Self::packed_class(word, terms, &mut immediate_domain_qualified)
                        else {
                            return Ok(executed);
                        };
                        match class {
                            LexicalTermClass::Tuple { arity } => u64::from(arity as u32),
                            _ => u64::MAX,
                        }
                    };
                    let Some(target) = bytecode.select_target(instruction.target(), key) else {
                        return Ok(executed);
                    };
                    next_ip = target;
                }
                PackedOpcode::TestArity => {
                    let Some(terms) = terms else {
                        return Ok(executed);
                    };
                    let Some(word) = self.packed_register_word(instruction.first_register()) else {
                        return Ok(executed);
                    };
                    let Some(class) =
                        Self::packed_class(word, terms, &mut immediate_domain_qualified)
                    else {
                        return Ok(executed);
                    };
                    if !matches!(class, LexicalTermClass::Tuple { arity } if arity == instruction.destination())
                    {
                        next_ip = instruction.third();
                    }
                }
                PackedOpcode::IsBoolean => {
                    let Some(terms) = terms else {
                        return Ok(executed);
                    };
                    let Some(word) = self.packed_register_word(instruction.first_register()) else {
                        return Ok(executed);
                    };
                    if !Self::packed_qualified_immediate(
                        word,
                        terms,
                        &mut immediate_domain_qualified,
                    ) {
                        return Ok(executed);
                    }
                    let passed = match dreamvm_term::execution_word_proof().classify_public(word) {
                        Ok(dreamvm_term::DecodedExecutionWord::Atom(index)) => {
                            let Some(atom) = dreamvm_term::atom_registry::resolve(index) else {
                                return Ok(executed);
                            };
                            matches!(atom.atom_index().atom().as_str(), "true" | "false")
                        }
                        _ => false,
                    };
                    if !passed {
                        next_ip = instruction.target();
                    }
                }
                PackedOpcode::Trim => self.process.trim_frame(instruction.source()),
                PackedOpcode::InitYregs => {
                    let Some(registers) =
                        bytecode.init_y_regs(instruction.target(), instruction.source())
                    else {
                        return Ok(executed);
                    };
                    for &index in registers {
                        let index = usize::from(index);
                        if index < self.process.y_top {
                            self.process.y_stack[self.process.y_top - 1 - index] =
                                self.process.nil_word;
                        }
                    }
                }
                PackedOpcode::Call | PackedOpcode::CallOnly => {
                    let arity = instruction.source() as u32;
                    let target = instruction.target();
                    if !plain_local_entries
                        || !self.packed_local_call_is_plain(module, target, arity)
                    {
                        return Ok(executed);
                    }
                    if opcode == PackedOpcode::Call {
                        self.process.push_return_frame(ReturnFrame {
                            return_ip: next_ip,
                            return_module: None,
                            caller_y_top: self.process.y_top,
                            caller_stack_words: self.process.stack_words,
                            retained_y_ceiling: 0,
                            return_attachment: None,
                            native_caller: None,
                            #[cfg(feature = "scoped-transaction-jit")]
                            transaction_caller: false,
                        });
                    } else {
                        for word in self.process.x_regs.iter_mut().skip(arity as usize) {
                            *word = self.process.nil_word;
                        }
                    }
                    self.process
                        .record_saved_otp_argument_register_count(arity as usize);
                    *fcalls -= 1;
                    next_ip = target;
                }
                PackedOpcode::Return => {
                    let Some(frame) = self.process.call_stack.last() else {
                        return Ok(executed);
                    };
                    if frame.return_module.is_some()
                        || frame.return_attachment.is_some()
                        || frame.native_caller.is_some()
                        || matches!(
                            frame.return_ip,
                            APPLY_FUN_RETURN_SENTINEL | TAIL_TRACE_RETURN_SENTINEL
                        )
                        || self.process.native_local_call.pending_external.is_some()
                        || self.process.native_local_call.active.is_some()
                        || tracing::enabled!(target: "dreamvm_interp::return", tracing::Level::TRACE)
                    {
                        return Ok(executed);
                    }
                    #[cfg(feature = "scoped-transaction-jit")]
                    if frame.transaction_caller {
                        return Ok(executed);
                    }
                    let frame = self
                        .process
                        .pop_return_frame()
                        .expect("qualified ordinary return");
                    next_ip = frame.return_ip;
                    self.process.y_top = frame.caller_y_top;
                    self.process.restore_stack_words(frame.caller_stack_words);
                    self.process.scrub_unrestorable_y_tail();
                    *fcalls -= 1;
                    // Do not carry the burst's marker admission past a newly
                    // exposed pending debugger continuation.
                    stop_burst = self.process.debugger_entry_pending();
                    check_pressure = true;
                }
                PackedOpcode::Allocate | PackedOpcode::AllocateHeap | PackedOpcode::TestHeap => {
                    let (stack, heap, live) = match opcode {
                        PackedOpcode::Allocate => {
                            (instruction.source(), 0, instruction.destination())
                        }
                        PackedOpcode::AllocateHeap => (
                            instruction.source(),
                            instruction.destination(),
                            instruction.third(),
                        ),
                        _ => (0, instruction.source(), instruction.destination()),
                    };
                    let need = if opcode == PackedOpcode::TestHeap {
                        heap
                    } else {
                        stack.saturating_add(heap).saturating_add(1)
                    };
                    if !dreamvm_gc::snapshot_young_capacity(0)
                        .is_some_and(|capacity| capacity.request_fits(need))
                    {
                        return Ok(executed);
                    }
                    // The original request would succeed without changing state.
                    // A miss above leaves live-root capture and GC service to IR.
                    self.process.record_gc_live(live as u32);
                    if opcode != PackedOpcode::TestHeap {
                        self.process.open_y_frame(stack);
                    }
                    check_pressure = true;
                }
                PackedOpcode::Jump => next_ip = instruction.target(),
                PackedOpcode::Deallocate => {
                    self.process
                        .deallocate_frame(instruction.source(), instruction.source_atomic());
                }
                PackedOpcode::Arithmetic2 | PackedOpcode::GcArithmetic2 => {
                    let destination = instruction.arithmetic_destination();
                    if !self.packed_destination_exists(destination) || !small_arithmetic_ready {
                        return Ok(executed);
                    }
                    let Some(operator) = self
                        .bif_table
                        .selected_small_arithmetic_operator(instruction.arithmetic_bif())
                    else {
                        return Ok(executed);
                    };
                    let operand = |right| {
                        if let Some(value) = instruction.arithmetic_literal(right) {
                            return Some(value);
                        }
                        let word =
                            self.packed_register_word(instruction.arithmetic_register(right))?;
                        match dreamvm_term::execution_word_proof()
                            .classify_public(word)
                            .ok()?
                        {
                            dreamvm_term::DecodedExecutionWord::Small(value) => Some(value),
                            _ => None,
                        }
                    };
                    let (Some(left), Some(right)) = (operand(false), operand(true)) else {
                        return Ok(executed);
                    };
                    let Some(value) = evaluate_selected_small_arithmetic(operator, left, right)
                    else {
                        return Ok(executed);
                    };
                    if terms.is_none() {
                        return Ok(executed);
                    }
                    let Ok(word) = dreamvm_term::execution_word_proof().small(value) else {
                        return Ok(executed);
                    };
                    if opcode == PackedOpcode::GcArithmetic2 {
                        self.process.record_gc_live(instruction.arithmetic_live());
                    }
                    self.publish_packed_register(destination, word);
                }
                PackedOpcode::ColdIr => return Ok(executed),
            }
            *ip = next_ip;
            *steps += 1;
            #[cfg(feature = "test-observability")]
            {
                dispatch_observation::note_instruction();
                dispatch_observation::note_packed_instruction();
            }
            if !executed {
                // Slot-entry requests settle after the first actual operation.
                // Admitted handlers invoke no resident request setter or user
                // callback; heap/stack pressure is checked separately below.
                executed = true;
                self.finish_successful_instruction_postlude_fast(ip, fcalls)?;
            }
            if stop_burst || (check_pressure && dreamvm_gc::young_alloc_pressure()) {
                return Ok(true);
            }
        }
    }
}

impl Dispatcher<'_, '_, '_> {
    #[inline]
    fn packed_local_call_is_plain(
        &self,
        module: &ExecutionModuleDispatchBorrow,
        target: usize,
        arity: u32,
    ) -> bool {
        #[cfg(feature = "scoped-transaction-jit")]
        {
            let _ = (module, target, arity);
            return false;
        }
        #[cfg(not(feature = "scoped-transaction-jit"))]
        {
            if self.process.save_calls_depth.is_some()
                || self.process.gates.saved_call_refresh_pending()
                || self.process.native_local_call.pending_external.is_some()
                || self.process.native_local_call.active.is_some()
                || self.process.has_retained_native_callers()
                || dreamvm_bif_erlang::breakpoint::any_breakpoint_active()
                || dreamvm_bif_erlang::debugger::attached()
                || !self.selected_call_trace_is_idle()
            {
                return false;
            }
            let ExecutionModuleOwnerKind::Callable(callable) = module.0.kind() else {
                return true;
            };
            self.proc_ctx
                .as_ref()
                .and_then(|ctx| ctx.native_local_entry_probe)
                .is_none_or(|probe| probe.nomination_is_terminal(callable, target, arity))
        }
    }

    #[inline]
    fn packed_class(
        word: ProcessWord,
        terms: &dreamvm_term::RegionSetTermReadLoan<'_>,
        domain_qualified: &mut bool,
    ) -> Option<LexicalTermClass> {
        use dreamvm_term::DecodedExecutionWord as Word;
        let decoded = dreamvm_term::execution_word_proof()
            .classify_public(word)
            .ok()?;
        match decoded {
            Word::Small(_) => return Some(LexicalTermClass::Integer),
            Word::Nil => return Some(LexicalTermClass::Nil),
            Word::Atom(index) if *domain_qualified => {
                debug_assert!(dreamvm_term::atom_registry::resolve(index).is_some());
                return Some(LexicalTermClass::Atom);
            }
            Word::EmptyTuple if *domain_qualified => {
                return Some(LexicalTermClass::Tuple { arity: 0 });
            }
            Word::LocalPid { .. } if *domain_qualified => return Some(LexicalTermClass::Pid),
            _ => {}
        }
        let class = terms.owner_lexical_class(word).ok()?.ok()?;
        if matches!(
            decoded,
            Word::Atom(_) | Word::EmptyTuple | Word::LocalPid { .. }
        ) {
            *domain_qualified = true;
        }
        Some(class)
    }

    #[inline]
    fn packed_exact_immediate(
        word: ProcessWord,
        known_atom: bool,
        terms: &dreamvm_term::RegionSetTermReadLoan<'_>,
        domain_qualified: &mut bool,
    ) -> bool {
        use dreamvm_term::DecodedExecutionWord as Word;
        match dreamvm_term::execution_word_proof().classify_public(word) {
            Ok(Word::Small(_) | Word::Nil) => true,
            Ok(Word::Atom(index)) => {
                // Exact probes reject unknown atom indices even in release.
                // Resolving the immortal entry does not clone the Atom.
                (known_atom || dreamvm_term::atom_registry::resolve(index).is_some())
                    && Self::packed_class(word, terms, domain_qualified).is_some()
            }
            Ok(Word::EmptyTuple | Word::LocalPid { .. }) => {
                Self::packed_class(word, terms, domain_qualified).is_some()
            }
            _ => false,
        }
    }

    #[inline]
    fn packed_qualified_immediate(
        word: ProcessWord,
        terms: &dreamvm_term::RegionSetTermReadLoan<'_>,
        domain_qualified: &mut bool,
    ) -> bool {
        if !Self::packed_exact_immediate(word, false, terms, domain_qualified) {
            return false;
        }
        if !*domain_qualified {
            // These opcodes originally qualify even Small/Nil through a full
            // lexical read, unlike the scalar exact-comparison shortcut.
            if !terms
                .with_term_ref(word, |term| term.class())
                .is_ok_and(|class| class.is_ok())
            {
                return false;
            }
            *domain_qualified = true;
        }
        true
    }

    #[inline]
    fn packed_build_word(
        &self,
        bytecode: &dreamvm_code_server::ActivatedBytecode,
        source: PackedValueSource,
    ) -> Option<ProcessWord> {
        match source {
            PackedValueSource::X(index) => self.packed_register_word(Register::X(index)),
            PackedValueSource::Y(index) => self.packed_register_word(Register::Y(index)),
            PackedValueSource::Immediate(index) => bytecode.immediate(usize::from(index)),
        }
    }

    #[inline]
    fn packed_register_word(&self, register: Register) -> Option<ProcessWord> {
        match register {
            Register::X(index) => {
                let index = usize::from(index);
                self.process
                    .x_regs
                    .get(index)
                    .copied()
                    .or_else(|| (index < X_REG_COUNT).then_some(self.process.nil_word))
            }
            Register::Y(index) => {
                let index = usize::from(index);
                (index < self.process.y_top)
                    .then(|| self.process.y_stack[self.process.y_top - 1 - index])
            }
        }
    }

    #[inline]
    fn packed_destination_exists(&self, register: Register) -> bool {
        match register {
            Register::X(index) => usize::from(index) < self.process.x_regs.len(),
            Register::Y(index) => usize::from(index) < self.process.y_top,
        }
    }

    #[inline]
    fn publish_packed_register(&mut self, register: Register, word: ProcessWord) {
        match register {
            Register::X(index) => self.process.x_regs[usize::from(index)] = word,
            Register::Y(index) => {
                self.process.y_stack[self.process.y_top - 1 - usize::from(index)] = word
            }
        }
    }
}
