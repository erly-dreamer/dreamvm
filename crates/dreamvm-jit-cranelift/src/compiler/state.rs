//! Compiler state, frame-layout offsets, scratch-slot allocation, and continuation and unwind block emitters.

use super::*;

// ---------------------------------------------------------------------------
// Instruction range for a function
// ---------------------------------------------------------------------------

pub(crate) fn function_instruction_range(
    module: &DreamModule,
    func_ir: &FunctionIr,
) -> (usize, usize) {
    let entry_ip = *module.label_offsets.get(&func_ir.entry).unwrap_or(&0);

    // `func_ir.entry` is the label immediately *after* this function's own
    // `FuncInfo` (DREAM IR contract -- see `dreamvm-ir::lower`). The scan
    // therefore starts past the current function's prologue, so the FIRST
    // `FuncInfo` it encounters is the NEXT function's prologue: that is where
    // this function's slice ends. Waiting for a second `FuncInfo` would swallow
    // the entire next function and let its opcodes leak into this function's
    // unsupported-opcode pre-scan (misclassifying a JIT-safe leaf as
    // interpreter-only based on a sibling's instructions).
    let end_ip = {
        let mut end = module.instructions.len();
        for ip in entry_ip..module.instructions.len() {
            if let Instruction::FuncInfo { .. } = &module.instructions[ip] {
                end = ip;
                // Back up past the next function's preceding info-label, if any,
                // so it is not pulled into this function's slice.
                if ip > 0 && matches!(&module.instructions[ip - 1], Instruction::Label { .. }) {
                    end = ip - 1;
                }
                break;
            }
        }
        end
    };

    (entry_ip, end_ip)
}

// ---------------------------------------------------------------------------
// The 5-arg shim signature
// ---------------------------------------------------------------------------

pub(super) fn helper_sig(m: &impl Module) -> cranelift_codegen::ir::Signature {
    let mut sig = m.make_signature();
    for _ in 0..5 {
        sig.params.push(AbiParam::new(I64));
    }
    sig.returns.push(AbiParam::new(I64));
    sig
}

pub(super) fn main_sig(
    m: &impl Module,
    call_conv: Option<CallConv>,
) -> cranelift_codegen::ir::Signature {
    let mut sig = m.make_signature();
    if let Some(call_conv) = call_conv {
        sig.call_conv = call_conv;
    }
    sig.params.push(AbiParam::new(I64)); // frame_ptr
    sig.params.push(AbiParam::new(I64)); // ctx_ptr
    sig.returns.push(AbiParam::new(I64)); // status
    sig
}

// ---------------------------------------------------------------------------
// Compiler state
// ---------------------------------------------------------------------------

pub(super) struct State {
    pub(super) materials: MaterializationStore,
    /// Label-target Cranelift blocks, keyed by `(inline_instance_id, label_n)`.
    ///
    /// Raw label numbers are unique per module, but S3a inter-function inlining
    /// (see `docs/perf/experiments/jit-s3-inter-function-inlining.md`) can splice
    /// the SAME callee twice into one region, so its labels appear twice and must
    /// map to DISTINCT blocks. Namespacing by a per-splice instance id keeps the
    /// head (id 0) and each inlined body on disjoint blocks. A plain leaf compile
    /// only ever uses instance id 0.
    pub(super) label_blocks: HashMap<(u32, u32), Block>,
    /// When true, continuation stack base/cap SSA Variables are active
    /// (multi-member SCC only -- avoids register pressure on single-function
    /// recursion like fib where the tighter body makes extra live registers
    /// costly).
    pub(super) use_cont_vars: bool,
    pub(super) cont_stack_var: Variable,
}

impl State {
    pub(super) fn new() -> Self {
        Self {
            materials: MaterializationStore::default(),
            label_blocks: HashMap::new(),
            use_cont_vars: false,
            cont_stack_var: Variable::from_u32(0),
        }
    }

    pub(super) fn pin_literal(&mut self, t: Term) -> MaterialRef {
        self.materials.pin_literal(t)
    }

    /// Pin one portable module value without snapshotting compound image data.
    pub(super) fn pin_module_value(
        &mut self,
        module: &DreamModule,
        value: &ModuleValue,
    ) -> Result<MaterialRef, JitError> {
        match value {
            ModuleValue::Image(index) => {
                if module
                    .literal_image
                    .indices()
                    .any(|candidate| candidate == *index)
                {
                    Ok(self.materials.pin_module_value(*value))
                } else {
                    Err(JitError::MaterialBinding(
                        MaterialBindingError::ForeignCoordinate,
                    ))
                }
            }
            _ => Ok(self.pin_literal(inline_module_value(module, value)?)),
        }
    }

    pub(super) fn pin_cases(&mut self, cases: Vec<(Term, u32)>) -> MaterialRef {
        self.materials.pin_cases(cases)
    }

    pub(super) fn pin_module_cases(
        &mut self,
        module: &DreamModule,
        cases: Vec<(ModuleValue, u32)>,
    ) -> Result<MaterialRef, JitError> {
        for (value, _) in &cases {
            match value {
                ModuleValue::Atom(index) => {
                    if module.atom(*index).is_none() {
                        return Err(JitError::ForeignAtomLocus);
                    }
                }
                ModuleValue::Image(index) => {
                    if !module
                        .literal_image
                        .indices()
                        .any(|candidate| candidate == *index)
                    {
                        return Err(JitError::MaterialBinding(
                            MaterialBindingError::ForeignCoordinate,
                        ));
                    }
                }
                ModuleValue::Small(_) | ModuleValue::Nil => {}
            }
        }
        Ok(self.materials.pin_module_cases(cases))
    }

    /// Retain a typed `put_tuple` element-encoding slice and return its material
    /// ordinal. Literal elements remain typed references until the exact code
    /// binding projects the complete runtime encoding.
    pub(super) fn pin_encodings(&mut self, encs: Vec<MaterialOperand>) -> MaterialRef {
        self.materials.pin_encodings(encs)
    }

