//! Strictly interior operations. Service and error ownership stays canonical.

use core::cmp::Ordering;

use crate::*;
use dreamvm_code_server::{
    ActivatedBytecode, ActivatedExecutionModule, PackedCompareOp, PackedOpcode, PackedValueSource,
};

struct PackedSameModImportCache {
    import_ptr: usize,
    epoch: u64,
    entry_ip: usize,
}

pub(crate) struct PackedPeerImportCache {
    pub(crate) import_ptr: usize,
    pub(crate) target_mod_ptr: usize,
    pub(crate) epoch: u64,
    pub(crate) entry_ip: usize,
    pub(crate) plain_local_entries: bool,
    pub(crate) literal_vm_matches: bool,
    pub(crate) small_arithmetic_ready: bool,
    pub(crate) dispatch_borrow: ExecutionModuleDispatchBorrow,
}

enum PackedModuleSelection {
    Initial,
    PeerCache,
    Other,
}

struct PackedBurstModuleState {
    selection: PackedModuleSelection,
    plain_local_entries: bool,
    literal_vm_matches: bool,
    small_arithmetic_ready: bool,
    literal_slot: Option<Option<u32>>,
    terminal_cache: [(usize, u32); 2],
    same_mod_import: Option<PackedSameModImportCache>,
}

enum PackedProcessCall {
    Relationship {
        bif: dreamvm_process::ProcessBifIndex,
        arity: u16,
    },
    Send {
        function: &'static str,
        arity: u16,
    },
}

