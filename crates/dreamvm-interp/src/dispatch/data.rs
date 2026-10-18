//! Data-movement, list, tuple and frame opcode handlers on the dispatcher.

use crate::*;

#[allow(clippy::result_large_err)]
impl<'a, 'ctx, P: SchedulingPolicy> Dispatcher<'a, 'ctx, P> {
    /// Publish a literal immediate through this run slice's exact term lender.
    /// A retained cohort always remains the original same-IP authority.
    #[inline(always)]
    fn try_publish_move_literal_immediate(
        &mut self,
        src: &Operand,
        dst: Register,
        resume_ip: usize,
    ) -> Result<bool, InterpError> {
        if self.process.resident_operand.is_some() {
            return Ok(false);
        }
        let Operand::Literal(value) = src else {
            return Ok(false);
        };
        let Some(context) = self.proc_ctx.as_deref() else {
            return Ok(false);
        };
        let Some(terms) = context.term_context else {
            return Ok(false);
        };
        let module = self.cur_module.activated_module();
        if !module.belongs_to_vm(context.services.identity_domain()) {
            return Ok(false);
        }
        let word = match value.as_ref() {
            ModuleValue::Small(value) => terms.small_word(*value).ok(),
            ModuleValue::Atom(locus) => module
                .atom(*locus)
                .and_then(|atom| terms.atom_word(atom).ok()),
            // Nil was minted by the original process scope at admission and is
            // already the canonical register-initialization immediate.
            ModuleValue::Nil => Some(self.process.nil_word),
            // A compound literal this process already copied is reused where
            // it stands: a pure read of the process's own origin metadata, with
            // no holder and no slot exit. A literal not copied yet, or whose
            // copy a collection moved, declines and takes the installing path.
            ModuleValue::Image(_) => module
                .operand(value.as_ref())
                .ok()
                .and_then(|operand| terms.reused_module_literal_word(&operand.into_selection())),
        };
        let Some(word) = word else {
            // Preserve the existing typed qualification and range failures.
            return Ok(false);
        };
        self.process.reserve_operand_destination(dst)?;
        resume_ip
            .checked_add(1)
            .ok_or(OperandMaterializationFailure::DestinationReservation)?;
        // Reservation precedes this sole write. No source owner, cohort, or
        // retirement receipt is withdrawn for an immediate literal.
        self.process.write_process_word(dst, word)?;
        Ok(true)
    }

    /// `move` straight-line handler, residency-local variant: advance `*ip`
    /// without touching `self.process.ip`.
    #[inline(always)]
    pub(crate) fn op_move_local(
        &mut self,
        src: &Operand,
        dst: &Register,
        module: &ExecutionModuleDispatchBorrow,
        ip: &mut usize,
    ) -> Result<(), DispatchStop> {
        match self.try_publish_move_literal_immediate(src, *dst, *ip) {
            Ok(true) => {
                *ip += 1;
                return Ok(());
            }
            Ok(false) => {}
            Err(error) => {
                self.process.ip = *ip;
                return Err(DispatchStop::Error(error));
            }
        }
        {
            let prepared = match self.process.prepare_operand(src, *dst, module, *ip) {
                Ok(prepared) => prepared,
                Err(error) => {
                    self.process.ip = *ip;
                    return Err(DispatchStop::Error(error));
                }
            };
            self.process
                .publish_prepared_operand(prepared, *dst)
                .map_err(DispatchStop::Error)?;
        }

        *ip += 1;
        Ok(())
    }

    /// `allocate` straight-line handler, residency-local variant. Body identical
    /// to [`Self::op_allocate`] except the advance writes the loop-local `*ip`.
    #[inline(always)]
    pub(crate) fn op_allocate_local(
        &mut self,
        stack_need: &u16,
        live: &u16,
        ip: &mut usize,
    ) -> Result<(), DispatchStop> {
        self.process.record_gc_live(*live as u32);
        let need = *stack_need as usize;
        if !dreamvm_gc::request_young_capacity(need.saturating_add(1)) && self.preemptible {
            return Err(DispatchStop::Step(DispatchStep::Yield { resume_ip: *ip }));
        }
        self.process.open_y_frame(need);
        *ip += 1;
        Ok(())
    }