    /// Retain a `bs_match` command list and return its material ordinal and
    /// length. The exact code binding owns the cloned list so `shim_bs_match`
    /// can read its runtime projection after the source module is purged.
    pub(super) fn pin_bs_commands(&mut self, commands: Vec<BsMatchCommand>) -> (MaterialRef, u64) {
        let (material, len) = self.materials.pin_bs_commands(commands);
        (material, len as u64)
    }
}

/// Artifact lowering classification only; this carries no runtime evaluator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InspectionIntegerOpcode {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Lt,
    Gt,
    Le,
    Ge,
    Eq,
    ExactEq,
    Ne,
    ExactNe,
    Band,
    Bor,
    Bxor,
}

pub(crate) fn inspection_integer_opcode(
    table: &BifTable,
    bif: dreamvm_term::BifRef,
) -> Option<InspectionIntegerOpcode> {
    if bif.index() as usize >= table.inventory_len() {
        return None;
    }
    let entry = table.entry_view(bif)?;
    if entry.module != "erlang" || entry.arity != 2 {
        return None;
    }
    use InspectionIntegerOpcode as Op;
    Some(match entry.function {
        "+" => Op::Add,
        "-" => Op::Sub,
        "*" => Op::Mul,
        "div" => Op::Div,
        "rem" => Op::Rem,
        "<" => Op::Lt,
        ">" => Op::Gt,
        "=<" => Op::Le,
        ">=" => Op::Ge,
        "==" => Op::Eq,
        "=:=" => Op::ExactEq,
        "/=" => Op::Ne,
        "=/=" => Op::ExactNe,
        "band" => Op::Band,
        "bor" => Op::Bor,
        "bxor" => Op::Bxor,
        _ => return None,
    })
}

pub(super) fn portable_material_integer(value: i64) -> Term {
    if let Ok(value) = u8::try_from(value) {
        return Term::SmallInteger(value);
    }
    if let Ok(value) = i32::try_from(value) {
        return Term::Integer(value);
    }
    let mut digits = value.unsigned_abs().to_le_bytes().to_vec();
    while digits.last() == Some(&0) {
        digits.pop();
    }
    Term::BigInt(erly_etf::BigInt {
        sign: if value < 0 {
            erly_etf::Sign::Negative
        } else {
            erly_etf::Sign::Positive
        },
        digits,
    })
}

/// Project only the process-independent scalar subset used by JIT materials.
/// Compound image values stay as portable coordinates until publication.
pub(super) fn inline_module_value(
    module: &DreamModule,
    value: &ModuleValue,
) -> Result<Term, JitError> {
    Ok(match value {
        ModuleValue::Small(value) => portable_material_integer(*value),
        ModuleValue::Atom(atom) => Term::Atom(
            module
                .atom(*atom)
                .ok_or(JitError::ForeignAtomLocus)?
                .clone(),
        ),
        ModuleValue::Nil => Term::Nil,
        ModuleValue::Image(_) => {
            return Err(JitError::MaterialBinding(
                MaterialBindingError::ResidentAuthorityUnavailable,
            ));
        }
    })
}

/// LIT_FLAG: high bit selects a portable literal material reference.
pub(super) const LIT_FLAG: u64 = MATERIAL_LITERAL_FLAG;
const Y_REG_FLAG: u64 = 1 << 62;

pub(super) fn load_material_address(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    material: MaterialRef,
) -> Value {
    let table = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        ctx_ptr,
        CODE_CTX_MATERIALS_OFFSET,
    );
    builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        table,
        i32::try_from(material.ordinal() * std::mem::size_of::<usize>())
            .expect("material table offset fits Cranelift's i32 displacement"),
    )
}

pub(super) fn load_local_context(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    ordinal: usize,
) -> Value {
    let table = builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        ctx_ptr,
        CODE_CTX_LOCAL_CONTEXTS_OFFSET,
    );
    builder.ins().load(
        I64,
        MemFlagsData::trusted().with_readonly(),
        table,
        i32::try_from(ordinal * std::mem::size_of::<usize>())
            .expect("local context table offset fits Cranelift's i32 displacement"),
    )
}

/// Per-field Y-destination flag for the `get_list` packed `(hd << 32) | tl`
/// encoding. The top bit of each 32-bit field marks a Y-register destination;
/// the low 31 bits are the index. Kept in sync with the shim-side constant of
/// the same name. Only recursion mode emits Y destinations (the saved-head cons
/// pattern); the leaf path emits X destinations, leaving the flag clear.
const GETLIST_DST_Y_FLAG: u32 = 1 << 31;

/// Encode one `get_list` destination register into a 32-bit packed field.
pub(super) fn encode_get_list_dst(dst: Register) -> u32 {
    match dst {
        Register::X(i) => u32::from(i),
        Register::Y(i) => u32::from(i) | GETLIST_DST_Y_FLAG,
    }
}

/// S3a inline budget: the maximum total IR-instruction count that may be spliced
/// into one region (the head plus the transitive closure of its inlined callees).
/// Bounds code size and Cranelift compile time; a region that would exceed it is
/// rejected whole and the head stays interpreter-only. See
/// `docs/perf/experiments/jit-s3-inter-function-inlining.md` (Q1).
const S3_INLINE_BUDGET: usize = 256;

/// Compile-time choices that can change the native definition graph.
///
/// Persistent artifacts use [`Self::ARTIFACT`], whose values are fixed inputs to the
/// versioned lowering/admission policy rather than ambient process state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct NativeLoweringPolicy {
    pub(super) inline_budget: usize,
    pub(super) force_inline_only: bool,
}

impl NativeLoweringPolicy {
    pub(super) const ARTIFACT: Self = Self {
        inline_budget: S3_INLINE_BUDGET,
        force_inline_only: false,
    };
}

