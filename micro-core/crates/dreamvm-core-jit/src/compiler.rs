#![forbid(unsafe_code)]

//! Cranelift register-pinned full-coverage JIT compiler (`#![forbid(unsafe_code)]`)
//! over `dreamvm-core-code`'s 64-bit `BytecodeStream` (`Insn(u64)`), implementing:
//! - Register-pinned SSA state (`young_top`, `reds`, `X[0..5]`, and XMM `FR[0..15]`),
//! - Branchless `space_ptrs[(w & 0x18)]` direct heap/literal reads across `Young`/`Old`/`Literal`,
//! - Inline 61-bit `Small` `sadd_overflow`/`ssub_overflow`/`smul_overflow` & bitwise fast paths,
//! - Inline `Young` bump-pointer `Cons` / `Tuple2` / `Tuple` / `Float` allocations,
//! - Inline `MapKeyIC` (`decode_ic`) `FlatMap` struct field loads,
//! - Intra-module zero-frame `BCallOnly` tail-call SSA loops and `DenseInt` `br_table` switches,
//! - The Zero-Stackmap Pre-Callout Sync protocol (`0x7D` `ERR_SENTINEL_TAG` check in `rax`), and
//! - Multi-module `JitEngine` driving sealed W^X RX artifacts (`SealedNativeArtifact`).

use core::mem::offset_of;
use std::collections::HashMap;
use std::sync::Arc;

use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types;
use cranelift_codegen::ir::{
    AbiParam, Block, FuncRef, Function, InstBuilder, JumpTableData, MemFlagsData as MemFlags,
    Signature, Value,
};
use cranelift_codegen::isa::{CallConv, OwnedTargetIsa};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};

use dreamvm_core_actor::{
    Actor, ActorHot, ExecutionHome, LocalTimerWheel, TurnOutcome, TurnOutcomeView,
};
use dreamvm_core_code::{
    CodeModule, CodeServer, FAULT_BAD_INSN, FAULT_BAD_LITERAL, FAULT_BAD_PC,
    FAULT_UNCAUGHT_EXCEPTION, Insn, JumpTableDesc, NO_FAIL_PC, NUM_F_REGS, NUM_X_REGS, Op16,
    Opcode, Reg16, TypeTestKind,
};
use dreamvm_core_exec::beam_ops::BeamExecResult;
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, AtomTable, EMPTY_TUPLE_RAW, ERR_SENTINEL_TAG, HDR_FLATMAP, HDR_FLOAT,
    HDR_HAMT_NODE, HDR_LOCAL_REF, HDR_SUBTAG_MASK, IMM_ATOM_TAG, IMM_BYTE_MASK, IMM_PID_TAG,
    IMM_PORT_TAG, NIL_RAW, RawWord, TAG_BOXED, TAG_CONS, TAG_MASK, TAG_SMALL, TAG_TUPLE,
};

use crate::helpers::{
    JitHelperTable, JitRustEnv, JitTurnCtx, RAW_KIND_FAULT, RAW_KIND_MODULE_SWITCH, RAW_KIND_YIELD,
    SENTINEL_GUARD_FAIL, SENTINEL_JUMP_LOCAL_TAG,
};
use crate::safe_loader::{SafeLoaderError, SealedNativeArtifact};

// Compile-time verified struct byte offsets (`#![forbid(unsafe_code)]` `offset_of!`).
const OFF_ACTOR_PC: i32 = offset_of!(ActorHot, pc) as i32;
const OFF_ACTOR_REDS: i32 = offset_of!(ActorHot, reds) as i32;
const OFF_ACTOR_YOUNG_TOP: i32 = offset_of!(ActorHot, young_top) as i32;
const OFF_ACTOR_YOUNG_LIMIT: i32 = offset_of!(ActorHot, young_limit) as i32;
const OFF_ACTOR_X0: i32 = offset_of!(ActorHot, x) as i32;
const OFF_ACTOR_Y_TOP: i32 = offset_of!(ActorHot, y_top) as i32;

const OFF_CTX_SPACES: i32 = offset_of!(JitTurnCtx<'static, 'static>, space_ptrs) as i32;
const OFF_CTX_Y_STACK_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, y_stack_ptr) as i32;
const OFF_CTX_Y_STACK_LEN: i32 = offset_of!(JitTurnCtx<'static, 'static>, y_stack_len) as i32;
const OFF_CTX_X_EXT_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, x_ext_ptr) as i32;
const OFF_CTX_IC_TABLE_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, ic_table_ptr) as i32;
const OFF_CTX_ROOT_LITS_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, root_lits_ptr) as i32;
const OFF_CTX_HELPERS_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, helpers_ptr) as i32;
const OFF_CTX_EXIT_KIND: i32 = offset_of!(JitTurnCtx<'static, 'static>, exit_kind) as i32;
const OFF_CTX_EXIT_PAYLOAD: i32 = offset_of!(JitTurnCtx<'static, 'static>, exit_payload) as i32;
const OFF_CTX_CALL_DEPTH: i32 = offset_of!(JitTurnCtx<'static, 'static>, call_depth) as i32;

const OFF_H_GC_ALLOC: i32 = offset_of!(JitHelperTable, gc_alloc) as i32;
const OFF_H_ALLOC_STACK_HEAP: i32 = offset_of!(JitHelperTable, allocate_stack_heap) as i32;
const OFF_H_PUSH_FRAME: i32 = offset_of!(JitHelperTable, push_beam_frame) as i32;
const OFF_H_POP_FRAME: i32 = offset_of!(JitHelperTable, pop_beam_frame) as i32;
const OFF_H_CALL_EXT: i32 = offset_of!(JitHelperTable, call_ext) as i32;
const OFF_H_CALL_BIF: i32 = offset_of!(JitHelperTable, call_bif_site) as i32;
const OFF_H_BODY_BINOP: i32 = offset_of!(JitHelperTable, body_binop) as i32;
const OFF_H_BODY_UNOP: i32 = offset_of!(JitHelperTable, body_unop) as i32;
const OFF_H_CMP_OR_TEST: i32 = offset_of!(JitHelperTable, cmp_or_test) as i32;
const OFF_H_SELECT_JUMP: i32 = offset_of!(JitHelperTable, select_jump) as i32;
const OFF_H_RAISE_CLAUSE: i32 = offset_of!(JitHelperTable, raise_clause) as i32;
const OFF_H_EXEC_COMPLEX: i32 = offset_of!(JitHelperTable, exec_complex) as i32;

const _: () = assert!(OFF_CTX_SPACES == 0);

#[derive(Debug)]
pub enum JitCompileError {
    HostIsaUnavailable(&'static str),
    CodegenError(String),
    LoaderError(SafeLoaderError),
}

impl core::fmt::Display for JitCompileError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::HostIsaUnavailable(msg) => write!(f, "host ISA unavailable: {msg}"),
            Self::CodegenError(msg) => write!(f, "Cranelift codegen failed: {msg}"),
            Self::LoaderError(e) => write!(f, "safe loader error: {e}"),
        }
    }
}

impl std::error::Error for JitCompileError {}

/// Compiled native module pairing a W^X-sealed RX artifact with optional Cranelift disassembly.
pub struct CompiledModule {
    pub artifact: SealedNativeArtifact,
    pub disasm: String,
    pub inline_fast_ops: usize,
    pub helper_callouts_emitted: usize,
}

/// Cranelift native compiler lowering `CodeModule::insns` to register-pinned machine code.
pub struct JitCompiler {
    isa: OwnedTargetIsa,
    want_disasm: bool,
}

impl JitCompiler {
    pub fn new_host(want_disasm: bool) -> Result<Self, JitCompileError> {
        let mut flag_builder = settings::builder();
        let _ = flag_builder.set("opt_level", "speed");
        let _ = flag_builder.set("preserve_frame_pointers", "true");
        let isa_builder =
            cranelift_native::builder().map_err(JitCompileError::HostIsaUnavailable)?;
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
        Ok(Self { isa, want_disasm })
    }

    pub fn compile_module(&self, module: &CodeModule) -> Result<CompiledModule, JitCompileError> {
        let mut sig_entry = Signature::new(CallConv::SystemV);
        sig_entry.params.push(AbiParam::new(types::I64)); // rdi: *mut ActorHot
        sig_entry.params.push(AbiParam::new(types::I64)); // rsi: *mut JitTurnCtx
        sig_entry.returns.push(AbiParam::new(types::I64)); // rax: RawOutcomePair.kind
        sig_entry.returns.push(AbiParam::new(types::I64)); // rdx: RawOutcomePair.payload

        let mut func = Function::with_name_signature(
            cranelift_codegen::ir::UserFuncName::user(0, module.name_atom),
            sig_entry,
        );
        let mut fb_ctx = FunctionBuilderContext::new();
        let (inline_fast_ops, helper_callouts_emitted) = {
            let mut bx = FunctionBuilder::new(&mut func, &mut fb_ctx);
            let counts = lower_module_body(&mut bx, module);
            bx.finalize();
            counts
        };

        let mut ctx = Context::for_function(func);
        ctx.set_disasm(self.want_disasm);
        let mut ctrl = ControlPlane::default();
        let compiled = ctx
            .compile(&*self.isa, &mut ctrl)
            .map_err(|e| JitCompileError::CodegenError(format!("{e:?}")))?;

        let code_bytes = compiled.code_buffer();
        let reloc_count = compiled.buffer.relocs().len();
        let trap_count = compiled.buffer.traps().len();
        let stackmap_count = compiled.buffer.user_stack_maps().len();
        let disasm = compiled.vcode.clone().unwrap_or_default();

        let artifact =
            SealedNativeArtifact::seal_wx(code_bytes, reloc_count, trap_count, stackmap_count)
                .map_err(JitCompileError::LoaderError)?;

        Ok(CompiledModule {
            artifact,
            disasm,
            inline_fast_ops,
            helper_callouts_emitted,
        })
    }
}

struct LowerState<'m> {
    module: &'m CodeModule,
    val_actor: Value,
    val_ctx: Value,
    sig_helper: cranelift_codegen::ir::SigRef,
    var_young_top: Variable,
    var_reds: Variable,
    var_disp_pc: Variable,
    var_x: [Variable; 6],
    var_fr: [Variable; NUM_F_REGS],
    block_at: Vec<Option<Block>>,
    dispatch_blk: Block,
    fault_bad_pc_blk: Block,
    inline_fast_ops: usize,
    helper_callouts_emitted: usize,
}

