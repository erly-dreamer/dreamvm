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
        // The supported burst performs no heap mutation, reservation or user
        // callback. Such operations must restore pressure/action checks when
        // admitted here. Coverage remains live atomic state at every marker.
        if self.process.gates.bits() != 0 || dreamvm_gc::young_alloc_pressure() {
            return Ok(false);
        }
        let terms = self.proc_ctx.as_ref().and_then(|ctx| ctx.term_context);
        let small_arithmetic_ready = self.selected_small_arithmetic_ready();
        let debugger_entry_pending = self.process.debugger_entry_pending();
        let literal_vm_matches = self.proc_ctx.as_ref().is_some_and(|ctx| {
            module
                .activated_module()
                .belongs_to_vm(ctx.services.identity_domain())
        });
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
                    let Some(terms) = terms else {
                        return Ok(executed);
                    };
                    let Ok(word) = terms.small_word(value) else {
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
                // The remaining nonallocating operations cannot arm new ones.
                executed = true;
                self.finish_successful_instruction_postlude_fast(ip, fcalls)?;
            }
        }
    }
}

impl Dispatcher<'_, '_, '_> {
    #[inline]
    fn packed_class(
        word: ProcessWord,
        terms: &dreamvm_process::ProcessTermContext<'_>,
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
        terms: &dreamvm_process::ProcessTermContext<'_>,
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