// ---------------------------------------------------------------------------
// Scratch X-register slot allocation
//
// The high end of the X-register array (X_REG_COUNT = 1024) is reserved for
// internal JIT temporaries. Normal BEAM code never generates X-register
// references above ~255; these slots are invisible to user bytecode.
//
// Allocated slots:
//   1008..=1017 -- BIF Y-dst per-call-site scratch (BIF_Y_SCRATCH_BASE, 10 slots)
//   1019        -- Swap X<->X temp
//   1021        -- materialize_two second literal
//   1022        -- materialize_two/one first literal; emit_move Y->Y second step
//   1023        -- emit_move Y->Y scratch
//
// Slot 1020 was previously shared by all Bif2/GcBif2/Bif1/GcBif1 Y-dst
// operations. Using a per-call-site counter (A.10 fix) eliminates any
// possibility of two consecutive BIF-with-Y-dst instructions aliasing the
// same scratch slot -- e.g. if a future pass reads X[scratch] between the
// shim call and the copy-to-Y, or if the fail-label path observes a stale
// value from a prior BIF.
pub(super) const BIF_Y_SCRATCH_BASE: usize = 1008;
pub(super) const BIF_Y_SCRATCH_SLOTS: usize = 10; // 1008..=1017
pub(super) const JIT_SMALL_INT_SELECT_MAX_CASES: usize =
    DreamModule::SELECT_VAL_INDEX_MIN_CASES - 1;

/// Encode an operand for the comparison shims.
///
/// X-register: just the index as u64.
/// Literal: a typed material reference; codegen loads its runtime address from
/// the exact `CodeCtx` and applies `LIT_FLAG` at execution time.
/// Y-register: not supported at Tier 1 -- the pre-scan (`unsupported_name`)
/// must reject any instruction with a Y-register comparison operand before
/// this function is called. Callers must ensure Y-register operands are caught
/// in the pre-scan; this is checked by the `has_y_operand` predicate.
pub(super) fn encode_cmp_operand(
    state: &mut State,
    module: &DreamModule,
    op: &Operand,
) -> Result<MaterialOperand, JitError> {
    Ok(match op {
        Operand::Register(Register::X(i)) => MaterialOperand::immediate(*i as u64),
        Operand::Register(Register::Y(_)) => {
            // Pre-scan invariant violated: Y-register in comparison operand.
            // This branch is dead in correct compilations. Return a sentinel
            // that encodes a nil literal so codegen is well-formed even if
            // somehow reached; the function should have been rejected earlier.
            MaterialOperand::literal(state.pin_literal(Term::Nil))
        }
        Operand::Literal(value) => MaterialOperand::literal(state.pin_module_value(module, value)?),
    })
}

pub(super) fn encode_process_operand(
    state: &mut State,
    module: &DreamModule,
    op: &Operand,
) -> Result<MaterialOperand, JitError> {
    Ok(match op {
        Operand::Register(Register::X(i)) => MaterialOperand::immediate(*i as u64),
        Operand::Register(Register::Y(i)) => MaterialOperand::immediate(Y_REG_FLAG | u64::from(*i)),
        Operand::Literal(value) => MaterialOperand::literal(state.pin_module_value(module, value)?),
    })
}

pub(super) fn emit_material_operand(
    builder: &mut FunctionBuilder<'_>,
    ctx_ptr: Value,
    operand: MaterialOperand,
) -> Value {
    match operand {
        MaterialOperand::Immediate(value) => builder.ins().iconst(I64, value as i64),
        MaterialOperand::Literal(material) => {
            let address = load_material_address(builder, ctx_ptr, material);
            builder.ins().bor_imm(address, LIT_FLAG as i64)
        }
    }
}

/// Encode a destination register into the operand encoding the shims decode:
/// an X-register is its raw index, a Y-register carries [`Y_REG_FLAG`]. Used for
/// the `bs_start_match` context destination (X or Y).
pub(super) fn encode_register(reg: Register) -> u64 {
    match reg {
        Register::X(i) => u64::from(i),
        Register::Y(i) => Y_REG_FLAG | u64::from(i),
    }
}

/// The destination register a `bs_match` command extracts into, if any. The
/// `ensure_*`/`=:=`/`skip` commands bind nothing; the extract commands
/// (integer/binary/get_tail/utf8/16/32) each write one register.
pub(super) fn bs_command_dst(cmd: &BsMatchCommand) -> Option<Register> {
    match cmd {
        BsMatchCommand::Integer { dst, .. }
        | BsMatchCommand::Binary { dst, .. }
        | BsMatchCommand::GetTail { dst, .. }
        | BsMatchCommand::Utf8 { dst, .. }
        | BsMatchCommand::Utf16 { dst, .. }
        | BsMatchCommand::Utf32 { dst, .. } => Some(*dst),
        BsMatchCommand::NeverMatches
        | BsMatchCommand::EnsureAtLeast { .. }
        | BsMatchCommand::EnsureExactly { .. }
        | BsMatchCommand::Eq { .. }
        | BsMatchCommand::Skip { .. } => None,
    }
}

// ---------------------------------------------------------------------------
// Main compiler entry
// ---------------------------------------------------------------------------

/// S3b self-tail loop parameters threaded through `emit_instrs`: a `CallOnly` in
/// the HEAD instance (`inst_id == 0`) whose target `label` + `arity` match the head
/// is lowered as a native backedge with a per-iteration reduction check, instead of
/// being rejected. Increment 1 covers self-tail recursion only.
#[derive(Clone, Copy)]
pub(super) struct SelfLoop {
    /// The head's entry label -- the backedge target (block key `(0, label)`).
    pub(super) label: u32,
    /// The head's arity; the `CallOnly` must match it to be a valid self-tail.
    pub(super) arity: u32,
    /// The block that stores the spent budget and returns `JITFRAME_YIELD`.
    pub(super) yield_block: Block,
}