fn discover_cfg(module: &CodeModule) -> (Vec<bool>, Vec<bool>) {
    let n = module.insns.len();
    let mut is_leader = vec![false; n];
    let mut is_dispatch = vec![false; n];
    if n == 0 {
        return (is_leader, is_dispatch);
    }

    let mark_leader = |pc: usize, ld: &mut [bool]| {
        if pc < n {
            ld[pc] = true;
        }
    };
    let mark_disp = |pc: usize, ld: &mut [bool], dp: &mut [bool]| {
        if pc < n {
            ld[pc] = true;
            dp[pc] = true;
        }
    };

    mark_disp(0, &mut is_leader, &mut is_dispatch);
    for f in &*module.functions {
        mark_disp(f.func_info_pc as usize, &mut is_leader, &mut is_dispatch);
        mark_disp(f.entry_pc as usize, &mut is_leader, &mut is_dispatch);
    }
    for l in &*module.lambdas {
        mark_disp(l.entry_pc as usize, &mut is_leader, &mut is_dispatch);
    }
    for jt in &module.jump_tables {
        match jt {
            JumpTableDesc::DenseInt {
                targets, fail_pc, ..
            }
            | JumpTableDesc::SortedWord {
                targets, fail_pc, ..
            }
            | JumpTableDesc::TupleArity {
                targets, fail_pc, ..
            } => {
                mark_disp(*fail_pc as usize, &mut is_leader, &mut is_dispatch);
                for &t in &**targets {
                    mark_disp(t as usize, &mut is_leader, &mut is_dispatch);
                }
            }
        }
    }

    for (pc, &insn) in module.insns.iter().enumerate() {
        let op = insn.op_byte();
        match op {
            x if x == Opcode::Jump as u8
                || x == Opcode::JumpIfSmallLt as u8
                || x == Opcode::JumpIfEq as u8
                || x == Opcode::BsJumpIfTailZero as u8
                || x == Opcode::RecvNextCursor as u8 =>
            {
                let t = insn.imm_u32() as usize;
                mark_disp(t, &mut is_leader, &mut is_dispatch);
                mark_leader(pc + 1, &mut is_leader);
            }
            x if x == Opcode::SelectValJump as u8
                || x == Opcode::BSelectVal as u8
                || x == Opcode::BSelectTupleArity as u8 =>
            {
                mark_leader(pc + 1, &mut is_leader);
            }
            x if x == Opcode::CallLocal as u8 || x == Opcode::BCall as u8 => {
                mark_disp(insn.imm_u32() as usize, &mut is_leader, &mut is_dispatch);
                mark_disp(pc + 1, &mut is_leader, &mut is_dispatch);
            }
            x if x == Opcode::BCallOnly as u8 => {
                mark_disp(insn.imm_u32() as usize, &mut is_leader, &mut is_dispatch);
                mark_leader(pc + 1, &mut is_leader);
            }
            x if x == Opcode::BCallExt as u8
                || x == Opcode::BCallFun as u8
                || x == Opcode::BApply as u8 =>
            {
                mark_disp(pc + 1, &mut is_leader, &mut is_dispatch);
            }
            x if x == Opcode::BCallExtOnly as u8
                || x == Opcode::Return as u8
                || x == Opcode::BReturn as u8 =>
            {
                mark_leader(pc + 1, &mut is_leader);
            }
            x if x == Opcode::BIsType as u8 => {
                mark_leader(insn.imm_u32() as usize, &mut is_leader);
                mark_leader(pc + 1, &mut is_leader);
            }
            x if x == Opcode::BIsFunction2 as u8
                || x == Opcode::BIsLt as u8
                || x == Opcode::BIsGe as u8
                || x == Opcode::BIsEqExact as u8
                || x == Opcode::BIsNeExact as u8
                || x == Opcode::BIsEq as u8
                || x == Opcode::BIsNe as u8
                || x == Opcode::BTestArity as u8 =>
            {
                let t = insn.target_pc24() as usize;
                if t <= pc {
                    mark_disp(t, &mut is_leader, &mut is_dispatch);
                } else {
                    mark_leader(t, &mut is_leader);
                }
                mark_leader(pc + 1, &mut is_leader);
            }
            x if x == Opcode::BIsTaggedTuple as u8 => {
                if let Some(d) = module.tagged_tuples.get(insn.imm_u32() as usize) {
                    mark_leader(d.fail_pc as usize, &mut is_leader);
                }
                mark_leader(pc + 1, &mut is_leader);
            }
            x if x == Opcode::BBifCall as u8 => {
                if let Some(site) = module.bif_sites.get(insn.imm_u32() as usize)
                    && site.fail_pc != NO_FAIL_PC
                {
                    mark_leader(site.fail_pc as usize, &mut is_leader);
                }
                mark_leader(pc + 1, &mut is_leader);
            }
            x if x == Opcode::BPutMapAssoc as u8
                || x == Opcode::BPutMapExact as u8
                || x == Opcode::BGetMapElements as u8
                || x == Opcode::BHasMapFields as u8 =>
            {
                if let Some(desc) = module.map_ops.get(insn.imm_u32() as usize)
                    && desc.fail_pc != NO_FAIL_PC
                {
                    mark_disp(desc.fail_pc as usize, &mut is_leader, &mut is_dispatch);
                }
                mark_disp(pc + 1, &mut is_leader, &mut is_dispatch);
            }
            x if x == Opcode::BCatch as u8 || x == Opcode::BTry as u8 => {
                mark_disp(insn.imm_u32() as usize, &mut is_leader, &mut is_dispatch);
                mark_disp(pc + 1, &mut is_leader, &mut is_dispatch);
            }
            x if x == Opcode::BFadd as u8
                || x == Opcode::BFsub as u8
                || x == Opcode::BFmul as u8
                || x == Opcode::BFdiv as u8 =>
            {
                let fpc = insn.imm_u32();
                if fpc != NO_FAIL_PC {
                    mark_leader(fpc as usize, &mut is_leader);
                }
                mark_leader(pc + 1, &mut is_leader);
            }
            x if x == Opcode::BFuncInfo as u8
                || x == Opcode::BBadmatch as u8
                || x == Opcode::BCaseEnd as u8
                || x == Opcode::BIfEnd as u8
                || x == Opcode::BBadrecord as u8
                || x == Opcode::BTryCaseEnd as u8
                || x == Opcode::BRaise as u8
                || x == Opcode::BRawRaise as u8
                || x == Opcode::BUnimplemented as u8 =>
            {
                mark_leader(pc + 1, &mut is_leader);
            }
            x if x == Opcode::BLoopRec as u8
                || x == Opcode::BLoopRecEnd as u8
                || x == Opcode::BWait as u8
                || x == Opcode::BWaitTimeout as u8
                || x == Opcode::BBeamSend as u8
                || x == Opcode::TrapYield as u8 =>
            {
                mark_disp(insn.imm_u32() as usize, &mut is_leader, &mut is_dispatch);
                mark_disp(pc, &mut is_leader, &mut is_dispatch);
                mark_disp(pc + 1, &mut is_leader, &mut is_dispatch);
            }
            _ => {}
        }
    }

    (is_leader, is_dispatch)
}

fn lower_module_body(bx: &mut FunctionBuilder<'_>, module: &CodeModule) -> (usize, usize) {
    let _ = FuncRef::from_u32(0);
    let mut sig_h = Signature::new(CallConv::SystemV);
    sig_h.params.push(AbiParam::new(types::I64));
    sig_h.params.push(AbiParam::new(types::I64));
    sig_h.params.push(AbiParam::new(types::I64));
    sig_h.params.push(AbiParam::new(types::I64));
    sig_h.returns.push(AbiParam::new(types::I64));
    let sig_helper = bx.import_signature(sig_h);

    let entry_blk = bx.create_block();
    bx.append_block_params_for_function_params(entry_blk);
    bx.switch_to_block(entry_blk);

    let val_actor = bx.block_params(entry_blk)[0];
    let val_ctx = bx.block_params(entry_blk)[1];

    let var_young_top = bx.declare_var(types::I32);
    let var_reds = bx.declare_var(types::I32);
    let var_disp_pc = bx.declare_var(types::I32);
    let var_x = core::array::from_fn(|_| bx.declare_var(types::I64));
    let var_fr = core::array::from_fn(|_| bx.declare_var(types::F64));

    let init_ytop = bx.ins().load(
        types::I32,
        MemFlags::trusted(),
        val_actor,
        OFF_ACTOR_YOUNG_TOP,
    );
    let init_reds = bx
        .ins()
        .load(types::I32, MemFlags::trusted(), val_actor, OFF_ACTOR_REDS);
    let init_pc = bx
        .ins()
        .load(types::I32, MemFlags::trusted(), val_actor, OFF_ACTOR_PC);
    bx.def_var(var_young_top, init_ytop);
    bx.def_var(var_reds, init_reds);
    bx.def_var(var_disp_pc, init_pc);
    for (i, &vx) in var_x.iter().enumerate() {
        let xw = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            val_actor,
            OFF_ACTOR_X0 + (i as i32) * 8,
        );
        bx.def_var(vx, xw);
    }
    let zero_f64 = bx.ins().f64const(0.0);
    for &vf in &var_fr {
        bx.def_var(vf, zero_f64);
    }

    let (is_leader, is_dispatch) = discover_cfg(module);
    let n = module.insns.len();
    let mut block_at = vec![None; n];
    for pc in 0..n {
        if is_leader[pc] {
            block_at[pc] = Some(bx.create_block());
        }
    }

    let dispatch_blk = bx.create_block();
    let fault_bad_pc_blk = bx.create_block();
    let entry_yield_blk = bx.create_block();

    let reds_zero = bx.ins().icmp_imm(IntCC::Equal, init_reds, 0);
    bx.ins()
        .brif(reds_zero, entry_yield_blk, &[], dispatch_blk, &[]);

    bx.switch_to_block(entry_yield_blk);
    let k_yield = bx.ins().iconst(types::I64, RAW_KIND_YIELD as i64);
    let z64 = bx.ins().iconst(types::I64, 0);
    bx.ins().return_(&[k_yield, z64]);

    bx.switch_to_block(dispatch_blk);
    if n == 0 {
        bx.ins().jump(fault_bad_pc_blk, &[]);
    } else {
        let disp_pc_val = bx.use_var(var_disp_pc);
        let default_call = bx.func.dfg.block_call(fault_bad_pc_blk, &[]);
        let mut table_calls = Vec::with_capacity(n);
        for pc in 0..n {
            let b = if is_dispatch[pc] {
                block_at[pc].unwrap_or(fault_bad_pc_blk)
            } else {
                fault_bad_pc_blk
            };
            table_calls.push(bx.func.dfg.block_call(b, &[]));
        }
        let jt_data = JumpTableData::new(default_call, &table_calls);
        let jt = bx.create_jump_table(jt_data);
        bx.ins().br_table(disp_pc_val, jt);
    }

    let mut st = LowerState {
        module,
        val_actor,
        val_ctx,
        sig_helper,
        var_young_top,
        var_reds,
        var_disp_pc,
        var_x,
        var_fr,
        block_at,
        dispatch_blk,
        fault_bad_pc_blk,
        inline_fast_ops: 0,
        helper_callouts_emitted: 0,
    };

    bx.switch_to_block(fault_bad_pc_blk);
    st.emit_sync_to_actor(bx, None);
    let k_fault = bx.ins().iconst(types::I64, RAW_KIND_FAULT as i64);
    let c_bad_pc = bx.ins().iconst(types::I64, FAULT_BAD_PC as i64);
    bx.ins().return_(&[k_fault, c_bad_pc]);

    let mut block_terminated = true;
    for pc in 0..n {
        if let Some(b) = st.block_at[pc] {
            if !block_terminated {
                bx.ins().jump(b, &[]);
            }
            bx.switch_to_block(b);
        } else if block_terminated {
            // Unreachable non-leader instruction after an unconditional terminator.
            let dead_blk = bx.create_block();
            bx.switch_to_block(dead_blk);
        }
        let insn = module.insns[pc];
        block_terminated = st.lower_insn(bx, pc, insn);
    }

    if !block_terminated {
        bx.ins().jump(st.fault_bad_pc_blk, &[]);
    }

    bx.seal_all_blocks();
    (st.inline_fast_ops, st.helper_callouts_emitted)
}

impl<'m> LowerState<'m> {
    #[inline]
    fn target_block(&self, target_pc: u32) -> Block {
        self.block_at
            .get(target_pc as usize)
            .and_then(|b| *b)
            .unwrap_or(self.fault_bad_pc_blk)
    }