    /// `allocate_heap` straight-line handler. The reservation check runs before
    /// the frame becomes visible. In a preemptible scheduler slot, a shortfall
    /// yields at this instruction so collection can grow the heap before the
    /// instruction is retried and opens its frame. A synchronous nested
    /// callback cannot yield; it leaves pressure armed for its outer slot.
    #[inline(always)]
    pub(crate) fn op_allocate_heap_local(
        &mut self,
        stack_need: &u16,
        heap_need: &u32,
        live: &u16,
        ip: &mut usize,
    ) -> Result<(), DispatchStop> {
        let need = (*heap_need as usize)
            .saturating_add(*stack_need as usize)
            .saturating_add(1);
        if !dreamvm_gc::request_young_capacity(need) && self.preemptible {
            self.process.record_gc_live(*live as u32);
            return Err(DispatchStop::Step(DispatchStep::Yield { resume_ip: *ip }));
        }
        self.process.record_gc_live(*live as u32);
        self.process.open_y_frame(*stack_need as usize);
        *ip += 1;
        Ok(())
    }

    /// `deallocate` straight-line handler, residency-local variant. Body identical
    /// to [`Self::op_deallocate`] except the advance writes the loop-local `*ip`.
    #[inline(always)]
    pub(crate) fn op_deallocate_local(
        &mut self,
        n: &u16,
        module: &DreamModule,
        ip: &mut usize,
    ) -> Result<(), DispatchStop> {
        let source_atomic = module.is_source_atomic_tail_call_deallocation(*ip);
        let complete_tail = source_atomic && self.process.y_stack.len() == self.process.y_top;
        if source_atomic {
            self.process.retire_atomic_tail_y_slots(*n as usize);
        }
        self.process.y_top = self.process.y_top.saturating_sub(*n as usize);

        if !complete_tail {
            self.process.scrub_unrestorable_y_tail();
        }
        self.process
            .shrink_stack_words((*n as usize).saturating_add(1));
        *ip += 1;
        Ok(())
    }

    /// `test_heap` straight-line handler, residency-local variant. Body identical
    /// to [`Self::op_test_heap`] except the advance writes the loop-local `*ip`.
    #[inline(always)]
    pub(crate) fn op_test_heap_local(
        &mut self,
        heap_need: &u32,
        live: &u32,
        ip: &mut usize,
    ) -> Result<(), DispatchStop> {
        self.process.record_gc_live(*live);
        if !dreamvm_gc::request_young_capacity(*heap_need as usize) && self.preemptible {
            return Err(DispatchStop::Step(DispatchStep::Yield { resume_ip: *ip }));
        }
        *ip += 1;
        Ok(())
    }