/// Recursion-mode parameters (Shape-1 non-tail recursion) threaded through
/// `emit_instrs`. Present (`Some`) only when the head participates in a local
/// recursion SCC (increment 1's depth-1 self-`Call` is the `|S|=1` special
/// case); then the region is compiled with UNWIND-to-interpreter semantics
/// instead of the leaf deopt-re-run: every potential deopt spills the live
/// activation frame and returns [`JITFRAME_UNWIND`], and each native
/// member-call charges reductions + propagates a callee unwind. See
/// `docs/perf/experiments/jit-recursion-deopt.md`.
#[derive(Clone)]
pub(super) struct RecursionCtx {
    /// Every SCC member's entry label -> (its `FuncId`, its arity). A `Call`
    /// whose target is a member lowers to a native call to that member's
    /// `FuncId` (self-recursion is the singleton-map case). Batch-compiled: all
    /// members' `FuncId`s are declared before any body is defined, so a
    /// cross-member call resolves. `Arc` so each member's context shares the one
    /// map (cheap clone; the map is built once per SCC).
    pub(super) members: Arc<HashMap<u32, (FuncId, u32, usize)>>,
    /// Module-level ip of the FIRST instruction in THIS member's slice, so a
    /// slice-relative index `i` maps to the module-level resume ip `base_ip + i`.
    /// Per-member (each member's slice starts at a different module ip).
    pub(super) base_ip: usize,
    /// True for a multi-function tail-call cycle. These members repeatedly enter
    /// with the same fixnum accumulator shape, so guarded X operands are worth
    /// caching in the segment lattice until the next member edge flush.
    pub(super) cache_guarded_x_operands: bool,
    /// True when this recursion body is an internal `tail` calling-convention
    /// function. Member `CallOnly` edges can then lower to Cranelift
    /// `return_call`, while a normal-ABI wrapper remains the public JIT entry.
    pub(super) tail_return_calls: bool,
    /// Member entry labels for a fused multi-function tail cycle. When present,
    /// a member `CallOnly` to one of these labels lowers to a checked in-function
    /// jump instead of a native member call.
    pub(super) fused_tail_labels: Arc<HashSet<u32>>,
    /// Member entry labels for a fused NON-tail recursion SCC. When present, a
    /// member `Call` pushes a continuation ID into `JitFrame.cont_stack` and
    /// jumps to the callee label inside this native body. `Return` pops and
    /// dispatches to the saved continuation block.
    pub(super) fused_call_labels: Arc<HashSet<u32>>,
    /// Public entry labels carried by a shared fused NON-tail SCC body. Public
    /// wrappers store one label in `JitFrame.entry_label`; the shared body
    /// dispatches to that member before running the concatenated SCC graph.
    pub(super) fused_entry_labels: Arc<Vec<u32>>,
    /// True for the admitted arity-1 fixnum non-tail SCC shape where the hot
    /// recursive state is carried as raw i64 block parameters and continuation
    /// payloads. Shape misses bail back to the interpreter; budget unwinds
    /// materialize the current raw state before spilling.
    pub(super) typed_hot_state: bool,
}

#[derive(Clone, Copy)]
pub(super) struct ContinuationSite {
    pub(super) id: i64,
    pub(super) block: Block,
    pub(super) resume_ip: i64,
    pub(super) y_len: i64,
}

#[derive(Clone, Copy)]
pub(super) enum UnwindMaterialization {
    Boxed,
    RawTailArgs { arity: usize, carries_fcalls: bool },
    TypedCurrent,
}

#[derive(Clone, Copy)]
pub(super) struct PendingUnwindBlock {
    pub(super) block: Block,
    pub(super) resume_ip: i64,
    pub(super) y_len: i64,
    /// Cost charged before an instruction took this no-progress miss edge.
    /// The interpreter resumes at that instruction and owns its charge.
    pub(super) replay_cost: i32,
    pub(super) materialization: UnwindMaterialization,
}

#[derive(Clone, Copy)]
pub(super) struct PendingNativeYieldBlock {
    pub(super) block: Block,
    pub(super) fallback_block: Block,
    pub(super) target_label: i64,
    pub(super) cont_id: i64,
    pub(super) resume_ip: i64,
    pub(super) y_len: i64,
}

#[derive(Clone, Copy)]
pub(super) struct PendingProcessExitBlock {
    pub(super) block: Block,
    pub(super) resume_ip: i64,
    pub(super) y_len: i64,
    pub(super) step: ProcessExitStep,
}

/// One inlined caller that must be rebuilt if a nested heap reservation exits
/// the native region. Ordered outermost to innermost while emitting code; the
/// unwind path spills it in reverse order after the current activation.
#[derive(Clone, Copy)]
pub(super) struct InlineUnwindFrame {
    pub(super) resume_ip: usize,
    pub(super) y_len: usize,
}

#[derive(Clone, Copy)]
pub(super) enum ProcessExitStep {
    Continue,
    Wait,
}

/// Byte offset of `JitFrame.fcalls`, for the S3b backedge reduction check to
/// load/store it directly from generated code (no per-iteration shim call).
/// `#[repr(C)]` makes the layout stable; `offset_of!` keeps this honest if a field
/// is ever reordered.
pub(super) const FCALLS_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, fcalls) as i32;
pub(super) const CONT_STACK_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, cont_stack) as i32;
pub(super) const CONT_LEN_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, cont_len) as i32;
const CONT_CAP_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, cont_cap) as i32;
pub(super) const ENTRY_LABEL_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, entry_label) as i32;
pub(super) const NATIVE_YIELD_ALLOWED_OFFSET: i32 = std::mem::offset_of!(
    crate::legacy_layout::LegacyFrameLayout,
    native_yield_allowed
) as i32;
const NATIVE_RESUME_LABEL_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_label) as i32;
const NATIVE_RESUME_CONT_ID_OFFSET: i32 = std::mem::offset_of!(
    crate::legacy_layout::LegacyFrameLayout,
    native_resume_cont_id
) as i32;
const NATIVE_RESUME_X0_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_x0) as i32;
const NATIVE_RESUME_Y0_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_y0) as i32;
const NATIVE_RESUME_Y_LEN_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_y_len) as i32;
const NATIVE_RESUME_IP_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, native_resume_ip) as i32;