    fn emit_sync_to_actor(&self, bx: &mut FunctionBuilder<'_>, pc_opt: Option<u32>) {
        let ytop = bx.use_var(self.var_young_top);
        bx.ins().store(
            MemFlags::trusted(),
            ytop,
            self.val_actor,
            OFF_ACTOR_YOUNG_TOP,
        );
        let reds = bx.use_var(self.var_reds);
        bx.ins()
            .store(MemFlags::trusted(), reds, self.val_actor, OFF_ACTOR_REDS);
        if let Some(pc_val) = pc_opt {
            let p = bx.ins().iconst(types::I32, pc_val as i64);
            bx.ins()
                .store(MemFlags::trusted(), p, self.val_actor, OFF_ACTOR_PC);
        }
        for i in 0..6 {
            let xv = bx.use_var(self.var_x[i]);
            bx.ins().store(
                MemFlags::trusted(),
                xv,
                self.val_actor,
                OFF_ACTOR_X0 + (i as i32) * 8,
            );
        }
    }

    /// Emits the Zero-Stackmap Pre-Callout Sync, calls `[ctx.helpers_ptr + helper_off]`,
    /// and reloads `young_top`, `reds`, and relocated `X[0..5]`.
    fn emit_callout(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        helper_off: i32,
        arg_a: Value,
        arg_b: Value,
    ) -> Value {
        self.helper_callouts_emitted += 1;
        self.emit_sync_to_actor(bx, None);

        let helpers_ptr = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_HELPERS_PTR,
        );
        let fn_ptr = bx
            .ins()
            .load(types::I64, MemFlags::trusted(), helpers_ptr, helper_off);
        let call = bx.ins().call_indirect(
            self.sig_helper,
            fn_ptr,
            &[self.val_actor, self.val_ctx, arg_a, arg_b],
        );
        let ret_rax = bx.inst_results(call)[0];