impl Dispatcher<'_, '_, '_> {
    /// Run compact interior instructions while all original boundaries are
    /// inactive. Every marker keeps its own canonical IP and step observation.
    /// A miss leaves its instruction untouched for the original loop.
    #[inline(never)]
    pub(super) fn run_turn(
        &mut self,
        module: &mut ExecutionModuleDispatchBorrow,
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
        // Pending return emission can move the frame's trace mark into this
        // holder without arming a gate. Its source and frame stay canonical.
        if self.process.gates.bits() != 0
            || self.process.selected_call_trace.is_some()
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
        let mut y_scrub_pending = false;
        let result = dreamvm_gc::with_young_alloc_slot(|alloc_slot| {
            if alloc_slot.pressure() {
                return Ok(false);
            }
            let context = self.proc_ctx.as_ref().and_then(|ctx| ctx.term_context);
            match context {
                Some(context) => context.with_current_scope(|scope| {
                    self.run_turn_in_scope(
                        module,
                        ip,
                        fcalls,
                        steps,
                        alloc_slot,
                        &mut y_scrub_pending,
                        Some(scope),
                    )
                }),
                None => self.run_turn_in_scope(
                    module,
                    ip,
                    fcalls,
                    steps,
                    alloc_slot,
                    &mut y_scrub_pending,
                    None,
                ),
            }
        });
        if y_scrub_pending {
            self.process.scrub_unrestorable_y_tail();
        }
        if result.is_ok() && !module.same_owner(self.cur_module.owner()) {
            *module = self.cur_module.owner().dispatch_borrow();
        }
        result
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn run_turn_in_scope(
        &mut self,
        initial_module: &ExecutionModuleDispatchBorrow,
        ip: &mut usize,
        fcalls: &mut i32,
        steps: &mut u32,
        alloc_slot: dreamvm_gc::YoungAllocSlot<'_>,
        y_scrub_pending: &mut bool,
        terms: Option<&mut dreamvm_gc::ProcessTermScope<'_>>,
    ) -> Result<bool, DispatchStop> {
        let mut cur_ip = *ip;
        let mut cur_fcalls = *fcalls;
        let mut cur_steps = *steps;
        let mut cur_y_scrub = *y_scrub_pending;
        let mut top_intra_frame: Option<(usize, usize, usize)> = None;
        let mut peer_import_cache = self.packed_peer_import_cache.take();
        let mut peer_owner_slot = self.packed_peer_owner_slot.take();
        let result = self.run_turn_in_scope_inner(
            initial_module,
            &mut cur_ip,
            &mut cur_fcalls,
            &mut cur_steps,
            alloc_slot,
            &mut cur_y_scrub,
            &mut top_intra_frame,
            terms,
            &mut peer_import_cache,
            &mut peer_owner_slot,
        );
        if let Some((ret_ip, caller_y_top, caller_stack_words)) = top_intra_frame {
            self.process
                .push_intra_return_frame_values(ret_ip, caller_y_top, caller_stack_words);
        }
        *ip = cur_ip;
        *fcalls = cur_fcalls;
        *steps = cur_steps;
        *y_scrub_pending = cur_y_scrub;
        self.packed_peer_import_cache = peer_import_cache;
        self.packed_peer_owner_slot = peer_owner_slot;
        result
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn run_turn_in_scope_inner(
        &mut self,
        initial_module: &ExecutionModuleDispatchBorrow,
        ip: &mut usize,
        fcalls: &mut i32,
        steps: &mut u32,
        alloc_slot: dreamvm_gc::YoungAllocSlot<'_>,
        y_scrub_pending: &mut bool,
        top_intra_frame: &mut Option<(usize, usize, usize)>,
        mut terms: Option<&mut dreamvm_gc::ProcessTermScope<'_>>,
        peer_import_cache: &mut Option<PackedPeerImportCache>,
        peer_owner_slot: &mut Option<(usize, ExecutionModuleOwner)>,
    ) -> Result<bool, DispatchStop> {
        let initial_act = initial_module.activated_module();
        let initial_mod_ptr = core::ptr::from_ref(initial_act) as usize;
        let initial_plain = self.compute_packed_plain_local_entries(initial_act);
        let initial_lit_vm = self
            .proc_ctx
            .as_ref()
            .is_some_and(|ctx| initial_act.belongs_to_vm(ctx.services.identity_domain()));
        let initial_small_ready = self.selected_small_arithmetic_ready();
        let mut mod_state = PackedBurstModuleState {
            selection: PackedModuleSelection::Initial,
            plain_local_entries: initial_plain,
            literal_vm_matches: initial_lit_vm,
            small_arithmetic_ready: initial_small_ready,
            literal_slot: None,
            terminal_cache: [(usize::MAX, u32::MAX); 2],
            same_mod_import: None,
        };
        let mut saved_initial_lit_slot: Option<Option<u32>> = None;
        let mut other_borrow: Option<ExecutionModuleDispatchBorrow> = None;

        let debugger_entry_pending = self.process.debugger_entry_pending();
        #[cfg(feature = "scoped-transaction-jit")]
        let proc_call_idle = false;
        #[cfg(not(feature = "scoped-transaction-jit"))]
        let proc_call_idle = !debugger_entry_pending
            && self.process.save_calls_depth.is_none()
            && !self.process.gates.saved_call_refresh_pending()
            && self.process.native_local_call.pending_external.is_none()
            && self.process.native_local_call.active.is_none()
            && !self.process.has_retained_native_callers()
            && self.process.selected_call_trace.is_none()
            && self
                .process
                .gates
                .selected_completed_call_trace_entry()
                .is_none();
        let return_trace_enabled =
            tracing::enabled!(target: "dreamvm_interp::return", tracing::Level::TRACE);
        let dispatch_trace_enabled =
            tracing::enabled!(target: "dreamvm_interp::dispatch", tracing::Level::TRACE);
        #[cfg(feature = "test-observability")]
        let call_trace_frontier_armed = selected_native_entry::call_trace_frontier_armed();
        #[cfg(not(feature = "test-observability"))]
        let call_trace_frontier_armed = false;

        let vm_registries = self.proc_ctx.as_deref().and_then(|ctx| ctx.vm_registries);
        let native_probe = self
            .proc_ctx
            .as_deref()
            .and_then(|ctx| ctx.native_local_entry_probe);
        let has_code_server = self
            .proc_ctx
            .as_deref()
            .and_then(|ctx| ctx.code_server)
            .is_some();

        let burst_call_idle = self.packed_call_observers_idle_cached(proc_call_idle, vm_registries);
        let mut last_arith_bif = dreamvm_term::BifRef(u32::MAX);
        let mut last_arith_kind: Option<dreamvm_bif_erlang::SelectedPackedBif2Kind> = None;

        let mut bool_words: Option<(ExecutionWord, ExecutionWord)> = None;
        let mut undefined_word: Option<ExecutionWord> = None;
        let mut self_pid_word: Option<ExecutionWord> = None;
        let mut non_nil_x_bound = self.process.x_regs.len();
        let mut executed = false;
        // Unlike context construction, a successful non-scalar owner read
        // establishes this burst's actual domain/geometry admission.
        let mut immediate_domain_qualified = false;
        let proof = dreamvm_term::execution_word_proof();
        let non_value_word = proof.non_value();
        let mut last_cons_word = non_value_word;
        let mut last_cons_head = proof.nil();
        let mut last_cons_tail = proof.nil();

        let mut active_borrow: &ExecutionModuleDispatchBorrow = initial_module;
        let mut active_mod = active_borrow.activated_module();
        let mut coverage_instrumented = active_mod.is_coverage_instrumented();
        let mut bytecode = active_mod.bytecode();
        let mut insns = bytecode.instructions();

        loop {
            if *fcalls <= 1 || *steps >= SLOT_STEP_CAP - 1 {
                return Ok(executed);
            }
            let Some(&instruction_ref) = insns.get(*ip) else {
                return Ok(executed);
            };
            let mut instruction = instruction_ref;
            let mut opcode = instruction.opcode();
            while (opcode as u8).wrapping_sub(PackedOpcode::Label as u8) <= 1 {
                if !executed || coverage_instrumented || debugger_entry_pending {
                    break;
                }
                *ip += 1;
                *steps += 1;
                #[cfg(feature = "test-observability")]
                {
                    dispatch_observation::note_instruction();
                    dispatch_observation::note_packed_instruction();
                }
                if *steps >= SLOT_STEP_CAP - 1 {
                    return Ok(true);
                }
                let Some(&next) = insns.get(*ip) else {
                    return Ok(true);
                };
                instruction = next;
                opcode = instruction.opcode();
            }
            let mut next_ip = *ip + 1;
            let tail_pair = if matches!(opcode, PackedOpcode::CallLast | PackedOpcode::CallExtLast)
            {
                if !executed
                    || debugger_entry_pending
                    || coverage_instrumented
                    || *steps + 1 >= SLOT_STEP_CAP - 1
                {
                    return Ok(executed);
                }
                let Some(pair) = bytecode.call_last(instruction.source()) else {
                    return Ok(executed);
                };
                if self.process.y_top < usize::from(pair.1) {
                    return Ok(executed);
                }
                next_ip += 1;
                Some(pair)
            } else {
                None
            };
            let mut check_pressure = false;
            let mut check_postlude = false;
            match opcode {
                PackedOpcode::Label | PackedOpcode::Line => {
                    if coverage_instrumented || debugger_entry_pending {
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
                        if destination >= non_nil_x_bound {
                            non_nil_x_bound = destination + 1;
                        }
                    }
                }
                PackedOpcode::MoveImmX | PackedOpcode::MoveImmY => {
                    if !mod_state.literal_vm_matches
                        || terms.is_none()
                        || self.process.resident_operand.is_some()
                    {
                        return Ok(executed);
                    }
                    let dest = instruction.destination();
                    if opcode == PackedOpcode::MoveImmX {
                        let (Some(word), Some(slot)) = (
                            bytecode.immediate(instruction.source()),
                            self.process.x_regs.get_mut(dest),
                        ) else {
                            return Ok(executed);
                        };
                        *slot = word;
                        if dest >= non_nil_x_bound {
                            non_nil_x_bound = dest + 1;
                        }
                    } else {
                        if dest >= self.process.y_top {
                            return Ok(executed);
                        }
                        let Some(word) = bytecode.immediate(instruction.source()) else {
                            return Ok(executed);
                        };
                        self.process.y_stack[self.process.y_top - 1 - dest] = word;
                    }
                }
                PackedOpcode::MoveLitX | PackedOpcode::MoveLitY => {
                    if !mod_state.literal_vm_matches || self.process.resident_operand.is_some() {
                        return Ok(executed);
                    }
                    let dest = instruction.destination();
                    if opcode == PackedOpcode::MoveLitX {
                        if dest >= self.process.x_regs.len() {
                            return Ok(executed);
                        }
                    } else if dest >= self.process.y_top {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref() else {
                        return Ok(executed);
                    };
                    let Some(slot_id) = Self::resolve_packed_literal_slot(
                        active_mod,
                        scope,
                        &mut mod_state.literal_slot,
                    ) else {
                        return Ok(executed);
                    };
                    let Some(word) = bytecode
                        .literal_root(instruction.source())
                        .and_then(|root| root.external_word(slot_id))
                    else {
                        return Ok(executed);
                    };
                    if opcode == PackedOpcode::MoveLitX {
                        self.process.x_regs[dest] = word;
                        if dest >= non_nil_x_bound {
                            non_nil_x_bound = dest + 1;
                        }
                    } else {
                        self.process.y_stack[self.process.y_top - 1 - dest] = word;
                    }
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
                    let head = if source == last_cons_word && last_cons_word != non_value_word {
                        source = last_cons_tail;
                        last_cons_head
                    } else {
                        let Some(terms) = terms.as_deref_mut() else {
                            return Ok(executed);
                        };
                        let mut projected_head = self.process.nil_word;
                        if terms.project_list_cell_into(&mut source, &mut projected_head)
                            != Ok(dreamvm_term::RegionSetResidentListCell::Cons)
                        {
                            return Ok(executed);
                        }
                        projected_head
                    };
                    match opcode {
                        PackedOpcode::GetHd => {
                            self.publish_packed_register_tracked(first, head, &mut non_nil_x_bound);
                        }
                        PackedOpcode::GetTl => {
                            self.publish_packed_register_tracked(
                                first,
                                source,
                                &mut non_nil_x_bound,
                            );
                        }
                        _ => {
                            self.publish_packed_register_tracked(first, head, &mut non_nil_x_bound);
                            self.publish_packed_register_tracked(
                                second,
                                source,
                                &mut non_nil_x_bound,
                            );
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
                    let Some(terms) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    let mut output = self.process.nil_word;
                    if terms.project_tuple_element_into(source, instruction.third(), &mut output)
                        != Ok(true)
                    {
                        return Ok(executed);
                    }
                    self.publish_packed_register_tracked(destination, output, &mut non_nil_x_bound);
                }
                PackedOpcode::IsNonemptyList => {
                    let src_reg = instruction.first_register();
                    let Some(word) = self.packed_register_word(src_reg) else {
                        return Ok(executed);
                    };
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    match scope.classify_nonempty_list(word, &mut immediate_domain_qualified) {
                        dreamvm_term::NonemptyListFastPath::ConsReady { head, tail } => {
                            last_cons_word = word;
                            last_cons_head = head;
                            last_cons_tail = tail;
                            if executed
                                && !debugger_entry_pending
                                && *steps + 1 < SLOT_STEP_CAP - 1
                                && let Some(&next_insn) = insns.get(next_ip)
                                && matches!(
                                    next_insn.opcode(),
                                    PackedOpcode::GetList
                                        | PackedOpcode::GetHd
                                        | PackedOpcode::GetTl
                                )
                                && next_insn.first_register() == src_reg
                            {
                                let next_op = next_insn.opcode();
                                let first = next_insn.second_register();
                                let second = next_insn.third_register();
                                if self.packed_destination_exists(first)
                                    && (next_op != PackedOpcode::GetList
                                        || self.packed_destination_exists(second))
                                {
                                    match next_op {
                                        PackedOpcode::GetHd => {
                                            self.publish_packed_register_tracked(
                                                first,
                                                head,
                                                &mut non_nil_x_bound,
                                            );
                                        }
                                        PackedOpcode::GetTl => {
                                            self.publish_packed_register_tracked(
                                                first,
                                                tail,
                                                &mut non_nil_x_bound,
                                            );
                                        }
                                        _ => {
                                            self.publish_packed_register_tracked(
                                                first,
                                                head,
                                                &mut non_nil_x_bound,
                                            );
                                            self.publish_packed_register_tracked(
                                                second,
                                                tail,
                                                &mut non_nil_x_bound,
                                            );
                                        }
                                    }
                                    next_ip += 1;
                                    *steps += 1;
                                    #[cfg(feature = "test-observability")]
                                    {
                                        dispatch_observation::note_instruction();
                                        dispatch_observation::note_packed_instruction();
                                    }
                                }
                            }
                        }
                        dreamvm_term::NonemptyListFastPath::ConsOnly => {}
                        dreamvm_term::NonemptyListFastPath::NotListCell => {
                            next_ip = instruction.target();
                        }
                        dreamvm_term::NonemptyListFastPath::Fallback => {
                            let Some(class) =
                                Self::packed_class(word, scope, &mut immediate_domain_qualified)
                            else {
                                return Ok(executed);
                            };
                            if !matches!(class, LexicalTermClass::ListCell) {
                                next_ip = instruction.target();
                            }
                        }
                    }
                }
                PackedOpcode::IsInteger
                | PackedOpcode::IsNil
                | PackedOpcode::IsAtom
                | PackedOpcode::IsTuple
                | PackedOpcode::IsList
                | PackedOpcode::IsMap
                | PackedOpcode::IsBinary => {
                    let Some(word) = self.packed_register_word(instruction.first_register()) else {
                        return Ok(executed);
                    };
                    let Some(terms) = terms.as_deref_mut() else {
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
                    let Some(terms) = terms.as_deref_mut() else {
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
                        if !mod_state.literal_vm_matches {
                            return Ok(executed);
                        }
                        bytecode.immediate(instruction.destination())
                    } else {
                        self.packed_register_word(instruction.second_register())
                    };
                    let Some(right) = right else {
                        return Ok(executed);
                    };
                    let want_equal =
                        matches!(opcode, PackedOpcode::IsEqExact | PackedOpcode::IsEqExactImm);
                    let is_equal = if Self::packed_exact_immediate(
                        left,
                        constant && left == right,
                        terms,
                        &mut immediate_domain_qualified,
                    ) && (constant
                        || Self::packed_exact_immediate(
                            right,
                            false,
                            terms,
                            &mut immediate_domain_qualified,
                        )) {
                        left == right
                    } else {
                        if !mod_state.small_arithmetic_ready
                            || self.process.resident_operand.is_some()
                        {
                            return Ok(executed);
                        }
                        let Some(eq) = Self::packed_compare_compound(
                            terms,
                            if want_equal {
                                PackedCompareOp::EqExact
                            } else {
                                PackedCompareOp::NeExact
                            },
                            left,
                            right,
                        ) else {
                            return Ok(executed);
                        };
                        if !eq {
                            next_ip = instruction.third();
                        }
                        // `packed_compare_compound` already applied `want_equal`.
                        want_equal
                    };
                    if is_equal != want_equal {
                        next_ip = instruction.third();
                    }
                }
                PackedOpcode::IsLt
                | PackedOpcode::IsGe
                | PackedOpcode::IsLtImm
                | PackedOpcode::IsGeImm => {
                    let Some(terms) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    let Some(reg_word) = self.packed_register_word(instruction.first_register())
                    else {
                        return Ok(executed);
                    };
                    let constant = matches!(opcode, PackedOpcode::IsLtImm | PackedOpcode::IsGeImm);
                    let (left, right) = if constant {
                        if !mod_state.literal_vm_matches {
                            return Ok(executed);
                        }
                        let Some(imm_word) = bytecode.immediate(instruction.destination()) else {
                            return Ok(executed);
                        };
                        if instruction.imm_is_left() {
                            (imm_word, reg_word)
                        } else {
                            (reg_word, imm_word)
                        }
                    } else {
                        let Some(right_word) =
                            self.packed_register_word(instruction.second_register())
                        else {
                            return Ok(executed);
                        };
                        (reg_word, right_word)
                    };
                    let want_lt = matches!(opcode, PackedOpcode::IsLt | PackedOpcode::IsLtImm);
                    let passed = if let (Some(l), Some(r)) =
                        (proof.try_small(left), proof.try_small(right))
                    {
                        if !Self::ensure_packed_domain_qualified(
                            left,
                            terms,
                            &mut immediate_domain_qualified,
                        ) {
                            return Ok(executed);
                        }
                        if want_lt { l < r } else { l >= r }
                    } else {
                        if !mod_state.small_arithmetic_ready
                            || self.process.resident_operand.is_some()
                        {
                            return Ok(executed);
                        }
                        let Some(res) = Self::packed_compare_compound(
                            terms,
                            if want_lt {
                                PackedCompareOp::Lt
                            } else {
                                PackedCompareOp::Ge
                            },
                            left,
                            right,
                        ) else {
                            return Ok(executed);
                        };
                        immediate_domain_qualified = true;
                        res
                    };
                    if !passed {
                        next_ip = instruction.third();
                    }
                }
                PackedOpcode::CompareBranch => {
                    if !mod_state.small_arithmetic_ready || self.process.resident_operand.is_some()
                    {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    match self.try_packed_compare_branch(
                        &proof,
                        active_mod,
                        bytecode,
                        scope,
                        mod_state.literal_vm_matches,
                        &mut mod_state.literal_slot,
                        &mut immediate_domain_qualified,
                        instruction.source(),
                    ) {
                        Some(None) => {}
                        Some(Some(fail_ip)) => next_ip = fail_ip,
                        None => return Ok(executed),
                    }
                }
                PackedOpcode::Swap => {
                    if !self.try_packed_swap(
                        instruction.first_register(),
                        instruction.second_register(),
                        &mut non_nil_x_bound,
                    ) {
                        return Ok(executed);
                    }
                }
                PackedOpcode::IsTaggedTuple => {
                    if !mod_state.literal_vm_matches {
                        return Ok(executed);
                    }
                    let (Some((arity, tag_word, fail)), Some(word), Some(scope)) = (
                        bytecode.tagged_tuple_guard(instruction.target()),
                        self.packed_register_word(instruction.first_register()),
                        terms.as_deref(),
                    ) else {
                        return Ok(executed);
                    };
                    let Ok(passed) = scope.is_tagged_tuple_word(word, arity as usize, tag_word)
                    else {
                        return Ok(executed);
                    };
                    immediate_domain_qualified = true;
                    if !passed {
                        next_ip = fail as usize;
                    }
                }
                PackedOpcode::PutMap => {
                    if !mod_state.literal_vm_matches {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    match self.try_packed_map_update(active_borrow, scope, *ip) {
                        Some(crate::resident::stateless_prepare::FittingMapUpdate::Committed {
                            next_ip: target,
                        }) => {
                            next_ip = target;
                            non_nil_x_bound = self.process.x_regs.len();
                            check_pressure = true;
                        }
                        _ => return Ok(executed),
                    }
                }
                PackedOpcode::PutList | PackedOpcode::PutTuple => {
                    if !mod_state.literal_vm_matches || self.process.resident_operand.is_some() {
                        return Ok(executed);
                    }
                    let destination = if opcode == PackedOpcode::PutList {
                        instruction.cons_destination()
                    } else {
                        instruction.first_register()
                    };
                    if !self.packed_destination_exists(destination) {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    let built = if opcode == PackedOpcode::PutList {
                        let Some(head) = instruction.cons_source(false).and_then(|source| {
                            self.packed_value_word(
                                active_mod,
                                bytecode,
                                scope,
                                &mut mod_state.literal_slot,
                                source,
                            )
                        }) else {
                            return Ok(executed);
                        };
                        let Some(tail) = instruction.cons_source(true).and_then(|source| {
                            self.packed_value_word(
                                active_mod,
                                bytecode,
                                scope,
                                &mut mod_state.literal_slot,
                                source,
                            )
                        }) else {
                            return Ok(executed);
                        };
                        scope.alloc_cons_with_slot(alloc_slot, head, tail)
                    } else {
                        let Some(sources) = bytecode.tuple_operands(instruction.target()) else {
                            return Ok(executed);
                        };
                        match *sources {
                            [s0, s1] => {
                                let Some(w0) = self.packed_value_word(
                                    active_mod,
                                    bytecode,
                                    scope,
                                    &mut mod_state.literal_slot,
                                    s0,
                                ) else {
                                    return Ok(executed);
                                };
                                let Some(w1) = self.packed_value_word(
                                    active_mod,
                                    bytecode,
                                    scope,
                                    &mut mod_state.literal_slot,
                                    s1,
                                ) else {
                                    return Ok(executed);
                                };
                                scope.alloc_tuple_with_slot(alloc_slot, &[w0, w1])
                            }
                            _ if sources.len() <= 16 => self.try_packed_put_medium_tuple(
                                active_mod,
                                bytecode,
                                scope,
                                alloc_slot,
                                &mut mod_state.literal_slot,
                                sources,
                            ),
                            _ => self.try_packed_put_large_tuple(
                                active_mod,
                                bytecode,
                                scope,
                                alloc_slot,
                                &mut mod_state.literal_slot,
                                sources,
                            ),
                        }
                    };
                    let Ok(Some(word)) = built else {
                        return Ok(executed);
                    };
                    self.publish_packed_register_tracked(destination, word, &mut non_nil_x_bound);
                    check_pressure = true;
                }
                PackedOpcode::UpdateRecord => {
                    if !mod_state.literal_vm_matches
                        || self.process.resident_operand.is_some()
                        || self
                            .process
                            .cold
                            .as_opt()
                            .is_some_and(|cold| cold.resident_put_record.is_some())
                    {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    let Some(word) = self.try_packed_update_record(
                        active_mod,
                        bytecode,
                        scope,
                        alloc_slot,
                        &mut mod_state.literal_slot,
                        instruction.source(),
                        &mut non_nil_x_bound,
                    ) else {
                        return Ok(executed);
                    };
                    let _ = word;
                    check_pressure = true;
                }
                PackedOpcode::MapLookup => {
                    if !mod_state.literal_vm_matches
                        || self.process.resident_operand.is_some()
                        || self.process.resident_get_map_elements.is_some()
                    {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref() else {
                        return Ok(executed);
                    };
                    match self.try_packed_map_lookup(
                        active_mod,
                        bytecode,
                        scope,
                        &mut mod_state.literal_slot,
                        instruction.source(),
                        &mut immediate_domain_qualified,
                        &mut non_nil_x_bound,
                    ) {
                        Some(None) => {}
                        Some(Some(fail_ip)) => next_ip = fail_ip,
                        None => return Ok(executed),
                    }
                }
                PackedOpcode::SelectVal | PackedOpcode::SelectTupleArity => {
                    let Some(terms) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    let Some(word) = self.packed_register_word(instruction.first_register()) else {
                        return Ok(executed);
                    };
                    let key = if opcode == PackedOpcode::SelectVal {
                        if self
                            .process
                            .cold
                            .as_opt()
                            .is_some_and(|cold| cold.resident_select_val.is_some())
                        {
                            return Ok(executed);
                        }
                        if !mod_state.literal_vm_matches
                            || !Self::packed_qualified_immediate(
                                word,
                                terms,
                                &mut immediate_domain_qualified,
                            )
                        {
                            return Ok(executed);
                        }
                        proof.execution_bits(word)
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
                    let Some(terms) = terms.as_deref_mut() else {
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
                    let Some(terms) = terms.as_deref_mut() else {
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
                    let Some((t_word, f_word)) =
                        self.resolve_packed_bool_words(terms, &mut bool_words)
                    else {
                        return Ok(executed);
                    };
                    if word != t_word && word != f_word {
                        next_ip = instruction.target();
                    }
                }
                PackedOpcode::Trim => {
                    self.process
                        .trim_frame_with_slot(alloc_slot, instruction.source());
                }
                PackedOpcode::InitYregs => {
                    if !self.try_packed_init_yregs(
                        bytecode,
                        instruction.target(),
                        instruction.source(),
                    ) {
                        return Ok(executed);
                    }
                }
                PackedOpcode::Call | PackedOpcode::CallOnly | PackedOpcode::CallLast => {
                    let arity_u16 = tail_pair.map_or(instruction.source() as u16, |p| p.0);
                    let arity = u32::from(arity_u16);
                    let target = tail_pair.map_or(instruction.target(), |p| p.2 as usize);
                    if !mod_state.plain_local_entries
                        || !burst_call_idle
                        || !Self::packed_target_is_terminal_cached(
                            native_probe,
                            self.cur_module.owner(),
                            target,
                            arity,
                            &mut mod_state.terminal_cache,
                        )
                    {
                        return Ok(executed);
                    }
                    if let Some((_, dealloc, _)) = tail_pair {
                        self.process.deallocate_frame_with_slot(
                            alloc_slot,
                            usize::from(dealloc),
                            true,
                            y_scrub_pending,
                        );
                    }
                    if opcode == PackedOpcode::Call {
                        let new_frame = (next_ip, self.process.y_top, self.process.stack_words);
                        if let Some((prev_ip, prev_y_top, prev_stack_words)) =
                            top_intra_frame.replace(new_frame)
                        {
                            self.process.push_intra_return_frame_values(
                                prev_ip,
                                prev_y_top,
                                prev_stack_words,
                            );
                        }
                    } else {
                        self.clear_packed_tail_x_regs(usize::from(arity_u16), &mut non_nil_x_bound);
                    }
                    self.process.record_saved_otp_arity_u16(arity_u16);
                    *fcalls -= 1;
                    next_ip = target;
                }
                PackedOpcode::CallExt | PackedOpcode::CallExtOnly | PackedOpcode::CallExtLast => {
                    let arity_u16 = tail_pair.map_or(instruction.source() as u16, |p| p.0);
                    let arity = u32::from(arity_u16);
                    let import_index = tail_pair.map_or(instruction.target(), |p| p.2 as usize);
                    let is_tail = opcode != PackedOpcode::CallExt;
                    if dispatch_trace_enabled
                        || call_trace_frontier_armed
                        || !has_code_server
                        || !burst_call_idle
                    {
                        return Ok(executed);
                    }
                    let Some(import) = active_mod.call_import_by_index(import_index) else {
                        return Ok(executed);
                    };
                    let route_word = import.route();
                    if (route_word & import_route::SCOPED_RELATIONSHIP_CALL != 0
                        || route_word
                            == import_route::ImportRoute::Intercept(
                                import_route::InterceptId::Send,
                            )
                            .encode())
                        && !is_tail
                        && proc_call_idle
                        && mod_state.literal_vm_matches
                        && let Some(scope) = terms.as_deref_mut()
                    {
                        let call = if let Some(index) =
                            import_route::ImportRoute::scoped_relationship_index(route_word)
                        {
                            self.packed_relationship_call_index(scope, active_borrow, *ip, index)
                                .map(|bif| PackedProcessCall::Relationship {
                                    bif,
                                    arity: arity_u16,
                                })
                        } else if route_word
                            == import_route::ImportRoute::Intercept(import_route::InterceptId::Send)
                                .encode()
                        {
                            self.packed_send_call(scope, active_borrow, *ip, arity_u16)
                        } else {
                            None
                        };
                        if let Some(call) = call {
                            if let Some((ret_ip, caller_y_top, caller_stack_words)) =
                                top_intra_frame.take()
                            {
                                self.process.push_intra_return_frame_values(
                                    ret_ip,
                                    caller_y_top,
                                    caller_stack_words,
                                );
                            }
                            if *y_scrub_pending {
                                *y_scrub_pending = false;
                                self.process.scrub_unrestorable_y_tail();
                            }
                            let (next, succeeded) = self.run_packed_process_call(
                                scope,
                                active_borrow,
                                *ip,
                                call,
                                fcalls,
                                steps,
                            )?;
                            *ip = next;
                            // The canonical postlude has already consumed this
                            // call's action. A successful nonmoving body keeps
                            // this exact module and scope available; errors and
                            // newly armed controls retain the ordinary restart.
                            if !succeeded
                                || alloc_slot.pressure()
                                || self.process.gates.bits() != 0
                                || self.process.selected_call_trace.is_some()
                                || self.process.debugger_entry_pending()
                                || !active_borrow.same_owner(self.cur_module.owner())
                            {
                                return Ok(true);
                            }
                            non_nil_x_bound = self.process.x_regs.len();
                            executed = true;
                            #[cfg(feature = "test-observability")]
                            dispatch_observation::note_packed_process_call_continuation();
                            continue;
                        }
                    }
                    if route_word != 1 {
                        enum PackedSpecialImport {
                            PersistentGet,
                            ProcessReverse(dreamvm_process::ProcessBifIndex, u32),
                            Ets(u8),
                            StaticBif(BifRef, dreamvm_bif_erlang::SelectedInlineStatelessBif),
                        }
                        let special = match import_route::ImportRoute::decode(route_word) {
                            import_route::ImportRoute::Intercept(
                                import_route::InterceptId::PersistentGet,
                            ) => Some(PackedSpecialImport::PersistentGet),
                            import_route::ImportRoute::Ets(kind @ 1..=4) => {
                                Some(PackedSpecialImport::Ets(kind))
                            }
                            import_route::ImportRoute::Process(index, _)
                                if arity == 2 && mod_state.literal_vm_matches =>
                            {
                                self.proc_ctx.as_deref().and_then(|ctx| {
                                    let index =
                                        ctx.process_bif_table.selected_index(index as usize)?;
                                    let entry = ctx.process_bif_table.entry_view(index.slot())?;
                                    if (entry.module, entry.function, entry.arity)
                                        != ("lists", "reverse", 2)
                                        || entry.native_impl != "dreamvm-bif-lists"
                                    {
                                        return None;
                                    }
                                    // Only fixed cost rows can bypass their cost callback.
                                    let raw = match entry.selected_cost_model {
                                        dreamvm_bif_traits::BifCostModel::Constant(raw) => raw,
                                        _ => return None,
                                    };
                                    Some(PackedSpecialImport::ProcessReverse(index, raw))
                                })
                            }
                            import_route::ImportRoute::Static(bif)
                                if mod_state.literal_vm_matches =>
                            {
                                use dreamvm_bif_erlang::SelectedInlineStatelessBif as Inline;
                                self.bif_table
                                    .selected_inline_stateless_bif(bif)
                                    .filter(|inline| {
                                        matches!(
                                            inline,
                                            Inline::ListsReverse2
                                                | Inline::Phash2Arity1
                                                | Inline::Phash2Arity2
                                        )
                                    })
                                    .map(|inline| PackedSpecialImport::StaticBif(bif, inline))
                            }
                            _ => None,
                        };
                        let Some(special) = special else {
                            return Ok(executed);
                        };
                        if self.process.resident_operand.is_some()
                            || (is_tail && (!proc_call_idle || return_trace_enabled))
                        {
                            return Ok(executed);
                        };
                        if is_tail && top_intra_frame.is_none() {
                            let len = self.process.call_stack.len();
                            if len == 0 {
                                return Ok(executed);
                            }
                            let frame = &self.process.call_stack[len - 1];
                            if frame.return_attachment.is_some()
                                || frame.native_caller.is_some()
                                || matches!(
                                    frame.return_ip,
                                    APPLY_FUN_RETURN_SENTINEL | TAIL_TRACE_RETURN_SENTINEL
                                )
                            {
                                return Ok(executed);
                            }
                            #[cfg(feature = "scoped-transaction-jit")]
                            if frame.transaction_caller {
                                return Ok(executed);
                            }
                        }
                        let Some(scope) = terms.as_deref_mut() else {
                            return Ok(executed);
                        };
                        if scope.is_bin_vheap_full() {
                            return Ok(executed);
                        }
                        let (force_gc, received_fragment_words) =
                            self.proc_ctx.as_deref_mut().map_or((false, 0), |ctx| {
                                ctx.resident_ops
                                    .actor_force_gc_or_received_fragment_words(&self.process.pid)
                            });
                        if force_gc || received_fragment_words != 0 {
                            return Ok(executed);
                        }
                        if self.process.x_regs.is_empty() {
                            return Ok(executed);
                        }
                        let mut trial_fcalls = *fcalls - 1;
                        let mut trial_virt = self.process.virtual_reduction_adjustment;
                        let result_word = match special {
                            PackedSpecialImport::ProcessReverse(index, raw) => {
                                let table = self
                                    .proc_ctx
                                    .as_deref()
                                    .expect("qualified process table")
                                    .process_bif_table;
                                let mut charge = Self::scale_inline_bif_reductions(
                                    table.external_call_body_cost(index, raw),
                                );
                                if is_tail
                                    && table.saved_call_dispatch(index)
                                        == Some(dreamvm_bif_erlang::SavedCallDispatch::Ordinary)
                                {
                                    charge =
                                        charge.saturating_add(Self::scale_inline_bif_reductions(
                                            StandardCost::cost(&Instruction::Return),
                                        ));
                                }
                                trial_fcalls = trial_fcalls.saturating_sub(charge);
                                let Some(&list) = self.process.x_regs.first() else {
                                    return Ok(executed);
                                };
                                let Some(&tail) = self.process.x_regs.get(1) else {
                                    return Ok(executed);
                                };
                                scope
                                    .try_alloc_reverse_list_with_slot(alloc_slot, list, tail, 39)
                                    .ok()
                                    .flatten()
                            }
                            PackedSpecialImport::PersistentGet => self
                                .try_packed_persistent_term_get_with_scope(
                                    scope,
                                    &mut immediate_domain_qualified,
                                    arity,
                                ),
                            PackedSpecialImport::Ets(inline_kind) => self
                                .try_packed_ets_point_read_with_scope(
                                    scope,
                                    &mut immediate_domain_qualified,
                                    inline_kind,
                                    arity,
                                    &mut trial_fcalls,
                                    &mut trial_virt,
                                ),
                            PackedSpecialImport::StaticBif(bif, inline_bif) => self
                                .try_packed_static_bif_with_scope(
                                    &proof,
                                    scope,
                                    alloc_slot,
                                    bif,
                                    inline_bif,
                                    arity,
                                    is_tail,
                                    &mut trial_fcalls,
                                ),
                        };
                        let Some(word) = result_word else {
                            return Ok(executed);
                        };
                        if let Some((_, dealloc, _)) = tail_pair {
                            self.process.deallocate_frame_with_slot(
                                alloc_slot,
                                usize::from(dealloc),
                                true,
                                y_scrub_pending,
                            );
                        }
                        self.process.x_regs[0] = word;
                        if non_nil_x_bound == 0 {
                            non_nil_x_bound = 1;
                        }
                        *fcalls = trial_fcalls;
                        self.process.virtual_reduction_adjustment = trial_virt;
                        if is_tail {
                            if let Some((return_ip, caller_y_top, caller_stack_words)) =
                                top_intra_frame.take()
                            {
                                next_ip = return_ip;
                                self.process.y_top = caller_y_top;
                                self.process
                                    .restore_stack_words_with_slot(alloc_slot, caller_stack_words);
                                *y_scrub_pending = true;
                            } else {
                                let len = self.process.call_stack.len();
                                let frame = &self.process.call_stack[len - 1];
                                let return_ip = frame.return_ip;
                                let caller_y_top = frame.caller_y_top;
                                let caller_stack_words = frame.caller_stack_words;
                                if frame.return_module.is_none() {
                                    self.process.call_stack.truncate(len - 1);
                                } else {
                                    self.finish_cross_module_packed_return(
                                        initial_module,
                                        initial_plain,
                                        initial_lit_vm,
                                        initial_small_ready,
                                        &mut mod_state,
                                        saved_initial_lit_slot,
                                        peer_import_cache,
                                        peer_owner_slot,
                                        &mut other_borrow,
                                    );
                                    active_borrow = match mod_state.selection {
                                        PackedModuleSelection::Initial => initial_module,
                                        PackedModuleSelection::PeerCache => {
                                            match peer_import_cache.as_ref() {
                                                Some(entry) => &entry.dispatch_borrow,
                                                None => return Ok(executed),
                                            }
                                        }
                                        PackedModuleSelection::Other => {
                                            match other_borrow.as_ref() {
                                                Some(borrow) => borrow,
                                                None => return Ok(executed),
                                            }
                                        }
                                    };
                                    active_mod = active_borrow.activated_module();
                                    coverage_instrumented = active_mod.is_coverage_instrumented();
                                    bytecode = active_mod.bytecode();
                                    insns = bytecode.instructions();
                                }
                                next_ip = return_ip;
                                self.process.y_top = caller_y_top;
                                self.process
                                    .restore_stack_words_with_slot(alloc_slot, caller_stack_words);
                                *y_scrub_pending = true;
                            }
                        }
                        if scope.is_bin_vheap_full() {
                            if tail_pair.is_some() {
                                *steps += 1;
                                #[cfg(feature = "test-observability")]
                                {
                                    dispatch_observation::note_instruction();
                                    dispatch_observation::note_packed_instruction();
                                }
                            }
                            *ip = next_ip;
                            *steps += 1;
                            #[cfg(feature = "test-observability")]
                            {
                                dispatch_observation::note_instruction();
                                dispatch_observation::note_packed_instruction();
                            }
                            if let Some((ret_ip, caller_y_top, caller_stack_words)) =
                                top_intra_frame.take()
                            {
                                self.process.push_intra_return_frame_values(
                                    ret_ip,
                                    caller_y_top,
                                    caller_stack_words,
                                );
                            }
                            if *y_scrub_pending {
                                *y_scrub_pending = false;
                                self.process.scrub_unrestorable_y_tail();
                            }
                            self.process.ip = next_ip;
                            self.process.fcalls = *fcalls;
                            self.record_saved_otp_context_switch(next_ip);
                            self.save_dispatch_module();
                            return Err(self.record_stop(InterpError::InstructionService {
                                resume_ip: next_ip,
                            }));
                        }
                        check_pressure = true;
                        check_postlude = true;
                    } else {
                        let import_ptr = core::ptr::from_ref(import) as usize;
                        let epoch_before = self.process.code_load_epoch().load();
                        if !import.native_resolution_is_warm(epoch_before)
                            || active_mod.link_directory().is_admission_suspended()
                        {
                            return Ok(executed);
                        }
                        if let Some(same_hit) = mod_state
                            .same_mod_import
                            .as_ref()
                            .filter(|c| c.import_ptr == import_ptr && c.epoch == epoch_before)
                            .map(|c| c.entry_ip)
                            && self.process.code_load_epoch().load() == epoch_before
                        {
                            if let Some((_, dealloc, _)) = tail_pair {
                                self.process.deallocate_frame_with_slot(
                                    alloc_slot,
                                    usize::from(dealloc),
                                    true,
                                    y_scrub_pending,
                                );
                            }
                            if !is_tail {
                                let new_frame =
                                    (next_ip, self.process.y_top, self.process.stack_words);
                                if let Some((prev_ip, prev_y_top, prev_stack_words)) =
                                    top_intra_frame.replace(new_frame)
                                {
                                    self.process.push_intra_return_frame_values(
                                        prev_ip,
                                        prev_y_top,
                                        prev_stack_words,
                                    );
                                }
                            } else {
                                self.clear_packed_tail_x_regs(
                                    usize::from(arity_u16),
                                    &mut non_nil_x_bound,
                                );
                            }
                            self.process.record_saved_otp_arity_u16(arity_u16);
                            *fcalls -= 1;
                            next_ip = same_hit;
                        } else if let Some(peer_hit_ip) = peer_import_cache
                            .as_ref()
                            .filter(|c| c.import_ptr == import_ptr && c.epoch == epoch_before)
                            .map(|c| c.entry_ip)
                            && peer_owner_slot.as_ref().is_some_and(|(ptr, _)| {
                                Some(*ptr) == peer_import_cache.as_ref().map(|c| c.target_mod_ptr)
                            })
                            && self.process.code_load_epoch().load() == epoch_before
                        {
                            if let Some((prev_ip, prev_y_top, prev_stack_words)) =
                                top_intra_frame.take()
                            {
                                self.process.push_intra_return_frame_values(
                                    prev_ip,
                                    prev_y_top,
                                    prev_stack_words,
                                );
                            }
                            if let Some((_, dealloc, _)) = tail_pair {
                                self.process.deallocate_frame_with_slot(
                                    alloc_slot,
                                    usize::from(dealloc),
                                    true,
                                    y_scrub_pending,
                                );
                            }
                            let (_, target_owner) = peer_owner_slot
                                .take()
                                .expect("verified peer owner slot above");
                            let cache_ref = peer_import_cache
                                .as_ref()
                                .expect("verified peer cache above");
                            if matches!(mod_state.selection, PackedModuleSelection::Initial) {
                                saved_initial_lit_slot = mod_state.literal_slot;
                            }
                            if is_tail {
                                self.enter_tail_module(target_owner);
                                self.clear_packed_tail_x_regs(
                                    usize::from(arity_u16),
                                    &mut non_nil_x_bound,
                                );
                            } else {
                                let caller = self.cur_module.replace(target_owner);
                                self.process.push_plain_return_frame(next_ip, Some(caller));
                            }
                            mod_state = PackedBurstModuleState {
                                selection: PackedModuleSelection::PeerCache,
                                plain_local_entries: cache_ref.plain_local_entries,
                                literal_vm_matches: cache_ref.literal_vm_matches,
                                small_arithmetic_ready: cache_ref.small_arithmetic_ready,
                                literal_slot: None,
                                terminal_cache: [(peer_hit_ip, arity), (usize::MAX, u32::MAX)],
                                same_mod_import: None,
                            };
                            active_borrow = &cache_ref.dispatch_borrow;
                            active_mod = active_borrow.activated_module();
                            coverage_instrumented = active_mod.is_coverage_instrumented();
                            bytecode = active_mod.bytecode();
                            insns = bytecode.instructions();
                            self.process.record_saved_otp_arity_u16(arity_u16);
                            *fcalls -= 1;
                            next_ip = peer_hit_ip;
                        } else {
                            if let Some((prev_ip, prev_y_top, prev_stack_words)) =
                                top_intra_frame.take()
                            {
                                self.process.push_intra_return_frame_values(
                                    prev_ip,
                                    prev_y_top,
                                    prev_stack_words,
                                );
                            }
                            let Some(resolved_ip) = self.try_cold_packed_call_ext(
                                proc_call_idle,
                                import_index,
                                import_ptr,
                                epoch_before,
                                arity,
                                next_ip,
                                is_tail,
                                tail_pair.map(|p| usize::from(p.1)),
                                alloc_slot,
                                y_scrub_pending,
                                initial_mod_ptr,
                                &mut mod_state,
                                &mut saved_initial_lit_slot,
                                peer_import_cache,
                                peer_owner_slot,
                                &mut non_nil_x_bound,
                            ) else {
                                return Ok(executed);
                            };
                            active_borrow = match mod_state.selection {
                                PackedModuleSelection::Initial => initial_module,
                                PackedModuleSelection::PeerCache => {
                                    match peer_import_cache.as_ref() {
                                        Some(entry) => &entry.dispatch_borrow,
                                        None => return Ok(executed),
                                    }
                                }
                                PackedModuleSelection::Other => match other_borrow.as_ref() {
                                    Some(borrow) => borrow,
                                    None => return Ok(executed),
                                },
                            };
                            active_mod = active_borrow.activated_module();
                            coverage_instrumented = active_mod.is_coverage_instrumented();
                            bytecode = active_mod.bytecode();
                            insns = bytecode.instructions();
                            *fcalls -= 1;
                            next_ip = resolved_ip;
                        }
                    }
                }
                PackedOpcode::MakeFun3 => {
                    if !mod_state.small_arithmetic_ready
                        || !mod_state.literal_vm_matches
                        || self.process.resident_operand.is_some()
                        || self.process.resident_writable_construction.is_some()
                    {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    if *y_scrub_pending {
                        if let Some((prev_ip, prev_y_top, prev_stack_words)) =
                            top_intra_frame.take()
                        {
                            self.process.push_intra_return_frame_values(
                                prev_ip,
                                prev_y_top,
                                prev_stack_words,
                            );
                        }
                        *y_scrub_pending = false;
                        self.process.scrub_unrestorable_y_tail();
                    }
                    if !self.try_packed_make_fun3(
                        active_mod,
                        bytecode,
                        scope,
                        &mut mod_state.literal_slot,
                        instruction.source(),
                        &mut non_nil_x_bound,
                    ) {
                        return Ok(executed);
                    }
                    check_pressure = true;
                }
                PackedOpcode::CallFun => {
                    let (arity, fun_reg, dealloc) = instruction.call_fun_operands();
                    if !mod_state.plain_local_entries
                        || dispatch_trace_enabled
                        || !has_code_server
                        || !burst_call_idle
                        || self.process.cold.as_opt().is_some_and(|cold| {
                            cold.pending_callable_admission.is_some()
                                || cold.pending_resident_exception_materialization.is_some()
                        })
                    {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    if let Some((prev_ip, prev_y_top, prev_stack_words)) = top_intra_frame.take() {
                        self.process.push_intra_return_frame_values(
                            prev_ip,
                            prev_y_top,
                            prev_stack_words,
                        );
                    }
                    let Some(entry_ip) = self.try_packed_call_fun(
                        active_mod,
                        scope,
                        alloc_slot,
                        arity,
                        fun_reg,
                        dealloc,
                        next_ip,
                        &mut non_nil_x_bound,
                    ) else {
                        return Ok(executed);
                    };
                    if dealloc.is_some() {
                        *y_scrub_pending = true;
                    }
                    *fcalls -= 1;
                    next_ip = entry_ip;
                }
                PackedOpcode::Return => {
                    if !proc_call_idle || return_trace_enabled {
                        return Ok(executed);
                    }
                    if let Some((return_ip, caller_y_top, caller_stack_words)) =
                        top_intra_frame.take()
                    {
                        next_ip = return_ip;
                        self.process.y_top = caller_y_top;
                        self.process
                            .restore_stack_words_with_slot(alloc_slot, caller_stack_words);
                        *y_scrub_pending = true;
                        *fcalls -= 1;
                        check_pressure = true;
                    } else {
                        let len = self.process.call_stack.len();
                        if len == 0 {
                            return Ok(executed);
                        }
                        let frame = &self.process.call_stack[len - 1];
                        if frame.return_attachment.is_some()
                            || frame.native_caller.is_some()
                            || matches!(
                                frame.return_ip,
                                APPLY_FUN_RETURN_SENTINEL | TAIL_TRACE_RETURN_SENTINEL
                            )
                        {
                            return Ok(executed);
                        }
                        #[cfg(feature = "scoped-transaction-jit")]
                        if frame.transaction_caller {
                            return Ok(executed);
                        }
                        let return_ip = frame.return_ip;
                        let caller_y_top = frame.caller_y_top;
                        let caller_stack_words = frame.caller_stack_words;
                        if frame.return_module.is_none() {
                            self.process.call_stack.truncate(len - 1);
                        } else {
                            self.finish_cross_module_packed_return(
                                initial_module,
                                initial_plain,
                                initial_lit_vm,
                                initial_small_ready,
                                &mut mod_state,
                                saved_initial_lit_slot,
                                peer_import_cache,
                                peer_owner_slot,
                                &mut other_borrow,
                            );
                            active_borrow = match mod_state.selection {
                                PackedModuleSelection::Initial => initial_module,
                                PackedModuleSelection::PeerCache => {
                                    match peer_import_cache.as_ref() {
                                        Some(entry) => &entry.dispatch_borrow,
                                        None => return Ok(executed),
                                    }
                                }
                                PackedModuleSelection::Other => match other_borrow.as_ref() {
                                    Some(borrow) => borrow,
                                    None => return Ok(executed),
                                },
                            };
                            active_mod = active_borrow.activated_module();
                            coverage_instrumented = active_mod.is_coverage_instrumented();
                            bytecode = active_mod.bytecode();
                            insns = bytecode.instructions();
                        }
                        next_ip = return_ip;
                        self.process.y_top = caller_y_top;
                        self.process
                            .restore_stack_words_with_slot(alloc_slot, caller_stack_words);
                        *y_scrub_pending = true;
                        *fcalls -= 1;
                        check_pressure = true;
                    }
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
                    if !alloc_slot
                        .snapshot_capacity(0)
                        .is_some_and(|capacity| capacity.request_fits(need))
                    {
                        return Ok(executed);
                    }
                    self.process.record_gc_live(live as u32);
                    if opcode != PackedOpcode::TestHeap {
                        self.process.open_y_frame_with_slot(alloc_slot, stack);
                    }
                    check_pressure = true;
                }
                PackedOpcode::Jump => next_ip = instruction.target(),
                PackedOpcode::Deallocate => {
                    self.process.deallocate_frame_with_slot(
                        alloc_slot,
                        instruction.source(),
                        instruction.source_atomic(),
                        y_scrub_pending,
                    );
                    if executed
                        && !debugger_entry_pending
                        && !coverage_instrumented
                        && *steps + 1 < SLOT_STEP_CAP - 1
                        && mod_state.plain_local_entries
                        && burst_call_idle
                        && let Some(&next_insn) = insns.get(next_ip)
                        && next_insn.opcode() == PackedOpcode::CallOnly
                    {
                        let arity_u16 = next_insn.source() as u16;
                        let arity = u32::from(arity_u16);
                        let target = next_insn.target();
                        if Self::packed_target_is_terminal_cached(
                            native_probe,
                            self.cur_module.owner(),
                            target,
                            arity,
                            &mut mod_state.terminal_cache,
                        ) {
                            self.clear_packed_tail_x_regs(
                                usize::from(arity_u16),
                                &mut non_nil_x_bound,
                            );
                            self.process.record_saved_otp_arity_u16(arity_u16);
                            *fcalls -= 1;
                            next_ip = target;
                            *steps += 1;
                            #[cfg(feature = "test-observability")]
                            {
                                dispatch_observation::note_instruction();
                                dispatch_observation::note_packed_instruction();
                            }
                        }
                    }
                }
                PackedOpcode::Bif0 => {
                    if !mod_state.small_arithmetic_ready || self.process.resident_operand.is_some()
                    {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref() else {
                        return Ok(executed);
                    };
                    if !self.try_packed_bif0(
                        bytecode,
                        scope,
                        instruction.source(),
                        &mut self_pid_word,
                        &mut non_nil_x_bound,
                    ) {
                        return Ok(executed);
                    }
                }
                PackedOpcode::Bif1 => {
                    if !mod_state.small_arithmetic_ready
                        || self.process.resident_operand.is_some()
                        || self.process.yielding_bif.is_some()
                    {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    match self.try_packed_bif1(
                        &proof,
                        active_mod,
                        bytecode,
                        scope,
                        mod_state.literal_vm_matches,
                        &mut mod_state.literal_slot,
                        *fcalls,
                        &mut immediate_domain_qualified,
                        &mut bool_words,
                        &mut undefined_word,
                        &mut non_nil_x_bound,
                        instruction.source(),
                    ) {
                        Some((None, next_fcalls)) => *fcalls = next_fcalls,
                        Some((Some(fail_ip), next_fcalls)) => {
                            *fcalls = next_fcalls;
                            next_ip = fail_ip;
                        }
                        None => return Ok(executed),
                    }
                }
                PackedOpcode::Arithmetic2 | PackedOpcode::GcArithmetic2 => {
                    let destination = instruction.arithmetic_destination();
                    if !self.packed_destination_exists(destination)
                        || !mod_state.small_arithmetic_ready
                        || self.process.resident_operand.is_some()
                        || self.process.yielding_bif.is_some()
                    {
                        return Ok(executed);
                    }
                    let bif = instruction.arithmetic_bif();
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    let kind = if bif == last_arith_bif {
                        last_arith_kind
                    } else {
                        let resolved = self.bif_table.selected_packed_bif2_kind(bif);
                        last_arith_bif = bif;
                        last_arith_kind = resolved;
                        resolved
                    };
                    match kind {
                        Some(dreamvm_bif_erlang::SelectedPackedBif2Kind::SmallArithmetic(
                            operator,
                        )) => {
                            if let (Some(left), Some(right)) = (
                                self.packed_arithmetic_small(
                                    &proof,
                                    bytecode,
                                    mod_state.literal_vm_matches,
                                    instruction,
                                    false,
                                ),
                                self.packed_arithmetic_small(
                                    &proof,
                                    bytecode,
                                    mod_state.literal_vm_matches,
                                    instruction,
                                    true,
                                ),
                            ) && let Some(value) =
                                evaluate_selected_small_arithmetic(operator, left, right)
                                && let Ok(word) = scope.small(value)
                            {
                                if opcode == PackedOpcode::GcArithmetic2 {
                                    self.process.record_gc_live(instruction.arithmetic_live());
                                }
                                self.publish_packed_register_tracked(
                                    destination,
                                    word,
                                    &mut non_nil_x_bound,
                                );
                            } else {
                                let direct_op = match operator {
                                    dreamvm_bif_erlang::SelectedSmallArithmeticOperator::Add => {
                                        dreamvm_term::DirectBinaryArithOp::Add
                                    }
                                    dreamvm_bif_erlang::SelectedSmallArithmeticOperator::Subtract => {
                                        dreamvm_term::DirectBinaryArithOp::Sub
                                    }
                                    dreamvm_bif_erlang::SelectedSmallArithmeticOperator::Multiply => {
                                        dreamvm_term::DirectBinaryArithOp::Mul
                                    }
                                    _ => return Ok(executed),
                                };
                                let (Some(left_word), Some(right_word)) = (
                                    self.packed_arithmetic_word(
                                        scope,
                                        bytecode,
                                        mod_state.literal_vm_matches,
                                        instruction,
                                        false,
                                    ),
                                    self.packed_arithmetic_word(
                                        scope,
                                        bytecode,
                                        mod_state.literal_vm_matches,
                                        instruction,
                                        true,
                                    ),
                                ) else {
                                    return Ok(executed);
                                };
                                let Ok(Some((word, constructed_words))) = scope
                                    .try_eval_binary_arithmetic_with_slot(
                                        alloc_slot, direct_op, left_word, right_word,
                                    )
                                else {
                                    return Ok(executed);
                                };
                                if opcode == PackedOpcode::GcArithmetic2 {
                                    self.process.record_gc_live(instruction.arithmetic_live());
                                }
                                self.publish_packed_register_tracked(
                                    destination,
                                    word,
                                    &mut non_nil_x_bound,
                                );
                                if constructed_words > 0 {
                                    check_pressure = true;
                                }
                            }
                        }
                        Some(dreamvm_bif_erlang::SelectedPackedBif2Kind::Inline(
                            dreamvm_bif_erlang::SelectedPackedInlineBif::Element2,
                        )) => {
                            let Some(index) = self.packed_arithmetic_small(
                                &proof,
                                bytecode,
                                mod_state.literal_vm_matches,
                                instruction,
                                false,
                            ) else {
                                return Ok(executed);
                            };
                            if index < 1 {
                                return Ok(executed);
                            }
                            let Ok(zero_based) = usize::try_from(index - 1) else {
                                return Ok(executed);
                            };
                            let Some(tuple_word) = self.packed_arithmetic_word(
                                scope,
                                bytecode,
                                mod_state.literal_vm_matches,
                                instruction,
                                true,
                            ) else {
                                return Ok(executed);
                            };
                            let mut output = self.process.nil_word;
                            if scope.project_tuple_element_into(tuple_word, zero_based, &mut output)
                                != Ok(true)
                            {
                                return Ok(executed);
                            }
                            if opcode == PackedOpcode::GcArithmetic2 {
                                self.process.record_gc_live(instruction.arithmetic_live());
                            }
                            self.publish_packed_register_tracked(
                                destination,
                                output,
                                &mut non_nil_x_bound,
                            );
                        }
                        Some(dreamvm_bif_erlang::SelectedPackedBif2Kind::Inline(
                            inline_eq @ (dreamvm_bif_erlang::SelectedPackedInlineBif::EqExact2
                            | dreamvm_bif_erlang::SelectedPackedInlineBif::NeExact2),
                        )) => {
                            let (Some(left_word), Some(right_word)) = (
                                self.packed_arithmetic_word(
                                    scope,
                                    bytecode,
                                    mod_state.literal_vm_matches,
                                    instruction,
                                    false,
                                ),
                                self.packed_arithmetic_word(
                                    scope,
                                    bytecode,
                                    mod_state.literal_vm_matches,
                                    instruction,
                                    true,
                                ),
                            ) else {
                                return Ok(executed);
                            };
                            let Some((t_word, f_word)) =
                                self.resolve_packed_bool_words(scope, &mut bool_words)
                            else {
                                return Ok(executed);
                            };
                            let eq = if Self::packed_exact_immediate(
                                left_word,
                                false,
                                scope,
                                &mut immediate_domain_qualified,
                            ) && Self::packed_exact_immediate(
                                right_word,
                                false,
                                scope,
                                &mut immediate_domain_qualified,
                            ) {
                                left_word == right_word
                            } else {
                                let Ok(Ok(res)) = scope.exact_equal_words(left_word, right_word)
                                else {
                                    return Ok(executed);
                                };
                                immediate_domain_qualified = true;
                                res
                            };
                            let passed = if inline_eq
                                == dreamvm_bif_erlang::SelectedPackedInlineBif::EqExact2
                            {
                                eq
                            } else {
                                !eq
                            };
                            if opcode == PackedOpcode::GcArithmetic2 {
                                self.process.record_gc_live(instruction.arithmetic_live());
                            }
                            self.publish_packed_register_tracked(
                                destination,
                                if passed { t_word } else { f_word },
                                &mut non_nil_x_bound,
                            );
                        }
                        Some(other_kind) => {
                            if !self.try_packed_arithmetic2_other(
                                &proof,
                                bytecode,
                                scope,
                                mod_state.literal_vm_matches,
                                &mut immediate_domain_qualified,
                                &mut bool_words,
                                &mut non_nil_x_bound,
                                opcode == PackedOpcode::GcArithmetic2,
                                destination,
                                instruction,
                                other_kind,
                            ) {
                                return Ok(executed);
                            }
                        }
                        None => return Ok(executed),
                    }
                }
                PackedOpcode::Bif2 => {
                    if !mod_state.small_arithmetic_ready
                        || self.process.resident_operand.is_some()
                        || self.process.yielding_bif.is_some()
                    {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    match self.try_packed_bif2(
                        &proof,
                        active_mod,
                        bytecode,
                        scope,
                        mod_state.literal_vm_matches,
                        &mut mod_state.literal_slot,
                        &mut immediate_domain_qualified,
                        &mut bool_words,
                        &mut non_nil_x_bound,
                        instruction.source(),
                    ) {
                        Some(None) => {}
                        Some(Some(fail_ip)) => next_ip = fail_ip,
                        None => return Ok(executed),
                    }
                }
                PackedOpcode::Send => {
                    if !proc_call_idle
                        || !burst_call_idle
                        || dispatch_trace_enabled
                        || self.process.selected_send.is_some()
                        || self.process.resident_operand.is_some()
                    {
                        return Ok(executed);
                    }
                    let Some(generation) = self.process.next_selected_send_generation else {
                        return Ok(executed);
                    };
                    if vm_registries.is_none_or(|vm| vm.has_active_message_trace_sessions()) {
                        return Ok(executed);
                    }
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    let (Some(&target_word), Some(&msg_word)) =
                        (self.process.x_regs.first(), self.process.x_regs.get(1))
                    else {
                        return Ok(executed);
                    };
                    let decoded = dreamvm_term::execution_word_proof().classify(target_word);
                    let alias = match decoded {
                        Ok(dreamvm_term::DecodedExecutionWord::LocalPid { id, .. })
                            if id < (1 << 28) =>
                        {
                            if !Self::ensure_packed_domain_qualified(
                                target_word,
                                scope,
                                &mut immediate_domain_qualified,
                            ) {
                                return Ok(executed);
                            }
                            None
                        }
                        Ok(
                            dreamvm_term::DecodedExecutionWord::Direct(_)
                            | dreamvm_term::DecodedExecutionWord::External(_),
                        ) => {
                            let Ok(Some(reference)) = scope.with_term_ref(target_word, |value| {
                                value.with_ordinary_ref(Clone::clone).ok().flatten()
                            }) else {
                                return Ok(executed);
                            };
                            Some(reference)
                        }
                        _ => return Ok(executed),
                    };
                    let Some(ctx) = self.proc_ctx.as_deref_mut() else {
                        return Ok(executed);
                    };
                    let target = if let Some(alias) = &alias {
                        dreamvm_process::FittingOwnerLocalSendTarget::Alias(alias)
                    } else {
                        let Ok(dreamvm_term::DecodedExecutionWord::LocalPid { id, serial }) =
                            decoded
                        else {
                            unreachable!("the qualified non-alias retains its original PID fields")
                        };
                        let domain = ctx.services.identity_domain();
                        let rebound = self
                            .scratch_send_pid
                            .as_mut()
                            .is_some_and(|pid| pid.rebind_internal_in_domain(domain, id, serial));
                        if !rebound {
                            let Some(pid) = Pid::try_from_internal_domain(domain, id, serial)
                            else {
                                return Ok(executed);
                            };
                            self.scratch_send_pid = Some(pid);
                        }
                        dreamvm_process::FittingOwnerLocalSendTarget::Pid(
                            self.scratch_send_pid
                                .as_ref()
                                .expect("the qualified PID is rebound"),
                        )
                    };
                    let (outcome, copy_debit) = ctx
                        .resident_ops
                        .try_fitting_owner_local_send_with_scope(scope, target, msg_word, false);
                    #[cfg(feature = "test-observability")]
                    if alias.is_some()
                        && copy_debit.is_some()
                        && matches!(
                            outcome,
                            dreamvm_process::FittingOwnerLocalEffectResult::Published
                                | dreamvm_process::FittingOwnerLocalEffectResult::PublishedStop
                        )
                    {
                        dispatch_observation::note_packed_alias_send();
                    }
                    match (outcome, copy_debit) {
                        (dreamvm_process::FittingOwnerLocalEffectResult::Miss, None) => {
                            return Ok(executed);
                        }
                        (
                            dreamvm_process::FittingOwnerLocalEffectResult::Published,
                            Some(debit),
                        ) => {
                            self.process.next_selected_send_generation = generation
                                .get()
                                .checked_add(1)
                                .and_then(core::num::NonZeroU64::new);
                            self.process.x_regs[0] = msg_word;
                            if non_nil_x_bound == 0 {
                                non_nil_x_bound = 1;
                            }
                            let debit_i32 = debit.min(i32::MAX as u32) as i32;
                            self.process.fcalls = (*fcalls - 1).saturating_sub(debit_i32);
                            self.process
                                .charge_virtual_reductions(dreamvm_bif_erlang::SEND_COST);
                            *fcalls = self.process.fcalls;
                            check_pressure = true;
                            check_postlude = true;
                        }
                        (
                            dreamvm_process::FittingOwnerLocalEffectResult::PublishedStop,
                            Some(debit),
                        ) => {
                            self.process.next_selected_send_generation = generation
                                .get()
                                .checked_add(1)
                                .and_then(core::num::NonZeroU64::new);
                            self.process.x_regs[0] = msg_word;
                            let debit_i32 = debit.min(i32::MAX as u32) as i32;
                            self.process.fcalls = (*fcalls - 1).saturating_sub(debit_i32);
                            self.process
                                .charge_virtual_reductions(dreamvm_bif_erlang::SEND_COST);
                            *fcalls = self.process.fcalls;
                            *ip = next_ip;
                            *steps += 1;
                            #[cfg(feature = "test-observability")]
                            {
                                dispatch_observation::note_instruction();
                                dispatch_observation::note_packed_instruction();
                            }
                            if let Some((ret_ip, caller_y_top, caller_stack_words)) =
                                top_intra_frame.take()
                            {
                                self.process.push_intra_return_frame_values(
                                    ret_ip,
                                    caller_y_top,
                                    caller_stack_words,
                                );
                            }
                            if *y_scrub_pending {
                                *y_scrub_pending = false;
                                self.process.scrub_unrestorable_y_tail();
                            }
                            self.process.ip = next_ip;
                            self.save_dispatch_module();
                            return Err(
                                self.record_stop(InterpError::Yielded { resume_ip: next_ip })
                            );
                        }
                        (dreamvm_process::FittingOwnerLocalEffectResult::PublishedStop, None) => {
                            return Ok(executed);
                        }
                        _ => unreachable!("a fitting send receipt matches its publication"),
                    }
                }
                PackedOpcode::LoopRec => {
                    if !proc_call_idle
                        || self.process.resident_operand.is_some()
                        || self.process.has_active_resident_receive_candidate()
                    {
                        return Ok(executed);
                    }
                    let dst = instruction.first_register();
                    if !self.packed_destination_exists(dst) {
                        return Ok(executed);
                    }
                    if self.proc_ctx.is_none() {
                        return Ok(executed);
                    }
                    self.process.resident_receive_candidate = None;
                    let Ok(destination) = self.process.reserve_operand_destination(dst) else {
                        return Ok(executed);
                    };
                    let step = {
                        let target = self.process.prepared_operand_destination_slot(destination);
                        let ctx = self
                            .proc_ctx
                            .as_deref_mut()
                            .expect("verified proc_ctx above");
                        ctx.resident_ops.step_exact_current_beam_loop_rec(target)
                    };
                    match step {
                        Ok(dreamvm_process::LoopRecResidentStep::Ready {
                            candidate,
                            charge_fetch,
                        }) => {
                            if charge_fetch {
                                *fcalls = fcalls.saturating_sub(4);
                            }
                            if let Some(candidate) = candidate {
                                if let Register::X(idx) = dst {
                                    let idx = usize::from(idx);
                                    if idx >= non_nil_x_bound {
                                        non_nil_x_bound = idx + 1;
                                    }
                                }
                                self.process.resident_receive_candidate =
                                    Some(ResidentReceiveCandidateHolder::Selected {
                                        candidate,
                                        selection_ip: *ip,
                                    });
                            } else {
                                next_ip = instruction.target();
                            }
                            check_postlude = true;
                        }
                        Ok(dreamvm_process::LoopRecResidentStep::SignalService { .. }) => {
                            if let Some((ret_ip, caller_y_top, caller_stack_words)) =
                                top_intra_frame.take()
                            {
                                self.process.push_intra_return_frame_values(
                                    ret_ip,
                                    caller_y_top,
                                    caller_stack_words,
                                );
                            }
                            if *y_scrub_pending {
                                *y_scrub_pending = false;
                                self.process.scrub_unrestorable_y_tail();
                            }
                            self.process.ip = *ip;
                            self.process.fcalls = *fcalls;
                            self.save_dispatch_module();
                            return Err(
                                self.record_stop(InterpError::ResidentSignalServiceBoundary)
                            );
                        }
                        Err(_) => {
                            if let Some((ret_ip, caller_y_top, caller_stack_words)) =
                                top_intra_frame.take()
                            {
                                self.process.push_intra_return_frame_values(
                                    ret_ip,
                                    caller_y_top,
                                    caller_stack_words,
                                );
                            }
                            if *y_scrub_pending {
                                *y_scrub_pending = false;
                                self.process.scrub_unrestorable_y_tail();
                            }
                            self.process.ip = *ip;
                            self.process.fcalls = *fcalls;
                            self.save_dispatch_module();
                            return Err(
                                self.record_stop(ResidentReceiveFailure::MailboxChanged.into())
                            );
                        }
                    }
                }
                PackedOpcode::LoopRecEnd => {
                    if !proc_call_idle || self.process.resident_operand.is_some() {
                        return Ok(executed);
                    }
                    let Some(ResidentReceiveCandidateHolder::Selected { candidate, .. }) =
                        self.process.resident_receive_candidate.as_ref()
                    else {
                        return Ok(executed);
                    };
                    let Some(ctx) = self.proc_ctx.as_deref_mut() else {
                        return Ok(executed);
                    };
                    if ctx
                        .resident_ops
                        .advance_exact_current_receive_candidate(candidate)
                        .is_err()
                    {
                        if let Some((ret_ip, caller_y_top, caller_stack_words)) =
                            top_intra_frame.take()
                        {
                            self.process.push_intra_return_frame_values(
                                ret_ip,
                                caller_y_top,
                                caller_stack_words,
                            );
                        }
                        if *y_scrub_pending {
                            *y_scrub_pending = false;
                            self.process.scrub_unrestorable_y_tail();
                        }
                        self.process.ip = *ip;
                        self.process.fcalls = *fcalls;
                        self.save_dispatch_module();
                        return Err(self.record_stop(ResidentReceiveFailure::MailboxChanged.into()));
                    }
                    self.process.resident_receive_candidate = None;
                    *fcalls -= 1;
                    next_ip = instruction.target();
                    check_postlude = true;
                }
                PackedOpcode::RemoveMessage => {
                    if !proc_call_idle || self.process.resident_operand.is_some() {
                        return Ok(executed);
                    }
                    let Some(ResidentReceiveCandidateHolder::Selected {
                        candidate,
                        selection_ip,
                    }) = self.process.resident_receive_candidate.as_ref()
                    else {
                        return Ok(executed);
                    };
                    let Some(scope) = terms.as_deref_mut() else {
                        return Ok(executed);
                    };
                    let Some(ctx) = self.proc_ctx.as_deref_mut() else {
                        return Ok(executed);
                    };
                    let request = ResidentReceiveRemovalRequest {
                        generation: candidate.generation(),
                        selection_ip: *selection_ip,
                        resume_ip: *ip,
                        _thread_bound: core::marker::PhantomData,
                    };
                    let removal = ctx
                        .resident_ops
                        .try_remove_tokenless_current_receive_with_scope(scope, candidate);
                    if !removal.is_removed() {
                        return Ok(executed);
                    }
                    self.process.ip = *ip;
                    self.process.finish_resident_receive_removal(request);
                    if !removal.is_no_gc_pressure() || scope.is_bin_vheap_full() {
                        let observation =
                            dreamvm_process::ProcessHeapObservation::from_gc(scope.observation());
                        if ctx.resident_ops.actor_gc_desired(
                            &self.process.pid,
                            &observation,
                            self.process.stack_words,
                        ) {
                            self.process.fcalls = *fcalls;
                            self.process.bump_leave_reductions(5);
                            *fcalls = self.process.fcalls;
                        }
                    }
                    check_postlude = true;
                }
                PackedOpcode::ColdIr => return Ok(executed),
            }
            if tail_pair.is_some() {
                *steps += 1;
                #[cfg(feature = "test-observability")]
                {
                    dispatch_observation::note_instruction();
                    dispatch_observation::note_packed_instruction();
                }
            }
            *ip = next_ip;
            *steps += 1;
            #[cfg(feature = "test-observability")]
            {
                dispatch_observation::note_instruction();
                dispatch_observation::note_packed_instruction();
            }
            if !executed || check_postlude {
                executed = true;
                self.finish_successful_instruction_postlude_packed(
                    *ip,
                    *fcalls,
                    y_scrub_pending,
                    top_intra_frame,
                )?;
            }
            if check_pressure && alloc_slot.pressure() {
                return Ok(true);
            }
        }
    }
}

#[inline]
fn evaluate_packed_small_shift(
    operator: dreamvm_bif_erlang::SelectedPackedShiftOperator,
    left: i64,
    right: i64,
) -> Option<i64> {
    use dreamvm_bif_erlang::SelectedPackedShiftOperator as Shift;
    let effective_left_shift = match operator {
        Shift::ShiftLeft => right,
        Shift::ShiftRight => right.checked_neg()?,
    };
    if effective_left_shift == 0 {
        return Some(left);
    }
    if effective_left_shift > 0 {
        if effective_left_shift >= 60 {
            return (left == 0).then_some(0);
        }
        let shifted = i128::from(left) << (effective_left_shift as u32);
        return (i128::from(dreamvm_term::fixnum::FIXNUM_MIN)
            ..=i128::from(dreamvm_term::fixnum::FIXNUM_MAX))
            .contains(&shifted)
            .then_some(shifted as i64);
    }
    let right_shift = effective_left_shift.unsigned_abs();
    if right_shift >= 60 {
        Some(if left < 0 { -1 } else { 0 })
    } else {
        Some(left >> (right_shift as u32))
    }
}

impl Dispatcher<'_, '_, '_> {
    /// Qualify the exact builtin before the original call can execute. Port
    /// monitor families and inactive references retain their canonical intercept.
    #[inline(never)]
    fn packed_relationship_call_index(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        module: &ExecutionModuleDispatchBorrow,
        ip: usize,
        index: u32,
    ) -> Option<dreamvm_process::ProcessBifIndex> {
        if !self.packed_process_call_is_idle(scope, module) {
            return None;
        }
        let Instruction::CallExt { dest, .. } = module.instructions.get(ip)? else {
            return None;
        };
        let ctx = self.proc_ctx.as_deref_mut()?;
        if dest.process_bif_index().is_some_and(|hint| hint != index) {
            return None;
        }
        let index = ctx.process_bif_table.selected_index(index as usize)?;
        let kind = ctx.process_bif_table.scoped_relationship_call(index)?;
        let &first = self.process.x_regs.first()?;
        match kind {
            dreamvm_bif_erlang::process::ScopedRelationshipCall::Monitor => {
                let process = scope
                    .with_term_ref(first, |value| {
                        value
                            .as_atom()
                            .ok()
                            .flatten()
                            .is_some_and(|atom| atom.as_str() == "process")
                    })
                    .ok()?;
                process.then_some(index)
            }
            dreamvm_bif_erlang::process::ScopedRelationshipCall::Demonitor => {
                let reference = scope
                    .with_term_ref(first, |value| {
                        value.with_ordinary_ref(Clone::clone).ok().flatten()
                    })
                    .ok()??;
                ctx.resident_ops
                    .has_outgoing_monitor(&self.process.pid, &reference)
                    .then_some(index)
            }
        }
    }

    fn packed_process_call_is_idle(
        &mut self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        module: &ExecutionModuleDispatchBorrow,
    ) -> bool {
        !scope.is_encode_fenced()
            && module.same_owner(self.cur_module.owner())
            && self.selected_call_trace_is_idle()
            && !dreamvm_bif_erlang::breakpoint::any_breakpoint_active()
            && !dreamvm_bif_erlang::debugger::attached()
            && self
                .proc_ctx
                .as_deref_mut()
                .is_some_and(|ctx| !ctx.resident_ops.exact_current_has_pending_signal())
    }

    fn packed_send_call(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        module: &ExecutionModuleDispatchBorrow,
        ip: usize,
        arity: u16,
    ) -> Option<PackedProcessCall> {
        if !matches!(arity, 2 | 3)
            || dispatch_trace::send_enabled()
            || self.process.selected_send.is_some()
            || !self.packed_process_call_is_idle(scope, module)
        {
            return None;
        }
        let Instruction::CallExt { dest, .. } = module.instructions.get(ip)? else {
            return None;
        };
        if dest.arity != u32::from(arity) {
            return None;
        }
        if module.atom(dest.module).atom().as_str() != "erlang" {
            return None;
        }
        let function = match module.atom(dest.function).atom().as_str() {
            "send" => "send",
            "!" if arity == 2 => "!",
            _ => return None,
        };
        let word = *self.process.x_regs.first()?;
        let process_target = scope
            .with_term_ref(word, |value| {
                value.with_pid(|_| ()).ok().flatten().is_some()
                    || value.with_ordinary_ref(|_| ()).ok().flatten().is_some()
            })
            .ok()?;
        process_target.then_some(PackedProcessCall::Send { function, arity })
    }

    /// Invoke and settle the original non-tail call under the existing scope.
    /// A handoff ends that loan before the scheduler consumes its owned result.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn run_packed_process_call(
        &mut self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        module: &ExecutionModuleDispatchBorrow,
        ip: usize,
        call: PackedProcessCall,
        fcalls: &mut i32,
        steps: &mut u32,
    ) -> Result<(usize, bool), DispatchStop> {
        let arity = match call {
            PackedProcessCall::Relationship { arity, .. }
            | PackedProcessCall::Send { arity, .. } => arity,
        };
        let instruction = module
            .instructions
            .get(ip)
            .expect("qualified original CallExt");
        let cost = self.selected_instruction_cost(instruction, module, ip);
        let before = *fcalls;
        self.process.ip = ip;
        self.process.fcalls = before.saturating_sub(cost as i32);
        *steps += 1;
        #[cfg(feature = "test-observability")]
        {
            dispatch_observation::note_instruction();
            dispatch_observation::note_packed_instruction();
            match call {
                PackedProcessCall::Relationship { .. } => {
                    dispatch_observation::note_scoped_relationship_call()
                }
                PackedProcessCall::Send { .. } => dispatch_observation::note_scoped_external_send(),
            }
        }
        let outcome = {
            let _caught = dreamvm_resources::CaughtDispatch::new();
            #[cfg(feature = "test-observability")]
            let _native_boundary_scope = {
                let Instruction::CallExt { dest, .. } = instruction else {
                    unreachable!("the scoped call retains its original non-tail source")
                };
                observe_external_callsite(
                    self.process,
                    module,
                    ip,
                    dest,
                    ResidentStatelessBifSite::CallExt,
                    false,
                    usize::from(arity),
                )
            };
            match call {
                PackedProcessCall::Relationship { bif, .. } => self
                    .dispatch_direct_process_bif_x_prefix_with_scope(
                        bif,
                        ResidentStatelessBifSite::CallExt,
                        Register::X(0),
                        Label::NO_FAIL,
                        false,
                        module.shared_dispatch_borrow(),
                        usize::from(arity),
                        None,
                        Some(scope),
                    ),
                PackedProcessCall::Send { function, .. } => self
                    .try_intercept_send_with_scope(
                        "erlang",
                        function,
                        u32::from(arity),
                        false,
                        DispatchSite::CallExt,
                        Some(scope),
                    )
                    .expect("an exact send intercept retains its original body"),
            }
        };
        let succeeded = matches!(&outcome, Ok(DispatchStep::Continue));
        *fcalls = self.process.fcalls;
        let next_ip = self.process.ip;
        match self.finish_original_instruction(
            outcome, module, next_ip, *fcalls, before, cost, *steps, false, false, false, None,
        ) {
            Ok(DispatchInstructionOutcome::Continue {
                ip,
                fcalls: remaining,
            }) => {
                *fcalls = remaining;
                Ok((ip, succeeded))
            }
            Ok(DispatchInstructionOutcome::Finished(_)) => {
                unreachable!("a non-tail process call retains its original caller")
            }
            Err(error) => Err(self.record_stop(error)),
        }
    }

    #[inline]
    fn compute_packed_plain_local_entries(&self, module: &ActivatedExecutionModule) -> bool {
        module.plain_local_entries(|name| {
            !Self::module_may_intercept(name)
                && !matches!(name, "code" | "erts_internal")
                && !self.bif_table.has_local_native_module(name)
        })
    }

    #[inline]
    fn resolve_packed_literal_slot(
        module: &ActivatedExecutionModule,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        cached: &mut Option<Option<u32>>,
    ) -> Option<u32> {
        if let Some(entry) = *cached {
            return entry;
        }
        let resolved = module
            .resident_literal_area()
            .and_then(|area| scope.bound_literal_area_slot(area));
        *cached = Some(resolved);
        resolved
    }

    #[inline]
    fn resolve_packed_bool_words(
        &self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        cached: &mut Option<(ExecutionWord, ExecutionWord)>,
    ) -> Option<(ExecutionWord, ExecutionWord)> {
        if let Some(words) = *cached {
            return Some(words);
        }
        let atom_table = self.proc_ctx.as_ref()?.atom_table;
        let pair = if let (Some(t), Some(f)) = (atom_table.cached_true(), atom_table.cached_false())
        {
            (scope.atom(t).ok()?, scope.atom(f).ok()?)
        } else {
            let t = atom_table.existing("true")?;
            let f = atom_table.existing("false")?;
            (scope.atom(&t).ok()?, scope.atom(&f).ok()?)
        };
        *cached = Some(pair);
        Some(pair)
    }

    #[inline]
    fn resolve_packed_undefined_word(
        &self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        cached: &mut Option<ExecutionWord>,
    ) -> Option<ExecutionWord> {
        if let Some(word) = *cached {
            return Some(word);
        }
        let atom_table = self.proc_ctx.as_ref()?.atom_table;
        let word = if let Some(u) = atom_table.cached_undefined() {
            scope.atom(u).ok()?
        } else {
            let u = atom_table.existing("undefined")?;
            scope.atom(&u).ok()?
        };
        *cached = Some(word);
        Some(word)
    }

    // Keep the canonical large error and operand scratch outside the hot loop.
    #[inline(never)]
    fn try_packed_map_update(
        &mut self,
        module: &ExecutionModuleDispatchBorrow,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        resume_ip: usize,
    ) -> Option<crate::resident::stateless_prepare::FittingMapUpdate> {
        if self.process.resident_operand.is_some()
            || self.process.resident_lexical_semantic.identity().is_some()
            || !self.proc_ctx.as_ref().is_some_and(|ctx| {
                ctx.lexical_semantics.as_ref().is_none_or(|semantic| {
                    semantic.workspace.is_clear() && !semantic.workspace.has_instruction_barrier()
                })
            })
        {
            return None;
        }
        let instruction = module.instructions.get(resume_ip)?;
        let (operation, fail, source, destination, pairs) = match instruction {
            Instruction::PutMapAssoc {
                fail,
                src,
                dst,
                pairs,
                ..
            } => (ResidentMapUpdateOperation::Assoc, *fail, src, *dst, pairs),
            Instruction::PutMapExact {
                fail,
                src,
                dst,
                pairs,
                ..
            } => (ResidentMapUpdateOperation::Exact, *fail, src, *dst, pairs),
            _ => return None,
        };
        self.process
            .put_map_in_scope(
                operation,
                fail,
                source,
                destination,
                pairs,
                module,
                scope,
                resume_ip,
            )
            .ok()
            .flatten()
    }

    #[inline(never)]
    fn try_packed_put_medium_tuple(
        &self,
        module: &ActivatedExecutionModule,
        bytecode: &ActivatedBytecode,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        alloc_slot: dreamvm_gc::YoungAllocSlot<'_>,
        literal_slot: &mut Option<Option<u32>>,
        sources: &[PackedValueSource],
    ) -> Result<Option<ProcessWord>, dreamvm_term::RegionSetTermBuildRejection> {
        let mut buf = [self.process.nil_word; 16];
        for (dst_slot, &source) in buf.iter_mut().zip(sources.iter()) {
            let Some(word) = self.packed_value_word(module, bytecode, scope, literal_slot, source)
            else {
                return Ok(None);
            };
            *dst_slot = word;
        }
        scope.alloc_tuple_with_slot(alloc_slot, &buf[..sources.len()])
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_packed_static_bif_with_scope(
        &self,
        proof: &dreamvm_term::ExecutionWordProof,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        alloc_slot: dreamvm_gc::YoungAllocSlot<'_>,
        bif: BifRef,
        inline_bif: dreamvm_bif_erlang::SelectedInlineStatelessBif,
        arity: u32,
        is_tail: bool,
        trial_fcalls: &mut i32,
    ) -> Option<ProcessWord> {
        use dreamvm_bif_erlang::SelectedInlineStatelessBif as Inline;
        let (word, raw_reds) = match (inline_bif, arity) {
            (Inline::ListsReverse2, 2) => {
                let list_word = *self.process.x_regs.first()?;
                let tail_word = *self.process.x_regs.get(1)?;
                let word = scope
                    .try_alloc_reverse_list_with_slot(alloc_slot, list_word, tail_word, 39)
                    .ok()
                    .flatten()?;
                (word, self.bif_table.external_call_body_cost(bif, 1))
            }
            (Inline::Phash2Arity1, 1) => {
                let term_word = *self.process.x_regs.first()?;
                let hash = scope.try_phash2_direct(term_word)?;
                let word = scope.small(i64::from(hash & ((1_u32 << 27) - 1))).ok()?;
                (word, self.bif_table.external_call_body_cost(bif, 0))
            }
            (Inline::Phash2Arity2, 2) => {
                let term_word = *self.process.x_regs.first()?;
                let range_word = *self.process.x_regs.get(1)?;
                let range = proof
                    .try_small(range_word)
                    .filter(|&r| (1..=(1_i64 << 32)).contains(&r))?
                    as u64;
                let hash = scope.try_phash2_direct(term_word)?;
                let val = if range == (1_u64 << 32) {
                    u64::from(hash)
                } else {
                    u64::from(hash) % range
                };
                let word = scope.small(val as i64).ok()?;
                (word, self.bif_table.external_call_body_cost(bif, 0))
            }
            _ => return None,
        };
        let mut charge = Self::scale_inline_bif_reductions(raw_reds);
        if is_tail
            && self.bif_table.saved_call_dispatch(bif)
                == Some(dreamvm_bif_erlang::SavedCallDispatch::Ordinary)
        {
            charge = charge.saturating_add(Self::scale_inline_bif_reductions(StandardCost::cost(
                &Instruction::Return,
            )));
        }
        *trial_fcalls = trial_fcalls.saturating_sub(charge);
        Some(word)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_packed_map_lookup(
        &mut self,
        module: &ActivatedExecutionModule,
        bytecode: &ActivatedBytecode,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        literal_slot: &mut Option<Option<u32>>,
        index: usize,
        domain_qualified: &mut bool,
        non_nil_x_bound: &mut usize,
    ) -> Option<Option<usize>> {
        let dreamvm_code_server::PackedMapLookupView { desc, keys, dsts } =
            bytecode.map_lookup(index)?;
        if let Some(dst_regs) = dsts {
            for &reg in dst_regs {
                if !self.packed_destination_exists(reg) {
                    return None;
                }
            }
        }
        let map_word = self.packed_value_word(module, bytecode, scope, literal_slot, desc.src)?;
        let mut values = [self.process.nil_word; 32];
        let want_values = dsts.is_some();
        match keys {
            dreamvm_code_server::PackedMapLookupKeys::Immediates(imm_keys) => {
                let out_slice = dsts.map(|regs| &mut values[..regs.len()]);
                match scope.flat_map_lookup_immediates(map_word, imm_keys, out_slice) {
                    Ok(dreamvm_term::FlatMapImmediateLookup::Matched) => {
                        *domain_qualified = true;
                        if let Some(dst_regs) = dsts {
                            for (&reg, &val) in dst_regs.iter().zip(values.iter()) {
                                self.publish_packed_register_tracked(reg, val, non_nil_x_bound);
                            }
                        }
                        return Some(None);
                    }
                    Ok(dreamvm_term::FlatMapImmediateLookup::Absent { matched_prefix })
                        if desc.fail != u32::MAX =>
                    {
                        *domain_qualified = true;
                        if let Some(dst_regs) = dsts {
                            for (&reg, &val) in dst_regs[..matched_prefix]
                                .iter()
                                .zip(values[..matched_prefix].iter())
                            {
                                self.publish_packed_register_tracked(reg, val, non_nil_x_bound);
                            }
                        }
                        return Some(Some(desc.fail as usize));
                    }
                    _ => {}
                }
                let mut matched_prefix = 0_usize;
                for (i, &imm_key) in imm_keys.iter().enumerate() {
                    match scope.exact_map_lookup_bounded(
                        map_word,
                        dreamvm_term::DirectMapProbeKey::Resident(imm_key),
                        want_values,
                    ) {
                        dreamvm_term::DirectMapLookupOutcome::Matched(val_opt) => {
                            if let Some(val) = val_opt {
                                values[i] = val;
                            }
                            matched_prefix += 1;
                        }
                        dreamvm_term::DirectMapLookupOutcome::Absent if desc.fail != u32::MAX => {
                            *domain_qualified = true;
                            if let Some(dst_regs) = dsts {
                                for (&reg, &val) in dst_regs[..matched_prefix]
                                    .iter()
                                    .zip(values[..matched_prefix].iter())
                                {
                                    self.publish_packed_register_tracked(reg, val, non_nil_x_bound);
                                }
                            }
                            return Some(Some(desc.fail as usize));
                        }
                        _ => return None,
                    }
                }
                *domain_qualified = true;
                if let Some(dst_regs) = dsts {
                    for (&reg, &val) in dst_regs.iter().zip(values.iter()) {
                        self.publish_packed_register_tracked(reg, val, non_nil_x_bound);
                    }
                }
                Some(None)
            }
            dreamvm_code_server::PackedMapLookupKeys::Sources(src_keys) => {
                let mut matched_prefix = 0_usize;
                for (i, &key_src) in src_keys.iter().enumerate() {
                    let probe =
                        self.packed_map_probe_key(module, bytecode, scope, literal_slot, key_src)?;
                    match scope.exact_map_lookup_bounded(map_word, probe, want_values) {
                        dreamvm_term::DirectMapLookupOutcome::Matched(val_opt) => {
                            if let Some(val) = val_opt {
                                values[i] = val;
                            }
                            matched_prefix += 1;
                        }
                        dreamvm_term::DirectMapLookupOutcome::Absent if desc.fail != u32::MAX => {
                            *domain_qualified = true;
                            if let Some(dst_regs) = dsts {
                                for (&reg, &val) in dst_regs[..matched_prefix]
                                    .iter()
                                    .zip(values[..matched_prefix].iter())
                                {
                                    self.publish_packed_register_tracked(reg, val, non_nil_x_bound);
                                }
                            }
                            return Some(Some(desc.fail as usize));
                        }
                        _ => return None,
                    }
                }
                *domain_qualified = true;
                if let Some(dst_regs) = dsts {
                    for (&reg, &val) in dst_regs.iter().zip(values.iter()) {
                        self.publish_packed_register_tracked(reg, val, non_nil_x_bound);
                    }
                }
                Some(None)
            }
        }
    }

    #[inline(never)]
    fn try_packed_put_large_tuple(
        &self,
        module: &ActivatedExecutionModule,
        bytecode: &ActivatedBytecode,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        alloc_slot: dreamvm_gc::YoungAllocSlot<'_>,
        literal_slot: &mut Option<Option<u32>>,
        sources: &[PackedValueSource],
    ) -> Result<Option<ProcessWord>, dreamvm_term::RegionSetTermBuildRejection> {
        let mut words = Vec::new();
        if words.try_reserve_exact(sources.len()).is_err() {
            return Ok(None);
        }
        for &source in sources {
            let Some(word) = self.packed_value_word(module, bytecode, scope, literal_slot, source)
            else {
                return Ok(None);
            };
            words.push(word);
        }
        scope.alloc_tuple_with_slot(alloc_slot, &words)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_packed_update_record(
        &mut self,
        module: &ActivatedExecutionModule,
        bytecode: &ActivatedBytecode,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        alloc_slot: dreamvm_gc::YoungAllocSlot<'_>,
        literal_slot: &mut Option<Option<u32>>,
        index: usize,
        non_nil_x_bound: &mut usize,
    ) -> Option<ProcessWord> {
        let (desc, fields) = bytecode.record_update(index)?;
        if !self.packed_destination_exists(desc.dst) {
            return None;
        }
        let src_word = self.packed_value_word(module, bytecode, scope, literal_slot, desc.src)?;
        let word = if fields.len() <= 16 {
            let mut updates = [(0_usize, self.process.nil_word); 16];
            for (slot, &(field_idx, val_src)) in updates.iter_mut().zip(fields.iter()) {
                let val_word =
                    self.packed_value_word(module, bytecode, scope, literal_slot, val_src)?;
                *slot = (field_idx as usize, val_word);
            }
            scope
                .try_alloc_tuple_update_direct_with_slot(
                    alloc_slot,
                    src_word,
                    desc.size as usize,
                    &updates[..fields.len()],
                )
                .ok()
                .flatten()?
        } else {
            let mut updates = Vec::new();
            updates.try_reserve_exact(fields.len()).ok()?;
            for &(field_idx, val_src) in fields {
                let val_word =
                    self.packed_value_word(module, bytecode, scope, literal_slot, val_src)?;
                updates.push((field_idx as usize, val_word));
            }
            scope
                .try_alloc_tuple_update_direct_with_slot(
                    alloc_slot,
                    src_word,
                    desc.size as usize,
                    &updates,
                )
                .ok()
                .flatten()?
        };
        self.publish_packed_register_tracked(desc.dst, word, non_nil_x_bound);
        Some(word)
    }

    #[inline(never)]
    fn try_packed_make_fun3(
        &mut self,
        module: &ActivatedExecutionModule,
        bytecode: &ActivatedBytecode,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        literal_slot: &mut Option<Option<u32>>,
        index: usize,
        non_nil_x_bound: &mut usize,
    ) -> bool {
        let Some((desc, env_sources)) = bytecode.make_fun3(index) else {
            return false;
        };
        if !self.packed_destination_exists(desc.dst) || env_sources.len() > 32 {
            return false;
        }
        let (Some(mod_atom), Some(fun_atom)) =
            (module.atom(desc.module), module.atom(desc.function))
        else {
            return false;
        };
        let mut env_buf = [self.process.nil_word; 32];
        for (slot, &source) in env_buf.iter_mut().zip(env_sources.iter()) {
            let Some(word) = self.packed_value_word(module, bytecode, scope, literal_slot, source)
            else {
                return false;
            };
            *slot = word;
        }
        let ir = module.module();
        let new_uniq = match ir.metadata.source_identity {
            dreamvm_loader::BeamSourceIdentity::RawBeam(_) => Some(ir.metadata.md5),
            dreamvm_loader::BeamSourceIdentity::Synthetic => None,
        };
        let input = dreamvm_term::LocalFunAllocationInput {
            module: mod_atom.clone(),
            function: fun_atom.clone(),
            creator: self.process.pid.fun_creator_anchor(),
            env: &env_buf[..env_sources.len()],
            new_uniq,
            arity: desc.arity,
            fun_label: desc.fun_label,
            index: desc.index,
            old_index: desc.old_index,
            old_uniq: desc.old_uniq,
        };
        let Ok(Some(word)) = scope.try_alloc_local_fun(input) else {
            return false;
        };
        self.publish_packed_register_tracked(desc.dst, word, non_nil_x_bound);
        true
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_packed_call_fun(
        &mut self,
        active_mod: &ActivatedExecutionModule,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        alloc_slot: dreamvm_gc::YoungAllocSlot<'_>,
        arity: u32,
        fun_reg: Register,
        dealloc: Option<u16>,
        return_ip: usize,
        non_nil_x_bound: &mut usize,
    ) -> Option<usize> {
        let fun_word = self.packed_register_word(fun_reg)?;
        let metadata = scope
            .with_term_ref(fun_word, |term| term.fun_metadata())
            .ok()?
            .ok()??;
        if metadata.kind() != dreamvm_term::FunKind::Local || metadata.arity() != arity {
            return None;
        }
        let running = self.cur_module.owner();
        if !running.is_current_module(metadata.module().atom())
            || !running.module().owns_local_fun(metadata.new_uniq())
        {
            return None;
        }
        let fun_label = if metadata.fun_label() != u32::MAX {
            metadata.fun_label()
        } else {
            let digest = *metadata.new_uniq()?;
            active_mod
                .module()
                .resolve_wire_lambda(metadata.index(), arity, digest)?
                .fun_label
        };
        let entry_ip = *active_mod.module().label_offsets.get(&Label(fun_label))?;
        let arity_usize = arity as usize;
        let env_len = metadata.environment_len();
        let env_top = arity_usize.checked_add(env_len)?;
        if env_top > 0 && !self.process.ensure_x(env_top - 1) {
            return None;
        }
        if scope
            .project_fun_environment_into(fun_word, &mut self.process.x_regs[arity_usize..env_top])
            != Ok(true)
        {
            return None;
        }
        if env_top > *non_nil_x_bound {
            *non_nil_x_bound = env_top;
        }
        if let Some(words) = dealloc {
            let words = usize::from(words);
            self.process.retire_atomic_tail_y_slots(words);
            self.process.y_top = self.process.y_top.saturating_sub(words);
            self.process.stack_words = self.process.stack_words.saturating_sub(words + 1);
            alloc_slot.set_stack_words(self.process.stack_words);
        } else {
            self.process.push_plain_return_frame(return_ip, None);
        }
        self.process
            .record_saved_otp_argument_register_count(arity_usize);
        Some(entry_ip)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_cold_packed_call_ext(
        &mut self,
        proc_call_idle: bool,
        import_index: usize,
        import_ptr: usize,
        epoch_before: u64,
        arity: u32,
        return_ip: usize,
        is_tail: bool,
        tail_dealloc: Option<usize>,
        alloc_slot: dreamvm_gc::YoungAllocSlot<'_>,
        y_scrub_pending: &mut bool,
        initial_mod_ptr: usize,
        mod_state: &mut PackedBurstModuleState,
        saved_initial_lit_slot: &mut Option<Option<u32>>,
        peer_import_cache: &mut Option<PackedPeerImportCache>,
        peer_owner_slot: &mut Option<(usize, ExecutionModuleOwner)>,
        non_nil_x_bound: &mut usize,
    ) -> Option<usize> {
        let same_entry_ip = self.cur_module.owner().callable_lease().and_then(|lease| {
            let import = self
                .cur_module
                .owner()
                .activated_module()
                .call_import_by_index(import_index)?;
            import.export().entry_for_current(lease)
        });
        if let Some(entry_ip) = same_entry_ip {
            if !mod_state.plain_local_entries
                || !self.packed_owner_call_is_plain(
                    proc_call_idle,
                    self.cur_module.owner(),
                    entry_ip,
                    arity,
                    &mut mod_state.terminal_cache,
                )
            {
                return None;
            }
            if self.process.code_load_epoch().load() == epoch_before {
                mod_state.same_mod_import = Some(PackedSameModImportCache {
                    import_ptr,
                    epoch: epoch_before,
                    entry_ip,
                });
            }
            if let Some(dealloc) = tail_dealloc {
                self.process
                    .deallocate_frame_with_slot(alloc_slot, dealloc, true, y_scrub_pending);
            }
            if !is_tail {
                self.process.push_plain_return_frame(return_ip, None);
            } else {
                self.clear_packed_tail_x_regs(arity as usize, non_nil_x_bound);
            }
            self.process
                .record_saved_otp_argument_register_count(arity as usize);
            return Some(entry_ip);
        }

        let (lease, entry_ip) = self
            .cur_module
            .owner()
            .activated_module()
            .call_import_by_index(import_index)?
            .export()
            .admit()?;
        let target_owner = ExecutionModuleOwner::callable(lease);
        if Arc::ptr_eq(&self.cur_module.owner().record, &target_owner.record) {
            return None;
        }
        let target_act = target_owner.activated_module();
        let target_plain = self.compute_packed_plain_local_entries(target_act);
        let mut target_terminal = [(usize::MAX, u32::MAX); 2];
        if !target_plain
            || !self.packed_owner_call_is_plain(
                proc_call_idle,
                &target_owner,
                entry_ip,
                arity,
                &mut target_terminal,
            )
        {
            self.cold_admitted_peer_import =
                Some((import_ptr, epoch_before, entry_ip, target_owner));
            return None;
        }
        let target_mod_ptr = core::ptr::from_ref(target_act) as usize;
        let target_lit_vm = self
            .proc_ctx
            .as_ref()
            .is_some_and(|ctx| target_act.belongs_to_vm(ctx.services.identity_domain()));
        let target_borrow = target_owner.dispatch_borrow();

        if matches!(mod_state.selection, PackedModuleSelection::Initial) {
            *saved_initial_lit_slot = mod_state.literal_slot;
        }
        if let Some(dealloc) = tail_dealloc {
            self.process
                .deallocate_frame_with_slot(alloc_slot, dealloc, true, y_scrub_pending);
        }
        if is_tail {
            self.enter_tail_module(target_owner);
            self.clear_packed_tail_x_regs(arity as usize, non_nil_x_bound);
        } else {
            let caller = self.cur_module.replace(target_owner);
            self.process
                .push_plain_return_frame(return_ip, Some(caller));
        }
        let target_small_ready = self.selected_small_arithmetic_ready();
        if target_mod_ptr == initial_mod_ptr {
            *mod_state = PackedBurstModuleState {
                selection: PackedModuleSelection::Initial,
                plain_local_entries: target_plain,
                literal_vm_matches: target_lit_vm,
                small_arithmetic_ready: target_small_ready,
                literal_slot: *saved_initial_lit_slot,
                terminal_cache: target_terminal,
                same_mod_import: None,
            };
        } else {
            *peer_owner_slot = None;
            *peer_import_cache = Some(PackedPeerImportCache {
                import_ptr,
                target_mod_ptr,
                epoch: epoch_before,
                entry_ip,
                plain_local_entries: target_plain,
                literal_vm_matches: target_lit_vm,
                small_arithmetic_ready: target_small_ready,
                dispatch_borrow: target_borrow,
            });
            *mod_state = PackedBurstModuleState {
                selection: PackedModuleSelection::PeerCache,
                plain_local_entries: target_plain,
                literal_vm_matches: target_lit_vm,
                small_arithmetic_ready: target_small_ready,
                literal_slot: None,
                terminal_cache: target_terminal,
                same_mod_import: None,
            };
        }
        self.process
            .record_saved_otp_argument_register_count(arity as usize);
        Some(entry_ip)
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn refresh_packed_module_state_after_return(
        &self,
        initial_module: &ExecutionModuleDispatchBorrow,
        initial_plain: bool,
        initial_lit_vm: bool,
        initial_small_ready: bool,
        mod_state: &mut PackedBurstModuleState,
        saved_initial_lit_slot: Option<Option<u32>>,
        peer_import_cache: &Option<PackedPeerImportCache>,
        other_borrow: &mut Option<ExecutionModuleDispatchBorrow>,
    ) {
        let owner = self.cur_module.owner();
        if initial_module.same_owner(owner) {
            *mod_state = PackedBurstModuleState {
                selection: PackedModuleSelection::Initial,
                plain_local_entries: initial_plain,
                literal_vm_matches: initial_lit_vm,
                small_arithmetic_ready: initial_small_ready,
                literal_slot: saved_initial_lit_slot,
                terminal_cache: [(usize::MAX, u32::MAX); 2],
                same_mod_import: None,
            };
            return;
        }
        if let Some(cache) = peer_import_cache
            .as_ref()
            .filter(|c| cache_matches_owner(c, owner))
        {
            *mod_state = PackedBurstModuleState {
                selection: PackedModuleSelection::PeerCache,
                plain_local_entries: cache.plain_local_entries,
                literal_vm_matches: cache.literal_vm_matches,
                small_arithmetic_ready: cache.small_arithmetic_ready,
                literal_slot: None,
                terminal_cache: [(usize::MAX, u32::MAX); 2],
                same_mod_import: None,
            };
            return;
        }
        let act = owner.activated_module();
        *other_borrow = Some(owner.dispatch_borrow());
        *mod_state = PackedBurstModuleState {
            selection: PackedModuleSelection::Other,
            plain_local_entries: self.compute_packed_plain_local_entries(act),
            literal_vm_matches: self
                .proc_ctx
                .as_ref()
                .is_some_and(|ctx| act.belongs_to_vm(ctx.services.identity_domain())),
            small_arithmetic_ready: self.selected_small_arithmetic_ready(),
            literal_slot: None,
            terminal_cache: [(usize::MAX, u32::MAX); 2],
            same_mod_import: None,
        };
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn evaluate_packed_bif1(
        &self,
        proof: &dreamvm_term::ExecutionWordProof,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        fcalls: &mut i32,
        domain_qualified: &mut bool,
        bool_words: &mut Option<(ExecutionWord, ExecutionWord)>,
        undefined_word: &mut Option<ExecutionWord>,
        bif: dreamvm_term::BifRef,
        src_word: ExecutionWord,
        fail: u32,
    ) -> Option<Result<ExecutionWord, usize>> {
        use dreamvm_bif_erlang::{
            SelectedPackedBif1Kind as Kind, SelectedPackedInlineBif as Inline,
            SelectedUnaryNumericOperator as Unary,
        };
        let fail_jump = || (fail != u32::MAX).then_some(Err(fail as usize));

        match self.bif_table.selected_packed_bif1_kind(bif)? {
            Kind::Inline(inline) => match inline {
                Inline::Not1 => {
                    if !Self::packed_qualified_immediate(src_word, scope, domain_qualified) {
                        if Self::packed_class(src_word, scope, domain_qualified).is_some() {
                            return fail_jump();
                        }
                        return None;
                    }
                    let (t_word, f_word) = self.resolve_packed_bool_words(scope, bool_words)?;
                    if src_word == t_word {
                        Some(Ok(f_word))
                    } else if src_word == f_word {
                        Some(Ok(t_word))
                    } else {
                        fail_jump()
                    }
                }
                Inline::TupleSize1 => {
                    match Self::packed_class(src_word, scope, domain_qualified)? {
                        LexicalTermClass::Tuple { arity } => {
                            let small = i64::try_from(arity).ok()?;
                            scope.small(small).ok().map(Ok)
                        }
                        _ => fail_jump(),
                    }
                }
                Inline::MapSize1 => match Self::packed_class(src_word, scope, domain_qualified)? {
                    LexicalTermClass::Map { pairs } => {
                        let small = i64::try_from(pairs).ok()?;
                        let word = scope.small(small).ok()?;
                        dreamvm_bif_erlang::note_selected_map_size_invocation();
                        Some(Ok(word))
                    }
                    _ => {
                        if fail != u32::MAX {
                            dreamvm_bif_erlang::note_selected_map_size_invocation();
                        }
                        fail_jump()
                    }
                },
                Inline::ByteSize1 | Inline::BitSize1 => {
                    match Self::packed_class(src_word, scope, domain_qualified)? {
                        LexicalTermClass::Binary { bit_len } => {
                            let count = if inline == Inline::ByteSize1 {
                                bit_len.div_ceil(8)
                            } else {
                                bit_len
                            };
                            let small = i64::try_from(count).ok()?;
                            scope.small(small).ok().map(Ok)
                        }
                        _ => fail_jump(),
                    }
                }
                Inline::Hd1 | Inline::Tl1 => {
                    let mut tail = src_word;
                    let mut head = self.process.nil_word;
                    match scope.project_list_cell_into(&mut tail, &mut head) {
                        Ok(dreamvm_term::RegionSetResidentListCell::Cons) => {
                            Some(Ok(if inline == Inline::Hd1 { head } else { tail }))
                        }
                        Ok(_) => fail_jump(),
                        Err(_) => None,
                    }
                }
                Inline::Get1 => {
                    if !Self::packed_qualified_immediate(src_word, scope, domain_qualified) {
                        return None;
                    }
                    let undef = self.resolve_packed_undefined_word(scope, undefined_word)?;
                    if self.process.pdict.used_slots() == 0 {
                        return Some(Ok(undef));
                    }
                    scope
                        .lookup_process_dictionary_immediate(&self.process.pdict, src_word, undef)
                        .ok()
                        .map(Ok)
                }
                Inline::Length1 => {
                    let max_raw = u32::try_from((*fcalls - 2).max(0))
                        .ok()?
                        .saturating_mul(LatencyPolicy::COST_MULTIPLIER_DENOMINATOR)
                        .checked_div(LatencyPolicy::COST_MULTIPLIER_NUMERATOR)?
                        .min(64);
                    let max_cells = ((max_raw as usize) * 16).max(15);
                    let len = scope
                        .with_term_ref(src_word, |term| term.proper_list_len_bounded(max_cells))
                        .ok()?
                        .ok()??;
                    let word = scope.small(i64::try_from(len).ok()?).ok()?;
                    let charge = Self::scale_inline_bif_reductions((len / 16) as u32);
                    if charge > 0 && *fcalls <= charge + 1 {
                        return None;
                    }
                    *fcalls -= charge;
                    *domain_qualified = true;
                    Some(Ok(word))
                }
                _ => None,
            },
            Kind::Unary(unary) => match proof.classify_public(src_word).ok()? {
                dreamvm_term::DecodedExecutionWord::Small(small) => {
                    if !Self::ensure_packed_domain_qualified(src_word, scope, domain_qualified) {
                        return None;
                    }
                    let out = match unary {
                        Unary::UnaryPlus
                        | Unary::Trunc
                        | Unary::Round
                        | Unary::Floor
                        | Unary::Ceil => Some(small),
                        Unary::Negate => small.checked_neg(),
                        Unary::BitNot => Some(!small),
                        Unary::Abs => small.checked_abs(),
                        _ => None,
                    }?;
                    scope.small(out).ok().map(Ok)
                }
                _ => None,
            },
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn evaluate_packed_inline_bif2(
        &self,
        proof: &dreamvm_term::ExecutionWordProof,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        domain_qualified: &mut bool,
        bool_words: &mut Option<(ExecutionWord, ExecutionWord)>,
        inline: dreamvm_bif_erlang::SelectedPackedInlineBif,
        left: ExecutionWord,
        right: ExecutionWord,
        fail: u32,
    ) -> Option<Result<ExecutionWord, usize>> {
        use dreamvm_bif_erlang::SelectedPackedInlineBif as Inline;
        match inline {
            Inline::Element2 => {
                let Ok(dreamvm_term::DecodedExecutionWord::Small(index)) =
                    proof.classify_public(left)
                else {
                    return None;
                };
                if index < 1 {
                    return None;
                }
                let zero_based = usize::try_from(index - 1).ok()?;
                let mut output = self.process.nil_word;
                if scope.project_tuple_element_into(right, zero_based, &mut output) == Ok(true) {
                    Some(Ok(output))
                } else {
                    None
                }
            }
            Inline::EqExact2
            | Inline::NeExact2
            | Inline::Eq2
            | Inline::Ne2
            | Inline::Lt2
            | Inline::Le2
            | Inline::Gt2
            | Inline::Ge2 => {
                let (t_word, f_word) = self.resolve_packed_bool_words(scope, bool_words)?;
                let (op, swap) = match inline {
                    Inline::EqExact2 => (PackedCompareOp::EqExact, false),
                    Inline::NeExact2 => (PackedCompareOp::NeExact, false),
                    Inline::Eq2 => (PackedCompareOp::Eq, false),
                    Inline::Ne2 => (PackedCompareOp::Ne, false),
                    Inline::Lt2 => (PackedCompareOp::Lt, false),
                    Inline::Ge2 => (PackedCompareOp::Ge, false),
                    Inline::Le2 => (PackedCompareOp::Ge, true),
                    Inline::Gt2 => (PackedCompareOp::Lt, true),
                    _ => unreachable!(),
                };
                let (cmp_left, cmp_right) = if swap { (right, left) } else { (left, right) };
                let res = Self::packed_evaluate_compare(
                    proof,
                    scope,
                    domain_qualified,
                    op,
                    cmp_left,
                    cmp_right,
                )?;
                Some(Ok(if res { t_word } else { f_word }))
            }
            Inline::And2 | Inline::Or2 | Inline::Xor2 => {
                if !Self::packed_qualified_immediate(left, scope, domain_qualified)
                    || !Self::packed_qualified_immediate(right, scope, domain_qualified)
                {
                    return None;
                }
                let (t_word, f_word) = self.resolve_packed_bool_words(scope, bool_words)?;
                let l_bool = if left == t_word {
                    true
                } else if left == f_word {
                    false
                } else {
                    return (fail != u32::MAX).then_some(Err(fail as usize));
                };
                let r_bool = if right == t_word {
                    true
                } else if right == f_word {
                    false
                } else {
                    return (fail != u32::MAX).then_some(Err(fail as usize));
                };
                let out = match inline {
                    Inline::And2 => l_bool && r_bool,
                    Inline::Or2 => l_bool || r_bool,
                    _ => l_bool ^ r_bool,
                };
                Some(Ok(if out { t_word } else { f_word }))
            }
            // Compact arithmetic encodings also carry map BIFs. Register
            // keys must reach the same direct HAMT query as ordinary Bif2.
            Inline::IsMapKey2 | Inline::MapGet2 => self.evaluate_packed_map_bif2(
                scope,
                domain_qualified,
                bool_words,
                inline,
                dreamvm_term::DirectMapProbeKey::Resident(left),
                right,
                fail,
            ),
            _ => None,
        }
    }

    #[inline]
    fn packed_evaluate_compare(
        proof: &dreamvm_term::ExecutionWordProof,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        domain_qualified: &mut bool,
        op: PackedCompareOp,
        left: ExecutionWord,
        right: ExecutionWord,
    ) -> Option<bool> {
        match op {
            PackedCompareOp::EqExact | PackedCompareOp::NeExact => {
                if Self::packed_exact_immediate(left, false, scope, domain_qualified)
                    && Self::packed_exact_immediate(right, false, scope, domain_qualified)
                {
                    let eq = left == right;
                    return Some(if op == PackedCompareOp::EqExact {
                        eq
                    } else {
                        !eq
                    });
                }
                let res = Self::packed_compare_compound(scope, op, left, right)?;
                *domain_qualified = true;
                Some(res)
            }
            PackedCompareOp::Eq | PackedCompareOp::Ne => {
                if Self::packed_exact_immediate(left, false, scope, domain_qualified)
                    && Self::packed_exact_immediate(right, false, scope, domain_qualified)
                {
                    let eq = left == right;
                    return Some(if op == PackedCompareOp::Eq { eq } else { !eq });
                }
                let res = Self::packed_compare_compound(scope, op, left, right)?;
                *domain_qualified = true;
                Some(res)
            }
            PackedCompareOp::Lt | PackedCompareOp::Ge => {
                if let (Some(l), Some(r)) = (proof.try_small(left), proof.try_small(right)) {
                    if !Self::ensure_packed_domain_qualified(left, scope, domain_qualified) {
                        return None;
                    }
                    return Some(if op == PackedCompareOp::Lt {
                        l < r
                    } else {
                        l >= r
                    });
                }
                let res = Self::packed_compare_compound(scope, op, left, right)?;
                *domain_qualified = true;
                Some(res)
            }
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn finish_cross_module_packed_return(
        &mut self,
        initial_module: &ExecutionModuleDispatchBorrow,
        initial_plain: bool,
        initial_lit_vm: bool,
        initial_small_ready: bool,
        mod_state: &mut PackedBurstModuleState,
        saved_initial_lit_slot: Option<Option<u32>>,
        peer_import_cache: &Option<PackedPeerImportCache>,
        peer_owner_slot: &mut Option<(usize, ExecutionModuleOwner)>,
        other_borrow: &mut Option<ExecutionModuleDispatchBorrow>,
    ) {
        let mut frame = self.process.pop_plain_return_frame();
        if let Some(caller_owner) = frame.return_module.take() {
            let callee_owner = self.cur_module.replace(caller_owner);
            let callee_ptr = core::ptr::from_ref(callee_owner.activated_module()) as usize;
            if peer_owner_slot.is_none()
                || peer_import_cache
                    .as_ref()
                    .is_some_and(|c| c.target_mod_ptr == callee_ptr)
            {
                *peer_owner_slot = Some((callee_ptr, callee_owner));
            }
            self.refresh_packed_module_state_after_return(
                initial_module,
                initial_plain,
                initial_lit_vm,
                initial_small_ready,
                mod_state,
                saved_initial_lit_slot,
                peer_import_cache,
                other_borrow,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_packed_compare_branch(
        &mut self,
        proof: &dreamvm_term::ExecutionWordProof,
        active_mod: &ActivatedExecutionModule,
        bytecode: &ActivatedBytecode,
        terms: &mut dreamvm_gc::ProcessTermScope<'_>,
        literal_vm_matches: bool,
        literal_slot: &mut Option<Option<u32>>,
        domain_qualified: &mut bool,
        index: usize,
    ) -> Option<Option<usize>> {
        let branch = bytecode.compare_branch(index)?;
        if !literal_vm_matches
            && matches!(
                (branch.left, branch.right),
                (
                    PackedValueSource::Immediate(_) | PackedValueSource::Literal(_),
                    _,
                ) | (
                    _,
                    PackedValueSource::Immediate(_) | PackedValueSource::Literal(_),
                )
            )
        {
            return None;
        }
        let left =
            self.packed_value_word(active_mod, bytecode, terms, literal_slot, branch.left)?;
        let right =
            self.packed_value_word(active_mod, bytecode, terms, literal_slot, branch.right)?;
        let passed =
            Self::packed_evaluate_compare(proof, terms, domain_qualified, branch.op, left, right)?;
        Some((!passed).then_some(branch.fail as usize))
    }

    #[inline(always)]
    fn try_packed_swap(
        &mut self,
        left: Register,
        right: Register,
        non_nil_x_bound: &mut usize,
    ) -> bool {
        if !self.packed_destination_exists(left) || !self.packed_destination_exists(right) {
            return false;
        }
        let (Some(left_word), Some(right_word)) = (
            self.packed_register_word(left),
            self.packed_register_word(right),
        ) else {
            return false;
        };
        self.publish_packed_register_tracked(left, right_word, non_nil_x_bound);
        self.publish_packed_register_tracked(right, left_word, non_nil_x_bound);
        true
    }

    #[inline(never)]
    fn try_packed_init_yregs(
        &mut self,
        bytecode: &ActivatedBytecode,
        target: usize,
        source: usize,
    ) -> bool {
        let Some(registers) = bytecode.init_y_regs(target, source) else {
            return false;
        };
        let nil = self.process.nil_word;
        let y_top = self.process.y_top;
        for &index in registers {
            let index = usize::from(index);
            if index < y_top {
                self.process.y_stack[y_top - 1 - index] = nil;
            }
        }
        true
    }

    #[inline(never)]
    fn try_packed_bif0(
        &mut self,
        bytecode: &ActivatedBytecode,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        index: usize,
        self_pid_word: &mut Option<ExecutionWord>,
        non_nil_x_bound: &mut usize,
    ) -> bool {
        let Some(op) = bytecode.bif0(index) else {
            return false;
        };
        if !op.is_erlang_self || !self.packed_destination_exists(op.dst) {
            return false;
        }
        let Some(ctx) = self.proc_ctx.as_deref() else {
            return false;
        };
        let idx_ok = if op.process_bif_hint != u32::MAX {
            ctx.process_bif_table
                .is_canonical_self_0(op.process_bif_hint as usize)
        } else {
            ctx.process_bif_table
                .lookup("erlang", "self", 0)
                .is_some_and(|idx| ctx.process_bif_table.is_canonical_self_0(idx))
        };
        if !idx_ok {
            return false;
        }
        let pid_word = match *self_pid_word {
            Some(w) => w,
            None => {
                let Ok(w) = scope.local_pid(&self.process.pid) else {
                    return false;
                };
                *self_pid_word = Some(w);
                w
            }
        };
        self.publish_packed_register_tracked(op.dst, pid_word, non_nil_x_bound);
        true
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_packed_bif1(
        &mut self,
        proof: &dreamvm_term::ExecutionWordProof,
        active_mod: &ActivatedExecutionModule,
        bytecode: &ActivatedBytecode,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        literal_vm_matches: bool,
        literal_slot: &mut Option<Option<u32>>,
        mut fcalls: i32,
        domain_qualified: &mut bool,
        bool_words: &mut Option<(ExecutionWord, ExecutionWord)>,
        undefined_word: &mut Option<ExecutionWord>,
        non_nil_x_bound: &mut usize,
        index: usize,
    ) -> Option<(Option<usize>, i32)> {
        let op = bytecode.bif1(index)?;
        if !self.packed_destination_exists(op.dst) {
            return None;
        }
        if !literal_vm_matches
            && matches!(
                op.src,
                PackedValueSource::Immediate(_) | PackedValueSource::Literal(_)
            )
        {
            return None;
        }
        let src_word = self.packed_value_word(active_mod, bytecode, scope, literal_slot, op.src)?;
        match self.evaluate_packed_bif1(
            proof,
            scope,
            &mut fcalls,
            domain_qualified,
            bool_words,
            undefined_word,
            op.bif,
            src_word,
            op.fail,
        )? {
            Ok(result_word) => {
                if op.gc_aware {
                    self.process.record_gc_live(op.live);
                }
                self.publish_packed_register_tracked(op.dst, result_word, non_nil_x_bound);
                Some((None, fcalls))
            }
            Err(fail_ip) => {
                if op.gc_aware {
                    self.process.record_gc_live(op.live);
                }
                Some((Some(fail_ip), fcalls))
            }
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_packed_arithmetic2_other(
        &mut self,
        proof: &dreamvm_term::ExecutionWordProof,
        bytecode: &ActivatedBytecode,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        literal_vm_matches: bool,
        domain_qualified: &mut bool,
        bool_words: &mut Option<(ExecutionWord, ExecutionWord)>,
        non_nil_x_bound: &mut usize,
        gc_aware: bool,
        destination: Register,
        instruction: dreamvm_code_server::PackedInsn,
        kind: dreamvm_bif_erlang::SelectedPackedBif2Kind,
    ) -> bool {
        let result_word = match kind {
            dreamvm_bif_erlang::SelectedPackedBif2Kind::Shift(shift_op) => {
                let (Some(left), Some(right)) = (
                    self.packed_arithmetic_small(
                        proof,
                        bytecode,
                        literal_vm_matches,
                        instruction,
                        false,
                    ),
                    self.packed_arithmetic_small(
                        proof,
                        bytecode,
                        literal_vm_matches,
                        instruction,
                        true,
                    ),
                ) else {
                    return false;
                };
                let Some(value) = evaluate_packed_small_shift(shift_op, left, right) else {
                    return false;
                };
                let Ok(word) = scope.small(value) else {
                    return false;
                };
                word
            }
            dreamvm_bif_erlang::SelectedPackedBif2Kind::Inline(inline_bif) => {
                let (Some(left_word), Some(right_word)) = (
                    self.packed_arithmetic_word(
                        scope,
                        bytecode,
                        literal_vm_matches,
                        instruction,
                        false,
                    ),
                    self.packed_arithmetic_word(
                        scope,
                        bytecode,
                        literal_vm_matches,
                        instruction,
                        true,
                    ),
                ) else {
                    return false;
                };
                let Some(Ok(word)) = self.evaluate_packed_inline_bif2(
                    proof,
                    scope,
                    domain_qualified,
                    bool_words,
                    inline_bif,
                    left_word,
                    right_word,
                    u32::MAX,
                ) else {
                    return false;
                };
                word
            }
            dreamvm_bif_erlang::SelectedPackedBif2Kind::SmallArithmetic(_) => return false,
        };
        if gc_aware {
            self.process.record_gc_live(instruction.arithmetic_live());
        }
        self.publish_packed_register_tracked(destination, result_word, non_nil_x_bound);
        true
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_packed_bif2(
        &mut self,
        proof: &dreamvm_term::ExecutionWordProof,
        active_mod: &ActivatedExecutionModule,
        bytecode: &ActivatedBytecode,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        literal_vm_matches: bool,
        literal_slot: &mut Option<Option<u32>>,
        domain_qualified: &mut bool,
        bool_words: &mut Option<(ExecutionWord, ExecutionWord)>,
        non_nil_x_bound: &mut usize,
        index: usize,
    ) -> Option<Option<usize>> {
        let op = bytecode.bif2(index)?;
        if !self.packed_destination_exists(op.dst) {
            return None;
        }
        if !literal_vm_matches
            && matches!(
                (op.left, op.right),
                (
                    PackedValueSource::Immediate(_) | PackedValueSource::Literal(_),
                    _,
                ) | (
                    _,
                    PackedValueSource::Immediate(_) | PackedValueSource::Literal(_),
                )
            )
        {
            return None;
        }
        let right_word =
            self.packed_value_word(active_mod, bytecode, scope, literal_slot, op.right)?;
        let kind = self.bif_table.selected_packed_bif2_kind(op.bif)?;
        if let dreamvm_bif_erlang::SelectedPackedBif2Kind::Inline(
            inline_bif @ (dreamvm_bif_erlang::SelectedPackedInlineBif::IsMapKey2
            | dreamvm_bif_erlang::SelectedPackedInlineBif::MapGet2),
        ) = kind
        {
            let probe =
                self.packed_map_probe_key(active_mod, bytecode, scope, literal_slot, op.left)?;
            let outcome = self.evaluate_packed_map_bif2(
                scope,
                domain_qualified,
                bool_words,
                inline_bif,
                probe,
                right_word,
                op.fail,
            )?;
            return match outcome {
                Ok(result_word) => {
                    if op.gc_aware {
                        self.process.record_gc_live(op.live);
                    }
                    self.publish_packed_register_tracked(op.dst, result_word, non_nil_x_bound);
                    Some(None)
                }
                Err(fail_ip) => {
                    if op.gc_aware {
                        self.process.record_gc_live(op.live);
                    }
                    Some(Some(fail_ip))
                }
            };
        }
        let left_word =
            self.packed_value_word(active_mod, bytecode, scope, literal_slot, op.left)?;
        let outcome = match kind {
            dreamvm_bif_erlang::SelectedPackedBif2Kind::SmallArithmetic(arith) => {
                let (Some(l), Some(r)) = (proof.try_small(left_word), proof.try_small(right_word))
                else {
                    return None;
                };
                if !Self::ensure_packed_domain_qualified(left_word, scope, domain_qualified) {
                    return None;
                }
                evaluate_selected_small_arithmetic(arith, l, r)
                    .and_then(|v| scope.small(v).ok())
                    .map(Ok)?
            }
            dreamvm_bif_erlang::SelectedPackedBif2Kind::Shift(shift_op) => {
                let (Some(l), Some(r)) = (proof.try_small(left_word), proof.try_small(right_word))
                else {
                    return None;
                };
                if !Self::ensure_packed_domain_qualified(left_word, scope, domain_qualified) {
                    return None;
                }
                evaluate_packed_small_shift(shift_op, l, r)
                    .and_then(|v| scope.small(v).ok())
                    .map(Ok)?
            }
            dreamvm_bif_erlang::SelectedPackedBif2Kind::Inline(inline_bif) => self
                .evaluate_packed_inline_bif2(
                    proof,
                    scope,
                    domain_qualified,
                    bool_words,
                    inline_bif,
                    left_word,
                    right_word,
                    op.fail,
                )?,
        };
        match outcome {
            Ok(result_word) => {
                if op.gc_aware {
                    self.process.record_gc_live(op.live);
                }
                self.publish_packed_register_tracked(op.dst, result_word, non_nil_x_bound);
                Some(None)
            }
            Err(fail_ip) => {
                if op.gc_aware {
                    self.process.record_gc_live(op.live);
                }
                Some(Some(fail_ip))
            }
        }
    }

    #[inline(never)]
    fn packed_compare_compound(
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        op: PackedCompareOp,
        left: ExecutionWord,
        right: ExecutionWord,
    ) -> Option<bool> {
        match op {
            PackedCompareOp::EqExact => scope.exact_equal_words(left, right).ok()?.ok(),
            PackedCompareOp::NeExact => scope
                .exact_equal_words(left, right)
                .ok()?
                .ok()
                .map(|eq| !eq),
            PackedCompareOp::Eq
            | PackedCompareOp::Ne
            | PackedCompareOp::Lt
            | PackedCompareOp::Ge => scope
                .with_term_ref_pair(left, right, |l, r| match op {
                    PackedCompareOp::Eq => l.equivalent_equal(&r),
                    PackedCompareOp::Ne => l.equivalent_equal(&r).map(|eq| !eq),
                    PackedCompareOp::Lt => l.arithmetic_cmp(&r).map(|ord| ord == Ordering::Less),
                    PackedCompareOp::Ge => l.arithmetic_cmp(&r).map(|ord| ord != Ordering::Less),
                    PackedCompareOp::EqExact | PackedCompareOp::NeExact => unreachable!(),
                })
                .ok()?
                .ok(),
        }
    }

    #[inline(always)]
    fn packed_call_observers_idle_cached(
        &self,
        proc_call_idle: bool,
        vm_registries: Option<&dreamvm_bif_erlang::VmRegistries>,
    ) -> bool {
        if !proc_call_idle {
            return false;
        }
        let Some(vm) = vm_registries else {
            return false;
        };
        if dreamvm_bif_erlang::breakpoint::any_breakpoint_active_in(vm)
            || dreamvm_bif_erlang::debugger::attached_in(vm)
        {
            return false;
        }
        let generation = dreamvm_bif_erlang::trace::selected_trace_pattern_generation(vm);
        if vm
            .selected_empty_call_patterns_generation
            .load(std::sync::atomic::Ordering::Relaxed)
            == generation
        {
            return true;
        }
        self.selected_call_trace_is_idle()
    }

    #[inline(always)]
    fn packed_target_is_terminal_cached(
        native_probe: Option<&dyn NativeLocalCallEntryProbe>,
        owner: &ExecutionModuleOwner,
        target: usize,
        arity: u32,
        terminal_cache: &mut [(usize, u32); 2],
    ) -> bool {
        if terminal_cache[0] == (target, arity) || terminal_cache[1] == (target, arity) {
            return true;
        }
        let ExecutionModuleOwnerKind::Callable(callable) = owner.record.kind() else {
            return true;
        };
        let terminal =
            native_probe.is_none_or(|probe| probe.nomination_is_terminal(callable, target, arity));
        if terminal {
            terminal_cache[1] = terminal_cache[0];
            terminal_cache[0] = (target, arity);
        }
        terminal
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn packed_owner_call_is_plain_cached(
        &self,
        proc_call_idle: bool,
        vm_registries: Option<&dreamvm_bif_erlang::VmRegistries>,
        native_probe: Option<&dyn NativeLocalCallEntryProbe>,
        owner: &ExecutionModuleOwner,
        target: usize,
        arity: u32,
        terminal_cache: &mut [(usize, u32); 2],
    ) -> bool {
        if !self.packed_call_observers_idle_cached(proc_call_idle, vm_registries) {
            return false;
        }
        Self::packed_target_is_terminal_cached(native_probe, owner, target, arity, terminal_cache)
    }

    #[inline(always)]
    fn packed_owner_call_is_plain(
        &self,
        proc_call_idle: bool,
        owner: &ExecutionModuleOwner,
        target: usize,
        arity: u32,
        terminal_cache: &mut [(usize, u32); 2],
    ) -> bool {
        let vm_registries = self.proc_ctx.as_deref().and_then(|ctx| ctx.vm_registries);
        let native_probe = self
            .proc_ctx
            .as_deref()
            .and_then(|ctx| ctx.native_local_entry_probe);
        self.packed_owner_call_is_plain_cached(
            proc_call_idle,
            vm_registries,
            native_probe,
            owner,
            target,
            arity,
            terminal_cache,
        )
    }

    #[inline]
    fn clear_packed_tail_x_regs(&mut self, arity: usize, non_nil_x_bound: &mut usize) {
        let len = self.process.x_regs.len();
        let end = (*non_nil_x_bound).min(len);
        if arity < end {
            self.process.x_regs[arity..end].fill(self.process.nil_word);
        }
        *non_nil_x_bound = arity.min(len);
    }

    #[inline(always)]
    fn packed_class(
        word: ProcessWord,
        terms: &mut dreamvm_gc::ProcessTermScope<'_>,
        domain_qualified: &mut bool,
    ) -> Option<LexicalTermClass> {
        let proof = dreamvm_term::execution_word_proof();
        if word == proof.nil() {
            return Some(LexicalTermClass::Nil);
        }
        if proof.try_small(word).is_some() {
            return Some(LexicalTermClass::Integer);
        }
        if let Some(index) = proof.try_atom_index(word) {
            if *domain_qualified && dreamvm_term::atom_registry::resolve(index).is_some() {
                return Some(LexicalTermClass::Atom);
            }
            let class = terms.owner_lexical_class(word).ok()?.ok()?;
            *domain_qualified = true;
            return Some(class);
        }
        if proof.is_public_non_atom_immediate(word) {
            if *domain_qualified {
                return Some(if word == proof.empty_tuple() {
                    LexicalTermClass::Tuple { arity: 0 }
                } else {
                    LexicalTermClass::Pid
                });
            }
            let class = terms.owner_lexical_class(word).ok()?.ok()?;
            *domain_qualified = true;
            return Some(class);
        }
        terms.owner_lexical_class(word).ok()?.ok()
    }

    #[inline(always)]
    fn packed_exact_immediate(
        word: ProcessWord,
        known_atom: bool,
        terms: &mut dreamvm_gc::ProcessTermScope<'_>,
        domain_qualified: &mut bool,
    ) -> bool {
        let proof = dreamvm_term::execution_word_proof();
        if proof.is_small_or_nil(word) {
            return true;
        }
        if let Some(index) = proof.try_atom_index(word) {
            return (known_atom || dreamvm_term::atom_registry::resolve(index).is_some())
                && Self::ensure_packed_domain_qualified(word, terms, domain_qualified);
        }
        if proof.is_public_non_atom_immediate(word) {
            return Self::ensure_packed_domain_qualified(word, terms, domain_qualified);
        }
        false
    }

    #[inline(always)]
    fn ensure_packed_domain_qualified(
        word: ProcessWord,
        terms: &mut dreamvm_gc::ProcessTermScope<'_>,
        domain_qualified: &mut bool,
    ) -> bool {
        if *domain_qualified {
            return true;
        }
        if !terms.owner_lexical_class(word).is_ok_and(|c| c.is_ok()) {
            return false;
        }
        *domain_qualified = true;
        true
    }

    #[inline(always)]
    fn packed_qualified_immediate(
        word: ProcessWord,
        terms: &mut dreamvm_gc::ProcessTermScope<'_>,
        domain_qualified: &mut bool,
    ) -> bool {
        if !Self::packed_exact_immediate(word, false, terms, domain_qualified) {
            return false;
        }
        Self::ensure_packed_domain_qualified(word, terms, domain_qualified)
    }

    #[inline(always)]
    fn packed_arithmetic_small(
        &self,
        proof: &dreamvm_term::ExecutionWordProof,
        bytecode: &ActivatedBytecode,
        literal_vm_matches: bool,
        instruction: dreamvm_code_server::PackedInsn,
        right: bool,
    ) -> Option<i64> {
        if let Some(value) = instruction.arithmetic_literal(right) {
            return Some(value);
        }
        let word = if let Some(imm_idx) = instruction.arithmetic_immediate(right) {
            if !literal_vm_matches {
                return None;
            }
            bytecode.immediate(imm_idx)?
        } else {
            self.packed_register_word(instruction.arithmetic_register(right))?
        };
        proof.try_small(word)
    }

    #[inline(always)]
    fn packed_arithmetic_word(
        &self,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        bytecode: &ActivatedBytecode,
        literal_vm_matches: bool,
        instruction: dreamvm_code_server::PackedInsn,
        right: bool,
    ) -> Option<ProcessWord> {
        if let Some(value) = instruction.arithmetic_literal(right) {
            return scope.small(value).ok();
        }
        if let Some(imm_idx) = instruction.arithmetic_immediate(right) {
            if !literal_vm_matches {
                return None;
            }
            return bytecode.immediate(imm_idx);
        }
        self.packed_register_word(instruction.arithmetic_register(right))
    }

    #[inline(always)]
    fn packed_value_word(
        &self,
        module: &ActivatedExecutionModule,
        bytecode: &ActivatedBytecode,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        literal_slot: &mut Option<Option<u32>>,
        source: PackedValueSource,
    ) -> Option<ProcessWord> {
        match source {
            PackedValueSource::X(index) => self.packed_register_word(Register::X(index)),
            PackedValueSource::Y(index) => self.packed_register_word(Register::Y(index)),
            PackedValueSource::Immediate(index) => bytecode.immediate(usize::from(index)),
            PackedValueSource::Literal(index) => {
                let slot = Self::resolve_packed_literal_slot(module, scope, literal_slot)?;
                bytecode
                    .literal_root(usize::from(index))?
                    .external_word(slot)
            }
        }
    }

    #[inline]
    fn packed_map_probe_key<'a>(
        &self,
        module: &'a ActivatedExecutionModule,
        bytecode: &ActivatedBytecode,
        scope: &dreamvm_gc::ProcessTermScope<'_>,
        literal_slot: &mut Option<Option<u32>>,
        source: PackedValueSource,
    ) -> Option<dreamvm_term::DirectMapProbeKey<'a>> {
        if let Some(word) = self.packed_value_word(module, bytecode, scope, literal_slot, source) {
            return Some(dreamvm_term::DirectMapProbeKey::Resident(word));
        }
        if let PackedValueSource::Literal(index) = source {
            let area = module.resident_literal_area()?;
            let root = bytecode.literal_root(usize::from(index))?;
            return Some(dreamvm_term::DirectMapProbeKey::UnboundLiteral { area, root });
        }
        None
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn evaluate_packed_map_bif2(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        domain_qualified: &mut bool,
        bool_words: &mut Option<(ExecutionWord, ExecutionWord)>,
        inline_bif: dreamvm_bif_erlang::SelectedPackedInlineBif,
        probe: dreamvm_term::DirectMapProbeKey<'_>,
        map_word: ExecutionWord,
        fail: u32,
    ) -> Option<Result<ExecutionWord, usize>> {
        use dreamvm_bif_erlang::SelectedPackedInlineBif as Inline;
        match inline_bif {
            Inline::IsMapKey2 => {
                let (t_word, f_word) = self.resolve_packed_bool_words(scope, bool_words)?;
                if let dreamvm_term::DirectMapProbeKey::Resident(left) = probe
                    && Self::packed_qualified_immediate(left, scope, domain_qualified)
                {
                    match scope.flat_map_lookup_immediates(
                        map_word,
                        core::slice::from_ref(&left),
                        None,
                    ) {
                        Ok(dreamvm_term::FlatMapImmediateLookup::Matched) => {
                            *domain_qualified = true;
                            return Some(Ok(t_word));
                        }
                        Ok(dreamvm_term::FlatMapImmediateLookup::Absent { .. }) => {
                            *domain_qualified = true;
                            return Some(Ok(f_word));
                        }
                        _ => {}
                    }
                }
                match scope.exact_map_lookup_bounded(map_word, probe, false) {
                    dreamvm_term::DirectMapLookupOutcome::Matched(_) => {
                        *domain_qualified = true;
                        Some(Ok(t_word))
                    }
                    dreamvm_term::DirectMapLookupOutcome::Absent => {
                        *domain_qualified = true;
                        Some(Ok(f_word))
                    }
                    dreamvm_term::DirectMapLookupOutcome::Fallback => None,
                }
            }
            Inline::MapGet2 => {
                if let dreamvm_term::DirectMapProbeKey::Resident(left) = probe
                    && Self::packed_qualified_immediate(left, scope, domain_qualified)
                {
                    let mut out = self.process.nil_word;
                    match scope.flat_map_lookup_immediates(
                        map_word,
                        core::slice::from_ref(&left),
                        Some(core::slice::from_mut(&mut out)),
                    ) {
                        Ok(dreamvm_term::FlatMapImmediateLookup::Matched) => {
                            *domain_qualified = true;
                            return Some(Ok(out));
                        }
                        Ok(dreamvm_term::FlatMapImmediateLookup::Absent { .. })
                            if fail != u32::MAX =>
                        {
                            *domain_qualified = true;
                            return Some(Err(fail as usize));
                        }
                        _ => {}
                    }
                }
                match scope.exact_map_lookup_bounded(map_word, probe, true) {
                    dreamvm_term::DirectMapLookupOutcome::Matched(Some(out)) => {
                        *domain_qualified = true;
                        Some(Ok(out))
                    }
                    dreamvm_term::DirectMapLookupOutcome::Absent if fail != u32::MAX => {
                        *domain_qualified = true;
                        Some(Err(fail as usize))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    #[inline(always)]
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

    #[inline(always)]
    fn packed_destination_exists(&self, register: Register) -> bool {
        match register {
            Register::X(index) => usize::from(index) < self.process.x_regs.len(),
            Register::Y(index) => usize::from(index) < self.process.y_top,
        }
    }

    #[inline(always)]
    fn publish_packed_register_tracked(
        &mut self,
        register: Register,
        word: ProcessWord,
        non_nil_x_bound: &mut usize,
    ) {
        match register {
            Register::X(index) => {
                let index = usize::from(index);
                self.process.x_regs[index] = word;
                if index >= *non_nil_x_bound {
                    *non_nil_x_bound = index + 1;
                }
            }
            Register::Y(index) => {
                self.process.y_stack[self.process.y_top - 1 - usize::from(index)] = word;
            }
        }
    }
}

#[inline]
fn cache_matches_owner(cache: &PackedPeerImportCache, owner: &ExecutionModuleOwner) -> bool {
    cache.dispatch_borrow.same_owner(owner)
}