/// Emit `frame.fcalls -= cost` into the CURRENT Cranelift block -- the #207
/// CFG-aware per-block reduction charge. Called once per emitted instruction
/// (into the block that executes it) so the total charged over any executed path
/// equals the interpreter's per-dispatch `StandardCost` charge on that same path.
/// A `cost == 0` op (guard / comparison / `Deallocate` / `LoopRec`) emits NO
/// arithmetic, so a guard-heavy block stays free of reduction bookkeeping. The
/// load/store is an `i32` at `FCALLS_OFFSET` (the same access the S3b backedge and
/// the former entry-charge used); `MemFlagsData::trusted()` because the frame pointer
/// is always valid for the native call's duration.
pub(super) fn charge_reductions(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    cost: i32,
) {
    if cost == 0 {
        return;
    }
    let fc = builder
        .ins()
        .load(I32, MemFlagsData::trusted(), frame_ptr, FCALLS_OFFSET);
    let fc2 = builder.ins().iadd_imm(fc, i64::from(-cost));
    builder
        .ins()
        .store(MemFlagsData::trusted(), fc2, frame_ptr, FCALLS_OFFSET);
}

pub(super) struct HotBudget {
    fcalls: Option<Value>,
    pending: i32,
}

impl HotBudget {
    pub(super) fn new(fcalls: Option<Value>) -> Self {
        Self { fcalls, pending: 0 }
    }

    pub(super) fn charge(&mut self, cost: i32) {
        if cost != 0 {
            self.pending += cost;
        }
    }

    pub(super) fn value(&mut self, builder: &mut FunctionBuilder<'_>) -> Value {
        self.flush(builder);
        self.fcalls.expect("hot-state edge must carry raw fcalls")
    }

    pub(super) fn set(&mut self, fcalls: Option<Value>) {
        self.fcalls = fcalls;
        self.pending = 0;
    }

    fn flush(&mut self, builder: &mut FunctionBuilder<'_>) {
        if self.pending == 0 {
            return;
        }
        let fc = self.fcalls.expect("hot-state block must carry raw fcalls");
        self.fcalls = Some(builder.ins().iadd_imm(fc, i64::from(-self.pending)));
        self.pending = 0;
    }
}

pub(super) fn typed_hot_cont_len_value(
    cont_len: Option<cranelift_codegen::ir::Value>,
) -> cranelift_codegen::ir::Value {
    cont_len.expect("typed hot-state edge must carry raw continuation length")
}

pub(super) fn emit_store_fcalls(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    fcalls: cranelift_codegen::ir::Value,
) {
    builder
        .ins()
        .store(MemFlagsData::trusted(), fcalls, frame_ptr, FCALLS_OFFSET);
}

pub(super) fn emit_store_typed_cont_len(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
) {
    builder.ins().store(
        MemFlagsData::trusted(),
        cont_len,
        frame_ptr,
        CONT_LEN_OFFSET,
    );
}

pub(super) fn pack_resume_and_len(resume_ip: i64, len: i64) -> i64 {
    debug_assert!(resume_ip >= 0);
    debug_assert!(len >= 0);
    (((resume_ip as u64) << 32) | (len as u64 & 0xffff_ffff)) as i64
}

pub(super) fn process_source_ip(source_ips: Option<&[usize]>, idx: usize) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx).copied())
        .unwrap_or(idx)
}

pub(super) fn source_ip_after(source_ips: Option<&[usize]>, idx: usize) -> usize {
    source_ips
        .and_then(|ips| ips.get(idx + 1).copied())
        .unwrap_or_else(|| process_source_ip(source_ips, idx) + 1)
}

pub(super) fn process_y_len(y_depth: &[usize], idx: usize) -> usize {
    y_depth.get(idx).copied().unwrap_or(0)
}

pub(super) fn push_process_exit_block(
    builder: &mut FunctionBuilder<'_>,
    pending: &mut Vec<PendingProcessExitBlock>,
    resume_ip: usize,
    y_len: usize,
    step: ProcessExitStep,
) -> Block {
    let block = builder.create_block();
    pending.push(PendingProcessExitBlock {
        block,
        resume_ip: resume_ip as i64,
        y_len: y_len as i64,
        step,
    });
    block
}

pub(super) fn process_exit_block(
    builder: &mut FunctionBuilder<'_>,
    pending: &mut Vec<PendingProcessExitBlock>,
    source_ips: Option<&[usize]>,
    y_depth: &[usize],
    idx: usize,
) -> Block {
    push_process_exit_block(
        builder,
        pending,
        process_source_ip(source_ips, idx),
        process_y_len(y_depth, idx),
        ProcessExitStep::Continue,
    )
}