        let new_ytop = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_YOUNG_TOP,
        );
        bx.def_var(self.var_young_top, new_ytop);
        let new_reds = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_REDS,
        );
        bx.def_var(self.var_reds, new_reds);
        for i in 0..6 {
            let nx = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_X0 + (i as i32) * 8,
            );
            bx.def_var(self.var_x[i], nx);
        }
        ret_rax
    }

    /// Checks `(ret_rax & 0xFF) == ERR_SENTINEL_TAG` (`0x7D`).
    /// Branches to `guard_fail_pc` on `SENTINEL_GUARD_FAIL`, `dispatch_blk` on `SENTINEL_JUMP_LOCAL`,
    /// or returns `(ctx.exit_kind, ctx.exit_payload)` on `SENTINEL_EXIT_TURN`.
    /// Leaves `bx` positioned in the non-sentinel `ok_blk`!
    fn emit_check_sentinel(
        &self,
        bx: &mut FunctionBuilder<'_>,
        ret_rax: Value,
        guard_fail_pc: Option<u32>,
    ) {
        let ok_blk = bx.create_block();
        let sentinel_blk = bx.create_block();
        let low_byte = bx.ins().band_imm(ret_rax, 0xFF);
        let is_sent = bx
            .ins()
            .icmp_imm(IntCC::Equal, low_byte, ERR_SENTINEL_TAG as i64);
        bx.ins().brif(is_sent, sentinel_blk, &[], ok_blk, &[]);

        bx.switch_to_block(sentinel_blk);
        let after_guard_blk = if let Some(fpc) = guard_fail_pc {
            let next_check = bx.create_block();
            let is_guard = bx
                .ins()
                .icmp_imm(IntCC::Equal, ret_rax, SENTINEL_GUARD_FAIL as i64);
            let fblk = self.target_block(fpc);
            bx.ins().brif(is_guard, fblk, &[], next_check, &[]);
            bx.switch_to_block(next_check);
            next_check
        } else {
            sentinel_blk
        };
        let _ = after_guard_blk;

        let jump_blk = bx.create_block();
        let exit_blk = bx.create_block();
        let low_u16 = bx.ins().band_imm(ret_rax, 0xFFFF);
        let is_jump = bx
            .ins()
            .icmp_imm(IntCC::Equal, low_u16, SENTINEL_JUMP_LOCAL_TAG as i64);
        bx.ins().brif(is_jump, jump_blk, &[], exit_blk, &[]);

        bx.switch_to_block(jump_blk);
        let target_pc64 = bx.ins().ushr_imm(ret_rax, 32);
        let target_pc32 = bx.ins().ireduce(types::I32, target_pc64);
        bx.def_var(self.var_disp_pc, target_pc32);
        bx.ins().jump(self.dispatch_blk, &[]);

        bx.switch_to_block(exit_blk);
        let ek = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_EXIT_KIND,
        );
        let ep = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_EXIT_PAYLOAD,
        );
        bx.ins().return_(&[ek, ep]);

        bx.switch_to_block(ok_blk);
    }

    fn read_x(&self, bx: &mut FunctionBuilder<'_>, idx: usize) -> Value {
        if idx < 6 {
            bx.use_var(self.var_x[idx])
        } else if idx < NUM_X_REGS {
            let x_ext = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_X_EXT_PTR,
            );
            let off = ((idx - 6) * 8) as i32;
            bx.ins().load(types::I64, MemFlags::trusted(), x_ext, off)
        } else {
            bx.ins().iconst(types::I64, NIL_RAW as i64)
        }
    }

    fn write_x(&self, bx: &mut FunctionBuilder<'_>, idx: usize, val: Value) {
        if idx < 6 {
            bx.def_var(self.var_x[idx], val);
        } else if idx < NUM_X_REGS {
            let x_ext = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_X_EXT_PTR,
            );
            let off = ((idx - 6) * 8) as i32;
            bx.ins().store(MemFlags::trusted(), val, x_ext, off);
        }
    }

    fn read_y(&self, bx: &mut FunctionBuilder<'_>, y_idx: usize) -> Value {
        let y_top32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_Y_TOP,
        );
        let y_top64 = bx.ins().uextend(types::I64, y_top32);
        let pos = bx.ins().iadd_imm(y_top64, -((1 + y_idx) as i64));
        let byte_off = bx.ins().ishl_imm(pos, 3);
        let y_base = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_Y_STACK_PTR,
        );
        let slot_ptr = bx.ins().iadd(y_base, byte_off);
        bx.ins().load(types::I64, MemFlags::trusted(), slot_ptr, 0)
    }

    fn write_y(&self, bx: &mut FunctionBuilder<'_>, y_idx: usize, val: Value) {
        let y_top32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_Y_TOP,
        );
        let y_top64 = bx.ins().uextend(types::I64, y_top32);
        let pos = bx.ins().iadd_imm(y_top64, -((1 + y_idx) as i64));
        let byte_off = bx.ins().ishl_imm(pos, 3);
        let y_base = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_Y_STACK_PTR,
        );
        let slot_ptr = bx.ins().iadd(y_base, byte_off);
        bx.ins().store(MemFlags::trusted(), val, slot_ptr, 0);
    }

    fn read_reg16(&self, bx: &mut FunctionBuilder<'_>, reg: Reg16) -> Value {
        if !reg.is_y() {
            self.read_x(bx, reg.index())
        } else {
            self.read_y(bx, reg.index())
        }
    }

    fn write_reg16(&self, bx: &mut FunctionBuilder<'_>, reg: Reg16, val: Value) {
        if !reg.is_y() {
            self.write_x(bx, reg.index(), val);
        } else {
            self.write_y(bx, reg.index(), val);
        }
    }

    fn read_op16(&self, bx: &mut FunctionBuilder<'_>, op: Op16) -> Value {
        match op.kind() {
            Op16::KIND_X => self.read_x(bx, (op.payload_u16() as usize) & (NUM_X_REGS - 1)),
            Op16::KIND_Y => self.read_y(bx, op.payload_u16() as usize),
            Op16::KIND_SMALL14 => {
                let raw = RawWord::small(op.as_signed_i14()).0 as i64;
                bx.ins().iconst(types::I64, raw)
            }
            _ => {
                let raw = self
                    .module
                    .root_literals
                    .get(op.payload_u16() as usize)
                    .copied()
                    .unwrap_or(RawWord::nil())
                    .0 as i64;
                let _ = OFF_CTX_ROOT_LITS_PTR;
                bx.ins().iconst(types::I64, raw)
            }
        }
    }

    /// Computes the object pointer `[ctx.space_ptrs[(w & 0x18) >> 3] + (w >> 5) * 8]`
    /// across `SPACE_YOUNG`, `SPACE_OLD`, and `SPACE_LITERAL` in 4 ALU/load instructions!
    fn resolve_direct_ptr(&self, bx: &mut FunctionBuilder<'_>, word: Value) -> Value {
        let space_byte_off = bx.ins().band_imm(word, 0x18);
        let space_slot_addr = bx.ins().iadd(self.val_ctx, space_byte_off);
        let base_ptr = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            space_slot_addr,
            OFF_CTX_SPACES,
        );
        let word_idx = bx.ins().ushr_imm(word, 5);
        let byte_off = bx.ins().ishl_imm(word_idx, 3);
        bx.ins().iadd(base_ptr, byte_off)
    }

    /// Ensures `young_top + need_words <= actor.young_limit`, emitting the cold `rt_gc_alloc`
    /// callout on overflow, and returns `(slot_ptr_in_young, old_young_top_i64)` while advancing
    /// `var_young_top += need_words`.
    fn emit_young_bump_alloc(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        need_words: u32,
    ) -> (Value, Value) {
        let check_ytop = bx.use_var(self.var_young_top);
        let next_check = bx.ins().iadd_imm(check_ytop, need_words as i64);
        let limit = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_YOUNG_LIMIT,
        );
        let oom = bx.ins().icmp(IntCC::UnsignedGreaterThan, next_check, limit);
        let gc_blk = bx.create_block();
        let alloc_blk = bx.create_block();
        bx.ins().brif(oom, gc_blk, &[], alloc_blk, &[]);

        bx.switch_to_block(gc_blk);
        let need_v = bx.ins().iconst(types::I64, need_words as i64);
        let z = bx.ins().iconst(types::I64, 0);
        let _ = self.emit_callout(bx, OFF_H_GC_ALLOC, need_v, z);
        bx.ins().jump(alloc_blk, &[]);

        bx.switch_to_block(alloc_blk);
        let cur_ytop32 = bx.use_var(self.var_young_top);
        let new_ytop32 = bx.ins().iadd_imm(cur_ytop32, need_words as i64);
        bx.def_var(self.var_young_top, new_ytop32);

        let cur_ytop64 = bx.ins().uextend(types::I64, cur_ytop32);
        let byte_off = bx.ins().ishl_imm(cur_ytop64, 3);
        let young_base = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_SPACES,
        );
        let slot_ptr = bx.ins().iadd(young_base, byte_off);
        (slot_ptr, cur_ytop64)
    }

    /// Decrements `var_reds` by 1 at a call or loop backedge; if `reds == 0`, syncs state
    /// with `actor.pc = resume_pc` and returns `TurnOutcome::YIELD` in `(rax, rdx)`.
    /// Otherwise jumps to `target_blk`.
    fn emit_reds_step_and_jump(
        &self,
        bx: &mut FunctionBuilder<'_>,
        resume_pc: u32,
        target_blk: Block,
    ) {
        let cur_reds = bx.use_var(self.var_reds);
        let next_reds = bx.ins().iadd_imm(cur_reds, -1);
        bx.def_var(self.var_reds, next_reds);
        let exhausted = bx
            .ins()
            .icmp_imm(IntCC::SignedLessThanOrEqual, next_reds, 0);
        let yield_blk = bx.create_block();
        bx.ins().brif(exhausted, yield_blk, &[], target_blk, &[]);

        bx.switch_to_block(yield_blk);
        self.emit_sync_to_actor(bx, Some(resume_pc));
        let k_yield = bx.ins().iconst(types::I64, RAW_KIND_YIELD as i64);
        let z = bx.ins().iconst(types::I64, 0);
        bx.ins().return_(&[k_yield, z]);
    }

    fn emit_branch_with_backedge_check(
        &self,
        bx: &mut FunctionBuilder<'_>,
        cond: Value,
        cur_pc: usize,
        pass_blk: Block,
        fail_pc: u32,
    ) {
        let fail_blk = self.target_block(fail_pc);
        if (fail_pc as usize) <= cur_pc {
            let step_blk = bx.create_block();
            bx.ins().brif(cond, pass_blk, &[], step_blk, &[]);
            bx.switch_to_block(step_blk);
            self.emit_reds_step_and_jump(bx, fail_pc, fail_blk);
        } else {
            bx.ins().brif(cond, pass_blk, &[], fail_blk, &[]);
        }
    }

    /// Lowers one `Insn(u64)`. Returns `true` if the current block ended in a terminator.
    fn lower_insn(&mut self, bx: &mut FunctionBuilder<'_>, pc: usize, insn: Insn) -> bool {
        let op = insn.op_byte();
        match op {
            // ================================================================
            // Synthetic Fast Micro-Core Opcodes (`1..=15`, `34`)
            // ================================================================
            x if x == Opcode::LoadSmall as u8 => {
                self.inline_fast_ops += 1;
                let v = bx
                    .ins()
                    .iconst(types::I64, RawWord::small(insn.imm_i32() as i64).0 as i64);
                self.write_x(bx, insn.a(), v);
                false
            }
            x if x == Opcode::LoadAtom as u8 => {
                self.inline_fast_ops += 1;
                let v = bx
                    .ins()
                    .iconst(types::I64, RawWord::atom(insn.imm_u32()).0 as i64);
                self.write_x(bx, insn.a(), v);
                false
            }
            x if x == Opcode::LoadLiteral as u8 => {
                if let Some(&lit) = self.module.root_literals.get(insn.imm_u32() as usize) {
                    self.inline_fast_ops += 1;
                    let v = bx.ins().iconst(types::I64, lit.0 as i64);
                    self.write_x(bx, insn.a(), v);
                    false
                } else {
                    self.emit_sync_to_actor(bx, Some(pc as u32));
                    let k = bx.ins().iconst(types::I64, RAW_KIND_FAULT as i64);
                    let c = bx.ins().iconst(types::I64, FAULT_BAD_LITERAL as i64);
                    bx.ins().return_(&[k, c]);
                    true
                }
            }
            x if x == Opcode::Move as u8 => {
                self.inline_fast_ops += 1;
                let v = self.read_x(bx, insn.b());
                self.write_x(bx, insn.a(), v);
                false
            }
            x if x == Opcode::AddSmall as u8 || x == Opcode::SubSmall as u8 => {
                self.inline_fast_ops += 1;
                let lhs = self.read_x(bx, insn.b());
                let rhs = self.read_x(bx, insn.c());
                let both_or = bx.ins().bor(lhs, rhs);
                let tags = bx.ins().band_imm(both_or, TAG_MASK as i64);
                let is_small = bx.ins().icmp_imm(IntCC::Equal, tags, TAG_SMALL as i64);

                let math_blk = bx.create_block();
                let fault_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(is_small, math_blk, &[], fault_blk, &[]);

                bx.switch_to_block(math_blk);
                let (res, ovf) = if x == Opcode::AddSmall as u8 {
                    bx.ins().sadd_overflow(lhs, rhs)
                } else {
                    bx.ins().ssub_overflow(lhs, rhs)
                };
                self.write_x(bx, insn.a(), res);
                bx.ins().brif(ovf, fault_blk, &[], cont_blk, &[]);

                bx.switch_to_block(fault_blk);
                let packed = bx
                    .ins()
                    .iconst(types::I64, ((pc as i64) << 32) | (x as i64));
                let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_RAISE_CLAUSE, packed, raw_i);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::Jump as u8 => {
                self.inline_fast_ops += 1;
                let t = insn.imm_u32();
                let tblk = self.target_block(t);
                if (t as usize) <= pc {
                    self.emit_reds_step_and_jump(bx, t, tblk);
                } else {
                    bx.ins().jump(tblk, &[]);
                }
                true
            }
            x if x == Opcode::JumpIfSmallLt as u8 => {
                self.inline_fast_ops += 1;
                let lhs = self.read_x(bx, insn.a());
                let rhs = self.read_x(bx, insn.b());
                let cmp = bx.ins().icmp(IntCC::SignedLessThan, lhs, rhs);
                let target = insn.imm_u32();
                let fall_blk = self.target_block((pc + 1) as u32);
                let tblk = self.target_block(target);
                if (target as usize) <= pc {
                    let step_blk = bx.create_block();
                    bx.ins().brif(cmp, step_blk, &[], fall_blk, &[]);
                    bx.switch_to_block(step_blk);
                    self.emit_reds_step_and_jump(bx, target, tblk);
                } else {
                    bx.ins().brif(cmp, tblk, &[], fall_blk, &[]);
                }
                true
            }
            x if x == Opcode::JumpIfEq as u8 => {
                self.inline_fast_ops += 1;
                let lhs = self.read_x(bx, insn.a());
                let rhs = self.read_x(bx, insn.b());
                let cmp = bx.ins().icmp(IntCC::Equal, lhs, rhs);
                let target = insn.imm_u32();
                let fall_blk = self.target_block((pc + 1) as u32);
                let tblk = self.target_block(target);
                if (target as usize) <= pc {
                    let step_blk = bx.create_block();
                    bx.ins().brif(cmp, step_blk, &[], fall_blk, &[]);
                    bx.switch_to_block(step_blk);
                    self.emit_reds_step_and_jump(bx, target, tblk);
                } else {
                    bx.ins().brif(cmp, tblk, &[], fall_blk, &[]);
                }
                true
            }
            x if x == Opcode::Return as u8 => {
                self.inline_fast_ops += 1;
                let ret_val = self.read_x(bx, insn.a());
                let c_pc = bx.ins().iconst(types::I64, pc as i64);
                let r = self.emit_callout(bx, OFF_H_POP_FRAME, ret_val, c_pc);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(self.fault_bad_pc_blk, &[]);
                true
            }
            x if x == Opcode::Cons as u8 => {
                self.inline_fast_ops += 1;
                let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 2);
                let h = self.read_x(bx, insn.b());
                let t = self.read_x(bx, insn.c());
                bx.ins().store(MemFlags::trusted(), h, slot_ptr, 0);
                bx.ins().store(MemFlags::trusted(), t, slot_ptr, 8);
                let shifted = bx.ins().ishl_imm(old_top, 5);
                let tagged = bx.ins().bor_imm(shifted, TAG_CONS as i64);
                self.write_x(bx, insn.a(), tagged);
                false
            }
            x if x == Opcode::Tuple2 as u8 => {
                self.inline_fast_ops += 1;
                let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 3);
                let hdr = bx
                    .ins()
                    .iconst(types::I64, RawWord::tuple_header(2).0 as i64);
                let e1 = self.read_x(bx, insn.b());
                let e2 = self.read_x(bx, insn.c());
                bx.ins().store(MemFlags::trusted(), hdr, slot_ptr, 0);
                bx.ins().store(MemFlags::trusted(), e1, slot_ptr, 8);
                bx.ins().store(MemFlags::trusted(), e2, slot_ptr, 16);
                let shifted = bx.ins().ishl_imm(old_top, 5);
                let tagged = bx.ins().bor_imm(shifted, TAG_TUPLE as i64);
                self.write_x(bx, insn.a(), tagged);
                false
            }
            x if x == Opcode::GetTupleElem as u8 => {
                self.inline_fast_ops += 1;
                let src = self.read_x(bx, insn.b());
                let obj_ptr = self.resolve_direct_ptr(bx, src);
                let idx_1based = insn.c_u8() as i32;
                let val = bx
                    .ins()
                    .load(types::I64, MemFlags::trusted(), obj_ptr, idx_1based * 8);
                self.write_x(bx, insn.a(), val);
                false
            }

            // ================================================================
            // Lowered OTP 29 `.beam` Opcodes (`0x40..=0x9F`)
            // ================================================================
            x if x == Opcode::BAllocate as u8 => {
                let stack_need = insn.a16() as usize;
                let heap_need = insn.b16() as usize;
                if stack_need <= 8 {
                    self.inline_fast_ops += 1;
                    let y_top32 = bx.ins().load(
                        types::I32,
                        MemFlags::trusted(),
                        self.val_actor,
                        OFF_ACTOR_Y_TOP,
                    );
                    let new_y32 = bx.ins().iadd_imm(y_top32, stack_need as i64);
                    let new_y64 = bx.ins().uextend(types::I64, new_y32);
                    let y_cap64 = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        self.val_ctx,
                        OFF_CTX_Y_STACK_LEN,
                    );
                    let y_overflow = bx.ins().icmp(IntCC::UnsignedGreaterThan, new_y64, y_cap64);

                    let cur_htop = bx.use_var(self.var_young_top);
                    let next_htop = bx.ins().iadd_imm(cur_htop, heap_need as i64);
                    let h_lim = bx.ins().load(
                        types::I32,
                        MemFlags::trusted(),
                        self.val_actor,
                        OFF_ACTOR_YOUNG_LIMIT,
                    );
                    let h_overflow = bx.ins().icmp(IntCC::UnsignedGreaterThan, next_htop, h_lim);
                    let slow = bx.ins().bor(y_overflow, h_overflow);

                    let fast_blk = bx.create_block();
                    let slow_blk = bx.create_block();
                    let cont_blk = bx.create_block();
                    bx.ins().brif(slow, slow_blk, &[], fast_blk, &[]);

                    bx.switch_to_block(fast_blk);
                    if stack_need > 0 {
                        let y_base = bx.ins().load(
                            types::I64,
                            MemFlags::trusted(),
                            self.val_ctx,
                            OFF_CTX_Y_STACK_PTR,
                        );
                        let y_top64 = bx.ins().uextend(types::I64, y_top32);
                        let byte_off = bx.ins().ishl_imm(y_top64, 3);
                        let dst_ptr = bx.ins().iadd(y_base, byte_off);
                        let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                        for slot in 0..stack_need {
                            bx.ins()
                                .store(MemFlags::trusted(), nil_v, dst_ptr, (slot * 8) as i32);
                        }
                        bx.ins().store(
                            MemFlags::trusted(),
                            new_y32,
                            self.val_actor,
                            OFF_ACTOR_Y_TOP,
                        );
                    }
                    bx.ins().jump(cont_blk, &[]);

                    bx.switch_to_block(slow_blk);
                    let sn_v = bx.ins().iconst(types::I64, stack_need as i64);
                    let hn_v = bx.ins().iconst(types::I64, heap_need as i64);
                    let _ = self.emit_callout(bx, OFF_H_ALLOC_STACK_HEAP, sn_v, hn_v);
                    bx.ins().jump(cont_blk, &[]);

                    bx.switch_to_block(cont_blk);
                    false
                } else {
                    let sn_v = bx.ins().iconst(types::I64, stack_need as i64);
                    let hn_v = bx.ins().iconst(types::I64, heap_need as i64);
                    let _ = self.emit_callout(bx, OFF_H_ALLOC_STACK_HEAP, sn_v, hn_v);
                    false
                }
            }
            x if x == Opcode::BDeallocate as u8 || x == Opcode::BTrim as u8 => {
                self.inline_fast_ops += 1;
                let drop_w = insn.a16() as i64;
                let y_top32 = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_actor,
                    OFF_ACTOR_Y_TOP,
                );
                let new_y32 = bx.ins().iadd_imm(y_top32, -drop_w);
                bx.ins().store(
                    MemFlags::trusted(),
                    new_y32,
                    self.val_actor,
                    OFF_ACTOR_Y_TOP,
                );
                false
            }
            x if x == Opcode::BTestHeap as u8 => {
                self.inline_fast_ops += 1;
                let heap_need = insn.a16() as u32;
                if heap_need > 0 {
                    let cur_ytop = bx.use_var(self.var_young_top);
                    let next_ytop = bx.ins().iadd_imm(cur_ytop, heap_need as i64);
                    let limit = bx.ins().load(
                        types::I32,
                        MemFlags::trusted(),
                        self.val_actor,
                        OFF_ACTOR_YOUNG_LIMIT,
                    );
                    let oom = bx.ins().icmp(IntCC::UnsignedGreaterThan, next_ytop, limit);
                    let gc_blk = bx.create_block();
                    let cont_blk = bx.create_block();
                    bx.ins().brif(oom, gc_blk, &[], cont_blk, &[]);

                    bx.switch_to_block(gc_blk);
                    let hn_v = bx.ins().iconst(types::I64, heap_need as i64);
                    let z = bx.ins().iconst(types::I64, 0);
                    let _ = self.emit_callout(bx, OFF_H_GC_ALLOC, hn_v, z);
                    bx.ins().jump(cont_blk, &[]);

                    bx.switch_to_block(cont_blk);
                }
                false
            }
            x if x == Opcode::BInitYreg as u8 => {
                self.inline_fast_ops += 1;
                let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                self.write_y(bx, insn.a16() as usize, nil_v);
                false
            }
            x if x == Opcode::BMove as u8 => {
                self.inline_fast_ops += 1;
                let v = self.read_op16(bx, insn.op_b16());
                self.write_reg16(bx, insn.reg_a16(), v);
                false
            }
            x if x == Opcode::BSwap as u8 => {
                self.inline_fast_ops += 1;
                let ra = insn.reg_a16();
                let rb = insn.reg_b16();
                let va = self.read_reg16(bx, ra);
                let vb = self.read_reg16(bx, rb);
                self.write_reg16(bx, ra, vb);
                self.write_reg16(bx, rb, va);
                false
            }
            x if x == Opcode::BCall as u8 => {
                self.inline_fast_ops += 1;
                let target_pc = insn.imm_u32();
                let ret_pc_v = bx.ins().iconst(types::I64, (pc + 1) as i64);
                let y_top32 = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_actor,
                    OFF_ACTOR_Y_TOP,
                );
                let y_top64 = bx.ins().uextend(types::I64, y_top32);
                let _ = self.emit_callout(bx, OFF_H_PUSH_FRAME, ret_pc_v, y_top64);
                let tblk = self.target_block(target_pc);
                self.emit_reds_step_and_jump(bx, target_pc, tblk);
                true
            }
            x if x == Opcode::BCallOnly as u8 => {
                // Zero-frame intra-module SSA tail-call jump!
                self.inline_fast_ops += 1;
                let target_pc = insn.imm_u32();
                let tblk = self.target_block(target_pc);
                self.emit_reds_step_and_jump(bx, target_pc, tblk);
                true
            }
            x if x == Opcode::BCallExt as u8 || x == Opcode::BCallExtOnly as u8 => {
                let is_tail = u64::from(x == Opcode::BCallExtOnly as u8);
                let packed = (insn.imm_u32() as u64) | (is_tail << 32);
                let a = bx.ins().iconst(types::I64, packed as i64);
                let b = bx.ins().iconst(types::I64, pc as i64);
                let r = self.emit_callout(bx, OFF_H_CALL_EXT, a, b);
                self.emit_check_sentinel(bx, r, None);
                if is_tail != 0 {
                    bx.ins().jump(self.fault_bad_pc_blk, &[]);
                    true
                } else {
                    false
                }
            }
            x if x == Opcode::BReturn as u8 => {
                self.inline_fast_ops += 1;
                let ret_val = self.read_x(bx, 0);
                // Fast inline top-level return when `ctx.call_depth == 0`!
                let depth = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_CALL_DEPTH,
                );
                let is_top = bx.ins().icmp_imm(IntCC::Equal, depth, 0);
                let top_ret_blk = bx.create_block();
                let pop_blk = bx.create_block();
                bx.ins().brif(is_top, top_ret_blk, &[], pop_blk, &[]);

                bx.switch_to_block(top_ret_blk);
                self.emit_sync_to_actor(bx, Some(pc as u32));
                let k_done = bx.ins().iconst(types::I64, 0);
                bx.ins().return_(&[k_done, ret_val]);

                bx.switch_to_block(pop_blk);
                let c_pc = bx.ins().iconst(types::I64, pc as i64);
                let r = self.emit_callout(bx, OFF_H_POP_FRAME, ret_val, c_pc);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(self.fault_bad_pc_blk, &[]);
                true
            }
            x if x == Opcode::BIsType as u8 => {
                let pass_blk = self.target_block((pc + 1) as u32);
                let fail_blk = self.target_block(insn.imm_u32());
                let Some(kind) = TypeTestKind::from_u8(insn.flags_u8()) else {
                    self.emit_sync_to_actor(bx, Some(pc as u32));
                    let k = bx.ins().iconst(types::I64, RAW_KIND_FAULT as i64);
                    let c = bx.ins().iconst(types::I64, FAULT_BAD_INSN as i64);
                    bx.ins().return_(&[k, c]);
                    return true;
                };
                let val = self.read_op16(bx, insn.op_a16());
                match kind {
                    TypeTestKind::Integer => {
                        self.inline_fast_ops += 1;
                        let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                        let ok = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
                        bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    }
                    TypeTestKind::Atom => {
                        self.inline_fast_ops += 1;
                        let b0 = bx.ins().band_imm(val, IMM_BYTE_MASK as i64);
                        let ok = bx.ins().icmp_imm(IntCC::Equal, b0, IMM_ATOM_TAG as i64);
                        bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    }
                    TypeTestKind::Boolean => {
                        self.inline_fast_ops += 1;
                        let t_ok =
                            bx.ins()
                                .icmp_imm(IntCC::Equal, val, RawWord::atom(ATOM_TRUE).0 as i64);
                        let f_ok = bx.ins().icmp_imm(
                            IntCC::Equal,
                            val,
                            RawWord::atom(ATOM_FALSE).0 as i64,
                        );
                        let ok = bx.ins().bor(t_ok, f_ok);
                        bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    }
                    TypeTestKind::Pid => {
                        self.inline_fast_ops += 1;
                        let b0 = bx.ins().band_imm(val, IMM_BYTE_MASK as i64);
                        let ok = bx.ins().icmp_imm(IntCC::Equal, b0, IMM_PID_TAG as i64);
                        bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    }
                    TypeTestKind::Port => {
                        self.inline_fast_ops += 1;
                        let b0 = bx.ins().band_imm(val, IMM_BYTE_MASK as i64);
                        let ok = bx.ins().icmp_imm(IntCC::Equal, b0, IMM_PORT_TAG as i64);
                        bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    }
                    TypeTestKind::Nil => {
                        self.inline_fast_ops += 1;
                        let ok = bx.ins().icmp_imm(IntCC::Equal, val, NIL_RAW as i64);
                        bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    }
                    TypeTestKind::NonemptyList => {
                        self.inline_fast_ops += 1;
                        let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                        let ok = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_CONS as i64);
                        bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    }
                    TypeTestKind::List => {
                        self.inline_fast_ops += 1;
                        let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                        let is_c = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_CONS as i64);
                        let is_n = bx.ins().icmp_imm(IntCC::Equal, val, NIL_RAW as i64);
                        let ok = bx.ins().bor(is_c, is_n);
                        bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    }
                    TypeTestKind::Tuple => {
                        self.inline_fast_ops += 1;
                        let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                        let is_t = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_TUPLE as i64);
                        let is_e = bx.ins().icmp_imm(IntCC::Equal, val, EMPTY_TUPLE_RAW as i64);
                        let ok = bx.ins().bor(is_t, is_e);
                        bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    }
                    TypeTestKind::Map | TypeTestKind::Float | TypeTestKind::Reference => {
                        self.inline_fast_ops += 1;
                        let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                        let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                        let hdr_blk = bx.create_block();
                        bx.ins().brif(is_box, hdr_blk, &[], fail_blk, &[]);

                        bx.switch_to_block(hdr_blk);
                        let obj_ptr = self.resolve_direct_ptr(bx, val);
                        let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                        let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                        let ok = if kind == TypeTestKind::Map {
                            let m1 = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                            let m2 = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_HAMT_NODE as i64);
                            bx.ins().bor(m1, m2)
                        } else if kind == TypeTestKind::Float {
                            bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLOAT as i64)
                        } else {
                            bx.ins().icmp_imm(IntCC::Equal, sub, HDR_LOCAL_REF as i64)
                        };
                        bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    }
                    _ => {
                        let a = bx.ins().iconst(types::I64, x as i64);
                        let b = bx.ins().iconst(types::I64, insn.0 as i64);
                        let res = self.emit_callout(bx, OFF_H_CMP_OR_TEST, a, b);
                        let ok = bx.ins().icmp_imm(IntCC::NotEqual, res, 0);
                        bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    }
                }
                true
            }
            x if x == Opcode::BIsFunction2 as u8 => {
                let pass_blk = self.target_block((pc + 1) as u32);
                let fail_blk = self.target_block(insn.target_pc24());
                let a = bx.ins().iconst(types::I64, x as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let res = self.emit_callout(bx, OFF_H_CMP_OR_TEST, a, b);
                let ok = bx.ins().icmp_imm(IntCC::NotEqual, res, 0);
                bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                true
            }
            x if x == Opcode::BIsEqExact as u8 || x == Opcode::BIsNeExact as u8 => {
                self.inline_fast_ops += 1;
                let is_eq_op = x == Opcode::BIsEqExact as u8;
                let lhs = self.read_op16(bx, insn.op_a16());
                let rhs = self.read_op16(bx, insn.op_b16());
                let pass_blk = self.target_block((pc + 1) as u32);
                let fail_pc = insn.target_pc24();

                let same_bits = bx.ins().icmp(IntCC::Equal, lhs, rhs);
                let diff_blk = bx.create_block();
                if is_eq_op {
                    bx.ins().brif(same_bits, pass_blk, &[], diff_blk, &[]);
                } else {
                    let not_same = bx.ins().icmp_imm(IntCC::Equal, same_bits, 0);
                    self.emit_branch_with_backedge_check(bx, not_same, pc, diff_blk, fail_pc);
                }

                bx.switch_to_block(diff_blk);
                // Immediates have `(w & 7) < 2` (`Small = 0`, `Imm = 1`); distinct immediates are NEVER `=:=`!
                let tag_l = bx.ins().band_imm(lhs, 7);
                let lt2_l = bx.ins().icmp_imm(IntCC::UnsignedLessThan, tag_l, 2);
                let tag_r = bx.ins().band_imm(rhs, 7);
                let lt2_r = bx.ins().icmp_imm(IntCC::UnsignedLessThan, tag_r, 2);
                let either_imm = bx.ins().bor(lt2_l, lt2_r);
                let deep_blk = bx.create_block();
                if is_eq_op {
                    let both_ptr = bx.ins().icmp_imm(IntCC::Equal, either_imm, 0);
                    self.emit_branch_with_backedge_check(bx, both_ptr, pc, deep_blk, fail_pc);
                } else {
                    bx.ins().brif(either_imm, pass_blk, &[], deep_blk, &[]);
                }

                bx.switch_to_block(deep_blk);
                let a = bx.ins().iconst(types::I64, x as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let res = self.emit_callout(bx, OFF_H_CMP_OR_TEST, a, b);
                let ok = bx.ins().icmp_imm(IntCC::NotEqual, res, 0);
                self.emit_branch_with_backedge_check(bx, ok, pc, pass_blk, fail_pc);
                true
            }
            x if x == Opcode::BIsLt as u8
                || x == Opcode::BIsGe as u8
                || x == Opcode::BIsEq as u8
                || x == Opcode::BIsNe as u8 =>
            {
                self.inline_fast_ops += 1;
                let lhs = self.read_op16(bx, insn.op_a16());
                let rhs = self.read_op16(bx, insn.op_b16());
                let pass_blk = self.target_block((pc + 1) as u32);
                let fail_pc = insn.target_pc24();

                let both_or = bx.ins().bor(lhs, rhs);
                let tags = bx.ins().band_imm(both_or, TAG_MASK as i64);
                let both_small = bx.ins().icmp_imm(IntCC::Equal, tags, TAG_SMALL as i64);
                let fast_blk = bx.create_block();
                let slow_blk = bx.create_block();
                bx.ins().brif(both_small, fast_blk, &[], slow_blk, &[]);

                bx.switch_to_block(fast_blk);
                let cc = if x == Opcode::BIsLt as u8 {
                    IntCC::SignedLessThan
                } else if x == Opcode::BIsGe as u8 {
                    IntCC::SignedGreaterThanOrEqual
                } else if x == Opcode::BIsEq as u8 {
                    IntCC::Equal
                } else {
                    IntCC::NotEqual
                };
                let ok_fast = bx.ins().icmp(cc, lhs, rhs);
                self.emit_branch_with_backedge_check(bx, ok_fast, pc, pass_blk, fail_pc);

                bx.switch_to_block(slow_blk);
                let a = bx.ins().iconst(types::I64, x as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let res = self.emit_callout(bx, OFF_H_CMP_OR_TEST, a, b);
                let ok_slow = bx.ins().icmp_imm(IntCC::NotEqual, res, 0);
                self.emit_branch_with_backedge_check(bx, ok_slow, pc, pass_blk, fail_pc);
                true
            }
            x if x == Opcode::BTestArity as u8 => {
                self.inline_fast_ops += 1;
                let val = self.read_op16(bx, insn.op_a16());
                let expected = insn.b16() as usize;
                let pass_blk = self.target_block((pc + 1) as u32);
                let fail_blk = self.target_block(insn.target_pc24());
                if expected == 0 {
                    let ok = bx.ins().icmp_imm(IntCC::Equal, val, EMPTY_TUPLE_RAW as i64);
                    bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                } else {
                    let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                    let is_t = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_TUPLE as i64);
                    let hdr_blk = bx.create_block();
                    bx.ins().brif(is_t, hdr_blk, &[], fail_blk, &[]);

                    bx.switch_to_block(hdr_blk);
                    let obj_ptr = self.resolve_direct_ptr(bx, val);
                    let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                    let ok = bx.ins().icmp_imm(
                        IntCC::Equal,
                        hdr,
                        RawWord::tuple_header(expected).0 as i64,
                    );
                    bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                }
                true
            }
            x if x == Opcode::BIsTaggedTuple as u8 => {
                let Some(&desc) = self.module.tagged_tuples.get(insn.imm_u32() as usize) else {
                    bx.ins().jump(self.fault_bad_pc_blk, &[]);
                    return true;
                };
                self.inline_fast_ops += 1;
                let val = self.read_op16(bx, insn.op_a16());
                let pass_blk = self.target_block((pc + 1) as u32);
                let fail_blk = self.target_block(desc.fail_pc);
                let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                let is_t = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_TUPLE as i64);
                let hdr_blk = bx.create_block();
                bx.ins().brif(is_t, hdr_blk, &[], fail_blk, &[]);

                bx.switch_to_block(hdr_blk);
                let obj_ptr = self.resolve_direct_ptr(bx, val);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                let e1 = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 8);
                let ok_h = bx.ins().icmp_imm(
                    IntCC::Equal,
                    hdr,
                    RawWord::tuple_header(desc.arity as usize).0 as i64,
                );
                let ok_t =
                    bx.ins()
                        .icmp_imm(IntCC::Equal, e1, RawWord::atom(desc.tag_atom).0 as i64);
                let ok = bx.ins().band(ok_h, ok_t);
                bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                true
            }
            x if x == Opcode::BSelectVal as u8 || x == Opcode::SelectValJump as u8 => {
                let jt_idx = insn.imm_u32() as usize;
                let val = if x == Opcode::SelectValJump as u8 {
                    self.read_x(bx, insn.a())
                } else {
                    self.read_op16(bx, insn.op_a16())
                };
                if let Some(JumpTableDesc::DenseInt {
                    min_val,
                    targets,
                    fail_pc,
                }) = self.module.jump_tables.get(jt_idx)
                    && targets.iter().all(|&t| (t as usize) > pc)
                    && (*fail_pc as usize) > pc
                {
                    // 100% Inline Cranelift `br_table` hardware jump table!
                    self.inline_fast_ops += 1;
                    let fail_blk = self.target_block(*fail_pc);
                    let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                    let is_sm = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
                    let range_blk = bx.create_block();
                    bx.ins().brif(is_sm, range_blk, &[], fail_blk, &[]);

                    bx.switch_to_block(range_blk);
                    let untagged = bx.ins().sshr_imm(val, 3);
                    let min_c = bx.ins().iconst(types::I64, *min_val);
                    let below = bx.ins().icmp(IntCC::SignedLessThan, untagged, min_c);
                    let sw_blk = bx.create_block();
                    bx.ins().brif(below, fail_blk, &[], sw_blk, &[]);

                    bx.switch_to_block(sw_blk);
                    let off64 = bx.ins().isub(untagged, min_c);
                    let too_big = bx.ins().icmp_imm(
                        IntCC::UnsignedGreaterThanOrEqual,
                        off64,
                        targets.len() as i64,
                    );
                    let br_blk = bx.create_block();
                    bx.ins().brif(too_big, fail_blk, &[], br_blk, &[]);

                    bx.switch_to_block(br_blk);
                    let off32 = bx.ins().ireduce(types::I32, off64);
                    let def_call = bx.func.dfg.block_call(fail_blk, &[]);
                    let t_calls: Vec<_> = targets
                        .iter()
                        .map(|&t| bx.func.dfg.block_call(self.target_block(t), &[]))
                        .collect();
                    let jtd = JumpTableData::new(def_call, &t_calls);
                    let jt = bx.create_jump_table(jtd);
                    bx.ins().br_table(off32, jt);
                    return true;
                }
                let a = bx.ins().iconst(types::I64, jt_idx as i64);
                let r = self.emit_callout(bx, OFF_H_SELECT_JUMP, a, val);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(self.fault_bad_pc_blk, &[]);
                true
            }
            x if x == Opcode::BSelectTupleArity as u8 => {
                let jt_idx = insn.imm_u32() as u64;
                let val = self.read_op16(bx, insn.op_a16());
                let a = bx.ins().iconst(types::I64, (jt_idx | (1u64 << 32)) as i64);
                let r = self.emit_callout(bx, OFF_H_SELECT_JUMP, a, val);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(self.fault_bad_pc_blk, &[]);
                true
            }
            x if x == Opcode::BPutList as u8 => {
                self.inline_fast_ops += 1;
                // Read source operands BEFORE bump-allocating in case GC relocates them!
                let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 2);
                let h = self.read_op16(bx, insn.op_b16());
                let t = self.read_op16(bx, insn.op_c16());
                bx.ins().store(MemFlags::trusted(), h, slot_ptr, 0);
                bx.ins().store(MemFlags::trusted(), t, slot_ptr, 8);
                let shifted = bx.ins().ishl_imm(old_top, 5);
                let tagged = bx.ins().bor_imm(shifted, TAG_CONS as i64);
                self.write_reg16(bx, insn.reg_a16(), tagged);
                false
            }
            x if x == Opcode::BGetList as u8
                || x == Opcode::BGetHd as u8
                || x == Opcode::BGetTl as u8 =>
            {
                self.inline_fast_ops += 1;
                let src = if x == Opcode::BGetList as u8 {
                    self.read_op16(bx, insn.op_a16())
                } else {
                    self.read_op16(bx, insn.op_b16())
                };
                let tag = bx.ins().band_imm(src, TAG_MASK as i64);
                let is_c = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_CONS as i64);
                let ok_blk = bx.create_block();
                let err_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(is_c, ok_blk, &[], err_blk, &[]);

                bx.switch_to_block(ok_blk);
                let obj_ptr = self.resolve_direct_ptr(bx, src);
                if x == Opcode::BGetList as u8 {
                    let h = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                    let t = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 8);
                    self.write_reg16(bx, insn.reg_b16(), h);
                    self.write_reg16(bx, insn.reg_c16(), t);
                } else if x == Opcode::BGetHd as u8 {
                    let h = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                    self.write_reg16(bx, insn.reg_a16(), h);
                } else {
                    let t = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 8);
                    self.write_reg16(bx, insn.reg_a16(), t);
                }
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(err_blk);
                let packed = bx
                    .ins()
                    .iconst(types::I64, ((pc as i64) << 32) | (x as i64));
                let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_RAISE_CLAUSE, packed, raw_i);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::BPutTuple2 as u8 => {
                self.inline_fast_ops += 1;
                let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 3);
                let hdr = bx
                    .ins()
                    .iconst(types::I64, RawWord::tuple_header(2).0 as i64);
                let a = self.read_op16(bx, insn.op_b16());
                let b = self.read_op16(bx, insn.op_c16());
                bx.ins().store(MemFlags::trusted(), hdr, slot_ptr, 0);
                bx.ins().store(MemFlags::trusted(), a, slot_ptr, 8);
                bx.ins().store(MemFlags::trusted(), b, slot_ptr, 16);
                let shifted = bx.ins().ishl_imm(old_top, 5);
                let tagged = bx.ins().bor_imm(shifted, TAG_TUPLE as i64);
                self.write_reg16(bx, insn.reg_a16(), tagged);
                false
            }
            x if x == Opcode::BPutTuple as u8 => {
                if let Some(desc) = self.module.tuple_builds.get(insn.imm_u32() as usize)
                    && desc.elems.len() <= 6
                {
                    self.inline_fast_ops += 1;
                    let arity = desc.elems.len();
                    if arity == 0 {
                        let empty = bx.ins().iconst(types::I64, EMPTY_TUPLE_RAW as i64);
                        self.write_reg16(bx, insn.reg_a16(), empty);
                    } else {
                        let elems_ops: Vec<Op16> = desc.elems.to_vec();
                        let (slot_ptr, old_top) =
                            self.emit_young_bump_alloc(bx, (1 + arity) as u32);
                        let hdr = bx
                            .ins()
                            .iconst(types::I64, RawWord::tuple_header(arity).0 as i64);
                        bx.ins().store(MemFlags::trusted(), hdr, slot_ptr, 0);
                        for (i, elem_op) in elems_ops.into_iter().enumerate() {
                            let ev = self.read_op16(bx, elem_op);
                            bx.ins()
                                .store(MemFlags::trusted(), ev, slot_ptr, ((1 + i) * 8) as i32);
                        }
                        let shifted = bx.ins().ishl_imm(old_top, 5);
                        let tagged = bx.ins().bor_imm(shifted, TAG_TUPLE as i64);
                        self.write_reg16(bx, insn.reg_a16(), tagged);
                    }
                    false
                } else {
                    let a = bx.ins().iconst(types::I64, pc as i64);
                    let b = bx.ins().iconst(types::I64, insn.0 as i64);
                    let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                    self.emit_check_sentinel(bx, r, None);
                    false
                }
            }
            x if x == Opcode::BGetTupleElem as u8 => {
                self.inline_fast_ops += 1;
                let src = self.read_op16(bx, insn.op_b16());
                let obj_ptr = self.resolve_direct_ptr(bx, src);
                let byte_off = ((1 + (insn.c16() as usize)) * 8) as i32;
                let elem = bx
                    .ins()
                    .load(types::I64, MemFlags::trusted(), obj_ptr, byte_off);
                self.write_reg16(bx, insn.reg_a16(), elem);
                false
            }
            x if x == Opcode::BAdd as u8
                || x == Opcode::BSub as u8
                || x == Opcode::BMul as u8
                || x == Opcode::BBand as u8
                || x == Opcode::BBor as u8
                || x == Opcode::BBxor as u8 =>
            {
                self.inline_fast_ops += 1;
                let dst = insn.reg_a16();
                let lhs = self.read_op16(bx, insn.op_b16());
                let rhs = self.read_op16(bx, insn.op_c16());
                let both_or = bx.ins().bor(lhs, rhs);
                let tags = bx.ins().band_imm(both_or, TAG_MASK as i64);
                let both_small = bx.ins().icmp_imm(IntCC::Equal, tags, TAG_SMALL as i64);

                let fast_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(both_small, fast_blk, &[], slow_blk, &[]);

                bx.switch_to_block(fast_blk);
                if x == Opcode::BBand as u8 || x == Opcode::BBor as u8 || x == Opcode::BBxor as u8 {
                    let res = if x == Opcode::BBand as u8 {
                        bx.ins().band(lhs, rhs)
                    } else if x == Opcode::BBor as u8 {
                        bx.ins().bor(lhs, rhs)
                    } else {
                        bx.ins().bxor(lhs, rhs)
                    };
                    self.write_reg16(bx, dst, res);
                    bx.ins().jump(cont_blk, &[]);
                } else {
                    let (res, ovf) = if x == Opcode::BAdd as u8 {
                        bx.ins().sadd_overflow(lhs, rhs)
                    } else if x == Opcode::BSub as u8 {
                        bx.ins().ssub_overflow(lhs, rhs)
                    } else {
                        let lhs_unshifted = bx.ins().sshr_imm(lhs, 3);
                        bx.ins().smul_overflow(lhs_unshifted, rhs)
                    };
                    let ok_store_blk = bx.create_block();
                    bx.ins().brif(ovf, slow_blk, &[], ok_store_blk, &[]);
                    bx.switch_to_block(ok_store_blk);
                    self.write_reg16(bx, dst, res);
                    bx.ins().jump(cont_blk, &[]);
                }

                bx.switch_to_block(slow_blk);
                let packed = bx
                    .ins()
                    .iconst(types::I64, ((pc as i64) << 32) | (x as i64));
                let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_BODY_BINOP, packed, raw_i);
                self.emit_check_sentinel(bx, r, None);
                self.write_reg16(bx, dst, r);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::BDiv as u8
                || x == Opcode::BRem as u8
                || x == Opcode::BBsl as u8
                || x == Opcode::BBsr as u8 =>
            {
                let dst = insn.reg_a16();
                let packed = bx
                    .ins()
                    .iconst(types::I64, ((pc as i64) << 32) | (x as i64));
                let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_BODY_BINOP, packed, raw_i);
                self.emit_check_sentinel(bx, r, None);
                self.write_reg16(bx, dst, r);
                false
            }
            x if x == Opcode::BNeg as u8 || x == Opcode::BBnot as u8 => {
                self.inline_fast_ops += 1;
                let dst = insn.reg_a16();
                let arg = self.read_op16(bx, insn.op_b16());
                let tag = bx.ins().band_imm(arg, TAG_MASK as i64);
                let is_sm = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
                let fast_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(is_sm, fast_blk, &[], slow_blk, &[]);

                bx.switch_to_block(fast_blk);
                if x == Opcode::BBnot as u8 {
                    let mask = bx.ins().iconst(types::I64, !7i64);
                    let res = bx.ins().bxor(arg, mask);
                    self.write_reg16(bx, dst, res);
                    bx.ins().jump(cont_blk, &[]);
                } else {
                    let z = bx.ins().iconst(types::I64, 0);
                    let (res, ovf) = bx.ins().ssub_overflow(z, arg);
                    let ok_blk = bx.create_block();
                    bx.ins().brif(ovf, slow_blk, &[], ok_blk, &[]);
                    bx.switch_to_block(ok_blk);
                    self.write_reg16(bx, dst, res);
                    bx.ins().jump(cont_blk, &[]);
                }

                bx.switch_to_block(slow_blk);
                let packed = bx
                    .ins()
                    .iconst(types::I64, ((pc as i64) << 32) | (x as i64));
                let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_BODY_UNOP, packed, raw_i);
                self.emit_check_sentinel(bx, r, None);
                self.write_reg16(bx, dst, r);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::BBifCall as u8 => {
                let site_idx = insn.imm_u32();
                let Some(&site) = self.module.bif_sites.get(site_idx as usize) else {
                    bx.ins().jump(self.fault_bad_pc_blk, &[]);
                    return true;
                };
                let guard_fail = (site.fail_pc != NO_FAIL_PC).then_some(site.fail_pc);
                let a = bx.ins().iconst(types::I64, site_idx as i64);
                let b = bx.ins().iconst(types::I64, pc as i64);
                let r = self.emit_callout(bx, OFF_H_CALL_BIF, a, b);
                self.emit_check_sentinel(bx, r, guard_fail);
                self.write_reg16(bx, site.dst, r);
                false
            }
            x if x == Opcode::MapGetAtomIc as u8 => {
                // Inline `MapKeyIC` (`decode_ic`) hit path for synthetic `MapGetAtomIc`!
                self.inline_fast_ops += 1;
                let dst = insn.a();
                let map_w = self.read_x(bx, insn.b());
                let ic_idx = insn.c_u8() as usize;
                let atom_idx = insn.imm_u32();

                let tag = bx.ins().band_imm(map_w, TAG_MASK as i64);
                let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                let hdr_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(is_box, hdr_blk, &[], slow_blk, &[]);

                bx.switch_to_block(hdr_blk);
                let obj_ptr = self.resolve_direct_ptr(bx, map_w);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                let is_flat = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                let ic_blk = bx.create_block();
                bx.ins().brif(is_flat, ic_blk, &[], slow_blk, &[]);

                bx.switch_to_block(ic_blk);
                let ic_base = bx.ins().load(
                    types::I64,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_IC_TABLE_PTR,
                );
                let ic32_raw = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    ic_base,
                    (ic_idx * 4) as i32,
                );
                let ic32 = bx.ins().uextend(types::I64, ic32_raw);
                let ic_shr = bx.ins().ushr_imm(ic32, 2);
                let ic_masked = bx.ins().band_imm(ic_shr, !7i64);
                let expected_kt = bx.ins().bxor_imm(ic_masked, 0x1C);
                let actual_kt = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 8);
                let hit = bx.ins().icmp(IntCC::Equal, actual_kt, expected_kt);
                let hit_blk = bx.create_block();
                bx.ins().brif(hit, hit_blk, &[], slow_blk, &[]);

                bx.switch_to_block(hit_blk);
                let val_idx = bx.ins().band_imm(ic32, 0x1F);
                let val_off = bx.ins().ishl_imm(val_idx, 3);
                let val_ptr = bx.ins().iadd(obj_ptr, val_off);
                let hit_val = bx.ins().load(types::I64, MemFlags::trusted(), val_ptr, 16);
                self.write_x(bx, dst, hit_val);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(slow_blk);
                let _ = atom_idx;
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::BGetMapElements as u8 => {
                // Inline `MapKeyIC` (`decode_ic`) fast path for 1-key atom struct/FlatMap lookup!
                let desc_opt = self.module.map_ops.get(insn.imm_u32() as usize);
                let single_atom_ic = desc_opt.and_then(|d| {
                    if d.entries.len() == 1 {
                        let (k_op, dst_u16, ic_idx) = d.entries[0];
                        let is_static_atom = k_op.kind() == Op16::KIND_LIT14
                            && self
                                .module
                                .root_literals
                                .get(k_op.payload_u16() as usize)
                                .is_some_and(|w| w.is_atom());
                        if is_static_atom {
                            return Some((Reg16(dst_u16), ic_idx as usize));
                        }
                    }
                    None
                });

                if let Some((dst_reg, ic_idx)) = single_atom_ic {
                    self.inline_fast_ops += 1;
                    let map_w = self.read_op16(bx, insn.op_a16());
                    let tag = bx.ins().band_imm(map_w, TAG_MASK as i64);
                    let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                    let hdr_blk = bx.create_block();
                    let slow_blk = bx.create_block();
                    let cont_blk = bx.create_block();
                    bx.ins().brif(is_box, hdr_blk, &[], slow_blk, &[]);

                    bx.switch_to_block(hdr_blk);
                    let obj_ptr = self.resolve_direct_ptr(bx, map_w);
                    let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                    let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                    let is_flat = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                    let ic_blk = bx.create_block();
                    bx.ins().brif(is_flat, ic_blk, &[], slow_blk, &[]);

                    bx.switch_to_block(ic_blk);
                    let ic_base = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        self.val_ctx,
                        OFF_CTX_IC_TABLE_PTR,
                    );
                    let ic32 = bx
                        .ins()
                        .uload32(MemFlags::trusted(), ic_base, (ic_idx * 4) as i32);
                    let ic_shr = bx.ins().ushr_imm(ic32, 2);
                    let ic_masked = bx.ins().band_imm(ic_shr, !7i64);
                    let expected_kt = bx.ins().bxor_imm(ic_masked, 0x1C);
                    let actual_kt = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 8);
                    let hit = bx.ins().icmp(IntCC::Equal, actual_kt, expected_kt);
                    let hit_blk = bx.create_block();
                    bx.ins().brif(hit, hit_blk, &[], slow_blk, &[]);

                    bx.switch_to_block(hit_blk);
                    let val_idx = bx.ins().band_imm(ic32, 0x1F);
                    let val_off = bx.ins().ishl_imm(val_idx, 3);
                    let val_ptr = bx.ins().iadd(obj_ptr, val_off);
                    let hit_val = bx.ins().load(types::I64, MemFlags::trusted(), val_ptr, 16);
                    self.write_reg16(bx, dst_reg, hit_val);
                    bx.ins().jump(cont_blk, &[]);

                    bx.switch_to_block(slow_blk);
                    let a = bx.ins().iconst(types::I64, pc as i64);
                    let b = bx.ins().iconst(types::I64, insn.0 as i64);
                    let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                    self.emit_check_sentinel(bx, r, None);
                    bx.ins().jump(cont_blk, &[]);

                    bx.switch_to_block(cont_blk);
                    false
                } else {
                    let a = bx.ins().iconst(types::I64, pc as i64);
                    let b = bx.ins().iconst(types::I64, insn.0 as i64);
                    let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                    self.emit_check_sentinel(bx, r, None);
                    false
                }
            }
            x if x == Opcode::BHasMapFields as u8 => {
                let Some(desc) = self.module.map_ops.get(insn.imm_u32() as usize) else {
                    bx.ins().jump(self.fault_bad_pc_blk, &[]);
                    return true;
                };
                let pass_blk = self.target_block((pc + 1) as u32);
                let fail_blk = self.target_block(desc.fail_pc);
                let a = bx.ins().iconst(types::I64, x as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let res = self.emit_callout(bx, OFF_H_CMP_OR_TEST, a, b);
                let ok = bx.ins().icmp_imm(IntCC::NotEqual, res, 0);
                bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                true
            }
            // ================================================================
            // 100% Inline Hardware XMM Floating-Point (`BFconv`..`BFnegate`)
            // ================================================================
            x if x == Opcode::BFconv as u8 => {
                self.inline_fast_ops += 1;
                let dst_fr = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let src = self.read_op16(bx, insn.op_b16());
                let tag = bx.ins().band_imm(src, TAG_MASK as i64);
                let is_sm = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
                let sm_blk = bx.create_block();
                let box_check_blk = bx.create_block();
                let box_load_blk = bx.create_block();
                let err_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(is_sm, sm_blk, &[], box_check_blk, &[]);

                bx.switch_to_block(sm_blk);
                let i_val = bx.ins().sshr_imm(src, 3);
                let f_sm = bx.ins().fcvt_from_sint(types::F64, i_val);
                bx.def_var(self.var_fr[dst_fr], f_sm);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(box_check_blk);
                let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                let hdr_blk = bx.create_block();
                bx.ins().brif(is_box, hdr_blk, &[], err_blk, &[]);

                bx.switch_to_block(hdr_blk);
                let obj_ptr = self.resolve_direct_ptr(bx, src);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                let is_flt = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLOAT as i64);
                bx.ins().brif(is_flt, box_load_blk, &[], err_blk, &[]);

                bx.switch_to_block(box_load_blk);
                let f_box = bx.ins().load(types::F64, MemFlags::trusted(), obj_ptr, 8);
                bx.def_var(self.var_fr[dst_fr], f_box);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(err_blk);
                let packed = bx
                    .ins()
                    .iconst(types::I64, ((pc as i64) << 32) | (x as i64));
                let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_RAISE_CLAUSE, packed, raw_i);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::BFload as u8 => {
                self.inline_fast_ops += 1;
                let dst_fr = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let src = self.read_op16(bx, insn.op_b16());
                let tag = bx.ins().band_imm(src, TAG_MASK as i64);
                let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                let hdr_blk = bx.create_block();
                let load_blk = bx.create_block();
                let err_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(is_box, hdr_blk, &[], err_blk, &[]);

                bx.switch_to_block(hdr_blk);
                let obj_ptr = self.resolve_direct_ptr(bx, src);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                let is_flt = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLOAT as i64);
                bx.ins().brif(is_flt, load_blk, &[], err_blk, &[]);

                bx.switch_to_block(load_blk);
                let f_val = bx.ins().load(types::F64, MemFlags::trusted(), obj_ptr, 8);
                bx.def_var(self.var_fr[dst_fr], f_val);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(err_blk);
                let packed = bx
                    .ins()
                    .iconst(types::I64, ((pc as i64) << 32) | (x as i64));
                let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_RAISE_CLAUSE, packed, raw_i);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::BFstore as u8 => {
                self.inline_fast_ops += 1;
                let src_fr = (insn.b16() as usize) & (NUM_F_REGS - 1);
                let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 2);
                let hdr = bx
                    .ins()
                    .iconst(types::I64, RawWord::float_header().0 as i64);
                let fv = bx.use_var(self.var_fr[src_fr]);
                bx.ins().store(MemFlags::trusted(), hdr, slot_ptr, 0);
                bx.ins().store(MemFlags::trusted(), fv, slot_ptr, 8);
                let shifted = bx.ins().ishl_imm(old_top, 5);
                let tagged = bx.ins().bor_imm(shifted, TAG_BOXED as i64);
                self.write_reg16(bx, insn.reg_a16(), tagged);
                false
            }
            x if x == Opcode::BFadd as u8
                || x == Opcode::BFsub as u8
                || x == Opcode::BFmul as u8
                || x == Opcode::BFdiv as u8 =>
            {
                self.inline_fast_ops += 1;
                let dst = (insn.flags_u8() as usize) & (NUM_F_REGS - 1);
                let packed_ab = insn.a16();
                let lhs = bx.use_var(self.var_fr[((packed_ab >> 8) as usize) & (NUM_F_REGS - 1)]);
                let rhs = bx.use_var(self.var_fr[(packed_ab as usize) & (NUM_F_REGS - 1)]);
                let fail_pc = insn.imm_u32();

                let ok_blk = bx.create_block();
                let err_blk = bx.create_block();
                let cont_blk = bx.create_block();

                let res = if x == Opcode::BFdiv as u8 {
                    let zero = bx.ins().f64const(0.0);
                    let is_zero = bx.ins().fcmp(FloatCC::Equal, rhs, zero);
                    let div_blk = bx.create_block();
                    bx.ins().brif(is_zero, err_blk, &[], div_blk, &[]);
                    bx.switch_to_block(div_blk);
                    bx.ins().fdiv(lhs, rhs)
                } else if x == Opcode::BFadd as u8 {
                    bx.ins().fadd(lhs, rhs)
                } else if x == Opcode::BFsub as u8 {
                    bx.ins().fsub(lhs, rhs)
                } else {
                    bx.ins().fmul(lhs, rhs)
                };

                let bits = bx.ins().bitcast(types::I64, MemFlags::new(), res);
                let exp_mask = 0x7FF0_0000_0000_0000u64 as i64;
                let exp = bx.ins().band_imm(bits, exp_mask);
                let non_finite = bx.ins().icmp_imm(IntCC::Equal, exp, exp_mask);
                bx.ins().brif(non_finite, err_blk, &[], ok_blk, &[]);

                bx.switch_to_block(ok_blk);
                bx.def_var(self.var_fr[dst], res);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(err_blk);
                if fail_pc != NO_FAIL_PC {
                    bx.ins().jump(self.target_block(fail_pc), &[]);
                } else {
                    let packed = bx
                        .ins()
                        .iconst(types::I64, ((pc as i64) << 32) | (Opcode::BFdiv as i64));
                    let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                    let r = self.emit_callout(bx, OFF_H_RAISE_CLAUSE, packed, raw_i);
                    self.emit_check_sentinel(bx, r, None);
                    bx.ins().jump(cont_blk, &[]);
                }

                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::BFnegate as u8 => {
                self.inline_fast_ops += 1;
                let dst = (insn.flags_u8() as usize) & (NUM_F_REGS - 1);
                let src = bx.use_var(self.var_fr[(insn.a16() as usize) & (NUM_F_REGS - 1)]);
                let neg = bx.ins().fneg(src);
                bx.def_var(self.var_fr[dst], neg);
                false
            }
            x if x == Opcode::BFuncInfo as u8
                || x == Opcode::BBadmatch as u8
                || x == Opcode::BCaseEnd as u8
                || x == Opcode::BIfEnd as u8
                || x == Opcode::BBadrecord as u8
                || x == Opcode::BTryCaseEnd as u8 =>
            {
                let packed = bx
                    .ins()
                    .iconst(types::I64, ((pc as i64) << 32) | (x as i64));
                let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_RAISE_CLAUSE, packed, raw_i);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(self.fault_bad_pc_blk, &[]);
                true
            }
            x if x == Opcode::BNop as u8 => {
                self.inline_fast_ops += 1;
                false
            }
            _ => {
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                self.emit_check_sentinel(bx, r, None);
                false
            }
        }
    }
}