    /// move {src, dst}
    /// Opcode helper for [`Instruction::Move`].
    pub(crate) fn op_move(
        &mut self,
        src: &Operand,
        dst: &Register,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        if self.try_publish_move_literal_immediate(src, *dst, self.process.ip)? {
            self.process.ip += 1;
            return Ok(DispatchStep::Continue);
        }
        {
            let resume_ip = self.process.ip;
            let prepared = self.process.prepare_operand(src, *dst, module, resume_ip)?;
            self.process.publish_prepared_operand(prepared, *dst)?;
        }

        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// allocate {stack_need, live}
    /// Opcode helper for [`Instruction::Allocate`].
    pub(crate) fn op_allocate(
        &mut self,
        stack_need: &u16,
        live: &u16,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        // Record the `live` operand so the scheduler's slot-boundary GC scans
        // only `x_regs[0..live]` instead of the full 1024 slots. Matches OTP's
        // `LIVE_REGS`-narrowed root scan in `erl_gc.c`.
        self.process.record_gc_live(*live as u32);
        let need = *stack_need as usize;
        if !dreamvm_gc::request_young_capacity(need.saturating_add(1)) && self.preemptible {
            return Ok(DispatchStep::Yield {
                resume_ip: self.process.ip,
            });
        }
        self.process.open_y_frame(need);
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// `allocate_heap {stack_need, heap_need, live}`.
    ///
    /// In a preemptible scheduler slot, a reservation that does not fit yields
    /// at the unchanged instruction with the frame still closed. The scheduler
    /// collects and grows the young heap, then retries this instruction before
    /// construction continues. This is OTP's `$GC_TEST`-before-`E -= needed`
    /// ordering. A non-preemptible direct invocation cannot yield; it leaves
    /// pressure armed for its outer slot.
    pub(crate) fn op_allocate_heap(
        &mut self,
        stack_need: &u16,
        heap_need: &u32,
        live: &u16,
        _module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let need = (*heap_need as usize)
            .saturating_add(*stack_need as usize)
            .saturating_add(1);
        if !dreamvm_gc::request_young_capacity(need) && self.preemptible {
            self.process.record_gc_live(*live as u32);
            return Ok(DispatchStep::Yield {
                resume_ip: self.process.ip,
            });
        }
        self.process.record_gc_live(*live as u32);
        self.process.open_y_frame(*stack_need as usize);
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// deallocate {n}
    /// Opcode helper for [`Instruction::Deallocate`].
    pub(crate) fn op_deallocate(
        &mut self,
        n: &u16,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        // A source-atomic tail call has no intermediate BEAM continuation:
        // its removed frame is dead before the tail target runs. Retire only
        // that provenance-proven range. A standalone Deallocate keeps its
        // latent storage because an outer catch may restore the old watermark.
        let source_atomic = module.is_source_atomic_tail_call_deallocation(self.process.ip);
        let complete_tail = source_atomic && self.process.y_stack.len() == self.process.y_top;
        if source_atomic {
            self.process.retire_atomic_tail_y_slots(*n as usize);
        }
        self.process.y_top = self.process.y_top.saturating_sub(*n as usize);

        if !complete_tail {
            self.process.scrub_unrestorable_y_tail();
        }
        self.process
            .shrink_stack_words((*n as usize).saturating_add(1));
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// select_val {src, fail, cases}
    /// Opcode helper for [`Instruction::SelectVal`].
    pub(crate) fn op_select_val(
        &mut self,
        src: &Operand,
        fail: &Label,
        cases: &[(ModuleValue, Label)],
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        {
            if self.process.resident_select_val.is_none()
                && cases.len() >= DreamModule::SELECT_VAL_INDEX_MIN_CASES
                && module
                    .module()
                    .select_val_index_lookup(self.process.ip, 0)
                    .is_some()
            {
                let terms = self
                    .proc_ctx
                    .as_ref()
                    .and_then(|context| context.term_context)
                    .ok_or(InterpError::MissingLexicalTermLender)?;
                let small = with_lexical_operand(
                    src,
                    self.process,
                    self.cur_module.activated_module(),
                    terms,
                    |term| {
                        term.as_small()
                            .map_err(|_| InterpError::MalformedLexicalOperand)
                    },
                )?;
                if let Some(target) = small.and_then(|value| {
                    module
                        .module()
                        .select_val_index_lookup(self.process.ip, value)
                }) {
                    self.process.ip = resolve_label(&self.cur_module, target.unwrap_or(*fail))?;
                    return Ok(DispatchStep::Continue);
                }
            }
            if self.process.resident_select_val.is_none()
                && !cases.is_empty()
                && cases
                    .iter()
                    .all(|(value, _)| !matches!(value, ModuleValue::Image(_)))
            {
                let terms = self
                    .proc_ctx
                    .as_ref()
                    .and_then(|context| context.term_context)
                    .ok_or(InterpError::MissingLexicalTermLender)?;
                let selected = with_lexical_operand(
                    src,
                    self.process,
                    module.activated_module(),
                    terms,
                    |source| {
                        let class = source
                            .class()
                            .map_err(|_| InterpError::MalformedLexicalOperand)?;
                        let small = if matches!(class, LexicalTermClass::Integer) {
                            source
                                .as_small()
                                .map_err(|_| InterpError::MalformedLexicalOperand)?
                        } else {
                            None
                        };
                        if !matches!(class, LexicalTermClass::Atom | LexicalTermClass::Nil)
                            && small.is_none()
                        {
                            return Ok(None);
                        }
                        let mut selected = None;
                        for (value, label) in cases {
                            // Qualify even inline cases under the instruction's
                            // exact activation before any branch is published.
                            let case = module
                                .activated_module()
                                .operand(value)
                                .map_err(|_| InterpError::ForeignActivatedOperand)?;
                            case.with_term_ref(|term| term.class())
                                .map_err(|_| InterpError::MalformedLexicalOperand)?
                                .map_err(|_| InterpError::MalformedLexicalOperand)?;
                            let equal = match value {
                                ModuleValue::Small(value) => small == Some(*value),
                                ModuleValue::Nil => matches!(class, LexicalTermClass::Nil),
                                ModuleValue::Atom(index) => {
                                    let atom = module
                                        .activated_module()
                                        .atom(*index)
                                        .ok_or(InterpError::ForeignActivatedOperand)?;
                                    source
                                        .atom_name_is(atom.atom().as_str())
                                        .map_err(|_| InterpError::MalformedLexicalOperand)?
                                }
                                ModuleValue::Image(_) => return Ok(None),
                            };
                            if equal && selected.is_none() {
                                selected = Some(*label);
                            }
                        }
                        Ok(Some(selected.unwrap_or(*fail)))
                    },
                )?;
                if let Some(target) = selected {
                    self.process.ip = resolve_label(&self.cur_module, target)?;
                    return Ok(DispatchStep::Continue);
                }
            }
            let target = self.process.prepare_select_val(
                src,
                *fail,
                cases,
                module.shared(),
                self.process.ip,
            )?;
            self.process.ip = resolve_label(&self.cur_module, target)?;
            Ok(DispatchStep::Continue)
        }
    }

    /// put_list {head, tail, dst} -- build [head | tail]
    /// Opcode helper for [`Instruction::PutList`].
    pub(crate) fn op_put_list(
        &mut self,
        head: &Operand,
        tail: &Operand,
        dst: &Register,
        module: &DreamModule,
        fcalls_before_instruction: i32,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        if self.process.resident_stateless_bif.is_none() {
            let generation = self
                .process
                .next_resident_stateless_bif_generation
                .ok_or(ResidentStatelessBifFailure::GenerationExhausted)?;
            let request = ResidentPutListRequest {
                generation,
                resume_ip: self.process.ip,
                destination: *dst,
                operands: [
                    ResidentPutListOperand::from_operand(head),
                    ResidentPutListOperand::from_operand(tail),
                ],
            };
            if let Some(context) = self.proc_ctx.as_deref_mut()
                && let Some(terms) = context.term_context
            {
                let atoms = context.atom_table;
                let domain = context.services.identity_domain();
                let completed = context.resident_ops.with_term_domain_lease(|lease| {
                    self.process.try_running_put_list(
                        self.cur_module.activated_module(),
                        &request,
                        terms,
                        lease,
                        domain,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    )
                });
                let completed = match completed {
                    Ok(completed) => completed,
                    Err(error) => {
                        // Preparation fails before execution. Preserve the same
                        // original unpaid budget as stopped request settlement.
                        self.process.fcalls = fcalls_before_instruction;
                        return Err(error);
                    }
                };
                if completed {
                    return Ok(DispatchStep::Continue);
                }
            }
            return Err(InterpError::PutListConstructionRequested { request });
        }

        {
            let operands = [head, tail];
            self.process.prepare_resident_data_construction(
                *dst,
                self.cur_module.owner().dispatch_borrow(),
                operands.into_iter(),
                ResidentDataConstructionAnswer::Cons,
                None,
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// put_tuple {dst, elements} -- build a tuple
    /// Opcode helper for [`Instruction::PutTuple`].
    #[allow(clippy::ptr_arg)]
    pub(crate) fn op_put_tuple(
        &mut self,
        dst: &Register,
        elements: &Vec<Operand>,
        module: &DreamModule,
        fcalls_before_instruction: i32,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        if self.process.resident_stateless_bif.is_none() {
            let generation = self
                .process
                .next_resident_stateless_bif_generation
                .ok_or(ResidentStatelessBifFailure::GenerationExhausted)?;
            let request = ResidentPutTupleRequest {
                generation,
                resume_ip: self.process.ip,
                destination: *dst,
                arity: elements.len(),
            };
            if let Some(context) = self.proc_ctx.as_deref_mut()
                && let Some(terms) = context.term_context
            {
                let atoms = context.atom_table;
                let domain = context.services.identity_domain();
                let completed = context.resident_ops.with_term_domain_lease(|lease| {
                    self.process.try_running_put_tuple(
                        self.cur_module.activated_module(),
                        &request,
                        terms,
                        lease,
                        domain,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    )
                });
                let completed = match completed {
                    Ok(completed) => completed,
                    Err(error) => {
                        // Preparation fails before execution. Preserve the same
                        // original unpaid budget as stopped request settlement.
                        self.process.fcalls = fcalls_before_instruction;
                        return Err(error);
                    }
                };
                if completed {
                    return Ok(DispatchStep::Continue);
                }
            }
            return Err(InterpError::PutTupleConstructionRequested { request });
        }

        {
            // Resolve only original-module immediates under this lexical lender.
            // The existing holder wins on replay before this resolver is used.
            let context = self.proc_ctx.as_deref();
            let module = self.cur_module.activated_module();
            let terms = context.and_then(|context| {
                module
                    .belongs_to_vm(context.services.identity_domain())
                    .then_some(context.term_context)
                    .flatten()
            });
            let nil = self.process.nil_word;
            let immediate = |value: &ModuleValue| {
                let terms = terms?;
                match value {
                    ModuleValue::Small(value) => terms.small_word(*value).ok(),
                    ModuleValue::Atom(locus) => module
                        .atom(*locus)
                        .and_then(|atom| terms.atom_word(atom).ok()),
                    ModuleValue::Nil => Some(nil),
                    ModuleValue::Image(_) => None,
                }
            };
            self.process.prepare_resident_data_construction(
                *dst,
                self.cur_module.owner().dispatch_borrow(),
                elements.iter(),
                ResidentDataConstructionAnswer::Tuple {
                    arity: elements.len(),
                },
                Some(&immediate),
            )?;
            self.finish_resident_stateless_bif_replay()
        }
    }

    /// get_tuple_element {src, index, dst}
    /// Opcode helper for [`Instruction::GetTupleElement`].
    pub(crate) fn op_get_tuple_element(
        &mut self,
        src: &Operand,
        index: &u32,
        dst: &Register,
        module: &ExecutionModuleDispatchBorrow,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let owner = module;
            self.process.selected_tuple_element_projection(
                terms,
                owner,
                src,
                *index as usize,
                *dst,
            )?;
            Ok(DispatchStep::Continue)
        }
    }

    /// swap {a, b} -- swap two registers
    /// Opcode helper for [`Instruction::Swap`].
    pub(crate) fn op_swap(
        &mut self,
        a: &Register,
        b: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        self.process.swap_resident_register_words(*a, *b)?;

        {
            self.process.ip += 1;
        }
        Ok(DispatchStep::Continue)
    }

    /// `test_heap {heap_need, live}` -- reserve young-heap capacity and record
    /// the live X-register extent for a collection at this boundary.
    pub(crate) fn op_test_heap(
        &mut self,
        heap_need: &u32,
        live: &u32,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.record_gc_live(*live);
        if !dreamvm_gc::request_young_capacity(*heap_need as usize) && self.preemptible {
            return Ok(DispatchStep::Yield {
                resume_ip: self.process.ip,
            });
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// init_yregs {regs} -- zero the listed Y-register slots
    /// Opcode helper for [`Instruction::InitYregs`].
    pub(crate) fn op_init_yregs(
        &mut self,
        regs: &Vec<u16>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let y_top = self.process.y_top;
        let nil = self.process.nil_value();
        for &idx in regs {
            let idx = idx as usize;
            if idx < y_top {
                self.process.y_stack[y_top - 1 - idx] = nil;
            }
            // Out-of-range: ignore; the slot was never allocated.
        }
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }

    /// ==================================================================
    /// v0.4 A1a opcodes
    /// ==================================================================
    ///
    /// ------------------------------------------------------------------
    /// jump {label} -- unconditional branch to label.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab jump/1.
    /// Semantics: goto $Fail (i.e. branch to label unconditionally).
    /// Opcode helper for [`Instruction::Jump`].
    pub(crate) fn op_jump(
        &mut self,
        label: &Label,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        self.process.ip = resolve_label(&self.cur_module, *label)?;
        Ok(DispatchStep::Continue)
    }

    /// get_hd {src, dst} -- extract the head of a cons cell.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab get_hd/2.
    /// Semantics: $Hd = CAR(list_val($Src));
    ///
    /// The compiler usually guards with is_nonempty_list before get_hd.
    /// DREAM raises badmatch defensively if src is not a cons.
    /// Opcode helper for [`Instruction::GetHd`].
    pub(crate) fn op_get_hd(
        &mut self,
        src: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let owner = self.cur_module.owner().dispatch_borrow();
            self.process
                .selected_list_deconstruction(terms, owner, src, Some(*dst), None)?;
            Ok(DispatchStep::Continue)
        }
    }

    /// get_tl {src, dst} -- extract the tail of a cons cell.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab get_tl/2.
    /// Semantics: $Tl = CDR(list_val($Src));
    /// Opcode helper for [`Instruction::GetTl`].
    pub(crate) fn op_get_tl(
        &mut self,
        src: &Operand,
        dst: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let owner = self.cur_module.owner().dispatch_borrow();
            self.process
                .selected_list_deconstruction(terms, owner, src, None, Some(*dst))?;
            Ok(DispatchStep::Continue)
        }
    }

    /// get_list {src, hd, tl} -- split cons into head and tail.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab get_list/3.
    /// Semantics: $Hd = CAR(list_val($Src)); $Tl = CDR(list_val($Src));
    /// Opcode helper for [`Instruction::GetList`].
    pub(crate) fn op_get_list(
        &mut self,
        src: &Operand,
        hd: &Register,
        tl: &Register,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        {
            let terms = self
                .proc_ctx
                .as_ref()
                .and_then(|context| context.term_context)
                .ok_or(InterpError::MissingLexicalTermLender)?;
            let owner = self.cur_module.owner().dispatch_borrow();
            self.process
                .selected_list_deconstruction(terms, owner, src, Some(*hd), Some(*tl))?;
            Ok(DispatchStep::Continue)
        }
    }

    /// select_tuple_arity {src, fail, cases} -- dispatch on tuple arity.
    ///
    /// Reads the arity (element count) of the tuple in src and jumps to
    /// the matching label. Falls through to fail if no arity matches.
    ///
    /// OTP source: erts/emulator/beam/emu/select_instrs.tab
    /// i_select_tuple_arity / i_select_tuple_arity2.
    /// Opcode helper for [`Instruction::SelectTupleArity`].
    #[allow(clippy::ptr_arg)]
    pub(crate) fn op_select_tuple_arity(
        &mut self,
        src: &Operand,
        fail: &Label,
        cases: &Vec<(u32, Label)>,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;

        let arity = match self.selected_operand_class(src)? {
            LexicalTermClass::Tuple { arity } => arity as u32,
            _ => {
                self.process.ip = resolve_label(&self.cur_module, *fail)?;
                return Ok(DispatchStep::Continue);
            }
        };
        // Read-only scrutinee: borrow it, never clone. Only the tuple arity is
        // read; the value is not stored.

        let target = cases
            .iter()
            .find(|(a, _)| *a == arity)
            .map(|(_, lbl)| *lbl)
            .unwrap_or(*fail);
        self.process.ip = resolve_label(&self.cur_module, target)?;
        Ok(DispatchStep::Continue)
    }

    /// trim {words, remaining} -- shrink Y-register frame by `words` slots.
    ///
    /// Discards the bottom `words` Y-register slots. In BEAM's physical
    /// stack the oldest Y-registers sit at the bottom; in DREAM's
    /// Vec<Term> model the oldest slot is index 0 (slot Y[0] maps to
    /// y_stack[stack_len - 1]). Trimming removes the `words` slots that
    /// are now dead (the lowest-indexed live slots), equivalent to
    /// advancing E by `words` words.
    ///
    /// OTP source: erts/emulator/beam/emu/instrs.tab i_trim/1.
    /// Semantics: E += Words; E[0] = NIL;
    /// Opcode helper for [`Instruction::Trim`].
    pub(crate) fn op_trim(
        &mut self,
        words: &u16,
        module: &DreamModule,
    ) -> Result<DispatchStep, InterpError> {
        let _ = module;
        let words = *words as usize;
        // BEAM `trim N M`: advances E by N, removing Y(0)..Y(N-1) and
        // renumbering old Y(N)..Y(N+M-1) as the new Y(0)..Y(M-1).
        //
        // In DREAM's Vec layout Y(idx) = y_stack[y_top-1-idx]:
        //   Y(0) = y_stack[y_top-1]   (top-of-stack)
        //   Y(N-1) = y_stack[y_top-N]
        //
        // Decrementing y_top by N makes Y(0)..Y(N-1) inaccessible,
        // leaving old Y(N..) re-indexed as new Y(0..) as BEAM requires.
        //
        // Clear the dropped slots to nil. OTP's `i_trim N` does `E += N`,
        // physically releasing those words: the heap terms they referenced
        // become unreachable and collectable. DREAM keeps `y_stack` as a Vec
        // and (under the default copying collector) roots its ENTIRE live
        // extent, so a dropped-but-uncleared slot stays a GC root and pins a
        // dead term for the rest of the frame's execution -- an O(big) space
        // leak vs C BEAM whenever a trimmed slot held the sole reference to a
        // large term and the frame then runs long / GCs (e.g. a `trim`
        // followed by a deep non-tail call). Nil-ing the dropped region is the
        // shrink-side mirror of `op_allocate`, which already nils every slot it
        // grows into for exactly this reason. Safe against catch unwind: the
        // compiler only trims slots its liveness analysis proved dead on every
        // continuation of this function, the exception edge included, so no
        // same-function catch handler reads a trimmed slot; outer-frame catch
        // slots live at lower indices and are untouched. Do NOT truncate
        // y_stack itself (latent data ABOVE the old y_top -- e.g. a caller's
        // re-exposed frame on return -- is still preserved).
        let old_top = self.process.y_top;
        let new_top = old_top.saturating_sub(words);
        for slot in &mut self.process.y_stack[new_top..old_top] {
            {
                *slot = self.process.nil_word;
            }
        }
        self.process.y_top = new_top;
        self.process.shrink_stack_words(words);
        self.process.ip += 1;
        Ok(DispatchStep::Continue)
    }
}