pub(super) fn process_label_resume(
    instrs: &[Instruction],
    source_ips: Option<&[usize]>,
    y_depth: &[usize],
    label: Label,
) -> Option<(usize, usize)> {
    instrs
        .iter()
        .position(|instr| matches!(instr, Instruction::Label { n } if *n == label.0))
        .map(|idx| {
            (
                process_source_ip(source_ips, idx),
                process_y_len(y_depth, idx),
            )
        })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_native_recursion_yield_return(
    builder: &mut FunctionBuilder<'_>,
    _helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    target_label: i64,
    cont_id: i64,
    resume_ip: i64,
    y_len: i64,
    x0: cranelift_codegen::ir::Value,
    y0: Option<cranelift_codegen::ir::Value>,
    fcalls: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
) {
    #[cfg(feature = "test-observability")]
    _helper_abi.record_publication(
        builder,
        JitNativePublicationKind::NativeRecursionYield,
        Some(1),
        u32::try_from(y_len).ok(),
        vec![
            JitNativeFrameField::Fcalls,
            JitNativeFrameField::ContinuationLen,
            JitNativeFrameField::NativeResumeLabel,
            JitNativeFrameField::NativeResumeContinuation,
            JitNativeFrameField::NativeResumeX0,
            JitNativeFrameField::NativeResumeY0,
            JitNativeFrameField::NativeResumeYLen,
            JitNativeFrameField::NativeResumeIp,
        ],
    );
    emit_store_fcalls(builder, frame_ptr, fcalls);
    emit_store_typed_cont_len(builder, frame_ptr, cont_len);
    let label = builder.ins().iconst(I64, target_label);
    builder.ins().store(
        MemFlagsData::trusted(),
        label,
        frame_ptr,
        NATIVE_RESUME_LABEL_OFFSET,
    );
    let id = builder.ins().iconst(I64, cont_id);
    builder.ins().store(
        MemFlagsData::trusted(),
        id,
        frame_ptr,
        NATIVE_RESUME_CONT_ID_OFFSET,
    );
    builder.ins().store(
        MemFlagsData::trusted(),
        x0,
        frame_ptr,
        NATIVE_RESUME_X0_OFFSET,
    );
    let y0 = y0.unwrap_or_else(|| builder.ins().iconst(I64, 0));
    builder.ins().store(
        MemFlagsData::trusted(),
        y0,
        frame_ptr,
        NATIVE_RESUME_Y0_OFFSET,
    );
    let y_len = builder.ins().iconst(I64, y_len);
    builder.ins().store(
        MemFlagsData::trusted(),
        y_len,
        frame_ptr,
        NATIVE_RESUME_Y_LEN_OFFSET,
    );
    let rip = builder.ins().iconst(I64, resume_ip);
    builder.ins().store(
        MemFlagsData::trusted(),
        rip,
        frame_ptr,
        NATIVE_RESUME_IP_OFFSET,
    );
    let status = builder
        .ins()
        .iconst(I64, JITFRAME_NATIVE_RECURSION_YIELD as i64);
    builder.ins().return_(&[status]);
}

pub(super) fn emit_cont_push(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    cont_id: i64,
    overflow_block: Block,
) {
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let cap = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_CAP_OFFSET);
    let has_space = builder.ins().icmp(IntCC::UnsignedLessThan, len, cap);
    let push_block = builder.create_block();
    builder
        .ins()
        .brif(has_space, push_block, &[], overflow_block, &[]);
    builder.seal_block(push_block);
    builder.switch_to_block(push_block);

    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(len, 8);
    let slot = builder.ins().iadd(stack, offset);
    let id = builder.ins().iconst(I64, cont_id);
    builder.ins().store(MemFlagsData::trusted(), id, slot, 0);
    let next_len = builder.ins().iadd_imm(len, 1);
    builder.ins().store(
        MemFlagsData::trusted(),
        next_len,
        frame_ptr,
        CONT_LEN_OFFSET,
    );
}

pub(super) fn emit_typed_cont_push(
    builder: &mut FunctionBuilder<'_>,
    stack_base: cranelift_codegen::ir::Value,
    cont_id: i64,
    payload: cranelift_codegen::ir::Value,
    len: cranelift_codegen::ir::Value,
    overflow_block: Block,
    // When `len` is a length that was just POPPED off the continuation stack (a
    // sibling-call re-descend, e.g. fib's second call writing over the slot the
    // first call's continuation was read from), the slot at `[stack_base +
    // len*8]` was already proven in-bounds by the pop that read it -- writing it
    // back cannot overflow. Skip the per-push capacity check in that case (L1a
    // in-place store / L1b re-descend hoist). The check stays for a GROWTH push
    // (`len` from the entry / loop-head), which advances into a fresh slot and
    // must still bail on a too-deep native recursion.
    skip_capacity_check: bool,
) -> cranelift_codegen::ir::Value {
    let next_len = builder.ins().iadd_imm(len, 2);
    if !skip_capacity_check {
        // Bake capacity as a compile-time constant (JIT_CONT_STACK_SLOTS) to
        // avoid threading it as a live SSA value. This frees one callee-saved
        // register, shortening the function prologue for cross-member native calls.
        let has_space = builder.ins().icmp_imm(
            IntCC::UnsignedLessThanOrEqual,
            next_len,
            crate::legacy_layout::LEGACY_CONT_STACK_WORDS as i64,
        );
        let push_block = builder.create_block();
        builder
            .ins()
            .brif(has_space, push_block, &[], overflow_block, &[]);
        builder.seal_block(push_block);
        builder.switch_to_block(push_block);
    }

    let offset = builder.ins().ishl_imm(len, 3);
    let id_slot = builder.ins().iadd(stack_base, offset);
    let payload_slot = builder.ins().iadd_imm(id_slot, 8);
    let id = builder.ins().iconst(I64, cont_id);
    builder.ins().store(MemFlagsData::trusted(), id, id_slot, 0);
    builder
        .ins()
        .store(MemFlagsData::trusted(), payload, payload_slot, 0);
    next_len
}