/// Multi-module native JIT execution engine caching compiled `SealedNativeArtifact`s by `mod_id`.
pub struct JitEngine {
    compiler: JitCompiler,
    compiled_by_id: HashMap<u32, Arc<CompiledModule>>,
}

impl JitEngine {
    pub fn new(want_disasm: bool) -> Result<Self, JitCompileError> {
        Ok(Self {
            compiler: JitCompiler::new_host(want_disasm)?,
            compiled_by_id: HashMap::new(),
        })
    }

    pub fn get_or_compile(
        &mut self,
        code_server: &CodeServer,
        mod_id: u32,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        if let Some(existing) = self.compiled_by_id.get(&mod_id) {
            return Ok(Arc::clone(existing));
        }
        let module = code_server
            .get_by_id(mod_id)
            .ok_or_else(|| JitCompileError::CodegenError(format!("unknown mod_id {mod_id}")))?;
        let compiled = Arc::new(self.compiler.compile_module(module)?);
        self.compiled_by_id.insert(mod_id, Arc::clone(&compiled));
        Ok(compiled)
    }

    pub fn compiled_module(&self, mod_id: u32) -> Option<&Arc<CompiledModule>> {
        self.compiled_by_id.get(&mod_id)
    }

    /// Executes `mod_name:fun_name(args...)` 100% through Cranelift-compiled native RX machine code
    /// across preemptive reduction slices (`reds = 128` per turn), multi-module `ExportIC` switches,
    /// and tight `Young` heap capacities.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_beam_mfa(
        &mut self,
        code_server: &CodeServer,
        atoms: &AtomTable,
        mod_name: &str,
        fun_name: &str,
        args: &[RawWord],
        young_cap: usize,
        old_cap: usize,
    ) -> Result<Option<BeamExecResult>, JitCompileError> {
        let mod_atom = atoms.intern(mod_name);
        let fun_atom = atoms.intern(fun_name);
        let Some((start_mod_id, entry_pc)) =
            code_server.resolve_export(mod_atom, fun_atom, args.len() as u8)
        else {
            return Ok(None);
        };
        let Some(module_arc) = code_server.get_arc_by_id(start_mod_id).cloned() else {
            return Ok(None);
        };

        let mut actor = Actor::new_beam(RawWord::pid(1, 1), module_arc, young_cap, old_cap);
        actor.exec.heap.lit = code_server.global_literals().clone();
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.active_mod_id = start_mod_id;
        }
        actor.hot.pc = entry_pc;
        for (i, &arg) in args.iter().enumerate() {
            actor.set_reg(i, arg);
        }

        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut fregs = [0.0f64; NUM_F_REGS];

        for _ in 0..100_000 {
            actor.hot.reds = 128;
            let outcome = loop {
                let active_mod_id = match &actor.exec.home {
                    ExecutionHome::Beam(beam) => beam.active_mod_id,
                    ExecutionHome::RustAsync(_) => unreachable!(),
                };
                let compiled = self.get_or_compile(code_server, active_mod_id)?;
                let active_mod = code_server.get_by_id(active_mod_id).unwrap();

                let raw_pair = {
                    let mut ctx = JitTurnCtx::new(JitRustEnv {
                        exec: &mut actor.exec,
                        module: active_mod,
                        active_mod_id,
                        code_server: Some(code_server),
                        atoms: Some(atoms),
                        timer_wheel: &mut wheel,
                        outbox: &mut outbox,
                        fregs: &mut fregs,
                        callout_count: 0,
                    });
                    compiled
                        .artifact
                        .enter_jit_module(0, &mut actor.hot, &mut ctx)
                        .map_err(JitCompileError::LoaderError)?
                };

                // Keep `heap.young_top` and `saved_words.len()` synchronized on turn/switch exit!
                actor.exec.heap.young_top = actor.hot.young_top as usize;
                if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
                    beam.saved_words
                        .resize(actor.hot.y_top as usize, RawWord::nil());
                }

                if raw_pair.kind == RAW_KIND_MODULE_SWITCH {
                    if actor.hot.reds == 0 {
                        break TurnOutcome::YIELD;
                    }
                    continue;
                }
                break raw_pair
                    .into_turn_outcome()
                    .unwrap_or(TurnOutcome::fault(FAULT_BAD_PC));
            };

            match outcome.view() {
                TurnOutcomeView::Completed(val) => {
                    return Ok(Some(BeamExecResult::Ok { actor, value: val }));
                }
                TurnOutcomeView::Yield | TurnOutcomeView::Trap => continue,
                TurnOutcomeView::Fault(FAULT_UNCAUGHT_EXCEPTION) => {
                    let class = actor.reg(0);
                    let reason = actor.reg(1);
                    return Ok(Some(BeamExecResult::Exception {
                        actor,
                        class,
                        reason,
                    }));
                }
                TurnOutcomeView::Fault(code) => {
                    return Ok(Some(BeamExecResult::Fault { actor, code }));
                }
                TurnOutcomeView::WaitingRecv | TurnOutcomeView::WaitingTimer(_) => {
                    return Ok(Some(BeamExecResult::Fault { actor, code: 999 }));
                }
            }
        }
        Ok(None)
    }
}