pub(super) fn emit_cont_pop_dispatch(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let empty = builder.ins().icmp_imm(IntCC::Equal, len, 0);
    let ok_block = builder.create_block();
    let pop_block = builder.create_block();
    builder.ins().brif(empty, ok_block, &[], pop_block, &[]);

    builder.switch_to_block(ok_block);
    builder.seal_block(ok_block);
    let ok = builder.ins().iconst(I64, JITFRAME_OK as i64);
    builder.ins().return_(&[ok]);

    builder.switch_to_block(pop_block);
    builder.seal_block(pop_block);
    let new_len = builder.ins().iadd_imm(len, -1);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, CONT_LEN_OFFSET);
    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(new_len, 8);
    let slot = builder.ins().iadd(stack, offset);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), slot, 0);
    emit_cont_id_dispatch(builder, id, continuations, JITFRAME_BAIL as i64);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_typed_cont_pop_dispatch(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    stack_base: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
    return_value: cranelift_codegen::ir::Value,
    fcalls: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
) {
    let empty = builder.ins().icmp_imm(IntCC::Equal, cont_len, 0);
    let ok_block = builder.create_block();
    let pop_block = builder.create_block();
    builder.ins().brif(empty, ok_block, &[], pop_block, &[]);

    builder.switch_to_block(ok_block);
    builder.seal_block(ok_block);
    emit_store_int(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        return_value,
        0,
    );
    emit_store_fcalls(builder, frame_ptr, fcalls);
    emit_store_typed_cont_len(builder, frame_ptr, cont_len);
    let ok = builder.ins().iconst(I64, JITFRAME_OK as i64);
    builder.ins().return_(&[ok]);

    builder.switch_to_block(pop_block);
    builder.seal_block(pop_block);
    let new_len = builder.ins().iadd_imm(cont_len, -2);
    let offset = builder.ins().ishl_imm(new_len, 3);
    let id_slot = builder.ins().iadd(stack_base, offset);
    let payload_slot = builder.ins().iadd_imm(id_slot, 8);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), id_slot, 0);
    let payload = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), payload_slot, 0);
    emit_typed_cont_id_dispatch(
        builder,
        id,
        return_value,
        payload,
        fcalls,
        new_len,
        continuations,
    );
}

fn emit_cont_id_dispatch(
    builder: &mut FunctionBuilder<'_>,
    id: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
    default_status: i64,
) {
    for site in continuations {
        let next = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(is_site, site.block, &[], next, &[]);
        builder.switch_to_block(next);
        builder.seal_block(next);
    }
    let status = builder.ins().iconst(I64, default_status);
    builder.ins().return_(&[status]);
}

fn emit_typed_cont_id_dispatch(
    builder: &mut FunctionBuilder<'_>,
    id: cranelift_codegen::ir::Value,
    return_value: cranelift_codegen::ir::Value,
    payload: cranelift_codegen::ir::Value,
    fcalls: cranelift_codegen::ir::Value,
    cont_len: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    for site in continuations {
        let next = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(
            is_site,
            site.block,
            &[
                BlockArg::from(return_value),
                BlockArg::from(payload),
                BlockArg::from(fcalls),
                BlockArg::from(cont_len),
            ],
            next,
            &[],
        );
        builder.switch_to_block(next);
        builder.seal_block(next);
    }
    let status = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[status]);
}

pub(super) fn emit_fused_entry_dispatch(
    builder: &mut FunctionBuilder<'_>,
    frame_ptr: cranelift_codegen::ir::Value,
    entry_labels: &[u32],
    label_blocks: &HashMap<(u32, u32), Block>,
    inst_id: u32,
    raw_arity: Option<usize>,
    typed_fcalls: Option<cranelift_codegen::ir::Value>,
    typed_cont_len: Option<cranelift_codegen::ir::Value>,
    miss_block: Option<Block>,
) {
    let selected = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, ENTRY_LABEL_OFFSET);
    // Pre-guard X-register operands ONCE before the entry-label dispatch.
    // For an N-member SCC of arity A, this avoids (N-1)*A redundant X-register
    // loads, tag checks, and deopt branches. The guarded values are stored in
    // SSA Variables so Cranelift threads them across the dispatch blocks.
    let guard_vars: Vec<Variable> = if let Some(arity) = raw_arity {
        let miss = miss_block.expect("typed fused entry dispatch needs a miss block");
        (0..arity)
            .map(|i| {
                let val = emit_guarded_x_fixnum_value(builder, frame_ptr, miss, i);
                let var = builder.declare_var(I64);
                builder.def_var(var, val);
                var
            })
            .collect()
    } else {
        Vec::new()
    };
    for &label in entry_labels {
        let target = *label_blocks
            .get(&(inst_id, label))
            .expect("fused entry label must exist in the shared body");
        let next = builder.create_block();
        let is_entry = builder
            .ins()
            .icmp_imm(IntCC::Equal, selected, i64::from(label));
        let mut args: Vec<BlockArg> = guard_vars
            .iter()
            .map(|&var| BlockArg::from(builder.use_var(var)))
            .collect();
        if let Some(fcalls) = typed_fcalls {
            args.push(BlockArg::from(fcalls));
        }
        if let Some(cont_len) = typed_cont_len {
            args.push(BlockArg::from(cont_len));
        }
        builder.ins().brif(is_entry, target, &args, next, &[]);
        builder.switch_to_block(next);
        builder.seal_block(next);
    }
    let status = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[status]);
}

pub(super) fn emit_unwind_continuation_drain(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    if continuations.is_empty() {
        let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
        builder.ins().return_(&[uv]);
        return;
    }

    let loop_block = builder.create_block();
    builder.ins().jump(loop_block, &[]);
    builder.switch_to_block(loop_block);

    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let empty = builder.ins().icmp_imm(IntCC::Equal, len, 0);
    let done = builder.create_block();
    let pop = builder.create_block();
    builder.ins().brif(empty, done, &[], pop, &[]);

    builder.switch_to_block(done);
    builder.seal_block(done);
    let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
    builder.ins().return_(&[uv]);

    builder.switch_to_block(pop);
    builder.seal_block(pop);
    let new_len = builder.ins().iadd_imm(len, -1);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, CONT_LEN_OFFSET);
    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(new_len, 8);
    let slot = builder.ins().iadd(stack, offset);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), slot, 0);

    for site in continuations {
        let next = builder.create_block();
        let spill_block = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(is_site, spill_block, &[], next, &[]);

        builder.switch_to_block(spill_block);
        builder.seal_block(spill_block);
        let rip = builder.ins().iconst(I64, site.resume_ip);
        let lenv = builder.ins().iconst(I64, site.y_len);
        emit_helper_call(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            [frame_ptr, ctx_ptr, rip, lenv, zero],
        );
        builder.ins().jump(loop_block, &[]);

        builder.switch_to_block(next);
        builder.seal_block(next);
    }

    let bv = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[bv]);
}

pub(super) fn emit_typed_unwind_continuation_drain(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    continuations: &[ContinuationSite],
) {
    if continuations.is_empty() {
        let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
        builder.ins().return_(&[uv]);
        return;
    }

    let loop_block = builder.create_block();
    builder.ins().jump(loop_block, &[]);
    builder.switch_to_block(loop_block);

    let len = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_LEN_OFFSET);
    let empty = builder.ins().icmp_imm(IntCC::Equal, len, 0);
    let done = builder.create_block();
    let pop = builder.create_block();
    builder.ins().brif(empty, done, &[], pop, &[]);

    builder.switch_to_block(done);
    builder.seal_block(done);
    let uv = builder.ins().iconst(I64, JITFRAME_UNWIND as i64);
    builder.ins().return_(&[uv]);

    builder.switch_to_block(pop);
    builder.seal_block(pop);
    let new_len = builder.ins().iadd_imm(len, -2);
    builder
        .ins()
        .store(MemFlagsData::trusted(), new_len, frame_ptr, CONT_LEN_OFFSET);
    let stack = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), frame_ptr, CONT_STACK_OFFSET);
    let offset = builder.ins().imul_imm(new_len, 8);
    let id_slot = builder.ins().iadd(stack, offset);
    let payload_slot = builder.ins().iadd_imm(id_slot, 8);
    let id = builder.ins().load(I64, MemFlagsData::trusted(), id_slot, 0);
    let payload = builder
        .ins()
        .load(I64, MemFlagsData::trusted(), payload_slot, 0);

    for site in continuations {
        let next = builder.create_block();
        let spill_block = builder.create_block();
        let is_site = builder.ins().icmp_imm(IntCC::Equal, id, site.id);
        builder.ins().brif(is_site, spill_block, &[], next, &[]);

        builder.switch_to_block(spill_block);
        builder.seal_block(spill_block);
        emit_materialize_typed_y_frame(
            builder, helper_abi, frame_ptr, ctx_ptr, zero, payload, site.y_len,
        );
        let rip = builder.ins().iconst(I64, site.resume_ip);
        let lenv = builder.ins().iconst(I64, site.y_len);
        emit_helper_call(
            builder,
            helper_abi,
            NativeHelper::SpillFrame,
            [frame_ptr, ctx_ptr, rip, lenv, zero],
        );
        builder.ins().jump(loop_block, &[]);

        builder.switch_to_block(next);
        builder.seal_block(next);
    }

    let bv = builder.ins().iconst(I64, JITFRAME_BAIL as i64);
    builder.ins().return_(&[bv]);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn emit_materialize_typed_current_frame(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    x0: cranelift_codegen::ir::Value,
    y0: Option<cranelift_codegen::ir::Value>,
    y_len: i64,
) {
    #[cfg(feature = "test-observability")]
    helper_abi.record_publication(
        builder,
        JitNativePublicationKind::UnwindMaterialization,
        Some(1),
        u32::try_from(y_len).ok(),
        vec![JitNativeFrameField::YLen],
    );
    emit_store_int(builder, helper_abi, frame_ptr, ctx_ptr, zero, x0, 0);
    if let Some(y0) = y0 {
        emit_materialize_typed_y_frame(builder, helper_abi, frame_ptr, ctx_ptr, zero, y0, y_len);
    } else {
        let lenv = builder.ins().iconst(I64, y_len);
        builder
            .ins()
            .store(MemFlagsData::trusted(), lenv, frame_ptr, Y_LEN_OFFSET);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_materialize_typed_y_frame(
    builder: &mut FunctionBuilder<'_>,
    helper_abi: &HelperCallAbi,
    frame_ptr: cranelift_codegen::ir::Value,
    ctx_ptr: cranelift_codegen::ir::Value,
    zero: cranelift_codegen::ir::Value,
    y0: cranelift_codegen::ir::Value,
    y_len: i64,
) {
    let lenv = builder.ins().iconst(I64, y_len);
    builder
        .ins()
        .store(MemFlagsData::trusted(), lenv, frame_ptr, Y_LEN_OFFSET);
    if y_len == 0 {
        return;
    }
    emit_store_int(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        y0,
        BIF_Y_SCRATCH_BASE,
    );
    emit_move_x_y_shim(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        BIF_Y_SCRATCH_BASE,
        0,
    );
    let cleanup = builder.ins().iconst(I64, 0);
    emit_store_int(
        builder,
        helper_abi,
        frame_ptr,
        ctx_ptr,
        zero,
        cleanup,
        BIF_Y_SCRATCH_BASE,
    );
}

/// Byte offset of the historical frame's X-register address field. Object
/// inspection models tagged-word loads at an eight-byte stride. This data-only
/// ABI description does not authorize a runtime pointer or generated entry.
pub(super) const X_REGS_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, x_regs) as i32;

/// Byte offsets of `JitFrame.y_regs` / `JitFrame.y_len`, for the Tier-2 fixnum
/// fast path's inline Y-operand load (`Y(i)` = `y_regs[y_len-1-i]`, the same
/// top-relative convention the shims and the interpreter share).
pub(super) const Y_REGS_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, y_regs) as i32;
pub(super) const Y_LEN_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, y_len) as i32;
pub(super) const Y_CAP_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, y_cap) as i32;
pub(super) const STACK_WORDS_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, stack_words) as i32;
pub(super) const FAST_STACK_LIMIT_OFFSET: i32 =
    std::mem::offset_of!(crate::legacy_layout::LegacyFrameLayout, fast_stack_limit) as i32;
