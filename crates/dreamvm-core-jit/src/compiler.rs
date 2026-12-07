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
use std::collections::{HashMap, HashSet};
#[cfg(feature = "jit")]
use std::sync::{Arc, Mutex};

#[cfg(feature = "jit")]
use cranelift_codegen::binemit::Reloc;
#[cfg(feature = "jit")]
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::types;
use cranelift_codegen::ir::{
    AbiParam, Block, BlockArg, ExtFuncData, ExternalName, FuncRef, InstBuilder, JumpTableData,
    MemFlagsData as MemFlags, Signature, SourceLoc, UserExternalName, Value,
};
#[cfg(feature = "jit")]
use cranelift_codegen::ir::{Function, TrapCode};
use cranelift_codegen::isa::CallConv;
#[cfg(feature = "jit")]
use cranelift_codegen::isa::OwnedTargetIsa;
#[cfg(feature = "jit")]
use cranelift_codegen::settings::{self, Configurable};
#[cfg(feature = "jit")]
use cranelift_codegen::{Context, FinalizedRelocTarget};
#[cfg(feature = "jit")]
use cranelift_frontend::FunctionBuilderContext;
use cranelift_frontend::{FunctionBuilder, Variable};

#[cfg(feature = "jit")]
use dreamvm_core_actor::{
    Actor, ExecutionHome, LocalTimerWheel, SliceBudgetHandle, TurnOutcome, TurnOutcomeView,
    XRegFile,
};
use dreamvm_core_actor::{ActorHot, INLINE_X_REGS};
use dreamvm_core_code::type_table::{NO_STRUCT_SHAPE, ParamTypeSummary, TypeTagBits};
use dreamvm_core_code::{
    BS_START_PC24_RESUME, BsGeneralOp, CALL_FRAME_BEAM_MARKER, CLOSURE_FLAG_HAS_MOD_ID, CallFrame,
    CatchFrame, CatchKind, CodeModule, ExportIC, ExtCallInlineKind, FAULT_BAD_INSN,
    FAULT_BAD_LITERAL, FAULT_BAD_PC, FuncJitSlot, InlineBifKind, Insn, JumpTableDesc, MAX_X_REGS,
    NO_FAIL_PC, NUM_F_REGS, Op16, Opcode, Reg16, RegTypeHint, TypeTestKind,
};
#[cfg(feature = "jit")]
use dreamvm_core_code::{
    CodeServer, FAULT_UNCAUGHT_EXCEPTION, JIT_FUNC_INSN_LIMIT, JitClaimToken, JitTierClaim,
    SandboxSurface,
};
#[cfg(feature = "jit")]
use dreamvm_core_exec::beam_ops::BeamExecResult;
#[cfg(feature = "jit")]
use dreamvm_core_exec::cluster::SimCluster;
#[cfg(feature = "jit")]
use dreamvm_core_exec::interp::{InterpTurnEnv, run_turn_with_kernel_osr_tracked};
use dreamvm_core_word::{
    ATOM_ERLANG, ATOM_FALSE, ATOM_TRUE, AtomTable, CATCH_VAL_RAW, EMPTY_TUPLE_RAW,
    ERR_SENTINEL_TAG, HDR_BIG_INT, HDR_CLOSURE, HDR_FLATMAP, HDR_FLOAT, HDR_HAMT_NODE,
    HDR_HEAP_BIN, HDR_LOCAL_REF, HDR_MATCH_CTX, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK,
    HDR_TUPLE, IMM_ATOM_TAG, IMM_BYTE_MASK, IMM_PID_TAG, IMM_PORT_TAG, NIL_RAW, NON_VALUE_RAW,
    RawWord, SMALL_MAX, SMALL_MIN, SPACE_DETACHED, SPACE_LITERAL, TAG_BOXED, TAG_CONS, TAG_MASK,
    TAG_SMALL, TAG_TUPLE,
};
use target_lexicon::{Architecture, Triple};

const HAMT_HEAD_BIT: u64 = RawWord::hamt_head_header(0).0 ^ HDR_HAMT_NODE;
/// Bounded OS C-stack recursion depth for direct native `CallConv::Tail` calls (`sieve_stack_overflow`).
const MAX_NATIVE_CALL_DEPTH: i64 = 64;
const TRACKED_X_REGS: usize = 16;
const TRACKED_Y_REGS: usize = 8;

use crate::helpers::{
    EXPORT_IC_RX_FAST_TAG, EXPORT_IC_RX_SYSV_TAG, EXPORT_IC_RX_TAG_MASK, JitHelperTable,
    JitModView, JitTurnCtx, RAW_KIND_FAULT, RAW_KIND_INTERPRET, RAW_KIND_MODULE_SWITCH,
    RAW_KIND_YIELD, SENTINEL_EXIT_TURN, SENTINEL_GUARD_FAIL, SENTINEL_JUMP_LOCAL_TAG,
    SIZE_JIT_MOD_VIEW, sentinel_jump_local,
};
#[cfg(feature = "jit")]
use crate::helpers::{JitKernelHooks, JitRustEnv};
#[cfg(feature = "jit")]
use crate::runtime::CompiledArtifact;
pub use crate::runtime::{
    CompiledModule, JIT_UNIT_INSN_LIMIT, JIT_WHOLE_MODULE_LIMIT, JitCompileError,
    StaticAotArtifactMap, TieredExecStats, admits, admits_function, bind_static_aot_module,
};
#[cfg(feature = "jit")]
use crate::safe_aot_entry::StaticNativeArtifact;
#[cfg(feature = "jit")]
use crate::safe_loader::SealedNativeArtifact;

// Compile-time verified struct byte offsets (`#![forbid(unsafe_code)]` `offset_of!`).
const OFF_ACTOR_PID: i32 = offset_of!(ActorHot, pid) as i32;
const OFF_ACTOR_GATES: i32 = offset_of!(ActorHot, gates) as i32;
const OFF_ACTOR_PC: i32 = offset_of!(ActorHot, pc) as i32;
const OFF_ACTOR_REDS: i32 = offset_of!(ActorHot, reds) as i32;
const OFF_ACTOR_YOUNG_TOP: i32 = offset_of!(ActorHot, young_top) as i32;
const OFF_ACTOR_YOUNG_LIMIT: i32 = offset_of!(ActorHot, young_limit) as i32;
const OFF_ACTOR_SAVE_CURSOR: i32 = offset_of!(ActorHot, save_cursor) as i32;
const OFF_ACTOR_X0: i32 = offset_of!(ActorHot, x) as i32;
const OFF_ACTOR_Y_TOP: i32 = offset_of!(ActorHot, y_top) as i32;

const OFF_CTX_SPACES: i32 = offset_of!(JitTurnCtx<'static, 'static>, space_ptrs) as i32;
const OFF_CTX_Y_STACK_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, y_stack_ptr) as i32;
const OFF_CTX_Y_STACK_LEN: i32 = offset_of!(JitTurnCtx<'static, 'static>, y_stack_len) as i32;
const OFF_CTX_Y_WATERMARK: i32 = offset_of!(JitTurnCtx<'static, 'static>, y_stack_watermark) as i32;
const OFF_CTX_X_EXT_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, x_ext_ptr) as i32;
const OFF_CTX_X_WINDOW: i32 = offset_of!(JitTurnCtx<'static, 'static>, x_window) as i32;
const OFF_CTX_FREGS_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, fregs_ptr) as i32;
const OFF_CTX_IC_TABLE_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, ic_table_ptr) as i32;
const OFF_CTX_ROOT_LITS_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, root_lits_ptr) as i32;
const OFF_CTX_EXPORT_ICS_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, export_ics_ptr) as i32;
const OFF_CTX_FUNC_JIT_SLOTS_PTR: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, func_jit_slots_ptr) as i32;
const OFF_CTX_FAST_FUNC_SLOTS_PTR: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, fast_func_slots_ptr) as i32;
const OFF_CTX_MOD_EPOCHS_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, mod_epochs_ptr) as i32;
const OFF_CTX_MOD_EPOCHS_LEN: i32 = offset_of!(JitTurnCtx<'static, 'static>, mod_epochs_len) as i32;
const OFF_CTX_MOD_VIEWS_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, mod_views_ptr) as i32;
const OFF_CTX_MOD_VIEWS_LEN: i32 = offset_of!(JitTurnCtx<'static, 'static>, mod_views_len) as i32;
const OFF_CTX_CALL_FRAMES_PTR: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, call_frames_ptr) as i32;
const OFF_CTX_CATCH_FRAMES_PTR: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, catch_frames_ptr) as i32;
const OFF_CTX_HELPERS_PTR: i32 = JitTurnCtx::<'static, 'static>::HELPERS_PTR_OFFSET as i32;
const OFF_CTX_EXIT_KIND: i32 = offset_of!(JitTurnCtx<'static, 'static>, exit_kind) as i32;
const OFF_CTX_EXIT_PAYLOAD: i32 = offset_of!(JitTurnCtx<'static, 'static>, exit_payload) as i32;
const OFF_CTX_CALL_DEPTH: i32 = offset_of!(JitTurnCtx<'static, 'static>, call_depth) as i32;
const OFF_CTX_CALL_FRAMES_CAP: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, call_frames_cap) as i32;
const OFF_CTX_CATCH_DEPTH: i32 = offset_of!(JitTurnCtx<'static, 'static>, catch_depth) as i32;
const OFF_CTX_CATCH_FRAMES_CAP: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, catch_frames_cap) as i32;
const OFF_CTX_ACTIVE_MOD_ID: i32 = offset_of!(JitTurnCtx<'static, 'static>, active_mod_id) as i32;
const OFF_CTX_FUN_ENTRY_ID: i32 = offset_of!(JitTurnCtx<'static, 'static>, fun_entry_id) as i32;
const OFF_CTX_NATIVE_FLOOR_DEPTH: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, native_floor_depth) as i32;
const OFF_CTX_NATIVE_CALL_DEPTH: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, native_call_depth) as i32;
const OFF_CTX_HAS_CODE_SERVER: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, has_code_server) as i32;
const OFF_CTX_FAST_BIF_ENABLED: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, fast_bif_enabled) as i32;
const OFF_CTX_CACHED_REFC_ID: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, cached_refc_bin_id) as i32;
const OFF_CTX_CACHED_REFC_PTR: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, cached_refc_ptr) as i32;
const OFF_CTX_CACHED_BIN_WORD: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, cached_bin_word) as i32;
const OFF_CTX_CACHED_BIN_PTR: i32 = offset_of!(JitTurnCtx<'static, 'static>, cached_bin_ptr) as i32;
const OFF_CTX_NATIVE_EXT_CALLS: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, native_ext_calls) as i32;
const OFF_CTX_LOCAL_NODE_ATOM: i32 =
    offset_of!(JitTurnCtx<'static, 'static>, local_node_atom) as i32;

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
const OFF_H_CACHE_REFC_BIN: i32 = offset_of!(JitHelperTable, cache_refc_bin) as i32;
const OFF_H_PUT_MAP_EXACT_1: i32 = offset_of!(JitHelperTable, put_map_exact_1) as i32;
const OFF_H_MAP_GET: i32 = offset_of!(JitHelperTable, map_get) as i32;
const OFF_H_RECV_MARKER: i32 = offset_of!(JitHelperTable, recv_marker) as i32;
const OFF_H_LOOP_REC: i32 = offset_of!(JitHelperTable, loop_rec) as i32;
const OFF_H_REMOVE_MESSAGE: i32 = offset_of!(JitHelperTable, remove_message) as i32;
const OFF_H_FAST_EXT_BIF: i32 = offset_of!(JitHelperTable, fast_ext_bif) as i32;
const OFF_H_PHASH2_FAST: i32 = offset_of!(JitHelperTable, phash2_fast) as i32;

const OFF_EIC_EPOCH: i32 = ExportIC::EPOCH_OFFSET as i32;
const OFF_EIC_RX_PTR: i32 = ExportIC::RX_ENTRY_OFFSET as i32;
const OFF_EIC_MOD_AND_PC: i32 = ExportIC::MOD_AND_PC_OFFSET as i32;
const SIZE_EXPORT_IC: i64 = core::mem::size_of::<ExportIC>() as i64;

const OFF_MV_ROOT_LITS: i32 = offset_of!(JitModView, root_lits_ptr) as i32;
const OFF_MV_EXPORT_ICS: i32 = offset_of!(JitModView, export_ics_ptr) as i32;
const OFF_MV_X_REGS_NEEDED: i32 = offset_of!(JitModView, x_regs_needed) as i32;
const OFF_MV_FUN_GENERATION: i32 = offset_of!(JitModView, fun_generation) as i32;
const OFF_MV_FUNC_JIT_SLOTS: i32 = offset_of!(JitModView, func_jit_slots_ptr) as i32;
const OFF_MV_FAST_FUNC_SLOTS: i32 = offset_of!(JitModView, fast_func_slots_ptr) as i32;
const OFF_MV_FUN_ENTRY_ID: i32 = offset_of!(JitModView, fun_entry_id) as i32;

const SIZE_FUNC_JIT_SLOT: i64 = core::mem::size_of::<FuncJitSlot>() as i64;
const OFF_FJS_RX_PTR: i32 = FuncJitSlot::RX_ENTRY_OFFSET as i32;

const SIZE_CALL_FRAME: i64 = core::mem::size_of::<CallFrame>() as i64;
const OFF_CF_CALLER_MOD_ID: i32 = offset_of!(CallFrame, caller_mod_id) as i32;
const OFF_CF_RET_PC: i32 = offset_of!(CallFrame, ret_pc) as i32;
const OFF_CF_SAVED_BASE: i32 = offset_of!(CallFrame, saved_base) as i32;
const OFF_CF_RET_DST: i32 = offset_of!(CallFrame, ret_dst) as i32;
const OFF_CF_SAVED_COUNT: i32 = offset_of!(CallFrame, saved_count) as i32;

const SIZE_CATCH_FRAME: i64 = core::mem::size_of::<CatchFrame>() as i64;
const OFF_KF_KIND: i32 = offset_of!(CatchFrame, kind) as i32;
const OFF_KF_MOD_ID: i32 = offset_of!(CatchFrame, mod_id) as i32;
const OFF_KF_HANDLER_PC: i32 = offset_of!(CatchFrame, handler_pc) as i32;
const OFF_KF_CALL_DEPTH: i32 = offset_of!(CatchFrame, call_depth) as i32;
const OFF_KF_Y_STACK_DEPTH: i32 = offset_of!(CatchFrame, y_stack_depth) as i32;

const _: () = assert!(OFF_CTX_SPACES == 0);
const _: () = assert!(SIZE_EXPORT_IC == 24);

const FAST_USER_NS: u32 = 1;

/// Selects the canonical C/entry calling convention for `triple`:
/// `CallConv::AppleAarch64` on Darwin `aarch64` (`macos`, `ios`, `tvos`, `watchos`, `visionos`)
/// and `CallConv::SystemV` on Unix `x86_64` and Linux/BSD `aarch64`.
#[inline]
#[must_use]
pub fn target_call_conv(triple: &Triple) -> CallConv {
    if matches!(triple.architecture, Architecture::Aarch64(_))
        && triple.operating_system.is_like_darwin()
    {
        CallConv::AppleAarch64
    } else {
        CallConv::SystemV
    }
}

pub(crate) fn make_entry_call_sig(call_conv: CallConv) -> Signature {
    let mut sig_entry = Signature::new(call_conv);
    sig_entry.params.push(AbiParam::new(types::I64)); // rdi/x0: *mut ActorHot
    sig_entry.params.push(AbiParam::new(types::I64)); // rsi/x1: *mut JitTurnCtx
    sig_entry.returns.push(AbiParam::new(types::I64)); // rax/x0: RawOutcomePair.kind
    sig_entry.returns.push(AbiParam::new(types::I64)); // rdx/x1: RawOutcomePair.payload
    sig_entry
}

pub(crate) fn make_fast_call_sig() -> Signature {
    let mut sig = Signature::new(CallConv::Tail);
    sig.params.push(AbiParam::new(types::I64)); // rdi: *mut ActorHot
    sig.params.push(AbiParam::new(types::I64)); // rsi: *mut JitTurnCtx
    sig.params.push(AbiParam::new(types::I64)); // rdx: young_top | (y_top << 32)
    sig.params.push(AbiParam::new(types::I64)); // rcx: reds | (ncd << 32)
    sig.params.push(AbiParam::new(types::I64)); // r8:  X0
    sig.params.push(AbiParam::new(types::I64)); // r9:  X1
    sig.returns.push(AbiParam::new(types::I64)); // rax: ret_x0 or 0x7D sentinel
    sig.returns.push(AbiParam::new(types::I32)); // rcx: young_top
    sig.returns.push(AbiParam::new(types::I32)); // rdx: y_top
    sig.returns.push(AbiParam::new(types::I32)); // rsi: reds
    sig
}

/// Checks whether BEAM function `func_idx` can also compile as a standalone single-entry
/// `CallConv::Tail` fast native function (`fast_F_k`) for direct `call rel32` / `ret` and `ExportIC`.
pub(crate) fn is_fast_callable_func(module: &CodeModule, func_idx: usize) -> bool {
    let Some(fd) = module.functions.get(func_idx) else {
        return false;
    };
    let Some((f_start, f_end)) = module.function_pc_range(func_idx) else {
        return false;
    };
    let entry_pc = fd.entry_pc as usize;
    if entry_pc < f_start || entry_pc >= f_end || (f_end - f_start) > 512 {
        return false;
    }
    let in_fn = |t: u32| {
        let u = t as usize;
        u >= f_start && u < f_end
    };
    for pc in f_start..f_end {
        let insn = module.insns[pc];
        let op = insn.op_byte();
        match op {
            x if x == Opcode::BCatch as u8
                || x == Opcode::BTry as u8
                || x == Opcode::BCatchEnd as u8
                || x == Opcode::BTryEnd as u8
                || x == Opcode::BTryCase as u8
                || x == Opcode::BLoopRec as u8
                || x == Opcode::BLoopRecEnd as u8
                || x == Opcode::BWait as u8
                || x == Opcode::BWaitTimeout as u8
                || x == Opcode::TrapYield as u8
                || x == Opcode::BDebugLine as u8
                || x == Opcode::BDebugLineRestore as u8 =>
            {
                return false;
            }
            x if x == Opcode::BCallOnly as u8 => {
                if insn.imm_u32() != fd.entry_pc {
                    return false;
                }
            }
            x if x == Opcode::Jump as u8
                || x == Opcode::JumpIfSmallLt as u8
                || x == Opcode::JumpIfEq as u8
                || x == Opcode::BsJumpIfTailZero as u8
                || x == Opcode::RecvNextCursor as u8
                || x == Opcode::BIsType as u8 =>
            {
                if !in_fn(insn.imm_u32()) {
                    return false;
                }
            }
            x if x == Opcode::BIsFunction2 as u8
                || x == Opcode::BIsLt as u8
                || x == Opcode::BIsGe as u8
                || x == Opcode::BIsEqExact as u8
                || x == Opcode::BIsNeExact as u8
                || x == Opcode::BIsEq as u8
                || x == Opcode::BIsNe as u8
                || x == Opcode::BTestArity as u8
                || x == Opcode::BBsGetU8 as u8
                || x == Opcode::BBsGetU16Be as u8
                || x == Opcode::BBsGetU32Be as u8 =>
            {
                if !in_fn(insn.target_pc24()) {
                    return false;
                }
            }
            x if x == Opcode::BBsStartMatch4 as u8 => {
                let pc24 = insn.target_pc24();
                if pc24 < BS_START_PC24_RESUME && !in_fn(pc24) {
                    return false;
                }
            }
            x if x == Opcode::BIsTaggedTuple as u8 => {
                if !module
                    .tagged_tuples
                    .get(insn.imm_u32() as usize)
                    .is_some_and(|d| in_fn(d.fail_pc))
                {
                    return false;
                }
            }
            x if x == Opcode::SelectValJump as u8
                || x == Opcode::BSelectVal as u8
                || x == Opcode::BSelectTupleArity as u8 =>
            {
                let Some(jt) = module.jump_tables.get(insn.imm_u32() as usize) else {
                    return false;
                };
                match jt {
                    JumpTableDesc::DenseInt {
                        targets, fail_pc, ..
                    }
                    | JumpTableDesc::SortedWord {
                        targets, fail_pc, ..
                    }
                    | JumpTableDesc::TupleArity {
                        targets, fail_pc, ..
                    }
                    | JumpTableDesc::LinearLiteral {
                        targets, fail_pc, ..
                    } => {
                        if !in_fn(*fail_pc) || !targets.iter().all(|&t| in_fn(t)) {
                            return false;
                        }
                    }
                }
            }
            x if x == Opcode::BBifCall as u8 => {
                if let Some(site) = module.bif_sites.get(insn.imm_u32() as usize)
                    && site.fail_pc != NO_FAIL_PC
                    && !in_fn(site.fail_pc)
                {
                    return false;
                }
            }
            x if x == Opcode::BPutMapAssoc as u8
                || x == Opcode::BPutMapExact as u8
                || x == Opcode::BGetMapElements as u8
                || x == Opcode::BHasMapFields as u8 =>
            {
                if let Some(d) = module.map_ops.get(insn.imm_u32() as usize)
                    && d.fail_pc != NO_FAIL_PC
                    && !in_fn(d.fail_pc)
                {
                    return false;
                }
            }
            x if x == Opcode::BFadd as u8
                || x == Opcode::BFsub as u8
                || x == Opcode::BFmul as u8
                || x == Opcode::BFdiv as u8 =>
            {
                let fpc = insn.imm_u32();
                if fpc != NO_FAIL_PC && !in_fn(fpc) {
                    return false;
                }
            }
            x if x == Opcode::BBsTestTail as u8 => {
                if !module
                    .bs_tails
                    .get(insn.imm_u32() as usize)
                    .is_some_and(|d| in_fn(d.fail_pc))
                {
                    return false;
                }
            }
            x if x == Opcode::BBsGetBinary as u8 => {
                if let Some(d) = module.bs_binaries.get(insn.imm_u32() as usize)
                    && d.fail_pc != NO_FAIL_PC
                    && !in_fn(d.fail_pc)
                {
                    return false;
                }
            }
            x if x == Opcode::BBsGeneral as u8 => {
                if let Some(d) = module.bs_generals.get(insn.imm_u32() as usize)
                    && d.fail_pc != NO_FAIL_PC
                    && !in_fn(d.fail_pc)
                {
                    return false;
                }
            }
            x if x == Opcode::BBsCreateBin as u8 => {
                if let Some(d) = module.bs_creates.get(insn.imm_u32() as usize)
                    && d.fail_pc != NO_FAIL_PC
                    && !in_fn(d.fail_pc)
                {
                    return false;
                }
            }
            x if x == Opcode::BNativeRecord as u8 => {
                if let Some(d) = module.native_record_ops.get(insn.imm_u32() as usize)
                    && d.fail_pc() != NO_FAIL_PC
                    && !in_fn(d.fail_pc())
                {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

#[cfg(feature = "jit")]
struct PendingUserReloc {
    func_base: usize,
    offset: u32,
    kind: Reloc,
    addend: i64,
    target_user: Option<(u32, u32)>,
}

/// Resolves intra-artifact PC-relative `call` relocations (`E8 rel32` on x86-64, `BL imm26` on AArch64)
/// in `#![forbid(unsafe_code)]` byte slices, returning the count of any unresolved external relocations.
#[cfg(feature = "jit")]
fn link_internal_relocs(
    code: &mut [u8],
    relocs: &[PendingUserReloc],
    func_offsets: &HashMap<(u32, u32), usize>,
) -> usize {
    let mut unresolved = 0usize;
    for rel in relocs {
        let Some(key) = rel.target_user else {
            unresolved += 1;
            continue;
        };
        let Some(&target_off) = func_offsets.get(&key) else {
            unresolved += 1;
            continue;
        };
        let Some(site) = rel.func_base.checked_add(rel.offset as usize) else {
            unresolved += 1;
            continue;
        };
        let Some(site_end) = site.checked_add(4) else {
            unresolved += 1;
            continue;
        };
        match rel.kind {
            Reloc::X86CallPCRel4 | Reloc::X86PCRel4 | Reloc::X86CallPLTRel4 => {
                let disp = (target_off as i64) - (site as i64) + rel.addend;
                let Ok(disp32) = i32::try_from(disp) else {
                    unresolved += 1;
                    continue;
                };
                let Some(dst) = code.get_mut(site..site_end) else {
                    unresolved += 1;
                    continue;
                };
                dst.copy_from_slice(&disp32.to_le_bytes());
            }
            Reloc::Arm64Call => {
                let byte_disp = (target_off as i64) - (site as i64) + rel.addend;
                let word_disp = byte_disp >> 2;
                if (byte_disp & 3) != 0 || !(-(1 << 25)..(1 << 25)).contains(&word_disp) {
                    unresolved += 1;
                    continue;
                }
                let Some(dst) = code.get_mut(site..site_end) else {
                    unresolved += 1;
                    continue;
                };
                let orig = u32::from_le_bytes([dst[0], dst[1], dst[2], dst[3]]);
                let patched = (orig & 0xFC00_0000) | ((word_disp as u32) & 0x03FF_FFFF);
                dst.copy_from_slice(&patched.to_le_bytes());
            }
            _ => {
                unresolved += 1;
            }
        }
    }
    unresolved
}

#[cfg(feature = "jit")]
fn format_beam_perf_symbol(
    module: &CodeModule,
    atoms: Option<&AtomTable>,
    func_idx_opt: Option<usize>,
    fast_suffix: bool,
) -> String {
    let mod_name = atoms
        .and_then(|a| a.resolve(module.name_atom))
        .or_else(|| {
            module
                .line_files
                .first()
                .and_then(|b| core::str::from_utf8(b).ok())
                .and_then(|p| std::path::Path::new(p).file_stem())
                .and_then(|s| s.to_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| format!("mod#{}", module.name_atom));

    if let Some(fi) = func_idx_opt
        && let Some(fd) = module.functions.get(fi)
    {
        let fun_name = atoms
            .and_then(|a| a.resolve(fd.fun_atom))
            .unwrap_or_else(|| format!("fun#{}", fd.fun_atom));
        if fast_suffix {
            format!("beam:{mod_name}:{fun_name}/{}$fast", fd.arity)
        } else {
            format!("beam:{mod_name}:{fun_name}/{}", fd.arity)
        }
    } else if module.functions.len() == 1 {
        let fd = module.functions[0];
        let fun_name = atoms
            .and_then(|a| a.resolve(fd.fun_atom))
            .unwrap_or_else(|| format!("fun#{}", fd.fun_atom));
        format!("beam:{mod_name}:{fun_name}/{}", fd.arity)
    } else {
        format!("beam:{mod_name}:$dispatch/0")
    }
}

#[cfg(feature = "jit")]
pub(crate) fn ensure_supported_jit_arch(arch: Architecture) -> Result<(), JitCompileError> {
    // Cranelift asserts on big-endian AArch64.
    if !matches!(
        arch,
        Architecture::X86_64 | Architecture::Aarch64(target_lexicon::Aarch64Architecture::Aarch64)
    ) {
        return Err(JitCompileError::CodegenError(format!(
            "unsupported JIT target architecture `{arch}`: only x86_64 and little-endian aarch64 are supported"
        )));
    }
    Ok(())
}

/// The ISA builder for the host. Looking up an unsupported host can panic, so the
/// architecture is checked first.
#[cfg(feature = "jit")]
pub(crate) fn host_isa_builder() -> Result<cranelift_codegen::isa::Builder, JitCompileError> {
    ensure_supported_jit_arch(Triple::host().architecture)?;
    cranelift_native::builder().map_err(JitCompileError::HostIsaUnavailable)
}

/// Cranelift native compiler lowering `CodeModule::insns` to register-pinned machine code.
#[cfg(feature = "jit")]
pub struct JitCompiler {
    isa: OwnedTargetIsa,
    want_disasm: bool,
    preemption_enabled: bool,
    sandbox_surface: dreamvm_core_code::SandboxSurface,
    perf_profiler: Option<Arc<Mutex<crate::perf_jit::PerfJitProfiler>>>,
}

#[cfg(feature = "jit")]
impl JitCompiler {
    pub fn new_host(want_disasm: bool) -> Result<Self, JitCompileError> {
        Self::new_host_with_preemption(want_disasm, true)
    }

    /// Creates a host-ISA [`JitCompiler`] with explicit `preemption_enabled` (`false` elides all
    /// loop backedge and call reduction checks for [`dreamvm_core_actor::SlicePreemptionPolicy::Cooperative`]).
    pub fn new_host_with_preemption(
        want_disasm: bool,
        preemption_enabled: bool,
    ) -> Result<Self, JitCompileError> {
        #[cfg(feature = "jit")]
        crate::match_spec_jit::install_match_spec_jit_hook();
        let mut flag_builder = settings::builder();
        let _ = flag_builder.set("opt_level", "speed");
        let _ = flag_builder.set("preserve_frame_pointers", "true");
        #[cfg(not(debug_assertions))]
        let _ = flag_builder.set("enable_verifier", "false");
        let isa_builder = host_isa_builder()?;
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
        Ok(Self {
            isa,
            want_disasm,
            preemption_enabled,
            sandbox_surface: dreamvm_core_code::SandboxSurface::TrustedNode,
            perf_profiler: None,
        })
    }

    /// Creates a host-ISA [`JitCompiler`] using Cranelift's linear `single_pass` register
    /// allocator for fast background compilation of large (`> 1,024`-insn) functions.
    pub fn new_host_single_pass_with_preemption(
        want_disasm: bool,
        preemption_enabled: bool,
    ) -> Result<Self, JitCompileError> {
        #[cfg(feature = "jit")]
        crate::match_spec_jit::install_match_spec_jit_hook();
        let mut flag_builder = settings::builder();
        let _ = flag_builder.set("opt_level", "speed");
        let _ = flag_builder.set("regalloc_algorithm", "single_pass");
        let _ = flag_builder.set("preserve_frame_pointers", "true");
        #[cfg(not(debug_assertions))]
        let _ = flag_builder.set("enable_verifier", "false");
        let isa_builder = host_isa_builder()?;
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
        Ok(Self {
            isa,
            want_disasm,
            preemption_enabled,
            sandbox_surface: dreamvm_core_code::SandboxSurface::TrustedNode,
            perf_profiler: None,
        })
    }

    /// Creates a [`JitCompiler`] targeting an explicit [`Triple`] (e.g. `aarch64-unknown-linux-gnu`
    /// or `aarch64-apple-darwin`) for cross-ISA machine-code, ABI, and relocation verification.
    pub fn new_for_triple(
        triple: Triple,
        want_disasm: bool,
        preemption_enabled: bool,
    ) -> Result<Self, JitCompileError> {
        ensure_supported_jit_arch(triple.architecture)?;
        #[cfg(feature = "jit")]
        crate::match_spec_jit::install_match_spec_jit_hook();
        let mut flag_builder = settings::builder();
        let _ = flag_builder.set("opt_level", "speed");
        let _ = flag_builder.set("preserve_frame_pointers", "true");
        #[cfg(not(debug_assertions))]
        let _ = flag_builder.set("enable_verifier", "false");
        let isa_builder = cranelift_codegen::isa::lookup(triple)
            .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
        Ok(Self {
            isa,
            want_disasm,
            preemption_enabled,
            sandbox_surface: dreamvm_core_code::SandboxSurface::TrustedNode,
            perf_profiler: None,
        })
    }

    #[must_use]
    pub fn with_preemption(mut self, preemption_enabled: bool) -> Self {
        self.preemption_enabled = preemption_enabled;
        self
    }

    /// Configures the [`dreamvm_core_code::SandboxSurface`] used for lowering inline BIFs
    /// (`InlineBifKind::Self0`, `InlineBifKind::Node0`).
    #[must_use]
    pub fn with_sandbox_surface(mut self, surface: dreamvm_core_code::SandboxSurface) -> Self {
        self.sandbox_surface = surface;
        self
    }

    #[inline]
    #[must_use]
    pub fn sandbox_surface(&self) -> dreamvm_core_code::SandboxSurface {
        self.sandbox_surface
    }

    #[inline]
    #[must_use]
    pub fn preemption_enabled(&self) -> bool {
        self.preemption_enabled
    }

    #[inline]
    #[must_use]
    pub fn entry_call_conv(&self) -> CallConv {
        target_call_conv(self.isa.triple())
    }

    /// Attaches an explicit [`crate::perf_jit::PerfJitProfiler`] sink for `perf.map` / `jitdump` records.
    #[must_use]
    pub fn with_perf_profiler(
        mut self,
        profiler: Arc<Mutex<crate::perf_jit::PerfJitProfiler>>,
    ) -> Self {
        self.perf_profiler = Some(profiler);
        self
    }

    pub fn set_perf_profiler(&mut self, profiler: Arc<Mutex<crate::perf_jit::PerfJitProfiler>>) {
        self.perf_profiler = Some(profiler);
    }

    pub fn compile_module(&self, module: &CodeModule) -> Result<CompiledModule, JitCompileError> {
        self.compile_module_with_context(module, None, None)
    }

    pub fn compile_module_with_context(
        &self,
        module: &CodeModule,
        atoms: Option<&AtomTable>,
        literal_words: Option<&[RawWord]>,
    ) -> Result<CompiledModule, JitCompileError> {
        self.compile_pc_range(module, 0, module.insns.len(), 0, None, atoms, literal_words)
    }

    /// Compiles a single BEAM function (`func_idx`) of `module` covering `[start_pc, end_pc)`.
    pub fn compile_function(
        &self,
        module: &CodeModule,
        func_idx: usize,
    ) -> Result<CompiledModule, JitCompileError> {
        self.compile_function_with_context(module, func_idx, None, None)
    }

    pub fn compile_function_with_context(
        &self,
        module: &CodeModule,
        func_idx: usize,
        atoms: Option<&AtomTable>,
        literal_words: Option<&[RawWord]>,
    ) -> Result<CompiledModule, JitCompileError> {
        let Some((start_pc, end_pc)) = module.function_pc_range(func_idx) else {
            return Err(JitCompileError::NotAdmitted { insns: 0 });
        };
        let len = end_pc - start_pc;
        if len > JIT_FUNC_INSN_LIMIT {
            return Err(JitCompileError::NotAdmitted { insns: len });
        }
        self.compile_pc_range(
            module,
            start_pc,
            end_pc,
            (func_idx + 1) as u32,
            Some(func_idx),
            atoms,
            literal_words,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_pc_range(
        &self,
        module: &CodeModule,
        range_start: usize,
        range_end: usize,
        unit_ns: u32,
        single_func_idx: Option<usize>,
        atoms: Option<&AtomTable>,
        literal_words: Option<&[RawWord]>,
    ) -> Result<CompiledModule, JitCompileError> {
        let is_whole_mod = range_start == 0 && range_end == module.insns.len();
        let float_atom_id = atoms.and_then(|a| a.lookup("float"));
        let phash2_atom_id = atoms
            .and_then(|a| a.lookup("phash2"))
            .or_else(|| dreamvm_core_word::FrozenAtomBase::bootstrap().lookup("phash2"));
        let want_perf =
            self.perf_profiler.is_some() || crate::perf_jit::global_perf_profiler().is_some();
        let mut bcall_targets: HashSet<u32> = HashSet::new();
        if is_whole_mod {
            for insn in &module.insns {
                if insn.op_byte() == Opcode::BCall as u8 {
                    bcall_targets.insert(insn.imm_u32());
                }
            }
        }
        // Discover BEAM functions inside `[range_start, range_end)` eligible for a colocated
        // `CallConv::Tail` fast native entry (`fast_F_k`), skipping `module_info/0,1` and
        // uncalled large wrappers during whole-module compilation so background tier-up stays sub-ms.
        let mut fast_funcs: Vec<usize> = Vec::new();
        let mut fast_by_entry_pc: HashMap<u32, (usize, u8, Option<PureBaseClause>)> =
            HashMap::new();
        for (func_idx, fd) in module.functions.iter().enumerate() {
            let Some((fs, fe)) = module.function_pc_range(func_idx) else {
                continue;
            };
            if fs < range_start || fe > range_end {
                continue;
            }
            if is_whole_mod_module_info_or_dead(module, fd, fs, fe, is_whole_mod, &bcall_targets) {
                continue;
            }
            if is_fast_callable_func(module, func_idx) {
                let base_clause = detect_pure_base_clause(module, func_idx, None);
                fast_funcs.push(func_idx);
                fast_by_entry_pc.insert(fd.entry_pc, (func_idx, fd.arity, base_clause));
            }
        }
        if is_whole_mod && fast_funcs.len() > 4 {
            let mut reachable: HashSet<usize> = HashSet::new();
            let mut queue: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
            for (fi, slot) in module.func_jit_slots().iter().enumerate() {
                if slot.hotness(core::sync::atomic::Ordering::Relaxed) > 0 && reachable.insert(fi) {
                    queue.push_back(fi);
                }
            }
            if !reachable.is_empty() {
                while let Some(fi) = queue.pop_front() {
                    let Some((fs, fe)) = module.function_pc_range(fi) else {
                        continue;
                    };
                    for &insn in &module.insns[fs..fe] {
                        let op = insn.op_byte();
                        if op == Opcode::BCall as u8 || op == Opcode::BCallOnly as u8 {
                            if let Some(ci) = module.func_slot_index_for_pc(insn.imm_u32())
                                && reachable.insert(ci)
                            {
                                queue.push_back(ci);
                            }
                        } else if op == Opcode::BMakeFun3 as u8
                            && let Some(mf) = module.make_funs.get(insn.imm_u32() as usize)
                            && let Some(lam) = module.lambdas.get(mf.lambda_idx as usize)
                            && let Some(ci) = module.func_slot_index_for_pc(lam.entry_pc)
                            && reachable.insert(ci)
                        {
                            queue.push_back(ci);
                        }
                    }
                }
                fast_funcs.retain(|fi| reachable.contains(fi));
                fast_by_entry_pc.retain(|_, (fi, _, _)| reachable.contains(fi));
            }
        }

        let entry_call_conv = target_call_conv(self.isa.triple());
        let preemption_enabled = self.preemption_enabled;
        let sandbox_surface = self.sandbox_surface;
        let sig_entry = make_entry_call_sig(entry_call_conv);

        std::thread_local! {
            static TLS_FB_CTX: core::cell::RefCell<FunctionBuilderContext> =
                core::cell::RefCell::new(FunctionBuilderContext::new());
            static TLS_CODEGEN_CTX: core::cell::RefCell<Context> =
                core::cell::RefCell::new(Context::new());
        }

        let mut combined_code: Vec<u8> = Vec::new();
        let mut disasm = String::new();
        let mut pending_relocs: Vec<PendingUserReloc> = Vec::new();
        let mut func_offsets: HashMap<(u32, u32), usize> = HashMap::new();
        let mut total_trap_count = 0usize;
        let mut total_stackmap_count = 0usize;
        struct PendingPerfFn {
            base_off: usize,
            code_len: usize,
            perf_func_idx: Option<usize>,
            is_fast: bool,
            debug_lines: Vec<crate::perf_jit::PerfLineEntry>,
        }
        let mut pending_perf_fns: Vec<PendingPerfFn> = Vec::new();

        let mut emit_compiled_fn = |func: Function,
                                    ns: u32,
                                    idx: u32,
                                    perf_func_idx: Option<usize>,
                                    is_fast: bool,
                                    min_pc: u32|
         -> Result<usize, JitCompileError> {
            while !combined_code.len().is_multiple_of(16) {
                combined_code.push(0xCC);
            }
            let base_off = combined_code.len();
            func_offsets.insert((ns, idx), base_off);

            TLS_CODEGEN_CTX.with(|cell| {
                let mut ctx = cell.borrow_mut();
                ctx.clear();
                ctx.func = func;
                ctx.set_disasm(self.want_disasm);
                let mut ctrl = ControlPlane::default();
                let compiled = ctx
                    .compile(&*self.isa, &mut ctrl)
                    .map_err(|e| JitCompileError::CodegenError(format!("{e:?}")))?;

                let code_len = compiled.code_buffer().len();
                combined_code.extend_from_slice(compiled.code_buffer());
                if want_perf && code_len > 0 {
                    let mut lines = Vec::new();
                    let mut prev_loc: Option<(String, u32)> = None;
                    for sl in compiled.buffer.get_srclocs_sorted() {
                        if sl.loc.is_default() {
                            continue;
                        }
                        let beam_pc = sl.loc.bits();
                        if let Some((file, line)) = module.location_at_pc(beam_pc, min_pc)
                            && line > 0
                        {
                            let same = prev_loc
                                .as_ref()
                                .is_some_and(|(pf, pl)| pf == file && *pl == line);
                            if !same {
                                let f_owned = file.to_owned();
                                lines.push(crate::perf_jit::PerfLineEntry {
                                    code_offset: sl.start,
                                    file: f_owned.clone(),
                                    line,
                                });
                                prev_loc = Some((f_owned, line));
                            }
                        }
                    }
                    pending_perf_fns.push(PendingPerfFn {
                        base_off,
                        code_len,
                        perf_func_idx,
                        is_fast,
                        debug_lines: lines,
                    });
                }
                let raw_relocs: Vec<_> = compiled
                    .buffer
                    .relocs()
                    .iter()
                    .map(|rel| {
                        let uref = match rel.target {
                            FinalizedRelocTarget::ExternalName(ExternalName::User(u)) => Some(u),
                            _ => None,
                        };
                        (rel.offset, rel.kind, rel.addend, uref)
                    })
                    .collect();
                total_trap_count += compiled
                    .buffer
                    .traps()
                    .iter()
                    .filter(|t| {
                        t.code != TrapCode::INTEGER_DIVISION_BY_ZERO
                            && t.code != TrapCode::INTEGER_OVERFLOW
                    })
                    .count();
                total_stackmap_count += compiled.buffer.user_stack_maps().len();
                if let Some(vc) = &compiled.vcode {
                    if !disasm.is_empty() {
                        disasm.push('\n');
                    }
                    disasm.push_str(vc);
                }
                for (offset, kind, addend, uref) in raw_relocs {
                    let target_user = uref.map(|u| {
                        let uname = &ctx.func.params.user_named_funcs()[u];
                        (uname.namespace, uname.index)
                    });
                    pending_relocs.push(PendingUserReloc {
                        func_base: base_off,
                        offset,
                        kind,
                        addend,
                        target_user,
                    });
                }
                Ok(base_off)
            })
        };

        let mut entry_func = Function::with_name_signature(
            cranelift_codegen::ir::UserFuncName::user(0, unit_ns.wrapping_add(module.name_atom)),
            sig_entry,
        );
        let (mut inline_fast_ops, mut helper_callouts_emitted) = TLS_FB_CTX.with(|cell| {
            let mut fb_ctx = cell.borrow_mut();
            let mut bx = FunctionBuilder::new(&mut entry_func, &mut fb_ctx);
            let counts = lower_pc_range_with_sandbox(
                &mut bx,
                module,
                range_start,
                range_end,
                &fast_by_entry_pc,
                None,
                None,
                None,
                None,
                float_atom_id,
                phash2_atom_id,
                atoms,
                literal_words,
                entry_call_conv,
                preemption_enabled,
                sandbox_surface,
            );
            bx.finalize();
            counts
        });
        let entry_min_pc = single_func_idx
            .and_then(|fi| module.function_pc_range(fi).map(|(s, _)| s as u32))
            .unwrap_or(0);
        let entry_off = emit_compiled_fn(
            entry_func,
            0,
            unit_ns.wrapping_add(module.name_atom),
            single_func_idx,
            false,
            entry_min_pc,
        )?;
        debug_assert_eq!(entry_off, 0);

        let mut fast_func_offsets = vec![None; module.fast_jit_slots_len()];
        for &func_idx in &fast_funcs {
            let Some((f_start, f_end)) = module.function_pc_range(func_idx) else {
                continue;
            };
            let fd = module.functions[func_idx];
            let mut ffunc = Function::with_name_signature(
                cranelift_codegen::ir::UserFuncName::user(FAST_USER_NS, func_idx as u32),
                make_fast_call_sig(),
            );
            let (f_fast_ops, f_callouts) = TLS_FB_CTX.with(|cell| {
                let mut fb_ctx = cell.borrow_mut();
                let mut bx = FunctionBuilder::new(&mut ffunc, &mut fb_ctx);
                let counts = lower_pc_range_with_sandbox(
                    &mut bx,
                    module,
                    f_start,
                    f_end,
                    &fast_by_entry_pc,
                    Some((fd.entry_pc, fd.arity)),
                    None,
                    None,
                    None,
                    float_atom_id,
                    phash2_atom_id,
                    atoms,
                    literal_words,
                    entry_call_conv,
                    preemption_enabled,
                    sandbox_surface,
                );
                bx.finalize();
                counts
            });
            inline_fast_ops += f_fast_ops;
            helper_callouts_emitted += f_callouts;
            let off = emit_compiled_fn(
                ffunc,
                FAST_USER_NS,
                func_idx as u32,
                Some(func_idx),
                true,
                f_start as u32,
            )?;
            if let Some(slot) = fast_func_offsets.get_mut(func_idx) {
                *slot = Some(off);
            }
        }

        let unresolved_relocs =
            link_internal_relocs(&mut combined_code, &pending_relocs, &func_offsets);

        let artifact = SealedNativeArtifact::seal_wx(
            &combined_code,
            unresolved_relocs,
            total_trap_count,
            total_stackmap_count,
            module.coverage.clone(),
        )
        .map_err(JitCompileError::LoaderError)?;

        if want_perf && let Ok(rx_base) = artifact.entry_rx_addr(0) {
            for pf in pending_perf_fns {
                let symbol = format_beam_perf_symbol(module, atoms, pf.perf_func_idx, pf.is_fast);
                let rec = crate::perf_jit::PerfSymbolRecord {
                    code_addr: rx_base.wrapping_add(pf.base_off as u64),
                    symbol,
                    code_bytes: combined_code[pf.base_off..pf.base_off + pf.code_len].to_vec(),
                    debug_lines: pf.debug_lines,
                };
                if let Some(custom) = &self.perf_profiler
                    && let Ok(mut guard) = custom.lock()
                {
                    let _ = guard.emit_symbol(&rec);
                }
                if let Some(glob) = crate::perf_jit::global_perf_profiler()
                    && let Ok(mut guard) = glob.lock()
                {
                    let _ = guard.emit_symbol(&rec);
                }
            }
        }

        Ok(CompiledModule {
            artifact: CompiledArtifact::Wx(artifact),
            disasm,
            inline_fast_ops,
            helper_callouts_emitted,
            fast_func_offsets,
            sandbox_surface: self.sandbox_surface,
        })
    }
}

/// Forward SSA register type lattice combining `.beam` `"Type"`-chunk operand facts,
/// guard pass refinements, and value-producing opcode types.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum KnownRegType {
    #[default]
    Unknown,
    SmallI61,
    Integer,
    FiniteFloat,
    Number,
    Atom,
    Boolean,
    Cons,
    Nil,
    List,
    EmptyTuple,
    TupleMinArity {
        min: u16,
        exact: bool,
    },
    FlatMap,
    Map,
    Binary,
    Bitstring,
    Pid,
    Port,
    Reference,
    Fun,
}

impl KnownRegType {
    #[inline]
    const fn from_hint(h: RegTypeHint) -> Self {
        match h.0 {
            1 => Self::SmallI61,
            2 => Self::Integer,
            3 => Self::FiniteFloat,
            4 => Self::Number,
            5 => Self::Atom,
            6 => Self::Boolean,
            7 => Self::Cons,
            8 => Self::Nil,
            9 => Self::List,
            10 => Self::EmptyTuple,
            11 => Self::TupleMinArity {
                min: 0,
                exact: false,
            },
            12 => Self::Map,
            13 => Self::Binary,
            14 => Self::Bitstring,
            15 => Self::Pid,
            16 => Self::Port,
            17 => Self::Reference,
            18 => Self::Fun,
            _ => Self::Unknown,
        }
    }

    fn from_literal_word(slice: &[RawWord], w: RawWord) -> Self {
        if w.as_small().is_some() {
            return Self::SmallI61;
        }
        if w == RawWord::atom(ATOM_TRUE) || w == RawWord::atom(ATOM_FALSE) {
            return Self::Boolean;
        }
        if w.is_atom() {
            return Self::Atom;
        }
        if w.is_nil() {
            return Self::Nil;
        }
        if w == RawWord::EMPTY_TUPLE {
            return Self::EmptyTuple;
        }
        if w.tag() == TAG_CONS {
            return Self::Cons;
        }
        if w.ptr_space() == SPACE_LITERAL
            && let Some(&hdr) = slice.get(w.ptr_index())
        {
            if w.tag() == TAG_TUPLE {
                let arity = RawWord::header_payload(hdr.0);
                return Self::TupleMinArity {
                    min: arity.min(usize::from(u16::MAX)) as u16,
                    exact: u16::try_from(arity).is_ok(),
                };
            }
            if w.tag() == TAG_BOXED {
                return match hdr.0 & HDR_SUBTAG_MASK {
                    HDR_BIG_INT => Self::Integer,
                    HDR_FLOAT => Self::FiniteFloat,
                    HDR_FLATMAP => Self::FlatMap,
                    HDR_HAMT_NODE => Self::Map,
                    HDR_HEAP_BIN => Self::Binary,
                    HDR_SUB_BIN => {
                        if ((hdr.0 >> 7) & 7) == 0 {
                            Self::Binary
                        } else {
                            Self::Bitstring
                        }
                    }
                    HDR_CLOSURE => Self::Fun,
                    _ => Self::Unknown,
                };
            }
        }
        Self::Unknown
    }

    #[inline]
    fn join(self, other: Self) -> Self {
        if self == other {
            return self;
        }
        match (self, other) {
            (Self::SmallI61, Self::Integer) | (Self::Integer, Self::SmallI61) => Self::Integer,
            (
                Self::SmallI61 | Self::Integer | Self::FiniteFloat | Self::Number,
                Self::SmallI61 | Self::Integer | Self::FiniteFloat | Self::Number,
            ) => Self::Number,
            (Self::Boolean, Self::Atom) | (Self::Atom, Self::Boolean) => Self::Atom,
            (Self::Cons | Self::Nil | Self::List, Self::Cons | Self::Nil | Self::List) => {
                Self::List
            }
            (Self::EmptyTuple, Self::TupleMinArity { .. })
            | (Self::TupleMinArity { .. }, Self::EmptyTuple) => Self::TupleMinArity {
                min: 0,
                exact: false,
            },
            (
                Self::TupleMinArity { min: m1, exact: e1 },
                Self::TupleMinArity { min: m2, exact: e2 },
            ) => Self::TupleMinArity {
                min: m1.min(m2),
                exact: e1 && e2 && m1 == m2,
            },
            (Self::FlatMap, Self::Map) | (Self::Map, Self::FlatMap) => Self::Map,
            (Self::Binary, Self::Bitstring) | (Self::Bitstring, Self::Binary) => Self::Bitstring,
            _ => Self::Unknown,
        }
    }

    #[inline]
    fn refine(self, fact: Self) -> Self {
        if fact == Self::Unknown || self == fact {
            return self;
        }
        if self == Self::Unknown {
            return fact;
        }
        match (self, fact) {
            (Self::SmallI61, Self::Integer | Self::Number)
            | (Self::Integer | Self::Number, Self::SmallI61) => Self::SmallI61,
            (Self::Integer, Self::Number) | (Self::Number, Self::Integer) => Self::Integer,
            (Self::FiniteFloat, Self::Number) | (Self::Number, Self::FiniteFloat) => {
                Self::FiniteFloat
            }
            (Self::Boolean, Self::Atom) | (Self::Atom, Self::Boolean) => Self::Boolean,
            (Self::Cons, Self::List) | (Self::List, Self::Cons) => Self::Cons,
            (Self::Nil, Self::List) | (Self::List, Self::Nil) => Self::Nil,
            (Self::EmptyTuple, Self::TupleMinArity { min: 0, .. })
            | (Self::TupleMinArity { min: 0, .. }, Self::EmptyTuple) => Self::EmptyTuple,
            (
                Self::TupleMinArity { min: m1, exact: e1 },
                Self::TupleMinArity { min: m2, exact: e2 },
            ) => {
                if e1 {
                    self
                } else if e2 {
                    fact
                } else {
                    Self::TupleMinArity {
                        min: m1.max(m2),
                        exact: false,
                    }
                }
            }
            (Self::FlatMap, Self::Map) | (Self::Map, Self::FlatMap) => Self::FlatMap,
            (Self::Binary, Self::Bitstring) | (Self::Bitstring, Self::Binary) => Self::Binary,
            _ => self,
        }
    }

    #[inline]
    const fn is_small(self) -> bool {
        matches!(self, Self::SmallI61)
    }

    #[inline]
    const fn is_integer(self) -> bool {
        matches!(self, Self::SmallI61 | Self::Integer)
    }

    #[inline]
    const fn is_immediate(self) -> bool {
        matches!(
            self,
            Self::SmallI61 | Self::Atom | Self::Boolean | Self::Nil | Self::EmptyTuple
        )
    }

    #[inline]
    const fn nonempty_tuple_min(self) -> Option<(u16, bool)> {
        match self {
            Self::TupleMinArity { min, exact } if min >= 1 => Some((min, exact)),
            _ => None,
        }
    }

    #[inline]
    const fn for_type_test_pass(kind: TypeTestKind) -> Self {
        match kind {
            TypeTestKind::Integer => Self::Integer,
            TypeTestKind::Float => Self::FiniteFloat,
            TypeTestKind::Number => Self::Number,
            TypeTestKind::Atom => Self::Atom,
            TypeTestKind::Boolean => Self::Boolean,
            TypeTestKind::Pid => Self::Pid,
            TypeTestKind::Port => Self::Port,
            TypeTestKind::Reference => Self::Reference,
            TypeTestKind::Nil => Self::Nil,
            TypeTestKind::NonemptyList => Self::Cons,
            TypeTestKind::List => Self::List,
            TypeTestKind::Tuple => Self::TupleMinArity {
                min: 0,
                exact: false,
            },
            TypeTestKind::Map => Self::Map,
            TypeTestKind::Binary => Self::Binary,
            TypeTestKind::Bitstr => Self::Bitstring,
            TypeTestKind::Function => Self::Fun,
        }
    }

    /// Returns `Some(true)` when `self` statically satisfies `kind`, `Some(false)` when disjoint,
    /// or `None` when a runtime test is still required.
    const fn decide_type_test(self, kind: TypeTestKind) -> Option<bool> {
        if matches!(self, Self::Unknown) {
            return None;
        }
        match kind {
            TypeTestKind::Integer => match self {
                Self::SmallI61 | Self::Integer => Some(true),
                Self::Number => None,
                _ => Some(false),
            },
            TypeTestKind::Float => match self {
                Self::FiniteFloat => Some(true),
                Self::Number => None,
                _ => Some(false),
            },
            TypeTestKind::Number => match self {
                Self::SmallI61 | Self::Integer | Self::FiniteFloat | Self::Number => Some(true),
                _ => Some(false),
            },
            TypeTestKind::Atom => match self {
                Self::Atom | Self::Boolean => Some(true),
                _ => Some(false),
            },
            TypeTestKind::Boolean => match self {
                Self::Boolean => Some(true),
                Self::Atom => None,
                _ => Some(false),
            },
            TypeTestKind::Pid => Some(matches!(self, Self::Pid)),
            TypeTestKind::Port => Some(matches!(self, Self::Port)),
            TypeTestKind::Reference => Some(matches!(self, Self::Reference)),
            TypeTestKind::Nil => match self {
                Self::Nil => Some(true),
                Self::List => None,
                _ => Some(false),
            },
            TypeTestKind::NonemptyList => match self {
                Self::Cons => Some(true),
                Self::List => None,
                _ => Some(false),
            },
            TypeTestKind::List => match self {
                Self::Cons | Self::Nil | Self::List => Some(true),
                _ => Some(false),
            },
            TypeTestKind::Tuple => match self {
                Self::EmptyTuple | Self::TupleMinArity { .. } => Some(true),
                _ => Some(false),
            },
            TypeTestKind::Map => match self {
                Self::FlatMap | Self::Map => Some(true),
                _ => Some(false),
            },
            TypeTestKind::Binary => match self {
                Self::Binary => Some(true),
                Self::Bitstring => None,
                _ => Some(false),
            },
            TypeTestKind::Bitstr => match self {
                Self::Binary | Self::Bitstring => Some(true),
                _ => Some(false),
            },
            TypeTestKind::Function => Some(matches!(self, Self::Fun)),
        }
    }
}

#[derive(Clone, Copy)]
struct FastModPtrs {
    root_lits_ptr: Value,
    export_ics_ptr: Value,
    func_slots_ptr: Value,
    fast_func_slots_ptr: Value,
    fun_entry_id32: Value,
}

#[derive(Clone, Copy)]
enum LowerMode {
    Entry,
    FastFunc {
        entry_pc: u32,
        val_ncd: Value,
        mod_ptrs: Option<FastModPtrs>,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum PureBaseGuard {
    ExactImm { expected: u64 },
    MaskPairImm { mask: u64, expected: u64 },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PureBaseClause {
    guard: PureBaseGuard,
    ret_const: Option<u64>,
}

/// Returns `true` when `w` is an immediate (`TAG_SMALL` or `TAG_IMM`, i.e. `(w.0 & 0b110) == 0`)
/// whose raw 64-bit encoding is invariant across loads (and within `frozen_atom_limit` in AOT mode).
/// Compound `SPACE_LITERAL` words (`TAG_CONS | TAG_TUPLE | TAG_BOXED`) always return `false` and
/// load dynamically from `[ctx.root_lits_ptr + lit_idx * 8]`.
#[inline]
pub(crate) fn is_inlinable_lit(w: RawWord, frozen_atom_limit: Option<u32>) -> bool {
    if (w.0 & 0b110) != 0 {
        return false;
    }
    if let Some(lim) = frozen_atom_limit
        && let Some(atom_id) = w.as_atom()
    {
        return atom_id <= lim;
    }
    w.as_pid().is_none() && w.as_port().is_none()
}

pub(crate) fn is_whole_mod_module_info_or_dead(
    module: &CodeModule,
    fd: &dreamvm_core_code::FunctionDesc,
    fs: usize,
    fe: usize,
    is_whole_mod: bool,
    bcall_targets: &HashSet<u32>,
) -> bool {
    // Compiler-synthesized `module_info/0,1` wrappers end in `erlang:get_module_info/1,2`
    // and are never hot recursive targets; skip generating duplicate `fast_F_k` bodies for them.
    if (fd.arity == 0 || fd.arity == 1) && fe.saturating_sub(fs) <= 6 {
        let mut has_func_info = false;
        let mut only_move_and_ext_only = true;
        for &insn in &module.insns[fs..fe] {
            let op = insn.op_byte();
            if op == Opcode::BFuncInfo as u8 {
                has_func_info = true;
            } else if op != Opcode::BMove as u8 && op != Opcode::BCallExtOnly as u8 {
                only_move_and_ext_only = false;
                break;
            }
        }
        if has_func_info && only_move_and_ext_only {
            return true;
        }
    }
    if is_whole_mod && !bcall_targets.contains(&fd.entry_pc) {
        let is_exported = module.find_export(fd.fun_atom, fd.arity) == Some(fd.entry_pc);
        if !is_exported || fe.saturating_sub(fs) > 64 {
            return true;
        }
    }
    false
}

fn const_word_of_op16(
    module: &CodeModule,
    op: Op16,
    frozen_atom_limit: Option<u32>,
) -> Option<RawWord> {
    match op.kind() {
        Op16::KIND_SMALL14 => Some(RawWord::small(op.as_signed_i14())),
        Op16::KIND_LIT14 => module
            .root_literals
            .get(op.payload_u16() as usize)
            .copied()
            .filter(|&w| is_inlinable_lit(w, frozen_atom_limit)),
        _ => None,
    }
}

fn decode_pure_base_return(
    module: &CodeModule,
    ret_pc: usize,
    f_start: usize,
    f_end: usize,
    frozen_atom_limit: Option<u32>,
) -> Option<Option<u64>> {
    if ret_pc < f_start || ret_pc >= f_end {
        return None;
    }
    let i0 = module.insns[ret_pc];
    if i0.op_byte() == Opcode::BReturn as u8 {
        return Some(None);
    }
    if i0.op_byte() == Opcode::BMove as u8 && ret_pc + 1 < f_end {
        let dst = i0.reg_a16();
        if !dst.is_y()
            && dst.index() == 0
            && module.insns[ret_pc + 1].op_byte() == Opcode::BReturn as u8
            && let Some(cw) = const_word_of_op16(module, i0.op_b16(), frozen_atom_limit)
        {
            return Some(Some(cw.0));
        }
    }
    None
}

/// Detects a pure, allocation-free 1-arity base clause (`f([]) -> []`, `f(0) -> 0`,
/// `f(0|1) -> N`, `f(0|1) -> Const`) so intra-unit `BCall` sites can evaluate leaf base
/// hits without pushing/popping a `CallFrame` or saving/restoring callee-save registers.
pub(crate) fn detect_pure_base_clause(
    module: &CodeModule,
    func_idx: usize,
    frozen_atom_limit: Option<u32>,
) -> Option<PureBaseClause> {
    let fd = module.functions.get(func_idx)?;
    if fd.arity != 1 {
        return None;
    }
    let (f_start, f_end) = module.function_pc_range(func_idx)?;
    let ep = fd.entry_pc as usize;
    if ep < f_start || ep >= f_end {
        return None;
    }
    let first = module.insns[ep];
    let op = first.op_byte();
    let is_x0 =
        |o: Op16| o.kind() == Op16::KIND_X && ((o.payload_u16() as usize) & (MAX_X_REGS - 1)) == 0;

    if op == Opcode::BIsType as u8 {
        let kind = TypeTestKind::from_u8(first.flags_u8())?;
        if !is_x0(first.op_a16()) {
            return None;
        }
        if kind == TypeTestKind::Nil {
            let ret_const =
                decode_pure_base_return(module, ep + 1, f_start, f_end, frozen_atom_limit)?;
            return Some(PureBaseClause {
                guard: PureBaseGuard::ExactImm { expected: NIL_RAW },
                ret_const,
            });
        }
        if kind == TypeTestKind::NonemptyList {
            let fail_pc = first.imm_u32() as usize;
            if fail_pc >= f_start && fail_pc < f_end {
                let f_insn = module.insns[fail_pc];
                if f_insn.op_byte() == Opcode::BIsType as u8
                    && TypeTestKind::from_u8(f_insn.flags_u8()) == Some(TypeTestKind::Nil)
                    && is_x0(f_insn.op_a16())
                {
                    let ret_const = decode_pure_base_return(
                        module,
                        fail_pc + 1,
                        f_start,
                        f_end,
                        frozen_atom_limit,
                    )?;
                    return Some(PureBaseClause {
                        guard: PureBaseGuard::ExactImm { expected: NIL_RAW },
                        ret_const,
                    });
                }
            }
        }
        return None;
    }

    if op == Opcode::BIsEqExact as u8 {
        let a = first.op_a16();
        let b = first.op_b16();
        let imm_w = if is_x0(a) {
            const_word_of_op16(module, b, frozen_atom_limit)?
        } else if is_x0(b) {
            const_word_of_op16(module, a, frozen_atom_limit)?
        } else {
            return None;
        };
        if !is_inlinable_lit(imm_w, frozen_atom_limit) {
            return None;
        }
        let ret_const = decode_pure_base_return(module, ep + 1, f_start, f_end, frozen_atom_limit)?;
        return Some(PureBaseClause {
            guard: PureBaseGuard::ExactImm { expected: imm_w.0 },
            ret_const,
        });
    }

    if op == Opcode::BSelectVal as u8
        && is_x0(first.op_a16())
        && let Some(JumpTableDesc::SortedWord { keys, targets, .. }) =
            module.jump_tables.get(first.imm_u32() as usize)
        && keys.len() == 2
        && targets.len() == 2
        && targets[0] == targets[1]
        && is_inlinable_lit(keys[0], frozen_atom_limit)
        && is_inlinable_lit(keys[1], frozen_atom_limit)
    {
        let diff = keys[0].0 ^ keys[1].0;
        if diff.is_power_of_two() {
            let ret_const = decode_pure_base_return(
                module,
                targets[0] as usize,
                f_start,
                f_end,
                frozen_atom_limit,
            )?;
            let mask = !diff;
            return Some(PureBaseClause {
                guard: PureBaseGuard::MaskPairImm {
                    mask,
                    expected: keys[0].0 & mask,
                },
                ret_const,
            });
        }
    }

    None
}

#[cfg_attr(not(feature = "aot-emit"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClosedBinOp {
    Add,
    Sub,
    Mul,
    Band,
    Bor,
    Bxor,
}

/// Pure, allocation-free, `<= 8`-instruction leaf callee body eligible for cross-module
/// SSA inlining at `BCallExt` / `BCallExtOnly` sites in `--codegen aot-closed`.
#[cfg_attr(not(feature = "aot-emit"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClosedPureLeaf {
    /// Returns either `X[arg_idx]` (`Ok(arg_idx)`) or an immediate constant `RawWord` (`Err(raw)`).
    ConstOrArg(Result<u8, u64>),
    /// Guards `X[arg_idx]` as a tuple (with `arity >= min_arity`, optional exact arity, and
    /// optional element-1 tag atom) and returns `element(elem_idx_0 + 1, X[arg_idx])`.
    TupleElem {
        arg_idx: u8,
        min_arity: u16,
        exact_arity: Option<u16>,
        tag_atom: Option<u32>,
        elem_idx_0: u16,
    },
    /// Projects `maps:get(key_atom, X[arg_idx])` (`:=` exact frozen atom key) into `X0`.
    MapGetAtom { arg_idx: u8, key_atom: u32 },
    /// Evaluates a guarded `TAG_SMALL` binary operation (`X[idx]` or `TAG_SMALL` raw literal).
    SmallBinOp {
        op: ClosedBinOp,
        lhs: Result<u8, i64>,
        rhs: Result<u8, i64>,
    },
}

/// Closed-world callee metadata resolved across a whole-program `.beam` set.
#[cfg_attr(not(feature = "aot-emit"), allow(dead_code))]
#[derive(Clone, Debug)]
pub(crate) struct ClosedCalleeSpec {
    pub symbol_name: String,
    pub base_clause: Option<PureBaseClause>,
    pub pure_leaf: Option<ClosedPureLeaf>,
}

pub(crate) type ClosedExtCalleeMap =
    HashMap<(u32, u32, u8), (FuncRef, Option<PureBaseClause>, Option<ClosedPureLeaf>)>;

enum FastExtCallee {
    Direct(FuncRef),
    Indirect(Value),
}

/// Recognizes pure, allocation-free, `<= 8`-instruction exported leaf functions for
/// cross-module `aot-closed` inlining. Any runtime guard failure falls back to `rt_call_ext`
/// so OTP stacktraces (`function_clause`, `badarith`, `badmap`, `badkey`) remain bit-exact.
#[cfg_attr(not(feature = "aot-emit"), allow(dead_code))]
pub(crate) fn detect_closed_pure_leaf(
    module: &CodeModule,
    func_idx: usize,
    frozen_atom_limit: Option<u32>,
    frozen_atoms: Option<&dreamvm_core_word::FrozenAtomBase>,
) -> Option<ClosedPureLeaf> {
    if !module.debug_line_sites.is_empty() || module.coverage.is_some() {
        return None;
    }
    let fd = module.functions.get(func_idx)?;
    if fd.arity > 6 {
        return None;
    }
    let (f_start, f_end) = module.function_pc_range(func_idx)?;
    let ep = fd.entry_pc as usize;
    if ep < f_start || ep >= f_end || (f_end - ep) > 8 {
        return None;
    }
    for &pre in &module.insns[f_start..ep] {
        if pre.op_byte() != Opcode::BFuncInfo as u8 {
            return None;
        }
    }

    let x_arg_of_op16 = |o: Op16| -> Option<u8> {
        if o.kind() == Op16::KIND_X {
            let idx = (o.payload_u16() as usize) & (MAX_X_REGS - 1);
            if idx < (fd.arity as usize) {
                return Some(idx as u8);
            }
        }
        None
    };

    let body = &module.insns[ep..f_end];
    // 1. Direct `BReturn` (`id(X, ...) -> X`) or `[Move/Load -> X0, BReturn]`.
    if body.len() == 1 && body[0].op_byte() == Opcode::BReturn as u8 && fd.arity >= 1 {
        return Some(ClosedPureLeaf::ConstOrArg(Ok(0)));
    }
    if body.len() == 2 && body[1].op_byte() == Opcode::BReturn as u8 {
        let i0 = body[0];
        let op0 = i0.op_byte();
        if op0 == Opcode::BMove as u8 {
            let dst = i0.reg_a16();
            if !dst.is_y() && dst.index() == 0 {
                if let Some(arg_idx) = x_arg_of_op16(i0.op_b16()) {
                    return Some(ClosedPureLeaf::ConstOrArg(Ok(arg_idx)));
                }
                if let Some(cw) = const_word_of_op16(module, i0.op_b16(), frozen_atom_limit) {
                    return Some(ClosedPureLeaf::ConstOrArg(Err(cw.0)));
                }
            }
        } else if op0 == Opcode::LoadSmall as u8 && i0.a() == 0 {
            let cw = RawWord::small(i0.imm_i32() as i64);
            return Some(ClosedPureLeaf::ConstOrArg(Err(cw.0)));
        } else if op0 == Opcode::LoadAtom as u8 && i0.a() == 0 {
            let aid = i0.imm_u32();
            let cw = RawWord::atom(aid);
            if is_inlinable_lit(cw, frozen_atom_limit) {
                return Some(ClosedPureLeaf::ConstOrArg(Err(cw.0)));
            }
        } else if op0 == Opcode::LoadLiteral as u8
            && i0.a() == 0
            && let Some(&cw) = module.root_literals.get(i0.imm_u32() as usize)
            && is_inlinable_lit(cw, frozen_atom_limit)
        {
            return Some(ClosedPureLeaf::ConstOrArg(Err(cw.0)));
        }
    }

    // 1b. Tail `maps:get(FrozenAtomKey, MapArg)` (`[BIsType(Map)?, BMove/Move/LoadAtom*, BCallExtOnly(maps:get/2)]`).
    if let Some(fa) = frozen_atoms
        && let Some(tail_pos) = body
            .iter()
            .position(|i| i.op_byte() == Opcode::BCallExtOnly as u8)
        && tail_pos > 0
    {
        let tail_abs_pc = ep + tail_pos;
        let valid_tail_fail = |fpc: u32| -> bool {
            let f = fpc as usize;
            f == f_start || (f > tail_abs_pc && f < f_end)
        };
        let ext_i = body[tail_pos];
        if let Some(ext) = module.ext_calls.get(ext_i.imm_u32() as usize)
            && ext.arity == 2
            && fa.get_str(ext.mod_atom) == Some("maps")
            && fa.get_str(ext.fun_atom) == Some("get")
        {
            #[derive(Clone, Copy)]
            enum SimReg {
                Arg(u8),
                Atom(u32),
            }
            let mut sim_x: [Option<SimReg>; 6] = [None; 6];
            for (idx, slot) in sim_x.iter_mut().enumerate().take(fd.arity as usize) {
                *slot = Some(SimReg::Arg(idx as u8));
            }
            let mut guarded_map_arg: Option<u8> = None;
            let mut ok_seq = true;
            for &step in &body[..tail_pos] {
                let sop = step.op_byte();
                if sop == Opcode::BNop as u8 {
                    continue;
                }
                if sop == Opcode::BIsType as u8
                    && TypeTestKind::from_u8(step.flags_u8()) == Some(TypeTestKind::Map)
                    && valid_tail_fail(step.imm_u32())
                    && step.op_a16().kind() == Op16::KIND_X
                {
                    let rx = (step.op_a16().payload_u16() as usize) & (MAX_X_REGS - 1);
                    if let Some(Some(SimReg::Arg(a))) = sim_x.get(rx) {
                        if guarded_map_arg.is_some_and(|prev| prev != *a) {
                            ok_seq = false;
                            break;
                        }
                        guarded_map_arg = Some(*a);
                    } else {
                        ok_seq = false;
                        break;
                    }
                } else if sop == Opcode::BMove as u8 {
                    let dst = step.reg_a16();
                    let src = step.op_b16();
                    if dst.is_y() || dst.index() >= 6 {
                        ok_seq = false;
                        break;
                    }
                    let val = if src.kind() == Op16::KIND_X {
                        let sx = (src.payload_u16() as usize) & (MAX_X_REGS - 1);
                        sim_x.get(sx).copied().flatten()
                    } else {
                        const_word_of_op16(module, src, frozen_atom_limit)
                            .and_then(RawWord::as_atom)
                            .map(SimReg::Atom)
                    };
                    if let Some(v) = val {
                        sim_x[dst.index()] = Some(v);
                    } else {
                        ok_seq = false;
                        break;
                    }
                } else if sop == Opcode::Move as u8 && step.a() < 6 && step.b() < 6 {
                    if let Some(v) = sim_x[step.b()] {
                        sim_x[step.a()] = Some(v);
                    } else {
                        ok_seq = false;
                        break;
                    }
                } else if sop == Opcode::LoadAtom as u8 && step.a() < 6 {
                    let aid = step.imm_u32();
                    if is_inlinable_lit(RawWord::atom(aid), frozen_atom_limit) {
                        sim_x[step.a()] = Some(SimReg::Atom(aid));
                    } else {
                        ok_seq = false;
                        break;
                    }
                } else {
                    ok_seq = false;
                    break;
                }
            }
            if ok_seq
                && let (Some(SimReg::Atom(key_atom)), Some(SimReg::Arg(arg_idx))) =
                    (sim_x[0], sim_x[1])
                && guarded_map_arg.is_none_or(|g| g == arg_idx)
            {
                return Some(ClosedPureLeaf::MapGetAtom { arg_idx, key_atom });
            }
        }
    }

    // Find the first `BReturn` on the fallthrough path (any failure target in `ep..ret_pos`
    // must jump strictly past `ret_pos` to the function's failure/clause-error tail).
    let ret_pos = body
        .iter()
        .position(|i| i.op_byte() == Opcode::BReturn as u8)?;
    if ret_pos == 0 {
        return None;
    }
    let ret_abs_pc = ep + ret_pos;
    let valid_fail = |fpc: u32| -> bool {
        let f = fpc as usize;
        f == f_start || (f > ret_abs_pc && f < f_end)
    };

    // 2. Guarded tuple element projection (`[BIsType(Tuple)?, BTestArity? / BIsTaggedTuple?, BGetTupleElem -> X0, BReturn]`).
    {
        let mut cur = 0usize;
        let mut guarded_arg: Option<u8> = None;
        let mut min_arity: u16 = 0;
        let mut exact_arity: Option<u16> = None;
        let mut tag_atom: Option<u32> = None;
        let mut ok_tuple_prefix = true;
        while cur + 1 < ret_pos {
            let insn = body[cur];
            let op = insn.op_byte();
            if op == Opcode::BNop as u8 {
                cur += 1;
                continue;
            }
            if op == Opcode::BIsType as u8
                && TypeTestKind::from_u8(insn.flags_u8()) == Some(TypeTestKind::Tuple)
                && valid_fail(insn.imm_u32())
                && let Some(a) = x_arg_of_op16(insn.op_a16())
                && guarded_arg.is_none_or(|g| g == a)
            {
                guarded_arg = Some(a);
                cur += 1;
            } else if op == Opcode::BTestArity as u8
                && valid_fail(insn.target_pc24())
                && let Some(a) = x_arg_of_op16(insn.op_a16())
                && guarded_arg.is_none_or(|g| g == a)
            {
                let ar = insn.b16();
                guarded_arg = Some(a);
                min_arity = min_arity.max(ar);
                if exact_arity.is_some_and(|prev| prev != ar) {
                    ok_tuple_prefix = false;
                    break;
                }
                exact_arity = Some(ar);
                cur += 1;
            } else if op == Opcode::BIsTaggedTuple as u8
                && let Some(tt) = module.tagged_tuples.get(insn.imm_u32() as usize)
                && let Ok(ar) = u16::try_from(tt.arity)
                && valid_fail(tt.fail_pc)
                && is_inlinable_lit(RawWord::atom(tt.tag_atom), frozen_atom_limit)
                && let Some(a) = x_arg_of_op16(insn.op_a16())
                && guarded_arg.is_none_or(|g| g == a)
            {
                guarded_arg = Some(a);
                min_arity = min_arity.max(ar);
                if exact_arity.is_some_and(|prev| prev != ar)
                    || tag_atom.is_some_and(|prev| prev != tt.tag_atom)
                {
                    ok_tuple_prefix = false;
                    break;
                }
                exact_arity = Some(ar);
                tag_atom = Some(tt.tag_atom);
                cur += 1;
            } else {
                ok_tuple_prefix = false;
                break;
            }
        }
        if ok_tuple_prefix && cur + 1 == ret_pos {
            let get_i = body[cur];
            if get_i.op_byte() == Opcode::BGetTupleElem as u8 && get_i.flags_u8() == 0 {
                let dst = get_i.reg_a16();
                let elem_idx_0 = get_i.c16();
                if !dst.is_y()
                    && dst.index() == 0
                    && let Some(src_arg) = x_arg_of_op16(get_i.op_b16())
                    && guarded_arg.is_some_and(|g| g == src_arg)
                    && min_arity > elem_idx_0
                {
                    return Some(ClosedPureLeaf::TupleElem {
                        arg_idx: src_arg,
                        min_arity,
                        exact_arity,
                        tag_atom,
                        elem_idx_0,
                    });
                }
            }
        }
    }

    // 3. Guarded 1-key frozen-atom map projection (`[BIsType(Map)?, MapGetAtomIc | BGetMapElements(1) -> X0, BReturn]`).
    {
        let mut cur = 0usize;
        let mut map_arg_guard: Option<u8> = None;
        while cur + 1 < ret_pos {
            let g = body[cur];
            if g.op_byte() == Opcode::BNop as u8 {
                cur += 1;
            } else if g.op_byte() == Opcode::BIsType as u8
                && TypeTestKind::from_u8(g.flags_u8()) == Some(TypeTestKind::Map)
                && valid_fail(g.imm_u32())
                && let Some(a) = x_arg_of_op16(g.op_a16())
                && map_arg_guard.is_none_or(|prev| prev == a)
            {
                map_arg_guard = Some(a);
                cur += 1;
            } else {
                break;
            }
        }
        if cur + 1 == ret_pos {
            let mi = body[cur];
            if mi.op_byte() == Opcode::MapGetAtomIc as u8
                && mi.a() == 0
                && mi.b() < (fd.arity as usize)
                && map_arg_guard.is_none_or(|g| g == mi.b() as u8)
                && is_inlinable_lit(RawWord::atom(mi.imm_u32()), frozen_atom_limit)
            {
                return Some(ClosedPureLeaf::MapGetAtom {
                    arg_idx: mi.b() as u8,
                    key_atom: mi.imm_u32(),
                });
            }
            if mi.op_byte() == Opcode::BGetMapElements as u8
                && let Some(desc) = module.map_ops.get(mi.imm_u32() as usize)
                && (desc.fail_pc == NO_FAIL_PC || valid_fail(desc.fail_pc))
                && desc.entries.len() == 1
                && let Some(a) = x_arg_of_op16(mi.op_a16())
                && map_arg_guard.is_none_or(|g| g == a)
            {
                let (k_op, dst_u16, _) = desc.entries[0];
                let dst = Reg16(dst_u16);
                if !dst.is_y()
                    && dst.index() == 0
                    && let Some(kw) = const_word_of_op16(module, k_op, frozen_atom_limit)
                    && let Some(aid) = kw.as_atom()
                {
                    return Some(ClosedPureLeaf::MapGetAtom {
                        arg_idx: a,
                        key_atom: aid,
                    });
                }
            }
            if mi.op_byte() == Opcode::BBifCall as u8
                && let Some(fa) = frozen_atoms
                && let Some(site) = module.bif_sites.get(mi.imm_u32() as usize)
                && site.arity == 2
                && (site.fail_pc == NO_FAIL_PC || valid_fail(site.fail_pc))
                && site.mod_atom == dreamvm_core_word::ATOM_ERLANG
                && fa.get_str(site.fun_atom) == Some("map_get")
                && !site.dst.is_y()
                && site.dst.index() == 0
                && let Some(kw) = const_word_of_op16(module, site.args[0], frozen_atom_limit)
                && let Some(key_atom) = kw.as_atom()
                && let Some(arg_idx) = x_arg_of_op16(site.args[1])
                && map_arg_guard.is_none_or(|g| g == arg_idx)
            {
                return Some(ClosedPureLeaf::MapGetAtom { arg_idx, key_atom });
            }
        }
    }

    // 4. Pure `TAG_SMALL` arithmetic (`[BIsType(Integer)*, BAdd|BSub|BMul|BBand|BBor|BBxor -> X0, BReturn]`).
    {
        let mut cur = 0usize;
        let mut ok_int_guards = true;
        let mut guarded_int_mask: u8 = 0;
        while cur + 1 < ret_pos {
            let g = body[cur];
            if g.op_byte() == Opcode::BNop as u8 {
                cur += 1;
            } else if g.op_byte() == Opcode::BIsType as u8
                && TypeTestKind::from_u8(g.flags_u8()) == Some(TypeTestKind::Integer)
                && valid_fail(g.imm_u32())
                && let Some(a) = x_arg_of_op16(g.op_a16())
                && a < 8
            {
                guarded_int_mask |= 1u8 << a;
                cur += 1;
            } else {
                ok_int_guards = false;
                break;
            }
        }
        if ok_int_guards && cur + 1 == ret_pos {
            let bi = body[cur];
            let bin_op = match bi.op_byte() {
                x if x == Opcode::BAdd as u8 => Some(ClosedBinOp::Add),
                x if x == Opcode::BSub as u8 => Some(ClosedBinOp::Sub),
                x if x == Opcode::BMul as u8 => Some(ClosedBinOp::Mul),
                x if x == Opcode::BBand as u8 => Some(ClosedBinOp::Band),
                x if x == Opcode::BBor as u8 => Some(ClosedBinOp::Bor),
                x if x == Opcode::BBxor as u8 => Some(ClosedBinOp::Bxor),
                _ => None,
            };
            let dst = bi.reg_a16();
            let parse_op = |o: Op16| -> Option<Result<u8, i64>> {
                if let Some(a) = x_arg_of_op16(o) {
                    return Some(Ok(a));
                }
                let cw = const_word_of_op16(module, o, frozen_atom_limit)?;
                cw.as_small().map(|_| Err(cw.0 as i64))
            };
            // `beam_loader` emits `pack_rrr` `BAdd..BBxor` exclusively when `fail_pc == NO_FAIL_PC`.
            if let Some(op) = bin_op
                && !dst.is_y()
                && dst.index() == 0
                && let Some(lhs) = parse_op(bi.op_b16())
                && let Some(rhs) = parse_op(bi.op_c16())
            {
                let mut used_arg_mask: u8 = 0;
                if let Ok(a) = lhs {
                    used_arg_mask |= 1u8 << a;
                }
                if let Ok(a) = rhs {
                    used_arg_mask |= 1u8 << a;
                }
                if (guarded_int_mask & !used_arg_mask) == 0 {
                    return Some(ClosedPureLeaf::SmallBinOp { op, lhs, rhs });
                }
            }
        }
    }

    None
}

fn scan_unit_reg_needs(
    module: &CodeModule,
    range_start: usize,
    range_end: usize,
    float_atom_id: Option<u32>,
) -> (usize, bool) {
    let mut pinned_x = (module.x_regs_needed as usize).clamp(1, INLINE_X_REGS);
    let mut uses_floats = false;
    for &insn in &module.insns[range_start..range_end] {
        let op = insn.op_byte();
        if op == Opcode::BTry as u8
            || op == Opcode::BTryCase as u8
            || op == Opcode::BCatch as u8
            || op == Opcode::BCatchEnd as u8
            || op == Opcode::BBuildStacktrace as u8
        {
            pinned_x = pinned_x.max(4);
        } else if op == Opcode::BFload as u8
            || op == Opcode::BFconv as u8
            || op == Opcode::BFstore as u8
            || op == Opcode::BFadd as u8
            || op == Opcode::BFsub as u8
            || op == Opcode::BFmul as u8
            || op == Opcode::BFdiv as u8
            || op == Opcode::BFnegate as u8
        {
            uses_floats = true;
        } else if op == Opcode::BBifCall as u8
            && let Some(site) = module.bif_sites.get(insn.imm_u32() as usize)
            && site.mod_atom == ATOM_ERLANG
            && site.arity == 1
            && float_atom_id == Some(site.fun_atom)
        {
            uses_floats = true;
        }
    }
    (pinned_x.min(INLINE_X_REGS), uses_floats)
}

/// Computes a bitmask (`bits 0..stack_need`) of Y-slots that are unconditionally written by
/// immediately following `BMove` instructions in the same basic block before being read or
/// reaching any GC/branch/callout, allowing `BAllocate` to skip dead `NIL_RAW` stores.
fn y_init_mask_after_allocate(
    module: &CodeModule,
    is_leader: &[bool],
    range_start: usize,
    range_end: usize,
    next_pc: usize,
    stack_need: usize,
) -> u8 {
    let mut mask = 0u8;
    let limit = stack_need.min(8);
    let mut q = next_pc;
    while q < range_end {
        let rel = q - range_start;
        if rel < is_leader.len() && is_leader[rel] {
            break;
        }
        let insn = module.insns[q];
        if insn.op_byte() != Opcode::BMove as u8 {
            break;
        }
        let src = insn.op_b16();
        if src.kind() == Op16::KIND_Y {
            let sy = src.payload_u16() as usize;
            if sy < stack_need && (sy >= 8 || (mask & (1u8 << sy)) == 0) {
                break;
            }
        }
        let dst = insn.reg_a16();
        if dst.is_y() {
            let dy = dst.index();
            if dy < limit {
                mask |= 1u8 << dy;
            }
        }
        q += 1;
    }
    mask
}

#[derive(Clone, Copy, Debug)]
enum LitFlatMapKeySource {
    TupleRoot(usize),
    FlatMapRoot(usize),
}

#[derive(Clone, Debug)]
struct LitFlatMapShape {
    source: LitFlatMapKeySource,
    keys: Vec<RawWord>,
}

#[derive(Clone, Copy)]
struct HoistedFlatMap {
    shape_obj_ptr: Value,
    shape_idx: usize,
}

#[derive(Clone, Debug)]
struct Tier2LoopPlan {
    func_start: usize,
    entry_pc: usize,
    func_end: usize,
    float_mask: u8,
    temp_float_mask: u8,
    small_mask: u8,
    param_min_guards: [Option<i64>; 6],
    param_max_guards: [Option<i64>; 6],
    range_bounded_pcs: HashMap<usize, i64>,
    elide_inner_test_heap: bool,
    max_test_heap: u32,
}

#[derive(Clone, Copy, Debug)]
enum EntryParamGuard {
    SmallI61 { min: Option<i64>, max: Option<i64> },
    FiniteFloat,
    EmptyTuple,
    TupleArity { min: u16, exact: bool },
    FlatMap,
    Cons,
    Binary,
}

#[derive(Clone, Debug)]
struct Tier2EntryTypePlan {
    func_start: usize,
    entry_pc: usize,
    func_end: usize,
    #[cfg_attr(not(test), allow(dead_code))]
    spec_verified: bool,
    param_guards: [Option<(EntryParamGuard, KnownRegType)>; 6],
}

#[derive(Clone)]
struct ActiveTier2Loop {
    plan: Tier2LoopPlan,
    hdr_blk: Block,
    materialized_mask: u8,
}

fn extract_atom_tuple_keys(
    lit_slice: &[RawWord],
    tuple_word: RawWord,
    frozen_atom_limit: Option<u32>,
) -> Option<Vec<RawWord>> {
    if tuple_word.ptr_space() != SPACE_LITERAL || tuple_word.tag() != TAG_TUPLE {
        return None;
    }
    let idx = tuple_word.ptr_index();
    let hdr = *lit_slice.get(idx)?;
    if (hdr.0 & HDR_SUBTAG_MASK) != dreamvm_core_word::HDR_TUPLE {
        return None;
    }
    let arity = RawWord::header_payload(hdr.0);
    if arity == 0 || arity > 32 {
        return None;
    }
    let elems = lit_slice.get(idx + 1..idx + 1 + arity)?;
    let mut keys = Vec::with_capacity(arity);
    for &kw in elems {
        if !kw.is_atom() || !is_inlinable_lit(kw, frozen_atom_limit) {
            return None;
        }
        keys.push(kw);
    }
    Some(keys)
}

fn discover_lit_flatmap_shapes(
    module: &CodeModule,
    lit_slice: &[RawWord],
    frozen_atom_limit: Option<u32>,
) -> Vec<LitFlatMapShape> {
    let mut shapes: Vec<LitFlatMapShape> = Vec::new();
    for (root_idx, &rw) in module.root_literals.iter().enumerate() {
        if rw.ptr_space() != SPACE_LITERAL {
            continue;
        }
        if rw.tag() == TAG_TUPLE {
            if let Some(keys) = extract_atom_tuple_keys(lit_slice, rw, frozen_atom_limit)
                && !shapes.iter().any(|s| s.keys == keys)
            {
                shapes.push(LitFlatMapShape {
                    source: LitFlatMapKeySource::TupleRoot(root_idx),
                    keys,
                });
            }
        } else if rw.tag() == TAG_BOXED {
            let idx = rw.ptr_index();
            if let Some(&hdr) = lit_slice.get(idx)
                && (hdr.0 & HDR_SUBTAG_MASK) == HDR_FLATMAP
                && let Some(&kt_w) = lit_slice.get(idx + 1)
                && let Some(keys) = extract_atom_tuple_keys(lit_slice, kt_w, frozen_atom_limit)
                && !shapes.iter().any(|s| s.keys == keys)
            {
                shapes.push(LitFlatMapShape {
                    source: LitFlatMapKeySource::FlatMapRoot(root_idx),
                    keys,
                });
            }
        }
    }
    shapes
}

fn discover_block_lit_shapes(
    module: &CodeModule,
    range_start: usize,
    range_end: usize,
    is_leader: &[bool],
    shapes: &[LitFlatMapShape],
    frozen_atom_limit: Option<u32>,
    atoms: Option<&AtomTable>,
) -> HashMap<(usize, usize), usize> {
    let mut out = HashMap::new();
    if shapes.is_empty() || range_start >= range_end {
        return out;
    }
    let mut b_start = range_start;
    while b_start < range_end {
        let mut b_end = b_start + 1;
        while b_end < range_end && !is_leader[b_end - range_start] {
            b_end += 1;
        }
        let mut written_x = [false; TRACKED_X_REGS];
        let mut needed_keys: [Vec<RawWord>; TRACKED_X_REGS] = core::array::from_fn(|_| Vec::new());

        for pc in b_start..b_end {
            let insn = module.insns[pc];
            let op = insn.op_byte();
            if op == Opcode::MapGetAtomIc as u8 {
                let mreg = insn.b();
                let kw = RawWord::atom(insn.imm_u32());
                if mreg < TRACKED_X_REGS
                    && !written_x[mreg]
                    && is_inlinable_lit(kw, frozen_atom_limit)
                    && !needed_keys[mreg].contains(&kw)
                {
                    needed_keys[mreg].push(kw);
                }
                if insn.a() < TRACKED_X_REGS {
                    written_x[insn.a()] = true;
                }
            } else if op == Opcode::BGetMapElements as u8 || op == Opcode::BHasMapFields as u8 {
                let mop = insn.op_a16();
                if mop.kind() == Op16::KIND_X {
                    let mreg = (mop.payload_u16() as usize) & (MAX_X_REGS - 1);
                    if mreg < TRACKED_X_REGS
                        && !written_x[mreg]
                        && let Some(desc) = module.map_ops.get(insn.imm_u32() as usize)
                    {
                        for &(k_op, _, _) in &*desc.entries {
                            if k_op.kind() == Op16::KIND_LIT14
                                && let Some(&kw) =
                                    module.root_literals.get(k_op.payload_u16() as usize)
                                && kw.is_atom()
                                && is_inlinable_lit(kw, frozen_atom_limit)
                                && !needed_keys[mreg].contains(&kw)
                            {
                                needed_keys[mreg].push(kw);
                            }
                        }
                    }
                }
                if op == Opcode::BGetMapElements as u8
                    && let Some(desc) = module.map_ops.get(insn.imm_u32() as usize)
                {
                    for &(_, dst_u16, _) in &*desc.entries {
                        let dreg = Reg16(dst_u16);
                        if !dreg.is_y() && dreg.index() < TRACKED_X_REGS {
                            written_x[dreg.index()] = true;
                        }
                    }
                }
            } else if op == Opcode::BCall as u8
                || op == Opcode::BCallExt as u8
                || op == Opcode::BCallFun as u8
            {
                written_x.fill(true);
            } else {
                let mark_reg = |r: Reg16, wx: &mut [bool; TRACKED_X_REGS]| {
                    if !r.is_y() && r.index() < TRACKED_X_REGS {
                        wx[r.index()] = true;
                    }
                };
                if op == Opcode::BMove as u8
                    || op == Opcode::BAdd as u8
                    || op == Opcode::BSub as u8
                    || op == Opcode::BMul as u8
                    || op == Opcode::BPutTuple2 as u8
                    || op == Opcode::BPutTuple as u8
                    || op == Opcode::BPutList as u8
                    || op == Opcode::BGetTupleElem as u8
                    || op == Opcode::BFstore as u8
                {
                    mark_reg(insn.reg_a16(), &mut written_x);
                } else if op == Opcode::Move as u8
                    || op == Opcode::LoadSmall as u8
                    || op == Opcode::LoadAtom as u8
                    || op == Opcode::LoadLiteral as u8
                {
                    if insn.a() < TRACKED_X_REGS {
                        written_x[insn.a()] = true;
                    }
                } else if op == Opcode::BBifCall as u8
                    && let Some(site) = module.bif_sites.get(insn.imm_u32() as usize)
                {
                    mark_reg(site.dst, &mut written_x);
                }
            }
        }

        let b_rel = b_start - range_start;
        let encl_fd = module.function_containing_pc(b_start as u32);
        // Avoid forcing `LazyTypeTable` (`flate2` Erlang `Dbgi` AST decompression) when
        // `eager_struct_shapes()` is empty: `.erl` modules and struct-free Elixir modules
        // cannot produce a valid `struct_shape_idx` match anyway.
        let fn_ctx = if !module.type_table.eager_struct_shapes().is_empty()
            || module.type_table.is_ready()
        {
            let tbl = match atoms {
                Some(at) => module.type_table.get_with_atoms(at),
                None => &*module.type_table,
            };
            encl_fd
                .and_then(|fd| tbl.find_function(fd.fun_atom, fd.arity))
                .map(|fs| (tbl, tbl.params_of(fs)))
        } else {
            None
        };
        for (mreg, req_keys) in needed_keys.iter().enumerate() {
            if req_keys.is_empty() {
                continue;
            }
            let matching: Vec<usize> = shapes
                .iter()
                .enumerate()
                .filter(|(_, s)| req_keys.iter().all(|k| s.keys.contains(k)))
                .map(|(i, _)| i)
                .collect();
            let struct_hint_si = encl_fd.and_then(|fd| {
                let (tbl, params) = fn_ctx?;
                let p = params.get(mreg)?;
                if p.struct_shape_idx == NO_STRUCT_SHAPE {
                    return None;
                }
                let ep = fd.entry_pc as usize;
                if b_start < ep || (ep..b_start).any(|q| writes_x_reg(module, module.insns[q], mreg))
                {
                    return None;
                }
                let sh = tbl.struct_shapes.get(p.struct_shape_idx as usize)?;
                matching.iter().copied().find(|&si| {
                    matches!(shapes[si].source, LitFlatMapKeySource::TupleRoot(r) if r == sh.root_lit_idx as usize)
                        || (shapes[si].keys.len() == sh.sorted_key_atoms.len()
                            && shapes[si]
                                .keys
                                .iter()
                                .zip(sh.sorted_key_atoms.iter())
                                .all(|(&kw, &ka)| kw == RawWord::atom(ka)))
                })
            });
            let chosen = if let Some(si) = struct_hint_si {
                Some(si)
            } else if matching.len() == 1 {
                Some(matching[0])
            } else {
                let exact: Vec<usize> = matching
                    .into_iter()
                    .filter(|&i| shapes[i].keys.len() == req_keys.len())
                    .collect();
                (exact.len() == 1).then(|| exact[0])
            };
            if let Some(si) = chosen {
                out.insert((b_rel, mreg), si);
            }
        }
        b_start = b_end;
    }
    out
}

/// Checks whether `pc` is `BBifCall(erlang:float/1)` writing an X-register `dst_x` immediately
/// followed in the same basic block by `BFload(dst_fr, X[dst_x])`, with `X[dst_x]` unconditionally
/// overwritten before being read again in the block (e.g. `float(I) * Scale` in numeric loops).
fn detect_fused_erlang_float_bif(
    module: &CodeModule,
    has_branch_target: &[bool],
    range_start: usize,
    range_end: usize,
    pc: usize,
    float_atom_id: Option<u32>,
) -> Option<(Op16, usize)> {
    let float_aid = float_atom_id?;
    if pc + 1 >= range_end {
        return None;
    }
    let next_rel = pc + 1 - range_start;
    if next_rel < has_branch_target.len() && has_branch_target[next_rel] {
        return None;
    }
    let insn = module.insns[pc];
    if insn.op_byte() != Opcode::BBifCall as u8 {
        return None;
    }
    let site = module.bif_sites.get(insn.imm_u32() as usize)?;
    if site.mod_atom != ATOM_ERLANG
        || site.fun_atom != float_aid
        || site.arity != 1
        || site.fail_pc != NO_FAIL_PC
        || site.dst.is_y()
    {
        return None;
    }
    let dst_x = site.dst.index();
    let next_insn = module.insns[pc + 1];
    if next_insn.op_byte() != Opcode::BFload as u8 {
        return None;
    }
    let fl_src = next_insn.op_b16();
    if fl_src.kind() != Op16::KIND_X
        || ((fl_src.payload_u16() as usize) & (MAX_X_REGS - 1)) != dst_x
    {
        return None;
    }
    let dst_fr = (next_insn.a16() as usize) & (NUM_F_REGS - 1);

    // Verify `X[dst_x]` is unconditionally overwritten before any read or incoming branch target!
    let mut q = pc + 2;
    while q < range_end {
        let q_rel = q - range_start;
        if q_rel < has_branch_target.len() && has_branch_target[q_rel] {
            return None;
        }
        let qi = module.insns[q];
        let qop = qi.op_byte();
        let reads_x = |op: Op16| {
            op.kind() == Op16::KIND_X && ((op.payload_u16() as usize) & (MAX_X_REGS - 1)) == dst_x
        };
        match qop {
            x if x == Opcode::BMove as u8 => {
                if reads_x(qi.op_b16()) {
                    return None;
                }
                let d = qi.reg_a16();
                if !d.is_y() && d.index() == dst_x {
                    return Some((site.args[0], dst_fr));
                }
            }
            x if x == Opcode::Move as u8 => {
                if qi.b() == dst_x {
                    return None;
                }
                if qi.a() == dst_x {
                    return Some((site.args[0], dst_fr));
                }
            }
            x if x == Opcode::BFload as u8 || x == Opcode::BFconv as u8 => {
                if reads_x(qi.op_b16()) {
                    return None;
                }
            }
            x if x == Opcode::BFstore as u8 => {
                let d = qi.reg_a16();
                if !d.is_y() && d.index() == dst_x {
                    return Some((site.args[0], dst_fr));
                }
            }
            x if x == Opcode::BFadd as u8
                || x == Opcode::BFsub as u8
                || x == Opcode::BFmul as u8
                || x == Opcode::BFdiv as u8 =>
            {
                if qi.imm_u32() != NO_FAIL_PC {
                    return None;
                }
            }
            x if x == Opcode::BFnegate as u8 || x == Opcode::BTestHeap as u8 => {}
            _ => return None,
        }
        q += 1;
    }
    None
}

#[inline]
fn move_x_to_x(insn: Insn) -> Option<(usize, usize)> {
    let op = insn.op_byte();
    if op == Opcode::Move as u8 {
        Some((insn.a(), insn.b()))
    } else if op == Opcode::BMove as u8
        && !insn.reg_a16().is_y()
        && insn.op_b16().kind() == Op16::KIND_X
    {
        Some((
            insn.reg_a16().index(),
            (insn.op_b16().payload_u16() as usize) & (MAX_X_REGS - 1),
        ))
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn discover_tier2_self_loop(
    module: &CodeModule,
    fd: &dreamvm_core_code::FunctionDesc,
    fs: usize,
    fe: usize,
    pinned_x_count: usize,
    float_atom_id: Option<u32>,
    is_leader: &[bool],
    range_start: usize,
    range_end: usize,
    atoms: Option<&AtomTable>,
    lit_words: &[RawWord],
) -> Option<Tier2LoopPlan> {
    let arity = fd.arity as usize;
    let ep = fd.entry_pc as usize;
    if arity == 0 || arity > pinned_x_count || arity > 6 || ep < fs || ep >= fe || (fe - ep) > 64 {
        return None;
    }
    // `fs..ep` may only contain `BFuncInfo` (standard OTP function header).
    for &pre_i in &module.insns[fs..ep] {
        if pre_i.op_byte() != Opcode::BFuncInfo as u8 {
            return None;
        }
    }

    let mut has_self_backedge = false;
    let mut fused_float_bif_pcs = HashSet::new();
    let mut fused_bfload_pcs = HashSet::new();
    let mut has_non_float_alloc = false;
    let mut max_test_heap: u32 = 0;

    let check_target = |src_pc: usize, t_pc: u32| -> bool {
        let t = t_pc as usize;
        t >= fs && t < fe && t != ep && t > src_pc
    };

    for pc in ep..fe {
        if fused_bfload_pcs.contains(&pc) {
            continue;
        }
        let insn = module.insns[pc];
        let op = insn.op_byte();
        match op {
            x if x == Opcode::BCallOnly as u8 => {
                if insn.imm_u32() != fd.entry_pc {
                    return None;
                }
                has_self_backedge = true;
            }
            x if x == Opcode::BReturn as u8
                || x == Opcode::BFuncInfo as u8
                || x == Opcode::BBadmatch as u8
                || x == Opcode::BCaseEnd as u8
                || x == Opcode::BIfEnd as u8
                || x == Opcode::BBadrecord as u8
                || x == Opcode::BMove as u8
                || x == Opcode::Move as u8
                || x == Opcode::LoadSmall as u8
                || x == Opcode::LoadAtom as u8
                || x == Opcode::LoadLiteral as u8
                || x == Opcode::BNop as u8
                || x == Opcode::BCoverageFunc as u8
                || x == Opcode::BExecutableLine as u8
                || x == Opcode::BGetTupleElem as u8
                || x == Opcode::GetTupleElem as u8
                || x == Opcode::BGetHd as u8
                || x == Opcode::BGetTl as u8
                || x == Opcode::BGetList as u8
                || x == Opcode::BAdd as u8
                || x == Opcode::BSub as u8
                || x == Opcode::BMul as u8
                || x == Opcode::BDiv as u8
                || x == Opcode::BRem as u8
                || x == Opcode::BBand as u8
                || x == Opcode::BBor as u8
                || x == Opcode::BBxor as u8
                || x == Opcode::BBsl as u8
                || x == Opcode::BBsr as u8
                || x == Opcode::BNeg as u8
                || x == Opcode::BBnot as u8
                || x == Opcode::BFconv as u8
                || x == Opcode::BFload as u8
                || x == Opcode::BFnegate as u8 => {}
            x if x == Opcode::BFstore as u8 => {}
            x if x == Opcode::BFadd as u8
                || x == Opcode::BFsub as u8
                || x == Opcode::BFmul as u8
                || x == Opcode::BFdiv as u8 =>
            {
                let fpc = insn.imm_u32();
                if fpc != NO_FAIL_PC && (fpc as usize) != fs && !check_target(pc, fpc) {
                    return None;
                }
            }
            x if x == Opcode::BTestHeap as u8 => {
                let hn = insn.imm_u32();
                if hn > 64 {
                    return None;
                }
                max_test_heap = max_test_heap.max(hn);
            }
            x if x == Opcode::BPutList as u8
                || x == Opcode::Cons as u8
                || x == Opcode::Tuple2 as u8
                || x == Opcode::BPutTuple2 as u8
                || x == Opcode::BPutTuple as u8 =>
            {
                has_non_float_alloc = true;
            }
            x if x == Opcode::Jump as u8
                || x == Opcode::JumpIfSmallLt as u8
                || x == Opcode::JumpIfEq as u8
                || x == Opcode::BIsType as u8 =>
            {
                let t = insn.imm_u32();
                if (t as usize) != fs && !check_target(pc, t) {
                    return None;
                }
            }
            x if x == Opcode::BIsLt as u8
                || x == Opcode::BIsGe as u8
                || x == Opcode::BIsEqExact as u8
                || x == Opcode::BIsNeExact as u8
                || x == Opcode::BIsEq as u8
                || x == Opcode::BIsNe as u8
                || x == Opcode::BTestArity as u8 =>
            {
                let t = insn.target_pc24();
                if (t as usize) != fs && !check_target(pc, t) {
                    return None;
                }
            }
            x if x == Opcode::BIsTaggedTuple as u8 => {
                let d = module.tagged_tuples.get(insn.imm_u32() as usize)?;
                if (d.fail_pc as usize) != fs && !check_target(pc, d.fail_pc) {
                    return None;
                }
            }
            x if x == Opcode::BBifCall as u8 => {
                let idx = insn.imm_u32() as usize;
                let site = module.bif_sites.get(idx)?;
                if site.fail_pc != NO_FAIL_PC
                    && (site.fail_pc as usize) != fs
                    && !check_target(pc, site.fail_pc)
                {
                    return None;
                }
                if detect_fused_erlang_float_bif(
                    module,
                    is_leader,
                    range_start,
                    range_end,
                    pc,
                    float_atom_id,
                )
                .is_some()
                {
                    fused_float_bif_pcs.insert(pc);
                    fused_bfload_pcs.insert(pc + 1);
                } else {
                    let ik = module
                        .bif_inline_kinds
                        .get(idx)
                        .copied()
                        .unwrap_or(InlineBifKind::None);
                    if ik == InlineBifKind::None {
                        return None;
                    }
                }
            }
            _ => return None,
        }
    }
    if !has_self_backedge {
        return None;
    }

    let tbl = match atoms {
        Some(at) => module.type_table.get_with_atoms(at),
        None => &*module.type_table,
    };
    let fn_params = tbl
        .find_function(fd.fun_atom, fd.arity)
        .map(|fs_sum| tbl.params_of(fs_sum));
    let mut spec_float_param_mask: u8 = 0;
    if let Some(params) = fn_params {
        for (idx, p) in params.iter().enumerate().take(arity) {
            if p.tags == TypeTagBits::FINITE_FLOAT {
                spec_float_param_mask |= 1u8 << idx;
            }
        }
    }
    let is_float_lit_op = |o: Op16| -> bool {
        o.kind() == Op16::KIND_LIT14
            && module
                .root_literals
                .get(o.payload_u16() as usize)
                .is_some_and(|&w| {
                    KnownRegType::from_literal_word(lit_words, w) == KnownRegType::FiniteFloat
                })
    };
    let is_unboxed_float_binop_src = |o: Op16, fmask: u8| -> bool {
        match o.kind() {
            Op16::KIND_X => {
                let xi = (o.payload_u16() as usize) & (MAX_X_REGS - 1);
                xi < 6 && (fmask & (1u8 << xi)) != 0
            }
            _ => is_float_lit_op(o),
        }
    };

    // Joint fixed-point over loop-carried `float_mask` (`0..arity`) and temporary float slots
    // `temp_float_mask` (`arity..6`):
    // - A temporary `tmp` stays in `temp_float_mask` ONLY if at least one instruction writes it
    //   via `BFstore` or an unboxed float `BAdd`/`BSub`/`BMul`, at least one instruction consumes
    //   it into `float_mask` (directly or via another `temp_float_mask` op / `BFload`), AND every
    //   instruction touching `tmp` in `ep..fe` has all X operands/destinations inside
    //   `float_mask | temp_float_mask` (with `BAdd`/`BSub`/`BMul` operands restricted to
    //   `(float_mask & spec_float_param_mask) | temp_float_mask`).
    let param_all_mask: u8 = (1u8 << arity) - 1;
    let temp_all_mask: u8 = ((1u8 << pinned_x_count.min(6)) - 1) & !param_all_mask;
    let mut cand_param_fmask: u8 = param_all_mask;
    let mut cand_temp_fmask: u8 = temp_all_mask;
    let (float_mask, temp_float_mask): (u8, u8) = loop {
        // 1. Prune `cand_temp_fmask` against current `(cand_param_fmask, cand_temp_fmask)`.
        let mut next_temp: u8 = 0;
        let cur_all_fmask = cand_param_fmask | cand_temp_fmask;
        let cur_spec_src_fmask = (cand_param_fmask & spec_float_param_mask) | cand_temp_fmask;
        if cand_param_fmask != 0 && cand_temp_fmask != 0 {
            for tmp in arity..pinned_x_count.min(6) {
                if (cand_temp_fmask & (1u8 << tmp)) == 0 {
                    continue;
                }
                let mut saw_producer = false;
                let mut saw_consumer = false;
                let mut ok_tmp = true;
                for pc in ep..fe {
                    if fused_float_bif_pcs.contains(&pc) || fused_bfload_pcs.contains(&pc) {
                        let site = &module.bif_sites[module.insns[if fused_bfload_pcs.contains(&pc)
                        {
                            pc - 1
                        } else {
                            pc
                        }]
                        .imm_u32() as usize];
                        if (!site.dst.is_y() && site.dst.index() == tmp)
                            || (site.args[0].kind() == Op16::KIND_X
                                && ((site.args[0].payload_u16() as usize) & (MAX_X_REGS - 1))
                                    == tmp)
                        {
                            ok_tmp = false;
                            break;
                        }
                        continue;
                    }
                    let insn = module.insns[pc];
                    let op = insn.op_byte();
                    if op == Opcode::BFstore as u8 {
                        let d = insn.reg_a16();
                        if !d.is_y() && d.index() == tmp {
                            saw_producer = true;
                            continue;
                        }
                    } else if op == Opcode::BAdd as u8
                        || op == Opcode::BSub as u8
                        || op == Opcode::BMul as u8
                    {
                        let d = insn.reg_a16();
                        let b = insn.op_b16();
                        let c = insn.op_c16();
                        let uses_tmp = (!d.is_y() && d.index() == tmp)
                            || (b.kind() == Op16::KIND_X
                                && ((b.payload_u16() as usize) & (MAX_X_REGS - 1)) == tmp)
                            || (c.kind() == Op16::KIND_X
                                && ((c.payload_u16() as usize) & (MAX_X_REGS - 1)) == tmp);
                        if uses_tmp {
                            let dst_ok = spec_float_param_mask != 0
                                && !d.is_y()
                                && d.index() < 6
                                && (cur_all_fmask & (1u8 << d.index())) != 0
                                && (d.index() >= arity
                                    || (spec_float_param_mask & (1u8 << d.index())) != 0);
                            let b_ok = is_unboxed_float_binop_src(b, cur_spec_src_fmask);
                            let c_ok = is_unboxed_float_binop_src(c, cur_spec_src_fmask);
                            if dst_ok && b_ok && c_ok {
                                if d.index() == tmp {
                                    saw_producer = true;
                                }
                                if (b.kind() == Op16::KIND_X
                                    && ((b.payload_u16() as usize) & (MAX_X_REGS - 1)) == tmp)
                                    || (c.kind() == Op16::KIND_X
                                        && ((c.payload_u16() as usize) & (MAX_X_REGS - 1)) == tmp)
                                {
                                    saw_consumer = true;
                                }
                                continue;
                            }
                            ok_tmp = false;
                            break;
                        }
                    } else if let Some((dst_x, src_x)) = move_x_to_x(insn) {
                        if dst_x == tmp {
                            ok_tmp = false;
                            break;
                        }
                        if src_x == tmp {
                            if dst_x < arity && (cand_param_fmask & (1u8 << dst_x)) != 0 {
                                saw_consumer = true;
                                continue;
                            }
                            ok_tmp = false;
                            break;
                        }
                    } else if op == Opcode::BFload as u8 || op == Opcode::BFconv as u8 {
                        let s = insn.op_b16();
                        if s.kind() == Op16::KIND_X
                            && ((s.payload_u16() as usize) & (MAX_X_REGS - 1)) == tmp
                        {
                            saw_consumer = true;
                            continue;
                        }
                    }
                    if touches_x_reg(module, insn, tmp) {
                        ok_tmp = false;
                        break;
                    }
                }
                if ok_tmp && saw_producer && saw_consumer {
                    next_temp |= 1u8 << tmp;
                }
            }
        }

        // 2. Prune `cand_param_fmask` against `(cand_param_fmask, next_temp)`.
        let mut next_param: u8 = 0;
        let combined_cand = cand_param_fmask | next_temp;
        for k in 0..arity {
            if (cand_param_fmask & (1u8 << k)) == 0 {
                continue;
            }
            let is_spec_flt = (spec_float_param_mask & (1u8 << k)) != 0;
            let mut saw_float_use = false;
            let mut ok_float = true;
            for pc in ep..fe {
                if fused_float_bif_pcs.contains(&pc) || fused_bfload_pcs.contains(&pc) {
                    let site = &module.bif_sites[module.insns[if fused_bfload_pcs.contains(&pc) {
                        pc - 1
                    } else {
                        pc
                    }]
                    .imm_u32() as usize];
                    if !site.dst.is_y() && site.dst.index() == k {
                        ok_float = false;
                        break;
                    }
                    if site.args[0].kind() == Op16::KIND_X
                        && ((site.args[0].payload_u16() as usize) & (MAX_X_REGS - 1)) == k
                    {
                        ok_float = false;
                        break;
                    }
                    continue;
                }
                let insn = module.insns[pc];
                let op = insn.op_byte();
                if op == Opcode::BFstore as u8 {
                    let d = insn.reg_a16();
                    if !d.is_y() && d.index() == k {
                        saw_float_use = true;
                        continue;
                    }
                } else if op == Opcode::BFload as u8 || op == Opcode::BFconv as u8 {
                    let s = insn.op_b16();
                    if s.kind() == Op16::KIND_X
                        && ((s.payload_u16() as usize) & (MAX_X_REGS - 1)) == k
                    {
                        saw_float_use = true;
                        continue;
                    }
                } else if is_spec_flt
                    && (op == Opcode::BAdd as u8
                        || op == Opcode::BSub as u8
                        || op == Opcode::BMul as u8)
                {
                    let d = insn.reg_a16();
                    let b = insn.op_b16();
                    let c = insn.op_c16();
                    let uses_k = (!d.is_y() && d.index() == k)
                        || (b.kind() == Op16::KIND_X
                            && ((b.payload_u16() as usize) & (MAX_X_REGS - 1)) == k)
                        || (c.kind() == Op16::KIND_X
                            && ((c.payload_u16() as usize) & (MAX_X_REGS - 1)) == k);
                    if uses_k {
                        let dst_ok = !d.is_y()
                            && d.index() < 6
                            && (combined_cand & (1u8 << d.index())) != 0
                            && (d.index() >= arity
                                || (spec_float_param_mask & (1u8 << d.index())) != 0);
                        let b_spec_ok = is_unboxed_float_binop_src(
                            b,
                            (cand_param_fmask & spec_float_param_mask) | next_temp,
                        );
                        let c_spec_ok = is_unboxed_float_binop_src(
                            c,
                            (cand_param_fmask & spec_float_param_mask) | next_temp,
                        );
                        if dst_ok && b_spec_ok && c_spec_ok {
                            saw_float_use = true;
                            continue;
                        }
                        ok_float = false;
                        break;
                    }
                } else if op == Opcode::BIsType as u8 {
                    let s = insn.op_a16();
                    if s.kind() == Op16::KIND_X
                        && ((s.payload_u16() as usize) & (MAX_X_REGS - 1)) == k
                    {
                        let Some(tk) = TypeTestKind::from_u8(insn.flags_u8()) else {
                            ok_float = false;
                            break;
                        };
                        if matches!(tk, TypeTestKind::Float | TypeTestKind::Number) {
                            saw_float_use = true;
                        }
                        continue;
                    }
                } else if let Some((dst_x, src_x)) = move_x_to_x(insn) {
                    let reads_k = src_x == k;
                    let writes_k = dst_x == k;
                    if reads_k {
                        if dst_x == 0
                            && pc + 1 < fe
                            && module.insns[pc + 1].op_byte() == Opcode::BReturn as u8
                        {
                            continue;
                        }
                        ok_float = false;
                        break;
                    }
                    if writes_k {
                        if src_x < 6 && (next_temp & (1u8 << src_x)) != 0 {
                            saw_float_use = true;
                            continue;
                        }
                        ok_float = false;
                        break;
                    }
                } else if op == Opcode::BReturn as u8 && k == 0 {
                    continue;
                }
                if touches_x_reg(module, insn, k) {
                    ok_float = false;
                    break;
                }
            }
            if saw_float_use && ok_float {
                next_param |= 1u8 << k;
            }
        }
        if next_param == 0 {
            next_temp = 0;
        }
        if next_param == cand_param_fmask && next_temp == cand_temp_fmask {
            break (next_param, next_temp);
        }
        cand_param_fmask = next_param;
        cand_temp_fmask = next_temp;
    };

    // Check whether ANY `BFstore` remains boxed inside `ep..fe` (excluding exit `X0; BReturn`).
    let mut any_inner_boxed_fstore = false;
    for pc in ep..fe {
        let insn = module.insns[pc];
        if insn.op_byte() == Opcode::BFstore as u8 {
            let d = insn.reg_a16();
            let unboxed = !d.is_y()
                && d.index() < 6
                && (((float_mask | temp_float_mask) & (1u8 << d.index())) != 0);
            if !unboxed {
                any_inner_boxed_fstore = true;
            }
        }
    }
    let elide_inner_test_heap = !has_non_float_alloc && !any_inner_boxed_fstore;

    // Discover loop-invariant `SmallI61` parameters & range-bounded `i61` induction updates!
    let is_exit_x0_move = |pc: usize, insn: Insn| -> bool {
        move_x_to_x(insn).is_some_and(|(dst_x, _)| {
            dst_x == 0 && pc + 1 < fe && module.insns[pc + 1].op_byte() == Opcode::BReturn as u8
        }) || (insn.op_byte() == Opcode::BMove as u8 && {
            let d = insn.reg_a16();
            !d.is_y()
                && d.index() == 0
                && pc + 1 < fe
                && module.insns[pc + 1].op_byte() == Opcode::BReturn as u8
        })
    };

    let mut unmodified_param_mask: u8 = 0;
    for s in 0..arity {
        if (float_mask & (1u8 << s)) != 0 {
            continue;
        }
        let written = (ep..fe).any(|pc| {
            let insn = module.insns[pc];
            !(s == 0 && is_exit_x0_move(pc, insn)) && writes_x_reg(module, insn, s)
        });
        if !written {
            // Only guard an unmodified parameter as `SmallI61` if an arithmetic or relational
            // instruction in `ep..fe` actually uses it as an integer/number!
            let int_used = (ep..fe).any(|pc| {
                let insn = module.insns[pc];
                let op = insn.op_byte();
                let is_s = |o: Op16| {
                    o.kind() == Op16::KIND_X && ((o.payload_u16() as usize) & (MAX_X_REGS - 1)) == s
                };
                (op == Opcode::BIsLt as u8
                    || op == Opcode::BIsGe as u8
                    || op == Opcode::BIsType as u8)
                    && (is_s(insn.op_a16()) || is_s(insn.op_b16()))
                    || (op == Opcode::BAdd as u8
                        || op == Opcode::BSub as u8
                        || op == Opcode::BMul as u8)
                        && (is_s(insn.op_b16()) || is_s(insn.op_c16()))
            });
            if int_used {
                unmodified_param_mask |= 1u8 << s;
            }
        }
    }

    // Track per-PC proven lower/upper bounds along single-entry linear/guarded chains from `ep`
    // to find `BSub(dst, X[s], Small(C))` / `BAdd(dst, X[s], Small(1))` that provably cannot overflow `i61`.
    let mut pred_count = vec![0u32; fe - fs];
    pred_count[ep - fs] = 1;
    for pc in ep..fe {
        let insn = module.insns[pc];
        let op = insn.op_byte();
        let mut add_edge = |t: usize| {
            if t >= fs && t < fe && t != ep {
                pred_count[t - fs] += 1;
            }
        };
        if op == Opcode::Jump as u8 {
            add_edge(insn.imm_u32() as usize);
        } else if op == Opcode::JumpIfSmallLt as u8
            || op == Opcode::JumpIfEq as u8
            || op == Opcode::BIsType as u8
        {
            add_edge(insn.imm_u32() as usize);
            add_edge(pc + 1);
        } else if op == Opcode::BIsLt as u8
            || op == Opcode::BIsGe as u8
            || op == Opcode::BIsEqExact as u8
            || op == Opcode::BIsNeExact as u8
            || op == Opcode::BIsEq as u8
            || op == Opcode::BIsNe as u8
            || op == Opcode::BTestArity as u8
        {
            add_edge(insn.target_pc24() as usize);
            add_edge(pc + 1);
        } else if op == Opcode::BFadd as u8
            || op == Opcode::BFsub as u8
            || op == Opcode::BFmul as u8
            || op == Opcode::BFdiv as u8
        {
            let fpc = insn.imm_u32();
            if fpc != NO_FAIL_PC {
                add_edge(fpc as usize);
            }
            add_edge(pc + 1);
        } else if op == Opcode::BIsTaggedTuple as u8 {
            if let Some(d) = module.tagged_tuples.get(insn.imm_u32() as usize) {
                add_edge(d.fail_pc as usize);
            }
            add_edge(pc + 1);
        } else if op == Opcode::BBifCall as u8 {
            if let Some(site) = module.bif_sites.get(insn.imm_u32() as usize)
                && site.fail_pc != NO_FAIL_PC
            {
                add_edge(site.fail_pc as usize);
            }
            add_edge(pc + 1);
        } else if op != Opcode::BReturn as u8
            && op != Opcode::BCallOnly as u8
            && op != Opcode::BFuncInfo as u8
            && op != Opcode::BBadmatch as u8
            && op != Opcode::BCaseEnd as u8
            && op != Opcode::BIfEnd as u8
            && op != Opcode::BBadrecord as u8
        {
            add_edge(pc + 1);
        }
    }

    let op_small_const = |o: Op16| -> Option<i64> {
        match o.kind() {
            Op16::KIND_SMALL14 => Some(o.as_signed_i14()),
            Op16::KIND_LIT14 => module
                .root_literals
                .get(o.payload_u16() as usize)
                .and_then(|w| w.as_small()),
            _ => None,
        }
    };

    // Checks whether every non-exit write to `X[s]` in `ep..fe` is a unit-step `X[s] + unit_step`
    // occurring strictly at or after `body_start_pc` (either directly or via `X[tmp]` with `tmp >= arity`).
    let is_pure_unit_step_induction = |s: usize, body_start_pc: usize, unit_step: i64| -> bool {
        let is_unit_op_on_s = |q: usize| -> bool {
            if q < body_start_pc {
                return false;
            }
            let qi = module.insns[q];
            let qop = qi.op_byte();
            if qop != Opcode::BSub as u8 && qop != Opcode::BAdd as u8 {
                return false;
            }
            let b = qi.op_b16();
            if b.kind() != Op16::KIND_X || ((b.payload_u16() as usize) & (MAX_X_REGS - 1)) != s {
                return false;
            }
            let Some(c) = op_small_const(qi.op_c16()) else {
                return false;
            };
            let actual_step = if qop == Opcode::BSub as u8 { -c } else { c };
            actual_step == unit_step
        };
        let mut saw_step = false;
        for q in ep..fe {
            let qi = module.insns[q];
            if s == 0 && is_exit_x0_move(q, qi) {
                continue;
            }
            if !writes_x_reg(module, qi, s) {
                continue;
            }
            if is_unit_op_on_s(q) {
                saw_step = true;
            } else if let Some((_, tmp)) = move_x_to_x(qi)
                && tmp >= arity
                && q >= body_start_pc
            {
                let mut tmp_cnt = 0usize;
                let mut tmp_ok = true;
                for tq in ep..fe {
                    if writes_x_reg(module, module.insns[tq], tmp) {
                        tmp_cnt += 1;
                        if !is_unit_op_on_s(tq) {
                            tmp_ok = false;
                        }
                    }
                }
                if tmp_cnt >= 1 && tmp_ok {
                    saw_step = true;
                } else {
                    return false;
                }
            } else {
                return false;
            }
        }
        saw_step
    };

    // Walk from `ep` tracking for each parameter `s < arity`:
    // - `unmodified_so_far[s]`
    // - `min_bound[s]: Option<i64>` (proven `X[s] >= min`)
    // - `has_strict_small_upper[s]: bool` (proven `X[s] < ConstSmall` or `X[s] < X[lim]` in `unmodified_param_mask`)
    let mut param_min_guards: [Option<i64>; 6] = [None; 6];
    let mut param_max_guards: [Option<i64>; 6] = [None; 6];
    let mut unmodified_so_far = [true; 6];
    let mut min_bound: [Option<i64>; 6] = [None; 6];
    let mut strict_upper = [false; 6];
    if let Some(params) = fn_params {
        for s in 0..arity {
            if (unmodified_param_mask & (1u8 << s)) == 0 {
                continue;
            }
            if let Some(p) = params.get(s) {
                if let Some(lo) = p.bounds.lower()
                    && (SMALL_MIN..=SMALL_MAX).contains(&lo)
                {
                    param_min_guards[s] = Some(lo);
                    min_bound[s] = Some(lo);
                }
                if let Some(hi) = p.bounds.upper()
                    && (SMALL_MIN..SMALL_MAX).contains(&hi)
                {
                    param_max_guards[s] = Some(hi);
                    strict_upper[s] = true;
                }
            }
        }
    }
    let mut range_bounded_pcs: HashMap<usize, i64> = HashMap::new();
    let mut cur = ep;
    while cur < fe {
        if cur > ep && pred_count[cur - fs] != 1 {
            // Only follow single-predecessor guard chains (`label 2 -> fail label 3`, pass fallthroughs).
            break;
        }
        let insn = module.insns[cur];
        let op = insn.op_byte();
        let op_unmod_param = |o: Op16, unmod: &[bool; 6]| -> Option<usize> {
            if o.kind() == Op16::KIND_X {
                let idx = (o.payload_u16() as usize) & (MAX_X_REGS - 1);
                if idx < arity && (float_mask & (1u8 << idx)) == 0 && unmod[idx] {
                    return Some(idx);
                }
            }
            None
        };

        if op == Opcode::BIsEqExact as u8 {
            // Base clause `{test, is_eq_exact, {f, LoopBody}, [{x, s}, {integer, base_k}]}`:
            // if `cur + 1..fail_pc` unconditionally exits (`BReturn`), follow `fail_pc`!
            let fpc = insn.target_pc24() as usize;
            if fpc > cur
                && fpc < fe
                && pred_count[fpc - fs] == 1
                && (cur + 1..fpc).all(|q| {
                    let qop = module.insns[q].op_byte();
                    qop == Opcode::BMove as u8
                        || qop == Opcode::Move as u8
                        || qop == Opcode::BReturn as u8
                })
                && module.insns[fpc - 1].op_byte() == Opcode::BReturn as u8
            {
                let eq_param_const = op_unmod_param(insn.op_a16(), &unmodified_so_far)
                    .and_then(|s| op_small_const(insn.op_b16()).map(|k| (s, k)))
                    .or_else(|| {
                        op_unmod_param(insn.op_b16(), &unmodified_so_far)
                            .and_then(|s| op_small_const(insn.op_a16()).map(|k| (s, k)))
                    });
                if let Some((s, base_k)) = eq_param_const {
                    if min_bound[s].is_none()
                        && (SMALL_MIN..SMALL_MAX).contains(&base_k)
                        && is_pure_unit_step_induction(s, fpc, -1)
                    {
                        param_min_guards[s] = Some(base_k);
                        min_bound[s] = Some(base_k + 1);
                    } else if let Some(lb) = min_bound[s]
                        && lb == base_k
                        && let Some(lb1) = lb.checked_add(1)
                    {
                        min_bound[s] = Some(lb1);
                    }
                    if !strict_upper[s]
                        && base_k > SMALL_MIN
                        && base_k <= SMALL_MAX
                        && is_pure_unit_step_induction(s, fpc, 1)
                    {
                        param_max_guards[s] = Some(base_k);
                        strict_upper[s] = true;
                    }
                }
                cur = fpc;
                continue;
            }
            break;
        }
        if op == Opcode::BIsGe as u8 {
            if let Some(s) = op_unmod_param(insn.op_a16(), &unmodified_so_far)
                && let Some(k) = op_small_const(insn.op_b16())
            {
                min_bound[s] = Some(min_bound[s].map_or(k, |m| m.max(k)));
            }
            cur += 1;
            continue;
        }
        if op == Opcode::BIsLt as u8 {
            if let Some(k) = op_small_const(insn.op_a16())
                && let Some(s) = op_unmod_param(insn.op_b16(), &unmodified_so_far)
                && let Some(k1) = k.checked_add(1)
            {
                min_bound[s] = Some(min_bound[s].map_or(k1, |m| m.max(k1)));
            }
            if let Some(s) = op_unmod_param(insn.op_a16(), &unmodified_so_far) {
                let valid_hi = op_small_const(insn.op_b16()).is_some()
                    || op_unmod_param(insn.op_b16(), &unmodified_so_far)
                        .is_some_and(|lim| lim != s && (unmodified_param_mask & (1u8 << lim)) != 0);
                if valid_hi {
                    strict_upper[s] = true;
                }
            }
            cur += 1;
            continue;
        }
        if (op == Opcode::BSub as u8 || op == Opcode::BAdd as u8)
            && let Some(s) = op_unmod_param(insn.op_b16(), &unmodified_so_far)
            && let Some(c) = op_small_const(insn.op_c16())
        {
            let step = if op == Opcode::BSub as u8 { -c } else { c };
            if step < 0 {
                let dec = -step;
                if (1..=16).contains(&dec) && min_bound[s].is_some_and(|lb| lb >= dec) {
                    range_bounded_pcs.insert(cur, -(dec << 3));
                }
            } else if step == 1 && strict_upper[s] {
                range_bounded_pcs.insert(cur, 8);
            }
        }
        for s in 0..arity {
            if writes_x_reg(module, insn, s) {
                unmodified_so_far[s] = false;
                min_bound[s] = None;
                strict_upper[s] = false;
            }
        }
        if op == Opcode::Jump as u8 || op == Opcode::BCallOnly as u8 || op == Opcode::BReturn as u8
        {
            break;
        }
        cur += 1;
    }

    // Fixed-point loop computing `small_mask` & pruning `range_bounded_pcs` so a parameter fed via
    // a temporary from a provisional `range_bounded_pcs` op is rejected if that op's source is pruned!
    let compute_small_mask = |bounded: &HashMap<usize, i64>| -> u8 {
        let mut mask = unmodified_param_mask;
        for s in 0..arity {
            if (float_mask & (1u8 << s)) != 0 || (mask & (1u8 << s)) != 0 {
                continue;
            }
            let mut all_writes_small = true;
            let mut saw_bounded_write = false;
            for pc in ep..fe {
                if fused_float_bif_pcs.contains(&pc) || fused_bfload_pcs.contains(&pc) {
                    continue;
                }
                let insn = module.insns[pc];
                if s == 0 && is_exit_x0_move(pc, insn) {
                    continue;
                }
                if !writes_x_reg(module, insn, s) {
                    continue;
                }
                let op = insn.op_byte();
                if bounded.contains_key(&pc) || op == Opcode::LoadSmall as u8 {
                    saw_bounded_write = true;
                } else if let Some((_, tmp)) = move_x_to_x(insn) {
                    let mut tmp_writes = 0usize;
                    let mut tmp_all_bounded = true;
                    for q in ep..fe {
                        if writes_x_reg(module, module.insns[q], tmp) {
                            tmp_writes += 1;
                            if !bounded.contains_key(&q) {
                                tmp_all_bounded = false;
                            }
                        }
                    }
                    if tmp >= arity && tmp_writes >= 1 && tmp_all_bounded {
                        saw_bounded_write = true;
                    } else {
                        all_writes_small = false;
                        break;
                    }
                } else if op == Opcode::BMove as u8 && insn.op_b16().kind() == Op16::KIND_SMALL14 {
                    saw_bounded_write = true;
                } else {
                    all_writes_small = false;
                    break;
                }
            }
            if saw_bounded_write && all_writes_small {
                mask |= 1u8 << s;
            }
        }
        mask
    };

    let small_mask = loop {
        let mask = compute_small_mask(&range_bounded_pcs);
        let prev_len = range_bounded_pcs.len();
        range_bounded_pcs.retain(|&pc, _| {
            let op_b = module.insns[pc].op_b16();
            op_b.kind() == Op16::KIND_X && {
                let s = (op_b.payload_u16() as usize) & (MAX_X_REGS - 1);
                s < 6 && (mask & (1u8 << s)) != 0
            }
        });
        if range_bounded_pcs.len() == prev_len {
            break compute_small_mask(&range_bounded_pcs);
        }
    };

    for s in 0..6 {
        if (small_mask & (1u8 << s)) == 0 {
            param_min_guards[s] = None;
            param_max_guards[s] = None;
        }
    }
    if range_bounded_pcs.is_empty() {
        for s in 0..6 {
            if (unmodified_param_mask & (1u8 << s)) != 0 {
                param_min_guards[s] = None;
                param_max_guards[s] = None;
            }
        }
    }

    if float_mask == 0 && range_bounded_pcs.is_empty() {
        return None;
    }

    Some(Tier2LoopPlan {
        func_start: fs,
        entry_pc: ep,
        func_end: fe,
        float_mask,
        temp_float_mask,
        small_mask,
        param_min_guards,
        param_max_guards,
        range_bounded_pcs,
        elide_inner_test_heap,
        max_test_heap,
    })
}

fn classify_entry_param_guard(param: &ParamTypeSummary) -> Option<(EntryParamGuard, KnownRegType)> {
    let t = param.tags;
    if !t.is_known() {
        return None;
    }
    if t == TypeTagBits::SMALL_I61 || t == TypeTagBits::INTEGER {
        let min = param
            .bounds
            .lower()
            .filter(|&v| (SMALL_MIN..=SMALL_MAX).contains(&v));
        let max = param
            .bounds
            .upper()
            .filter(|&v| (SMALL_MIN..=SMALL_MAX).contains(&v));
        return Some((
            EntryParamGuard::SmallI61 { min, max },
            KnownRegType::SmallI61,
        ));
    }
    if t == TypeTagBits::FINITE_FLOAT {
        return Some((EntryParamGuard::FiniteFloat, KnownRegType::FiniteFloat));
    }
    if t == TypeTagBits::EMPTY_TUPLE {
        return Some((EntryParamGuard::EmptyTuple, KnownRegType::EmptyTuple));
    }
    if t == TypeTagBits::TUPLE {
        let min = param.min_tuple_arity.max(1);
        let exact = param.exact_tuple_arity && param.min_tuple_arity >= 1;
        return Some((
            EntryParamGuard::TupleArity { min, exact },
            KnownRegType::TupleMinArity { min, exact },
        ));
    }
    if t == TypeTagBits::FLAT_MAP {
        return Some((EntryParamGuard::FlatMap, KnownRegType::FlatMap));
    }
    if t == TypeTagBits::CONS {
        return Some((EntryParamGuard::Cons, KnownRegType::Cons));
    }
    if t == TypeTagBits::BINARY {
        return Some((EntryParamGuard::Binary, KnownRegType::Binary));
    }
    None
}

fn discover_tier2_entry_type_plan(
    module: &CodeModule,
    fd: &dreamvm_core_code::FunctionDesc,
    fs: usize,
    fe: usize,
    pinned_x_count: usize,
    atoms: Option<&AtomTable>,
    lit_words: &[RawWord],
) -> Option<Tier2EntryTypePlan> {
    let arity = fd.arity as usize;
    let ep = fd.entry_pc as usize;
    if arity == 0 || arity > pinned_x_count || arity > 6 || ep < fs || ep >= fe || (fe - ep) > 64 {
        return None;
    }
    for &pre_i in &module.insns[fs..ep] {
        if pre_i.op_byte() != Opcode::BFuncInfo as u8 {
            return None;
        }
    }

    let check_target = |src_pc: usize, t_pc: u32| -> bool {
        let t = t_pc as usize;
        t >= fs && t < fe && t != ep && t > src_pc
    };
    let mut has_beneficial_consumer = false;
    for pc in ep..fe {
        let insn = module.insns[pc];
        let op = insn.op_byte();
        match op {
            x if x == Opcode::BCallOnly as u8 => {
                if insn.imm_u32() == fd.entry_pc {
                    return None;
                }
            }
            x if x == Opcode::BReturn as u8
                || x == Opcode::BCallExtOnly as u8
                || x == Opcode::BFuncInfo as u8
                || x == Opcode::BBadmatch as u8
                || x == Opcode::BCaseEnd as u8
                || x == Opcode::BIfEnd as u8
                || x == Opcode::BBadrecord as u8
                || x == Opcode::BMove as u8
                || x == Opcode::Move as u8
                || x == Opcode::LoadSmall as u8
                || x == Opcode::LoadAtom as u8
                || x == Opcode::LoadLiteral as u8
                || x == Opcode::BNop as u8
                || x == Opcode::BCoverageFunc as u8
                || x == Opcode::BExecutableLine as u8
                || x == Opcode::BTestHeap as u8
                || x == Opcode::BPutList as u8
                || x == Opcode::Cons as u8
                || x == Opcode::Tuple2 as u8
                || x == Opcode::BPutTuple2 as u8
                || x == Opcode::BPutTuple as u8
                || x == Opcode::BGetHd as u8
                || x == Opcode::BGetTl as u8
                || x == Opcode::BGetList as u8
                || x == Opcode::BDiv as u8
                || x == Opcode::BRem as u8
                || x == Opcode::BBsl as u8
                || x == Opcode::BBsr as u8
                || x == Opcode::BNeg as u8
                || x == Opcode::BBnot as u8
                || x == Opcode::BFnegate as u8
                || x == Opcode::BFstore as u8 => {}
            x if x == Opcode::BGetTupleElem as u8
                || x == Opcode::GetTupleElem as u8
                || x == Opcode::MapGetAtomIc as u8
                || x == Opcode::BAdd as u8
                || x == Opcode::BSub as u8
                || x == Opcode::BMul as u8
                || x == Opcode::BBand as u8
                || x == Opcode::BBor as u8
                || x == Opcode::BBxor as u8
                || x == Opcode::BFconv as u8
                || x == Opcode::BFload as u8 =>
            {
                has_beneficial_consumer = true;
            }
            x if x == Opcode::BGetMapElements as u8 || x == Opcode::BHasMapFields as u8 => {
                let d = module.map_ops.get(insn.imm_u32() as usize)?;
                if d.fail_pc != NO_FAIL_PC
                    && (d.fail_pc as usize) != fs
                    && !check_target(pc, d.fail_pc)
                {
                    return None;
                }
                has_beneficial_consumer = true;
            }
            x if x == Opcode::BFadd as u8
                || x == Opcode::BFsub as u8
                || x == Opcode::BFmul as u8
                || x == Opcode::BFdiv as u8 =>
            {
                let fpc = insn.imm_u32();
                if fpc != NO_FAIL_PC && (fpc as usize) != fs && !check_target(pc, fpc) {
                    return None;
                }
            }
            x if x == Opcode::Jump as u8
                || x == Opcode::JumpIfSmallLt as u8
                || x == Opcode::JumpIfEq as u8 =>
            {
                let t = insn.imm_u32();
                if (t as usize) != fs && !check_target(pc, t) {
                    return None;
                }
            }
            x if x == Opcode::BIsType as u8 => {
                let t = insn.imm_u32();
                if (t as usize) != fs && !check_target(pc, t) {
                    return None;
                }
                has_beneficial_consumer = true;
            }
            x if x == Opcode::BIsLt as u8
                || x == Opcode::BIsGe as u8
                || x == Opcode::BIsEqExact as u8
                || x == Opcode::BIsNeExact as u8
                || x == Opcode::BIsEq as u8
                || x == Opcode::BIsNe as u8
                || x == Opcode::BTestArity as u8 =>
            {
                let t = insn.target_pc24();
                if (t as usize) != fs && !check_target(pc, t) {
                    return None;
                }
                if x == Opcode::BTestArity as u8 {
                    has_beneficial_consumer = true;
                }
            }
            x if x == Opcode::BIsTaggedTuple as u8 => {
                let d = module.tagged_tuples.get(insn.imm_u32() as usize)?;
                if (d.fail_pc as usize) != fs && !check_target(pc, d.fail_pc) {
                    return None;
                }
                has_beneficial_consumer = true;
            }
            x if x == Opcode::BBifCall as u8 => {
                let idx = insn.imm_u32() as usize;
                let site = module.bif_sites.get(idx)?;
                if site.fail_pc != NO_FAIL_PC
                    && (site.fail_pc as usize) != fs
                    && !check_target(pc, site.fail_pc)
                {
                    return None;
                }
                let ik = module
                    .bif_inline_kinds
                    .get(idx)
                    .copied()
                    .unwrap_or(InlineBifKind::None);
                if ik == InlineBifKind::None {
                    return None;
                }
                if matches!(
                    ik,
                    InlineBifKind::Hd1
                        | InlineBifKind::Tl1
                        | InlineBifKind::TupleSize1
                        | InlineBifKind::MapSize1
                        | InlineBifKind::ByteSize1
                        | InlineBifKind::BitSize1
                        | InlineBifKind::Element2
                ) {
                    has_beneficial_consumer = true;
                }
            }
            _ => return None,
        }
    }
    if !has_beneficial_consumer {
        return None;
    }
    let spec_verified = fd.is_exported && module.is_spec_verified_with_literals(lit_words, atoms);
    let tbl = if spec_verified || !module.type_table.eager_struct_shapes().is_empty() {
        match atoms {
            Some(at) => module.type_table.get_with_atoms(at),
            None => &*module.type_table,
        }
    } else {
        module.type_table.eager_table()
    };
    let fn_sum = tbl.find_function(fd.fun_atom, fd.arity)?;
    let params = tbl.params_of(fn_sum);
    let mut param_guards: [Option<(EntryParamGuard, KnownRegType)>; 6] = [None; 6];
    let mut guard_mask: u8 = 0;
    for (idx, p) in params.iter().enumerate().take(arity.min(6)) {
        if let Some((g, kty)) = classify_entry_param_guard(p) {
            param_guards[idx] = Some((g, kty));
            guard_mask |= 1u8 << idx;
        }
    }
    if guard_mask == 0 {
        return None;
    }
    Some(Tier2EntryTypePlan {
        func_start: fs,
        entry_pc: ep,
        func_end: fe,
        spec_verified,
        param_guards,
    })
}

fn writes_x_reg(module: &CodeModule, insn: Insn, x_idx: usize) -> bool {
    let op = insn.op_byte();
    let is_dst_r16 = |r: Reg16| !r.is_y() && r.index() == x_idx;
    match op {
        x if x == Opcode::LoadSmall as u8
            || x == Opcode::LoadAtom as u8
            || x == Opcode::LoadLiteral as u8
            || x == Opcode::Move as u8
            || x == Opcode::Cons as u8
            || x == Opcode::Tuple2 as u8
            || x == Opcode::GetTupleElem as u8 =>
        {
            insn.a() == x_idx
        }
        x if x == Opcode::BMove as u8
            || x == Opcode::BPutList as u8
            || x == Opcode::BGetHd as u8
            || x == Opcode::BGetTl as u8
            || x == Opcode::BPutTuple2 as u8
            || x == Opcode::BPutTuple as u8
            || x == Opcode::BGetTupleElem as u8
            || x == Opcode::BAdd as u8
            || x == Opcode::BSub as u8
            || x == Opcode::BMul as u8
            || x == Opcode::BDiv as u8
            || x == Opcode::BRem as u8
            || x == Opcode::BBand as u8
            || x == Opcode::BBor as u8
            || x == Opcode::BBxor as u8
            || x == Opcode::BBsl as u8
            || x == Opcode::BBsr as u8
            || x == Opcode::BNeg as u8
            || x == Opcode::BBnot as u8
            || x == Opcode::BFstore as u8 =>
        {
            is_dst_r16(insn.reg_a16())
        }
        x if x == Opcode::BGetList as u8 => {
            is_dst_r16(insn.reg_b16()) || is_dst_r16(insn.reg_c16())
        }
        x if x == Opcode::BBifCall as u8 => module
            .bif_sites
            .get(insn.imm_u32() as usize)
            .is_some_and(|s| is_dst_r16(s.dst)),
        _ => false,
    }
}

fn touches_x_reg(module: &CodeModule, insn: Insn, x_idx: usize) -> bool {
    if writes_x_reg(module, insn, x_idx) {
        return true;
    }
    let op = insn.op_byte();
    let is_x = |o: Op16| {
        o.kind() == Op16::KIND_X && ((o.payload_u16() as usize) & (MAX_X_REGS - 1)) == x_idx
    };
    match op {
        x if x == Opcode::Move as u8 => insn.b() == x_idx,
        x if x == Opcode::JumpIfSmallLt as u8
            || x == Opcode::JumpIfEq as u8
            || x == Opcode::Cons as u8
            || x == Opcode::Tuple2 as u8 =>
        {
            insn.a() == x_idx || insn.b() == x_idx || insn.c() == x_idx
        }
        x if x == Opcode::Return as u8 => insn.a() == x_idx,
        x if x == Opcode::GetTupleElem as u8 => insn.b() == x_idx,
        x if x == Opcode::BReturn as u8 => x_idx == 0,
        x if x == Opcode::BMove as u8
            || x == Opcode::BGetHd as u8
            || x == Opcode::BGetTl as u8
            || x == Opcode::BGetTupleElem as u8
            || x == Opcode::BNeg as u8
            || x == Opcode::BBnot as u8
            || x == Opcode::BFconv as u8
            || x == Opcode::BFload as u8 =>
        {
            is_x(insn.op_b16())
        }
        x if x == Opcode::BIsType as u8
            || x == Opcode::BTestArity as u8
            || x == Opcode::BIsTaggedTuple as u8
            || x == Opcode::BSelectVal as u8
            || x == Opcode::BSelectTupleArity as u8
            || x == Opcode::BGetList as u8 =>
        {
            is_x(insn.op_a16())
        }
        x if x == Opcode::BIsLt as u8
            || x == Opcode::BIsGe as u8
            || x == Opcode::BIsEqExact as u8
            || x == Opcode::BIsNeExact as u8
            || x == Opcode::BIsEq as u8
            || x == Opcode::BIsNe as u8 =>
        {
            is_x(insn.op_a16()) || is_x(insn.op_b16())
        }
        x if x == Opcode::BPutList as u8
            || x == Opcode::BPutTuple2 as u8
            || x == Opcode::BAdd as u8
            || x == Opcode::BSub as u8
            || x == Opcode::BMul as u8
            || x == Opcode::BDiv as u8
            || x == Opcode::BRem as u8
            || x == Opcode::BBand as u8
            || x == Opcode::BBor as u8
            || x == Opcode::BBxor as u8
            || x == Opcode::BBsl as u8
            || x == Opcode::BBsr as u8 =>
        {
            is_x(insn.op_b16()) || is_x(insn.op_c16())
        }
        x if x == Opcode::BPutTuple as u8 => module
            .tuple_builds
            .get(insn.imm_u32() as usize)
            .is_some_and(|d| d.elems.iter().copied().any(is_x)),
        x if x == Opcode::BBifCall as u8 => module
            .bif_sites
            .get(insn.imm_u32() as usize)
            .is_some_and(|s| {
                s.args[..(s.arity as usize).min(3)]
                    .iter()
                    .copied()
                    .any(is_x)
            }),
        x if x == Opcode::BBadmatch as u8
            || x == Opcode::BCaseEnd as u8
            || x == Opcode::BBadrecord as u8 =>
        {
            is_x(insn.op_a16())
        }
        x if x == Opcode::LoadSmall as u8
            || x == Opcode::LoadAtom as u8
            || x == Opcode::LoadLiteral as u8
            || x == Opcode::BFstore as u8
            || x == Opcode::BFadd as u8
            || x == Opcode::BFsub as u8
            || x == Opcode::BFmul as u8
            || x == Opcode::BFdiv as u8
            || x == Opcode::BFnegate as u8
            || x == Opcode::BTestHeap as u8
            || x == Opcode::BIfEnd as u8
            || x == Opcode::BNop as u8
            || x == Opcode::BCoverageFunc as u8
            || x == Opcode::BExecutableLine as u8
            || x == Opcode::Jump as u8
            || x == Opcode::BCallOnly as u8 =>
        {
            false
        }
        x if x == Opcode::BFuncInfo as u8 => x_idx < (insn.flags_u8() as usize),
        _ => true,
    }
}

struct LowerState<'m> {
    module: &'m CodeModule,
    lit_words: &'m [RawWord],
    float_atom_id: Option<u32>,
    phash2_atom_id: Option<u32>,
    mode: LowerMode,
    frozen_atom_limit: Option<u32>,
    range_start: usize,
    range_end: usize,
    pinned_x_count: usize,
    preemption_enabled: bool,
    sandbox_surface: dreamvm_core_code::SandboxSurface,
    val_actor: Value,
    val_ctx: Value,
    val_self_mod32: Value,
    sig_helper: cranelift_codegen::ir::SigRef,
    sig_entry_ref: cranelift_codegen::ir::SigRef,
    sig_fast_ref: cranelift_codegen::ir::SigRef,
    fast_callees: FastCalleeMap,
    closed_ext_callees: ClosedExtCalleeMap,
    var_young_top: Variable,
    var_y_top: Variable,
    var_reds: Variable,
    var_disp_pc: Variable,
    var_x: [Variable; 6],
    var_fr: [Variable; NUM_F_REGS],
    var_loop_f64: [Variable; 6],
    is_leader: Vec<bool>,
    has_branch_target: Vec<bool>,
    fused_bs_runs: HashMap<usize, FusedBsRun>,
    block_at: Vec<Option<Block>>,
    dispatch_blk: Block,
    breturn_dispatch_blk: Block,
    out_of_range_switch_blk: Block,
    ext_target_blks: HashMap<u32, Block>,
    fault_bad_pc_blk: Block,
    /// Exit for an instruction whose descriptor is missing from the module.
    fault_bad_insn_blk: Block,
    /// Remaining `Young` heap words already guaranteed free in the current basic block by a
    /// dominating `BTestHeap` or `BAllocate` (reset to `0` at every block leader and callout).
    block_verified_slack: u32,
    /// Current basic-block leader relative offset (`pc - range_start`).
    cur_block_rel: usize,
    /// Compile-time `SPACE_LITERAL` atom-key tuple / `FlatMap` shapes discovered in `module`.
    lit_shapes: Vec<LitFlatMapShape>,
    /// `(block_rel, x_reg) -> shape_idx` hints for block-hoisted `FlatMap` projections.
    block_lit_shape_hints: HashMap<(usize, usize), usize>,
    /// Intra-block hoisted `FlatMap` header/key-tuple pointers (`X[0..16]`), cleared on callouts/writes.
    hoisted_flat_maps: [Option<HoistedFlatMap>; TRACKED_X_REGS],
    /// Per-register known SSA types for `X[0..16]` at the current IR point.
    known_x: [KnownRegType; TRACKED_X_REGS],
    /// Intra-block known types for `Y[0..8]` (preserved across calls, cleared at block leaders/stack ops).
    known_y: [KnownRegType; TRACKED_Y_REGS],
    /// Intra-block cache mapping `X[0..5]` to a live `FR[0..15]` holding its unboxed `f64`.
    x_unboxed_fr: [Option<u8>; 6],
    /// Active Tier-2 unboxed `f64` / range-proven `i61` self-loop clone state.
    active_tier2: Option<ActiveTier2Loop>,
    /// Maps `entry_pc -> preheader_blk` in fallback Tier-1 clones so float warmups re-enter Tier-2.
    reentry_preheader_blks: HashMap<u32, Block>,
    /// Set by fused `erlang:float/1 + BFload` to skip `pc + 1`.
    skip_next_pc: bool,
    /// Forward-propagated `known_x` lattice meet (`join`) for non-dispatch/non-backedge leaders.
    block_types_in: Vec<Option<[KnownRegType; TRACKED_X_REGS]>>,
    /// Leaders reachable from dispatch or any backward branch (`src_pc >= target_pc`).
    no_type_inherit: Vec<bool>,
    inline_fast_ops: usize,
    helper_callouts_emitted: usize,
}

#[derive(Clone, Debug)]
enum FusedBsSeg {
    Int {
        width: u8,
        signed: bool,
        little: bool,
        dst: Reg16,
    },
    EqBits {
        width: u8,
        expected: u64,
    },
    MatchString {
        bits: u32,
        desc_idx: u32,
    },
    Skip {
        bits: u32,
    },
}

#[derive(Clone, Copy, Debug)]
struct FusedTailCheck {
    min_bits: u64,
    unit: u32,
    exact: bool,
}

#[derive(Clone, Copy, Debug)]
struct FusedStartMatch {
    src: Op16,
    same_reg: bool,
    fail_pc: Option<u32>,
}

#[derive(Clone, Debug)]
struct FusedBsRun {
    body_start_pc: usize,
    end_pc: usize,
    ctx_reg: Reg16,
    ctx_op: Op16,
    fail_pc: u32,
    start_match: Option<FusedStartMatch>,
    get_pos_dsts: Vec<Reg16>,
    tail_checks: Vec<(u32, FusedTailCheck)>,
    segments: Vec<FusedBsSeg>,
    window_bits: u32,
    total_fixed_bits: u32,
}

#[inline]
fn op16_as_reg16(op: Op16) -> Option<Reg16> {
    match op.kind() {
        Op16::KIND_X => Some(Reg16::x(op.payload_u16() & ((MAX_X_REGS - 1) as u16))),
        Op16::KIND_Y => Some(Reg16::y(op.payload_u16())),
        _ => None,
    }
}

#[inline]
fn reg16_as_op16(reg: Reg16) -> Op16 {
    if reg.is_y() {
        Op16::y_reg(reg.index() as u16)
    } else {
        Op16::x_reg(reg.index() as u16)
    }
}

#[inline]
fn const_nonneg_u64_of_op16(module: &CodeModule, op: Op16) -> Option<u64> {
    match op.kind() {
        Op16::KIND_SMALL14 => {
            let v = op.as_signed_i14();
            (v >= 0).then_some(v as u64)
        }
        Op16::KIND_LIT14 => module
            .root_literals
            .get(op.payload_u16() as usize)
            .and_then(|w| w.as_small())
            .and_then(|v| (v >= 0).then_some(v as u64)),
        _ => None,
    }
}

/// Verifies OTP 29's clause-rollback pair (`primary_fail` = `{bs_set_position, Ctx, Pos}`,
/// `{bs_match, alt_fail, Ctx, [{ensure_exactly, 0}]}`, and `alt_fail` = `{bs_set_position, Ctx, Pos}`,
/// `{bs_get_tail, Ctx, X0}`, `{jump, func_info}`): once `>= 1` bit is ensured, jumping to
/// `primary_fail` is 100% equivalent to `alt_fail` as long as earlier `Int` writes stay dead (`>= arity`).
fn clause_rollback_dead_x_floor(
    module: &CodeModule,
    primary_fail: u32,
    alt_fail: u32,
    ctx_op: Op16,
    get_pos_dsts: &[Reg16],
) -> Option<(usize, Reg16)> {
    let pf = primary_fail as usize;
    let af = alt_fail as usize;
    let p0 = *module.insns.get(pf)?;
    if p0.op_byte() != Opcode::BBsSetPos as u8 || p0.op_b16() != ctx_op {
        return None;
    }
    let pos_op = p0.op_c16();
    let pos_reg = op16_as_reg16(pos_op)?;
    if !get_pos_dsts.contains(&pos_reg) {
        return None;
    }
    let p1 = *module.insns.get(pf + 1)?;
    if p1.op_byte() != Opcode::BBsTestTail as u8 {
        return None;
    }
    let td = module.bs_tails.get(p1.imm_u32() as usize)?;
    if td.ctx != ctx_op || td.bits != 0 || !td.exact || td.fail_pc != alt_fail {
        return None;
    }
    let a0 = *module.insns.get(af)?;
    if a0.op_byte() != Opcode::BBsSetPos as u8 || a0.op_b16() != ctx_op || a0.op_c16() != pos_op {
        return None;
    }
    let a1 = *module.insns.get(af + 1)?;
    if a1.op_byte() != Opcode::BBsGetBinary as u8 {
        return None;
    }
    let bd = module.bs_binaries.get(a1.imm_u32() as usize)?;
    if bd.ctx != ctx_op
        || !bd.size_all
        || !bd.preserve_pos
        || bd.fail_pc != NO_FAIL_PC
        || bd.dst != Reg16::x(0)
    {
        return None;
    }
    let a2 = *module.insns.get(af + 2)?;
    if a2.op_byte() != Opcode::Jump as u8 {
        return None;
    }
    let fi = *module.insns.get(a2.imm_u32() as usize)?;
    if fi.op_byte() != Opcode::BFuncInfo as u8 {
        return None;
    }
    Some((fi.flags_u8() as usize, pos_reg))
}

fn discover_fused_bs_runs(
    module: &CodeModule,
    range_start: usize,
    range_end: usize,
    has_branch_target: &[bool],
) -> HashMap<usize, FusedBsRun> {
    let mut runs = HashMap::new();
    let mut pc = range_start;
    while pc < range_end {
        let first = module.insns[pc];
        let op = first.op_byte();

        let (ctx_reg, ctx_op, mut common_fail, start_match, mut q) =
            if op == Opcode::BBsStartMatch4 as u8 {
                let pc24 = first.target_pc24();
                if pc24 >= BS_START_PC24_RESUME {
                    pc += 1;
                    continue;
                }
                let creg = first.reg_a16();
                let cop = reg16_as_op16(creg);
                let src = first.op_b16();
                let same_reg = op16_as_reg16(src) == Some(creg);
                let has_fail = pc24 != dreamvm_core_code::NO_FAIL_PC24;
                (
                    creg,
                    cop,
                    None,
                    Some(FusedStartMatch {
                        src,
                        same_reg,
                        fail_pc: has_fail.then_some(pc24),
                    }),
                    pc + 1,
                )
            } else {
                let init_ctx_fail = if op == Opcode::BBsTestTail as u8 {
                    module
                        .bs_tails
                        .get(first.imm_u32() as usize)
                        .map(|d| (d.ctx, d.fail_pc))
                } else if op == Opcode::BBsGetU8 as u8
                    || op == Opcode::BBsGetU16Be as u8
                    || op == Opcode::BBsGetU32Be as u8
                {
                    Some((first.op_b16(), first.target_pc24()))
                } else if op == Opcode::BBsGeneral as u8 {
                    module
                        .bs_generals
                        .get(first.imm_u32() as usize)
                        .and_then(|d| {
                            let c = match &d.op {
                                BsGeneralOp::Int { ctx, .. }
                                | BsGeneralOp::EqBits { ctx, .. }
                                | BsGeneralOp::MatchString { ctx, .. }
                                | BsGeneralOp::Skip { ctx, .. } => *ctx,
                                _ => return None,
                            };
                            Some((c, d.fail_pc))
                        })
                } else {
                    None
                };
                let Some((cop, fpc)) = init_ctx_fail else {
                    pc += 1;
                    continue;
                };
                if fpc == NO_FAIL_PC || fpc >= dreamvm_core_code::NO_FAIL_PC24 {
                    pc += 1;
                    continue;
                }
                let Some(creg) = op16_as_reg16(cop) else {
                    pc += 1;
                    continue;
                };
                (creg, cop, Some(fpc), None, pc)
            };

        let mut body_start_pc = q;
        let mut get_pos_dsts: Vec<Reg16> = Vec::new();
        let mut tail_checks: Vec<(u32, FusedTailCheck)> = Vec::new();
        let mut segments: Vec<FusedBsSeg> = Vec::new();
        let mut window_bits: u32 = 0;
        let mut total_fixed_bits: u32 = 0;
        let mut max_ensured_bits: u64 = 0;
        let mut saw_general_op = false;
        let mut alt_rollback_rule: Option<(u32, usize, Reg16)> = None; // (alt_fail, arity_floor, pos_reg)

        while q < range_end && (q - pc) < 64 {
            if q > pc && has_branch_target[q - range_start] {
                break;
            }
            let qi = module.insns[q];
            let qop = qi.op_byte();
            if qop == Opcode::BBsGetPos as u8 {
                let dst = qi.reg_a16();
                if qi.op_b16() != ctx_op
                    || dst == ctx_reg
                    || total_fixed_bits != 0
                    || !tail_checks.is_empty()
                    || !segments.is_empty()
                {
                    break;
                }
                get_pos_dsts.push(dst);
                q += 1;
                body_start_pc = q;
            } else if qop == Opcode::BBsTestTail as u8 {
                let Some(d) = module.bs_tails.get(qi.imm_u32() as usize) else {
                    break;
                };
                if d.ctx != ctx_op
                    || d.fail_pc == NO_FAIL_PC
                    || d.fail_pc >= dreamvm_core_code::NO_FAIL_PC24
                    || d.bits > (1u64 << 50)
                {
                    break;
                }
                if let Some(cf) = common_fail {
                    if d.fail_pc != cf {
                        let ok_alt = if let Some((af, floor, preg)) = alt_rollback_rule {
                            d.fail_pc == af
                                && segments.iter().all(|s| match *s {
                                    FusedBsSeg::Int { dst, .. } => {
                                        !dst.is_y() && dst.index() >= floor && dst != preg
                                    }
                                    _ => true,
                                })
                        } else if max_ensured_bits > 0
                            && let Some((floor, preg)) = clause_rollback_dead_x_floor(
                                module,
                                cf,
                                d.fail_pc,
                                ctx_op,
                                &get_pos_dsts,
                            )
                            && segments.iter().all(|s| match *s {
                                FusedBsSeg::Int { dst, .. } => {
                                    !dst.is_y() && dst.index() >= floor && dst != preg
                                }
                                _ => true,
                            })
                        {
                            alt_rollback_rule = Some((d.fail_pc, floor, preg));
                            true
                        } else {
                            false
                        };
                        if !ok_alt {
                            break;
                        }
                    } else if let Some((_, floor, preg)) = alt_rollback_rule
                        && !segments.iter().all(|s| match *s {
                            FusedBsSeg::Int { dst, .. } => {
                                !dst.is_y() && dst.index() >= floor && dst != preg
                            }
                            _ => true,
                        })
                    {
                        break;
                    }
                } else {
                    common_fail = Some(d.fail_pc);
                }
                max_ensured_bits = max_ensured_bits.max(u64::from(total_fixed_bits) + d.bits);
                tail_checks.push((
                    total_fixed_bits,
                    FusedTailCheck {
                        min_bits: d.bits,
                        unit: d.unit.max(1),
                        exact: d.exact,
                    },
                ));
                q += 1;
            } else if qop == Opcode::BBsGetU8 as u8
                || qop == Opcode::BBsGetU16Be as u8
                || qop == Opcode::BBsGetU32Be as u8
            {
                let width: u32 = if qop == Opcode::BBsGetU8 as u8 {
                    8
                } else if qop == Opcode::BBsGetU16Be as u8 {
                    16
                } else {
                    32
                };
                let fpc = qi.target_pc24();
                let dst = qi.reg_a16();
                if qi.op_b16() != ctx_op
                    || fpc >= dreamvm_core_code::NO_FAIL_PC24
                    || total_fixed_bits + width > 256
                {
                    break;
                }
                if let Some(cf) = common_fail {
                    if fpc != cf {
                        let ok_alt = if let Some((af, floor, preg)) = alt_rollback_rule {
                            fpc == af && !dst.is_y() && dst.index() >= floor && dst != preg
                        } else if max_ensured_bits > 0
                            && let Some((floor, preg)) =
                                clause_rollback_dead_x_floor(module, cf, fpc, ctx_op, &get_pos_dsts)
                            && !dst.is_y()
                            && dst.index() >= floor
                            && dst != preg
                            && segments.iter().all(|s| match *s {
                                FusedBsSeg::Int { dst: d0, .. } => {
                                    !d0.is_y() && d0.index() >= floor && d0 != preg
                                }
                                _ => true,
                            })
                        {
                            alt_rollback_rule = Some((fpc, floor, preg));
                            true
                        } else {
                            false
                        };
                        if !ok_alt {
                            break;
                        }
                    } else if let Some((_, floor, preg)) = alt_rollback_rule
                        && (dst.is_y() || dst.index() < floor || dst == preg)
                    {
                        break;
                    }
                } else {
                    common_fail = Some(fpc);
                }
                segments.push(FusedBsSeg::Int {
                    width: width as u8,
                    signed: false,
                    little: false,
                    dst,
                });
                total_fixed_bits += width;
                max_ensured_bits = max_ensured_bits.max(u64::from(total_fixed_bits));
                window_bits = total_fixed_bits;
                q += 1;
                if dst == ctx_reg {
                    break;
                }
            } else if qop == Opcode::BBsGeneral as u8 {
                let desc_idx = qi.imm_u32();
                let Some(d) = module.bs_generals.get(desc_idx as usize) else {
                    break;
                };
                if d.fail_pc == NO_FAIL_PC || d.fail_pc >= dreamvm_core_code::NO_FAIL_PC24 {
                    break;
                }
                if let Some(cf) = common_fail {
                    if d.fail_pc != cf {
                        let ok_alt = if let Some((af, _, _)) = alt_rollback_rule {
                            d.fail_pc == af
                        } else if max_ensured_bits > 0
                            && let Some((floor, preg)) = clause_rollback_dead_x_floor(
                                module,
                                cf,
                                d.fail_pc,
                                ctx_op,
                                &get_pos_dsts,
                            )
                            && segments.iter().all(|s| match *s {
                                FusedBsSeg::Int { dst: d0, .. } => {
                                    !d0.is_y() && d0.index() >= floor && d0 != preg
                                }
                                _ => true,
                            })
                        {
                            alt_rollback_rule = Some((d.fail_pc, floor, preg));
                            true
                        } else {
                            false
                        };
                        if !ok_alt {
                            break;
                        }
                    }
                } else {
                    common_fail = Some(d.fail_pc);
                }
                match &d.op {
                    BsGeneralOp::Int {
                        ctx,
                        size_units,
                        unit,
                        signed,
                        little,
                        dst,
                    } => {
                        if *ctx != ctx_op {
                            break;
                        }
                        if let Some((_, floor, preg)) = alt_rollback_rule
                            && (dst.is_y() || dst.index() < floor || *dst == preg)
                        {
                            break;
                        }
                        let Some(sz) = const_nonneg_u64_of_op16(module, *size_units) else {
                            break;
                        };
                        let Some(nbits) = sz.checked_mul(*unit as u64) else {
                            break;
                        };
                        if nbits > 59
                            || (*little && !nbits.is_multiple_of(8))
                            || (nbits > 0 && u64::from(total_fixed_bits) + nbits > 256)
                        {
                            break;
                        }
                        let dst_reg = *dst;
                        segments.push(FusedBsSeg::Int {
                            width: nbits as u8,
                            signed: *signed,
                            little: *little,
                            dst: dst_reg,
                        });
                        total_fixed_bits += nbits as u32;
                        max_ensured_bits = max_ensured_bits.max(u64::from(total_fixed_bits));
                        if nbits > 0 {
                            window_bits = total_fixed_bits;
                        }
                        saw_general_op = true;
                        q += 1;
                        if dst_reg == ctx_reg {
                            break;
                        }
                    }
                    BsGeneralOp::EqBits { ctx, bits, value } => {
                        if *ctx != ctx_op
                            || *bits > 64
                            || (*bits == 0 && *value != 0)
                            || (*bits > 0 && u64::from(total_fixed_bits) + *bits > 256)
                        {
                            break;
                        }
                        let mask = if *bits == 64 {
                            u64::MAX
                        } else if *bits == 0 {
                            0
                        } else {
                            (1u64 << *bits) - 1
                        };
                        segments.push(FusedBsSeg::EqBits {
                            width: *bits as u8,
                            expected: (*value as u64) & mask,
                        });
                        total_fixed_bits += *bits as u32;
                        max_ensured_bits = max_ensured_bits.max(u64::from(total_fixed_bits));
                        if *bits > 0 {
                            window_bits = total_fixed_bits;
                        }
                        saw_general_op = true;
                        q += 1;
                    }
                    BsGeneralOp::MatchString { ctx, bits, .. } => {
                        if *ctx != ctx_op
                            || *bits > 256
                            || (*bits > 0 && total_fixed_bits + *bits > 256)
                        {
                            break;
                        }
                        segments.push(FusedBsSeg::MatchString {
                            bits: *bits,
                            desc_idx,
                        });
                        total_fixed_bits += *bits;
                        max_ensured_bits = max_ensured_bits.max(u64::from(total_fixed_bits));
                        if *bits > 0 {
                            window_bits = total_fixed_bits;
                        }
                        saw_general_op = true;
                        q += 1;
                    }
                    BsGeneralOp::Skip {
                        ctx,
                        size_units,
                        unit,
                    } => {
                        if *ctx != ctx_op {
                            break;
                        }
                        let Some(sz) = const_nonneg_u64_of_op16(module, *size_units) else {
                            break;
                        };
                        let Some(sbits) = sz.checked_mul(*unit as u64) else {
                            break;
                        };
                        if sbits > (1 << 24) || u64::from(total_fixed_bits) + sbits > (1 << 24) {
                            break;
                        }
                        segments.push(FusedBsSeg::Skip { bits: sbits as u32 });
                        total_fixed_bits += sbits as u32;
                        max_ensured_bits = max_ensured_bits.max(u64::from(total_fixed_bits));
                        saw_general_op = true;
                        q += 1;
                    }
                    _ => break,
                }
            } else {
                break;
            }
        }

        let span = q - pc;
        if let Some(fail_pc) = common_fail
            && (!segments.is_empty() || !tail_checks.is_empty())
            && (span >= 2 || saw_general_op)
        {
            runs.insert(
                pc,
                FusedBsRun {
                    body_start_pc,
                    end_pc: q,
                    ctx_reg,
                    ctx_op,
                    fail_pc,
                    start_match,
                    get_pos_dsts,
                    tail_checks,
                    segments,
                    window_bits,
                    total_fixed_bits,
                },
            );
            pc = q;
        } else {
            pc += 1;
        }
    }
    runs
}

struct CfgRangeInfo {
    is_leader: Vec<bool>,
    has_branch_target: Vec<bool>,
    is_dispatch: Vec<bool>,
    no_small_inherit: Vec<bool>,
    call_ret_pcs: Vec<u32>,
    ext_targets: Vec<u32>,
    fused_bs_runs: HashMap<usize, FusedBsRun>,
}

fn discover_cfg_range(
    module: &CodeModule,
    range_start: usize,
    range_end: usize,
    fast_entry: Option<u32>,
    float_atom_id: Option<u32>,
) -> CfgRangeInfo {
    let n_total = module.insns.len();
    let len = range_end.saturating_sub(range_start);
    let mut is_leader = vec![false; len];
    let mut is_dispatch = vec![false; len];
    let mut no_small_inherit = vec![false; len];
    let mut has_branch_target = vec![false; len];
    let mut call_ret_pcs_set = std::collections::BTreeSet::new();
    let mut ext_targets = std::collections::BTreeSet::new();
    if len == 0 {
        return CfgRangeInfo {
            is_leader,
            has_branch_target,
            is_dispatch,
            no_small_inherit,
            call_ret_pcs: Vec::new(),
            ext_targets: Vec::new(),
            fused_bs_runs: HashMap::new(),
        };
    }

    let note_branch_target = |pc: usize, bt: &mut [bool]| {
        if pc >= range_start && pc < range_end {
            bt[pc - range_start] = true;
        }
    };
    let mark_leader = |pc: usize, ld: &mut [bool], ext: &mut std::collections::BTreeSet<u32>| {
        if pc >= range_start && pc < range_end {
            ld[pc - range_start] = true;
        } else if pc < n_total {
            ext.insert(pc as u32);
        }
    };
    let mark_disp = |pc: usize,
                     ld: &mut [bool],
                     dp: &mut [bool],
                     nsi: &mut [bool],
                     ext: &mut std::collections::BTreeSet<u32>| {
        if pc >= range_start && pc < range_end {
            let rel = pc - range_start;
            ld[rel] = true;
            dp[rel] = true;
            nsi[rel] = true;
        } else if pc < n_total {
            ext.insert(pc as u32);
        }
    };
    let mark_edge = |from_pc: usize,
                     to_pc: usize,
                     ld: &mut [bool],
                     nsi: &mut [bool],
                     ext: &mut std::collections::BTreeSet<u32>| {
        if to_pc >= range_start && to_pc < range_end {
            let rel = to_pc - range_start;
            ld[rel] = true;
            if to_pc <= from_pc {
                nsi[rel] = true;
            }
        } else if to_pc < n_total {
            ext.insert(to_pc as u32);
        }
    };

    note_branch_target(range_start, &mut has_branch_target);
    if let Some(ep) = fast_entry {
        mark_leader(range_start, &mut is_leader, &mut ext_targets);
        if (ep as usize) >= range_start && (ep as usize) < range_end {
            let rel = (ep as usize) - range_start;
            is_leader[rel] = true;
            no_small_inherit[rel] = true;
            has_branch_target[rel] = true;
        }
    } else {
        mark_disp(
            range_start,
            &mut is_leader,
            &mut is_dispatch,
            &mut no_small_inherit,
            &mut ext_targets,
        );
    }
    mark_leader(range_end, &mut is_leader, &mut ext_targets);
    for f in &*module.functions {
        if (f.func_info_pc as usize) >= range_start && (f.func_info_pc as usize) < range_end {
            note_branch_target(f.func_info_pc as usize, &mut has_branch_target);
            mark_disp(
                f.func_info_pc as usize,
                &mut is_leader,
                &mut is_dispatch,
                &mut no_small_inherit,
                &mut ext_targets,
            );
        }
        if (f.entry_pc as usize) >= range_start && (f.entry_pc as usize) < range_end {
            note_branch_target(f.entry_pc as usize, &mut has_branch_target);
            mark_disp(
                f.entry_pc as usize,
                &mut is_leader,
                &mut is_dispatch,
                &mut no_small_inherit,
                &mut ext_targets,
            );
        }
    }
    for l in &*module.lambdas {
        if (l.entry_pc as usize) >= range_start && (l.entry_pc as usize) < range_end {
            note_branch_target(l.entry_pc as usize, &mut has_branch_target);
            mark_disp(
                l.entry_pc as usize,
                &mut is_leader,
                &mut is_dispatch,
                &mut no_small_inherit,
                &mut ext_targets,
            );
        }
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
            }
            | JumpTableDesc::LinearLiteral {
                targets, fail_pc, ..
            } => {
                if (*fail_pc as usize) >= range_start && (*fail_pc as usize) < range_end {
                    note_branch_target(*fail_pc as usize, &mut has_branch_target);
                    mark_disp(
                        *fail_pc as usize,
                        &mut is_leader,
                        &mut is_dispatch,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                for &t in &**targets {
                    if (t as usize) >= range_start && (t as usize) < range_end {
                        note_branch_target(t as usize, &mut has_branch_target);
                        mark_disp(
                            t as usize,
                            &mut is_leader,
                            &mut is_dispatch,
                            &mut no_small_inherit,
                            &mut ext_targets,
                        );
                    }
                }
            }
        }
    }

    for pc in range_start..range_end {
        let insn = module.insns[pc];
        let op = insn.op_byte();
        match op {
            x if x == Opcode::Jump as u8
                || x == Opcode::JumpIfSmallLt as u8
                || x == Opcode::JumpIfEq as u8
                || x == Opcode::BsJumpIfTailZero as u8
                || x == Opcode::RecvNextCursor as u8 =>
            {
                let t = insn.imm_u32() as usize;
                note_branch_target(t, &mut has_branch_target);
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    t,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::SelectValJump as u8
                || x == Opcode::BSelectVal as u8
                || x == Opcode::BSelectTupleArity as u8 =>
            {
                if let Some(jt) = module.jump_tables.get(insn.imm_u32() as usize) {
                    match jt {
                        JumpTableDesc::DenseInt {
                            targets, fail_pc, ..
                        }
                        | JumpTableDesc::SortedWord {
                            targets, fail_pc, ..
                        }
                        | JumpTableDesc::TupleArity {
                            targets, fail_pc, ..
                        }
                        | JumpTableDesc::LinearLiteral {
                            targets, fail_pc, ..
                        } => {
                            note_branch_target(*fail_pc as usize, &mut has_branch_target);
                            mark_disp(
                                *fail_pc as usize,
                                &mut is_leader,
                                &mut is_dispatch,
                                &mut no_small_inherit,
                                &mut ext_targets,
                            );
                            for &t in &**targets {
                                note_branch_target(t as usize, &mut has_branch_target);
                                mark_disp(
                                    t as usize,
                                    &mut is_leader,
                                    &mut is_dispatch,
                                    &mut no_small_inherit,
                                    &mut ext_targets,
                                );
                            }
                        }
                    }
                }
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_leader(pc + 1, &mut is_leader, &mut ext_targets);
            }
            x if x == Opcode::CallLocal as u8 || x == Opcode::BCall as u8 => {
                note_branch_target(insn.imm_u32() as usize, &mut has_branch_target);
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    insn.imm_u32() as usize,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                if pc + 1 < range_end {
                    call_ret_pcs_set.insert((pc + 1) as u32);
                }
            }
            x if x == Opcode::BCallOnly as u8 => {
                note_branch_target(insn.imm_u32() as usize, &mut has_branch_target);
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    insn.imm_u32() as usize,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                mark_leader(pc + 1, &mut is_leader, &mut ext_targets);
            }
            x if x == Opcode::BCallExt as u8
                || x == Opcode::BCallFun as u8
                || x == Opcode::BApply as u8 =>
            {
                note_branch_target(pc, &mut has_branch_target);
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    pc,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                if pc + 1 < range_end {
                    call_ret_pcs_set.insert((pc + 1) as u32);
                }
            }
            x if x == Opcode::BCallExtOnly as u8 => {
                note_branch_target(pc, &mut has_branch_target);
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    pc,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                mark_leader(pc + 1, &mut is_leader, &mut ext_targets);
            }
            x if x == Opcode::Return as u8 || x == Opcode::BReturn as u8 => {
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_leader(pc + 1, &mut is_leader, &mut ext_targets);
            }
            x if x == Opcode::BIsType as u8 => {
                note_branch_target(insn.imm_u32() as usize, &mut has_branch_target);
                mark_edge(
                    pc,
                    insn.imm_u32() as usize,
                    &mut is_leader,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                mark_edge(
                    pc,
                    pc + 1,
                    &mut is_leader,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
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
                note_branch_target(t, &mut has_branch_target);
                if t <= pc {
                    mark_disp(
                        t,
                        &mut is_leader,
                        &mut is_dispatch,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                } else {
                    mark_edge(
                        pc,
                        t,
                        &mut is_leader,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                mark_edge(
                    pc,
                    pc + 1,
                    &mut is_leader,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BIsTaggedTuple as u8 => {
                if let Some(d) = module.tagged_tuples.get(insn.imm_u32() as usize) {
                    note_branch_target(d.fail_pc as usize, &mut has_branch_target);
                    mark_edge(
                        pc,
                        d.fail_pc as usize,
                        &mut is_leader,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                mark_edge(
                    pc,
                    pc + 1,
                    &mut is_leader,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BBifCall as u8 => {
                if let Some(site) = module.bif_sites.get(insn.imm_u32() as usize)
                    && site.fail_pc != NO_FAIL_PC
                {
                    note_branch_target(site.fail_pc as usize, &mut has_branch_target);
                    mark_edge(
                        pc,
                        site.fail_pc as usize,
                        &mut is_leader,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                mark_edge(
                    pc,
                    pc + 1,
                    &mut is_leader,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BPutMapAssoc as u8
                || x == Opcode::BPutMapExact as u8
                || x == Opcode::BGetMapElements as u8
                || x == Opcode::BHasMapFields as u8 =>
            {
                if let Some(desc) = module.map_ops.get(insn.imm_u32() as usize)
                    && desc.fail_pc != NO_FAIL_PC
                {
                    note_branch_target(desc.fail_pc as usize, &mut has_branch_target);
                    mark_disp(
                        desc.fail_pc as usize,
                        &mut is_leader,
                        &mut is_dispatch,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BCatch as u8 || x == Opcode::BTry as u8 => {
                note_branch_target(insn.imm_u32() as usize, &mut has_branch_target);
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    insn.imm_u32() as usize,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BBsGetPos as u8 || x == Opcode::BBsSetPos as u8 => {
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BMakeFun3 as u8
                || x == Opcode::BCatchEnd as u8
                || x == Opcode::BTryEnd as u8
                || x == Opcode::BTryCase as u8
                || x == Opcode::BsStartMatch as u8
                || x == Opcode::BsGetU8 as u8
                || x == Opcode::BsGetU16Be as u8
                || x == Opcode::BsGetU32Be as u8
                || x == Opcode::BsGetBinaryReg as u8 =>
            {
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BBsStartMatch4 as u8 => {
                let pc24 = insn.target_pc24();
                if pc24 < BS_START_PC24_RESUME {
                    note_branch_target(pc24 as usize, &mut has_branch_target);
                    mark_disp(
                        pc24 as usize,
                        &mut is_leader,
                        &mut is_dispatch,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BBsGetU8 as u8
                || x == Opcode::BBsGetU16Be as u8
                || x == Opcode::BBsGetU32Be as u8 =>
            {
                note_branch_target(insn.target_pc24() as usize, &mut has_branch_target);
                mark_disp(
                    insn.target_pc24() as usize,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BBsTestTail as u8 => {
                if let Some(d) = module.bs_tails.get(insn.imm_u32() as usize) {
                    note_branch_target(d.fail_pc as usize, &mut has_branch_target);
                    mark_disp(
                        d.fail_pc as usize,
                        &mut is_leader,
                        &mut is_dispatch,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BBsGetBinary as u8 => {
                if let Some(d) = module.bs_binaries.get(insn.imm_u32() as usize)
                    && d.fail_pc != NO_FAIL_PC
                {
                    note_branch_target(d.fail_pc as usize, &mut has_branch_target);
                    mark_disp(
                        d.fail_pc as usize,
                        &mut is_leader,
                        &mut is_dispatch,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BBsGeneral as u8 => {
                if let Some(d) = module.bs_generals.get(insn.imm_u32() as usize)
                    && d.fail_pc != NO_FAIL_PC
                {
                    note_branch_target(d.fail_pc as usize, &mut has_branch_target);
                    mark_disp(
                        d.fail_pc as usize,
                        &mut is_leader,
                        &mut is_dispatch,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BBsCreateBin as u8 => {
                if let Some(d) = module.bs_creates.get(insn.imm_u32() as usize)
                    && d.fail_pc != NO_FAIL_PC
                {
                    note_branch_target(d.fail_pc as usize, &mut has_branch_target);
                    mark_disp(
                        d.fail_pc as usize,
                        &mut is_leader,
                        &mut is_dispatch,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BBsInitWritable as u8 || x == Opcode::BRecvMarker as u8 => {
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BNativeRecord as u8 => {
                if let Some(d) = module.native_record_ops.get(insn.imm_u32() as usize)
                    && d.fail_pc() != NO_FAIL_PC
                {
                    note_branch_target(d.fail_pc() as usize, &mut has_branch_target);
                    mark_disp(
                        d.fail_pc() as usize,
                        &mut is_leader,
                        &mut is_dispatch,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            x if x == Opcode::BFadd as u8
                || x == Opcode::BFsub as u8
                || x == Opcode::BFmul as u8
                || x == Opcode::BFdiv as u8 =>
            {
                let fpc = insn.imm_u32();
                if fpc != NO_FAIL_PC {
                    note_branch_target(fpc as usize, &mut has_branch_target);
                    mark_edge(
                        pc,
                        fpc as usize,
                        &mut is_leader,
                        &mut no_small_inherit,
                        &mut ext_targets,
                    );
                }
                mark_edge(
                    pc,
                    pc + 1,
                    &mut is_leader,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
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
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_leader(pc + 1, &mut is_leader, &mut ext_targets);
            }
            x if x == Opcode::BLoopRec as u8
                || x == Opcode::BLoopRecEnd as u8
                || x == Opcode::BWait as u8
                || x == Opcode::BWaitTimeout as u8
                || x == Opcode::BBeamSend as u8
                || x == Opcode::TrapYield as u8 =>
            {
                note_branch_target(insn.imm_u32() as usize, &mut has_branch_target);
                note_branch_target(pc, &mut has_branch_target);
                note_branch_target(pc + 1, &mut has_branch_target);
                mark_disp(
                    insn.imm_u32() as usize,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                mark_disp(
                    pc,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
                mark_disp(
                    pc + 1,
                    &mut is_leader,
                    &mut is_dispatch,
                    &mut no_small_inherit,
                    &mut ext_targets,
                );
            }
            _ => {}
        }
    }

    let fused_bs_runs = discover_fused_bs_runs(module, range_start, range_end, &has_branch_target);
    for (&start_pc, run) in &fused_bs_runs {
        for inner_pc in (start_pc + 1)..run.end_pc {
            let rel = inner_pc - range_start;
            is_leader[rel] = false;
            is_dispatch[rel] = false;
            no_small_inherit[rel] = false;
        }
        if run.end_pc < range_end {
            let end_rel = run.end_pc - range_start;
            if !has_branch_target[end_rel] {
                is_leader[end_rel] = false;
                is_dispatch[end_rel] = false;
                no_small_inherit[end_rel] = false;
            }
        }
    }
    // Also preserve forward `KnownRegType` across standalone `BBsGetBinary` fallthroughs when
    // `pc + 1` has no incoming branch (e.g. `get_tail` immediately after a fused header run).
    for pc in range_start..range_end {
        if module.insns[pc].op_byte() == Opcode::BBsGetBinary as u8 && pc + 1 < range_end {
            let next_rel = pc + 1 - range_start;
            if !has_branch_target[next_rel] {
                no_small_inherit[next_rel] = false;
            }
        }
        if module.insns[pc].op_byte() == Opcode::BBifCall as u8 && pc + 1 < range_end {
            let next_rel = pc + 1 - range_start;
            if !has_branch_target[next_rel]
                && detect_fused_erlang_float_bif(
                    module,
                    &has_branch_target,
                    range_start,
                    range_end,
                    pc,
                    float_atom_id,
                )
                .is_some()
            {
                is_leader[next_rel] = false;
                is_dispatch[next_rel] = false;
                no_small_inherit[next_rel] = false;
            }
        }
    }

    CfgRangeInfo {
        is_leader,
        has_branch_target,
        is_dispatch,
        no_small_inherit,
        call_ret_pcs: call_ret_pcs_set.into_iter().collect(),
        ext_targets: ext_targets.into_iter().collect(),
        fused_bs_runs,
    }
}

fn range_needs_fast_mod_ptrs(
    module: &CodeModule,
    range_start: usize,
    range_end: usize,
    fast_by_entry_pc: &HashMap<u32, (usize, u8, Option<PureBaseClause>)>,
    frozen_atom_limit: Option<u32>,
) -> bool {
    if module
        .root_literals
        .iter()
        .any(|&w| !is_inlinable_lit(w, frozen_atom_limit))
    {
        return true;
    }
    for &insn in &module.insns[range_start..range_end] {
        let op = insn.op_byte();
        if op == Opcode::BCallExt as u8
            || op == Opcode::BCallExtOnly as u8
            || op == Opcode::BMakeFun3 as u8
            || op == Opcode::BCallFun as u8
        {
            return true;
        }
        if op == Opcode::BCall as u8 && !fast_by_entry_pc.contains_key(&insn.imm_u32()) {
            return true;
        }
    }
    false
}

pub(crate) type FastCalleeMap = HashMap<u32, (FuncRef, u8, Option<PureBaseClause>)>;

#[allow(clippy::too_many_arguments)]
pub(crate) fn lower_pc_range_with_sandbox(
    bx: &mut FunctionBuilder<'_>,
    module: &CodeModule,
    range_start: usize,
    range_end: usize,
    fast_by_entry_pc: &HashMap<u32, (usize, u8, Option<PureBaseClause>)>,
    fast_func_spec: Option<(u32, u8)>,
    predeclared_fast_callees: Option<FastCalleeMap>,
    predeclared_closed_ext: Option<ClosedExtCalleeMap>,
    frozen_atom_limit: Option<u32>,
    float_atom_id: Option<u32>,
    phash2_atom_id: Option<u32>,
    atoms: Option<&AtomTable>,
    literal_words: Option<&[RawWord]>,
    entry_call_conv: CallConv,
    preemption_enabled: bool,
    sandbox_surface: dreamvm_core_code::SandboxSurface,
) -> (usize, usize) {
    let lit_words: &[RawWord] = literal_words.unwrap_or(&module.literal_pool[..]);
    let (pinned_x_count, uses_floats) =
        scan_unit_reg_needs(module, range_start, range_end, float_atom_id);

    let mut sig_h = Signature::new(entry_call_conv);
    sig_h.params.push(AbiParam::new(types::I64));
    sig_h.params.push(AbiParam::new(types::I64));
    sig_h.params.push(AbiParam::new(types::I64));
    sig_h.params.push(AbiParam::new(types::I64));
    sig_h.returns.push(AbiParam::new(types::I64));
    let sig_helper = bx.import_signature(sig_h);

    let sig_ent = make_entry_call_sig(entry_call_conv);
    let sig_entry_ref = bx.import_signature(sig_ent);

    let sig_fast_ref = bx.import_signature(make_fast_call_sig());

    let fast_callees = if let Some(pre) = predeclared_fast_callees {
        pre
    } else {
        let mut fc = HashMap::with_capacity(fast_by_entry_pc.len());
        for (&entry_pc, &(callee_idx, callee_arity, base_clause)) in fast_by_entry_pc {
            let user_ref = bx
                .func
                .declare_imported_user_function(UserExternalName::new(
                    FAST_USER_NS,
                    callee_idx as u32,
                ));
            let fref = bx.import_function(ExtFuncData {
                name: ExternalName::User(user_ref),
                signature: sig_fast_ref,
                colocated: true,
                patchable: false,
            });
            fc.insert(entry_pc, (fref, callee_arity, base_clause));
        }
        fc
    };

    let entry_blk = bx.create_block();
    bx.append_block_params_for_function_params(entry_blk);
    bx.switch_to_block(entry_blk);

    let val_actor = bx.block_params(entry_blk)[0];
    let val_ctx = bx.block_params(entry_blk)[1];

    let var_young_top = bx.declare_var(types::I32);
    let var_y_top = bx.declare_var(types::I32);
    let var_reds = bx.declare_var(types::I32);
    let var_disp_pc = bx.declare_var(types::I32);
    let var_x = core::array::from_fn(|_| bx.declare_var(types::I64));
    let var_fr = core::array::from_fn(|_| bx.declare_var(types::F64));
    let var_loop_f64 = core::array::from_fn(|_| bx.declare_var(types::F64));

    let CfgRangeInfo {
        is_leader,
        has_branch_target,
        is_dispatch,
        no_small_inherit,
        call_ret_pcs,
        ext_targets,
        fused_bs_runs,
    } = discover_cfg_range(
        module,
        range_start,
        range_end,
        fast_func_spec.map(|(ep, _)| ep),
        float_atom_id,
    );
    let range_len = range_end.saturating_sub(range_start);
    let is_whole_module = range_start == 0 && range_end == module.insns.len();

    let lit_shapes = discover_lit_flatmap_shapes(module, lit_words, frozen_atom_limit);
    let block_lit_shape_hints = discover_block_lit_shapes(
        module,
        range_start,
        range_end,
        &is_leader,
        &lit_shapes,
        frozen_atom_limit,
        atoms,
    );

    let mut tier2_plans: HashMap<usize, Tier2LoopPlan> = HashMap::new();
    let mut tier2_entry_plans: HashMap<usize, Tier2EntryTypePlan> = HashMap::new();
    for (func_idx, fd) in module.functions.iter().enumerate() {
        let Some((fs, fe)) = module.function_pc_range(func_idx) else {
            continue;
        };
        if fs < range_start || fe > range_end {
            continue;
        }
        if let Some((f_ep, _)) = fast_func_spec
            && fd.entry_pc != f_ep
        {
            continue;
        }
        if let Some(plan) = discover_tier2_self_loop(
            module,
            fd,
            fs,
            fe,
            pinned_x_count,
            float_atom_id,
            &has_branch_target,
            range_start,
            range_end,
            atoms,
            lit_words,
        ) {
            tier2_plans.insert(plan.entry_pc, plan);
        } else if let Some(entry_plan) =
            discover_tier2_entry_type_plan(module, fd, fs, fe, pinned_x_count, atoms, lit_words)
        {
            tier2_entry_plans.insert(entry_plan.entry_pc, entry_plan);
        }
    }

    let mut block_at = vec![None; range_len];
    for rel in 0..range_len {
        if is_leader[rel] {
            block_at[rel] = Some(bx.create_block());
        }
    }

    let dispatch_blk = bx.create_block();
    let breturn_dispatch_blk = bx.create_block();
    bx.append_block_param(breturn_dispatch_blk, types::I32);
    let out_of_range_switch_blk = bx.create_block();
    bx.append_block_param(out_of_range_switch_blk, types::I32);
    let fault_bad_pc_blk = bx.create_block();
    let fault_bad_insn_blk = bx.create_block();
    let interpret_blk = bx.create_block();
    let mut ext_target_blks = HashMap::with_capacity(ext_targets.len());
    for tpc in ext_targets {
        ext_target_blks.insert(tpc, bx.create_block());
    }

    if uses_floats || !tier2_plans.is_empty() {
        let zero_f64 = bx.ins().f64const(0.0);
        for &vf in &var_fr {
            bx.def_var(vf, zero_f64);
        }
        for &vlf in &var_loop_f64 {
            bx.def_var(vlf, zero_f64);
        }
    }

    let val_self_mod32 = bx.ins().load(
        types::I32,
        MemFlags::trusted(),
        val_ctx,
        OFF_CTX_ACTIVE_MOD_ID,
    );

    let mode = if let Some((fast_ep, fast_arity)) = fast_func_spec {
        let packed_tops = bx.block_params(entry_blk)[2];
        let packed_reds_ncd = bx.block_params(entry_blk)[3];
        let in_x0 = bx.block_params(entry_blk)[4];
        let in_x1 = bx.block_params(entry_blk)[5];

        let init_ytop = bx.ins().ireduce(types::I32, packed_tops);
        let top_hi = bx.ins().ushr_imm(packed_tops, 32);
        let init_y_stack_top = bx.ins().ireduce(types::I32, top_hi);
        let init_reds = bx.ins().ireduce(types::I32, packed_reds_ncd);
        let ncd_hi = bx.ins().ushr_imm(packed_reds_ncd, 32);
        let val_ncd = bx.ins().ireduce(types::I32, ncd_hi);
        let init_pc = bx.ins().iconst(types::I32, fast_ep as i64);

        bx.def_var(var_young_top, init_ytop);
        bx.def_var(var_y_top, init_y_stack_top);
        bx.def_var(var_reds, init_reds);
        bx.def_var(var_disp_pc, init_pc);
        bx.def_var(var_x[0], in_x0);
        if pinned_x_count >= 2 {
            if fast_arity >= 2 {
                bx.def_var(var_x[1], in_x1);
            } else {
                let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                bx.def_var(var_x[1], nil_v);
            }
        }
        let live_inline = (fast_arity as usize).min(pinned_x_count);
        for (i, &vx) in var_x.iter().enumerate().take(pinned_x_count).skip(2) {
            if i < live_inline {
                let xw = bx.ins().load(
                    types::I64,
                    MemFlags::trusted(),
                    val_actor,
                    OFF_ACTOR_X0 + (i as i32) * 8,
                );
                bx.def_var(vx, xw);
            } else {
                let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                bx.def_var(vx, nil_v);
            }
        }
        if module.x_regs_needed > INLINE_X_REGS as u32 {
            let cur_xw = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), val_ctx, OFF_CTX_X_WINDOW);
            let need_xw = bx.ins().iconst(types::I64, i64::from(module.x_regs_needed));
            let next_xw = bx.ins().umax(cur_xw, need_xw);
            bx.ins()
                .store(MemFlags::trusted(), next_xw, val_ctx, OFF_CTX_X_WINDOW);
        }
        // Resolve active module view pointers once in `entry_blk` only when this `FastFunc`
        // actually accesses compound `SPACE_LITERAL` roots, `ExportIC`s, intra-module slot
        // arrays, or closures (`fun_entry_id`). Pure compute `FastFunc`s emit 0 extra ops.
        let mod_ptrs = if range_needs_fast_mod_ptrs(
            module,
            range_start,
            range_end,
            fast_by_entry_pc,
            frozen_atom_limit,
        ) {
            let cur_mod32 = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                val_ctx,
                OFF_CTX_ACTIVE_MOD_ID,
            );
            let cur_mod64 = bx.ins().uextend(types::I64, cur_mod32);
            let views_len = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                val_ctx,
                OFF_CTX_MOD_VIEWS_LEN,
            );
            let in_vw = bx.ins().icmp(IntCC::UnsignedLessThan, cur_mod64, views_len);
            let from_vw_blk = bx.create_block();
            let from_ctx_blk = bx.create_block();
            let ptrs_ready_blk = bx.create_block();
            bx.append_block_param(ptrs_ready_blk, types::I64);
            bx.append_block_param(ptrs_ready_blk, types::I64);
            bx.append_block_param(ptrs_ready_blk, types::I64);
            bx.append_block_param(ptrs_ready_blk, types::I64);
            bx.append_block_param(ptrs_ready_blk, types::I32);
            bx.ins().brif(in_vw, from_vw_blk, &[], from_ctx_blk, &[]);

            bx.switch_to_block(from_vw_blk);
            let views_base = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                val_ctx,
                OFF_CTX_MOD_VIEWS_PTR,
            );
            let v_off = bx.ins().imul_imm(cur_mod64, SIZE_JIT_MOD_VIEW as i64);
            let v_ptr = bx.ins().iadd(views_base, v_off);
            let v_rl = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), v_ptr, OFF_MV_ROOT_LITS);
            let v_eic = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), v_ptr, OFF_MV_EXPORT_ICS);
            let v_fjs = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                v_ptr,
                OFF_MV_FUNC_JIT_SLOTS,
            );
            let v_ffs = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                v_ptr,
                OFF_MV_FAST_FUNC_SLOTS,
            );
            let v_fe64 = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), v_ptr, OFF_MV_FUN_ENTRY_ID);
            let v_fe32 = bx.ins().ireduce(types::I32, v_fe64);
            bx.ins().jump(
                ptrs_ready_blk,
                &[
                    BlockArg::Value(v_rl),
                    BlockArg::Value(v_eic),
                    BlockArg::Value(v_fjs),
                    BlockArg::Value(v_ffs),
                    BlockArg::Value(v_fe32),
                ],
            );

            bx.switch_to_block(from_ctx_blk);
            let c_rl = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                val_ctx,
                OFF_CTX_ROOT_LITS_PTR,
            );
            let c_eic = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                val_ctx,
                OFF_CTX_EXPORT_ICS_PTR,
            );
            let c_fjs = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                val_ctx,
                OFF_CTX_FUNC_JIT_SLOTS_PTR,
            );
            let c_ffs = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                val_ctx,
                OFF_CTX_FAST_FUNC_SLOTS_PTR,
            );
            let c_fe32 = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                val_ctx,
                OFF_CTX_FUN_ENTRY_ID,
            );
            bx.ins().jump(
                ptrs_ready_blk,
                &[
                    BlockArg::Value(c_rl),
                    BlockArg::Value(c_eic),
                    BlockArg::Value(c_fjs),
                    BlockArg::Value(c_ffs),
                    BlockArg::Value(c_fe32),
                ],
            );

            bx.switch_to_block(ptrs_ready_blk);
            let params = bx.block_params(ptrs_ready_blk);
            Some(FastModPtrs {
                root_lits_ptr: params[0],
                export_ics_ptr: params[1],
                func_slots_ptr: params[2],
                fast_func_slots_ptr: params[3],
                fun_entry_id32: params[4],
            })
        } else {
            None
        };
        let start_blk = block_at
            .get((fast_ep as usize).saturating_sub(range_start))
            .and_then(|&b| b)
            .unwrap_or(fault_bad_pc_blk);
        bx.ins().jump(start_blk, &[]);

        bx.switch_to_block(dispatch_blk);
        bx.ins().jump(fault_bad_pc_blk, &[]);
        bx.switch_to_block(breturn_dispatch_blk);
        bx.ins().jump(fault_bad_pc_blk, &[]);

        LowerMode::FastFunc {
            entry_pc: fast_ep,
            val_ncd,
            mod_ptrs,
        }
    } else {
        let init_ytop = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            val_actor,
            OFF_ACTOR_YOUNG_TOP,
        );
        let init_y_stack_top =
            bx.ins()
                .load(types::I32, MemFlags::trusted(), val_actor, OFF_ACTOR_Y_TOP);
        let init_reds = bx
            .ins()
            .load(types::I32, MemFlags::trusted(), val_actor, OFF_ACTOR_REDS);
        let init_pc = bx
            .ins()
            .load(types::I32, MemFlags::trusted(), val_actor, OFF_ACTOR_PC);
        bx.def_var(var_young_top, init_ytop);
        bx.def_var(var_y_top, init_y_stack_top);
        bx.def_var(var_reds, init_reds);
        bx.def_var(var_disp_pc, init_pc);
        for (i, &vx) in var_x.iter().enumerate().take(pinned_x_count) {
            let xw = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                val_actor,
                OFF_ACTOR_X0 + (i as i32) * 8,
            );
            bx.def_var(vx, xw);
        }

        if preemption_enabled {
            let entry_yield_blk = bx.create_block();
            let reds_zero = bx.ins().icmp_imm(IntCC::Equal, init_reds, 0);
            bx.ins()
                .brif(reds_zero, entry_yield_blk, &[], dispatch_blk, &[]);

            bx.switch_to_block(entry_yield_blk);
            let k_yield = bx.ins().iconst(types::I64, RAW_KIND_YIELD as i64);
            let z64 = bx.ins().iconst(types::I64, 0);
            bx.ins().return_(&[k_yield, z64]);
        } else {
            bx.ins().jump(dispatch_blk, &[]);
        }

        bx.switch_to_block(dispatch_blk);
        if range_len == 0 {
            bx.ins().jump(fault_bad_pc_blk, &[]);
        } else if is_whole_module {
            let disp_pc_val = bx.use_var(var_disp_pc);
            let default_call = bx.func.dfg.block_call(fault_bad_pc_blk, &[]);
            let mut table_calls = Vec::with_capacity(range_len);
            for rel in 0..range_len {
                let b = if is_dispatch[rel] {
                    block_at[rel].unwrap_or(fault_bad_pc_blk)
                } else {
                    interpret_blk
                };
                table_calls.push(bx.func.dfg.block_call(b, &[]));
            }
            let jt_data = JumpTableData::new(default_call, &table_calls);
            let jt = bx.create_jump_table(jt_data);
            bx.ins().br_table(disp_pc_val, jt);
        } else {
            let disp_pc_val = bx.use_var(var_disp_pc);
            let rel_pc = bx.ins().iadd_imm(disp_pc_val, -(range_start as i64));
            let in_range = bx
                .ins()
                .icmp_imm(IntCC::UnsignedLessThan, rel_pc, range_len as i64);
            let local_tbl_blk = bx.create_block();
            bx.ins().brif(
                in_range,
                local_tbl_blk,
                &[],
                out_of_range_switch_blk,
                &[BlockArg::Value(disp_pc_val)],
            );

            bx.switch_to_block(local_tbl_blk);
            let default_call = bx.func.dfg.block_call(fault_bad_pc_blk, &[]);
            let mut table_calls = Vec::with_capacity(range_len);
            for rel in 0..range_len {
                let b = if is_dispatch[rel] {
                    block_at[rel].unwrap_or(fault_bad_pc_blk)
                } else {
                    interpret_blk
                };
                table_calls.push(bx.func.dfg.block_call(b, &[]));
            }
            let jt_data = JumpTableData::new(default_call, &table_calls);
            let jt = bx.create_jump_table(jt_data);
            bx.ins().br_table(rel_pc, jt);
        }

        bx.switch_to_block(breturn_dispatch_blk);
        let bret_pc32 = bx.block_params(breturn_dispatch_blk)[0];
        if call_ret_pcs.len() <= 4 {
            for &rpc in &call_ret_pcs {
                let rel = (rpc as usize) - range_start;
                if let Some(tblk) = block_at[rel] {
                    let next_chk = bx.create_block();
                    let eq = bx.ins().icmp_imm(IntCC::Equal, bret_pc32, rpc as i64);
                    bx.ins().brif(eq, tblk, &[], next_chk, &[]);
                    bx.switch_to_block(next_chk);
                }
            }
            if is_whole_module {
                bx.def_var(var_disp_pc, bret_pc32);
                bx.ins().jump(dispatch_blk, &[]);
            } else {
                bx.ins()
                    .jump(out_of_range_switch_blk, &[BlockArg::Value(bret_pc32)]);
            }
        } else {
            bx.def_var(var_disp_pc, bret_pc32);
            bx.ins().jump(dispatch_blk, &[]);
        }

        LowerMode::Entry
    };

    let closed_ext_callees = predeclared_closed_ext.unwrap_or_default();
    let mut st = LowerState {
        module,
        lit_words,
        float_atom_id,
        phash2_atom_id,
        mode,
        frozen_atom_limit,
        range_start,
        range_end,
        pinned_x_count,
        preemption_enabled,
        sandbox_surface,
        val_actor,
        val_ctx,
        val_self_mod32,
        sig_helper,
        sig_entry_ref,
        sig_fast_ref,
        fast_callees,
        closed_ext_callees,
        var_young_top,
        var_y_top,
        var_reds,
        var_disp_pc,
        var_x,
        var_fr,
        var_loop_f64,
        is_leader,
        has_branch_target,
        fused_bs_runs,
        block_at,
        dispatch_blk,
        breturn_dispatch_blk,
        out_of_range_switch_blk,
        ext_target_blks,
        fault_bad_pc_blk,
        fault_bad_insn_blk,
        block_verified_slack: 0,
        cur_block_rel: 0,
        lit_shapes,
        block_lit_shape_hints,
        hoisted_flat_maps: [None; TRACKED_X_REGS],
        known_x: [KnownRegType::Unknown; TRACKED_X_REGS],
        known_y: [KnownRegType::Unknown; TRACKED_Y_REGS],
        x_unboxed_fr: [None; 6],
        active_tier2: None,
        reentry_preheader_blks: HashMap::new(),
        skip_next_pc: false,
        block_types_in: vec![None; range_len],
        no_type_inherit: no_small_inherit,
        inline_fast_ops: 0,
        helper_callouts_emitted: 0,
    };

    bx.switch_to_block(out_of_range_switch_blk);
    let sw_pc32 = bx.block_params(out_of_range_switch_blk)[0];
    st.emit_sync_to_actor(bx, None);
    bx.ins().store(
        MemFlags::trusted(),
        val_self_mod32,
        val_ctx,
        OFF_CTX_ACTIVE_MOD_ID,
    );
    bx.ins()
        .store(MemFlags::trusted(), sw_pc32, val_actor, OFF_ACTOR_PC);
    let k_sw = bx.ins().iconst(types::I64, RAW_KIND_MODULE_SWITCH as i64);
    let sw_pc64 = bx.ins().uextend(types::I64, sw_pc32);
    st.emit_turn_exit(bx, k_sw, sw_pc64);

    bx.switch_to_block(fault_bad_pc_blk);
    st.emit_sync_to_actor(bx, None);
    let k_fault = bx.ins().iconst(types::I64, RAW_KIND_FAULT as i64);
    let c_bad_pc = bx.ins().iconst(types::I64, FAULT_BAD_PC as i64);
    st.emit_turn_exit(bx, k_fault, c_bad_pc);

    bx.switch_to_block(fault_bad_insn_blk);
    st.emit_sync_to_actor(bx, None);
    let k_fault = bx.ins().iconst(types::I64, RAW_KIND_FAULT as i64);
    let c_bad_insn = bx.ins().iconst(types::I64, FAULT_BAD_INSN as i64);
    st.emit_turn_exit(bx, k_fault, c_bad_insn);

    // An instruction that is not a native entry point hands the turn back to the
    // interpreter at that pc, unchanged, instead of faulting the process.
    bx.switch_to_block(interpret_blk);
    st.emit_sync_to_actor(bx, None);
    let interp_pc32 = bx.use_var(var_disp_pc);
    bx.ins().store(
        MemFlags::trusted(),
        val_self_mod32,
        val_ctx,
        OFF_CTX_ACTIVE_MOD_ID,
    );
    bx.ins()
        .store(MemFlags::trusted(), interp_pc32, val_actor, OFF_ACTOR_PC);
    let k_interp = bx.ins().iconst(types::I64, RAW_KIND_INTERPRET as i64);
    let interp_pc64 = bx.ins().uextend(types::I64, interp_pc32);
    st.emit_turn_exit(bx, k_interp, interp_pc64);

    for (&tpc, &blk) in &st.ext_target_blks {
        bx.switch_to_block(blk);
        let t32 = bx.ins().iconst(types::I32, tpc as i64);
        bx.ins()
            .jump(st.out_of_range_switch_blk, &[BlockArg::Value(t32)]);
    }

    let mut block_terminated = true;
    let mut pc = range_start;
    while pc < range_end {
        if st.skip_next_pc {
            st.skip_next_pc = false;
            pc += 1;
            continue;
        }
        let rel = pc - range_start;
        if let Some(b) = st.block_at[rel] {
            if !block_terminated {
                let cur_types = st.known_x;
                st.propagate_types_to(pc as u32, &cur_types);
                bx.ins().jump(b, &[]);
            }
            bx.switch_to_block(b);
            st.cur_block_rel = rel;
            st.block_verified_slack = 0;
            st.hoisted_flat_maps = [None; TRACKED_X_REGS];
            st.known_y = [KnownRegType::Unknown; TRACKED_Y_REGS];
            st.x_unboxed_fr = [None; 6];
            st.known_x = if st.no_type_inherit[rel] {
                [KnownRegType::Unknown; TRACKED_X_REGS]
            } else {
                st.block_types_in[rel].unwrap_or([KnownRegType::Unknown; TRACKED_X_REGS])
            };
            if let Some(plan) = tier2_plans.get(&pc).cloned() {
                bx.set_srcloc(SourceLoc::new(pc as u32));
                st.emit_tier2_self_loop_clone(bx, plan);
            } else if let Some(entry_plan) = tier2_entry_plans.get(&pc).cloned() {
                bx.set_srcloc(SourceLoc::new(pc as u32));
                st.emit_tier2_entry_type_clone(bx, entry_plan);
            }
        } else if block_terminated {
            // Unreachable non-leader instruction after an unconditional terminator.
            let dead_blk = bx.create_block();
            bx.switch_to_block(dead_blk);
            st.block_verified_slack = 0;
            st.hoisted_flat_maps = [None; TRACKED_X_REGS];
            st.known_x = [KnownRegType::Unknown; TRACKED_X_REGS];
            st.known_y = [KnownRegType::Unknown; TRACKED_Y_REGS];
            st.x_unboxed_fr = [None; 6];
        }
        bx.set_srcloc(SourceLoc::new(pc as u32));
        if let Some(run) = st.fused_bs_runs.get(&pc).cloned() {
            let end_pc = run.end_pc;
            block_terminated = st.emit_fused_bs_run(bx, pc, &run);
            pc = end_pc;
        } else {
            let insn = module.insns[pc];
            block_terminated = st.lower_insn(bx, pc, insn);
            pc += 1;
        }
    }
    bx.set_srcloc(SourceLoc::default());

    if !block_terminated {
        if range_end < module.insns.len() {
            let end_pc32 = bx.ins().iconst(types::I32, range_end as i64);
            bx.ins()
                .jump(st.out_of_range_switch_blk, &[BlockArg::Value(end_pc32)]);
        } else {
            bx.ins().jump(st.fault_bad_pc_blk, &[]);
        }
    }

    bx.seal_all_blocks();
    (st.inline_fast_ops, st.helper_callouts_emitted)
}

impl<'m> LowerState<'m> {
    #[inline]
    fn is_fast_func(&self) -> bool {
        matches!(self.mode, LowerMode::FastFunc { .. })
    }

    #[inline]
    fn emit_turn_exit(&self, bx: &mut FunctionBuilder<'_>, kind_val: Value, payload_val: Value) {
        match self.mode {
            LowerMode::Entry => {
                bx.ins().return_(&[kind_val, payload_val]);
            }
            LowerMode::FastFunc { .. } => {
                bx.ins().store(
                    MemFlags::trusted(),
                    kind_val,
                    self.val_ctx,
                    OFF_CTX_EXIT_KIND,
                );
                bx.ins().store(
                    MemFlags::trusted(),
                    payload_val,
                    self.val_ctx,
                    OFF_CTX_EXIT_PAYLOAD,
                );
                let sent = bx.ins().iconst(types::I64, SENTINEL_EXIT_TURN as i64);
                let z32 = bx.ins().iconst(types::I32, 0);
                bx.ins().return_(&[sent, z32, z32, z32]);
            }
        }
    }

    #[inline]
    fn current_ncd(&self, bx: &mut FunctionBuilder<'_>) -> Value {
        match self.mode {
            LowerMode::Entry => bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_NATIVE_CALL_DEPTH,
            ),
            LowerMode::FastFunc { val_ncd, .. } => val_ncd,
        }
    }

    #[inline]
    fn load_cur_root_lits_ptr(&self, bx: &mut FunctionBuilder<'_>) -> Value {
        match self.mode {
            LowerMode::Entry => bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_ROOT_LITS_PTR,
            ),
            LowerMode::FastFunc { mod_ptrs, .. } => {
                mod_ptrs
                    .expect("FastModPtrs resolved when compound root literals exist")
                    .root_lits_ptr
            }
        }
    }

    #[inline]
    fn load_cur_fun_entry_id32(&self, bx: &mut FunctionBuilder<'_>) -> Value {
        match self.mode {
            LowerMode::Entry => bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_FUN_ENTRY_ID,
            ),
            LowerMode::FastFunc { mod_ptrs, .. } => {
                mod_ptrs
                    .expect("FastModPtrs resolved when MakeFun3/CallFun present")
                    .fun_entry_id32
            }
        }
    }

    fn load_cur_export_ics_ptr(&self, bx: &mut FunctionBuilder<'_>) -> Value {
        if self.module.export_ics.is_empty() {
            return bx.ins().iconst(types::I64, 0);
        }
        match self.mode {
            LowerMode::Entry => bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_EXPORT_ICS_PTR,
            ),
            LowerMode::FastFunc { mod_ptrs, .. } => {
                mod_ptrs
                    .expect("FastModPtrs resolved when BCallExt present")
                    .export_ics_ptr
            }
        }
    }

    fn load_cur_func_slots_ptr(&self, bx: &mut FunctionBuilder<'_>) -> Value {
        if self.module.func_jit_slots().is_empty() {
            return bx.ins().iconst(types::I64, 0);
        }
        match self.mode {
            LowerMode::Entry => bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_FUNC_JIT_SLOTS_PTR,
            ),
            LowerMode::FastFunc { mod_ptrs, .. } => {
                mod_ptrs
                    .expect("FastModPtrs resolved when slot BCall present")
                    .func_slots_ptr
            }
        }
    }

    fn load_cur_fast_func_slots_ptr(&self, bx: &mut FunctionBuilder<'_>) -> Value {
        if self.module.fast_jit_slots_len() == 0 {
            return bx.ins().iconst(types::I64, 0);
        }
        match self.mode {
            LowerMode::Entry => bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_FAST_FUNC_SLOTS_PTR,
            ),
            LowerMode::FastFunc { mod_ptrs, .. } => {
                mod_ptrs
                    .expect("FastModPtrs resolved when slot BCall present")
                    .fast_func_slots_ptr
            }
        }
    }

    #[inline]
    fn target_block(&self, target_pc: u32) -> Block {
        let t = target_pc as usize;
        if t >= self.range_start && t < self.range_end {
            return self.block_at[t - self.range_start].unwrap_or(self.fault_bad_pc_blk);
        }
        self.ext_target_blks
            .get(&target_pc)
            .copied()
            .unwrap_or(self.fault_bad_pc_blk)
    }

    #[inline]
    fn in_range(&self, target_pc: u32) -> bool {
        let t = target_pc as usize;
        t >= self.range_start && t < self.range_end
    }

    #[inline]
    fn op_const_small(&self, op: Op16) -> Option<i64> {
        match op.kind() {
            Op16::KIND_SMALL14 => Some(op.as_signed_i14()),
            Op16::KIND_LIT14 => self
                .module
                .root_literals
                .get(op.payload_u16() as usize)
                .and_then(|w| w.as_small()),
            _ => None,
        }
    }

    #[inline]
    fn op_known_type(&self, op: Op16) -> KnownRegType {
        match op.kind() {
            Op16::KIND_SMALL14 => KnownRegType::SmallI61,
            Op16::KIND_LIT14 => self
                .module
                .root_literals
                .get(op.payload_u16() as usize)
                .copied()
                .map_or(KnownRegType::Unknown, |w| {
                    KnownRegType::from_literal_word(self.lit_words, w)
                }),
            Op16::KIND_X => {
                let idx = (op.payload_u16() as usize) & (MAX_X_REGS - 1);
                let mut ty = self
                    .known_x
                    .get(idx)
                    .copied()
                    .unwrap_or(KnownRegType::Unknown);
                if idx < 6
                    && let Some(t2) = &self.active_tier2
                {
                    if ((t2.plan.float_mask | t2.plan.temp_float_mask) & (1u8 << idx)) != 0 {
                        return KnownRegType::FiniteFloat;
                    }
                    if (t2.plan.small_mask & (1u8 << idx)) != 0 {
                        ty = ty.refine(KnownRegType::SmallI61);
                    }
                }
                ty
            }
            Op16::KIND_Y => {
                let idx = op.payload_u16() as usize;
                self.known_y
                    .get(idx)
                    .copied()
                    .unwrap_or(KnownRegType::Unknown)
            }
            _ => KnownRegType::Unknown,
        }
    }

    #[inline]
    fn op_is_known_small(&self, op: Op16) -> bool {
        self.op_known_type(op).is_small()
    }

    #[inline]
    fn op_is_known_immediate(&self, op: Op16) -> bool {
        if self.op_known_type(op).is_immediate() {
            return true;
        }
        op.kind() == Op16::KIND_LIT14
            && self
                .module
                .root_literals
                .get(op.payload_u16() as usize)
                .is_some_and(|w| (w.0 & 7) < 2)
    }

    #[inline]
    fn set_x_type(&mut self, idx: usize, ty: KnownRegType) {
        if let Some(slot) = self.known_x.get_mut(idx) {
            *slot = ty;
        }
    }

    #[inline]
    fn set_reg16_type(&mut self, reg: Reg16, ty: KnownRegType) {
        if !reg.is_y() {
            self.set_x_type(reg.index(), ty);
        } else if let Some(slot) = self.known_y.get_mut(reg.index()) {
            *slot = ty;
        }
    }

    #[inline]
    fn reg16_known_type(&self, reg: Reg16) -> KnownRegType {
        if !reg.is_y() {
            self.known_x
                .get(reg.index())
                .copied()
                .unwrap_or(KnownRegType::Unknown)
        } else {
            self.known_y
                .get(reg.index())
                .copied()
                .unwrap_or(KnownRegType::Unknown)
        }
    }

    #[inline]
    fn set_x_small(&mut self, idx: usize, known: bool) {
        self.set_x_type(
            idx,
            if known {
                KnownRegType::SmallI61
            } else {
                KnownRegType::Unknown
            },
        );
    }

    #[inline]
    fn set_reg16_small(&mut self, reg: Reg16, known: bool) {
        self.set_reg16_type(
            reg,
            if known {
                KnownRegType::SmallI61
            } else {
                KnownRegType::Unknown
            },
        );
    }

    #[inline]
    fn apply_op_hint(&mut self, op: Op16, hint: RegTypeHint) {
        let fact = KnownRegType::from_hint(hint);
        if fact == KnownRegType::Unknown {
            return;
        }
        match op.kind() {
            Op16::KIND_X => {
                let idx = (op.payload_u16() as usize) & (MAX_X_REGS - 1);
                if let Some(slot) = self.known_x.get_mut(idx) {
                    *slot = slot.refine(fact);
                }
            }
            Op16::KIND_Y => {
                let idx = op.payload_u16() as usize;
                if let Some(slot) = self.known_y.get_mut(idx) {
                    *slot = slot.refine(fact);
                }
            }
            _ => {}
        }
    }

    fn apply_insn_hints(&mut self, pc: usize, insn: Insn) {
        let Some(&hints) = self.module.insn_type_hints.get(pc) else {
            return;
        };
        if hints.a == RegTypeHint::UNKNOWN && hints.b == RegTypeHint::UNKNOWN {
            return;
        }
        let op = insn.op_byte();
        match op {
            x if x == Opcode::BMove as u8
                || x == Opcode::BGetHd as u8
                || x == Opcode::BGetTl as u8
                || x == Opcode::BGetTupleElem as u8
                || x == Opcode::BFconv as u8
                || x == Opcode::BFload as u8
                || x == Opcode::BNeg as u8
                || x == Opcode::BBnot as u8
                || x == Opcode::BBsStartMatch4 as u8 =>
            {
                self.apply_op_hint(insn.op_b16(), hints.a);
            }
            x if x == Opcode::BIsType as u8
                || x == Opcode::BTestArity as u8
                || x == Opcode::BIsTaggedTuple as u8
                || x == Opcode::BSelectVal as u8
                || x == Opcode::BSelectTupleArity as u8
                || x == Opcode::BGetList as u8
                || x == Opcode::BGetMapElements as u8
                || x == Opcode::BHasMapFields as u8
                || x == Opcode::BBsTestTail as u8 =>
            {
                self.apply_op_hint(insn.op_a16(), hints.a);
            }
            x if x == Opcode::BIsLt as u8
                || x == Opcode::BIsGe as u8
                || x == Opcode::BIsEqExact as u8
                || x == Opcode::BIsNeExact as u8
                || x == Opcode::BIsEq as u8
                || x == Opcode::BIsNe as u8 =>
            {
                self.apply_op_hint(insn.op_a16(), hints.a);
                self.apply_op_hint(insn.op_b16(), hints.b);
            }
            x if x == Opcode::BPutList as u8
                || x == Opcode::BAdd as u8
                || x == Opcode::BSub as u8
                || x == Opcode::BMul as u8
                || x == Opcode::BDiv as u8
                || x == Opcode::BRem as u8
                || x == Opcode::BBand as u8
                || x == Opcode::BBor as u8
                || x == Opcode::BBxor as u8
                || x == Opcode::BBsl as u8
                || x == Opcode::BBsr as u8 =>
            {
                self.apply_op_hint(insn.op_b16(), hints.a);
                self.apply_op_hint(insn.op_c16(), hints.b);
            }
            x if x == Opcode::BBifCall as u8 => {
                if let Some(site) = self.module.bif_sites.get(insn.imm_u32() as usize) {
                    if site.arity >= 1 {
                        self.apply_op_hint(site.args[0], hints.a);
                    }
                    if site.arity >= 2 {
                        self.apply_op_hint(site.args[1], hints.b);
                    }
                }
            }
            x if x == Opcode::BBsGetU8 as u8
                || x == Opcode::BBsGetU16Be as u8
                || x == Opcode::BBsGetU32Be as u8 =>
            {
                self.apply_op_hint(insn.op_b16(), hints.a);
            }
            x if x == Opcode::BBsGetBinary as u8 => {
                if let Some(d) = self.module.bs_binaries.get(insn.imm_u32() as usize) {
                    self.apply_op_hint(d.ctx, hints.a);
                    if !d.size_all {
                        self.apply_op_hint(d.size, hints.b);
                    }
                }
            }
            x if x == Opcode::BBsGeneral as u8 => {
                if let Some(d) = self.module.bs_generals.get(insn.imm_u32() as usize) {
                    match d.op {
                        BsGeneralOp::Skip {
                            ctx, size_units, ..
                        }
                        | BsGeneralOp::Int {
                            ctx, size_units, ..
                        } => {
                            self.apply_op_hint(ctx, hints.a);
                            self.apply_op_hint(size_units, hints.b);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn def_freg(&mut self, bx: &mut FunctionBuilder<'_>, dst_fr: usize, val: Value) {
        for slot in &mut self.x_unboxed_fr {
            if *slot == Some(dst_fr as u8) {
                *slot = None;
            }
        }
        bx.def_var(self.var_fr[dst_fr], val);
    }

    #[inline]
    fn propagate_types_to(&mut self, target_pc: u32, types_out: &[KnownRegType; TRACKED_X_REGS]) {
        let t = target_pc as usize;
        if t >= self.range_start && t < self.range_end {
            let rel = t - self.range_start;
            if !self.no_type_inherit[rel] {
                match &mut self.block_types_in[rel] {
                    None => self.block_types_in[rel] = Some(*types_out),
                    Some(prev) => {
                        for (p, &n) in prev.iter_mut().zip(types_out.iter()) {
                            *p = p.join(n);
                        }
                    }
                }
            }
        }
    }

    /// Returns `None` if both operands are statically proven `TAG_SMALL`, else returns a boolean
    /// SSA `Value` (`i8`) checking only the operand(s) not yet proven `TAG_SMALL`.
    fn emit_check_both_small(
        &self,
        bx: &mut FunctionBuilder<'_>,
        op_a: Op16,
        val_a: Value,
        op_b: Op16,
        val_b: Value,
    ) -> Option<Value> {
        let a_sm = self.op_is_known_small(op_a);
        let b_sm = self.op_is_known_small(op_b);
        match (a_sm, b_sm) {
            (true, true) => None,
            (true, false) => {
                let tag = bx.ins().band_imm(val_b, TAG_MASK as i64);
                Some(bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64))
            }
            (false, true) => {
                let tag = bx.ins().band_imm(val_a, TAG_MASK as i64);
                Some(bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64))
            }
            (false, false) => {
                let both_or = bx.ins().bor(val_a, val_b);
                let tags = bx.ins().band_imm(both_or, TAG_MASK as i64);
                Some(bx.ins().icmp_imm(IntCC::Equal, tags, TAG_SMALL as i64))
            }
        }
    }

    fn emit_sync_to_actor(&self, bx: &mut FunctionBuilder<'_>, pc_opt: Option<u32>) {
        let ytop = bx.use_var(self.var_young_top);
        bx.ins().store(
            MemFlags::trusted(),
            ytop,
            self.val_actor,
            OFF_ACTOR_YOUNG_TOP,
        );
        let y_stack = bx.use_var(self.var_y_top);
        bx.ins().store(
            MemFlags::trusted(),
            y_stack,
            self.val_actor,
            OFF_ACTOR_Y_TOP,
        );
        let reds = bx.use_var(self.var_reds);
        bx.ins()
            .store(MemFlags::trusted(), reds, self.val_actor, OFF_ACTOR_REDS);
        if let Some(pc_val) = pc_opt {
            let p = bx.ins().iconst(types::I32, pc_val as i64);
            bx.ins()
                .store(MemFlags::trusted(), p, self.val_actor, OFF_ACTOR_PC);
        }
        for i in 0..self.pinned_x_count {
            let xv = bx.use_var(self.var_x[i]);
            bx.ins().store(
                MemFlags::trusted(),
                xv,
                self.val_actor,
                OFF_ACTOR_X0 + (i as i32) * 8,
            );
        }
        if self.pinned_x_count < INLINE_X_REGS {
            let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
            for i in self.pinned_x_count..INLINE_X_REGS {
                bx.ins().store(
                    MemFlags::trusted(),
                    nil_v,
                    self.val_actor,
                    OFF_ACTOR_X0 + (i as i32) * 8,
                );
            }
        }
    }

    fn emit_reload_from_actor(&self, bx: &mut FunctionBuilder<'_>) {
        let new_ytop = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_YOUNG_TOP,
        );
        bx.def_var(self.var_young_top, new_ytop);
        let new_y_stack = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_Y_TOP,
        );
        bx.def_var(self.var_y_top, new_y_stack);
        let new_reds = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_REDS,
        );
        bx.def_var(self.var_reds, new_reds);
        for i in 0..self.pinned_x_count {
            let nx = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_X0 + (i as i32) * 8,
            );
            bx.def_var(self.var_x[i], nx);
        }
    }

    /// Materializes any unboxed Tier-2 loop float slots (`float_mask & !materialized_mask`)
    /// onto `Young` (`2` words per slot) before a loop exit, preemption `Yield`, or cold callout.
    fn materialize_tier2_floats(&mut self, bx: &mut FunctionBuilder<'_>, mask_filter: u8) {
        let Some(t2) = &self.active_tier2 else {
            return;
        };
        let pending = (t2.plan.float_mask & mask_filter) & !t2.materialized_mask;
        if pending == 0 {
            return;
        }
        if let Some(t2_mut) = &mut self.active_tier2 {
            t2_mut.materialized_mask |= pending;
        }
        let count = pending.count_ones();
        let (base_slot_ptr, base_old_top) = self.emit_young_bump_alloc(bx, count * 2);
        let hdr = bx
            .ins()
            .iconst(types::I64, RawWord::float_header().0 as i64);
        let mut slot_idx = 0u32;
        for k in 0..6 {
            if (pending & (1u8 << k)) == 0 {
                continue;
            }
            let fv = bx.use_var(self.var_loop_f64[k]);
            let byte_off = (slot_idx * 16) as i32;
            bx.ins()
                .store(MemFlags::trusted(), hdr, base_slot_ptr, byte_off);
            bx.ins()
                .store(MemFlags::trusted(), fv, base_slot_ptr, byte_off + 8);
            let word_top = if slot_idx == 0 {
                base_old_top
            } else {
                bx.ins().iadd_imm(base_old_top, i64::from(slot_idx * 2))
            };
            let shifted = bx.ins().ishl_imm(word_top, 5);
            let tagged = bx.ins().bor_imm(shifted, TAG_BOXED as i64);
            bx.def_var(self.var_x[k], tagged);
            slot_idx += 1;
        }
    }

    /// Emits `Option B` Type-Guarded Pre-Header + zero-alloc Tier-2 loop clone for `plan`,
    /// leaving `bx` positioned at `fallback_ep_blk` so the outer loop lowers the cold fallback.
    fn emit_tier2_self_loop_clone(&mut self, bx: &mut FunctionBuilder<'_>, plan: Tier2LoopPlan) {
        let orig_ep_rel = plan.entry_pc - self.range_start;
        let orig_ep_blk = self.block_at[orig_ep_rel].expect("entry_pc is a leader");
        let tier2_hdr_blk = bx.create_block();
        let fallback_ep_blk = bx.create_block();

        // 1. Emit compact type-guarded pre-header in `orig_ep_blk`.
        for (s, &vx) in self.var_x.iter().enumerate() {
            if (plan.small_mask & (1u8 << s)) == 0 {
                continue;
            }
            let xv = bx.use_var(vx);
            let tag = bx.ins().band_imm(xv, TAG_MASK as i64);
            let mut ok = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
            if let Some(min_v) = plan.param_min_guards[s] {
                let ge = bx.ins().icmp_imm(
                    IntCC::SignedGreaterThanOrEqual,
                    xv,
                    RawWord::small(min_v).0 as i64,
                );
                ok = bx.ins().band(ok, ge);
            }
            if let Some(max_v) = plan.param_max_guards[s] {
                let le = bx.ins().icmp_imm(
                    IntCC::SignedLessThanOrEqual,
                    xv,
                    RawWord::small(max_v).0 as i64,
                );
                ok = bx.ins().band(ok, le);
            }
            let next_g = bx.create_block();
            bx.ins().brif(ok, next_g, &[], fallback_ep_blk, &[]);
            bx.switch_to_block(next_g);
        }
        for k in 0..6 {
            if (plan.float_mask & (1u8 << k)) == 0 {
                continue;
            }
            let xv = bx.use_var(self.var_x[k]);
            let low5 = bx.ins().band_imm(xv, 0x1F);
            let not_det = bx.ins().icmp_imm(
                IntCC::NotEqual,
                low5,
                ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
            );
            let tag = bx.ins().band_imm(xv, TAG_MASK as i64);
            let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
            let ok_box = bx.ins().band(is_box, not_det);
            let hdr_g = bx.create_block();
            bx.ins().brif(ok_box, hdr_g, &[], fallback_ep_blk, &[]);
            bx.switch_to_block(hdr_g);

            let ptr = self.resolve_direct_ptr(bx, xv);
            let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
            let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
            let is_flt = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLOAT as i64);
            let load_g = bx.create_block();
            bx.ins().brif(is_flt, load_g, &[], fallback_ep_blk, &[]);
            bx.switch_to_block(load_g);

            let fv = bx.ins().load(types::F64, MemFlags::trusted(), ptr, 8);
            bx.def_var(self.var_loop_f64[k], fv);
        }
        if plan.elide_inner_test_heap {
            let cur_ytop = bx.use_var(self.var_young_top);
            let need_top = bx.ins().iadd_imm(cur_ytop, i64::from(plan.max_test_heap));
            let ylim = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_YOUNG_LIMIT,
            );
            let fits = bx
                .ins()
                .icmp(IntCC::UnsignedLessThanOrEqual, need_top, ylim);
            let lim_nz = bx.ins().icmp_imm(IntCC::NotEqual, ylim, 0);
            let heap_ok = bx.ins().band(fits, lim_nz);
            let enter_g = bx.create_block();
            bx.ins().brif(heap_ok, enter_g, &[], fallback_ep_blk, &[]);
            bx.switch_to_block(enter_g);
        }
        if plan.float_mask != 0 {
            let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
            for (k, &vx) in self.var_x.iter().enumerate() {
                if (plan.float_mask & (1u8 << k)) != 0 {
                    bx.def_var(vx, nil_v);
                }
            }
        }
        bx.ins().jump(tier2_hdr_blk, &[]);

        // 2. Swap `[func_start..func_end)` block/type tables to emit the specialized Tier-2 clone.
        let fs_rel = plan.func_start - self.range_start;
        let fe_rel = plan.func_end - self.range_start;
        let saved_blocks: Vec<Option<Block>> = self.block_at[fs_rel..fe_rel].to_vec();
        let saved_types_in: Vec<Option<[KnownRegType; TRACKED_X_REGS]>> =
            self.block_types_in[fs_rel..fe_rel].to_vec();
        let saved_no_inherit: Vec<bool> = self.no_type_inherit[fs_rel..fe_rel].to_vec();

        for r in fs_rel..fe_rel {
            let sub_pc = self.range_start + r;
            if sub_pc == plan.entry_pc {
                self.block_at[r] = Some(tier2_hdr_blk);
            } else if self.is_leader[r] || r == fs_rel {
                self.block_at[r] = Some(bx.create_block());
            } else {
                self.block_at[r] = None;
            }
            self.block_types_in[r] = None;
            self.no_type_inherit[r] = false;
        }
        let mut init_t2_types = [KnownRegType::Unknown; TRACKED_X_REGS];
        for (idx, ty) in init_t2_types.iter_mut().enumerate().take(6) {
            if (plan.small_mask & (1u8 << idx)) != 0 {
                *ty = KnownRegType::SmallI61;
            }
            if (plan.float_mask & (1u8 << idx)) != 0 {
                *ty = KnownRegType::FiniteFloat;
            }
        }
        self.block_types_in[orig_ep_rel] = Some(init_t2_types);
        if fs_rel < orig_ep_rel {
            self.block_types_in[fs_rel] = Some(init_t2_types);
        }

        let mut t2_terminated = true;
        let mut sub_pc = plan.func_start;
        while sub_pc < plan.func_end {
            if self.skip_next_pc {
                self.skip_next_pc = false;
                sub_pc += 1;
                continue;
            }
            let r = sub_pc - self.range_start;
            if let Some(tb) = self.block_at[r] {
                if !t2_terminated {
                    let cur_t = self.known_x;
                    self.propagate_types_to(sub_pc as u32, &cur_t);
                    bx.ins().jump(tb, &[]);
                }
                bx.switch_to_block(tb);
                self.cur_block_rel = r;
                self.block_verified_slack = 0;
                self.hoisted_flat_maps = [None; TRACKED_X_REGS];
                self.known_y = [KnownRegType::Unknown; TRACKED_Y_REGS];
                self.x_unboxed_fr = [None; 6];
                self.known_x =
                    self.block_types_in[r].unwrap_or([KnownRegType::Unknown; TRACKED_X_REGS]);
                for (idx, ty) in self.known_x.iter_mut().enumerate().take(6) {
                    if (plan.small_mask & (1u8 << idx)) != 0 {
                        *ty = ty.refine(KnownRegType::SmallI61);
                    }
                    if (plan.float_mask & (1u8 << idx)) != 0 {
                        *ty = KnownRegType::FiniteFloat;
                    }
                }
                self.active_tier2 = Some(ActiveTier2Loop {
                    plan: plan.clone(),
                    hdr_blk: tier2_hdr_blk,
                    materialized_mask: 0,
                });
            } else if t2_terminated {
                let dead_b = bx.create_block();
                bx.switch_to_block(dead_b);
                self.block_verified_slack = 0;
                self.hoisted_flat_maps = [None; TRACKED_X_REGS];
                self.known_x = [KnownRegType::Unknown; TRACKED_X_REGS];
                self.known_y = [KnownRegType::Unknown; TRACKED_Y_REGS];
                self.x_unboxed_fr = [None; 6];
            }
            bx.set_srcloc(SourceLoc::new(sub_pc as u32));
            let insn = self.module.insns[sub_pc];
            t2_terminated = self.lower_insn(bx, sub_pc, insn);
            sub_pc += 1;
        }
        if !t2_terminated {
            self.materialize_tier2_floats(bx, 0xFF);
            bx.ins().jump(self.fault_bad_pc_blk, &[]);
        }

        // 3. Restore block/type tables and position `bx` at `fallback_ep_blk` for cold Tier-1 fallback.
        self.active_tier2 = None;
        self.skip_next_pc = false;
        self.block_at[fs_rel..fe_rel].copy_from_slice(&saved_blocks);
        self.block_types_in[fs_rel..fe_rel].copy_from_slice(&saved_types_in);
        self.no_type_inherit[fs_rel..fe_rel].copy_from_slice(&saved_no_inherit);
        if plan.float_mask != 0 {
            self.reentry_preheader_blks
                .insert(plan.entry_pc as u32, orig_ep_blk);
        }

        bx.switch_to_block(fallback_ep_blk);
        self.cur_block_rel = orig_ep_rel;
        self.block_verified_slack = 0;
        self.hoisted_flat_maps = [None; TRACKED_X_REGS];
        self.known_x = [KnownRegType::Unknown; TRACKED_X_REGS];
        self.known_y = [KnownRegType::Unknown; TRACKED_Y_REGS];
        self.x_unboxed_fr = [None; 6];
    }

    /// Emits an open-world entry-guarded Tier-2 clone seeded from `CodeModule::type_table`
    /// (`-spec`, `@spec`, Gleam `.cache`, ancillary `DrmT`, or `.beam` `"Type"` chunk),
    /// branching cleanly to `fallback_ep_blk` (Tier-1) if any runtime caller violates the spec.
    fn emit_tier2_entry_type_clone(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        plan: Tier2EntryTypePlan,
    ) {
        let orig_ep_rel = plan.entry_pc - self.range_start;
        let spec_ep_blk = bx.create_block();
        let fallback_ep_blk = bx.create_block();

        let mut init_types = [KnownRegType::Unknown; TRACKED_X_REGS];
        for (idx, guard_opt) in plan.param_guards.iter().enumerate() {
            let Some((guard, kty)) = *guard_opt else {
                continue;
            };
            init_types[idx] = kty;
            let xv = bx.use_var(self.var_x[idx]);
            match guard {
                EntryParamGuard::SmallI61 { min, max } => {
                    let tag = bx.ins().band_imm(xv, TAG_MASK as i64);
                    let mut ok = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
                    if let Some(lo) = min {
                        let ge = bx.ins().icmp_imm(
                            IntCC::SignedGreaterThanOrEqual,
                            xv,
                            RawWord::small(lo).0 as i64,
                        );
                        ok = bx.ins().band(ok, ge);
                    }
                    if let Some(hi) = max {
                        let le = bx.ins().icmp_imm(
                            IntCC::SignedLessThanOrEqual,
                            xv,
                            RawWord::small(hi).0 as i64,
                        );
                        ok = bx.ins().band(ok, le);
                    }
                    let next_g = bx.create_block();
                    bx.ins().brif(ok, next_g, &[], fallback_ep_blk, &[]);
                    bx.switch_to_block(next_g);
                }
                EntryParamGuard::EmptyTuple => {
                    let ok = bx.ins().icmp_imm(IntCC::Equal, xv, EMPTY_TUPLE_RAW as i64);
                    let next_g = bx.create_block();
                    bx.ins().brif(ok, next_g, &[], fallback_ep_blk, &[]);
                    bx.switch_to_block(next_g);
                }
                EntryParamGuard::Cons => {
                    let tag = bx.ins().band_imm(xv, TAG_MASK as i64);
                    let is_cons = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_CONS as i64);
                    let sp = bx.ins().band_imm(xv, 0x18);
                    let not_det =
                        bx.ins()
                            .icmp_imm(IntCC::NotEqual, sp, (SPACE_DETACHED as i64) << 3);
                    let ok = bx.ins().band(is_cons, not_det);
                    let next_g = bx.create_block();
                    bx.ins().brif(ok, next_g, &[], fallback_ep_blk, &[]);
                    bx.switch_to_block(next_g);
                }
                EntryParamGuard::TupleArity { min, exact } => {
                    let tag = bx.ins().band_imm(xv, TAG_MASK as i64);
                    let is_tup = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_TUPLE as i64);
                    let sp = bx.ins().band_imm(xv, 0x18);
                    let not_det =
                        bx.ins()
                            .icmp_imm(IntCC::NotEqual, sp, (SPACE_DETACHED as i64) << 3);
                    let ptr_ok = bx.ins().band(is_tup, not_det);
                    let hdr_g = bx.create_block();
                    bx.ins().brif(ptr_ok, hdr_g, &[], fallback_ep_blk, &[]);
                    bx.switch_to_block(hdr_g);

                    let ptr = self.resolve_direct_ptr(bx, xv);
                    let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                    let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                    let is_th = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_TUPLE as i64);
                    let ar = bx.ins().ushr_imm(hdr, 15);
                    let ar_ok = if exact {
                        bx.ins().icmp_imm(IntCC::Equal, ar, i64::from(min))
                    } else {
                        bx.ins()
                            .icmp_imm(IntCC::UnsignedGreaterThanOrEqual, ar, i64::from(min))
                    };
                    let ok = bx.ins().band(is_th, ar_ok);
                    let next_g = bx.create_block();
                    bx.ins().brif(ok, next_g, &[], fallback_ep_blk, &[]);
                    bx.switch_to_block(next_g);
                }
                EntryParamGuard::FiniteFloat | EntryParamGuard::FlatMap => {
                    let expected_sub = if matches!(guard, EntryParamGuard::FiniteFloat) {
                        HDR_FLOAT
                    } else {
                        HDR_FLATMAP
                    };
                    let tag = bx.ins().band_imm(xv, TAG_MASK as i64);
                    let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                    let sp = bx.ins().band_imm(xv, 0x18);
                    let not_det =
                        bx.ins()
                            .icmp_imm(IntCC::NotEqual, sp, (SPACE_DETACHED as i64) << 3);
                    let ptr_ok = bx.ins().band(is_box, not_det);
                    let hdr_g = bx.create_block();
                    bx.ins().brif(ptr_ok, hdr_g, &[], fallback_ep_blk, &[]);
                    bx.switch_to_block(hdr_g);

                    let ptr = self.resolve_direct_ptr(bx, xv);
                    let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                    let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                    let ok = bx.ins().icmp_imm(IntCC::Equal, sub, expected_sub as i64);
                    let next_g = bx.create_block();
                    bx.ins().brif(ok, next_g, &[], fallback_ep_blk, &[]);
                    bx.switch_to_block(next_g);
                }
                EntryParamGuard::Binary => {
                    let tag = bx.ins().band_imm(xv, TAG_MASK as i64);
                    let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                    let sp = bx.ins().band_imm(xv, 0x18);
                    let not_det =
                        bx.ins()
                            .icmp_imm(IntCC::NotEqual, sp, (SPACE_DETACHED as i64) << 3);
                    let ptr_ok = bx.ins().band(is_box, not_det);
                    let hdr_g = bx.create_block();
                    bx.ins().brif(ptr_ok, hdr_g, &[], fallback_ep_blk, &[]);
                    bx.switch_to_block(hdr_g);

                    let ptr = self.resolve_direct_ptr(bx, xv);
                    let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                    let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                    let is_hb = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_HEAP_BIN as i64);
                    let is_rb = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_REFC_BIN as i64);
                    let is_root = bx.ins().bor(is_hb, is_rb);
                    let sub_aligned_mask = bx.ins().band_imm(hdr, 0x3FF);
                    let is_aligned_sub =
                        bx.ins()
                            .icmp_imm(IntCC::Equal, sub_aligned_mask, HDR_SUB_BIN as i64);
                    let ok = bx.ins().bor(is_root, is_aligned_sub);
                    let next_g = bx.create_block();
                    bx.ins().brif(ok, next_g, &[], fallback_ep_blk, &[]);
                    bx.switch_to_block(next_g);
                }
            }
        }
        bx.ins().jump(spec_ep_blk, &[]);

        let fs_rel = plan.func_start - self.range_start;
        let fe_rel = plan.func_end - self.range_start;
        let saved_blocks: Vec<Option<Block>> = self.block_at[fs_rel..fe_rel].to_vec();
        let saved_types_in: Vec<Option<[KnownRegType; TRACKED_X_REGS]>> =
            self.block_types_in[fs_rel..fe_rel].to_vec();
        let saved_no_inherit: Vec<bool> = self.no_type_inherit[fs_rel..fe_rel].to_vec();

        for r in fs_rel..fe_rel {
            let sub_pc = self.range_start + r;
            if sub_pc == plan.entry_pc {
                self.block_at[r] = Some(spec_ep_blk);
            } else if self.is_leader[r] || r == fs_rel {
                self.block_at[r] = Some(bx.create_block());
            } else {
                self.block_at[r] = None;
            }
            self.block_types_in[r] = None;
            self.no_type_inherit[r] = false;
        }
        self.block_types_in[orig_ep_rel] = Some(init_types);
        if fs_rel < orig_ep_rel {
            self.block_types_in[fs_rel] = Some(init_types);
        }

        let mut t2_terminated = true;
        let mut sub_pc = plan.func_start;
        while sub_pc < plan.func_end {
            if self.skip_next_pc {
                self.skip_next_pc = false;
                sub_pc += 1;
                continue;
            }
            let r = sub_pc - self.range_start;
            if let Some(tb) = self.block_at[r] {
                if !t2_terminated {
                    let cur_t = self.known_x;
                    self.propagate_types_to(sub_pc as u32, &cur_t);
                    bx.ins().jump(tb, &[]);
                }
                bx.switch_to_block(tb);
                self.cur_block_rel = r;
                self.block_verified_slack = 0;
                self.hoisted_flat_maps = [None; TRACKED_X_REGS];
                self.known_y = [KnownRegType::Unknown; TRACKED_Y_REGS];
                self.x_unboxed_fr = [None; 6];
                self.known_x =
                    self.block_types_in[r].unwrap_or([KnownRegType::Unknown; TRACKED_X_REGS]);
            } else if t2_terminated {
                let dead_b = bx.create_block();
                bx.switch_to_block(dead_b);
                self.block_verified_slack = 0;
                self.hoisted_flat_maps = [None; TRACKED_X_REGS];
                self.known_x = [KnownRegType::Unknown; TRACKED_X_REGS];
                self.known_y = [KnownRegType::Unknown; TRACKED_Y_REGS];
                self.x_unboxed_fr = [None; 6];
            }
            bx.set_srcloc(SourceLoc::new(sub_pc as u32));
            let insn = self.module.insns[sub_pc];
            t2_terminated = self.lower_insn(bx, sub_pc, insn);
            sub_pc += 1;
        }
        if !t2_terminated {
            bx.ins().jump(self.fault_bad_pc_blk, &[]);
        }

        self.skip_next_pc = false;
        self.block_at[fs_rel..fe_rel].copy_from_slice(&saved_blocks);
        self.block_types_in[fs_rel..fe_rel].copy_from_slice(&saved_types_in);
        self.no_type_inherit[fs_rel..fe_rel].copy_from_slice(&saved_no_inherit);
        if let Some(orig_ep_blk) = saved_blocks[orig_ep_rel - fs_rel] {
            self.reentry_preheader_blks
                .insert(plan.entry_pc as u32, orig_ep_blk);
        }

        bx.switch_to_block(fallback_ep_blk);
        self.cur_block_rel = orig_ep_rel;
        self.block_verified_slack = 0;
        self.hoisted_flat_maps = [None; TRACKED_X_REGS];
        self.known_x = [KnownRegType::Unknown; TRACKED_X_REGS];
        self.known_y = [KnownRegType::Unknown; TRACKED_Y_REGS];
        self.x_unboxed_fr = [None; 6];
    }

    /// Emits the Zero-Stackmap Pre-Callout Sync, calls `[ctx.helpers_ptr + helper_off]`,
    /// and reloads `young_top`, `y_top`, `reds`, and relocated `X[0..5]`.
    fn emit_callout(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        helper_off: i32,
        arg_a: Value,
        arg_b: Value,
    ) -> Value {
        if !matches!(helper_off, OFF_H_GC_ALLOC | OFF_H_CMP_OR_TEST) {
            let saved_mat = self.active_tier2.as_ref().map(|t| t.materialized_mask);
            self.materialize_tier2_floats(bx, 0xFF);
            if let (Some(m), Some(t2)) = (saved_mat, &mut self.active_tier2) {
                t2.materialized_mask = m;
            }
        }
        self.helper_callouts_emitted += 1;
        self.block_verified_slack = 0;
        self.hoisted_flat_maps = [None; TRACKED_X_REGS];
        self.x_unboxed_fr = [None; 6];
        let preserves_x_types = matches!(
            helper_off,
            OFF_H_GC_ALLOC
                | OFF_H_ALLOC_STACK_HEAP
                | OFF_H_PUSH_FRAME
                | OFF_H_BODY_BINOP
                | OFF_H_BODY_UNOP
                | OFF_H_CMP_OR_TEST
                | OFF_H_CACHE_REFC_BIN
                | OFF_H_PUT_MAP_EXACT_1
                | OFF_H_MAP_GET
                | OFF_H_PHASH2_FAST
                | OFF_H_RECV_MARKER
                | OFF_H_LOOP_REC
                | OFF_H_REMOVE_MESSAGE
        );
        if !preserves_x_types {
            self.known_x = [KnownRegType::Unknown; TRACKED_X_REGS];
            self.known_y = [KnownRegType::Unknown; TRACKED_Y_REGS];
        }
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
        self.emit_reload_from_actor(bx);
        ret_rax
    }

    /// Lightweight scalar register-returned `erlang:phash2/1,2` callout: syncs ONLY
    /// `actor.young_top` and `actor.reds` (preserving `X0..X5`, `known_x`, `known_y`,
    /// `hoisted_flat_maps`, and `block_verified_slack` across the pure read-only hash!).
    fn emit_phash2_fast_call(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        term_v: Value,
        range_v: Value,
    ) -> Value {
        let cur_yt = bx.use_var(self.var_young_top);
        bx.ins().store(
            MemFlags::trusted(),
            cur_yt,
            self.val_actor,
            OFF_ACTOR_YOUNG_TOP,
        );
        let cur_reds = bx.use_var(self.var_reds);
        bx.ins().store(
            MemFlags::trusted(),
            cur_reds,
            self.val_actor,
            OFF_ACTOR_REDS,
        );
        let helpers_ptr = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_HELPERS_PTR,
        );
        let fn_ptr = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            helpers_ptr,
            OFF_H_PHASH2_FAST,
        );
        let call = bx.ins().call_indirect(
            self.sig_helper,
            fn_ptr,
            &[self.val_actor, self.val_ctx, term_v, range_v],
        );
        let ret_rax = bx.inst_results(call)[0];
        let post_reds = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_REDS,
        );
        bx.def_var(self.var_reds, post_reds);
        ret_rax
    }

    /// Emits the tail-return sequence for `ret_val` (already stored in `X0`), matching `BReturn`.
    fn emit_tail_return_value(&mut self, bx: &mut FunctionBuilder<'_>, pc: usize, ret_val: Value) {
        self.materialize_tier2_floats(bx, 1u8);
        if self.is_fast_func() {
            let ytop = bx.use_var(self.var_young_top);
            let ystack = bx.use_var(self.var_y_top);
            let reds = bx.use_var(self.var_reds);
            bx.ins().return_(&[ret_val, ytop, ystack, reds]);
            return;
        }
        let depth = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_DEPTH,
        );
        let floor = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_NATIVE_FLOOR_DEPTH,
        );
        let at_floor = bx.ins().icmp(IntCC::Equal, depth, floor);
        let top_ret_blk = bx.create_block();
        let check_inline_pop_blk = bx.create_block();
        let slow_pop_blk = bx.create_block();
        bx.ins()
            .brif(at_floor, top_ret_blk, &[], check_inline_pop_blk, &[]);

        bx.switch_to_block(top_ret_blk);
        self.emit_sync_to_actor(bx, Some(pc as u32));
        let k_done = bx.ins().iconst(types::I64, 0);
        self.emit_turn_exit(bx, k_done, ret_val);

        bx.switch_to_block(check_inline_pop_blk);
        let above_floor = bx.ins().icmp(IntCC::UnsignedGreaterThan, depth, floor);
        let inspect_cf_blk = bx.create_block();
        bx.ins()
            .brif(above_floor, inspect_cf_blk, &[], slow_pop_blk, &[]);

        bx.switch_to_block(inspect_cf_blk);
        let prev_d = bx.ins().iadd_imm(depth, -1);
        let prev_d64 = bx.ins().uextend(types::I64, prev_d);
        let cf_base = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_FRAMES_PTR,
        );
        let cf_off = bx.ins().imul_imm(prev_d64, SIZE_CALL_FRAME);
        let cf_ptr = bx.ins().iadd(cf_base, cf_off);
        let caller_mod = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            cf_ptr,
            OFF_CF_CALLER_MOD_ID,
        );
        let cur_mod = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        let ret_dst8 = bx
            .ins()
            .load(types::I8, MemFlags::trusted(), cf_ptr, OFF_CF_RET_DST);
        let ret_dst = bx.ins().uextend(types::I64, ret_dst8);
        let same_mod = bx.ins().icmp(IntCC::Equal, caller_mod, cur_mod);
        let is_beam_cf = bx
            .ins()
            .icmp_imm(IntCC::Equal, ret_dst, CALL_FRAME_BEAM_MARKER as i64);
        let fast_pop_ok = bx.ins().band(same_mod, is_beam_cf);
        let inline_pop_blk = bx.create_block();
        bx.ins()
            .brif(fast_pop_ok, inline_pop_blk, &[], slow_pop_blk, &[]);

        bx.switch_to_block(inline_pop_blk);
        bx.ins().store(
            MemFlags::trusted(),
            prev_d,
            self.val_ctx,
            OFF_CTX_CALL_DEPTH,
        );
        self.emit_clamp_y_watermark(bx, prev_d);
        let ret_pc32 = bx
            .ins()
            .load(types::I32, MemFlags::trusted(), cf_ptr, OFF_CF_RET_PC);
        bx.ins()
            .jump(self.breturn_dispatch_blk, &[BlockArg::Value(ret_pc32)]);

        bx.switch_to_block(slow_pop_blk);
        let c_pc = bx.ins().iconst(types::I64, pc as i64);
        let r = self.emit_callout(bx, OFF_H_POP_FRAME, ret_val, c_pc);
        self.emit_check_sentinel(bx, r, None);
        bx.ins().jump(self.fault_bad_pc_blk, &[]);
    }

    /// Emits an inline root-node CHAMP (`HDR_HAMT_NODE`, `>= 33` keys) 1-key lookup for a
    /// compile-time constant immediate `expected_kw` (`(expected_kw.0 & 0b110) == 0`, whose
    /// 64-bit `dream_map_hash64` is `splitmix64(expected_kw.0)`).
    ///
    /// - Root inline hit (`(datamap & bit) != 0 && node_key == expected_kw`): loads `node_val`
    ///   in `~8` instructions (`0` callouts!) and jumps to `hit_blk(hit_val)`.
    /// - Definite miss (`(datamap & bit) != 0 && node_key != expected_kw`, or `has_meta == 0`,
    ///   or `(nodemap & bit) == 0`): jumps directly to `definite_miss_blk` (`0` callouts!).
    /// - Deeper subnode (`(datamap & bit) == 0 && (nodemap & bit) != 0`) or non-CHAMP header:
    ///   jumps to `fallback_blk`.
    #[allow(clippy::too_many_arguments)]
    fn emit_champ_const_imm_lookup(
        &self,
        bx: &mut FunctionBuilder<'_>,
        obj_ptr: Value,
        hdr: Value,
        expected_kw: RawWord,
        hit_blk: Block,
        definite_miss_blk: Block,
        fallback_blk: Block,
    ) {
        const CHAMP_HEAD_LOW9: i64 = (dreamvm_core_word::HAMT_HEAD_BIT
            | dreamvm_core_word::HAMT_COLLISION_BIT
            | HDR_HAMT_NODE) as i64;
        debug_assert_eq!(expected_kw.0 & 0b110, 0);
        let hash = dreamvm_core_heap::hamt::splitmix64(expected_kw.0);
        let bit: u32 = 1u32 << (hash & 0x1F);
        let mask: u32 = bit.wrapping_sub(1);

        let low9 = bx.ins().band_imm(hdr, 0x1FF);
        let is_champ = bx.ins().icmp_imm(IntCC::Equal, low9, CHAMP_HEAD_LOW9);
        let champ_probe_blk = bx.create_block();
        bx.ins()
            .brif(is_champ, champ_probe_blk, &[], fallback_blk, &[]);

        bx.switch_to_block(champ_probe_blk);
        let datamap64 = bx.ins().ushr_imm(hdr, 32);
        let datamap32 = bx.ins().ireduce(types::I32, datamap64);
        let pop_all32 = bx.ins().popcnt(datamap32);
        let pop_all64 = bx.ins().uextend(types::I64, pop_all32);
        let kv_words = bx.ins().ishl_imm(pop_all64, 1);
        let payload_shr = bx.ins().ushr_imm(hdr, 9);
        let payload_len = bx.ins().band_imm(payload_shr, 0x7F_FFFF);
        let has_meta_b = bx.ins().icmp(IntCC::NotEqual, payload_len, kv_words);
        let has_meta = bx.ins().uextend(types::I64, has_meta_b);

        let bit_anded = bx.ins().band_imm(datamap64, i64::from(bit));
        let in_data = bx.ins().icmp_imm(IntCC::NotEqual, bit_anded, 0);
        let data_slot_blk = bx.create_block();
        let subnode_chk_blk = bx.create_block();
        bx.ins()
            .brif(in_data, data_slot_blk, &[], subnode_chk_blk, &[]);

        bx.switch_to_block(data_slot_blk);
        let pre_bits32 = bx.ins().band_imm(datamap32, i64::from(mask));
        let slot32 = bx.ins().popcnt(pre_bits32);
        let slot64 = bx.ins().uextend(types::I64, slot32);
        let two_slot = bx.ins().ishl_imm(slot64, 1);
        let rel_words = bx.ins().iadd(has_meta, two_slot);
        let rel_bytes = bx.ins().ishl_imm(rel_words, 3);
        let kv_ptr = bx.ins().iadd(obj_ptr, rel_bytes);
        let node_key = bx.ins().load(types::I64, MemFlags::trusted(), kv_ptr, 16);
        let key_eq = bx
            .ins()
            .icmp_imm(IntCC::Equal, node_key, expected_kw.0 as i64);
        let load_val_blk = bx.create_block();
        bx.ins()
            .brif(key_eq, load_val_blk, &[], definite_miss_blk, &[]);

        bx.switch_to_block(load_val_blk);
        let node_val = bx.ins().load(types::I64, MemFlags::trusted(), kv_ptr, 24);
        bx.ins().jump(hit_blk, &[BlockArg::Value(node_val)]);

        bx.switch_to_block(subnode_chk_blk);
        let meta_blk = bx.create_block();
        bx.ins()
            .brif(has_meta_b, meta_blk, &[], definite_miss_blk, &[]);

        bx.switch_to_block(meta_blk);
        let meta_w = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 16);
        let meta_val = bx.ins().sshr_imm(meta_w, 3);
        let node_bit = bx.ins().band_imm(meta_val, i64::from(bit));
        let in_subnode = bx.ins().icmp_imm(IntCC::NotEqual, node_bit, 0);
        bx.ins()
            .brif(in_subnode, fallback_blk, &[], definite_miss_blk, &[]);
    }

    /// Emits an inline `--codegen aot-closed` cross-module pure leaf callee body, jumping to
    /// `ok_blk(result_val)` on guard match and `slow_blk` (`rt_call_ext`) on any guard/type miss.
    fn emit_closed_pure_leaf(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        leaf: ClosedPureLeaf,
        ok_blk: Block,
        slow_blk: Block,
    ) {
        match leaf {
            ClosedPureLeaf::ConstOrArg(Ok(arg_idx)) => {
                let v = self.read_x(bx, arg_idx as usize);
                bx.ins().jump(ok_blk, &[BlockArg::Value(v)]);
            }
            ClosedPureLeaf::ConstOrArg(Err(raw_c)) => {
                let v = bx.ins().iconst(types::I64, raw_c as i64);
                bx.ins().jump(ok_blk, &[BlockArg::Value(v)]);
            }
            ClosedPureLeaf::TupleElem {
                arg_idx,
                min_arity,
                exact_arity,
                tag_atom,
                elem_idx_0,
            } => {
                let tup_w = self.read_x(bx, arg_idx as usize);
                let tag = bx.ins().band_imm(tup_w, TAG_MASK as i64);
                let is_tup = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_TUPLE as i64);
                let non_empty =
                    bx.ins()
                        .icmp_imm(IntCC::NotEqual, tup_w, RawWord::EMPTY_TUPLE.0 as i64);
                let low5 = bx.ins().band_imm(tup_w, 0x1F);
                let not_det = bx.ins().icmp_imm(
                    IntCC::NotEqual,
                    low5,
                    ((SPACE_DETACHED as i64) << 3) | (TAG_TUPLE as i64),
                );
                let ok12 = bx.ins().band(is_tup, non_empty);
                let ok_ptr = bx.ins().band(ok12, not_det);
                let hdr_blk = bx.create_block();
                bx.ins().brif(ok_ptr, hdr_blk, &[], slow_blk, &[]);

                bx.switch_to_block(hdr_blk);
                let ptr = self.resolve_direct_ptr(bx, tup_w);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                let arity = bx.ins().ushr_imm(hdr, 15);
                let ar_ok = if let Some(ex) = exact_arity {
                    bx.ins().icmp_imm(IntCC::Equal, arity, i64::from(ex))
                } else {
                    bx.ins().icmp_imm(
                        IntCC::UnsignedGreaterThanOrEqual,
                        arity,
                        i64::from(min_arity),
                    )
                };
                let tag_blk = bx.create_block();
                bx.ins().brif(ar_ok, tag_blk, &[], slow_blk, &[]);

                bx.switch_to_block(tag_blk);
                if let Some(ta) = tag_atom {
                    let e1 = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 8);
                    let t_ok = bx
                        .ins()
                        .icmp_imm(IntCC::Equal, e1, RawWord::atom(ta).0 as i64);
                    let load_blk = bx.create_block();
                    bx.ins().brif(t_ok, load_blk, &[], slow_blk, &[]);
                    bx.switch_to_block(load_blk);
                }
                let elem = bx.ins().load(
                    types::I64,
                    MemFlags::trusted(),
                    ptr,
                    ((1 + usize::from(elem_idx_0)) * 8) as i32,
                );
                bx.ins().jump(ok_blk, &[BlockArg::Value(elem)]);
            }
            ClosedPureLeaf::MapGetAtom { arg_idx, key_atom } => {
                let map_w = self.read_x(bx, arg_idx as usize);
                let tag = bx.ins().band_imm(map_w, TAG_MASK as i64);
                let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                let low5 = bx.ins().band_imm(map_w, 0x1F);
                let not_det = bx.ins().icmp_imm(
                    IntCC::NotEqual,
                    low5,
                    ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
                );
                let ok_map_ptr = bx.ins().band(is_box, not_det);
                let hdr_blk = bx.create_block();
                bx.ins().brif(ok_map_ptr, hdr_blk, &[], slow_blk, &[]);

                bx.switch_to_block(hdr_blk);
                let obj_ptr = self.resolve_direct_ptr(bx, map_w);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                let is_flat = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                let flat_blk = bx.create_block();
                let champ_blk = bx.create_block();
                bx.ins().brif(is_flat, flat_blk, &[], champ_blk, &[]);

                // Bounded linear `FlatMap` scan (`<= 32` keys) + CHAMP root lookup!
                let kw = RawWord::atom(key_atom);
                bx.switch_to_block(flat_blk);
                let map_ar = bx.ins().ushr_imm(hdr, 15);
                let kt_w = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 8);
                let kt_tag = bx.ins().band_imm(kt_w, TAG_MASK as i64);
                let kt_is_tup = bx.ins().icmp_imm(IntCC::Equal, kt_tag, TAG_TUPLE as i64);
                let kt_non_empty =
                    bx.ins()
                        .icmp_imm(IntCC::NotEqual, kt_w, RawWord::EMPTY_TUPLE.0 as i64);
                let kt_low5 = bx.ins().band_imm(kt_w, 0x1F);
                let kt_not_det = bx.ins().icmp_imm(
                    IntCC::NotEqual,
                    kt_low5,
                    ((SPACE_DETACHED as i64) << 3) | (TAG_TUPLE as i64),
                );
                let kt_ok12 = bx.ins().band(kt_is_tup, kt_non_empty);
                let kt_ok = bx.ins().band(kt_ok12, kt_not_det);
                let kt_scan_blk = bx.create_block();
                bx.ins().brif(kt_ok, kt_scan_blk, &[], slow_blk, &[]);

                bx.switch_to_block(kt_scan_blk);
                let kt_ptr = self.resolve_direct_ptr(bx, kt_w);
                let loop_blk = bx.create_block();
                bx.append_block_param(loop_blk, types::I64);
                let z0 = bx.ins().iconst(types::I64, 0);
                bx.ins().jump(loop_blk, &[BlockArg::Value(z0)]);

                bx.switch_to_block(loop_blk);
                let idx = bx.block_params(loop_blk)[0];
                let in_b = bx.ins().icmp(IntCC::UnsignedLessThan, idx, map_ar);
                let body_blk = bx.create_block();
                bx.ins().brif(in_b, body_blk, &[], slow_blk, &[]);

                bx.switch_to_block(body_blk);
                let off = bx.ins().ishl_imm(idx, 3);
                let kp = bx.ins().iadd(kt_ptr, off);
                let k_cur = bx.ins().load(types::I64, MemFlags::trusted(), kp, 8);
                let eq = bx.ins().icmp_imm(IntCC::Equal, k_cur, kw.0 as i64);
                let hit_flat_blk = bx.create_block();
                let next_idx_blk = bx.create_block();
                bx.ins().brif(eq, hit_flat_blk, &[], next_idx_blk, &[]);

                bx.switch_to_block(hit_flat_blk);
                let vp = bx.ins().iadd(obj_ptr, off);
                let v_hit = bx.ins().load(types::I64, MemFlags::trusted(), vp, 16);
                bx.ins().jump(ok_blk, &[BlockArg::Value(v_hit)]);

                bx.switch_to_block(next_idx_blk);
                let nxt = bx.ins().iadd_imm(idx, 1);
                bx.ins().jump(loop_blk, &[BlockArg::Value(nxt)]);

                bx.switch_to_block(champ_blk);
                self.emit_champ_const_imm_lookup(bx, obj_ptr, hdr, kw, ok_blk, slow_blk, slow_blk);
            }
            ClosedPureLeaf::SmallBinOp { op, lhs, rhs } => {
                let mut guards: Vec<Value> = Vec::new();
                let lv = match lhs {
                    Ok(a) => {
                        let v = self.read_x(bx, a as usize);
                        let tg = bx.ins().band_imm(v, TAG_MASK as i64);
                        guards.push(bx.ins().icmp_imm(IntCC::Equal, tg, TAG_SMALL as i64));
                        v
                    }
                    Err(c) => bx.ins().iconst(types::I64, c),
                };
                let rv = match rhs {
                    Ok(a) => {
                        let v = self.read_x(bx, a as usize);
                        let tg = bx.ins().band_imm(v, TAG_MASK as i64);
                        guards.push(bx.ins().icmp_imm(IntCC::Equal, tg, TAG_SMALL as i64));
                        v
                    }
                    Err(c) => bx.ins().iconst(types::I64, c),
                };
                if !guards.is_empty() {
                    let mut all = guards[0];
                    for &g in &guards[1..] {
                        all = bx.ins().band(all, g);
                    }
                    let math_blk = bx.create_block();
                    bx.ins().brif(all, math_blk, &[], slow_blk, &[]);
                    bx.switch_to_block(math_blk);
                }
                match op {
                    ClosedBinOp::Add => {
                        let (sum, ovf) = bx.ins().sadd_overflow(lv, rv);
                        bx.ins()
                            .brif(ovf, slow_blk, &[], ok_blk, &[BlockArg::Value(sum)]);
                    }
                    ClosedBinOp::Sub => {
                        let (diff, ovf) = bx.ins().ssub_overflow(lv, rv);
                        bx.ins()
                            .brif(ovf, slow_blk, &[], ok_blk, &[BlockArg::Value(diff)]);
                    }
                    ClosedBinOp::Mul => {
                        let unsh = bx.ins().sshr_imm(lv, 3);
                        let (prod, ovf) = bx.ins().smul_overflow(unsh, rv);
                        bx.ins()
                            .brif(ovf, slow_blk, &[], ok_blk, &[BlockArg::Value(prod)]);
                    }
                    ClosedBinOp::Band => {
                        let res = bx.ins().band(lv, rv);
                        bx.ins().jump(ok_blk, &[BlockArg::Value(res)]);
                    }
                    ClosedBinOp::Bor => {
                        let res = bx.ins().bor(lv, rv);
                        bx.ins().jump(ok_blk, &[BlockArg::Value(res)]);
                    }
                    ClosedBinOp::Bxor => {
                        let res = bx.ins().bxor(lv, rv);
                        bx.ins().jump(ok_blk, &[BlockArg::Value(res)]);
                    }
                }
            }
        }
    }

    /// Dispatches an already-synced local `target_pc`: jumps to `dispatch_blk` when inside
    /// `[range_start, range_end)`, or exits directly with `RAW_KIND_MODULE_SWITCH` without
    /// re-running `emit_sync_to_actor` (preserving `actor.x[pinned_x_count..6]` such as
    /// exception `X2`/`X3` across per-function units).
    fn emit_dispatch_synced_local_pc(
        &self,
        bx: &mut FunctionBuilder<'_>,
        target_pc32: Value,
        target_pc64: Value,
    ) {
        if self.range_start == 0 && self.range_end == self.module.insns.len() {
            bx.def_var(self.var_disp_pc, target_pc32);
            bx.ins().jump(self.dispatch_blk, &[]);
        } else {
            let ge_lo = bx.ins().icmp_imm(
                IntCC::UnsignedGreaterThanOrEqual,
                target_pc32,
                self.range_start as i64,
            );
            let lt_hi =
                bx.ins()
                    .icmp_imm(IntCC::UnsignedLessThan, target_pc32, self.range_end as i64);
            let in_range = bx.ins().band(ge_lo, lt_hi);
            let in_blk = bx.create_block();
            let out_blk = bx.create_block();
            bx.ins().brif(in_range, in_blk, &[], out_blk, &[]);

            bx.switch_to_block(in_blk);
            bx.def_var(self.var_disp_pc, target_pc32);
            bx.ins().jump(self.dispatch_blk, &[]);

            bx.switch_to_block(out_blk);
            bx.ins().store(
                MemFlags::trusted(),
                target_pc32,
                self.val_actor,
                OFF_ACTOR_PC,
            );
            let k_sw = bx.ins().iconst(types::I64, RAW_KIND_MODULE_SWITCH as i64);
            self.emit_turn_exit(bx, k_sw, target_pc64);
        }
    }

    /// Checks `(ret_rax & 0xFF) == ERR_SENTINEL_TAG` (`0x7D`).
    /// Branches to `guard_fail_pc` on `SENTINEL_GUARD_FAIL`, `dispatch_blk` on `SENTINEL_JUMP_LOCAL`
    /// (in `Entry`), or bubbles `(ret_rax, 0, 0, 0)` / `(ctx.exit_kind, ctx.exit_payload)`.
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
        if let Some(fpc) = guard_fail_pc {
            let next_check = bx.create_block();
            let is_guard = bx
                .ins()
                .icmp_imm(IntCC::Equal, ret_rax, SENTINEL_GUARD_FAIL as i64);
            let fblk = self.target_block(fpc);
            bx.ins().brif(is_guard, fblk, &[], next_check, &[]);
            bx.switch_to_block(next_check);
        }

        if self.is_fast_func() {
            let low_u16 = bx.ins().band_imm(ret_rax, 0xFFFF);
            let is_jump = bx
                .ins()
                .icmp_imm(IntCC::Equal, low_u16, SENTINEL_JUMP_LOCAL_TAG as i64);
            let fj_chk_blk = bx.create_block();
            let f_ret_sent_blk = bx.create_block();
            bx.ins().brif(is_jump, fj_chk_blk, &[], f_ret_sent_blk, &[]);

            bx.switch_to_block(fj_chk_blk);
            let now_mod = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_ACTIVE_MOD_ID,
            );
            let same_mod = bx.ins().icmp(IntCC::Equal, now_mod, self.val_self_mod32);
            let fj_diff_blk = bx.create_block();
            bx.ins()
                .brif(same_mod, f_ret_sent_blk, &[], fj_diff_blk, &[]);

            bx.switch_to_block(fj_diff_blk);
            let target_pc64 = bx.ins().ushr_imm(ret_rax, 32);
            let target_pc32 = bx.ins().ireduce(types::I32, target_pc64);
            bx.ins().store(
                MemFlags::trusted(),
                target_pc32,
                self.val_actor,
                OFF_ACTOR_PC,
            );
            let k_msw = bx.ins().iconst(types::I64, RAW_KIND_MODULE_SWITCH as i64);
            self.emit_turn_exit(bx, k_msw, target_pc64);

            bx.switch_to_block(f_ret_sent_blk);
            let z32 = bx.ins().iconst(types::I32, 0);
            bx.ins().return_(&[ret_rax, z32, z32, z32]);
        } else {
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
            let now_mod = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_ACTIVE_MOD_ID,
            );
            let now_depth = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CALL_DEPTH,
            );
            let cur_floor = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_NATIVE_FLOOR_DEPTH,
            );
            let now_reds = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_REDS,
            );
            let same_mod = bx.ins().icmp(IntCC::Equal, now_mod, self.val_self_mod32);
            let ge_fl = bx
                .ins()
                .icmp(IntCC::UnsignedGreaterThanOrEqual, now_depth, cur_floor);
            let c12 = bx.ins().band(same_mod, ge_fl);
            let can_disp = if self.preemption_enabled {
                let has_r = bx.ins().icmp_imm(IntCC::NotEqual, now_reds, 0);
                bx.ins().band(c12, has_r)
            } else {
                c12
            };
            let disp_local_blk = bx.create_block();
            let switch_out_blk = bx.create_block();
            bx.ins()
                .brif(can_disp, disp_local_blk, &[], switch_out_blk, &[]);

            bx.switch_to_block(disp_local_blk);
            self.emit_dispatch_synced_local_pc(bx, target_pc32, target_pc64);

            bx.switch_to_block(switch_out_blk);
            bx.ins().store(
                MemFlags::trusted(),
                target_pc32,
                self.val_actor,
                OFF_ACTOR_PC,
            );
            let k_sw = bx.ins().iconst(types::I64, RAW_KIND_MODULE_SWITCH as i64);
            self.emit_turn_exit(bx, k_sw, target_pc64);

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
        }

        bx.switch_to_block(ok_blk);
    }

    fn read_x(&self, bx: &mut FunctionBuilder<'_>, idx: usize) -> Value {
        if idx < self.pinned_x_count {
            bx.use_var(self.var_x[idx])
        } else if idx < 6 {
            bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_X0 + (idx as i32) * 8,
            )
        } else if idx < MAX_X_REGS {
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

    fn write_x(&mut self, bx: &mut FunctionBuilder<'_>, idx: usize, val: Value) {
        self.set_x_type(idx, KnownRegType::Unknown);
        if let Some(slot) = self.hoisted_flat_maps.get_mut(idx) {
            *slot = None;
        }
        if idx < self.pinned_x_count {
            self.x_unboxed_fr[idx] = None;
            bx.def_var(self.var_x[idx], val);
        } else if idx < 6 {
            self.x_unboxed_fr[idx] = None;
            bx.ins().store(
                MemFlags::trusted(),
                val,
                self.val_actor,
                OFF_ACTOR_X0 + (idx as i32) * 8,
            );
        } else if idx < MAX_X_REGS {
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
        let y_top32 = bx.use_var(self.var_y_top);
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

    fn write_y(&mut self, bx: &mut FunctionBuilder<'_>, y_idx: usize, val: Value) {
        if let Some(slot) = self.known_y.get_mut(y_idx) {
            *slot = KnownRegType::Unknown;
        }
        let y_top32 = bx.use_var(self.var_y_top);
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

    fn write_reg16(&mut self, bx: &mut FunctionBuilder<'_>, reg: Reg16, val: Value) {
        if !reg.is_y() {
            self.write_x(bx, reg.index(), val);
        } else {
            self.write_y(bx, reg.index(), val);
        }
    }

    fn read_op16(&self, bx: &mut FunctionBuilder<'_>, op: Op16) -> Value {
        match op.kind() {
            // The loader admits only `X0..X(MAX_X_REGS - 1)`, so the mask never changes the
            // index, and `x_ext_ptr` addresses a full `MAX_X_REGS` scheduler file.
            Op16::KIND_X => self.read_x(bx, (op.payload_u16() as usize) & (MAX_X_REGS - 1)),
            Op16::KIND_Y => self.read_y(bx, op.payload_u16() as usize),
            Op16::KIND_SMALL14 => {
                let raw = RawWord::small(op.as_signed_i14()).0 as i64;
                bx.ins().iconst(types::I64, raw)
            }
            _ => {
                let idx = op.payload_u16() as usize;
                let lit = self
                    .module
                    .root_literals
                    .get(idx)
                    .copied()
                    .unwrap_or(RawWord::nil());
                if is_inlinable_lit(lit, self.frozen_atom_limit) {
                    bx.ins().iconst(types::I64, lit.0 as i64)
                } else {
                    let lits_base = self.load_cur_root_lits_ptr(bx);
                    let byte_off = (idx * 8) as i32;
                    bx.ins()
                        .load(types::I64, MemFlags::trusted(), lits_base, byte_off)
                }
            }
        }
    }

    /// `hdr` is an `HDR_EXTERNAL_ID` header of identity `kind` (`HeaderWord::flags() & 0b11`).
    fn external_id_kind_is(&self, bx: &mut FunctionBuilder<'_>, hdr: Value, kind: u8) -> Value {
        let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
        let is_ext =
            bx.ins()
                .icmp_imm(IntCC::Equal, sub, dreamvm_core_word::HDR_EXTERNAL_ID as i64);
        let flags = bx.ins().ushr_imm(hdr, 7);
        let ext_kind = bx.ins().band_imm(flags, 0b11);
        let kind_ok = bx.ins().icmp_imm(IntCC::Equal, ext_kind, i64::from(kind));
        bx.ins().band(is_ext, kind_ok)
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
    /// callout on overflow (or consuming straight from `block_verified_slack` when a dominating
    /// `BTestHeap`/`BAllocate` in the same basic block already verified the space), and returns
    /// `(slot_ptr_in_young, old_young_top_i64)` while advancing `var_young_top += need_words`.
    fn emit_young_bump_alloc(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        need_words: u32,
    ) -> (Value, Value) {
        if self.block_verified_slack >= need_words {
            self.block_verified_slack -= need_words;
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
            return (slot_ptr, cur_ytop64);
        }
        self.block_verified_slack = 0;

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
        let r = self.emit_callout(bx, OFF_H_GC_ALLOC, need_v, z);
        self.emit_check_sentinel(bx, r, None);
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

    /// Decrements unsigned `var_reds` by 1 at a call or loop backedge; if `reds <= 1` (exhausted
    /// after this step), syncs state with `actor.pc = resume_pc` and returns `TurnOutcome::YIELD`.
    /// When `!self.preemption_enabled` (`Cooperative` mode), elides all reduction instructions
    /// and `yield_blk` slow paths at compile time!
    fn emit_reds_step_and_jump(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        resume_pc: u32,
        target_blk: Block,
    ) {
        if !self.preemption_enabled {
            bx.ins().jump(target_blk, &[]);
            return;
        }
        let cur_reds = bx.use_var(self.var_reds);
        let exhausted = bx
            .ins()
            .icmp_imm(IntCC::UnsignedLessThanOrEqual, cur_reds, 1);
        let step_ok_blk = bx.create_block();
        let yield_blk = bx.create_block();
        bx.ins().brif(exhausted, yield_blk, &[], step_ok_blk, &[]);

        bx.switch_to_block(step_ok_blk);
        let next_reds = bx.ins().iadd_imm(cur_reds, -1);
        bx.def_var(self.var_reds, next_reds);
        bx.ins().jump(target_blk, &[]);

        bx.switch_to_block(yield_blk);
        let zero = bx.ins().iconst(types::I32, 0);
        bx.def_var(self.var_reds, zero);
        let saved_mat = self.active_tier2.as_ref().map(|t| t.materialized_mask);
        self.materialize_tier2_floats(bx, 0xFF);
        if let (Some(m), Some(t2)) = (saved_mat, &mut self.active_tier2) {
            t2.materialized_mask = m;
        }
        self.emit_sync_to_actor(bx, Some(resume_pc));
        let k_yield = bx.ins().iconst(types::I64, RAW_KIND_YIELD as i64);
        let z = bx.ins().iconst(types::I64, 0);
        self.emit_turn_exit(bx, k_yield, z);
    }

    fn emit_branch_with_backedge_check(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        cond: Value,
        cur_pc: usize,
        pass_blk: Block,
        fail_pc: u32,
    ) {
        let fail_blk = self.target_block(fail_pc);
        if self.preemption_enabled && (fail_pc as usize) <= cur_pc {
            let step_blk = bx.create_block();
            bx.ins().brif(cond, pass_blk, &[], step_blk, &[]);
            bx.switch_to_block(step_blk);
            self.emit_reds_step_and_jump(bx, fail_pc, fail_blk);
        } else {
            bx.ins().brif(cond, pass_blk, &[], fail_blk, &[]);
        }
    }

    fn emit_jump_with_backedge_check(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        cur_pc: usize,
        target_pc: u32,
    ) {
        let tblk = self.target_block(target_pc);
        if (target_pc as usize) <= cur_pc {
            self.emit_reds_step_and_jump(bx, target_pc, tblk);
        } else {
            bx.ins().jump(tblk, &[]);
        }
    }

    /// Pushes a BEAM `CallFrame` inline into pre-extended `ctx.call_frames_ptr` slack,
    /// calling `rt_push_beam_frame` only when `call_depth >= call_frames_cap`.
    fn emit_push_beam_frame_inline(&mut self, bx: &mut FunctionBuilder<'_>, ret_pc: u32) {
        let depth = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_DEPTH,
        );
        let cap = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_FRAMES_CAP,
        );
        let has_slack = bx.ins().icmp(IntCC::UnsignedLessThan, depth, cap);
        let fast_blk = bx.create_block();
        let slow_blk = bx.create_block();
        let cont_blk = bx.create_block();
        bx.ins().brif(has_slack, fast_blk, &[], slow_blk, &[]);

        bx.switch_to_block(fast_blk);
        let cf_base = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_FRAMES_PTR,
        );
        let depth64 = bx.ins().uextend(types::I64, depth);
        let cf_off = bx.ins().imul_imm(depth64, SIZE_CALL_FRAME);
        let cf_ptr = bx.ins().iadd(cf_base, cf_off);
        let cur_mod = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        let ret_pc32 = bx.ins().iconst(types::I32, ret_pc as i64);
        let y_top32 = bx.use_var(self.var_y_top);
        let marker8 = bx.ins().iconst(types::I8, CALL_FRAME_BEAM_MARKER as i64);
        let zero8 = bx.ins().iconst(types::I8, 0);
        bx.ins()
            .store(MemFlags::trusted(), cur_mod, cf_ptr, OFF_CF_CALLER_MOD_ID);
        bx.ins()
            .store(MemFlags::trusted(), ret_pc32, cf_ptr, OFF_CF_RET_PC);
        bx.ins()
            .store(MemFlags::trusted(), y_top32, cf_ptr, OFF_CF_SAVED_BASE);
        bx.ins()
            .store(MemFlags::trusted(), marker8, cf_ptr, OFF_CF_RET_DST);
        bx.ins()
            .store(MemFlags::trusted(), zero8, cf_ptr, OFF_CF_SAVED_COUNT);
        let next_depth = bx.ins().iadd_imm(depth, 1);
        bx.ins().store(
            MemFlags::trusted(),
            next_depth,
            self.val_ctx,
            OFF_CTX_CALL_DEPTH,
        );
        bx.ins().jump(cont_blk, &[]);

        bx.switch_to_block(slow_blk);
        let ret_pc_v = bx.ins().iconst(types::I64, ret_pc as i64);
        let y_s = bx.use_var(self.var_y_top);
        let y_s64 = bx.ins().uextend(types::I64, y_s);
        let _ = self.emit_callout(bx, OFF_H_PUSH_FRAME, ret_pc_v, y_s64);
        bx.ins().jump(cont_blk, &[]);

        bx.switch_to_block(cont_blk);
    }

    fn emit_clamp_y_watermark(&self, bx: &mut FunctionBuilder<'_>, new_depth: Value) {
        let cur_wm = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_Y_WATERMARK,
        );
        let wm_nz = bx.ins().icmp_imm(IntCC::NotEqual, cur_wm, 0);
        let check_depth_blk = bx.create_block();
        let zero_blk = bx.create_block();
        let load_blk = bx.create_block();
        let done_blk = bx.create_block();
        bx.ins().brif(wm_nz, check_depth_blk, &[], done_blk, &[]);

        bx.switch_to_block(check_depth_blk);
        let is_zero = bx.ins().icmp_imm(IntCC::Equal, new_depth, 0);
        bx.ins().brif(is_zero, zero_blk, &[], load_blk, &[]);

        bx.switch_to_block(zero_blk);
        let z32 = bx.ins().iconst(types::I32, 0);
        bx.ins()
            .store(MemFlags::trusted(), z32, self.val_ctx, OFF_CTX_Y_WATERMARK);
        bx.ins().jump(done_blk, &[]);

        bx.switch_to_block(load_blk);
        let top_idx = bx.ins().iadd_imm(new_depth, -1);
        let top_idx64 = bx.ins().uextend(types::I64, top_idx);
        let cf_base = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_FRAMES_PTR,
        );
        let cf_off = bx.ins().imul_imm(top_idx64, SIZE_CALL_FRAME);
        let cf_ptr = bx.ins().iadd(cf_base, cf_off);
        let saved_base = bx
            .ins()
            .load(types::I32, MemFlags::trusted(), cf_ptr, OFF_CF_SAVED_BASE);
        let clamped = bx.ins().umin(cur_wm, saved_base);
        bx.ins().store(
            MemFlags::trusted(),
            clamped,
            self.val_ctx,
            OFF_CTX_Y_WATERMARK,
        );
        bx.ins().jump(done_blk, &[]);

        bx.switch_to_block(done_blk);
    }

    /// Emits a recursive binary-search block tree over unsigned-sorted `(key_u64, target_pc)` pairs.
    fn emit_binary_search_tree(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        val: Value,
        pairs: &[(u64, u32)],
        cur_pc: usize,
        fail_pc: u32,
    ) {
        if pairs.is_empty() {
            self.emit_jump_with_backedge_check(bx, cur_pc, fail_pc);
            return;
        }
        if pairs.len() == 1 {
            let (k, t_pc) = pairs[0];
            let eq = bx.ins().icmp_imm(IntCC::Equal, val, k as i64);
            let hit_blk = bx.create_block();
            let miss_blk = bx.create_block();
            bx.ins().brif(eq, hit_blk, &[], miss_blk, &[]);
            bx.switch_to_block(hit_blk);
            self.emit_jump_with_backedge_check(bx, cur_pc, t_pc);
            bx.switch_to_block(miss_blk);
            self.emit_jump_with_backedge_check(bx, cur_pc, fail_pc);
            return;
        }
        let mid = pairs.len() / 2;
        let (mid_k, mid_t) = pairs[mid];
        let eq = bx.ins().icmp_imm(IntCC::Equal, val, mid_k as i64);
        let hit_blk = bx.create_block();
        let cmp_blk = bx.create_block();
        let left_blk = bx.create_block();
        let right_blk = bx.create_block();
        bx.ins().brif(eq, hit_blk, &[], cmp_blk, &[]);

        bx.switch_to_block(hit_blk);
        self.emit_jump_with_backedge_check(bx, cur_pc, mid_t);

        bx.switch_to_block(cmp_blk);
        let k_const = bx.ins().iconst(types::I64, mid_k as i64);
        let lt = bx.ins().icmp(IntCC::UnsignedLessThan, val, k_const);
        bx.ins().brif(lt, left_blk, &[], right_blk, &[]);

        bx.switch_to_block(left_blk);
        self.emit_binary_search_tree(bx, val, &pairs[..mid], cur_pc, fail_pc);

        bx.switch_to_block(right_blk);
        self.emit_binary_search_tree(bx, val, &pairs[mid + 1..], cur_pc, fail_pc);
    }

    /// Emits immediate 32/16-bit `CallFrame` stores (`16 B`, zero constant-pool memory loads)
    /// at `ctx.call_frames_ptr[prev_depth]` and increments `ctx.call_depth = prev_depth + 1`.
    fn emit_store_packed_call_frame(
        &self,
        bx: &mut FunctionBuilder<'_>,
        prev_depth: Value,
        caller_mod32: Value,
        ret_pc: u32,
    ) -> Value {
        let cf_base = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_FRAMES_PTR,
        );
        let d64 = bx.ins().uextend(types::I64, prev_depth);
        let cf_off = bx.ins().ishl_imm(d64, 4);
        let cf_ptr = bx.ins().iadd(cf_base, cf_off);
        let y_top32 = bx.use_var(self.var_y_top);
        let ret_pc32 = bx.ins().iconst(types::I32, ret_pc as i64);
        bx.ins().store(
            MemFlags::trusted(),
            caller_mod32,
            cf_ptr,
            OFF_CF_CALLER_MOD_ID,
        );
        bx.ins()
            .store(MemFlags::trusted(), ret_pc32, cf_ptr, OFF_CF_RET_PC);
        bx.ins()
            .store(MemFlags::trusted(), y_top32, cf_ptr, OFF_CF_SAVED_BASE);
        #[cfg(target_endian = "little")]
        if OFF_CF_RET_DST == 12 && OFF_CF_SAVED_COUNT == 13 {
            let marker16 = bx.ins().iconst(types::I16, CALL_FRAME_BEAM_MARKER as i64);
            bx.ins()
                .store(MemFlags::trusted(), marker16, cf_ptr, OFF_CF_RET_DST);
        } else {
            let marker8 = bx.ins().iconst(types::I8, CALL_FRAME_BEAM_MARKER as i64);
            let zero8 = bx.ins().iconst(types::I8, 0);
            bx.ins()
                .store(MemFlags::trusted(), marker8, cf_ptr, OFF_CF_RET_DST);
            bx.ins()
                .store(MemFlags::trusted(), zero8, cf_ptr, OFF_CF_SAVED_COUNT);
        }
        #[cfg(not(target_endian = "little"))]
        {
            let marker8 = bx.ins().iconst(types::I8, CALL_FRAME_BEAM_MARKER as i64);
            let zero8 = bx.ins().iconst(types::I8, 0);
            bx.ins()
                .store(MemFlags::trusted(), marker8, cf_ptr, OFF_CF_RET_DST);
            bx.ins()
                .store(MemFlags::trusted(), zero8, cf_ptr, OFF_CF_SAVED_COUNT);
        }
        let nd = bx.ins().iadd_imm(prev_depth, 1);
        bx.ins()
            .store(MemFlags::trusted(), nd, self.val_ctx, OFF_CTX_CALL_DEPTH);
        nd
    }

    fn emit_pack_fast_call_args(
        &self,
        bx: &mut FunctionBuilder<'_>,
        next_reds: Value,
        next_ncd: Value,
        callee_arity: u8,
    ) -> [Value; 6] {
        let live_inline = (callee_arity as usize).min(INLINE_X_REGS);
        for i in 2..live_inline {
            let xv = self.read_x(bx, i);
            bx.ins().store(
                MemFlags::trusted(),
                xv,
                self.val_actor,
                OFF_ACTOR_X0 + (i as i32) * 8,
            );
        }
        let ytop32 = bx.use_var(self.var_young_top);
        let ystack32 = bx.use_var(self.var_y_top);
        let ytop64 = bx.ins().uextend(types::I64, ytop32);
        let ystack64 = bx.ins().uextend(types::I64, ystack32);
        let ystack_hi = bx.ins().ishl_imm(ystack64, 32);
        let packed_tops = bx.ins().bor(ytop64, ystack_hi);

        let reds64 = bx.ins().uextend(types::I64, next_reds);
        let ncd64 = bx.ins().uextend(types::I64, next_ncd);
        let ncd_hi = bx.ins().ishl_imm(ncd64, 32);
        let packed_reds_ncd = bx.ins().bor(reds64, ncd_hi);

        let x0 = self.read_x(bx, 0);
        let x1 = if callee_arity >= 2 {
            self.read_x(bx, 1)
        } else {
            bx.ins().iconst(types::I64, NIL_RAW as i64)
        };
        [
            self.val_actor,
            self.val_ctx,
            packed_tops,
            packed_reds_ncd,
            x0,
            x1,
        ]
    }

    /// Direct PC-relative `call rel32` (`CallConv::Tail`) to a colocated `fast_F_k` in the same
    /// artifact, keeping `(young_top, y_top, reds, ncd, X0, X1)` in hardware registers and
    /// matching `ret` on the CPU Return Address Stack while capping OS stack depth at `64`.
    fn emit_direct_fast_local_call(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        pc: usize,
        target_pc: u32,
        callee_fref: FuncRef,
        callee_arity: u8,
        callee_base: Option<PureBaseClause>,
    ) -> bool {
        self.block_verified_slack = 0;
        self.known_x = [KnownRegType::Unknown; TRACKED_X_REGS];
        self.x_unboxed_fr = [None; 6];

        let cur_reds = bx.use_var(self.var_reds);
        let reds_ok = self
            .preemption_enabled
            .then(|| bx.ins().icmp_imm(IntCC::UnsignedGreaterThan, cur_reds, 1));
        let cont_blk = bx.create_block();

        if let Some(base_clause) = callee_base {
            let x0_pre = self.read_x(bx, 0);
            let base_hit = match base_clause.guard {
                PureBaseGuard::ExactImm { expected } => {
                    bx.ins().icmp_imm(IntCC::Equal, x0_pre, expected as i64)
                }
                PureBaseGuard::MaskPairImm { mask, expected } => {
                    let masked = bx.ins().band_imm(x0_pre, mask as i64);
                    bx.ins().icmp_imm(IntCC::Equal, masked, expected as i64)
                }
            };
            let peel_ok = match reds_ok {
                Some(ro) => bx.ins().band(ro, base_hit),
                None => base_hit,
            };
            let peel_blk = bx.create_block();
            let non_base_blk = bx.create_block();
            bx.ins().brif(peel_ok, peel_blk, &[], non_base_blk, &[]);

            bx.switch_to_block(peel_blk);
            if self.preemption_enabled {
                let next_r_peel = bx.ins().iadd_imm(cur_reds, -1);
                bx.def_var(self.var_reds, next_r_peel);
            }
            if let Some(rc) = base_clause.ret_const {
                let cv = bx.ins().iconst(types::I64, rc as i64);
                bx.def_var(self.var_x[0], cv);
            }
            if self.pinned_x_count > 1 {
                let peel_nil = bx.ins().iconst(types::I64, NIL_RAW as i64);
                for &vx in self.var_x.iter().take(self.pinned_x_count).skip(1) {
                    bx.def_var(vx, peel_nil);
                }
            }
            bx.ins().jump(cont_blk, &[]);

            bx.switch_to_block(non_base_blk);
        }

        let cur_ncd = self.current_ncd(bx);
        let ncd_ok = bx
            .ins()
            .icmp_imm(IntCC::UnsignedLessThan, cur_ncd, MAX_NATIVE_CALL_DEPTH);
        let prev_depth = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_DEPTH,
        );
        let cf_cap = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_FRAMES_CAP,
        );
        let cf_ok = bx.ins().icmp(IntCC::UnsignedLessThan, prev_depth, cf_cap);
        let g12 = match reds_ok {
            Some(ro) => bx.ins().band(ro, ncd_ok),
            None => ncd_ok,
        };
        let all_ok = bx.ins().band(g12, cf_ok);

        let fast_blk = bx.create_block();
        let slow_blk = bx.create_block();
        bx.ins().brif(all_ok, fast_blk, &[], slow_blk, &[]);

        bx.switch_to_block(fast_blk);
        let cur_mod32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        let _ = self.emit_store_packed_call_frame(bx, prev_depth, cur_mod32, (pc + 1) as u32);
        let next_reds = if self.preemption_enabled {
            bx.ins().iadd_imm(cur_reds, -1)
        } else {
            cur_reds
        };
        let next_ncd = bx.ins().iadd_imm(cur_ncd, 1);
        let call_args = self.emit_pack_fast_call_args(bx, next_reds, next_ncd, callee_arity);
        let call_inst = bx.ins().call(callee_fref, &call_args);
        let ret_x0 = bx.inst_results(call_inst)[0];
        let ret_ytop = bx.inst_results(call_inst)[1];
        let ret_ystack = bx.inst_results(call_inst)[2];
        let ret_reds = bx.inst_results(call_inst)[3];

        let low_b = bx.ins().band_imm(ret_x0, 0xFF);
        let is_sent = bx
            .ins()
            .icmp_imm(IntCC::Equal, low_b, ERR_SENTINEL_TAG as i64);
        let sent_blk = bx.create_block();
        let ok_blk = bx.create_block();
        bx.ins().brif(is_sent, sent_blk, &[], ok_blk, &[]);

        bx.switch_to_block(sent_blk);
        if self.is_fast_func() {
            let z32 = bx.ins().iconst(types::I32, 0);
            bx.ins().return_(&[ret_x0, z32, z32, z32]);
        } else {
            self.emit_reload_from_actor(bx);
            self.emit_check_sentinel(bx, ret_x0, None);
            bx.ins().jump(self.fault_bad_pc_blk, &[]);
        }

        bx.switch_to_block(ok_blk);
        bx.ins().store(
            MemFlags::trusted(),
            prev_depth,
            self.val_ctx,
            OFF_CTX_CALL_DEPTH,
        );
        self.emit_clamp_y_watermark(bx, prev_depth);
        bx.def_var(self.var_young_top, ret_ytop);
        bx.def_var(self.var_y_top, ret_ystack);
        bx.def_var(self.var_reds, ret_reds);
        bx.def_var(self.var_x[0], ret_x0);
        if self.pinned_x_count > 1 {
            let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
            for &vx in self.var_x.iter().take(self.pinned_x_count).skip(1) {
                bx.def_var(vx, nil_v);
            }
        }
        if self.preemption_enabled {
            let out_of_reds = bx.ins().icmp_imm(IntCC::Equal, ret_reds, 0);
            let post_yield_blk = bx.create_block();
            bx.ins()
                .brif(out_of_reds, post_yield_blk, &[], cont_blk, &[]);

            bx.switch_to_block(post_yield_blk);
            self.emit_sync_to_actor(bx, Some((pc + 1) as u32));
            let ky = bx.ins().iconst(types::I64, RAW_KIND_YIELD as i64);
            let z0 = bx.ins().iconst(types::I64, 0);
            self.emit_turn_exit(bx, ky, z0);
        } else {
            bx.ins().jump(cont_blk, &[]);
        }

        bx.switch_to_block(slow_blk);
        if self.is_fast_func() {
            self.emit_push_beam_frame_inline(bx, (pc + 1) as u32);
            let z32 = bx.ins().iconst(types::I32, 0);
            if self.preemption_enabled {
                let cur_r2 = bx.use_var(self.var_reds);
                let is_z = bx.ins().icmp_imm(IntCC::Equal, cur_r2, 0);
                let dec_r = bx.ins().iadd_imm(cur_r2, -1);
                let clamped_r = bx.ins().select(is_z, z32, dec_r);
                bx.def_var(self.var_reds, clamped_r);
                self.emit_sync_to_actor(bx, Some(target_pc));
                let exhausted = bx.ins().icmp_imm(IntCC::Equal, clamped_r, 0);
                let slow_yield_blk = bx.create_block();
                let slow_jump_blk = bx.create_block();
                bx.ins()
                    .brif(exhausted, slow_yield_blk, &[], slow_jump_blk, &[]);

                bx.switch_to_block(slow_yield_blk);
                let ky2 = bx.ins().iconst(types::I64, RAW_KIND_YIELD as i64);
                let z64 = bx.ins().iconst(types::I64, 0);
                self.emit_turn_exit(bx, ky2, z64);

                bx.switch_to_block(slow_jump_blk);
                let j_sent = bx
                    .ins()
                    .iconst(types::I64, sentinel_jump_local(target_pc) as i64);
                bx.ins().return_(&[j_sent, z32, z32, z32]);
            } else {
                self.emit_sync_to_actor(bx, Some(target_pc));
                let j_sent = bx
                    .ins()
                    .iconst(types::I64, sentinel_jump_local(target_pc) as i64);
                bx.ins().return_(&[j_sent, z32, z32, z32]);
            }
        } else {
            self.emit_push_beam_frame_inline(bx, (pc + 1) as u32);
            let tblk = self.target_block(target_pc);
            self.emit_reds_step_and_jump(bx, target_pc, tblk);
        }

        bx.switch_to_block(cont_blk);
        false
    }

    /// Direct native intra-module call between separately compiled functions in a large module:
    /// probes `func_fast_rx_ptrs[callee_idx]` (`CallConv::Tail`) first, then `func_jit_slots[callee_idx]`
    /// (`CallConv::SystemV`), falling back cleanly via `out_of_range_switch_blk` while warming up or at `ncd >= 64`.
    fn emit_inline_local_cross_func_call(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        pc: usize,
        target_pc: u32,
        is_tail: bool,
    ) -> bool {
        self.block_verified_slack = 0;
        self.known_x = [KnownRegType::Unknown; TRACKED_X_REGS];
        self.x_unboxed_fr = [None; 6];
        let Some(callee_idx) = self.module.func_slot_index_for_pc(target_pc) else {
            if !is_tail {
                self.emit_push_beam_frame_inline(bx, (pc + 1) as u32);
            }
            let tblk = self.target_block(target_pc);
            self.emit_reds_step_and_jump(bx, target_pc, tblk);
            return true;
        };
        let callee_arity = self.module.functions.get(callee_idx).map_or(6, |f| f.arity);
        let slow_blk = bx.create_block();
        let cont_blk = (!is_tail).then(|| bx.create_block());

        let cur_reds = bx.use_var(self.var_reds);
        let prev_ncd = self.current_ncd(bx);
        let ncd_ok = bx
            .ins()
            .icmp_imm(IntCC::UnsignedLessThan, prev_ncd, MAX_NATIVE_CALL_DEPTH);
        let prev_depth = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_DEPTH,
        );
        let g_base = if self.preemption_enabled {
            let reds_ok = bx.ins().icmp_imm(IntCC::UnsignedGreaterThan, cur_reds, 1);
            bx.ins().band(reds_ok, ncd_ok)
        } else {
            ncd_ok
        };
        let guards_ok = if !is_tail {
            let cf_cap = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CALL_FRAMES_CAP,
            );
            let cf_ok = bx.ins().icmp(IntCC::UnsignedLessThan, prev_depth, cf_cap);
            bx.ins().band(g_base, cf_ok)
        } else {
            g_base
        };
        let probe_fast_blk = bx.create_block();
        bx.ins().brif(guards_ok, probe_fast_blk, &[], slow_blk, &[]);

        bx.switch_to_block(probe_fast_blk);
        let fast_slots = self.load_cur_fast_func_slots_ptr(bx);
        let has_fast_slots = bx.ins().icmp_imm(IntCC::NotEqual, fast_slots, 0);
        let load_fast_blk = bx.create_block();
        let probe_sysv_blk = bx.create_block();
        bx.ins()
            .brif(has_fast_slots, load_fast_blk, &[], probe_sysv_blk, &[]);

        bx.switch_to_block(load_fast_blk);
        let fast_rx = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            fast_slots,
            (callee_idx * 8) as i32,
        );
        let fast_nz = bx.ins().icmp_imm(IntCC::NotEqual, fast_rx, 0);
        let fast_hit_blk = bx.create_block();
        bx.ins()
            .brif(fast_nz, fast_hit_blk, &[], probe_sysv_blk, &[]);

        // --- Fast `CallConv::Tail` Cross-Function Hit! ---
        bx.switch_to_block(fast_hit_blk);
        let f_mod32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        if !is_tail {
            let _ = self.emit_store_packed_call_frame(bx, prev_depth, f_mod32, (pc + 1) as u32);
        }
        let f_next_reds = if self.preemption_enabled {
            bx.ins().iadd_imm(cur_reds, -1)
        } else {
            cur_reds
        };
        let f_next_ncd = bx.ins().iadd_imm(prev_ncd, 1);
        let f_args = self.emit_pack_fast_call_args(bx, f_next_reds, f_next_ncd, callee_arity);
        let f_call = bx.ins().call_indirect(self.sig_fast_ref, fast_rx, &f_args);
        let f_ret_x0 = bx.inst_results(f_call)[0];
        let f_ret_ytop = bx.inst_results(f_call)[1];
        let f_ret_ystack = bx.inst_results(f_call)[2];
        let f_ret_reds = bx.inst_results(f_call)[3];

        let f_low_b = bx.ins().band_imm(f_ret_x0, 0xFF);
        let f_is_sent = bx
            .ins()
            .icmp_imm(IntCC::Equal, f_low_b, ERR_SENTINEL_TAG as i64);
        let f_sent_blk = bx.create_block();
        let f_done_blk = bx.create_block();
        bx.ins().brif(f_is_sent, f_sent_blk, &[], f_done_blk, &[]);

        bx.switch_to_block(f_sent_blk);
        if self.is_fast_func() {
            let z32 = bx.ins().iconst(types::I32, 0);
            bx.ins().return_(&[f_ret_x0, z32, z32, z32]);
        } else {
            self.emit_reload_from_actor(bx);
            self.emit_check_sentinel(bx, f_ret_x0, None);
            bx.ins().jump(self.fault_bad_pc_blk, &[]);
        }

        bx.switch_to_block(f_done_blk);
        bx.def_var(self.var_young_top, f_ret_ytop);
        bx.def_var(self.var_y_top, f_ret_ystack);
        bx.def_var(self.var_reds, f_ret_reds);
        bx.def_var(self.var_x[0], f_ret_x0);
        if self.pinned_x_count > 1 {
            let f_nil = bx.ins().iconst(types::I64, NIL_RAW as i64);
            for &vx in self.var_x.iter().take(self.pinned_x_count).skip(1) {
                bx.def_var(vx, f_nil);
            }
        }
        if let Some(cblk) = cont_blk {
            bx.ins().store(
                MemFlags::trusted(),
                prev_depth,
                self.val_ctx,
                OFF_CTX_CALL_DEPTH,
            );
            self.emit_clamp_y_watermark(bx, prev_depth);
            if self.preemption_enabled {
                let out_of_reds = bx.ins().icmp_imm(IntCC::Equal, f_ret_reds, 0);
                let f_yield_blk = bx.create_block();
                bx.ins().brif(out_of_reds, f_yield_blk, &[], cblk, &[]);
                bx.switch_to_block(f_yield_blk);
                self.emit_sync_to_actor(bx, Some((pc + 1) as u32));
                let ky = bx.ins().iconst(types::I64, RAW_KIND_YIELD as i64);
                let z0 = bx.ins().iconst(types::I64, 0);
                self.emit_turn_exit(bx, ky, z0);
            } else {
                bx.ins().jump(cblk, &[]);
            }
        } else if self.is_fast_func() {
            bx.ins()
                .return_(&[f_ret_x0, f_ret_ytop, f_ret_ystack, f_ret_reds]);
        } else {
            let cur_floor = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_NATIVE_FLOOR_DEPTH,
            );
            let at_fl = bx.ins().icmp(IntCC::Equal, prev_depth, cur_floor);
            let t_ret_blk = bx.create_block();
            let t_pop_blk = bx.create_block();
            bx.ins().brif(at_fl, t_ret_blk, &[], t_pop_blk, &[]);
            bx.switch_to_block(t_ret_blk);
            self.emit_sync_to_actor(bx, Some(pc as u32));
            let kd = bx.ins().iconst(types::I64, 0);
            self.emit_turn_exit(bx, kd, f_ret_x0);
            bx.switch_to_block(t_pop_blk);
            let c_pc = bx.ins().iconst(types::I64, pc as i64);
            let r = self.emit_callout(bx, OFF_H_POP_FRAME, f_ret_x0, c_pc);
            self.emit_check_sentinel(bx, r, None);
            bx.ins().jump(self.fault_bad_pc_blk, &[]);
        }

        // --- Secondary `SystemV` `FuncJitSlot` Hit Path ---
        bx.switch_to_block(probe_sysv_blk);
        let slots_base = self.load_cur_func_slots_ptr(bx);
        let has_slots = bx.ins().icmp_imm(IntCC::NotEqual, slots_base, 0);
        let probe_blk = bx.create_block();
        bx.ins().brif(has_slots, probe_blk, &[], slow_blk, &[]);

        bx.switch_to_block(probe_blk);
        let slot_off = (callee_idx as i64) * SIZE_FUNC_JIT_SLOT + (OFF_FJS_RX_PTR as i64);
        let slot_addr = bx.ins().iadd_imm(slots_base, slot_off);
        let rx_ptr = bx.ins().load(types::I64, MemFlags::trusted(), slot_addr, 0);
        let rx_nz = bx.ins().icmp_imm(IntCC::NotEqual, rx_ptr, 0);
        let hit_blk = bx.create_block();
        bx.ins().brif(rx_nz, hit_blk, &[], slow_blk, &[]);

        bx.switch_to_block(hit_blk);
        let prev_mod32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        let prev_root_lits = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_ROOT_LITS_PTR,
        );
        let prev_export_ics = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_EXPORT_ICS_PTR,
        );
        let prev_func_slots = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_FUNC_JIT_SLOTS_PTR,
        );
        let prev_fast_slots = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_FAST_FUNC_SLOTS_PTR,
        );
        let prev_fun_entry32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_FUN_ENTRY_ID,
        );
        let prev_floor32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_NATIVE_FLOOR_DEPTH,
        );
        let saved_ctx_ncd = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_NATIVE_CALL_DEPTH,
        );
        let callee_depth32 = if !is_tail {
            self.emit_store_packed_call_frame(bx, prev_depth, prev_mod32, (pc + 1) as u32)
        } else {
            prev_depth
        };

        bx.ins().store(
            MemFlags::trusted(),
            callee_depth32,
            self.val_ctx,
            OFF_CTX_NATIVE_FLOOR_DEPTH,
        );
        let next_ncd = bx.ins().iadd_imm(prev_ncd, 1);
        bx.ins().store(
            MemFlags::trusted(),
            next_ncd,
            self.val_ctx,
            OFF_CTX_NATIVE_CALL_DEPTH,
        );
        let next_reds = if self.preemption_enabled {
            bx.ins().iadd_imm(cur_reds, -1)
        } else {
            cur_reds
        };
        bx.def_var(self.var_reds, next_reds);
        self.emit_sync_to_actor(bx, Some(target_pc));

        let call_inst =
            bx.ins()
                .call_indirect(self.sig_entry_ref, rx_ptr, &[self.val_actor, self.val_ctx]);
        let ret_kind = bx.inst_results(call_inst)[0];
        let ret_payload = bx.inst_results(call_inst)[1];

        bx.ins().store(
            MemFlags::trusted(),
            saved_ctx_ncd,
            self.val_ctx,
            OFF_CTX_NATIVE_CALL_DEPTH,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_floor32,
            self.val_ctx,
            OFF_CTX_NATIVE_FLOOR_DEPTH,
        );

        let is_done = bx.ins().icmp_imm(IntCC::Equal, ret_kind, 0);
        let ret_done_blk = bx.create_block();
        let ret_other_blk = bx.create_block();
        bx.ins()
            .brif(is_done, ret_done_blk, &[], ret_other_blk, &[]);

        bx.switch_to_block(ret_done_blk);
        bx.ins().store(
            MemFlags::trusted(),
            prev_mod32,
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_root_lits,
            self.val_ctx,
            OFF_CTX_ROOT_LITS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_export_ics,
            self.val_ctx,
            OFF_CTX_EXPORT_ICS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_func_slots,
            self.val_ctx,
            OFF_CTX_FUNC_JIT_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_fast_slots,
            self.val_ctx,
            OFF_CTX_FAST_FUNC_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_fun_entry32,
            self.val_ctx,
            OFF_CTX_FUN_ENTRY_ID,
        );
        let nytop = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_YOUNG_TOP,
        );
        bx.def_var(self.var_young_top, nytop);
        let ny_stack = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_Y_TOP,
        );
        bx.def_var(self.var_y_top, ny_stack);
        let nreds = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_REDS,
        );
        bx.def_var(self.var_reds, nreds);
        bx.def_var(self.var_x[0], ret_payload);
        for i in 1..self.pinned_x_count {
            let nx = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_X0 + (i as i32) * 8,
            );
            bx.def_var(self.var_x[i], nx);
        }

        if let Some(cblk) = cont_blk {
            bx.ins().store(
                MemFlags::trusted(),
                prev_depth,
                self.val_ctx,
                OFF_CTX_CALL_DEPTH,
            );
            self.emit_clamp_y_watermark(bx, prev_depth);
            if self.preemption_enabled {
                let out_of_reds = bx.ins().icmp_imm(IntCC::Equal, nreds, 0);
                let post_yield_blk = bx.create_block();
                bx.ins().brif(out_of_reds, post_yield_blk, &[], cblk, &[]);

                bx.switch_to_block(post_yield_blk);
                self.emit_sync_to_actor(bx, Some((pc + 1) as u32));
                let ky = bx.ins().iconst(types::I64, RAW_KIND_YIELD as i64);
                let z0 = bx.ins().iconst(types::I64, 0);
                self.emit_turn_exit(bx, ky, z0);
            } else {
                bx.ins().jump(cblk, &[]);
            }
        } else if self.is_fast_func() {
            bx.ins().return_(&[ret_payload, nytop, ny_stack, nreds]);
        } else {
            let at_floor = bx.ins().icmp(IntCC::Equal, prev_depth, prev_floor32);
            let tail_ret_blk = bx.create_block();
            let tail_pop_blk = bx.create_block();
            bx.ins()
                .brif(at_floor, tail_ret_blk, &[], tail_pop_blk, &[]);

            bx.switch_to_block(tail_ret_blk);
            self.emit_sync_to_actor(bx, Some(pc as u32));
            let kd = bx.ins().iconst(types::I64, 0);
            self.emit_turn_exit(bx, kd, ret_payload);

            bx.switch_to_block(tail_pop_blk);
            let c_pc = bx.ins().iconst(types::I64, pc as i64);
            let r = self.emit_callout(bx, OFF_H_POP_FRAME, ret_payload, c_pc);
            self.emit_check_sentinel(bx, r, None);
            bx.ins().jump(self.fault_bad_pc_blk, &[]);
        }

        bx.switch_to_block(ret_other_blk);
        if self.is_fast_func() {
            self.emit_turn_exit(bx, ret_kind, ret_payload);
        } else {
            let is_sw = bx
                .ins()
                .icmp_imm(IntCC::Equal, ret_kind, RAW_KIND_MODULE_SWITCH as i64);
            let sw_check_blk = bx.create_block();
            let bubble_blk = bx.create_block();
            bx.ins().brif(is_sw, sw_check_blk, &[], bubble_blk, &[]);

            bx.switch_to_block(sw_check_blk);
            let now_mod = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_ACTIVE_MOD_ID,
            );
            let now_depth = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CALL_DEPTH,
            );
            let now_reds = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_REDS,
            );
            let target_pc32 = bx.ins().ireduce(types::I32, ret_payload);
            let rel_pc = bx.ins().iadd_imm(target_pc32, -(self.range_start as i64));
            let in_fn = bx.ins().icmp_imm(
                IntCC::UnsignedLessThan,
                rel_pc,
                (self.range_end - self.range_start) as i64,
            );
            let same_mod = bx.ins().icmp(IntCC::Equal, now_mod, prev_mod32);
            let ge_floor =
                bx.ins()
                    .icmp(IntCC::UnsignedGreaterThanOrEqual, now_depth, prev_floor32);
            let c12 = bx.ins().band(same_mod, ge_floor);
            let c34 = if self.preemption_enabled {
                let has_r = bx.ins().icmp_imm(IntCC::NotEqual, now_reds, 0);
                bx.ins().band(has_r, in_fn)
            } else {
                in_fn
            };
            let land_here = bx.ins().band(c12, c34);
            let land_blk = bx.create_block();
            bx.ins().brif(land_here, land_blk, &[], bubble_blk, &[]);

            bx.switch_to_block(land_blk);
            bx.ins().store(
                MemFlags::trusted(),
                prev_mod32,
                self.val_ctx,
                OFF_CTX_ACTIVE_MOD_ID,
            );
            bx.ins().store(
                MemFlags::trusted(),
                prev_root_lits,
                self.val_ctx,
                OFF_CTX_ROOT_LITS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                prev_export_ics,
                self.val_ctx,
                OFF_CTX_EXPORT_ICS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                prev_func_slots,
                self.val_ctx,
                OFF_CTX_FUNC_JIT_SLOTS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                prev_fast_slots,
                self.val_ctx,
                OFF_CTX_FAST_FUNC_SLOTS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                prev_fun_entry32,
                self.val_ctx,
                OFF_CTX_FUN_ENTRY_ID,
            );
            self.emit_reload_from_actor(bx);
            bx.def_var(self.var_disp_pc, target_pc32);
            bx.ins().jump(self.dispatch_blk, &[]);

            bx.switch_to_block(bubble_blk);
            self.emit_turn_exit(bx, ret_kind, ret_payload);
        }

        bx.switch_to_block(slow_blk);
        if !is_tail {
            self.emit_push_beam_frame_inline(bx, (pc + 1) as u32);
        }
        let tblk = self.target_block(target_pc);
        self.emit_reds_step_and_jump(bx, target_pc, tblk);

        if let Some(cblk) = cont_blk {
            bx.switch_to_block(cblk);
            false
        } else {
            true
        }
    }

    /// Lowers `BCallExt` and `BCallExtOnly` with:
    /// 1. Zero-callout inline canonical BIF fast paths for `erlang:'++'/2` and `lists:reverse/2`,
    /// 2. Register-passed `CallConv::Tail` native `ExportIC` calls (`EXPORT_IC_RX_FAST_TAG`), and
    /// 3. Full-coverage `SystemV` `ExportIC` / `rt_call_ext` fallbacks.
    fn emit_inline_call_ext(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        pc: usize,
        insn: Insn,
        is_tail: bool,
    ) -> bool {
        self.block_verified_slack = 0;
        let ext_idx = insn.imm_u32() as usize;
        let Some(&ext) = self.module.ext_calls.get(ext_idx) else {
            self.known_x = [KnownRegType::Unknown; TRACKED_X_REGS];
            self.x_unboxed_fr = [None; 6];
            bx.ins().jump(self.fault_bad_insn_blk, &[]);
            return true;
        };
        let ext_inline = self
            .module
            .ext_call_inline_kinds
            .get(ext_idx)
            .copied()
            .unwrap_or(ExtCallInlineKind::None);
        self.known_x = [KnownRegType::Unknown; TRACKED_X_REGS];
        self.x_unboxed_fr = [None; 6];
        self.inline_fast_ops += 1;

        let is_phash2_ext = ext.mod_atom == dreamvm_core_word::ATOM_ERLANG
            && Some(ext.fun_atom) == self.phash2_atom_id
            && (ext.arity == 1 || ext.arity == 2);
        if is_phash2_ext {
            let cont_blk = (!is_tail).then(|| bx.create_block());
            let slow_phash_blk = bx.create_block();
            let fast_en = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_FAST_BIF_ENABLED,
            );
            let gates = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_GATES,
            );
            let cur_reds = bx.use_var(self.var_reds);
            let en_ok = bx.ins().icmp_imm(IntCC::NotEqual, fast_en, 0);
            let gates_ok = bx.ins().icmp_imm(IntCC::Equal, gates, 0);
            let ok12 = bx.ins().band(en_ok, gates_ok);
            let can_fast = if self.preemption_enabled {
                let reds_ok = bx.ins().icmp_imm(IntCC::UnsignedGreaterThan, cur_reds, 1);
                bx.ins().band(ok12, reds_ok)
            } else {
                ok12
            };
            let do_phash_blk = bx.create_block();
            bx.ins()
                .brif(can_fast, do_phash_blk, &[], slow_phash_blk, &[]);

            bx.switch_to_block(do_phash_blk);
            let term_v = self.read_x(bx, 0);
            let range_v = if ext.arity == 2 {
                self.read_x(bx, 1)
            } else {
                bx.ins().iconst(types::I64, NON_VALUE_RAW as i64)
            };
            let res_v = self.emit_phash2_fast_call(bx, term_v, range_v);
            let ok_res = bx
                .ins()
                .icmp_imm(IntCC::NotEqual, res_v, NON_VALUE_RAW as i64);
            let hit_phash_blk = bx.create_block();
            bx.ins()
                .brif(ok_res, hit_phash_blk, &[], slow_phash_blk, &[]);

            bx.switch_to_block(hit_phash_blk);
            bx.def_var(self.var_x[0], res_v);
            let r_clamped_opt = if self.preemption_enabled {
                let r_after = bx.use_var(self.var_reds);
                let is_z = bx.ins().icmp_imm(IntCC::Equal, r_after, 0);
                let r_dec = bx.ins().iadd_imm(r_after, -1);
                let z32 = bx.ins().iconst(types::I32, 0);
                let r_clamped = bx.ins().select(is_z, z32, r_dec);
                bx.def_var(self.var_reds, r_clamped);
                Some(r_clamped)
            } else {
                None
            };
            if let Some(cblk) = cont_blk {
                if self.pinned_x_count > 1 {
                    let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                    for &vx in self.var_x.iter().take(self.pinned_x_count).skip(1) {
                        bx.def_var(vx, nil_v);
                    }
                }
                if let Some(r_clamped) = r_clamped_opt {
                    let out_of_reds = bx.ins().icmp_imm(IntCC::Equal, r_clamped, 0);
                    let ph_yield_blk = bx.create_block();
                    bx.ins().brif(out_of_reds, ph_yield_blk, &[], cblk, &[]);

                    bx.switch_to_block(ph_yield_blk);
                    self.emit_sync_to_actor(bx, Some((pc + 1) as u32));
                    let ky = bx.ins().iconst(types::I64, RAW_KIND_YIELD as i64);
                    let z0 = bx.ins().iconst(types::I64, 0);
                    self.emit_turn_exit(bx, ky, z0);
                } else {
                    bx.ins().jump(cblk, &[]);
                }
            } else {
                self.emit_tail_return_value(bx, pc, res_v);
            }

            bx.switch_to_block(slow_phash_blk);
            let packed = (ext_idx as u64) | (u64::from(is_tail) << 32);
            let a = bx.ins().iconst(types::I64, packed as i64);
            let b = bx.ins().iconst(types::I64, pc as i64);
            let r = self.emit_callout(bx, OFF_H_CALL_EXT, a, b);
            self.emit_check_sentinel(bx, r, None);
            if let Some(cblk) = cont_blk {
                bx.ins().jump(cblk, &[]);
                bx.switch_to_block(cblk);
                self.set_x_type(0, KnownRegType::SmallI61);
                return false;
            }
            bx.ins().jump(self.fault_bad_pc_blk, &[]);
            return true;
        }

        if ext_inline != ExtCallInlineKind::None {
            let cont_blk = (!is_tail).then(|| bx.create_block());
            let done_fast_blk = bx.create_block();
            bx.append_block_param(done_fast_blk, types::I64);
            let slow_bif_blk = bx.create_block();
            let fast_en = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_FAST_BIF_ENABLED,
            );
            let gates = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_GATES,
            );
            let cur_reds = bx.use_var(self.var_reds);
            let en_ok = bx.ins().icmp_imm(IntCC::NotEqual, fast_en, 0);
            let gates_ok = bx.ins().icmp_imm(IntCC::Equal, gates, 0);
            let ok12 = bx.ins().band(en_ok, gates_ok);
            let can_fast = if self.preemption_enabled {
                let reds_ok = bx.ins().icmp_imm(IntCC::UnsignedGreaterThan, cur_reds, 1);
                bx.ins().band(ok12, reds_ok)
            } else {
                ok12
            };
            let chk_nil_blk = bx.create_block();
            bx.ins().brif(can_fast, chk_nil_blk, &[], slow_bif_blk, &[]);

            bx.switch_to_block(chk_nil_blk);
            let x0 = self.read_x(bx, 0);
            let x1 = self.read_x(bx, 1);
            let x0_is_nil = bx.ins().icmp_imm(IntCC::Equal, x0, NIL_RAW as i64);
            let chk_cons_blk = bx.create_block();
            bx.ins().brif(
                x0_is_nil,
                done_fast_blk,
                &[BlockArg::Value(x1)],
                chk_cons_blk,
                &[],
            );

            bx.switch_to_block(chk_cons_blk);
            let tag0 = bx.ins().band_imm(x0, TAG_MASK as i64);
            let is_cons = bx.ins().icmp_imm(IntCC::Equal, tag0, TAG_CONS as i64);
            let low5 = bx.ins().band_imm(x0, 0x1F);
            let not_det = bx.ins().icmp_imm(
                IntCC::NotEqual,
                low5,
                ((SPACE_DETACHED as i64) << 3) | (TAG_CONS as i64),
            );
            let try_single = bx.ins().band(is_cons, not_det);
            let load_tl_blk = bx.create_block();
            let single_cell_blk = bx.create_block();
            bx.ins()
                .brif(try_single, load_tl_blk, &[], slow_bif_blk, &[]);

            bx.switch_to_block(load_tl_blk);
            let c_ptr = self.resolve_direct_ptr(bx, x0);
            let tl = bx.ins().load(types::I64, MemFlags::trusted(), c_ptr, 8);
            let tl_nil = bx.ins().icmp_imm(IntCC::Equal, tl, NIL_RAW as i64);
            bx.ins()
                .brif(tl_nil, single_cell_blk, &[], slow_bif_blk, &[]);

            // Both `[H] ++ Rhs` (`ErlangListAppend2`) and `lists:reverse([H], Rhs)` (`ListsReverse2`)
            // produce `[H | Rhs]`! When `ErlangListAppend2` also sees `Rhs == []`, reuse `x0` with 0 allocs!
            bx.switch_to_block(single_cell_blk);
            let alloc_chk_blk = if ext_inline == ExtCallInlineKind::ErlangListAppend2 {
                let x1_is_nil = bx.ins().icmp_imm(IntCC::Equal, x1, NIL_RAW as i64);
                let need_alloc_blk = bx.create_block();
                bx.ins().brif(
                    x1_is_nil,
                    done_fast_blk,
                    &[BlockArg::Value(x0)],
                    need_alloc_blk,
                    &[],
                );
                bx.switch_to_block(need_alloc_blk);
                need_alloc_blk
            } else {
                single_cell_blk
            };
            let _ = alloc_chk_blk;
            let cur_yt = bx.use_var(self.var_young_top);
            let next_yt = bx.ins().iadd_imm(cur_yt, 2);
            let lim = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_YOUNG_LIMIT,
            );
            let fits = bx.ins().icmp(IntCC::UnsignedLessThanOrEqual, next_yt, lim);
            let alloc_1_blk = bx.create_block();
            bx.ins().brif(fits, alloc_1_blk, &[], slow_bif_blk, &[]);

            bx.switch_to_block(alloc_1_blk);
            let hd = bx.ins().load(types::I64, MemFlags::trusted(), c_ptr, 0);
            let yt64 = bx.ins().uextend(types::I64, cur_yt);
            let boff = bx.ins().ishl_imm(yt64, 3);
            let ybase = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_SPACES,
            );
            let dst_ptr = bx.ins().iadd(ybase, boff);
            bx.ins().store(MemFlags::trusted(), hd, dst_ptr, 0);
            bx.ins().store(MemFlags::trusted(), x1, dst_ptr, 8);
            bx.def_var(self.var_young_top, next_yt);
            let sh = bx.ins().ishl_imm(yt64, 5);
            let cons_w = bx.ins().bor_imm(sh, TAG_CONS as i64);
            bx.ins().jump(done_fast_blk, &[BlockArg::Value(cons_w)]);

            bx.switch_to_block(done_fast_blk);
            let fast_res = bx.block_params(done_fast_blk)[0];
            bx.def_var(self.var_x[0], fast_res);
            if self.preemption_enabled {
                let next_r = bx.ins().iadd_imm(cur_reds, -1);
                bx.def_var(self.var_reds, next_r);
            }
            if let Some(cblk) = cont_blk {
                if self.pinned_x_count > 1 {
                    let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                    for &vx in self.var_x.iter().take(self.pinned_x_count).skip(1) {
                        bx.def_var(vx, nil_v);
                    }
                }
                bx.ins().jump(cblk, &[]);
            } else {
                self.emit_tail_return_value(bx, pc, fast_res);
            }

            bx.switch_to_block(slow_bif_blk);
            if let Some(cblk) = cont_blk {
                let kind_u64 = ext_inline as u64;
                let packed_flags = (pc as u64) | (kind_u64 << 33);
                let a = bx.ins().iconst(types::I64, packed_flags as i64);
                let b = bx.ins().iconst(types::I64, ext_idx as i64);
                let r = self.emit_callout(bx, OFF_H_FAST_EXT_BIF, a, b);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cblk, &[]);

                bx.switch_to_block(cblk);
                return false;
            }
            // Tail slow path falls right through to the `ExportIC` / `OFF_H_CALL_EXT` path below!
        }

        let slow_blk = bx.create_block();
        let cont_blk = (!is_tail).then(|| bx.create_block());

        let ics_base = self.load_cur_export_ics_ptr(bx);
        let has_ics = bx.ins().icmp_imm(IntCC::NotEqual, ics_base, 0);
        let probe_blk = bx.create_block();
        bx.ins().brif(has_ics, probe_blk, &[], slow_blk, &[]);

        bx.switch_to_block(probe_blk);
        let ic_ptr = bx
            .ins()
            .iadd_imm(ics_base, (ext.export_ic_idx as i64) * SIZE_EXPORT_IC);
        let cached_ep = bx
            .ins()
            .load(types::I64, MemFlags::trusted(), ic_ptr, OFF_EIC_EPOCH);
        let rx_ptr = bx
            .ins()
            .load(types::I64, MemFlags::trusted(), ic_ptr, OFF_EIC_RX_PTR);
        let mod_and_pc = bx
            .ins()
            .load(types::I64, MemFlags::trusted(), ic_ptr, OFF_EIC_MOD_AND_PC);
        let ep_nz = bx.ins().icmp_imm(IntCC::NotEqual, cached_ep, 0);
        let rx_tag = bx.ins().band_imm(rx_ptr, EXPORT_IC_RX_TAG_MASK as i64);
        let rx_tagged = bx.ins().icmp_imm(IntCC::NotEqual, rx_tag, 0);
        let ic_armed = bx.ins().band(ep_nz, rx_tagged);
        let epoch_blk = bx.create_block();
        bx.ins().brif(ic_armed, epoch_blk, &[], slow_blk, &[]);

        bx.switch_to_block(epoch_blk);
        let target_mod64 = bx.ins().ushr_imm(mod_and_pc, 32);
        let epochs_len = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_MOD_EPOCHS_LEN,
        );
        let views_len = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_MOD_VIEWS_LEN,
        );
        let in_ep = bx
            .ins()
            .icmp(IntCC::UnsignedLessThan, target_mod64, epochs_len);
        let in_vw = bx
            .ins()
            .icmp(IntCC::UnsignedLessThan, target_mod64, views_len);
        let in_bounds = bx.ins().band(in_ep, in_vw);
        let check_ep_blk = bx.create_block();
        bx.ins().brif(in_bounds, check_ep_blk, &[], slow_blk, &[]);

        bx.switch_to_block(check_ep_blk);
        let epochs_base = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_MOD_EPOCHS_PTR,
        );
        let ep_off = bx.ins().ishl_imm(target_mod64, 3);
        let ep_addr = bx.ins().iadd(epochs_base, ep_off);
        let live_ep = bx.ins().load(types::I64, MemFlags::trusted(), ep_addr, 0);
        let ep_match = bx.ins().icmp(IntCC::Equal, live_ep, cached_ep);
        let cur_reds = bx.use_var(self.var_reds);
        let ep_and_reds = if self.preemption_enabled {
            let reds_ok = bx.ins().icmp_imm(IntCC::UnsignedGreaterThan, cur_reds, 1);
            bx.ins().band(ep_match, reds_ok)
        } else {
            ep_match
        };
        let ep_ok_blk = bx.create_block();
        bx.ins().brif(ep_and_reds, ep_ok_blk, &[], slow_blk, &[]);

        bx.switch_to_block(ep_ok_blk);
        let prev_ncd = self.current_ncd(bx);
        let prev_depth = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_DEPTH,
        );
        let open_ic_blk = bx.create_block();

        // Closed-World Direct-Call & Leaf-Inlined AOT (`--codegen aot-closed`):
        // Validated against `live_ep == cached_ep` AND `rx_ptr == (func_addr(imp_fref) | FAST_TAG)`
        // (`1`-insn PC-relative `lea`/`adrp+add`) so `code:load_binary/3` or `code:purge/1` at
        // runtime falls back cleanly to V2 without ever calling stale V1 code!
        if let Some(&(imp_fref, closed_base, closed_leaf)) =
            self.closed_ext_callees
                .get(&(ext.mod_atom, ext.fun_atom, ext.arity))
        {
            let fast_en = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_FAST_BIF_ENABLED,
            );
            let gates = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_GATES,
            );
            let en_ok = bx.ins().icmp_imm(IntCC::NotEqual, fast_en, 0);
            let gates_ok = bx.ins().icmp_imm(IntCC::Equal, gates, 0);
            let cw_allowed = bx.ins().band(en_ok, gates_ok);
            let cw_rx_chk_blk = bx.create_block();
            bx.ins().brif(cw_allowed, cw_rx_chk_blk, &[], slow_blk, &[]);

            bx.switch_to_block(cw_rx_chk_blk);
            let imp_addr = bx.ins().func_addr(types::I64, imp_fref);
            let exp_rx = bx.ins().bor_imm(imp_addr, EXPORT_IC_RX_FAST_TAG as i64);
            let rx_eq_imp = bx.ins().icmp(IntCC::Equal, rx_ptr, exp_rx);
            let cw_hit_blk = bx.create_block();
            bx.ins().brif(rx_eq_imp, cw_hit_blk, &[], open_ic_blk, &[]);

            bx.switch_to_block(cw_hit_blk);
            if let Some(leaf) = closed_leaf {
                let leaf_ok_blk = bx.create_block();
                bx.append_block_param(leaf_ok_blk, types::I64);
                self.emit_closed_pure_leaf(bx, leaf, leaf_ok_blk, slow_blk);

                bx.switch_to_block(leaf_ok_blk);
                let leaf_res = bx.block_params(leaf_ok_blk)[0];
                let nec = bx.ins().load(
                    types::I64,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_NATIVE_EXT_CALLS,
                );
                let nec_next = bx.ins().iadd_imm(nec, 1);
                bx.ins().store(
                    MemFlags::trusted(),
                    nec_next,
                    self.val_ctx,
                    OFF_CTX_NATIVE_EXT_CALLS,
                );
                bx.def_var(self.var_x[0], leaf_res);
                if self.preemption_enabled {
                    let next_r = bx.ins().iadd_imm(cur_reds, -1);
                    bx.def_var(self.var_reds, next_r);
                }
                if let Some(cblk) = cont_blk {
                    if self.pinned_x_count > 1 {
                        let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                        for &vx in self.var_x.iter().take(self.pinned_x_count).skip(1) {
                            bx.def_var(vx, nil_v);
                        }
                    }
                    bx.ins().jump(cblk, &[]);
                } else {
                    self.emit_tail_return_value(bx, pc, leaf_res);
                }
            } else {
                if let Some(base_clause) = closed_base {
                    let x0_pre = self.read_x(bx, 0);
                    let base_hit = match base_clause.guard {
                        PureBaseGuard::ExactImm { expected } => {
                            bx.ins().icmp_imm(IntCC::Equal, x0_pre, expected as i64)
                        }
                        PureBaseGuard::MaskPairImm { mask, expected } => {
                            let masked = bx.ins().band_imm(x0_pre, mask as i64);
                            bx.ins().icmp_imm(IntCC::Equal, masked, expected as i64)
                        }
                    };
                    let peel_blk = bx.create_block();
                    let non_base_blk = bx.create_block();
                    bx.ins().brif(base_hit, peel_blk, &[], non_base_blk, &[]);

                    bx.switch_to_block(peel_blk);
                    let nec = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        self.val_ctx,
                        OFF_CTX_NATIVE_EXT_CALLS,
                    );
                    let nec_next = bx.ins().iadd_imm(nec, 1);
                    bx.ins().store(
                        MemFlags::trusted(),
                        nec_next,
                        self.val_ctx,
                        OFF_CTX_NATIVE_EXT_CALLS,
                    );
                    let peel_res = if let Some(rc) = base_clause.ret_const {
                        let cv = bx.ins().iconst(types::I64, rc as i64);
                        bx.def_var(self.var_x[0], cv);
                        cv
                    } else {
                        x0_pre
                    };
                    if self.preemption_enabled {
                        let next_r = bx.ins().iadd_imm(cur_reds, -1);
                        bx.def_var(self.var_reds, next_r);
                    }
                    if let Some(cblk) = cont_blk {
                        if self.pinned_x_count > 1 {
                            let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                            for &vx in self.var_x.iter().take(self.pinned_x_count).skip(1) {
                                bx.def_var(vx, nil_v);
                            }
                        }
                        bx.ins().jump(cblk, &[]);
                    } else {
                        self.emit_tail_return_value(bx, pc, peel_res);
                    }
                    bx.switch_to_block(non_base_blk);
                }

                let cw_ncd_ok =
                    bx.ins()
                        .icmp_imm(IntCC::UnsignedLessThan, prev_ncd, MAX_NATIVE_CALL_DEPTH);
                let cw_all_ok = if !is_tail {
                    let cf_cap = bx.ins().load(
                        types::I32,
                        MemFlags::trusted(),
                        self.val_ctx,
                        OFF_CTX_CALL_FRAMES_CAP,
                    );
                    let cf_ok = bx.ins().icmp(IntCC::UnsignedLessThan, prev_depth, cf_cap);
                    bx.ins().band(cw_ncd_ok, cf_ok)
                } else {
                    cw_ncd_ok
                };
                let cw_call_blk = bx.create_block();
                bx.ins().brif(cw_all_ok, cw_call_blk, &[], slow_blk, &[]);

                bx.switch_to_block(cw_call_blk);
                let nec = bx.ins().load(
                    types::I64,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_NATIVE_EXT_CALLS,
                );
                let nec_next = bx.ins().iadd_imm(nec, 1);
                bx.ins().store(
                    MemFlags::trusted(),
                    nec_next,
                    self.val_ctx,
                    OFF_CTX_NATIVE_EXT_CALLS,
                );
                self.emit_fast_ext_call_body(
                    bx,
                    pc,
                    ext.arity,
                    cont_blk,
                    target_mod64,
                    cur_reds,
                    prev_ncd,
                    prev_depth,
                    FastExtCallee::Direct(imp_fref),
                );
            }
        } else {
            bx.ins().jump(open_ic_blk, &[]);
        }

        bx.switch_to_block(open_ic_blk);
        let ncd_ok = bx
            .ins()
            .icmp_imm(IntCC::UnsignedLessThan, prev_ncd, MAX_NATIVE_CALL_DEPTH);
        let all_ok = if !is_tail {
            let cf_cap = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CALL_FRAMES_CAP,
            );
            let cf_ok = bx.ins().icmp(IntCC::UnsignedLessThan, prev_depth, cf_cap);
            bx.ins().band(ncd_ok, cf_ok)
        } else {
            ncd_ok
        };
        let dispatch_abi_blk = bx.create_block();
        bx.ins().brif(all_ok, dispatch_abi_blk, &[], slow_blk, &[]);

        bx.switch_to_block(dispatch_abi_blk);
        let nec = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_NATIVE_EXT_CALLS,
        );
        let nec_next = bx.ins().iadd_imm(nec, 1);
        bx.ins().store(
            MemFlags::trusted(),
            nec_next,
            self.val_ctx,
            OFF_CTX_NATIVE_EXT_CALLS,
        );

        let clean_rx = bx.ins().band_imm(rx_ptr, !(EXPORT_IC_RX_TAG_MASK as i64));
        let is_fast_abi = bx
            .ins()
            .icmp_imm(IntCC::Equal, rx_tag, EXPORT_IC_RX_FAST_TAG as i64);
        let fast_ext_blk = bx.create_block();
        let sysv_ext_blk = bx.create_block();
        bx.ins()
            .brif(is_fast_abi, fast_ext_blk, &[], sysv_ext_blk, &[]);

        // --- Ultra-Fast `CallConv::Tail` Cross-Module `ExportIC` Hit! ---
        bx.switch_to_block(fast_ext_blk);
        self.emit_fast_ext_call_body(
            bx,
            pc,
            ext.arity,
            cont_blk,
            target_mod64,
            cur_reds,
            prev_ncd,
            prev_depth,
            FastExtCallee::Indirect(clean_rx),
        );

        // --- Secondary `SystemV` `ExportIC` Hit Path (`EXPORT_IC_RX_SYSV_TAG`) ---
        bx.switch_to_block(sysv_ext_blk);
        let is_sysv_abi = bx
            .ins()
            .icmp_imm(IntCC::Equal, rx_tag, EXPORT_IC_RX_SYSV_TAG as i64);
        let hit_blk = bx.create_block();
        bx.ins().brif(is_sysv_abi, hit_blk, &[], slow_blk, &[]);

        bx.switch_to_block(hit_blk);
        let prev_mod32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        let prev_root_lits = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_ROOT_LITS_PTR,
        );
        let prev_export_ics = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_EXPORT_ICS_PTR,
        );
        let prev_func_slots = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_FUNC_JIT_SLOTS_PTR,
        );
        let prev_fast_slots = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_FAST_FUNC_SLOTS_PTR,
        );
        let prev_fun_entry32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_FUN_ENTRY_ID,
        );
        let prev_floor32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_NATIVE_FLOOR_DEPTH,
        );
        let saved_ctx_ncd = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_NATIVE_CALL_DEPTH,
        );

        let callee_depth32 = if !is_tail {
            self.emit_store_packed_call_frame(bx, prev_depth, prev_mod32, (pc + 1) as u32)
        } else {
            prev_depth
        };

        let target_mod32 = bx.ins().ireduce(types::I32, target_mod64);
        let entry_pc32 = bx.ins().ireduce(types::I32, mod_and_pc);
        let views_base = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_MOD_VIEWS_PTR,
        );
        let view_off = bx.ins().imul_imm(target_mod64, SIZE_JIT_MOD_VIEW as i64);
        let view_ptr = bx.ins().iadd(views_base, view_off);
        let target_x_need = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            view_ptr,
            OFF_MV_X_REGS_NEEDED,
        );
        let cur_x_window = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_X_WINDOW,
        );
        let next_x_window = bx.ins().umax(cur_x_window, target_x_need);
        bx.ins().store(
            MemFlags::trusted(),
            next_x_window,
            self.val_ctx,
            OFF_CTX_X_WINDOW,
        );
        let target_lits =
            bx.ins()
                .load(types::I64, MemFlags::trusted(), view_ptr, OFF_MV_ROOT_LITS);
        let target_ics =
            bx.ins()
                .load(types::I64, MemFlags::trusted(), view_ptr, OFF_MV_EXPORT_ICS);
        let target_func_slots = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            view_ptr,
            OFF_MV_FUNC_JIT_SLOTS,
        );
        let target_fast_slots = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            view_ptr,
            OFF_MV_FAST_FUNC_SLOTS,
        );
        let target_fe64 = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            view_ptr,
            OFF_MV_FUN_ENTRY_ID,
        );
        let target_fe32 = bx.ins().ireduce(types::I32, target_fe64);

        bx.ins().store(
            MemFlags::trusted(),
            target_mod32,
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        bx.ins().store(
            MemFlags::trusted(),
            target_fe32,
            self.val_ctx,
            OFF_CTX_FUN_ENTRY_ID,
        );
        bx.ins().store(
            MemFlags::trusted(),
            target_lits,
            self.val_ctx,
            OFF_CTX_ROOT_LITS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            target_ics,
            self.val_ctx,
            OFF_CTX_EXPORT_ICS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            target_func_slots,
            self.val_ctx,
            OFF_CTX_FUNC_JIT_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            target_fast_slots,
            self.val_ctx,
            OFF_CTX_FAST_FUNC_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            callee_depth32,
            self.val_ctx,
            OFF_CTX_NATIVE_FLOOR_DEPTH,
        );
        let next_ncd = bx.ins().iadd_imm(prev_ncd, 1);
        bx.ins().store(
            MemFlags::trusted(),
            next_ncd,
            self.val_ctx,
            OFF_CTX_NATIVE_CALL_DEPTH,
        );

        if self.preemption_enabled {
            let next_reds = bx.ins().iadd_imm(cur_reds, -1);
            bx.def_var(self.var_reds, next_reds);
        }
        self.emit_sync_to_actor(bx, None);
        bx.ins().store(
            MemFlags::trusted(),
            entry_pc32,
            self.val_actor,
            OFF_ACTOR_PC,
        );

        let call_inst = bx.ins().call_indirect(
            self.sig_entry_ref,
            clean_rx,
            &[self.val_actor, self.val_ctx],
        );
        let ret_kind = bx.inst_results(call_inst)[0];
        let ret_payload = bx.inst_results(call_inst)[1];

        bx.ins().store(
            MemFlags::trusted(),
            saved_ctx_ncd,
            self.val_ctx,
            OFF_CTX_NATIVE_CALL_DEPTH,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_floor32,
            self.val_ctx,
            OFF_CTX_NATIVE_FLOOR_DEPTH,
        );

        let is_done = bx.ins().icmp_imm(IntCC::Equal, ret_kind, 0);
        let ret_done_blk = bx.create_block();
        let ret_other_blk = bx.create_block();
        bx.ins()
            .brif(is_done, ret_done_blk, &[], ret_other_blk, &[]);

        bx.switch_to_block(ret_done_blk);
        bx.ins().store(
            MemFlags::trusted(),
            prev_mod32,
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_root_lits,
            self.val_ctx,
            OFF_CTX_ROOT_LITS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_export_ics,
            self.val_ctx,
            OFF_CTX_EXPORT_ICS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_func_slots,
            self.val_ctx,
            OFF_CTX_FUNC_JIT_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_fast_slots,
            self.val_ctx,
            OFF_CTX_FAST_FUNC_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            prev_fun_entry32,
            self.val_ctx,
            OFF_CTX_FUN_ENTRY_ID,
        );
        let nytop = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_YOUNG_TOP,
        );
        bx.def_var(self.var_young_top, nytop);
        let ny_stack = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_Y_TOP,
        );
        bx.def_var(self.var_y_top, ny_stack);
        let nreds = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_actor,
            OFF_ACTOR_REDS,
        );
        bx.def_var(self.var_reds, nreds);
        bx.def_var(self.var_x[0], ret_payload);
        for i in 1..self.pinned_x_count {
            let nx = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_X0 + (i as i32) * 8,
            );
            bx.def_var(self.var_x[i], nx);
        }

        if let Some(cblk) = cont_blk {
            bx.ins().store(
                MemFlags::trusted(),
                prev_depth,
                self.val_ctx,
                OFF_CTX_CALL_DEPTH,
            );
            self.emit_clamp_y_watermark(bx, prev_depth);
            if self.preemption_enabled {
                let out_of_reds = bx.ins().icmp_imm(IntCC::Equal, nreds, 0);
                let post_yield_blk = bx.create_block();
                bx.ins().brif(out_of_reds, post_yield_blk, &[], cblk, &[]);

                bx.switch_to_block(post_yield_blk);
                self.emit_sync_to_actor(bx, Some((pc + 1) as u32));
                let ky = bx.ins().iconst(types::I64, RAW_KIND_YIELD as i64);
                let z0 = bx.ins().iconst(types::I64, 0);
                self.emit_turn_exit(bx, ky, z0);
            } else {
                bx.ins().jump(cblk, &[]);
            }
        } else if self.is_fast_func() {
            bx.ins().return_(&[ret_payload, nytop, ny_stack, nreds]);
        } else {
            let at_floor = bx.ins().icmp(IntCC::Equal, prev_depth, prev_floor32);
            let tail_ret_blk = bx.create_block();
            let tail_pop_blk = bx.create_block();
            bx.ins()
                .brif(at_floor, tail_ret_blk, &[], tail_pop_blk, &[]);

            bx.switch_to_block(tail_ret_blk);
            self.emit_sync_to_actor(bx, Some(pc as u32));
            let kd = bx.ins().iconst(types::I64, 0);
            self.emit_turn_exit(bx, kd, ret_payload);

            bx.switch_to_block(tail_pop_blk);
            let c_pc = bx.ins().iconst(types::I64, pc as i64);
            let r = self.emit_callout(bx, OFF_H_POP_FRAME, ret_payload, c_pc);
            self.emit_check_sentinel(bx, r, None);
            bx.ins().jump(self.fault_bad_pc_blk, &[]);
        }

        bx.switch_to_block(ret_other_blk);
        if self.is_fast_func() {
            self.emit_turn_exit(bx, ret_kind, ret_payload);
        } else {
            let is_sw = bx
                .ins()
                .icmp_imm(IntCC::Equal, ret_kind, RAW_KIND_MODULE_SWITCH as i64);
            let sw_check_blk = bx.create_block();
            let bubble_blk = bx.create_block();
            bx.ins().brif(is_sw, sw_check_blk, &[], bubble_blk, &[]);

            bx.switch_to_block(sw_check_blk);
            let now_mod = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_ACTIVE_MOD_ID,
            );
            let now_depth = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CALL_DEPTH,
            );
            let now_reds = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_REDS,
            );
            let same_mod = bx.ins().icmp(IntCC::Equal, now_mod, prev_mod32);
            let ge_floor =
                bx.ins()
                    .icmp(IntCC::UnsignedGreaterThanOrEqual, now_depth, prev_floor32);
            let land_cond1 = bx.ins().band(same_mod, ge_floor);
            let land_here = if self.preemption_enabled {
                let has_r = bx.ins().icmp_imm(IntCC::NotEqual, now_reds, 0);
                bx.ins().band(land_cond1, has_r)
            } else {
                land_cond1
            };
            let land_blk = bx.create_block();
            bx.ins().brif(land_here, land_blk, &[], bubble_blk, &[]);

            bx.switch_to_block(land_blk);
            bx.ins().store(
                MemFlags::trusted(),
                prev_root_lits,
                self.val_ctx,
                OFF_CTX_ROOT_LITS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                prev_export_ics,
                self.val_ctx,
                OFF_CTX_EXPORT_ICS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                prev_func_slots,
                self.val_ctx,
                OFF_CTX_FUNC_JIT_SLOTS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                prev_fast_slots,
                self.val_ctx,
                OFF_CTX_FAST_FUNC_SLOTS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                prev_fun_entry32,
                self.val_ctx,
                OFF_CTX_FUN_ENTRY_ID,
            );
            self.emit_reload_from_actor(bx);
            let target_pc32 = bx.ins().ireduce(types::I32, ret_payload);
            self.emit_dispatch_synced_local_pc(bx, target_pc32, ret_payload);

            bx.switch_to_block(bubble_blk);
            self.emit_turn_exit(bx, ret_kind, ret_payload);
        }

        // --- Slow Path (`rt_call_ext` — populates `ExportIC` & dispatches BIFs/uncompiled callees) ---
        bx.switch_to_block(slow_blk);
        let tail_u64 = u64::from(is_tail);
        let packed = (insn.imm_u32() as u64) | (tail_u64 << 32);
        let a = bx.ins().iconst(types::I64, packed as i64);
        let b = bx.ins().iconst(types::I64, pc as i64);
        let r = self.emit_callout(bx, OFF_H_CALL_EXT, a, b);
        self.emit_check_sentinel(bx, r, None);
        if let Some(cblk) = cont_blk {
            bx.ins().jump(cblk, &[]);
            bx.switch_to_block(cblk);
            false
        } else {
            bx.ins().jump(self.fault_bad_pc_blk, &[]);
            true
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_fast_ext_call_body(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        pc: usize,
        callee_arity: u8,
        cont_blk: Option<Block>,
        target_mod64: Value,
        cur_reds: Value,
        prev_ncd: Value,
        prev_depth: Value,
        callee: FastExtCallee,
    ) {
        let f_prev_mod32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        let f_prev_root_lits = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_ROOT_LITS_PTR,
        );
        let f_prev_export_ics = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_EXPORT_ICS_PTR,
        );
        let f_prev_func_slots = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_FUNC_JIT_SLOTS_PTR,
        );
        let f_prev_fast_slots = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_FAST_FUNC_SLOTS_PTR,
        );
        let f_prev_fun_entry32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_FUN_ENTRY_ID,
        );
        let f_prev_floor32 = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_NATIVE_FLOOR_DEPTH,
        );
        if cont_blk.is_some() {
            let _ =
                self.emit_store_packed_call_frame(bx, prev_depth, f_prev_mod32, (pc + 1) as u32);
        }
        let f_target_mod32 = bx.ins().ireduce(types::I32, target_mod64);
        let f_views_base = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_MOD_VIEWS_PTR,
        );
        let f_view_off = bx.ins().imul_imm(target_mod64, SIZE_JIT_MOD_VIEW as i64);
        let f_view_ptr = bx.ins().iadd(f_views_base, f_view_off);
        let f_target_x_need = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            f_view_ptr,
            OFF_MV_X_REGS_NEEDED,
        );
        let f_cur_x_window = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_X_WINDOW,
        );
        let f_next_x_window = bx.ins().umax(f_cur_x_window, f_target_x_need);
        bx.ins().store(
            MemFlags::trusted(),
            f_next_x_window,
            self.val_ctx,
            OFF_CTX_X_WINDOW,
        );
        let f_target_lits = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            f_view_ptr,
            OFF_MV_ROOT_LITS,
        );
        let f_target_ics = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            f_view_ptr,
            OFF_MV_EXPORT_ICS,
        );
        let f_target_func_slots = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            f_view_ptr,
            OFF_MV_FUNC_JIT_SLOTS,
        );
        let f_target_fast_slots = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            f_view_ptr,
            OFF_MV_FAST_FUNC_SLOTS,
        );
        let f_target_fe64 = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            f_view_ptr,
            OFF_MV_FUN_ENTRY_ID,
        );
        let f_target_fe32 = bx.ins().ireduce(types::I32, f_target_fe64);
        bx.ins().store(
            MemFlags::trusted(),
            f_target_mod32,
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_target_fe32,
            self.val_ctx,
            OFF_CTX_FUN_ENTRY_ID,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_target_lits,
            self.val_ctx,
            OFF_CTX_ROOT_LITS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_target_ics,
            self.val_ctx,
            OFF_CTX_EXPORT_ICS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_target_func_slots,
            self.val_ctx,
            OFF_CTX_FUNC_JIT_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_target_fast_slots,
            self.val_ctx,
            OFF_CTX_FAST_FUNC_SLOTS_PTR,
        );
        let f_next_reds = if self.preemption_enabled {
            bx.ins().iadd_imm(cur_reds, -1)
        } else {
            cur_reds
        };
        let f_next_ncd = bx.ins().iadd_imm(prev_ncd, 1);
        let f_args = self.emit_pack_fast_call_args(bx, f_next_reds, f_next_ncd, callee_arity);
        let f_call = match callee {
            FastExtCallee::Direct(fref) => bx.ins().call(fref, &f_args),
            FastExtCallee::Indirect(clean_rx) => {
                bx.ins().call_indirect(self.sig_fast_ref, clean_rx, &f_args)
            }
        };
        let f_ret_x0 = bx.inst_results(f_call)[0];
        let f_ret_ytop = bx.inst_results(f_call)[1];
        let f_ret_ystack = bx.inst_results(f_call)[2];
        let f_ret_reds = bx.inst_results(f_call)[3];

        let f_low_b = bx.ins().band_imm(f_ret_x0, 0xFF);
        let f_is_sent = bx
            .ins()
            .icmp_imm(IntCC::Equal, f_low_b, ERR_SENTINEL_TAG as i64);
        let f_sent_blk = bx.create_block();
        let f_ok_blk = bx.create_block();
        bx.ins().brif(f_is_sent, f_sent_blk, &[], f_ok_blk, &[]);

        bx.switch_to_block(f_ok_blk);
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_mod32,
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_root_lits,
            self.val_ctx,
            OFF_CTX_ROOT_LITS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_export_ics,
            self.val_ctx,
            OFF_CTX_EXPORT_ICS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_func_slots,
            self.val_ctx,
            OFF_CTX_FUNC_JIT_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_fast_slots,
            self.val_ctx,
            OFF_CTX_FAST_FUNC_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_fun_entry32,
            self.val_ctx,
            OFF_CTX_FUN_ENTRY_ID,
        );
        bx.def_var(self.var_young_top, f_ret_ytop);
        bx.def_var(self.var_y_top, f_ret_ystack);
        bx.def_var(self.var_reds, f_ret_reds);
        bx.def_var(self.var_x[0], f_ret_x0);
        if self.pinned_x_count > 1 {
            let f_nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
            for &vx in self.var_x.iter().take(self.pinned_x_count).skip(1) {
                bx.def_var(vx, f_nil_v);
            }
        }
        if let Some(cblk) = cont_blk {
            bx.ins().store(
                MemFlags::trusted(),
                prev_depth,
                self.val_ctx,
                OFF_CTX_CALL_DEPTH,
            );
            self.emit_clamp_y_watermark(bx, prev_depth);
            if self.preemption_enabled {
                let out_of_reds = bx.ins().icmp_imm(IntCC::Equal, f_ret_reds, 0);
                let f_yield_blk = bx.create_block();
                bx.ins().brif(out_of_reds, f_yield_blk, &[], cblk, &[]);

                bx.switch_to_block(f_yield_blk);
                self.emit_sync_to_actor(bx, Some((pc + 1) as u32));
                let ky = bx.ins().iconst(types::I64, RAW_KIND_YIELD as i64);
                let z0 = bx.ins().iconst(types::I64, 0);
                self.emit_turn_exit(bx, ky, z0);
            } else {
                bx.ins().jump(cblk, &[]);
            }
        } else if self.is_fast_func() {
            bx.ins()
                .return_(&[f_ret_x0, f_ret_ytop, f_ret_ystack, f_ret_reds]);
        } else {
            let at_fl = bx.ins().icmp(IntCC::Equal, prev_depth, f_prev_floor32);
            let f_tail_ret = bx.create_block();
            let f_tail_pop = bx.create_block();
            bx.ins().brif(at_fl, f_tail_ret, &[], f_tail_pop, &[]);

            bx.switch_to_block(f_tail_ret);
            self.emit_sync_to_actor(bx, Some(pc as u32));
            let kd = bx.ins().iconst(types::I64, 0);
            self.emit_turn_exit(bx, kd, f_ret_x0);

            bx.switch_to_block(f_tail_pop);
            let c_pc = bx.ins().iconst(types::I64, pc as i64);
            let r = self.emit_callout(bx, OFF_H_POP_FRAME, f_ret_x0, c_pc);
            self.emit_check_sentinel(bx, r, None);
            bx.ins().jump(self.fault_bad_pc_blk, &[]);
        }

        // Cross-module fast sentinel handling (`SENTINEL_JUMP_LOCAL` in callee vs caller module, or `SENTINEL_EXIT_TURN`).
        bx.switch_to_block(f_sent_blk);
        let f_low_u16 = bx.ins().band_imm(f_ret_x0, 0xFFFF);
        let f_is_jlocal =
            bx.ins()
                .icmp_imm(IntCC::Equal, f_low_u16, SENTINEL_JUMP_LOCAL_TAG as i64);
        let f_jlocal_blk = bx.create_block();
        let f_exit_sent_blk = bx.create_block();
        bx.ins()
            .brif(f_is_jlocal, f_jlocal_blk, &[], f_exit_sent_blk, &[]);

        bx.switch_to_block(f_jlocal_blk);
        let j_now_mod = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        let j_now_depth = bx.ins().load(
            types::I32,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CALL_DEPTH,
        );
        let j_pc64 = bx.ins().ushr_imm(f_ret_x0, 32);
        let j_pc32 = bx.ins().ireduce(types::I32, j_pc64);
        let j_same_mod = bx.ins().icmp(IntCC::Equal, j_now_mod, f_prev_mod32);
        let j_ge_prev = bx
            .ins()
            .icmp(IntCC::UnsignedGreaterThanOrEqual, j_now_depth, prev_depth);
        let j_ok = if self.is_fast_func() {
            bx.ins().band(j_same_mod, j_ge_prev)
        } else {
            let j_ge_fl = bx.ins().icmp(
                IntCC::UnsignedGreaterThanOrEqual,
                j_now_depth,
                f_prev_floor32,
            );
            let c1 = bx.ins().band(j_same_mod, j_ge_prev);
            let c2 = if self.preemption_enabled {
                let j_reds = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_actor,
                    OFF_ACTOR_REDS,
                );
                let j_hr = bx.ins().icmp_imm(IntCC::NotEqual, j_reds, 0);
                bx.ins().band(j_ge_fl, j_hr)
            } else {
                j_ge_fl
            };
            bx.ins().band(c1, c2)
        };
        let j_same_blk = bx.create_block();
        let j_diff_blk = bx.create_block();
        bx.ins().brif(j_ok, j_same_blk, &[], j_diff_blk, &[]);

        bx.switch_to_block(j_same_blk);
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_root_lits,
            self.val_ctx,
            OFF_CTX_ROOT_LITS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_export_ics,
            self.val_ctx,
            OFF_CTX_EXPORT_ICS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_func_slots,
            self.val_ctx,
            OFF_CTX_FUNC_JIT_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_fast_slots,
            self.val_ctx,
            OFF_CTX_FAST_FUNC_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_fun_entry32,
            self.val_ctx,
            OFF_CTX_FUN_ENTRY_ID,
        );
        if self.is_fast_func() {
            let z32 = bx.ins().iconst(types::I32, 0);
            bx.ins().return_(&[f_ret_x0, z32, z32, z32]);
        } else {
            self.emit_reload_from_actor(bx);
            self.emit_dispatch_synced_local_pc(bx, j_pc32, j_pc64);
        }

        bx.switch_to_block(j_diff_blk);
        bx.ins()
            .store(MemFlags::trusted(), j_pc32, self.val_actor, OFF_ACTOR_PC);
        let k_msw = bx.ins().iconst(types::I64, RAW_KIND_MODULE_SWITCH as i64);
        self.emit_turn_exit(bx, k_msw, j_pc64);

        bx.switch_to_block(f_exit_sent_blk);
        let f_ek = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_EXIT_KIND,
        );
        let f_is_completed = bx.ins().icmp_imm(IntCC::Equal, f_ek, 0);
        let f_restore_done_blk = bx.create_block();
        let f_after_done_chk_blk = bx.create_block();
        bx.ins().brif(
            f_is_completed,
            f_restore_done_blk,
            &[],
            f_after_done_chk_blk,
            &[],
        );

        bx.switch_to_block(f_restore_done_blk);
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_mod32,
            self.val_ctx,
            OFF_CTX_ACTIVE_MOD_ID,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_root_lits,
            self.val_ctx,
            OFF_CTX_ROOT_LITS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_export_ics,
            self.val_ctx,
            OFF_CTX_EXPORT_ICS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_func_slots,
            self.val_ctx,
            OFF_CTX_FUNC_JIT_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_fast_slots,
            self.val_ctx,
            OFF_CTX_FAST_FUNC_SLOTS_PTR,
        );
        bx.ins().store(
            MemFlags::trusted(),
            f_prev_fun_entry32,
            self.val_ctx,
            OFF_CTX_FUN_ENTRY_ID,
        );
        bx.ins().jump(f_after_done_chk_blk, &[]);

        bx.switch_to_block(f_after_done_chk_blk);
        if self.is_fast_func() {
            let z32 = bx.ins().iconst(types::I32, 0);
            bx.ins().return_(&[f_ret_x0, z32, z32, z32]);
        } else {
            let f_ep = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_EXIT_PAYLOAD,
            );
            let f_is_sw = bx
                .ins()
                .icmp_imm(IntCC::Equal, f_ek, RAW_KIND_MODULE_SWITCH as i64);
            let f_sw_chk = bx.create_block();
            let f_bub = bx.create_block();
            bx.ins().brif(f_is_sw, f_sw_chk, &[], f_bub, &[]);

            bx.switch_to_block(f_sw_chk);
            let s_mod = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_ACTIVE_MOD_ID,
            );
            let s_depth = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CALL_DEPTH,
            );
            let s_reds = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_REDS,
            );
            let s_same = bx.ins().icmp(IntCC::Equal, s_mod, f_prev_mod32);
            let s_ge = bx
                .ins()
                .icmp(IntCC::UnsignedGreaterThanOrEqual, s_depth, f_prev_floor32);
            let s_12 = bx.ins().band(s_same, s_ge);
            let s_land = if self.preemption_enabled {
                let s_hr = bx.ins().icmp_imm(IntCC::NotEqual, s_reds, 0);
                bx.ins().band(s_12, s_hr)
            } else {
                s_12
            };
            let f_land_blk = bx.create_block();
            bx.ins().brif(s_land, f_land_blk, &[], f_bub, &[]);

            bx.switch_to_block(f_land_blk);
            bx.ins().store(
                MemFlags::trusted(),
                f_prev_root_lits,
                self.val_ctx,
                OFF_CTX_ROOT_LITS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                f_prev_export_ics,
                self.val_ctx,
                OFF_CTX_EXPORT_ICS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                f_prev_func_slots,
                self.val_ctx,
                OFF_CTX_FUNC_JIT_SLOTS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                f_prev_fast_slots,
                self.val_ctx,
                OFF_CTX_FAST_FUNC_SLOTS_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                f_prev_fun_entry32,
                self.val_ctx,
                OFF_CTX_FUN_ENTRY_ID,
            );
            self.emit_reload_from_actor(bx);
            let s_tpc32 = bx.ins().ireduce(types::I32, f_ep);
            self.emit_dispatch_synced_local_pc(bx, s_tpc32, f_ep);

            bx.switch_to_block(f_bub);
            self.emit_turn_exit(bx, f_ek, f_ep);
        }
    }

    /// Loads `n_bytes` (`1..=8`) from `addr + base_off` as an MSB-justified big-endian `I64`
    /// using minimal unaligned hardware loads + `bswap` with zero out-of-bounds byte accesses.
    fn emit_load_be_bytes_msb64(
        bx: &mut FunctionBuilder<'_>,
        addr: Value,
        base_off: i32,
        n_bytes: usize,
    ) -> Value {
        let flags = MemFlags::new().with_notrap();
        let load_u8 = |bx: &mut FunctionBuilder<'_>, off: i32, shl: i64| -> Value {
            let v8 = bx.ins().load(types::I8, flags, addr, off);
            let v64 = bx.ins().uextend(types::I64, v8);
            if shl == 0 {
                v64
            } else {
                bx.ins().ishl_imm(v64, shl)
            }
        };
        let load_be16 = |bx: &mut FunctionBuilder<'_>, off: i32, shl: i64| -> Value {
            let raw16 = bx.ins().load(types::I16, flags, addr, off);
            let be16 = if cfg!(target_endian = "little") {
                bx.ins().bswap(raw16)
            } else {
                raw16
            };
            let v64 = bx.ins().uextend(types::I64, be16);
            if shl == 0 {
                v64
            } else {
                bx.ins().ishl_imm(v64, shl)
            }
        };
        let load_be32 = |bx: &mut FunctionBuilder<'_>, off: i32, shl: i64| -> Value {
            let raw32 = bx.ins().load(types::I32, flags, addr, off);
            let be32 = if cfg!(target_endian = "little") {
                bx.ins().bswap(raw32)
            } else {
                raw32
            };
            let v64 = bx.ins().uextend(types::I64, be32);
            if shl == 0 {
                v64
            } else {
                bx.ins().ishl_imm(v64, shl)
            }
        };

        match n_bytes {
            8 => {
                let raw64 = bx.ins().load(types::I64, flags, addr, base_off);
                if cfg!(target_endian = "little") {
                    bx.ins().bswap(raw64)
                } else {
                    raw64
                }
            }
            7 => {
                let a = load_be32(bx, base_off, 32);
                let b = load_be16(bx, base_off + 4, 16);
                let c = load_u8(bx, base_off + 6, 8);
                let ab = bx.ins().bor(a, b);
                bx.ins().bor(ab, c)
            }
            6 => {
                let a = load_be32(bx, base_off, 32);
                let b = load_be16(bx, base_off + 4, 16);
                bx.ins().bor(a, b)
            }
            5 => {
                let a = load_be32(bx, base_off, 32);
                let b = load_u8(bx, base_off + 4, 24);
                bx.ins().bor(a, b)
            }
            4 => load_be32(bx, base_off, 32),
            3 => {
                let a = load_be16(bx, base_off, 48);
                let b = load_u8(bx, base_off + 2, 40);
                bx.ins().bor(a, b)
            }
            2 => load_be16(bx, base_off, 48),
            _ => load_u8(bx, base_off, 56),
        }
    }

    /// Loads `total_fixed_bits` (`1..=256`) starting at `(data_base, bit_off)` into `K = ceil(F / 64)`
    /// MSB-justified big-endian `I64` SSA values across both byte-aligned (`(bit_off & 7) == 0`) and
    /// arbitrary unaligned (`1 <= (bit_off & 7) <= 7`) cursors without out-of-bounds reads.
    fn emit_load_big_endian_windows(
        bx: &mut FunctionBuilder<'_>,
        data_base: Value,
        bit_off: Value,
        total_fixed_bits: u32,
    ) -> Vec<Value> {
        let f = total_fixed_bits as usize;
        let num_wins = f.div_ceil(64);
        let byte_off = bx.ins().ushr_imm(bit_off, 3);
        let addr = bx.ins().iadd(data_base, byte_off);
        let rem8 = bx.ins().band_imm(bit_off, 7);
        let is_aligned = bx.ins().icmp_imm(IntCC::Equal, rem8, 0);

        let aligned_blk = bx.create_block();
        let unaligned_blk = bx.create_block();
        let windows_blk = bx.create_block();
        for _ in 0..num_wins {
            bx.append_block_param(windows_blk, types::I64);
        }
        bx.ins()
            .brif(is_aligned, aligned_blk, &[], unaligned_blk, &[]);

        // --- Fast Track 1: Byte-aligned (`(bit_off & 7) == 0`) ---
        bx.switch_to_block(aligned_blk);
        let mut aligned_args = Vec::with_capacity(num_wins);
        for w in 0..num_wins {
            let chunk_bits = (f - w * 64).min(64);
            let n_bytes = chunk_bits.div_ceil(8);
            let v = Self::emit_load_be_bytes_msb64(bx, addr, (w * 8) as i32, n_bytes);
            aligned_args.push(BlockArg::Value(v));
        }
        bx.ins().jump(windows_blk, &aligned_args);

        // --- Fast Track 2: Unaligned (`1 <= rem8 <= 7`) ---
        // Since `bit_lim - bit_off >= F = 8*q + r` and `rem8 >= 1`, `m_uncond = q + 1` bytes
        // `addr[0..q+1]` are unconditionally in-bounds, and byte `addr[q + 1]` is needed (and
        // guaranteed in-bounds!) iff `r >= 2 && rem8 > 8 - r`.
        bx.switch_to_block(unaligned_blk);
        let q = f >> 3;
        let r = f & 7;
        let m_uncond = q + 1;
        let eight = bx.ins().iconst(types::I64, 8);
        let rshift = bx.ins().isub(eight, rem8);
        let flags = MemFlags::new().with_notrap();

        let mut unaligned_vals = Vec::with_capacity(num_wins);
        for w in 0..num_wins {
            let avail = m_uncond - w * 8;
            let hi_bytes = avail.min(8);
            let hi64 = Self::emit_load_be_bytes_msb64(bx, addr, (w * 8) as i32, hi_bytes);
            let shifted_hi = bx.ins().ishl(hi64, rem8);
            if avail >= 9 {
                let b8 = bx.ins().load(types::I8, flags, addr, (w * 8 + 8) as i32);
                let b64 = bx.ins().uextend(types::I64, b8);
                let lo = bx.ins().ushr(b64, rshift);
                unaligned_vals.push(bx.ins().bor(shifted_hi, lo));
            } else if r >= 2 {
                let need_extra =
                    bx.ins()
                        .icmp_imm(IntCC::UnsignedGreaterThan, rem8, (8 - r) as i64);
                let extra_blk = bx.create_block();
                let merge_last_blk = bx.create_block();
                bx.append_block_param(merge_last_blk, types::I64);
                bx.ins().brif(
                    need_extra,
                    extra_blk,
                    &[],
                    merge_last_blk,
                    &[BlockArg::Value(shifted_hi)],
                );

                bx.switch_to_block(extra_blk);
                let b8 = bx.ins().load(types::I8, flags, addr, (q + 1) as i32);
                let b64 = bx.ins().uextend(types::I64, b8);
                let combined = if hi_bytes == 8 {
                    let lo = bx.ins().ushr(b64, rshift);
                    bx.ins().bor(shifted_hi, lo)
                } else {
                    let placed = bx.ins().ishl_imm(b64, ((7 - hi_bytes) * 8) as i64);
                    let shifted_lo = bx.ins().ishl(placed, rem8);
                    bx.ins().bor(shifted_hi, shifted_lo)
                };
                bx.ins().jump(merge_last_blk, &[BlockArg::Value(combined)]);

                bx.switch_to_block(merge_last_blk);
                unaligned_vals.push(bx.block_params(merge_last_blk)[0]);
            } else {
                unaligned_vals.push(shifted_hi);
            }
        }
        let unaligned_args: Vec<BlockArg> =
            unaligned_vals.into_iter().map(BlockArg::Value).collect();
        bx.ins().jump(windows_blk, &unaligned_args);

        bx.switch_to_block(windows_blk);
        bx.block_params(windows_blk).to_vec()
    }

    /// Extracts `width` (`1..=64`) bits at `bit_pos` from `windows` as an MSB-justified `I64`.
    #[inline]
    fn extract_msb_justified(
        bx: &mut FunctionBuilder<'_>,
        windows: &[Value],
        bit_pos: u32,
        width: u8,
    ) -> Value {
        let w_idx = (bit_pos / 64) as usize;
        let in_win = bit_pos % 64;
        if in_win == 0 {
            windows[w_idx]
        } else if in_win + u32::from(width) <= 64 {
            bx.ins().ishl_imm(windows[w_idx], i64::from(in_win))
        } else {
            let hi_bits = 64 - in_win;
            let hi = bx.ins().ishl_imm(windows[w_idx], i64::from(in_win));
            let lo = bx.ins().ushr_imm(windows[w_idx + 1], i64::from(hi_bits));
            bx.ins().bor(hi, lo)
        }
    }

    /// Fuses consecutive fixed-width `BsStartMatch4` + `BsTestTail` + `BsGetInteger2` + `EqBits` +
    /// `MatchString` + `Skip` segments sharing one match context and `fail_pc`:
    /// - Reuses `HDR_MATCH_CTX` first in `0` allocations when `same_reg` holds,
    /// - Checks `bit_off + total_fixed_bits <= bit_lim` and tail constraints **once**,
    /// - Resolves `data_base` (`HDR_HEAP_BIN` or `HDR_REFC_BIN`) **once** and loads batched
    ///   `bswap` 64-bit windows across aligned and unaligned bit offsets,
    /// - Verifies all `EqBits`/`MatchString` patterns **before** mutating `mc.bit_off` or
    ///   destination registers so failure rollback leaves cursor and live registers untouched!
    fn emit_fused_bs_run(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        start_pc: usize,
        run: &FusedBsRun,
    ) -> bool {
        if run.start_match.is_some() {
            self.apply_insn_hints(start_pc, self.module.insns[start_pc]);
        }
        let pre_types_x = self.known_x;
        if let Some(sm) = run.start_match {
            if let Some(sm_fail) = sm.fail_pc {
                self.propagate_types_to(sm_fail, &pre_types_x);
            }
            self.set_reg16_type(run.ctx_reg, KnownRegType::Unknown);
        }
        for &pdst in &run.get_pos_dsts {
            self.set_reg16_small(pdst, true);
        }
        let post_sm_types_x = self.known_x;
        let post_sm_types_y = self.known_y;
        self.propagate_types_to(run.fail_pc, &post_sm_types_x);

        self.inline_fast_ops += run.end_pc - start_pc;
        let cont_blk = bx.create_block();
        let slow_blk = bx.create_block();
        let mc_ready_blk = bx.create_block();
        bx.append_block_param(mc_ready_blk, types::I64); // mc_ptr
        bx.append_block_param(mc_ready_blk, types::I64); // orig
        bx.append_block_param(mc_ready_blk, types::I64); // bit_off
        bx.append_block_param(mc_ready_blk, types::I64); // bit_lim

        if let Some(sm) = run.start_match {
            let pre_src = self.read_op16(bx, sm.src);
            let check_hdr_blk = bx.create_block();
            bx.append_block_param(check_hdr_blk, types::I64); // pre_ptr
            bx.append_block_param(check_hdr_blk, types::I64); // pre_hdr

            // Hot loop fast-first check: OTP `.beam` `BBsStartMatch4` (`accepts_match_context` /
            // `beam_validator` single-owner invariant) reuses an existing `Young`/`Old`
            // `HDR_MATCH_CTX` in place (`0` allocations, `0` GCs) for both `same_reg` and `X0 -> X2`!
            let low5_yo = bx.ins().band_imm(pre_src, 0x17);
            let is_yo_box = bx.ins().icmp_imm(IntCC::Equal, low5_yo, TAG_BOXED as i64);
            let fast_mc_blk = bx.create_block();
            let box_check_blk = bx.create_block();
            bx.ins()
                .brif(is_yo_box, fast_mc_blk, &[], box_check_blk, &[]);

            bx.switch_to_block(fast_mc_blk);
            let yo_ptr = self.resolve_direct_ptr(bx, pre_src);
            let yo_hdr = bx.ins().load(types::I64, MemFlags::trusted(), yo_ptr, 0);
            let is_mc = bx
                .ins()
                .icmp_imm(IntCC::Equal, yo_hdr, HDR_MATCH_CTX as i64);
            let fast_hit_blk = bx.create_block();
            bx.ins().brif(
                is_mc,
                fast_hit_blk,
                &[],
                check_hdr_blk,
                &[BlockArg::Value(yo_ptr), BlockArg::Value(yo_hdr)],
            );

            bx.switch_to_block(fast_hit_blk);
            if !sm.same_reg {
                self.write_reg16(bx, run.ctx_reg, pre_src);
            }
            let f_orig = bx.ins().load(types::I64, MemFlags::trusted(), yo_ptr, 8);
            let f_off = bx.ins().load(types::I64, MemFlags::trusted(), yo_ptr, 16);
            let f_lim = bx.ins().load(types::I64, MemFlags::trusted(), yo_ptr, 24);
            bx.ins().jump(
                mc_ready_blk,
                &[
                    BlockArg::Value(yo_ptr),
                    BlockArg::Value(f_orig),
                    BlockArg::Value(f_off),
                    BlockArg::Value(f_lim),
                ],
            );

            bx.switch_to_block(box_check_blk);
            let tag = bx.ins().band_imm(pre_src, TAG_MASK as i64);
            let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
            let deref_blk = bx.create_block();
            if let Some(sm_fail) = sm.fail_pc {
                self.emit_branch_with_backedge_check(bx, is_box, start_pc, deref_blk, sm_fail);
            } else {
                bx.ins().brif(is_box, deref_blk, &[], slow_blk, &[]);
            }

            bx.switch_to_block(deref_blk);
            let low5 = bx.ins().band_imm(pre_src, 0x1F);
            let not_det = bx.ins().icmp_imm(
                IntCC::NotEqual,
                low5,
                ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
            );
            let load_hdr_blk = bx.create_block();
            bx.ins().brif(not_det, load_hdr_blk, &[], slow_blk, &[]);

            bx.switch_to_block(load_hdr_blk);
            let p_ptr = self.resolve_direct_ptr(bx, pre_src);
            let p_hdr = bx.ins().load(types::I64, MemFlags::trusted(), p_ptr, 0);
            bx.ins().jump(
                check_hdr_blk,
                &[BlockArg::Value(p_ptr), BlockArg::Value(p_hdr)],
            );

            bx.switch_to_block(check_hdr_blk);
            let pre_hdr = bx.block_params(check_hdr_blk)[1];
            let sub = bx.ins().band_imm(pre_hdr, HDR_SUBTAG_MASK as i64);
            let is_hb = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_HEAP_BIN as i64);
            let is_rb = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_REFC_BIN as i64);
            let is_root_bin = bx.ins().bor(is_hb, is_rb);
            let alloc_mc_blk = bx.create_block();
            let check_sub_blk = bx.create_block();
            let alloc_sub_blk = bx.create_block();
            let check_mc_blk = bx.create_block();
            bx.ins()
                .brif(is_root_bin, alloc_mc_blk, &[], check_sub_blk, &[]);

            bx.switch_to_block(alloc_mc_blk);
            let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 4);
            let post_src = self.read_op16(bx, sm.src);
            let post_ptr = self.resolve_direct_ptr(bx, post_src);
            let post_hdr = bx.ins().load(types::I64, MemFlags::trusted(), post_ptr, 0);
            let byte_len = bx.ins().ushr_imm(post_hdr, 15);
            let bit_lim = bx.ins().ishl_imm(byte_len, 3);
            let mc_hdr = bx
                .ins()
                .iconst(types::I64, RawWord::match_ctx_header().0 as i64);
            let zero = bx.ins().iconst(types::I64, 0);
            bx.ins().store(MemFlags::trusted(), mc_hdr, slot_ptr, 0);
            bx.ins().store(MemFlags::trusted(), post_src, slot_ptr, 8);
            bx.ins().store(MemFlags::trusted(), zero, slot_ptr, 16);
            bx.ins().store(MemFlags::trusted(), bit_lim, slot_ptr, 24);
            let shifted = bx.ins().ishl_imm(old_top, 5);
            let mc_word = bx.ins().bor_imm(shifted, TAG_BOXED as i64);
            self.write_reg16(bx, run.ctx_reg, mc_word);
            bx.ins().jump(
                mc_ready_blk,
                &[
                    BlockArg::Value(slot_ptr),
                    BlockArg::Value(post_src),
                    BlockArg::Value(zero),
                    BlockArg::Value(bit_lim),
                ],
            );

            bx.switch_to_block(check_sub_blk);
            let is_sub = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_SUB_BIN as i64);
            bx.ins().brif(is_sub, alloc_sub_blk, &[], check_mc_blk, &[]);

            bx.switch_to_block(alloc_sub_blk);
            let (sub_slot_ptr, sub_old_top) = self.emit_young_bump_alloc(bx, 4);
            let post_sub_src = self.read_op16(bx, sm.src);
            let post_sub_ptr = self.resolve_direct_ptr(bx, post_sub_src);
            let post_sub_hdr = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), post_sub_ptr, 0);
            let sub_orig = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), post_sub_ptr, 8);
            let sub_byte_off = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), post_sub_ptr, 16);
            let sub_byte_len = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), post_sub_ptr, 24);
            let sub_flags = bx.ins().ushr_imm(post_sub_hdr, 7);
            let sub_bit_len_rem = bx.ins().band_imm(sub_flags, 7);
            let sub_flags_hi = bx.ins().ushr_imm(sub_flags, 3);
            let sub_bit_off_rem = bx.ins().band_imm(sub_flags_hi, 7);
            let sub_off_bits_base = bx.ins().ishl_imm(sub_byte_off, 3);
            let sub_bit_off = bx.ins().iadd(sub_off_bits_base, sub_bit_off_rem);
            let sub_len_bits_base = bx.ins().ishl_imm(sub_byte_len, 3);
            let sub_bit_len = bx.ins().iadd(sub_len_bits_base, sub_bit_len_rem);
            let sub_bit_lim = bx.ins().iadd(sub_bit_off, sub_bit_len);
            let sub_mc_hdr = bx
                .ins()
                .iconst(types::I64, RawWord::match_ctx_header().0 as i64);
            bx.ins()
                .store(MemFlags::trusted(), sub_mc_hdr, sub_slot_ptr, 0);
            bx.ins()
                .store(MemFlags::trusted(), sub_orig, sub_slot_ptr, 8);
            bx.ins()
                .store(MemFlags::trusted(), sub_bit_off, sub_slot_ptr, 16);
            bx.ins()
                .store(MemFlags::trusted(), sub_bit_lim, sub_slot_ptr, 24);
            let sub_shifted = bx.ins().ishl_imm(sub_old_top, 5);
            let sub_mc_word = bx.ins().bor_imm(sub_shifted, TAG_BOXED as i64);
            self.write_reg16(bx, run.ctx_reg, sub_mc_word);
            bx.ins().jump(
                mc_ready_blk,
                &[
                    BlockArg::Value(sub_slot_ptr),
                    BlockArg::Value(sub_orig),
                    BlockArg::Value(sub_bit_off),
                    BlockArg::Value(sub_bit_lim),
                ],
            );

            bx.switch_to_block(check_mc_blk);
            if let Some(sm_fail) = sm.fail_pc {
                self.emit_jump_with_backedge_check(bx, start_pc, sm_fail);
            } else {
                bx.ins().jump(slow_blk, &[]);
            }
        } else {
            let mc = self.read_op16(bx, run.ctx_op);
            let low5 = bx.ins().band_imm(mc, 0x17);
            let is_yo_box = bx.ins().icmp_imm(IntCC::Equal, low5, TAG_BOXED as i64);
            let hdr_blk = bx.create_block();
            let load_fields_blk = bx.create_block();
            bx.ins().brif(is_yo_box, hdr_blk, &[], slow_blk, &[]);

            bx.switch_to_block(hdr_blk);
            let mc_ptr = self.resolve_direct_ptr(bx, mc);
            let mc_hdr = bx.ins().load(types::I64, MemFlags::trusted(), mc_ptr, 0);
            let is_mc = bx
                .ins()
                .icmp_imm(IntCC::Equal, mc_hdr, HDR_MATCH_CTX as i64);
            bx.ins().brif(is_mc, load_fields_blk, &[], slow_blk, &[]);

            bx.switch_to_block(load_fields_blk);
            let orig = bx.ins().load(types::I64, MemFlags::trusted(), mc_ptr, 8);
            let bit_off = bx.ins().load(types::I64, MemFlags::trusted(), mc_ptr, 16);
            let bit_lim = bx.ins().load(types::I64, MemFlags::trusted(), mc_ptr, 24);
            bx.ins().jump(
                mc_ready_blk,
                &[
                    BlockArg::Value(mc_ptr),
                    BlockArg::Value(orig),
                    BlockArg::Value(bit_off),
                    BlockArg::Value(bit_lim),
                ],
            );
        }

        // --- Single Fused Bounds & Tail-Alignment Check ---
        bx.switch_to_block(mc_ready_blk);
        let mc_ptr = bx.block_params(mc_ready_blk)[0];
        let orig = bx.block_params(mc_ready_blk)[1];
        let bit_off = bx.block_params(mc_ready_blk)[2];
        let bit_lim = bx.block_params(mc_ready_blk)[3];

        if !run.get_pos_dsts.is_empty() {
            let pos_sm = bx.ins().ishl_imm(bit_off, 3);
            let pos_w = if TAG_SMALL == 0 {
                pos_sm
            } else {
                bx.ins().bor_imm(pos_sm, TAG_SMALL as i64)
            };
            for &pdst in &run.get_pos_dsts {
                self.write_reg16(bx, pdst, pos_w);
            }
        }
        let body_slow_blk = if run.body_start_pc > start_pc {
            bx.create_block()
        } else {
            slow_blk
        };

        let branch_pc = run.end_pc - 1;
        let mut min_rem_needed = u64::from(run.total_fixed_bits);
        for &(prefix_bits, tc) in &run.tail_checks {
            min_rem_needed = min_rem_needed.max(u64::from(prefix_bits) + tc.min_bits);
        }

        let le_lim = bx
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, bit_off, bit_lim);
        let rem_total = bx.ins().isub(bit_lim, bit_off);
        let mut all_bounds_ok = if min_rem_needed == 0 {
            le_lim
        } else {
            let min_v = bx.ins().iconst(types::I64, min_rem_needed as i64);
            let ge_min = bx
                .ins()
                .icmp(IntCC::UnsignedGreaterThanOrEqual, rem_total, min_v);
            bx.ins().band(le_lim, ge_min)
        };
        for &(prefix_bits, tc) in &run.tail_checks {
            let need_at_root = u64::from(prefix_bits) + tc.min_bits;
            if tc.exact {
                let exact_v = bx.ins().iconst(types::I64, need_at_root as i64);
                let is_ex = bx.ins().icmp(IntCC::Equal, rem_total, exact_v);
                all_bounds_ok = bx.ins().band(all_bounds_ok, is_ex);
            } else if tc.unit > 1 {
                let excess = if need_at_root == 0 {
                    rem_total
                } else {
                    let sub_v = bx.ins().iconst(types::I64, need_at_root as i64);
                    bx.ins().isub(rem_total, sub_v)
                };
                let unit_ok = if tc.unit.is_power_of_two() {
                    let rem_u = bx.ins().band_imm(excess, i64::from(tc.unit - 1));
                    bx.ins().icmp_imm(IntCC::Equal, rem_u, 0)
                } else {
                    let rem_u = bx.ins().urem_imm(excess, i64::from(tc.unit));
                    bx.ins().icmp_imm(IntCC::Equal, rem_u, 0)
                };
                all_bounds_ok = bx.ins().band(all_bounds_ok, unit_ok);
            }
        }

        if run.window_bits == 0 {
            if run.segments.is_empty() {
                self.emit_branch_with_backedge_check(
                    bx,
                    all_bounds_ok,
                    branch_pc,
                    cont_blk,
                    run.fail_pc,
                );
            } else {
                let commit_skip_blk = bx.create_block();
                self.emit_branch_with_backedge_check(
                    bx,
                    all_bounds_ok,
                    branch_pc,
                    commit_skip_blk,
                    run.fail_pc,
                );
                bx.switch_to_block(commit_skip_blk);
                if run.total_fixed_bits > 0 {
                    let end_bit = bx.ins().iadd_imm(bit_off, i64::from(run.total_fixed_bits));
                    bx.ins().store(MemFlags::trusted(), end_bit, mc_ptr, 16);
                }
                for seg in &run.segments {
                    if let FusedBsSeg::Int { dst, .. } = *seg {
                        let zero_small = bx.ins().iconst(types::I64, RawWord::small(0).0 as i64);
                        self.write_reg16(bx, dst, zero_small);
                    }
                }
                bx.ins().jump(cont_blk, &[]);
            }
        } else {
            let orig_blk = bx.create_block();
            self.emit_branch_with_backedge_check(
                bx,
                all_bounds_ok,
                branch_pc,
                orig_blk,
                run.fail_pc,
            );

            // --- Single Binary Data-Pointer Resolution (`cached_bin_word` O(1) hit) ---
            let read_blk = bx.create_block();
            bx.append_block_param(read_blk, types::I64); // data_base

            bx.switch_to_block(orig_blk);
            let cached_orig = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CACHED_BIN_WORD,
            );
            let orig_hit = bx.ins().icmp(IntCC::Equal, orig, cached_orig);
            let orig_hit_blk = bx.create_block();
            let orig_miss_blk = bx.create_block();
            bx.ins()
                .brif(orig_hit, orig_hit_blk, &[], orig_miss_blk, &[]);

            bx.switch_to_block(orig_hit_blk);
            let hit_ptr = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CACHED_BIN_PTR,
            );
            bx.ins().jump(read_blk, &[BlockArg::Value(hit_ptr)]);

            bx.switch_to_block(orig_miss_blk);
            let orig_tag = bx.ins().band_imm(orig, TAG_MASK as i64);
            let orig_box = bx.ins().icmp_imm(IntCC::Equal, orig_tag, TAG_BOXED as i64);
            let orig_low5 = bx.ins().band_imm(orig, 0x1F);
            let orig_not_det = bx.ins().icmp_imm(
                IntCC::NotEqual,
                orig_low5,
                ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
            );
            let orig_ok = bx.ins().band(orig_box, orig_not_det);
            let dispatch_bin_blk = bx.create_block();
            bx.ins()
                .brif(orig_ok, dispatch_bin_blk, &[], body_slow_blk, &[]);

            bx.switch_to_block(dispatch_bin_blk);
            let orig_ptr = self.resolve_direct_ptr(bx, orig);
            let orig_hdr = bx.ins().load(types::I64, MemFlags::trusted(), orig_ptr, 0);
            let orig_sub = bx.ins().band_imm(orig_hdr, HDR_SUBTAG_MASK as i64);
            let is_hb = bx
                .ins()
                .icmp_imm(IntCC::Equal, orig_sub, HDR_HEAP_BIN as i64);
            let hb_blk = bx.create_block();
            let rb_check_blk = bx.create_block();
            bx.ins().brif(is_hb, hb_blk, &[], rb_check_blk, &[]);

            bx.switch_to_block(hb_blk);
            let hb_data = bx.ins().iadd_imm(orig_ptr, 8);
            bx.ins().store(
                MemFlags::trusted(),
                orig,
                self.val_ctx,
                OFF_CTX_CACHED_BIN_WORD,
            );
            bx.ins().store(
                MemFlags::trusted(),
                hb_data,
                self.val_ctx,
                OFF_CTX_CACHED_BIN_PTR,
            );
            bx.ins().jump(read_blk, &[BlockArg::Value(hb_data)]);

            bx.switch_to_block(rb_check_blk);
            let is_rb = bx
                .ins()
                .icmp_imm(IntCC::Equal, orig_sub, HDR_REFC_BIN as i64);
            let rb_blk = bx.create_block();
            bx.ins().brif(is_rb, rb_blk, &[], body_slow_blk, &[]);

            bx.switch_to_block(rb_blk);
            let bin_id = bx.ins().load(types::I64, MemFlags::trusted(), orig_ptr, 8);
            let cached_id = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CACHED_REFC_ID,
            );
            let cache_hit = bx.ins().icmp(IntCC::Equal, bin_id, cached_id);
            let rb_hit_blk = bx.create_block();
            let rb_miss_blk = bx.create_block();
            bx.ins().brif(cache_hit, rb_hit_blk, &[], rb_miss_blk, &[]);

            bx.switch_to_block(rb_hit_blk);
            let cached_ptr = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CACHED_REFC_PTR,
            );
            bx.ins().store(
                MemFlags::trusted(),
                orig,
                self.val_ctx,
                OFF_CTX_CACHED_BIN_WORD,
            );
            bx.ins().store(
                MemFlags::trusted(),
                cached_ptr,
                self.val_ctx,
                OFF_CTX_CACHED_BIN_PTR,
            );
            bx.ins().jump(read_blk, &[BlockArg::Value(cached_ptr)]);

            bx.switch_to_block(rb_miss_blk);
            let total_len = bx.ins().ushr_imm(orig_hdr, 15);
            let fetched_ptr = self.emit_callout(bx, OFF_H_CACHE_REFC_BIN, bin_id, total_len);
            let ok_ptr = bx.ins().icmp_imm(IntCC::NotEqual, fetched_ptr, 0);
            let rb_store_blk = bx.create_block();
            bx.ins().brif(ok_ptr, rb_store_blk, &[], body_slow_blk, &[]);

            bx.switch_to_block(rb_store_blk);
            bx.ins().store(
                MemFlags::trusted(),
                orig,
                self.val_ctx,
                OFF_CTX_CACHED_BIN_WORD,
            );
            bx.ins().store(
                MemFlags::trusted(),
                fetched_ptr,
                self.val_ctx,
                OFF_CTX_CACHED_BIN_PTR,
            );
            bx.ins().jump(read_blk, &[BlockArg::Value(fetched_ptr)]);

            // --- Batched Window Loads, Pattern Checks, Single Cursor Store, & Field Writes ---
            bx.switch_to_block(read_blk);
            let data_base = bx.block_params(read_blk)[0];
            let windows =
                Self::emit_load_big_endian_windows(bx, data_base, bit_off, run.window_bits);

            // 1. Check all `EqBits` and `MatchString` constraints BEFORE mutating `mc.bit_off`
            //    or writing any destination registers so rollback is 100% side-effect-free!
            let mut pattern_checks: Vec<(u32, u8, u64)> = Vec::new();
            let mut cur_bit_pos: u32 = 0;
            for seg in &run.segments {
                match *seg {
                    FusedBsSeg::Int { width, .. } => {
                        cur_bit_pos += u32::from(width);
                    }
                    FusedBsSeg::Skip { bits } => {
                        cur_bit_pos += bits;
                    }
                    FusedBsSeg::EqBits { width, expected } => {
                        if width > 0 {
                            pattern_checks.push((cur_bit_pos, width, expected));
                            cur_bit_pos += u32::from(width);
                        }
                    }
                    FusedBsSeg::MatchString { bits, desc_idx } => {
                        if bits > 0
                            && let Some(d) = self.module.bs_generals.get(desc_idx as usize)
                            && let BsGeneralOp::MatchString { bytes, .. } = &d.op
                        {
                            let mut rem_b = bits;
                            let mut byte_idx = 0usize;
                            let mut sub_pos = cur_bit_pos;
                            while rem_b > 0 {
                                let clen = rem_b.min(64) as u8;
                                let nb = (clen as usize).div_ceil(8);
                                let mut buf = [0u8; 8];
                                buf[..nb].copy_from_slice(&bytes[byte_idx..byte_idx + nb]);
                                let msb_exp = u64::from_be_bytes(buf);
                                let exp_val = if clen == 64 {
                                    msb_exp
                                } else {
                                    msb_exp >> (64 - clen)
                                };
                                pattern_checks.push((sub_pos, clen, exp_val));
                                sub_pos += u32::from(clen);
                                byte_idx += nb;
                                rem_b -= u32::from(clen);
                            }
                        }
                        cur_bit_pos += bits;
                    }
                }
            }

            if !pattern_checks.is_empty() {
                let mut pat_ok: Option<Value> = None;
                for (bpos, clen, exp_u64) in pattern_checks {
                    let msb_v = Self::extract_msb_justified(bx, &windows, bpos, clen);
                    let actual = if clen == 64 {
                        msb_v
                    } else {
                        bx.ins().ushr_imm(msb_v, i64::from(64 - clen))
                    };
                    let eq = if let Ok(imm32) = i32::try_from(exp_u64 as i64) {
                        bx.ins().icmp_imm(IntCC::Equal, actual, i64::from(imm32))
                    } else {
                        let exp_c = bx.ins().iconst(types::I64, exp_u64 as i64);
                        bx.ins().icmp(IntCC::Equal, actual, exp_c)
                    };
                    pat_ok = Some(match pat_ok {
                        None => eq,
                        Some(prev) => bx.ins().band(prev, eq),
                    });
                }
                if let Some(cond_pat) = pat_ok {
                    let commit_blk = bx.create_block();
                    self.emit_branch_with_backedge_check(
                        bx,
                        cond_pat,
                        branch_pc,
                        commit_blk,
                        run.fail_pc,
                    );
                    bx.switch_to_block(commit_blk);
                }
            }

            // 2. Commit updated `mc.bit_off = bit_off + total_fixed_bits` ONCE!
            let end_bit = bx.ins().iadd_imm(bit_off, i64::from(run.total_fixed_bits));
            bx.ins().store(MemFlags::trusted(), end_bit, mc_ptr, 16);

            // 3. Extract and write all `FusedBsSeg::Int` `TAG_SMALL` results in registers!
            let mut extract_pos: u32 = 0;
            for seg in &run.segments {
                match *seg {
                    FusedBsSeg::Int {
                        width,
                        signed,
                        little,
                        dst,
                    } => {
                        let small_w = if width == 0 {
                            bx.ins().iconst(types::I64, RawWord::small(0).0 as i64)
                        } else {
                            let msb_v =
                                Self::extract_msb_justified(bx, &windows, extract_pos, width);
                            let val64 = if !little {
                                if signed {
                                    bx.ins().sshr_imm(msb_v, i64::from(64 - width))
                                } else {
                                    bx.ins().ushr_imm(msb_v, i64::from(64 - width))
                                }
                            } else {
                                // `msb_v` holds big-endian bytes in bits `63..(64 - width)`.
                                // `bswap` reverses the 8 bytes of `msb_v`, placing the exact
                                // little-endian bytes in the low `width` bits (`0..width`)!
                                let le_low = bx.ins().bswap(msb_v);
                                let sh = i64::from(64 - width);
                                let top = bx.ins().ishl_imm(le_low, sh);
                                if signed {
                                    bx.ins().sshr_imm(top, sh)
                                } else {
                                    bx.ins().ushr_imm(top, sh)
                                }
                            };
                            let shifted = bx.ins().ishl_imm(val64, 3);
                            if TAG_SMALL == 0 {
                                shifted
                            } else {
                                bx.ins().bor_imm(shifted, TAG_SMALL as i64)
                            }
                        };
                        self.write_reg16(bx, dst, small_w);
                        extract_pos += u32::from(width);
                    }
                    FusedBsSeg::EqBits { width, .. } => {
                        extract_pos += u32::from(width);
                    }
                    FusedBsSeg::MatchString { bits, .. } | FusedBsSeg::Skip { bits } => {
                        extract_pos += bits;
                    }
                }
            }
            bx.ins().jump(cont_blk, &[]);
        }

        // --- Cold Fallback (`SPACE_DETACHED` or `!has_fail` `badarg` fault) ---
        bx.switch_to_block(slow_blk);
        for q in start_pc..run.body_start_pc {
            let a = bx.ins().iconst(types::I64, q as i64);
            let b = bx.ins().iconst(types::I64, self.module.insns[q].0 as i64);
            let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
            self.emit_check_sentinel(bx, r, None);
        }
        if run.body_start_pc > start_pc {
            bx.ins().jump(body_slow_blk, &[]);
            bx.switch_to_block(body_slow_blk);
        }
        for q in run.body_start_pc..run.end_pc {
            let a = bx.ins().iconst(types::I64, q as i64);
            let b = bx.ins().iconst(types::I64, self.module.insns[q].0 as i64);
            let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
            self.emit_check_sentinel(bx, r, None);
        }
        bx.ins().jump(cont_blk, &[]);

        bx.switch_to_block(cont_blk);
        self.known_x = post_sm_types_x;
        self.known_y = post_sm_types_y;
        for seg in &run.segments {
            if let FusedBsSeg::Int { dst, .. } = *seg {
                self.set_reg16_small(dst, true);
            }
        }
        false
    }

    /// Inline 4-word `HDR_MATCH_CTX` bump-allocation on `Young` (`0` `ColdSlot`s!),
    /// handling `BS_START_PC24_RESUME` and `same_reg` `HDR_MATCH_CTX` reuse in zero allocations!
    fn emit_inline_bs_start_match(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        pc: usize,
        insn: Insn,
        is_beam: bool,
    ) -> bool {
        self.inline_fast_ops += 1;
        let saved_types_x = self.known_x;
        let saved_types_y = self.known_y;
        if is_beam && insn.target_pc24() < BS_START_PC24_RESUME {
            self.propagate_types_to(insn.target_pc24(), &saved_types_x);
        }
        let cont_blk = bx.create_block();
        let slow_blk = bx.create_block();

        if is_beam && insn.target_pc24() == BS_START_PC24_RESUME {
            let src = self.read_op16(bx, insn.op_b16());
            let low5 = bx.ins().band_imm(src, 0x17);
            let is_yo_box = bx.ins().icmp_imm(IntCC::Equal, low5, TAG_BOXED as i64);
            let hdr_blk = bx.create_block();
            let ok_blk = bx.create_block();
            bx.ins().brif(is_yo_box, hdr_blk, &[], slow_blk, &[]);

            bx.switch_to_block(hdr_blk);
            let ptr = self.resolve_direct_ptr(bx, src);
            let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
            let is_mc = bx.ins().icmp_imm(IntCC::Equal, hdr, HDR_MATCH_CTX as i64);
            bx.ins().brif(is_mc, ok_blk, &[], slow_blk, &[]);

            bx.switch_to_block(ok_blk);
            self.write_reg16(bx, insn.reg_a16(), src);
            bx.ins().jump(cont_blk, &[]);

            bx.switch_to_block(slow_blk);
            let a = bx.ins().iconst(types::I64, pc as i64);
            let b = bx.ins().iconst(types::I64, insn.0 as i64);
            let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
            self.emit_check_sentinel(bx, r, None);
            bx.ins().jump(cont_blk, &[]);

            bx.switch_to_block(cont_blk);
            self.known_x = saved_types_x;
            self.known_y = saved_types_y;
            self.set_reg16_type(insn.reg_a16(), KnownRegType::Unknown);
            return false;
        }

        let same_reg = is_beam && op16_as_reg16(insn.op_b16()) == Some(insn.reg_a16());
        let pre_src = if is_beam {
            self.read_op16(bx, insn.op_b16())
        } else {
            self.read_x(bx, insn.b())
        };
        let check_hdr_blk = bx.create_block();
        bx.append_block_param(check_hdr_blk, types::I64); // pre_hdr

        let box_check_blk = if is_beam {
            let low5_yo = bx.ins().band_imm(pre_src, 0x17);
            let is_yo_box = bx.ins().icmp_imm(IntCC::Equal, low5_yo, TAG_BOXED as i64);
            let fast_mc_blk = bx.create_block();
            let bchk = bx.create_block();
            bx.ins().brif(is_yo_box, fast_mc_blk, &[], bchk, &[]);

            bx.switch_to_block(fast_mc_blk);
            let yo_ptr = self.resolve_direct_ptr(bx, pre_src);
            let yo_hdr = bx.ins().load(types::I64, MemFlags::trusted(), yo_ptr, 0);
            let is_mc = bx
                .ins()
                .icmp_imm(IntCC::Equal, yo_hdr, HDR_MATCH_CTX as i64);
            if same_reg {
                bx.ins().brif(
                    is_mc,
                    cont_blk,
                    &[],
                    check_hdr_blk,
                    &[BlockArg::Value(yo_hdr)],
                );
            } else {
                let write_mc_blk = bx.create_block();
                bx.ins().brif(
                    is_mc,
                    write_mc_blk,
                    &[],
                    check_hdr_blk,
                    &[BlockArg::Value(yo_hdr)],
                );
                bx.switch_to_block(write_mc_blk);
                self.write_reg16(bx, insn.reg_a16(), pre_src);
                bx.ins().jump(cont_blk, &[]);
            }
            bchk
        } else {
            let bchk = bx.create_block();
            bx.ins().jump(bchk, &[]);
            bchk
        };

        bx.switch_to_block(box_check_blk);
        let tag = bx.ins().band_imm(pre_src, TAG_MASK as i64);
        let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
        let low5 = bx.ins().band_imm(pre_src, 0x1F);
        let not_det = bx.ins().icmp_imm(
            IntCC::NotEqual,
            low5,
            ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
        );
        let can_deref = bx.ins().band(is_box, not_det);
        let load_hdr_blk = bx.create_block();
        let alloc_mc_blk = bx.create_block();
        bx.ins().brif(can_deref, load_hdr_blk, &[], slow_blk, &[]);

        bx.switch_to_block(load_hdr_blk);
        let pre_ptr = self.resolve_direct_ptr(bx, pre_src);
        let loaded_hdr = bx.ins().load(types::I64, MemFlags::trusted(), pre_ptr, 0);
        bx.ins().jump(check_hdr_blk, &[BlockArg::Value(loaded_hdr)]);

        bx.switch_to_block(check_hdr_blk);
        let pre_hdr = bx.block_params(check_hdr_blk)[0];
        let sub = bx.ins().band_imm(pre_hdr, HDR_SUBTAG_MASK as i64);
        let is_hb = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_HEAP_BIN as i64);
        let is_rb = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_REFC_BIN as i64);
        let is_root_bin = bx.ins().bor(is_hb, is_rb);
        let check_sub_blk = bx.create_block();
        let alloc_sub_blk = bx.create_block();
        let check_mc_blk = bx.create_block();
        let reuse_mc_blk = bx.create_block();
        bx.ins()
            .brif(is_root_bin, alloc_mc_blk, &[], check_sub_blk, &[]);

        bx.switch_to_block(alloc_mc_blk);
        let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 4);
        let post_src = if is_beam {
            self.read_op16(bx, insn.op_b16())
        } else {
            self.read_x(bx, insn.b())
        };
        let post_ptr = self.resolve_direct_ptr(bx, post_src);
        let post_hdr = bx.ins().load(types::I64, MemFlags::trusted(), post_ptr, 0);
        let byte_len = bx.ins().ushr_imm(post_hdr, 15);
        let bit_lim = bx.ins().ishl_imm(byte_len, 3);
        let mc_hdr = bx
            .ins()
            .iconst(types::I64, RawWord::match_ctx_header().0 as i64);
        let zero = bx.ins().iconst(types::I64, 0);
        bx.ins().store(MemFlags::trusted(), mc_hdr, slot_ptr, 0);
        bx.ins().store(MemFlags::trusted(), post_src, slot_ptr, 8);
        bx.ins().store(MemFlags::trusted(), zero, slot_ptr, 16);
        bx.ins().store(MemFlags::trusted(), bit_lim, slot_ptr, 24);
        let shifted = bx.ins().ishl_imm(old_top, 5);
        let mc_word = bx.ins().bor_imm(shifted, TAG_BOXED as i64);
        if is_beam {
            self.write_reg16(bx, insn.reg_a16(), mc_word);
        } else {
            self.write_x(bx, insn.a(), mc_word);
        }
        bx.ins().jump(cont_blk, &[]);

        // Inline `HDR_SUB_BIN` -> 4-word `HDR_MATCH_CTX`:
        // unpacks `(orig, byte_off * 8 + bit_off_rem, bit_off + byte_len * 8 + bit_len_rem)`.
        bx.switch_to_block(check_sub_blk);
        let is_sub = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_SUB_BIN as i64);
        bx.ins().brif(is_sub, alloc_sub_blk, &[], check_mc_blk, &[]);

        bx.switch_to_block(alloc_sub_blk);
        let (sub_slot_ptr, sub_old_top) = self.emit_young_bump_alloc(bx, 4);
        let post_sub_src = if is_beam {
            self.read_op16(bx, insn.op_b16())
        } else {
            self.read_x(bx, insn.b())
        };
        let post_sub_ptr = self.resolve_direct_ptr(bx, post_sub_src);
        let post_sub_hdr = bx
            .ins()
            .load(types::I64, MemFlags::trusted(), post_sub_ptr, 0);
        let sub_orig = bx
            .ins()
            .load(types::I64, MemFlags::trusted(), post_sub_ptr, 8);
        let sub_byte_off = bx
            .ins()
            .load(types::I64, MemFlags::trusted(), post_sub_ptr, 16);
        let sub_byte_len = bx
            .ins()
            .load(types::I64, MemFlags::trusted(), post_sub_ptr, 24);
        let sub_flags = bx.ins().ushr_imm(post_sub_hdr, 7);
        let sub_bit_len_rem = bx.ins().band_imm(sub_flags, 7);
        let sub_flags_hi = bx.ins().ushr_imm(sub_flags, 3);
        let sub_bit_off_rem = bx.ins().band_imm(sub_flags_hi, 7);
        let sub_off_bits_base = bx.ins().ishl_imm(sub_byte_off, 3);
        let sub_bit_off = bx.ins().iadd(sub_off_bits_base, sub_bit_off_rem);
        let sub_len_bits_base = bx.ins().ishl_imm(sub_byte_len, 3);
        let sub_bit_len = bx.ins().iadd(sub_len_bits_base, sub_bit_len_rem);
        let sub_bit_lim = bx.ins().iadd(sub_bit_off, sub_bit_len);
        let sub_mc_hdr = bx
            .ins()
            .iconst(types::I64, RawWord::match_ctx_header().0 as i64);
        bx.ins()
            .store(MemFlags::trusted(), sub_mc_hdr, sub_slot_ptr, 0);
        bx.ins()
            .store(MemFlags::trusted(), sub_orig, sub_slot_ptr, 8);
        bx.ins()
            .store(MemFlags::trusted(), sub_bit_off, sub_slot_ptr, 16);
        bx.ins()
            .store(MemFlags::trusted(), sub_bit_lim, sub_slot_ptr, 24);
        let sub_shifted = bx.ins().ishl_imm(sub_old_top, 5);
        let sub_mc_word = bx.ins().bor_imm(sub_shifted, TAG_BOXED as i64);
        if is_beam {
            self.write_reg16(bx, insn.reg_a16(), sub_mc_word);
        } else {
            self.write_x(bx, insn.a(), sub_mc_word);
        }
        bx.ins().jump(cont_blk, &[]);

        bx.switch_to_block(check_mc_blk);
        if is_beam {
            let pc24 = insn.target_pc24();
            if pc24 < BS_START_PC24_RESUME {
                self.emit_jump_with_backedge_check(bx, pc, pc24);
            } else {
                bx.ins().jump(slow_blk, &[]);
            }
        } else {
            let is_mc = bx
                .ins()
                .icmp_imm(IntCC::Equal, pre_hdr, HDR_MATCH_CTX as i64);
            let low5_yo = bx.ins().band_imm(pre_src, 0x17);
            let is_yo_mc = bx.ins().icmp_imm(IntCC::Equal, low5_yo, TAG_BOXED as i64);
            let ok_mc = bx.ins().band(is_mc, is_yo_mc);
            bx.ins().brif(ok_mc, reuse_mc_blk, &[], slow_blk, &[]);

            bx.switch_to_block(reuse_mc_blk);
            let (mc_slot_ptr, mc_old_top) = self.emit_young_bump_alloc(bx, 4);
            let post_mc_src = if is_beam {
                self.read_op16(bx, insn.op_b16())
            } else {
                self.read_x(bx, insn.b())
            };
            let post_mc_ptr = self.resolve_direct_ptr(bx, post_mc_src);
            let mc_orig = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), post_mc_ptr, 8);
            let mc_off = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), post_mc_ptr, 16);
            let mc_lim = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), post_mc_ptr, 24);
            let mc_hdr_w = bx
                .ins()
                .iconst(types::I64, RawWord::match_ctx_header().0 as i64);
            bx.ins()
                .store(MemFlags::trusted(), mc_hdr_w, mc_slot_ptr, 0);
            bx.ins().store(MemFlags::trusted(), mc_orig, mc_slot_ptr, 8);
            bx.ins().store(MemFlags::trusted(), mc_off, mc_slot_ptr, 16);
            bx.ins().store(MemFlags::trusted(), mc_lim, mc_slot_ptr, 24);
            let mc_shifted = bx.ins().ishl_imm(mc_old_top, 5);
            let mc_copy_w = bx.ins().bor_imm(mc_shifted, TAG_BOXED as i64);
            if is_beam {
                self.write_reg16(bx, insn.reg_a16(), mc_copy_w);
            } else {
                self.write_x(bx, insn.a(), mc_copy_w);
            }
            bx.ins().jump(cont_blk, &[]);
        }

        bx.switch_to_block(slow_blk);
        let a = bx.ins().iconst(types::I64, pc as i64);
        let b = bx.ins().iconst(types::I64, insn.0 as i64);
        let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
        self.emit_check_sentinel(bx, r, None);
        bx.ins().jump(cont_blk, &[]);

        bx.switch_to_block(cont_blk);
        self.known_x = saved_types_x;
        self.known_y = saved_types_y;
        if is_beam {
            self.set_reg16_type(insn.reg_a16(), KnownRegType::Unknown);
        } else {
            self.set_x_type(insn.a(), KnownRegType::Unknown);
        }
        false
    }

    /// Inline byte-aligned `u8` / `u16/big` (`bswap`) / `u32/big` (`bswap`) packet header reader
    /// over both `HDR_HEAP_BIN` and `HDR_REFC_BIN` (`ctx.cached_refc_ptr`), advancing `MatchCtx`
    /// `bit_offset` in place and falling back to `rt_exec_complex` for unaligned bit offsets!
    fn emit_inline_bs_get_int(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        pc: usize,
        insn: Insn,
        width_bits: u32,
        is_beam: bool,
    ) -> bool {
        self.inline_fast_ops += 1;
        let cont_blk = bx.create_block();
        let slow_blk = bx.create_block();
        let read_blk = bx.create_block();
        bx.append_block_param(read_blk, types::I64); // data_base_ptr

        let mc = if is_beam {
            self.read_op16(bx, insn.op_b16())
        } else {
            self.read_x(bx, insn.b())
        };
        let low5 = bx.ins().band_imm(mc, 0x17);
        let is_yo_box = bx.ins().icmp_imm(IntCC::Equal, low5, TAG_BOXED as i64);
        let mc_hdr_blk = bx.create_block();
        bx.ins().brif(is_yo_box, mc_hdr_blk, &[], slow_blk, &[]);

        bx.switch_to_block(mc_hdr_blk);
        let mc_ptr = self.resolve_direct_ptr(bx, mc);
        let mc_hdr = bx.ins().load(types::I64, MemFlags::trusted(), mc_ptr, 0);
        let is_mc = bx
            .ins()
            .icmp_imm(IntCC::Equal, mc_hdr, HDR_MATCH_CTX as i64);
        let align_blk = bx.create_block();
        bx.ins().brif(is_mc, align_blk, &[], slow_blk, &[]);

        bx.switch_to_block(align_blk);
        let orig = bx.ins().load(types::I64, MemFlags::trusted(), mc_ptr, 8);
        let bit_off = bx.ins().load(types::I64, MemFlags::trusted(), mc_ptr, 16);
        let bit_lim = bx.ins().load(types::I64, MemFlags::trusted(), mc_ptr, 24);
        let rem8 = bx.ins().band_imm(bit_off, 7);
        let aligned = bx.ins().icmp_imm(IntCC::Equal, rem8, 0);
        let bounds_blk = bx.create_block();
        bx.ins().brif(aligned, bounds_blk, &[], slow_blk, &[]);

        bx.switch_to_block(bounds_blk);
        let end_bit = bx.ins().iadd_imm(bit_off, width_bits as i64);
        let in_bounds = bx
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, end_bit, bit_lim);
        let orig_blk = bx.create_block();
        if is_beam {
            let fail_pc = insn.target_pc24();
            self.emit_branch_with_backedge_check(bx, in_bounds, pc, orig_blk, fail_pc);
        } else {
            bx.ins().brif(in_bounds, orig_blk, &[], slow_blk, &[]);
        }

        bx.switch_to_block(orig_blk);
        let orig_tag = bx.ins().band_imm(orig, TAG_MASK as i64);
        let orig_box = bx.ins().icmp_imm(IntCC::Equal, orig_tag, TAG_BOXED as i64);
        let orig_low5 = bx.ins().band_imm(orig, 0x1F);
        let orig_not_det = bx.ins().icmp_imm(
            IntCC::NotEqual,
            orig_low5,
            ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
        );
        let orig_ok = bx.ins().band(orig_box, orig_not_det);
        let dispatch_bin_blk = bx.create_block();
        bx.ins().brif(orig_ok, dispatch_bin_blk, &[], slow_blk, &[]);

        bx.switch_to_block(dispatch_bin_blk);
        let orig_ptr = self.resolve_direct_ptr(bx, orig);
        let orig_hdr = bx.ins().load(types::I64, MemFlags::trusted(), orig_ptr, 0);
        let orig_sub = bx.ins().band_imm(orig_hdr, HDR_SUBTAG_MASK as i64);
        let is_hb = bx
            .ins()
            .icmp_imm(IntCC::Equal, orig_sub, HDR_HEAP_BIN as i64);
        let hb_blk = bx.create_block();
        let rb_check_blk = bx.create_block();
        bx.ins().brif(is_hb, hb_blk, &[], rb_check_blk, &[]);

        bx.switch_to_block(hb_blk);
        let hb_data = bx.ins().iadd_imm(orig_ptr, 8);
        bx.ins().jump(read_blk, &[BlockArg::Value(hb_data)]);

        bx.switch_to_block(rb_check_blk);
        let is_rb = bx
            .ins()
            .icmp_imm(IntCC::Equal, orig_sub, HDR_REFC_BIN as i64);
        let rb_blk = bx.create_block();
        bx.ins().brif(is_rb, rb_blk, &[], slow_blk, &[]);

        bx.switch_to_block(rb_blk);
        let bin_id = bx.ins().load(types::I64, MemFlags::trusted(), orig_ptr, 8);
        let cached_id = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CACHED_REFC_ID,
        );
        let cache_hit = bx.ins().icmp(IntCC::Equal, bin_id, cached_id);
        let rb_hit_blk = bx.create_block();
        let rb_miss_blk = bx.create_block();
        bx.ins().brif(cache_hit, rb_hit_blk, &[], rb_miss_blk, &[]);

        bx.switch_to_block(rb_hit_blk);
        let cached_ptr = bx.ins().load(
            types::I64,
            MemFlags::trusted(),
            self.val_ctx,
            OFF_CTX_CACHED_REFC_PTR,
        );
        bx.ins().jump(read_blk, &[BlockArg::Value(cached_ptr)]);

        bx.switch_to_block(rb_miss_blk);
        let total_len = bx.ins().ushr_imm(orig_hdr, 15);
        let fetched_ptr = self.emit_callout(bx, OFF_H_CACHE_REFC_BIN, bin_id, total_len);
        let ok_ptr = bx.ins().icmp_imm(IntCC::NotEqual, fetched_ptr, 0);
        bx.ins().brif(
            ok_ptr,
            read_blk,
            &[BlockArg::Value(fetched_ptr)],
            slow_blk,
            &[],
        );

        // --- Hardware Unaligned Load + `bswap` + In-Place `MatchCtx` Advance! ---
        bx.switch_to_block(read_blk);
        let data_base = bx.block_params(read_blk)[0];
        let byte_off = bx.ins().ushr_imm(bit_off, 3);
        let addr = bx.ins().iadd(data_base, byte_off);
        let unaligned_notrap = MemFlags::new().with_notrap();
        let val64 = match width_bits {
            8 => {
                let raw8 = bx.ins().load(types::I8, unaligned_notrap, addr, 0);
                bx.ins().uextend(types::I64, raw8)
            }
            16 => {
                let raw16 = bx.ins().load(types::I16, unaligned_notrap, addr, 0);
                let be16 = if cfg!(target_endian = "little") {
                    bx.ins().bswap(raw16)
                } else {
                    raw16
                };
                bx.ins().uextend(types::I64, be16)
            }
            _ => {
                let raw32 = bx.ins().load(types::I32, unaligned_notrap, addr, 0);
                let be32 = if cfg!(target_endian = "little") {
                    bx.ins().bswap(raw32)
                } else {
                    raw32
                };
                bx.ins().uextend(types::I64, be32)
            }
        };
        bx.ins().store(MemFlags::trusted(), end_bit, mc_ptr, 16);
        let shifted = bx.ins().ishl_imm(val64, 3);
        let small_w = bx.ins().bor_imm(shifted, TAG_SMALL as i64);
        if is_beam {
            self.write_reg16(bx, insn.reg_a16(), small_w);
        } else {
            self.write_x(bx, insn.a(), small_w);
        }
        bx.ins().jump(cont_blk, &[]);

        let saved_get_int_x = self.known_x;
        let saved_get_int_y = self.known_y;
        bx.switch_to_block(slow_blk);
        let a = bx.ins().iconst(types::I64, pc as i64);
        let b = bx.ins().iconst(types::I64, insn.0 as i64);
        let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
        self.emit_check_sentinel(bx, r, None);
        bx.ins().jump(cont_blk, &[]);

        bx.switch_to_block(cont_blk);
        self.known_x = saved_get_int_x;
        self.known_y = saved_get_int_y;
        if is_beam {
            self.set_reg16_small(insn.reg_a16(), true);
        } else {
            self.set_x_small(insn.a(), true);
        }
        false
    }

    /// Inline `BBsGetBinary` / `BsGetBinaryReg` on `Young` for byte-aligned (`unit == 8` or `1`
    /// with byte-multiple length), allocating compact `1..=9`-word `HDR_HEAP_BIN` copies for
    /// `0..=64` bytes (`bits_needed <= 512`) and 4-word `HDR_SUB_BIN` views above `64` bytes!
    fn emit_inline_bs_get_binary(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        pc: usize,
        insn: Insn,
        is_beam: bool,
    ) -> bool {
        let beam_desc = if is_beam {
            let Some(&d) = self.module.bs_binaries.get(insn.imm_u32() as usize) else {
                bx.ins().jump(self.fault_bad_insn_blk, &[]);
                return true;
            };
            if d.unit != 8 && d.unit != 1 {
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                self.emit_check_sentinel(bx, r, None);
                return false;
            }
            Some(d)
        } else {
            None
        };

        let saved_bin_x = self.known_x;
        let saved_bin_y = self.known_y;
        if let Some(d) = beam_desc
            && d.fail_pc != NO_FAIL_PC
        {
            self.propagate_types_to(d.fail_pc, &saved_bin_x);
        }
        self.inline_fast_ops += 1;
        let cont_blk = bx.create_block();
        let slow_blk = bx.create_block();

        let mc_pre = if let Some(d) = beam_desc {
            self.read_op16(bx, d.ctx)
        } else {
            self.read_x(bx, insn.b())
        };
        let low5 = bx.ins().band_imm(mc_pre, 0x17);
        let is_yo_box = bx.ins().icmp_imm(IntCC::Equal, low5, TAG_BOXED as i64);
        let hdr_blk = bx.create_block();
        bx.ins().brif(is_yo_box, hdr_blk, &[], slow_blk, &[]);

        bx.switch_to_block(hdr_blk);
        let mc_ptr = self.resolve_direct_ptr(bx, mc_pre);
        let mc_hdr = bx.ins().load(types::I64, MemFlags::trusted(), mc_ptr, 0);
        let is_mc = bx
            .ins()
            .icmp_imm(IntCC::Equal, mc_hdr, HDR_MATCH_CTX as i64);
        let off_blk = bx.create_block();
        bx.ins().brif(is_mc, off_blk, &[], slow_blk, &[]);

        bx.switch_to_block(off_blk);
        let bit_off = bx.ins().load(types::I64, MemFlags::trusted(), mc_ptr, 16);
        let bit_lim = bx.ins().load(types::I64, MemFlags::trusted(), mc_ptr, 24);
        let rem8 = bx.ins().band_imm(bit_off, 7);
        let aligned = bx.ins().icmp_imm(IntCC::Equal, rem8, 0);
        let len_blk = bx.create_block();
        bx.ins().brif(aligned, len_blk, &[], slow_blk, &[]);

        bx.switch_to_block(len_blk);
        let alloc_sub_blk = bx.create_block();
        bx.append_block_param(alloc_sub_blk, types::I64); // bits_needed
        bx.append_block_param(alloc_sub_blk, types::I64); // end_bit

        if let Some(d) = beam_desc
            && d.size_all
        {
            let lim_rem8 = bx.ins().band_imm(bit_lim, 7);
            let lim_aligned = bx.ins().icmp_imm(IntCC::Equal, lim_rem8, 0);
            let bits_needed = bx.ins().isub(bit_lim, bit_off);
            if d.unit == 8 && d.fail_pc != NO_FAIL_PC {
                let go_blk = bx.create_block();
                self.emit_branch_with_backedge_check(bx, lim_aligned, pc, go_blk, d.fail_pc);
                bx.switch_to_block(go_blk);
                bx.ins().jump(
                    alloc_sub_blk,
                    &[BlockArg::Value(bits_needed), BlockArg::Value(bit_lim)],
                );
            } else {
                // For `unit == 1`, an unaligned tail is a valid bitstring (not a match failure!),
                // so route unaligned tails to `slow_blk` while byte-aligned tails run inline.
                bx.ins().brif(
                    lim_aligned,
                    alloc_sub_blk,
                    &[BlockArg::Value(bits_needed), BlockArg::Value(bit_lim)],
                    slow_blk,
                    &[],
                );
            }
        } else {
            let sz_w = if let Some(d) = beam_desc {
                self.read_op16(bx, d.size)
            } else {
                self.read_x(bx, insn.c())
            };
            let sz_tag = bx.ins().band_imm(sz_w, TAG_MASK as i64);
            let is_sm = bx.ins().icmp_imm(IntCC::Equal, sz_tag, TAG_SMALL as i64);
            let non_neg = bx.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, sz_w, 0);
            let sane_cap = bx
                .ins()
                .icmp_imm(IntCC::UnsignedLessThanOrEqual, sz_w, 1i64 << 52);
            let sz_ok1 = bx.ins().band(is_sm, non_neg);
            let sz_ok = bx.ins().band(sz_ok1, sane_cap);
            let check_end_blk = bx.create_block();
            bx.ins().brif(sz_ok, check_end_blk, &[], slow_blk, &[]);

            bx.switch_to_block(check_end_blk);
            let bits_needed = if beam_desc.is_some_and(|d| d.unit == 1) {
                let b_n = bx.ins().ushr_imm(sz_w, 3);
                let b_rem8 = bx.ins().band_imm(b_n, 7);
                let b_aligned = bx.ins().icmp_imm(IntCC::Equal, b_rem8, 0);
                let aligned_end_blk = bx.create_block();
                bx.ins()
                    .brif(b_aligned, aligned_end_blk, &[], slow_blk, &[]);
                bx.switch_to_block(aligned_end_blk);
                b_n
            } else {
                // Since `TAG_SMALL == 0`, `sz_w == (byte_len << 3) == bits_needed`!
                sz_w
            };
            let end_bit = bx.ins().iadd(bit_off, bits_needed);
            let fits = bx
                .ins()
                .icmp(IntCC::UnsignedLessThanOrEqual, end_bit, bit_lim);
            if let Some(d) = beam_desc
                && d.fail_pc != NO_FAIL_PC
            {
                let go_blk = bx.create_block();
                self.emit_branch_with_backedge_check(bx, fits, pc, go_blk, d.fail_pc);
                bx.switch_to_block(go_blk);
                bx.ins().jump(
                    alloc_sub_blk,
                    &[BlockArg::Value(bits_needed), BlockArg::Value(end_bit)],
                );
            } else {
                bx.ins().brif(
                    fits,
                    alloc_sub_blk,
                    &[BlockArg::Value(bits_needed), BlockArg::Value(end_bit)],
                    slow_blk,
                    &[],
                );
            }
        }

        bx.switch_to_block(alloc_sub_blk);
        let bits_needed = bx.block_params(alloc_sub_blk)[0];
        let end_bit = bx.block_params(alloc_sub_blk)[1];
        if is_beam {
            let over_512 = bx
                .ins()
                .icmp_imm(IntCC::UnsignedGreaterThan, bits_needed, 512);
            let fast_sub_blk = bx.create_block();
            let on_heap_blk = bx.create_block();
            bx.ins().brif(over_512, fast_sub_blk, &[], on_heap_blk, &[]);

            // Inline `0..=64`-byte (`bits_needed <= 512`) `HDR_HEAP_BIN` allocation (`1..=9` words)
            // so `<<>>` empty tails and short packet payloads never call `rt_exec_complex`!
            bx.switch_to_block(on_heap_blk);
            let byte_len = bx.ins().ushr_imm(bits_needed, 3);
            let len_p7 = bx.ins().iadd_imm(byte_len, 7);
            let data_words = bx.ins().ushr_imm(len_p7, 3);
            let total_words64 = bx.ins().iadd_imm(data_words, 1);
            let total_words32 = bx.ins().ireduce(types::I32, total_words64);

            self.block_verified_slack = 0;
            let pre_yt = bx.use_var(self.var_young_top);
            let next_pre_yt = bx.ins().iadd(pre_yt, total_words32);
            let ylim = bx.ins().load(
                types::I32,
                MemFlags::trusted(),
                self.val_actor,
                OFF_ACTOR_YOUNG_LIMIT,
            );
            let oom = bx.ins().icmp(IntCC::UnsignedGreaterThan, next_pre_yt, ylim);
            let hb_gc_blk = bx.create_block();
            let hb_ready_blk = bx.create_block();
            bx.ins().brif(oom, hb_gc_blk, &[], hb_ready_blk, &[]);

            bx.switch_to_block(hb_gc_blk);
            let zero64 = bx.ins().iconst(types::I64, 0);
            let r_gc = self.emit_callout(bx, OFF_H_GC_ALLOC, total_words64, zero64);
            self.emit_check_sentinel(bx, r_gc, None);
            bx.ins().jump(hb_ready_blk, &[]);

            bx.switch_to_block(hb_ready_blk);
            let d = beam_desc.unwrap();
            let is_empty = bx.ins().icmp_imm(IntCC::Equal, byte_len, 0);
            let hb_empty_blk = bx.create_block();
            let hb_nonempty_blk = bx.create_block();
            bx.ins()
                .brif(is_empty, hb_empty_blk, &[], hb_nonempty_blk, &[]);

            // Zero-byte `<<>>` `HDR_HEAP_BIN` (1 word total, 0 source derefs)!
            bx.switch_to_block(hb_empty_blk);
            let em_mc = self.read_op16(bx, d.ctx);
            let em_mc_ptr = self.resolve_direct_ptr(bx, em_mc);
            if !d.preserve_pos {
                bx.ins().store(MemFlags::trusted(), end_bit, em_mc_ptr, 16);
            }
            let em_ytop32 = bx.use_var(self.var_young_top);
            let em_next32 = bx.ins().iadd_imm(em_ytop32, 1);
            bx.def_var(self.var_young_top, em_next32);
            let em_ytop64 = bx.ins().uextend(types::I64, em_ytop32);
            let em_boff = bx.ins().ishl_imm(em_ytop64, 3);
            let em_ybase = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_SPACES,
            );
            let em_slot = bx.ins().iadd(em_ybase, em_boff);
            let em_hdr = bx
                .ins()
                .iconst(types::I64, RawWord::heap_bin_header(0).0 as i64);
            bx.ins().store(MemFlags::trusted(), em_hdr, em_slot, 0);
            let em_sh = bx.ins().ishl_imm(em_ytop64, 5);
            let em_w = bx.ins().bor_imm(em_sh, TAG_BOXED as i64);
            self.write_reg16(bx, d.dst, em_w);
            bx.ins().jump(cont_blk, &[]);

            // `1..=64`-byte `HDR_HEAP_BIN` copy (`HDR_HEAP_BIN` or `HDR_REFC_BIN` backing)!
            bx.switch_to_block(hb_nonempty_blk);
            let ne_mc = self.read_op16(bx, d.ctx);
            let ne_mc_ptr = self.resolve_direct_ptr(bx, ne_mc);
            let ne_orig = bx.ins().load(types::I64, MemFlags::trusted(), ne_mc_ptr, 8);
            let ne_tag = bx.ins().band_imm(ne_orig, TAG_MASK as i64);
            let ne_box = bx.ins().icmp_imm(IntCC::Equal, ne_tag, TAG_BOXED as i64);
            let ne_low5 = bx.ins().band_imm(ne_orig, 0x1F);
            let ne_not_det = bx.ins().icmp_imm(
                IntCC::NotEqual,
                ne_low5,
                ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
            );
            let ne_ok = bx.ins().band(ne_box, ne_not_det);
            let ne_disp_blk = bx.create_block();
            let ne_copy_blk = bx.create_block();
            bx.append_block_param(ne_copy_blk, types::I64); // src_base
            bx.ins().brif(ne_ok, ne_disp_blk, &[], slow_blk, &[]);

            bx.switch_to_block(ne_disp_blk);
            let ne_orig_ptr = self.resolve_direct_ptr(bx, ne_orig);
            let ne_orig_hdr = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), ne_orig_ptr, 0);
            let ne_sub = bx.ins().band_imm(ne_orig_hdr, HDR_SUBTAG_MASK as i64);
            let ne_is_hb = bx.ins().icmp_imm(IntCC::Equal, ne_sub, HDR_HEAP_BIN as i64);
            let ne_hb_blk = bx.create_block();
            let ne_rb_chk_blk = bx.create_block();
            bx.ins().brif(ne_is_hb, ne_hb_blk, &[], ne_rb_chk_blk, &[]);

            bx.switch_to_block(ne_hb_blk);
            let ne_hb_base = bx.ins().iadd_imm(ne_orig_ptr, 8);
            bx.ins().jump(ne_copy_blk, &[BlockArg::Value(ne_hb_base)]);

            bx.switch_to_block(ne_rb_chk_blk);
            let ne_is_rb = bx.ins().icmp_imm(IntCC::Equal, ne_sub, HDR_REFC_BIN as i64);
            let ne_rb_blk = bx.create_block();
            bx.ins().brif(ne_is_rb, ne_rb_blk, &[], slow_blk, &[]);

            bx.switch_to_block(ne_rb_blk);
            let ne_bin_id = bx
                .ins()
                .load(types::I64, MemFlags::trusted(), ne_orig_ptr, 8);
            let ne_cid = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CACHED_REFC_ID,
            );
            let ne_hit = bx.ins().icmp(IntCC::Equal, ne_bin_id, ne_cid);
            let ne_hit_blk = bx.create_block();
            let ne_miss_blk = bx.create_block();
            bx.ins().brif(ne_hit, ne_hit_blk, &[], ne_miss_blk, &[]);

            bx.switch_to_block(ne_hit_blk);
            let ne_cptr = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_CACHED_REFC_PTR,
            );
            bx.ins().jump(ne_copy_blk, &[BlockArg::Value(ne_cptr)]);

            bx.switch_to_block(ne_miss_blk);
            let ne_tlen = bx.ins().ushr_imm(ne_orig_hdr, 15);
            let ne_fptr = self.emit_callout(bx, OFF_H_CACHE_REFC_BIN, ne_bin_id, ne_tlen);
            let ne_fok = bx.ins().icmp_imm(IntCC::NotEqual, ne_fptr, 0);
            bx.ins().brif(
                ne_fok,
                ne_copy_blk,
                &[BlockArg::Value(ne_fptr)],
                slow_blk,
                &[],
            );

            bx.switch_to_block(ne_copy_blk);
            let src_base = bx.block_params(ne_copy_blk)[0];
            let cp_mc = self.read_op16(bx, d.ctx);
            let cp_mc_ptr = self.resolve_direct_ptr(bx, cp_mc);
            if !d.preserve_pos {
                bx.ins().store(MemFlags::trusted(), end_bit, cp_mc_ptr, 16);
            }
            let cp_ytop32 = bx.use_var(self.var_young_top);
            let cp_next32 = bx.ins().iadd(cp_ytop32, total_words32);
            bx.def_var(self.var_young_top, cp_next32);
            let cp_ytop64 = bx.ins().uextend(types::I64, cp_ytop32);
            let cp_boff = bx.ins().ishl_imm(cp_ytop64, 3);
            let cp_ybase = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_SPACES,
            );
            let cp_slot = bx.ins().iadd(cp_ybase, cp_boff);

            let hdr_len_bits = bx.ins().ishl_imm(byte_len, 15);
            let cp_hdr = bx
                .ins()
                .bor_imm(hdr_len_bits, RawWord::heap_bin_header(0).0 as i64);
            bx.ins().store(MemFlags::trusted(), cp_hdr, cp_slot, 0);
            // Zero the final data word first so padding bytes `byte_len..data_words*8` are 0!
            let last_w_off = bx.ins().ishl_imm(data_words, 3);
            let last_w_ptr = bx.ins().iadd(cp_slot, last_w_off);
            let zero_w = bx.ins().iconst(types::I64, 0);
            bx.ins().store(MemFlags::trusted(), zero_w, last_w_ptr, 0);

            let src_boff = bx.ins().ushr_imm(bit_off, 3);
            let src_ptr = bx.ins().iadd(src_base, src_boff);
            let dst_ptr = bx.ins().iadd_imm(cp_slot, 8);
            let unaligned = MemFlags::new().with_notrap();

            let full8_end = bx.ins().band_imm(byte_len, !7);
            let loop_hdr_blk = bx.create_block();
            bx.append_block_param(loop_hdr_blk, types::I64); // idx
            let loop_body_blk = bx.create_block();
            let tail4_blk = bx.create_block();
            let init_idx = bx.ins().iconst(types::I64, 0);
            bx.ins().jump(loop_hdr_blk, &[BlockArg::Value(init_idx)]);

            bx.switch_to_block(loop_hdr_blk);
            let idx = bx.block_params(loop_hdr_blk)[0];
            let more8 = bx.ins().icmp(IntCC::UnsignedLessThan, idx, full8_end);
            bx.ins().brif(more8, loop_body_blk, &[], tail4_blk, &[]);

            bx.switch_to_block(loop_body_blk);
            let s8 = bx.ins().iadd(src_ptr, idx);
            let d8 = bx.ins().iadd(dst_ptr, idx);
            let w64 = bx.ins().load(types::I64, unaligned, s8, 0);
            bx.ins().store(unaligned, w64, d8, 0);
            let next_idx = bx.ins().iadd_imm(idx, 8);
            bx.ins().jump(loop_hdr_blk, &[BlockArg::Value(next_idx)]);

            bx.switch_to_block(tail4_blk);
            let has4 = bx.ins().band_imm(byte_len, 4);
            let nz4 = bx.ins().icmp_imm(IntCC::NotEqual, has4, 0);
            let do4_blk = bx.create_block();
            let tail2_blk = bx.create_block();
            bx.append_block_param(tail2_blk, types::I64);
            bx.ins()
                .brif(nz4, do4_blk, &[], tail2_blk, &[BlockArg::Value(full8_end)]);

            bx.switch_to_block(do4_blk);
            let s4 = bx.ins().iadd(src_ptr, full8_end);
            let d4 = bx.ins().iadd(dst_ptr, full8_end);
            let w32 = bx.ins().load(types::I32, unaligned, s4, 0);
            bx.ins().store(unaligned, w32, d4, 0);
            let off_after4 = bx.ins().iadd_imm(full8_end, 4);
            bx.ins().jump(tail2_blk, &[BlockArg::Value(off_after4)]);

            bx.switch_to_block(tail2_blk);
            let pos2 = bx.block_params(tail2_blk)[0];
            let has2 = bx.ins().band_imm(byte_len, 2);
            let nz2 = bx.ins().icmp_imm(IntCC::NotEqual, has2, 0);
            let do2_blk = bx.create_block();
            let tail1_blk = bx.create_block();
            bx.append_block_param(tail1_blk, types::I64);
            bx.ins()
                .brif(nz2, do2_blk, &[], tail1_blk, &[BlockArg::Value(pos2)]);

            bx.switch_to_block(do2_blk);
            let s2 = bx.ins().iadd(src_ptr, pos2);
            let d2 = bx.ins().iadd(dst_ptr, pos2);
            let w16 = bx.ins().load(types::I16, unaligned, s2, 0);
            bx.ins().store(unaligned, w16, d2, 0);
            let off_after2 = bx.ins().iadd_imm(pos2, 2);
            bx.ins().jump(tail1_blk, &[BlockArg::Value(off_after2)]);

            bx.switch_to_block(tail1_blk);
            let pos1 = bx.block_params(tail1_blk)[0];
            let has1 = bx.ins().band_imm(byte_len, 1);
            let nz1 = bx.ins().icmp_imm(IntCC::NotEqual, has1, 0);
            let do1_blk = bx.create_block();
            let finish_hb_blk = bx.create_block();
            bx.ins().brif(nz1, do1_blk, &[], finish_hb_blk, &[]);

            bx.switch_to_block(do1_blk);
            let s1 = bx.ins().iadd(src_ptr, pos1);
            let d1 = bx.ins().iadd(dst_ptr, pos1);
            let w8 = bx.ins().load(types::I8, unaligned, s1, 0);
            bx.ins().store(unaligned, w8, d1, 0);
            bx.ins().jump(finish_hb_blk, &[]);

            bx.switch_to_block(finish_hb_blk);
            let cp_sh = bx.ins().ishl_imm(cp_ytop64, 5);
            let cp_w = bx.ins().bor_imm(cp_sh, TAG_BOXED as i64);
            self.write_reg16(bx, d.dst, cp_w);
            bx.ins().jump(cont_blk, &[]);

            bx.switch_to_block(fast_sub_blk);
        }
        let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 4);
        let mc_post = if let Some(d) = beam_desc {
            self.read_op16(bx, d.ctx)
        } else {
            self.read_x(bx, insn.b())
        };
        let mc_post_ptr = self.resolve_direct_ptr(bx, mc_post);
        let orig_post = bx
            .ins()
            .load(types::I64, MemFlags::trusted(), mc_post_ptr, 8);
        if !beam_desc.is_some_and(|d| d.preserve_pos) {
            bx.ins()
                .store(MemFlags::trusted(), end_bit, mc_post_ptr, 16);
        }

        let sub_hdr = bx
            .ins()
            .iconst(types::I64, RawWord::sub_bin_header(0, 0).0 as i64);
        let byte_off = bx.ins().ushr_imm(bit_off, 3);
        let byte_len = bx.ins().ushr_imm(bits_needed, 3);
        bx.ins().store(MemFlags::trusted(), sub_hdr, slot_ptr, 0);
        bx.ins().store(MemFlags::trusted(), orig_post, slot_ptr, 8);
        bx.ins().store(MemFlags::trusted(), byte_off, slot_ptr, 16);
        bx.ins().store(MemFlags::trusted(), byte_len, slot_ptr, 24);
        let shifted = bx.ins().ishl_imm(old_top, 5);
        let sub_word = bx.ins().bor_imm(shifted, TAG_BOXED as i64);
        if let Some(d) = beam_desc {
            self.write_reg16(bx, d.dst, sub_word);
        } else {
            self.write_x(bx, insn.a(), sub_word);
        }
        bx.ins().jump(cont_blk, &[]);

        bx.switch_to_block(slow_blk);
        let a = bx.ins().iconst(types::I64, pc as i64);
        let b = bx.ins().iconst(types::I64, insn.0 as i64);
        let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
        self.emit_check_sentinel(bx, r, None);
        bx.ins().jump(cont_blk, &[]);

        bx.switch_to_block(cont_blk);
        self.known_x = saved_bin_x;
        self.known_y = saved_bin_y;
        if let Some(d) = beam_desc {
            self.set_reg16_type(d.dst, KnownRegType::Unknown);
        } else {
            self.set_x_type(insn.a(), KnownRegType::Unknown);
        }
        false
    }

    /// Lowers one `Insn(u64)`. Returns `true` if the current block ended in a terminator.
    fn lower_insn(&mut self, bx: &mut FunctionBuilder<'_>, pc: usize, insn: Insn) -> bool {
        self.apply_insn_hints(pc, insn);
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
                self.set_x_type(insn.a(), KnownRegType::SmallI61);
                false
            }
            x if x == Opcode::LoadAtom as u8 => {
                self.inline_fast_ops += 1;
                let atom_id = insn.imm_u32();
                let v = bx.ins().iconst(types::I64, RawWord::atom(atom_id).0 as i64);
                self.write_x(bx, insn.a(), v);
                let ty = if atom_id == ATOM_TRUE || atom_id == ATOM_FALSE {
                    KnownRegType::Boolean
                } else {
                    KnownRegType::Atom
                };
                self.set_x_type(insn.a(), ty);
                false
            }
            x if x == Opcode::LoadLiteral as u8 => {
                let idx = insn.imm_u32() as usize;
                if let Some(&lit) = self.module.root_literals.get(idx) {
                    self.inline_fast_ops += 1;
                    let v = if is_inlinable_lit(lit, self.frozen_atom_limit) {
                        bx.ins().iconst(types::I64, lit.0 as i64)
                    } else {
                        let lits_base = self.load_cur_root_lits_ptr(bx);
                        let byte_off = idx.saturating_mul(8);
                        if let Ok(off32) = i32::try_from(byte_off) {
                            bx.ins()
                                .load(types::I64, MemFlags::trusted(), lits_base, off32)
                        } else {
                            let addr = bx.ins().iadd_imm(lits_base, byte_off as i64);
                            bx.ins().load(types::I64, MemFlags::trusted(), addr, 0)
                        }
                    };
                    let ty = KnownRegType::from_literal_word(self.lit_words, lit);
                    self.write_x(bx, insn.a(), v);
                    self.set_x_type(insn.a(), ty);
                    false
                } else {
                    self.emit_sync_to_actor(bx, Some(pc as u32));
                    let k = bx.ins().iconst(types::I64, RAW_KIND_FAULT as i64);
                    let c = bx.ins().iconst(types::I64, FAULT_BAD_LITERAL as i64);
                    self.emit_turn_exit(bx, k, c);
                    true
                }
            }
            x if x == Opcode::Move as u8 => {
                self.inline_fast_ops += 1;
                let src_idx = insn.b();
                let dst_idx = insn.a();
                if let Some((f_mask, t_mask)) = self
                    .active_tier2
                    .as_ref()
                    .map(|t2| (t2.plan.float_mask, t2.plan.temp_float_mask))
                    && src_idx < 6
                    && ((f_mask | t_mask) & (1u8 << src_idx)) != 0
                {
                    if dst_idx < 6 && (f_mask & (1u8 << dst_idx)) != 0 {
                        let fv = bx.use_var(self.var_loop_f64[src_idx]);
                        bx.def_var(self.var_loop_f64[dst_idx], fv);
                        if let Some(t2) = &mut self.active_tier2 {
                            t2.materialized_mask &= !(1u8 << dst_idx);
                        }
                        self.set_x_type(dst_idx, KnownRegType::FiniteFloat);
                        return false;
                    }
                    if dst_idx == 0 {
                        let fv = bx.use_var(self.var_loop_f64[src_idx]);
                        let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 2);
                        let hdr = bx
                            .ins()
                            .iconst(types::I64, RawWord::float_header().0 as i64);
                        bx.ins().store(MemFlags::trusted(), hdr, slot_ptr, 0);
                        bx.ins().store(MemFlags::trusted(), fv, slot_ptr, 8);
                        let shifted = bx.ins().ishl_imm(old_top, 5);
                        let tagged = bx.ins().bor_imm(shifted, TAG_BOXED as i64);
                        self.write_x(bx, 0, tagged);
                        self.set_x_type(0, KnownRegType::FiniteFloat);
                        if let Some(t2) = &mut self.active_tier2 {
                            t2.materialized_mask |= 1u8;
                        }
                        return false;
                    }
                }
                let src_ty = self
                    .known_x
                    .get(src_idx)
                    .copied()
                    .unwrap_or(KnownRegType::Unknown);
                let cached_fr = (src_idx < 6).then(|| self.x_unboxed_fr[src_idx]).flatten();
                let v = self.read_x(bx, src_idx);
                self.write_x(bx, dst_idx, v);
                self.set_x_type(dst_idx, src_ty);
                if dst_idx < 6 {
                    self.x_unboxed_fr[dst_idx] = cached_fr;
                }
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
                // The destination can be an operand, and the fault reports the operands.
                let ok_blk = bx.create_block();
                bx.ins().brif(ovf, fault_blk, &[], ok_blk, &[]);

                bx.switch_to_block(ok_blk);
                self.write_x(bx, insn.a(), res);
                bx.ins().jump(cont_blk, &[]);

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
                if self.preemption_enabled && (target as usize) <= pc {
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
                if self.preemption_enabled && (target as usize) <= pc {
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
                self.set_x_type(insn.a(), KnownRegType::Cons);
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
                self.set_x_type(
                    insn.a(),
                    KnownRegType::TupleMinArity {
                        min: 2,
                        exact: true,
                    },
                );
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
                self.known_y = [KnownRegType::Unknown; TRACKED_Y_REGS];
                let stack_need = insn.a16() as usize;
                let heap_need = insn.b16() as usize;
                if stack_need <= 8 {
                    self.inline_fast_ops += 1;
                    let y_top32 = bx.use_var(self.var_y_top);
                    let new_y32 = bx.ins().iadd_imm(y_top32, stack_need as i64);
                    let new_y64 = bx.ins().uextend(types::I64, new_y32);
                    let y_cap64 = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        self.val_ctx,
                        OFF_CTX_Y_STACK_LEN,
                    );
                    let y_overflow = bx.ins().icmp(IntCC::UnsignedGreaterThan, new_y64, y_cap64);

                    // DREAM keeps Y-stack and young heap separate: check `young_top + heap_need > young_limit`.
                    let cur_htop = bx.use_var(self.var_young_top);
                    let next_htop = bx.ins().iadd_imm(cur_htop, heap_need as i64);
                    let h_lim = bx.ins().load(
                        types::I32,
                        MemFlags::trusted(),
                        self.val_actor,
                        OFF_ACTOR_YOUNG_LIMIT,
                    );
                    let h_overflow = if heap_need == 0 {
                        let ov = bx.ins().icmp(IntCC::UnsignedGreaterThan, next_htop, h_lim);
                        let lim_zero = bx.ins().icmp_imm(IntCC::Equal, h_lim, 0);
                        bx.ins().bor(ov, lim_zero)
                    } else {
                        bx.ins().icmp(IntCC::UnsignedGreaterThan, next_htop, h_lim)
                    };
                    let slow = bx.ins().bor(y_overflow, h_overflow);

                    let fast_blk = bx.create_block();
                    let slow_blk = bx.create_block();
                    let cont_blk = bx.create_block();
                    bx.ins().brif(slow, slow_blk, &[], fast_blk, &[]);

                    bx.switch_to_block(fast_blk);
                    if stack_need > 0 {
                        let skip_mask = y_init_mask_after_allocate(
                            self.module,
                            &self.is_leader,
                            self.range_start,
                            self.range_end,
                            pc + 1,
                            stack_need,
                        );
                        let all_mask = ((1u16 << stack_need) - 1) as u8;
                        if (skip_mask & all_mask) != all_mask {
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
                                // `slot` in memory (`y_top + slot`) corresponds to `Y[stack_need - 1 - slot]`.
                                let y_idx = stack_need - 1 - slot;
                                if (skip_mask & (1u8 << y_idx)) == 0 {
                                    bx.ins().store(
                                        MemFlags::trusted(),
                                        nil_v,
                                        dst_ptr,
                                        (slot * 8) as i32,
                                    );
                                }
                            }
                        }
                        bx.def_var(self.var_y_top, new_y32);
                    }
                    bx.ins().jump(cont_blk, &[]);

                    bx.switch_to_block(slow_blk);
                    let packed = (((insn.c16() as u64) + 1) << 32) | (heap_need as u64);
                    let sn_v = bx.ins().iconst(types::I64, stack_need as i64);
                    let hn_v = bx.ins().iconst(types::I64, packed as i64);
                    let r = self.emit_callout(bx, OFF_H_ALLOC_STACK_HEAP, sn_v, hn_v);
                    self.emit_check_sentinel(bx, r, None);
                    bx.ins().jump(cont_blk, &[]);

                    bx.switch_to_block(cont_blk);
                    self.block_verified_slack = heap_need as u32;
                    false
                } else {
                    let packed = (((insn.c16() as u64) + 1) << 32) | (heap_need as u64);
                    let sn_v = bx.ins().iconst(types::I64, stack_need as i64);
                    let hn_v = bx.ins().iconst(types::I64, packed as i64);
                    let r = self.emit_callout(bx, OFF_H_ALLOC_STACK_HEAP, sn_v, hn_v);
                    self.emit_check_sentinel(bx, r, None);
                    self.block_verified_slack = heap_need as u32;
                    false
                }
            }
            x if x == Opcode::BDeallocate as u8 || x == Opcode::BTrim as u8 => {
                self.inline_fast_ops += 1;
                self.known_y = [KnownRegType::Unknown; TRACKED_Y_REGS];
                let drop_w = insn.a16() as i64;
                let y_top32 = bx.use_var(self.var_y_top);
                let new_y32 = bx.ins().iadd_imm(y_top32, -drop_w);
                bx.def_var(self.var_y_top, new_y32);
                let cur_wm = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_Y_WATERMARK,
                );
                let above = bx.ins().icmp(IntCC::UnsignedGreaterThan, cur_wm, new_y32);
                let clamp_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(above, clamp_blk, &[], cont_blk, &[]);
                bx.switch_to_block(clamp_blk);
                bx.ins().store(
                    MemFlags::trusted(),
                    new_y32,
                    self.val_ctx,
                    OFF_CTX_Y_WATERMARK,
                );
                bx.ins().jump(cont_blk, &[]);
                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::BTestHeap as u8 => {
                self.inline_fast_ops += 1;
                if self
                    .active_tier2
                    .as_ref()
                    .is_some_and(|t2| t2.plan.elide_inner_test_heap)
                {
                    return false;
                }
                let heap_need = insn.imm_u32();
                let live_plus_one = u64::from(insn.a16()) + 1;
                // The inline check adds the need to a 32-bit young top, so a need too
                // large for that sum goes straight to the collector's own check.
                if heap_need > u32::from(u16::MAX) {
                    let hn_v = bx.ins().iconst(types::I64, i64::from(heap_need));
                    let live_v = bx.ins().iconst(types::I64, live_plus_one as i64);
                    let r = self.emit_callout(bx, OFF_H_GC_ALLOC, hn_v, live_v);
                    self.emit_check_sentinel(bx, r, None);
                    self.block_verified_slack = heap_need;
                    return false;
                }
                let cur_ytop = bx.use_var(self.var_young_top);
                let next_ytop = bx.ins().iadd_imm(cur_ytop, heap_need as i64);
                let limit = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_actor,
                    OFF_ACTOR_YOUNG_LIMIT,
                );
                let oom_sz = bx.ins().icmp(IntCC::UnsignedGreaterThan, next_ytop, limit);
                let oom = if heap_need == 0 {
                    let lim_zero = bx.ins().icmp_imm(IntCC::Equal, limit, 0);
                    bx.ins().bor(oom_sz, lim_zero)
                } else {
                    oom_sz
                };
                let gc_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(oom, gc_blk, &[], cont_blk, &[]);

                bx.switch_to_block(gc_blk);
                let hn_v = bx.ins().iconst(types::I64, heap_need as i64);
                let live_v = bx.ins().iconst(types::I64, live_plus_one as i64);
                let r = self.emit_callout(bx, OFF_H_GC_ALLOC, hn_v, live_v);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                self.block_verified_slack = heap_need;
                false
            }
            x if x == Opcode::BInitYreg as u8 => {
                self.inline_fast_ops += 1;
                let y_idx = insn.a16() as usize;
                let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                self.write_y(bx, y_idx, nil_v);
                if let Some(slot) = self.known_y.get_mut(y_idx) {
                    *slot = KnownRegType::Nil;
                }
                false
            }
            x if x == Opcode::BMove as u8 => {
                self.inline_fast_ops += 1;
                let src_op = insn.op_b16();
                let dst_reg = insn.reg_a16();
                if let Some((f_mask, t_mask)) = self
                    .active_tier2
                    .as_ref()
                    .map(|t2| (t2.plan.float_mask, t2.plan.temp_float_mask))
                {
                    let src_x = (src_op.kind() == Op16::KIND_X)
                        .then(|| (src_op.payload_u16() as usize) & (MAX_X_REGS - 1));
                    let dst_x = (!dst_reg.is_y()).then(|| dst_reg.index());
                    if let Some(sx) = src_x
                        && sx < 6
                        && ((f_mask | t_mask) & (1u8 << sx)) != 0
                    {
                        if let Some(dx) = dst_x
                            && dx < 6
                            && (f_mask & (1u8 << dx)) != 0
                        {
                            let fv = bx.use_var(self.var_loop_f64[sx]);
                            bx.def_var(self.var_loop_f64[dx], fv);
                            if let Some(t2) = &mut self.active_tier2 {
                                t2.materialized_mask &= !(1u8 << dx);
                            }
                            self.set_x_type(dx, KnownRegType::FiniteFloat);
                            return false;
                        }
                        if dst_x == Some(0) {
                            // Exit return move `BMove X0, X[sx]` right before `BReturn`!
                            let fv = bx.use_var(self.var_loop_f64[sx]);
                            let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 2);
                            let hdr = bx
                                .ins()
                                .iconst(types::I64, RawWord::float_header().0 as i64);
                            bx.ins().store(MemFlags::trusted(), hdr, slot_ptr, 0);
                            bx.ins().store(MemFlags::trusted(), fv, slot_ptr, 8);
                            let shifted = bx.ins().ishl_imm(old_top, 5);
                            let tagged = bx.ins().bor_imm(shifted, TAG_BOXED as i64);
                            self.write_x(bx, 0, tagged);
                            self.set_x_type(0, KnownRegType::FiniteFloat);
                            if let Some(t2) = &mut self.active_tier2 {
                                t2.materialized_mask |= 1u8;
                            }
                            return false;
                        }
                    }
                }
                let src_ty = self.op_known_type(src_op);
                let cached_fr = if src_op.kind() == Op16::KIND_X {
                    let sidx = (src_op.payload_u16() as usize) & (MAX_X_REGS - 1);
                    (sidx < 6).then(|| self.x_unboxed_fr[sidx]).flatten()
                } else {
                    None
                };
                let v = self.read_op16(bx, src_op);
                self.write_reg16(bx, dst_reg, v);
                self.set_reg16_type(dst_reg, src_ty);
                if !dst_reg.is_y() && dst_reg.index() < 6 {
                    self.x_unboxed_fr[dst_reg.index()] = cached_fr;
                }
                false
            }
            x if x == Opcode::BSwap as u8 => {
                self.inline_fast_ops += 1;
                self.hoisted_flat_maps = [None; TRACKED_X_REGS];
                let ra = insn.reg_a16();
                let rb = insn.reg_b16();
                let a_ty = self.reg16_known_type(ra);
                let b_ty = self.reg16_known_type(rb);
                let a_fr = (!ra.is_y() && ra.index() < 6)
                    .then(|| self.x_unboxed_fr[ra.index()])
                    .flatten();
                let b_fr = (!rb.is_y() && rb.index() < 6)
                    .then(|| self.x_unboxed_fr[rb.index()])
                    .flatten();
                let va = self.read_reg16(bx, ra);
                let vb = self.read_reg16(bx, rb);
                self.write_reg16(bx, ra, vb);
                self.write_reg16(bx, rb, va);
                self.set_reg16_type(ra, b_ty);
                self.set_reg16_type(rb, a_ty);
                if !ra.is_y() && ra.index() < 6 {
                    self.x_unboxed_fr[ra.index()] = b_fr;
                }
                if !rb.is_y() && rb.index() < 6 {
                    self.x_unboxed_fr[rb.index()] = a_fr;
                }
                false
            }
            x if x == Opcode::BCall as u8 => {
                self.inline_fast_ops += 1;
                let target_pc = insn.imm_u32();
                if let Some(&(fref, callee_arity, callee_base)) = self.fast_callees.get(&target_pc)
                {
                    return self.emit_direct_fast_local_call(
                        bx,
                        pc,
                        target_pc,
                        fref,
                        callee_arity,
                        callee_base,
                    );
                }
                self.known_x = [KnownRegType::Unknown; TRACKED_X_REGS];
                self.x_unboxed_fr = [None; 6];
                if self.is_fast_func() {
                    self.emit_inline_local_cross_func_call(bx, pc, target_pc, false)
                } else if self.in_range(target_pc) {
                    self.emit_push_beam_frame_inline(bx, (pc + 1) as u32);
                    let tblk = self.target_block(target_pc);
                    self.emit_reds_step_and_jump(bx, target_pc, tblk);
                    true
                } else {
                    self.emit_inline_local_cross_func_call(bx, pc, target_pc, false)
                }
            }
            x if x == Opcode::BCallOnly as u8 => {
                // Zero-frame intra-module SSA tail-call jump (or native cross-function call)!
                self.inline_fast_ops += 1;
                let target_pc = insn.imm_u32();
                if let Some(t2_hdr) = self
                    .active_tier2
                    .as_ref()
                    .and_then(|t2| (target_pc as usize == t2.plan.entry_pc).then_some(t2.hdr_blk))
                {
                    self.emit_reds_step_and_jump(bx, target_pc, t2_hdr);
                    return true;
                }
                if let Some(&pre_blk) = self.reentry_preheader_blks.get(&target_pc) {
                    self.emit_reds_step_and_jump(bx, target_pc, pre_blk);
                    return true;
                }
                if let LowerMode::FastFunc { entry_pc, .. } = self.mode {
                    if target_pc == entry_pc {
                        let tblk = self.target_block(target_pc);
                        self.emit_reds_step_and_jump(bx, target_pc, tblk);
                        return true;
                    }
                    return self.emit_inline_local_cross_func_call(bx, pc, target_pc, true);
                }
                if self.in_range(target_pc) {
                    let tblk = self.target_block(target_pc);
                    self.emit_reds_step_and_jump(bx, target_pc, tblk);
                    true
                } else {
                    self.emit_inline_local_cross_func_call(bx, pc, target_pc, true)
                }
            }
            x if x == Opcode::BCallExt as u8 || x == Opcode::BCallExtOnly as u8 => {
                let is_tail = x == Opcode::BCallExtOnly as u8;
                self.emit_inline_call_ext(bx, pc, insn, is_tail)
            }
            x if x == Opcode::BReturn as u8 => {
                self.inline_fast_ops += 1;
                self.materialize_tier2_floats(bx, 1u8);
                let ret_val = self.read_x(bx, 0);
                if self.is_fast_func() {
                    let ytop = bx.use_var(self.var_young_top);
                    let ystack = bx.use_var(self.var_y_top);
                    let reds = bx.use_var(self.var_reds);
                    bx.ins().return_(&[ret_val, ytop, ystack, reds]);
                    return true;
                }
                // Fast inline return when `ctx.call_depth == ctx.native_floor_depth`,
                // plus inline same-module BEAM frame pop when `depth > floor`!
                let depth = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_CALL_DEPTH,
                );
                let floor = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_NATIVE_FLOOR_DEPTH,
                );
                let at_floor = bx.ins().icmp(IntCC::Equal, depth, floor);
                let top_ret_blk = bx.create_block();
                let check_inline_pop_blk = bx.create_block();
                let slow_pop_blk = bx.create_block();
                bx.ins()
                    .brif(at_floor, top_ret_blk, &[], check_inline_pop_blk, &[]);

                bx.switch_to_block(top_ret_blk);
                self.emit_sync_to_actor(bx, Some(pc as u32));
                let k_done = bx.ins().iconst(types::I64, 0);
                self.emit_turn_exit(bx, k_done, ret_val);

                bx.switch_to_block(check_inline_pop_blk);
                let above_floor = bx.ins().icmp(IntCC::UnsignedGreaterThan, depth, floor);
                let inspect_cf_blk = bx.create_block();
                bx.ins()
                    .brif(above_floor, inspect_cf_blk, &[], slow_pop_blk, &[]);

                bx.switch_to_block(inspect_cf_blk);
                let prev_d = bx.ins().iadd_imm(depth, -1);
                let prev_d64 = bx.ins().uextend(types::I64, prev_d);
                let cf_base = bx.ins().load(
                    types::I64,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_CALL_FRAMES_PTR,
                );
                let cf_off = bx.ins().imul_imm(prev_d64, SIZE_CALL_FRAME);
                let cf_ptr = bx.ins().iadd(cf_base, cf_off);
                let caller_mod = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    cf_ptr,
                    OFF_CF_CALLER_MOD_ID,
                );
                let cur_mod = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_ACTIVE_MOD_ID,
                );
                let ret_dst8 =
                    bx.ins()
                        .load(types::I8, MemFlags::trusted(), cf_ptr, OFF_CF_RET_DST);
                let ret_dst = bx.ins().uextend(types::I64, ret_dst8);
                let same_mod = bx.ins().icmp(IntCC::Equal, caller_mod, cur_mod);
                let is_beam_cf =
                    bx.ins()
                        .icmp_imm(IntCC::Equal, ret_dst, CALL_FRAME_BEAM_MARKER as i64);
                let fast_pop_ok = bx.ins().band(same_mod, is_beam_cf);
                let inline_pop_blk = bx.create_block();
                bx.ins()
                    .brif(fast_pop_ok, inline_pop_blk, &[], slow_pop_blk, &[]);

                bx.switch_to_block(inline_pop_blk);
                bx.ins().store(
                    MemFlags::trusted(),
                    prev_d,
                    self.val_ctx,
                    OFF_CTX_CALL_DEPTH,
                );
                self.emit_clamp_y_watermark(bx, prev_d);
                let ret_pc32 =
                    bx.ins()
                        .load(types::I32, MemFlags::trusted(), cf_ptr, OFF_CF_RET_PC);
                bx.ins()
                    .jump(self.breturn_dispatch_blk, &[BlockArg::Value(ret_pc32)]);

                bx.switch_to_block(slow_pop_blk);
                let c_pc = bx.ins().iconst(types::I64, pc as i64);
                let r = self.emit_callout(bx, OFF_H_POP_FRAME, ret_val, c_pc);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(self.fault_bad_pc_blk, &[]);
                true
            }
            x if x == Opcode::BIsType as u8 => {
                let pass_pc = (pc + 1) as u32;
                let fail_pc = insn.imm_u32();
                let pass_blk = self.target_block(pass_pc);
                let fail_blk = self.target_block(fail_pc);
                let Some(kind) = TypeTestKind::from_u8(insn.flags_u8()) else {
                    self.emit_sync_to_actor(bx, Some(pc as u32));
                    let k = bx.ins().iconst(types::I64, RAW_KIND_FAULT as i64);
                    let c = bx.ins().iconst(types::I64, FAULT_BAD_INSN as i64);
                    self.emit_turn_exit(bx, k, c);
                    return true;
                };
                let val_op = insn.op_a16();
                let known_ty = self.op_known_type(val_op);
                let fail_types = self.known_x;
                let mut pass_types = self.known_x;
                if val_op.kind() == Op16::KIND_X {
                    let idx = (val_op.payload_u16() as usize) & (MAX_X_REGS - 1);
                    if let Some(slot) = pass_types.get_mut(idx) {
                        *slot = slot.refine(KnownRegType::for_type_test_pass(kind));
                    }
                }
                if let Some(decided) = known_ty.decide_type_test(kind) {
                    self.inline_fast_ops += 1;
                    if decided {
                        self.propagate_types_to(pass_pc, &pass_types);
                        bx.ins().jump(pass_blk, &[]);
                    } else {
                        self.propagate_types_to(fail_pc, &fail_types);
                        self.emit_jump_with_backedge_check(bx, pc, fail_pc);
                    }
                    return true;
                }
                self.propagate_types_to(pass_pc, &pass_types);
                self.propagate_types_to(fail_pc, &fail_types);

                let val = self.read_op16(bx, val_op);
                match kind {
                    TypeTestKind::Integer | TypeTestKind::Number => {
                        self.inline_fast_ops += 1;
                        let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                        let is_sm = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
                        let box_blk = bx.create_block();
                        let hdr_blk = bx.create_block();
                        bx.ins().brif(is_sm, pass_blk, &[], box_blk, &[]);

                        bx.switch_to_block(box_blk);
                        let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                        bx.ins().brif(is_box, hdr_blk, &[], fail_blk, &[]);

                        bx.switch_to_block(hdr_blk);
                        let obj_ptr = self.resolve_direct_ptr(bx, val);
                        let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                        let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                        let ok = if kind == TypeTestKind::Integer {
                            bx.ins().icmp_imm(IntCC::Equal, sub, HDR_BIG_INT as i64)
                        } else {
                            let m_big = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_BIG_INT as i64);
                            let m_flt = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLOAT as i64);
                            bx.ins().bor(m_big, m_flt)
                        };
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
                    TypeTestKind::Pid | TypeTestKind::Port => {
                        self.inline_fast_ops += 1;
                        let (imm_tag, ext_kind) = if kind == TypeTestKind::Pid {
                            (IMM_PID_TAG, dreamvm_core_word::erly_bridge::EXT_ID_KIND_PID)
                        } else {
                            (
                                IMM_PORT_TAG,
                                dreamvm_core_word::erly_bridge::EXT_ID_KIND_PORT,
                            )
                        };
                        let b0 = bx.ins().band_imm(val, IMM_BYTE_MASK as i64);
                        let is_imm = bx.ins().icmp_imm(IntCC::Equal, b0, imm_tag as i64);
                        let box_blk = bx.create_block();
                        let hdr_blk = bx.create_block();
                        bx.ins().brif(is_imm, pass_blk, &[], box_blk, &[]);

                        bx.switch_to_block(box_blk);
                        let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                        let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                        bx.ins().brif(is_box, hdr_blk, &[], fail_blk, &[]);

                        bx.switch_to_block(hdr_blk);
                        let obj_ptr = self.resolve_direct_ptr(bx, val);
                        let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                        let ok = self.external_id_kind_is(bx, hdr, ext_kind);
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
                            let r1 = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_LOCAL_REF as i64);
                            let r2 = bx.ins().icmp_imm(
                                IntCC::Equal,
                                sub,
                                dreamvm_core_word::HDR_COLD_HANDLE as i64,
                            );
                            let r3 = self.external_id_kind_is(
                                bx,
                                hdr,
                                dreamvm_core_word::erly_bridge::EXT_ID_KIND_REF,
                            );
                            let local = bx.ins().bor(r1, r2);
                            bx.ins().bor(local, r3)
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
                let pass_pc = (pc + 1) as u32;
                let fail_pc = insn.target_pc24();
                let pass_blk = self.target_block(pass_pc);
                let fail_blk = self.target_block(fail_pc);
                let fail_types = self.known_x;
                let mut pass_types = self.known_x;
                let val_op = insn.op_a16();
                if val_op.kind() == Op16::KIND_X {
                    let idx = (val_op.payload_u16() as usize) & (MAX_X_REGS - 1);
                    if let Some(slot) = pass_types.get_mut(idx) {
                        *slot = slot.refine(KnownRegType::Fun);
                    }
                }
                self.propagate_types_to(pass_pc, &pass_types);
                self.propagate_types_to(fail_pc, &fail_types);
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
                let op_a = insn.op_a16();
                let op_b = insn.op_b16();
                let lhs = self.read_op16(bx, op_a);
                let rhs = self.read_op16(bx, op_b);
                let pass_pc = (pc + 1) as u32;
                let pass_blk = self.target_block(pass_pc);
                let fail_pc = insn.target_pc24();

                let ty_a = self.op_known_type(op_a);
                let ty_b = self.op_known_type(op_b);
                let mut pass_types = self.known_x;
                let fail_types = self.known_x;
                if is_eq_op {
                    if op_a.kind() == Op16::KIND_X {
                        let idx = (op_a.payload_u16() as usize) & (MAX_X_REGS - 1);
                        if let Some(slot) = pass_types.get_mut(idx) {
                            *slot = slot.refine(ty_b);
                        }
                    }
                    if op_b.kind() == Op16::KIND_X {
                        let idx = (op_b.payload_u16() as usize) & (MAX_X_REGS - 1);
                        if let Some(slot) = pass_types.get_mut(idx) {
                            *slot = slot.refine(ty_a);
                        }
                    }
                }
                self.propagate_types_to(pass_pc, &pass_types);
                self.propagate_types_to(fail_pc, &fail_types);

                if self.op_is_known_immediate(op_a) || self.op_is_known_immediate(op_b) {
                    let cc = if is_eq_op {
                        IntCC::Equal
                    } else {
                        IntCC::NotEqual
                    };
                    let ok = bx.ins().icmp(cc, lhs, rhs);
                    self.emit_branch_with_backedge_check(bx, ok, pc, pass_blk, fail_pc);
                    return true;
                }

                let same_bits = bx.ins().icmp(IntCC::Equal, lhs, rhs);
                let diff_blk = bx.create_block();
                if is_eq_op {
                    bx.ins().brif(same_bits, pass_blk, &[], diff_blk, &[]);
                } else {
                    let not_same = bx.ins().icmp_imm(IntCC::Equal, same_bits, 0);
                    self.emit_branch_with_backedge_check(bx, not_same, pc, diff_blk, fail_pc);
                }

                bx.switch_to_block(diff_blk);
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
                let op_a = insn.op_a16();
                let op_b = insn.op_b16();
                let lhs = self.read_op16(bx, op_a);
                let rhs = self.read_op16(bx, op_b);
                let pass_pc = (pc + 1) as u32;
                let pass_blk = self.target_block(pass_pc);
                let fail_pc = insn.target_pc24();
                let out_types = self.known_x;
                self.propagate_types_to(pass_pc, &out_types);
                self.propagate_types_to(fail_pc, &out_types);

                let cc = if x == Opcode::BIsLt as u8 {
                    IntCC::SignedLessThan
                } else if x == Opcode::BIsGe as u8 {
                    IntCC::SignedGreaterThanOrEqual
                } else if x == Opcode::BIsEq as u8 {
                    IntCC::Equal
                } else {
                    IntCC::NotEqual
                };

                if let Some(both_small) = self.emit_check_both_small(bx, op_a, lhs, op_b, rhs) {
                    let fast_blk = bx.create_block();
                    let slow_blk = bx.create_block();
                    bx.ins().brif(both_small, fast_blk, &[], slow_blk, &[]);

                    bx.switch_to_block(fast_blk);
                    let ok_fast = bx.ins().icmp(cc, lhs, rhs);
                    self.emit_branch_with_backedge_check(bx, ok_fast, pc, pass_blk, fail_pc);

                    bx.switch_to_block(slow_blk);
                    let a = bx.ins().iconst(types::I64, x as i64);
                    let b = bx.ins().iconst(types::I64, insn.0 as i64);
                    let res = self.emit_callout(bx, OFF_H_CMP_OR_TEST, a, b);
                    let ok_slow = bx.ins().icmp_imm(IntCC::NotEqual, res, 0);
                    self.emit_branch_with_backedge_check(bx, ok_slow, pc, pass_blk, fail_pc);
                } else {
                    let ok_fast = bx.ins().icmp(cc, lhs, rhs);
                    self.emit_branch_with_backedge_check(bx, ok_fast, pc, pass_blk, fail_pc);
                }
                true
            }
            x if x == Opcode::BTestArity as u8 => {
                self.inline_fast_ops += 1;
                let val_op = insn.op_a16();
                let known_ty = self.op_known_type(val_op);
                let expected = insn.b16() as usize;
                let pass_pc = (pc + 1) as u32;
                let fail_pc = insn.target_pc24();
                let pass_blk = self.target_block(pass_pc);
                let fail_blk = self.target_block(fail_pc);

                let fail_types = self.known_x;
                let mut pass_types = self.known_x;
                let refined_pass = if expected == 0 {
                    KnownRegType::EmptyTuple
                } else {
                    KnownRegType::TupleMinArity {
                        min: expected as u16,
                        exact: true,
                    }
                };
                if val_op.kind() == Op16::KIND_X {
                    let idx = (val_op.payload_u16() as usize) & (MAX_X_REGS - 1);
                    if let Some(slot) = pass_types.get_mut(idx) {
                        *slot = refined_pass;
                    }
                }

                if expected == 0 {
                    if known_ty == KnownRegType::EmptyTuple {
                        self.propagate_types_to(pass_pc, &pass_types);
                        bx.ins().jump(pass_blk, &[]);
                        return true;
                    }
                    if known_ty.nonempty_tuple_min().is_some()
                        || known_ty.decide_type_test(TypeTestKind::Tuple) == Some(false)
                    {
                        self.propagate_types_to(fail_pc, &fail_types);
                        self.emit_jump_with_backedge_check(bx, pc, fail_pc);
                        return true;
                    }
                    self.propagate_types_to(pass_pc, &pass_types);
                    self.propagate_types_to(fail_pc, &fail_types);
                    let val = self.read_op16(bx, val_op);
                    let ok = bx.ins().icmp_imm(IntCC::Equal, val, EMPTY_TUPLE_RAW as i64);
                    bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                } else {
                    if known_ty == KnownRegType::EmptyTuple
                        || known_ty.decide_type_test(TypeTestKind::Tuple) == Some(false)
                    {
                        self.propagate_types_to(fail_pc, &fail_types);
                        self.emit_jump_with_backedge_check(bx, pc, fail_pc);
                        return true;
                    }
                    if let KnownRegType::TupleMinArity { min, exact: true } = known_ty {
                        if (min as usize) == expected {
                            self.propagate_types_to(pass_pc, &pass_types);
                            bx.ins().jump(pass_blk, &[]);
                        } else {
                            self.propagate_types_to(fail_pc, &fail_types);
                            self.emit_jump_with_backedge_check(bx, pc, fail_pc);
                        }
                        return true;
                    }
                    self.propagate_types_to(pass_pc, &pass_types);
                    self.propagate_types_to(fail_pc, &fail_types);
                    let val = self.read_op16(bx, val_op);
                    if known_ty.nonempty_tuple_min().is_some() {
                        let obj_ptr = self.resolve_direct_ptr(bx, val);
                        let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                        let ok = bx.ins().icmp_imm(
                            IntCC::Equal,
                            hdr,
                            RawWord::tuple_header(expected).0 as i64,
                        );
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
                }
                true
            }
            x if x == Opcode::BIsTaggedTuple as u8 => {
                let Some(&desc) = self.module.tagged_tuples.get(insn.imm_u32() as usize) else {
                    bx.ins().jump(self.fault_bad_insn_blk, &[]);
                    return true;
                };
                self.inline_fast_ops += 1;
                let val_op = insn.op_a16();
                let known_ty = self.op_known_type(val_op);
                let pass_pc = (pc + 1) as u32;
                let pass_blk = self.target_block(pass_pc);
                let fail_blk = self.target_block(desc.fail_pc);

                let fail_types = self.known_x;
                let mut pass_types = self.known_x;
                if val_op.kind() == Op16::KIND_X {
                    let idx = (val_op.payload_u16() as usize) & (MAX_X_REGS - 1);
                    if let Some(slot) = pass_types.get_mut(idx) {
                        *slot = KnownRegType::TupleMinArity {
                            min: desc.arity.min(u16::MAX as u32) as u16,
                            exact: u16::try_from(desc.arity).is_ok(),
                        };
                    }
                }
                if known_ty == KnownRegType::EmptyTuple
                    || known_ty.decide_type_test(TypeTestKind::Tuple) == Some(false)
                    || matches!(known_ty, KnownRegType::TupleMinArity { min, exact: true } if u32::from(min) != desc.arity)
                {
                    self.propagate_types_to(desc.fail_pc, &fail_types);
                    self.emit_jump_with_backedge_check(bx, pc, desc.fail_pc);
                    return true;
                }
                self.propagate_types_to(pass_pc, &pass_types);
                self.propagate_types_to(desc.fail_pc, &fail_types);

                let val = self.read_op16(bx, val_op);
                if let Some((min, exact)) = known_ty.nonempty_tuple_min() {
                    let obj_ptr = self.resolve_direct_ptr(bx, val);
                    let e1 = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 8);
                    let ok_t =
                        bx.ins()
                            .icmp_imm(IntCC::Equal, e1, RawWord::atom(desc.tag_atom).0 as i64);
                    let ok = if exact && u32::from(min) == desc.arity {
                        ok_t
                    } else {
                        let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                        let ok_h = bx.ins().icmp_imm(
                            IntCC::Equal,
                            hdr,
                            RawWord::tuple_header(desc.arity as usize).0 as i64,
                        );
                        bx.ins().band(ok_h, ok_t)
                    };
                    bx.ins().brif(ok, pass_blk, &[], fail_blk, &[]);
                    return true;
                }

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
                let known_small = if x == Opcode::SelectValJump as u8 {
                    self.known_x
                        .get(insn.a())
                        .copied()
                        .unwrap_or(KnownRegType::Unknown)
                        .is_small()
                } else {
                    self.op_is_known_small(insn.op_a16())
                };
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
                    if !known_small {
                        let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                        let is_sm = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
                        let range_blk = bx.create_block();
                        bx.ins().brif(is_sm, range_blk, &[], fail_blk, &[]);
                        bx.switch_to_block(range_blk);
                    }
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
                if let Some(JumpTableDesc::SortedWord {
                    keys,
                    targets,
                    fail_pc,
                }) = self.module.jump_tables.get(jt_idx)
                    && keys.len() <= 32
                {
                    self.inline_fast_ops += 1;
                    if keys.len() == 2
                        && targets.len() == 2
                        && targets[0] == targets[1]
                        && (keys[0].0 ^ keys[1].0).is_power_of_two()
                    {
                        let diff = keys[0].0 ^ keys[1].0;
                        let mask = !diff;
                        let expected = keys[0].0 & mask;
                        let masked = bx.ins().band_imm(val, mask as i64);
                        let hit = bx.ins().icmp_imm(IntCC::Equal, masked, expected as i64);
                        let hit_blk = bx.create_block();
                        let miss_blk = bx.create_block();
                        bx.ins().brif(hit, hit_blk, &[], miss_blk, &[]);
                        bx.switch_to_block(hit_blk);
                        self.emit_jump_with_backedge_check(bx, pc, targets[0]);
                        bx.switch_to_block(miss_blk);
                        self.emit_jump_with_backedge_check(bx, pc, *fail_pc);
                        return true;
                    }
                    let mut pairs: Vec<(u64, u32)> = keys
                        .iter()
                        .zip(targets.iter())
                        .map(|(&k, &t)| (k.0, t))
                        .collect();
                    pairs.sort_by_key(|&(k_u64, _)| k_u64);
                    self.emit_binary_search_tree(bx, val, &pairs, pc, *fail_pc);
                    return true;
                }
                let a = bx.ins().iconst(types::I64, jt_idx as i64);
                let r = self.emit_callout(bx, OFF_H_SELECT_JUMP, a, val);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(self.fault_bad_pc_blk, &[]);
                true
            }
            x if x == Opcode::BSelectTupleArity as u8 => {
                let jt_idx = insn.imm_u32() as usize;
                let src_op = insn.op_a16();
                let known_ty = self.op_known_type(src_op);
                let val = self.read_op16(bx, src_op);
                if let Some(JumpTableDesc::TupleArity {
                    arities,
                    targets,
                    fail_pc,
                }) = self.module.jump_tables.get(jt_idx)
                    && arities.len() <= 32
                {
                    self.inline_fast_ops += 1;
                    let fpc = *fail_pc;
                    let pairs: Vec<(u64, u32)> = arities
                        .iter()
                        .zip(targets.iter())
                        .map(|(&a, &t)| (a as u64, t))
                        .collect();

                    if known_ty.nonempty_tuple_min().is_some() {
                        let obj_ptr = self.resolve_direct_ptr(bx, val);
                        let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                        let arity64 = bx.ins().ushr_imm(hdr, 15);
                        self.emit_binary_search_tree(bx, arity64, &pairs, pc, fpc);
                        return true;
                    }

                    let empty_blk = bx.create_block();
                    let check_tup_blk = bx.create_block();
                    let hdr_blk = bx.create_block();
                    let fail_jump_blk = bx.create_block();
                    let search_blk = bx.create_block();
                    bx.append_block_param(search_blk, types::I64); // arity64

                    let is_empty = bx.ins().icmp_imm(IntCC::Equal, val, EMPTY_TUPLE_RAW as i64);
                    bx.ins().brif(is_empty, empty_blk, &[], check_tup_blk, &[]);

                    bx.switch_to_block(empty_blk);
                    let z64 = bx.ins().iconst(types::I64, 0);
                    bx.ins().jump(search_blk, &[BlockArg::Value(z64)]);

                    bx.switch_to_block(check_tup_blk);
                    let tag = bx.ins().band_imm(val, TAG_MASK as i64);
                    let is_tup = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_TUPLE as i64);
                    bx.ins().brif(is_tup, hdr_blk, &[], fail_jump_blk, &[]);

                    bx.switch_to_block(fail_jump_blk);
                    self.emit_jump_with_backedge_check(bx, pc, fpc);

                    bx.switch_to_block(hdr_blk);
                    let obj_ptr = self.resolve_direct_ptr(bx, val);
                    let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                    let arity64 = bx.ins().ushr_imm(hdr, 15);
                    bx.ins().jump(search_blk, &[BlockArg::Value(arity64)]);

                    bx.switch_to_block(search_blk);
                    let ar = bx.block_params(search_blk)[0];
                    self.emit_binary_search_tree(bx, ar, &pairs, pc, fpc);
                    return true;
                }
                let a = bx
                    .ins()
                    .iconst(types::I64, ((jt_idx as u64) | (1u64 << 32)) as i64);
                let r = self.emit_callout(bx, OFF_H_SELECT_JUMP, a, val);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(self.fault_bad_pc_blk, &[]);
                true
            }
            x if x == Opcode::BPutList as u8 => {
                self.inline_fast_ops += 1;
                let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 2);
                let h = self.read_op16(bx, insn.op_b16());
                let t = self.read_op16(bx, insn.op_c16());
                bx.ins().store(MemFlags::trusted(), h, slot_ptr, 0);
                bx.ins().store(MemFlags::trusted(), t, slot_ptr, 8);
                let shifted = bx.ins().ishl_imm(old_top, 5);
                let tagged = bx.ins().bor_imm(shifted, TAG_CONS as i64);
                let dst = insn.reg_a16();
                self.write_reg16(bx, dst, tagged);
                self.set_reg16_type(dst, KnownRegType::Cons);
                false
            }
            x if x == Opcode::BGetList as u8
                || x == Opcode::BGetHd as u8
                || x == Opcode::BGetTl as u8 =>
            {
                self.inline_fast_ops += 1;
                let src_op = if x == Opcode::BGetList as u8 {
                    insn.op_a16()
                } else {
                    insn.op_b16()
                };
                let known_cons = self.op_known_type(src_op) == KnownRegType::Cons;
                let src = self.read_op16(bx, src_op);
                if known_cons {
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
                    return false;
                }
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

                let saved_x = self.known_x;
                let saved_y = self.known_y;
                bx.switch_to_block(err_blk);
                let packed = bx
                    .ins()
                    .iconst(types::I64, ((pc as i64) << 32) | (x as i64));
                let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_RAISE_CLAUSE, packed, raw_i);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                self.known_x = saved_x;
                self.known_y = saved_y;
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
                let dst = insn.reg_a16();
                self.write_reg16(bx, dst, tagged);
                self.set_reg16_type(
                    dst,
                    KnownRegType::TupleMinArity {
                        min: 2,
                        exact: true,
                    },
                );
                false
            }
            x if x == Opcode::BPutTuple as u8 => {
                if let Some(desc) = self.module.tuple_builds.get(insn.imm_u32() as usize)
                    && desc.elems.len() <= 6
                {
                    self.inline_fast_ops += 1;
                    let arity = desc.elems.len();
                    let dst = insn.reg_a16();
                    if arity == 0 {
                        let empty = bx.ins().iconst(types::I64, EMPTY_TUPLE_RAW as i64);
                        self.write_reg16(bx, dst, empty);
                        self.set_reg16_type(dst, KnownRegType::EmptyTuple);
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
                        self.write_reg16(bx, dst, tagged);
                        self.set_reg16_type(
                            dst,
                            KnownRegType::TupleMinArity {
                                min: arity as u16,
                                exact: true,
                            },
                        );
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
                let idx0 = (i32::from(insn.flags_u8()) << 16) | i32::from(insn.c16());
                let byte_off = (1 + idx0) * 8;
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
                let op_b = insn.op_b16();
                let op_c = insn.op_c16();
                if let Some(raw_delta) = self
                    .active_tier2
                    .as_ref()
                    .and_then(|t2| t2.plan.range_bounded_pcs.get(&pc).copied())
                {
                    let lhs = self.read_op16(bx, op_b);
                    let res = bx.ins().iadd_imm(lhs, raw_delta);
                    self.write_reg16(bx, dst, res);
                    self.set_reg16_type(dst, KnownRegType::SmallI61);
                    return false;
                }
                if (x == Opcode::BAdd as u8 || x == Opcode::BSub as u8 || x == Opcode::BMul as u8)
                    && !dst.is_y()
                    && dst.index() < 6
                    && let Some(fmask) = self
                        .active_tier2
                        .as_ref()
                        .map(|t2| t2.plan.float_mask | t2.plan.temp_float_mask)
                    && (fmask & (1u8 << dst.index())) != 0
                {
                    let read_unboxed_f64 =
                        |st: &Self, bx: &mut FunctionBuilder<'_>, o: Op16| -> Option<Value> {
                            match o.kind() {
                                Op16::KIND_X => {
                                    let xi = (o.payload_u16() as usize) & (MAX_X_REGS - 1);
                                    (xi < 6 && (fmask & (1u8 << xi)) != 0)
                                        .then(|| bx.use_var(st.var_loop_f64[xi]))
                                }
                                Op16::KIND_LIT14 => {
                                    let rw =
                                        *st.module.root_literals.get(o.payload_u16() as usize)?;
                                    if rw.ptr_space() == SPACE_LITERAL && rw.tag() == TAG_BOXED {
                                        let idx = rw.ptr_index();
                                        let hdr = st.lit_words.get(idx)?.0;
                                        if (hdr & HDR_SUBTAG_MASK) == HDR_FLOAT {
                                            let bits = st.lit_words.get(idx + 1)?.0;
                                            return Some(bx.ins().f64const(f64::from_bits(bits)));
                                        }
                                    }
                                    None
                                }
                                _ => None,
                            }
                        };
                    if let (Some(lhs_f), Some(rhs_f)) = (
                        read_unboxed_f64(self, bx, op_b),
                        read_unboxed_f64(self, bx, op_c),
                    ) {
                        let res = if x == Opcode::BAdd as u8 {
                            bx.ins().fadd(lhs_f, rhs_f)
                        } else if x == Opcode::BSub as u8 {
                            bx.ins().fsub(lhs_f, rhs_f)
                        } else {
                            bx.ins().fmul(lhs_f, rhs_f)
                        };
                        let bits = bx.ins().bitcast(types::I64, MemFlags::new(), res);
                        let exp_mask = 0x7FF0_0000_0000_0000u64 as i64;
                        let exp = bx.ins().band_imm(bits, exp_mask);
                        let non_finite = bx.ins().icmp_imm(IntCC::Equal, exp, exp_mask);
                        let ok_f_blk = bx.create_block();
                        let err_f_blk = bx.create_block();
                        bx.ins().brif(non_finite, err_f_blk, &[], ok_f_blk, &[]);

                        let saved_x = self.known_x;
                        let saved_y = self.known_y;
                        let saved_slack = self.block_verified_slack;
                        let temp_fmask = self
                            .active_tier2
                            .as_ref()
                            .map_or(0, |t2| t2.plan.temp_float_mask);
                        bx.switch_to_block(err_f_blk);
                        // Materialize any `temp_float_mask` source operand (`X[arity..6]`) onto `Young`
                        // before calling `OFF_H_BODY_BINOP` so `rt_body_binop` sees the exact `HDR_FLOAT`
                        // operand and raises `error:badarith` cleanly instead of reading stale `X[tmp]`!
                        let mut mat_tmp_mask: u8 = 0;
                        for src_op in [op_b, op_c] {
                            if src_op.kind() == Op16::KIND_X {
                                let xi = (src_op.payload_u16() as usize) & (MAX_X_REGS - 1);
                                if xi < 6
                                    && (temp_fmask & (1u8 << xi)) != 0
                                    && (mat_tmp_mask & (1u8 << xi)) == 0
                                {
                                    mat_tmp_mask |= 1u8 << xi;
                                    let fv = bx.use_var(self.var_loop_f64[xi]);
                                    let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 2);
                                    let hdr = bx
                                        .ins()
                                        .iconst(types::I64, RawWord::float_header().0 as i64);
                                    bx.ins().store(MemFlags::trusted(), hdr, slot_ptr, 0);
                                    bx.ins().store(MemFlags::trusted(), fv, slot_ptr, 8);
                                    let shifted = bx.ins().ishl_imm(old_top, 5);
                                    let tagged = bx.ins().bor_imm(shifted, TAG_BOXED as i64);
                                    self.write_x(bx, xi, tagged);
                                }
                            }
                        }
                        let packed = bx
                            .ins()
                            .iconst(types::I64, ((pc as i64) << 32) | (x as i64));
                        let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                        let r = self.emit_callout(bx, OFF_H_BODY_BINOP, packed, raw_i);
                        self.emit_check_sentinel(bx, r, None);
                        bx.ins().jump(self.fault_bad_pc_blk, &[]);

                        bx.switch_to_block(ok_f_blk);
                        self.known_x = saved_x;
                        self.known_y = saved_y;
                        self.block_verified_slack = saved_slack;
                        let didx = dst.index();
                        bx.def_var(self.var_loop_f64[didx], res);
                        if let Some(t2) = &mut self.active_tier2 {
                            t2.materialized_mask &= !(1u8 << didx);
                        }
                        self.set_x_type(didx, KnownRegType::FiniteFloat);
                        return false;
                    }
                }
                let both_int =
                    self.op_known_type(op_b).is_integer() && self.op_known_type(op_c).is_integer();
                let lhs = self.read_op16(bx, op_b);
                let rhs = self.read_op16(bx, op_c);
                let is_bitwise =
                    x == Opcode::BBand as u8 || x == Opcode::BBor as u8 || x == Opcode::BBxor as u8;
                let tag_check = self.emit_check_both_small(bx, op_b, lhs, op_c, rhs);

                if is_bitwise && tag_check.is_none() {
                    let res = if x == Opcode::BBand as u8 {
                        bx.ins().band(lhs, rhs)
                    } else if x == Opcode::BBor as u8 {
                        bx.ins().bor(lhs, rhs)
                    } else {
                        bx.ins().bxor(lhs, rhs)
                    };
                    self.write_reg16(bx, dst, res);
                    self.set_reg16_type(dst, KnownRegType::SmallI61);
                    return false;
                }

                let fast_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let cont_blk = bx.create_block();
                if let Some(both_small) = tag_check {
                    bx.ins().brif(both_small, fast_blk, &[], slow_blk, &[]);
                } else {
                    bx.ins().jump(fast_blk, &[]);
                }

                bx.switch_to_block(fast_blk);
                if is_bitwise {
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
                let out_ty = if is_bitwise || both_int {
                    KnownRegType::Integer
                } else {
                    KnownRegType::Number
                };
                self.set_reg16_type(dst, out_ty);
                false
            }
            x if x == Opcode::BDiv as u8 || x == Opcode::BRem as u8 => {
                self.inline_fast_ops += 1;
                let dst = insn.reg_a16();
                let op_b = insn.op_b16();
                let op_c = insn.op_c16();
                let lhs = self.read_op16(bx, op_b);
                let rhs = self.read_op16(bx, op_c);

                let check_nz_blk = bx.create_block();
                let div_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let cont_blk = bx.create_block();

                let tag_check = self.emit_check_both_small(bx, op_b, lhs, op_c, rhs);
                let rem_both_small = x == Opcode::BRem as u8 && tag_check.is_none();
                if let Some(both_small) = tag_check {
                    bx.ins().brif(both_small, check_nz_blk, &[], slow_blk, &[]);
                } else {
                    bx.ins().jump(check_nz_blk, &[]);
                }

                // Explicit software divisor-zero (`badarith`) and `SMALL_MIN / -1` (`BigInt`
                // promotion) guards precede `sdiv`/`srem` on every ISA (ARM64 `sdiv` silently
                // returns `0` on `/ 0` instead of trapping if unguarded!).
                bx.switch_to_block(check_nz_blk);
                let lhs_u = bx.ins().sshr_imm(lhs, 3);
                let rhs_u = bx.ins().sshr_imm(rhs, 3);
                let nz = bx.ins().icmp_imm(IntCC::NotEqual, rhs_u, 0);
                if x == Opcode::BDiv as u8 {
                    let is_min = bx.ins().icmp_imm(IntCC::Equal, lhs, i64::MIN);
                    let is_m1 = bx.ins().icmp_imm(IntCC::Equal, rhs_u, -1i64);
                    let ovf = bx.ins().band(is_min, is_m1);
                    let not_ovf = bx.ins().icmp_imm(IntCC::Equal, ovf, 0);
                    let ok_div = bx.ins().band(nz, not_ovf);
                    bx.ins().brif(ok_div, div_blk, &[], slow_blk, &[]);
                } else {
                    bx.ins().brif(nz, div_blk, &[], slow_blk, &[]);
                }

                bx.switch_to_block(div_blk);
                let res_u = if x == Opcode::BDiv as u8 {
                    bx.ins().sdiv(lhs_u, rhs_u)
                } else {
                    bx.ins().srem(lhs_u, rhs_u)
                };
                let res = bx.ins().ishl_imm(res_u, 3);
                self.write_reg16(bx, dst, res);
                bx.ins().jump(cont_blk, &[]);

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
                self.set_reg16_type(
                    dst,
                    if rem_both_small {
                        KnownRegType::SmallI61
                    } else {
                        KnownRegType::Integer
                    },
                );
                false
            }
            x if x == Opcode::BBsl as u8 || x == Opcode::BBsr as u8 => {
                self.inline_fast_ops += 1;
                let dst = insn.reg_a16();
                let op_b = insn.op_b16();
                let op_c = insn.op_c16();
                let bsr_stays_small = x == Opcode::BBsr as u8
                    && self.op_is_known_small(op_b)
                    && self.op_const_small(op_c).is_some_and(|s| s >= 0);
                let lhs = self.read_op16(bx, op_b);
                let rhs = self.read_op16(bx, op_c);

                let check_sh_blk = bx.create_block();
                let shift_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let cont_blk = bx.create_block();

                if let Some(both_small) = self.emit_check_both_small(bx, op_b, lhs, op_c, rhs) {
                    bx.ins().brif(both_small, check_sh_blk, &[], slow_blk, &[]);
                } else {
                    bx.ins().jump(check_sh_blk, &[]);
                }

                bx.switch_to_block(check_sh_blk);
                let sh = bx.ins().sshr_imm(rhs, 3);
                let sh_ok = bx.ins().icmp_imm(IntCC::UnsignedLessThan, sh, 58);
                bx.ins().brif(sh_ok, shift_blk, &[], slow_blk, &[]);

                bx.switch_to_block(shift_blk);
                if x == Opcode::BBsr as u8 {
                    let lhs_u = bx.ins().sshr_imm(lhs, 3);
                    let shifted_u = bx.ins().sshr(lhs_u, sh);
                    let res = bx.ins().ishl_imm(shifted_u, 3);
                    self.write_reg16(bx, dst, res);
                    bx.ins().jump(cont_blk, &[]);
                } else {
                    let shifted = bx.ins().ishl(lhs, sh);
                    let back = bx.ins().sshr(shifted, sh);
                    let fits = bx.ins().icmp(IntCC::Equal, back, lhs);
                    let ok_blk = bx.create_block();
                    bx.ins().brif(fits, ok_blk, &[], slow_blk, &[]);
                    bx.switch_to_block(ok_blk);
                    self.write_reg16(bx, dst, shifted);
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
                self.set_reg16_type(
                    dst,
                    if bsr_stays_small {
                        KnownRegType::SmallI61
                    } else {
                        KnownRegType::Integer
                    },
                );
                false
            }
            x if x == Opcode::BNeg as u8 || x == Opcode::BBnot as u8 => {
                self.inline_fast_ops += 1;
                let dst = insn.reg_a16();
                let op_b = insn.op_b16();
                let b_int = self.op_known_type(op_b).is_integer();
                let arg = self.read_op16(bx, op_b);
                if x == Opcode::BBnot as u8 && self.op_is_known_small(op_b) {
                    let mask = bx.ins().iconst(types::I64, !7i64);
                    let res = bx.ins().bxor(arg, mask);
                    self.write_reg16(bx, dst, res);
                    self.set_reg16_type(dst, KnownRegType::SmallI61);
                    return false;
                }
                let fast_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let cont_blk = bx.create_block();
                if self.op_is_known_small(op_b) {
                    bx.ins().jump(fast_blk, &[]);
                } else {
                    let tag = bx.ins().band_imm(arg, TAG_MASK as i64);
                    let is_sm = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
                    bx.ins().brif(is_sm, fast_blk, &[], slow_blk, &[]);
                }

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
                self.set_reg16_type(
                    dst,
                    if x == Opcode::BBnot as u8 || b_int {
                        KnownRegType::Integer
                    } else {
                        KnownRegType::Number
                    },
                );
                false
            }
            x if x == Opcode::BBifCall as u8 => {
                let site_idx = insn.imm_u32();
                let Some(&site) = self.module.bif_sites.get(site_idx as usize) else {
                    bx.ins().jump(self.fault_bad_insn_blk, &[]);
                    return true;
                };
                let guard_fail = (site.fail_pc != NO_FAIL_PC).then_some(site.fail_pc);
                if let Some(fpc) = guard_fail {
                    let mut fail_types = self.known_x;
                    if site.live > 0 {
                        let live = (site.live as usize).min(TRACKED_X_REGS);
                        fail_types[live..].fill(KnownRegType::Unknown);
                    }
                    self.propagate_types_to(fpc, &fail_types);
                }
                if let Some((arg_op, dst_fr)) = detect_fused_erlang_float_bif(
                    self.module,
                    &self.has_branch_target,
                    self.range_start,
                    self.range_end,
                    pc,
                    self.float_atom_id,
                ) {
                    self.inline_fast_ops += 2;
                    self.skip_next_pc = true;
                    self.emit_fconv_into_freg(bx, pc, insn, arg_op, dst_fr);
                    return false;
                }
                let inline_kind = self
                    .module
                    .bif_inline_kinds
                    .get(site_idx as usize)
                    .copied()
                    .unwrap_or(InlineBifKind::None);
                if inline_kind != InlineBifKind::None {
                    self.inline_fast_ops += 1;
                    let emit_slow = |this: &mut Self, bx: &mut FunctionBuilder<'_>, cont: Block| {
                        let a = bx.ins().iconst(types::I64, site_idx as i64);
                        let b = bx.ins().iconst(types::I64, pc as i64);
                        let r = this.emit_callout(bx, OFF_H_CALL_BIF, a, b);
                        this.emit_check_sentinel(bx, r, guard_fail);
                        this.write_reg16(bx, site.dst, r);
                        bx.ins().jump(cont, &[]);
                    };
                    match inline_kind {
                        InlineBifKind::Self0 => {
                            if !self.sandbox_surface.allows_self() {
                                let cont_blk = bx.create_block();
                                emit_slow(self, bx, cont_blk);
                                bx.switch_to_block(cont_blk);
                                return false;
                            }
                            let pid = bx.ins().load(
                                types::I64,
                                MemFlags::trusted(),
                                self.val_actor,
                                OFF_ACTOR_PID,
                            );
                            self.write_reg16(bx, site.dst, pid);
                            self.set_reg16_type(site.dst, KnownRegType::Pid);
                            return false;
                        }
                        InlineBifKind::Node0 => {
                            if !self.sandbox_surface.allows_node() {
                                let cont_blk = bx.create_block();
                                emit_slow(self, bx, cont_blk);
                                bx.switch_to_block(cont_blk);
                                return false;
                            }
                            let node = bx.ins().load(
                                types::I64,
                                MemFlags::trusted(),
                                self.val_ctx,
                                OFF_CTX_LOCAL_NODE_ATOM,
                            );
                            let ok = bx
                                .ins()
                                .icmp_imm(IntCC::NotEqual, node, NON_VALUE_RAW as i64);
                            let fast_blk = bx.create_block();
                            let slow_blk = bx.create_block();
                            let cont_blk = bx.create_block();
                            bx.ins().brif(ok, fast_blk, &[], slow_blk, &[]);
                            bx.switch_to_block(fast_blk);
                            self.write_reg16(bx, site.dst, node);
                            bx.ins().jump(cont_blk, &[]);
                            bx.switch_to_block(slow_blk);
                            emit_slow(self, bx, cont_blk);
                            bx.switch_to_block(cont_blk);
                            self.set_reg16_type(site.dst, KnownRegType::Atom);
                            return false;
                        }
                        InlineBifKind::Hd1 | InlineBifKind::Tl1 => {
                            let arg_op = site.args[0];
                            let known_cons = self.op_known_type(arg_op) == KnownRegType::Cons;
                            let arg = self.read_op16(bx, arg_op);
                            let off = if inline_kind == InlineBifKind::Hd1 {
                                0
                            } else {
                                8
                            };
                            if known_cons {
                                let ptr = self.resolve_direct_ptr(bx, arg);
                                let val = bx.ins().load(types::I64, MemFlags::trusted(), ptr, off);
                                self.write_reg16(bx, site.dst, val);
                                return false;
                            }
                            let tag = bx.ins().band_imm(arg, TAG_MASK as i64);
                            let is_cons = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_CONS as i64);
                            let ok_blk = bx.create_block();
                            let fail_blk = bx.create_block();
                            let cont_blk = bx.create_block();
                            bx.ins().brif(is_cons, ok_blk, &[], fail_blk, &[]);
                            bx.switch_to_block(ok_blk);
                            let ptr = self.resolve_direct_ptr(bx, arg);
                            let val = bx.ins().load(types::I64, MemFlags::trusted(), ptr, off);
                            self.write_reg16(bx, site.dst, val);
                            bx.ins().jump(cont_blk, &[]);
                            bx.switch_to_block(fail_blk);
                            if let Some(fpc) = guard_fail {
                                self.emit_jump_with_backedge_check(bx, pc, fpc);
                            } else {
                                emit_slow(self, bx, cont_blk);
                            }
                            bx.switch_to_block(cont_blk);
                            return false;
                        }
                        InlineBifKind::TupleSize1 => {
                            let arg_op = site.args[0];
                            let known_ty = self.op_known_type(arg_op);
                            if known_ty == KnownRegType::EmptyTuple {
                                let z = bx.ins().iconst(types::I64, 0);
                                self.write_reg16(bx, site.dst, z);
                                self.set_reg16_type(site.dst, KnownRegType::SmallI61);
                                return false;
                            }
                            if let Some((min, exact)) = known_ty.nonempty_tuple_min() {
                                if exact {
                                    let sm = bx.ins().iconst(
                                        types::I64,
                                        RawWord::small(i64::from(min)).0 as i64,
                                    );
                                    self.write_reg16(bx, site.dst, sm);
                                    self.set_reg16_type(site.dst, KnownRegType::SmallI61);
                                    return false;
                                }
                                let arg = self.read_op16(bx, arg_op);
                                let ptr = self.resolve_direct_ptr(bx, arg);
                                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                                let arity = bx.ins().ushr_imm(hdr, 15);
                                let sm = bx.ins().ishl_imm(arity, 3);
                                self.write_reg16(bx, site.dst, sm);
                                self.set_reg16_type(site.dst, KnownRegType::SmallI61);
                                return false;
                            }
                            if matches!(known_ty, KnownRegType::TupleMinArity { .. }) {
                                // `@safe_to_elide`: proven tuple (`EmptyTuple` or `TAG_TUPLE`) — skip tag/fail/callout!
                                let arg = self.read_op16(bx, arg_op);
                                let is_empty =
                                    bx.ins().icmp_imm(IntCC::Equal, arg, EMPTY_TUPLE_RAW as i64);
                                let empty_blk = bx.create_block();
                                let tup_blk = bx.create_block();
                                let cont_blk = bx.create_block();
                                bx.ins().brif(is_empty, empty_blk, &[], tup_blk, &[]);
                                bx.switch_to_block(empty_blk);
                                let z = bx.ins().iconst(types::I64, 0);
                                self.write_reg16(bx, site.dst, z);
                                bx.ins().jump(cont_blk, &[]);
                                bx.switch_to_block(tup_blk);
                                let ptr = self.resolve_direct_ptr(bx, arg);
                                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                                let arity = bx.ins().ushr_imm(hdr, 15);
                                let sm = bx.ins().ishl_imm(arity, 3);
                                self.write_reg16(bx, site.dst, sm);
                                bx.ins().jump(cont_blk, &[]);
                                bx.switch_to_block(cont_blk);
                                self.set_reg16_type(site.dst, KnownRegType::SmallI61);
                                return false;
                            }
                            let arg = self.read_op16(bx, arg_op);
                            let is_empty =
                                bx.ins().icmp_imm(IntCC::Equal, arg, EMPTY_TUPLE_RAW as i64);
                            let empty_blk = bx.create_block();
                            let check_tup_blk = bx.create_block();
                            let tup_blk = bx.create_block();
                            let fail_blk = bx.create_block();
                            let cont_blk = bx.create_block();
                            bx.ins().brif(is_empty, empty_blk, &[], check_tup_blk, &[]);
                            bx.switch_to_block(empty_blk);
                            let z = bx.ins().iconst(types::I64, 0);
                            self.write_reg16(bx, site.dst, z);
                            bx.ins().jump(cont_blk, &[]);
                            bx.switch_to_block(check_tup_blk);
                            let tag = bx.ins().band_imm(arg, TAG_MASK as i64);
                            let is_tup = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_TUPLE as i64);
                            bx.ins().brif(is_tup, tup_blk, &[], fail_blk, &[]);
                            bx.switch_to_block(tup_blk);
                            let ptr = self.resolve_direct_ptr(bx, arg);
                            let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                            let arity = bx.ins().ushr_imm(hdr, 15);
                            let sm = bx.ins().ishl_imm(arity, 3);
                            self.write_reg16(bx, site.dst, sm);
                            bx.ins().jump(cont_blk, &[]);
                            bx.switch_to_block(fail_blk);
                            if let Some(fpc) = guard_fail {
                                self.emit_jump_with_backedge_check(bx, pc, fpc);
                            } else {
                                emit_slow(self, bx, cont_blk);
                            }
                            bx.switch_to_block(cont_blk);
                            self.set_reg16_type(site.dst, KnownRegType::SmallI61);
                            return false;
                        }
                        InlineBifKind::MapSize1 => {
                            let arg_op = site.args[0];
                            let known_ty = self.op_known_type(arg_op);
                            if arg_op.kind() == Op16::KIND_X {
                                let xidx = (arg_op.payload_u16() as usize) & (MAX_X_REGS - 1);
                                if xidx < TRACKED_X_REGS
                                    && let Some(hm) = self.hoisted_flat_maps[xidx]
                                {
                                    let is_sh =
                                        bx.ins().icmp_imm(IntCC::NotEqual, hm.shape_obj_ptr, 0);
                                    let sh_blk = bx.create_block();
                                    let gen_blk = bx.create_block();
                                    let done_blk = bx.create_block();
                                    bx.ins().brif(is_sh, sh_blk, &[], gen_blk, &[]);
                                    bx.switch_to_block(sh_blk);
                                    let len = self.lit_shapes[hm.shape_idx].keys.len() as i64;
                                    let sm_c =
                                        bx.ins().iconst(types::I64, RawWord::small(len).0 as i64);
                                    self.write_reg16(bx, site.dst, sm_c);
                                    bx.ins().jump(done_blk, &[]);
                                    bx.switch_to_block(gen_blk);
                                    let arg = self.read_op16(bx, arg_op);
                                    let ptr = self.resolve_direct_ptr(bx, arg);
                                    let hdr =
                                        bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                                    let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                                    let is_flat =
                                        bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                                    let f_blk = bx.create_block();
                                    let h_blk = bx.create_block();
                                    bx.ins().brif(is_flat, f_blk, &[], h_blk, &[]);
                                    bx.switch_to_block(f_blk);
                                    let sz = bx.ins().ushr_imm(hdr, 15);
                                    let sm = bx.ins().ishl_imm(sz, 3);
                                    self.write_reg16(bx, site.dst, sm);
                                    bx.ins().jump(done_blk, &[]);
                                    bx.switch_to_block(h_blk);
                                    let hamt_sm =
                                        bx.ins().load(types::I64, MemFlags::trusted(), ptr, 8);
                                    self.write_reg16(bx, site.dst, hamt_sm);
                                    bx.ins().jump(done_blk, &[]);
                                    bx.switch_to_block(done_blk);
                                    if site.dst.is_y() || site.dst.index() != xidx {
                                        self.hoisted_flat_maps[xidx] = Some(hm);
                                    }
                                    self.set_reg16_small(site.dst, true);
                                    return false;
                                }
                            }
                            if known_ty == KnownRegType::FlatMap {
                                // `@safe_to_elide`: proven `FlatMap` — 3 instructions, 0 branches!
                                let arg = self.read_op16(bx, arg_op);
                                let ptr = self.resolve_direct_ptr(bx, arg);
                                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                                let sz = bx.ins().ushr_imm(hdr, 15);
                                let sm = bx.ins().ishl_imm(sz, 3);
                                self.write_reg16(bx, site.dst, sm);
                                self.set_reg16_small(site.dst, true);
                                return false;
                            }
                            if known_ty == KnownRegType::Map {
                                // `@safe_to_elide`: proven `Map` (`FlatMap` or `HAMT` head) — skip tag/fail/callout!
                                let arg = self.read_op16(bx, arg_op);
                                let ptr = self.resolve_direct_ptr(bx, arg);
                                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                                let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                                let is_flat =
                                    bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                                let flat_blk = bx.create_block();
                                let hamt_blk = bx.create_block();
                                let cont_blk = bx.create_block();
                                bx.ins().brif(is_flat, flat_blk, &[], hamt_blk, &[]);
                                bx.switch_to_block(flat_blk);
                                let sz = bx.ins().ushr_imm(hdr, 15);
                                let sm = bx.ins().ishl_imm(sz, 3);
                                self.write_reg16(bx, site.dst, sm);
                                bx.ins().jump(cont_blk, &[]);
                                bx.switch_to_block(hamt_blk);
                                let hamt_sm =
                                    bx.ins().load(types::I64, MemFlags::trusted(), ptr, 8);
                                self.write_reg16(bx, site.dst, hamt_sm);
                                bx.ins().jump(cont_blk, &[]);
                                bx.switch_to_block(cont_blk);
                                self.set_reg16_small(site.dst, true);
                                return false;
                            }
                            let arg = self.read_op16(bx, arg_op);
                            let tag = bx.ins().band_imm(arg, TAG_MASK as i64);
                            let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                            let hdr_blk = bx.create_block();
                            let flat_blk = bx.create_block();
                            let hamt_chk_blk = bx.create_block();
                            let hamt_blk = bx.create_block();
                            let fail_blk = bx.create_block();
                            let slow_blk = bx.create_block();
                            let cont_blk = bx.create_block();
                            bx.ins().brif(is_box, hdr_blk, &[], fail_blk, &[]);
                            bx.switch_to_block(hdr_blk);
                            let low5 = bx.ins().band_imm(arg, 0x1F);
                            let not_det = bx.ins().icmp_imm(
                                IntCC::NotEqual,
                                low5,
                                ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
                            );
                            let load_hdr_blk = bx.create_block();
                            bx.ins().brif(not_det, load_hdr_blk, &[], slow_blk, &[]);
                            bx.switch_to_block(load_hdr_blk);
                            let ptr = self.resolve_direct_ptr(bx, arg);
                            let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                            let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                            let is_flat = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                            bx.ins().brif(is_flat, flat_blk, &[], hamt_chk_blk, &[]);
                            bx.switch_to_block(flat_blk);
                            let sz = bx.ins().ushr_imm(hdr, 15);
                            let sm = bx.ins().ishl_imm(sz, 3);
                            self.write_reg16(bx, site.dst, sm);
                            bx.ins().jump(cont_blk, &[]);
                            bx.switch_to_block(hamt_chk_blk);
                            let is_hamt =
                                bx.ins().icmp_imm(IntCC::Equal, sub, HDR_HAMT_NODE as i64);
                            let is_head_bit = bx.ins().band_imm(hdr, HAMT_HEAD_BIT as i64);
                            let is_head = bx.ins().icmp_imm(IntCC::NotEqual, is_head_bit, 0);
                            let ok_hamt = bx.ins().band(is_hamt, is_head);
                            bx.ins().brif(ok_hamt, hamt_blk, &[], fail_blk, &[]);
                            bx.switch_to_block(hamt_blk);
                            let hamt_sm = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 8);
                            self.write_reg16(bx, site.dst, hamt_sm);
                            bx.ins().jump(cont_blk, &[]);
                            bx.switch_to_block(fail_blk);
                            if let Some(fpc) = guard_fail {
                                self.emit_jump_with_backedge_check(bx, pc, fpc);
                            } else {
                                bx.ins().jump(slow_blk, &[]);
                            }
                            bx.switch_to_block(slow_blk);
                            emit_slow(self, bx, cont_blk);
                            bx.switch_to_block(cont_blk);
                            self.set_reg16_small(site.dst, true);
                            return false;
                        }
                        InlineBifKind::ByteSize1 | InlineBifKind::BitSize1 => {
                            let is_bits = inline_kind == InlineBifKind::BitSize1;
                            let arg_op = site.args[0];
                            let known_ty = self.op_known_type(arg_op);
                            let arg = self.read_op16(bx, arg_op);
                            if matches!(known_ty, KnownRegType::Binary | KnownRegType::Bitstring) {
                                // `@safe_to_elide`: proven bitstring/binary — elide `TAG_BOXED`,
                                // `SPACE_DETACHED`, `fail_blk`, and `emit_slow` callout!
                                let is_known_bin = known_ty == KnownRegType::Binary;
                                let ptr = self.resolve_direct_ptr(bx, arg);
                                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                                let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                                let is_hb =
                                    bx.ins().icmp_imm(IntCC::Equal, sub, HDR_HEAP_BIN as i64);
                                let is_rb =
                                    bx.ins().icmp_imm(IntCC::Equal, sub, HDR_REFC_BIN as i64);
                                let is_root = bx.ins().bor(is_hb, is_rb);
                                let root_blk = bx.create_block();
                                let sub_chk_blk = bx.create_block();
                                let sub_blk = bx.create_block();
                                let mc_blk = bx.create_block();
                                let cont_blk = bx.create_block();
                                bx.ins().brif(is_root, root_blk, &[], sub_chk_blk, &[]);
                                bx.switch_to_block(root_blk);
                                let byte_len = bx.ins().ushr_imm(hdr, 15);
                                let root_sm = if is_bits {
                                    bx.ins().ishl_imm(byte_len, 6)
                                } else {
                                    bx.ins().ishl_imm(byte_len, 3)
                                };
                                self.write_reg16(bx, site.dst, root_sm);
                                bx.ins().jump(cont_blk, &[]);
                                bx.switch_to_block(sub_chk_blk);
                                let is_sub =
                                    bx.ins().icmp_imm(IntCC::Equal, sub, HDR_SUB_BIN as i64);
                                bx.ins().brif(is_sub, sub_blk, &[], mc_blk, &[]);
                                bx.switch_to_block(sub_blk);
                                let s_bytes =
                                    bx.ins().load(types::I64, MemFlags::trusted(), ptr, 24);
                                let sub_sm = if is_known_bin {
                                    if is_bits {
                                        bx.ins().ishl_imm(s_bytes, 6)
                                    } else {
                                        bx.ins().ishl_imm(s_bytes, 3)
                                    }
                                } else {
                                    let s_flags = bx.ins().ushr_imm(hdr, 7);
                                    let s_rem = bx.ins().band_imm(s_flags, 7);
                                    if is_bits {
                                        let b8 = bx.ins().ishl_imm(s_bytes, 3);
                                        let total = bx.ins().iadd(b8, s_rem);
                                        bx.ins().ishl_imm(total, 3)
                                    } else {
                                        let has_rem = bx.ins().icmp_imm(IntCC::NotEqual, s_rem, 0);
                                        let add1 = bx.ins().uextend(types::I64, has_rem);
                                        let total = bx.ins().iadd(s_bytes, add1);
                                        bx.ins().ishl_imm(total, 3)
                                    }
                                };
                                self.write_reg16(bx, site.dst, sub_sm);
                                bx.ins().jump(cont_blk, &[]);
                                bx.switch_to_block(mc_blk);
                                let bit_off =
                                    bx.ins().load(types::I64, MemFlags::trusted(), ptr, 16);
                                let bit_lim =
                                    bx.ins().load(types::I64, MemFlags::trusted(), ptr, 24);
                                let rem = bx.ins().isub(bit_lim, bit_off);
                                let mc_sm = if is_bits {
                                    bx.ins().ishl_imm(rem, 3)
                                } else if is_known_bin {
                                    let b = bx.ins().ushr_imm(rem, 3);
                                    bx.ins().ishl_imm(b, 3)
                                } else {
                                    let plus7 = bx.ins().iadd_imm(rem, 7);
                                    let b = bx.ins().ushr_imm(plus7, 3);
                                    bx.ins().ishl_imm(b, 3)
                                };
                                self.write_reg16(bx, site.dst, mc_sm);
                                bx.ins().jump(cont_blk, &[]);
                                bx.switch_to_block(cont_blk);
                                self.set_reg16_small(site.dst, true);
                                return false;
                            }
                            let tag = bx.ins().band_imm(arg, TAG_MASK as i64);
                            let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                            let det_chk_blk = bx.create_block();
                            let hdr_blk = bx.create_block();
                            let root_blk = bx.create_block();
                            let sub_chk_blk = bx.create_block();
                            let sub_blk = bx.create_block();
                            let mc_chk_blk = bx.create_block();
                            let mc_blk = bx.create_block();
                            let fail_blk = bx.create_block();
                            let slow_blk = bx.create_block();
                            let cont_blk = bx.create_block();
                            bx.ins().brif(is_box, det_chk_blk, &[], fail_blk, &[]);
                            bx.switch_to_block(det_chk_blk);
                            let low5 = bx.ins().band_imm(arg, 0x1F);
                            let not_det = bx.ins().icmp_imm(
                                IntCC::NotEqual,
                                low5,
                                ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
                            );
                            bx.ins().brif(not_det, hdr_blk, &[], slow_blk, &[]);
                            bx.switch_to_block(hdr_blk);
                            let ptr = self.resolve_direct_ptr(bx, arg);
                            let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                            let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                            let is_hb = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_HEAP_BIN as i64);
                            let is_rb = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_REFC_BIN as i64);
                            let is_root = bx.ins().bor(is_hb, is_rb);
                            bx.ins().brif(is_root, root_blk, &[], sub_chk_blk, &[]);
                            bx.switch_to_block(root_blk);
                            let byte_len = bx.ins().ushr_imm(hdr, 15);
                            let root_sm = if is_bits {
                                bx.ins().ishl_imm(byte_len, 6)
                            } else {
                                bx.ins().ishl_imm(byte_len, 3)
                            };
                            self.write_reg16(bx, site.dst, root_sm);
                            bx.ins().jump(cont_blk, &[]);
                            bx.switch_to_block(sub_chk_blk);
                            let is_sub = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_SUB_BIN as i64);
                            bx.ins().brif(is_sub, sub_blk, &[], mc_chk_blk, &[]);
                            bx.switch_to_block(sub_blk);
                            let s_bytes = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 24);
                            let s_flags = bx.ins().ushr_imm(hdr, 7);
                            let s_rem = bx.ins().band_imm(s_flags, 7);
                            let sub_sm = if is_bits {
                                let b8 = bx.ins().ishl_imm(s_bytes, 3);
                                let total = bx.ins().iadd(b8, s_rem);
                                bx.ins().ishl_imm(total, 3)
                            } else {
                                let has_rem = bx.ins().icmp_imm(IntCC::NotEqual, s_rem, 0);
                                let add1 = bx.ins().uextend(types::I64, has_rem);
                                let total = bx.ins().iadd(s_bytes, add1);
                                bx.ins().ishl_imm(total, 3)
                            };
                            self.write_reg16(bx, site.dst, sub_sm);
                            bx.ins().jump(cont_blk, &[]);
                            bx.switch_to_block(mc_chk_blk);
                            let is_mc = bx.ins().icmp_imm(IntCC::Equal, hdr, HDR_MATCH_CTX as i64);
                            bx.ins().brif(is_mc, mc_blk, &[], fail_blk, &[]);
                            bx.switch_to_block(mc_blk);
                            let bit_off = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 16);
                            let bit_lim = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 24);
                            let rem = bx.ins().isub(bit_lim, bit_off);
                            let mc_sm = if is_bits {
                                bx.ins().ishl_imm(rem, 3)
                            } else {
                                let plus7 = bx.ins().iadd_imm(rem, 7);
                                let b = bx.ins().ushr_imm(plus7, 3);
                                bx.ins().ishl_imm(b, 3)
                            };
                            self.write_reg16(bx, site.dst, mc_sm);
                            bx.ins().jump(cont_blk, &[]);
                            bx.switch_to_block(fail_blk);
                            if let Some(fpc) = guard_fail {
                                self.emit_jump_with_backedge_check(bx, pc, fpc);
                            } else {
                                bx.ins().jump(slow_blk, &[]);
                            }
                            bx.switch_to_block(slow_blk);
                            emit_slow(self, bx, cont_blk);
                            bx.switch_to_block(cont_blk);
                            self.set_reg16_small(site.dst, true);
                            return false;
                        }
                        InlineBifKind::Element2 => {
                            let idx_op = site.args[0];
                            let tup_op = site.args[1];
                            let tup_ty = self.op_known_type(tup_op);
                            if let Some((min_ar, _)) = tup_ty.nonempty_tuple_min()
                                && let Some(k) = self.op_const_small(idx_op)
                                && k >= 1
                                && k <= i64::from(min_ar)
                                && let Ok(byte_off) = i32::try_from(k * 8)
                            {
                                let tup_w = self.read_op16(bx, tup_op);
                                let ptr = self.resolve_direct_ptr(bx, tup_w);
                                let elem =
                                    bx.ins()
                                        .load(types::I64, MemFlags::trusted(), ptr, byte_off);
                                self.write_reg16(bx, site.dst, elem);
                                return false;
                            }
                            let idx_w = self.read_op16(bx, idx_op);
                            let tup_w = self.read_op16(bx, tup_op);
                            let bounds_blk = bx.create_block();
                            let load_blk = bx.create_block();
                            let fail_blk = bx.create_block();
                            let cont_blk = bx.create_block();
                            let tup_known_ne = tup_ty.nonempty_tuple_min().is_some();
                            let idx_known_sm = self.op_is_known_small(idx_op);
                            match (idx_known_sm, tup_known_ne) {
                                (true, true) => {
                                    bx.ins().jump(bounds_blk, &[]);
                                }
                                (true, false) => {
                                    let tup_tag = bx.ins().band_imm(tup_w, TAG_MASK as i64);
                                    let is_tup =
                                        bx.ins().icmp_imm(IntCC::Equal, tup_tag, TAG_TUPLE as i64);
                                    bx.ins().brif(is_tup, bounds_blk, &[], fail_blk, &[]);
                                }
                                (false, true) => {
                                    let idx_tag = bx.ins().band_imm(idx_w, TAG_MASK as i64);
                                    let is_sm =
                                        bx.ins().icmp_imm(IntCC::Equal, idx_tag, TAG_SMALL as i64);
                                    bx.ins().brif(is_sm, bounds_blk, &[], fail_blk, &[]);
                                }
                                (false, false) => {
                                    let tup_tag = bx.ins().band_imm(tup_w, TAG_MASK as i64);
                                    let is_tup =
                                        bx.ins().icmp_imm(IntCC::Equal, tup_tag, TAG_TUPLE as i64);
                                    let idx_tag = bx.ins().band_imm(idx_w, TAG_MASK as i64);
                                    let is_sm =
                                        bx.ins().icmp_imm(IntCC::Equal, idx_tag, TAG_SMALL as i64);
                                    let ok_types = bx.ins().band(is_sm, is_tup);
                                    bx.ins().brif(ok_types, bounds_blk, &[], fail_blk, &[]);
                                }
                            }
                            bx.switch_to_block(bounds_blk);
                            let idx_1 = bx.ins().sshr_imm(idx_w, 3);
                            let idx_0 = bx.ins().iadd_imm(idx_1, -1);
                            let ptr = self.resolve_direct_ptr(bx, tup_w);
                            let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                            let arity = bx.ins().ushr_imm(hdr, 15);
                            let in_b = bx.ins().icmp(IntCC::UnsignedLessThan, idx_0, arity);
                            bx.ins().brif(in_b, load_blk, &[], fail_blk, &[]);
                            bx.switch_to_block(load_blk);
                            let byte_off = bx.ins().ishl_imm(idx_1, 3);
                            let elem_ptr = bx.ins().iadd(ptr, byte_off);
                            let elem = bx.ins().load(types::I64, MemFlags::trusted(), elem_ptr, 0);
                            self.write_reg16(bx, site.dst, elem);
                            bx.ins().jump(cont_blk, &[]);
                            bx.switch_to_block(fail_blk);
                            if let Some(fpc) = guard_fail {
                                self.emit_jump_with_backedge_check(bx, pc, fpc);
                            } else {
                                emit_slow(self, bx, cont_blk);
                            }
                            bx.switch_to_block(cont_blk);
                            return false;
                        }
                        InlineBifKind::None => unreachable!(),
                    }
                }
                if site.mod_atom == dreamvm_core_word::ATOM_ERLANG
                    && Some(site.fun_atom) == self.phash2_atom_id
                    && (site.arity == 1 || site.arity == 2)
                {
                    self.inline_fast_ops += 1;
                    let term_v = self.read_op16(bx, site.args[0]);
                    let range_v = if site.arity == 2 {
                        self.read_op16(bx, site.args[1])
                    } else {
                        bx.ins().iconst(types::I64, NON_VALUE_RAW as i64)
                    };
                    let res_v = self.emit_phash2_fast_call(bx, term_v, range_v);
                    let ok_res = bx
                        .ins()
                        .icmp_imm(IntCC::NotEqual, res_v, NON_VALUE_RAW as i64);
                    let hit_blk = bx.create_block();
                    let miss_blk = bx.create_block();
                    let cont_blk = bx.create_block();
                    bx.ins().brif(ok_res, hit_blk, &[], miss_blk, &[]);

                    bx.switch_to_block(hit_blk);
                    self.write_reg16(bx, site.dst, res_v);
                    bx.ins().jump(cont_blk, &[]);

                    bx.switch_to_block(miss_blk);
                    if let Some(fpc) = guard_fail {
                        self.emit_jump_with_backedge_check(bx, pc, fpc);
                    } else {
                        let a = bx.ins().iconst(types::I64, site_idx as i64);
                        let b = bx.ins().iconst(types::I64, pc as i64);
                        let r = self.emit_callout(bx, OFF_H_CALL_BIF, a, b);
                        self.emit_check_sentinel(bx, r, guard_fail);
                        self.write_reg16(bx, site.dst, r);
                        bx.ins().jump(cont_blk, &[]);
                    }

                    bx.switch_to_block(cont_blk);
                    self.set_reg16_type(site.dst, KnownRegType::SmallI61);
                    return false;
                }
                let a = bx.ins().iconst(types::I64, site_idx as i64);
                let b = bx.ins().iconst(types::I64, pc as i64);
                let r = self.emit_callout(bx, OFF_H_CALL_BIF, a, b);
                self.emit_check_sentinel(bx, r, guard_fail);
                self.write_reg16(bx, site.dst, r);
                false
            }
            x if x == Opcode::MapGetAtomIc as u8 => {
                // Block-hoisted `FlatMap` (`LitFlatMapShape` + `MapKeyIC`) hit path for `MapGetAtomIc`!
                self.inline_fast_ops += 1;
                let dst = insn.a();
                let map_reg = insn.b();
                let ic_idx = insn.c_u8() as usize;
                let atom_idx = insn.imm_u32();
                let expected_kw = RawWord::atom(atom_idx);

                let prev_hm = (map_reg < TRACKED_X_REGS)
                    .then(|| self.hoisted_flat_maps[map_reg])
                    .flatten();
                let candidate_shape = prev_hm
                    .map(|hm| hm.shape_idx)
                    .or_else(|| {
                        (map_reg < TRACKED_X_REGS)
                            .then(|| {
                                self.block_lit_shape_hints
                                    .get(&(self.cur_block_rel, map_reg))
                                    .copied()
                            })
                            .flatten()
                    })
                    .filter(|&si| self.lit_shapes[si].keys.contains(&expected_kw));

                let cont_blk = bx.create_block();
                bx.append_block_param(cont_blk, types::I64); // dominating shape_obj_ptr (0 if miss)
                let slow_blk = bx.create_block();
                let full_check_blk = bx.create_block();

                if let Some(hm) = prev_hm
                    && let Some(pos) = self.lit_shapes[hm.shape_idx]
                        .keys
                        .iter()
                        .position(|&k| k == expected_kw)
                {
                    let fast_ok = bx.ins().icmp_imm(IntCC::NotEqual, hm.shape_obj_ptr, 0);
                    let fast_load_blk = bx.create_block();
                    bx.ins()
                        .brif(fast_ok, fast_load_blk, &[], full_check_blk, &[]);
                    bx.switch_to_block(fast_load_blk);
                    let hit_val = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        hm.shape_obj_ptr,
                        (16 + pos * 8) as i32,
                    );
                    self.write_x(bx, dst, hit_val);
                    bx.ins()
                        .jump(cont_blk, &[BlockArg::Value(hm.shape_obj_ptr)]);
                } else {
                    bx.ins().jump(full_check_blk, &[]);
                }

                bx.switch_to_block(full_check_blk);
                let map_w = self.read_x(bx, map_reg);
                let known_flat =
                    map_reg < TRACKED_X_REGS && self.known_x[map_reg] == KnownRegType::FlatMap;
                let hdr_blk = bx.create_block();
                if known_flat {
                    bx.ins().jump(hdr_blk, &[]);
                } else {
                    let tag = bx.ins().band_imm(map_w, TAG_MASK as i64);
                    let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                    bx.ins().brif(is_box, hdr_blk, &[], slow_blk, &[]);
                }

                bx.switch_to_block(hdr_blk);
                let obj_ptr = self.resolve_direct_ptr(bx, map_w);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                let ic_blk = bx.create_block();
                if known_flat {
                    bx.ins().jump(ic_blk, &[]);
                } else {
                    let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                    let is_flat = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                    bx.ins().brif(is_flat, ic_blk, &[], slow_blk, &[]);
                }

                bx.switch_to_block(ic_blk);
                let actual_kt = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 8);
                let map_arity = bx.ins().ushr_imm(hdr, 15);
                let dyn_ic_blk = bx.create_block();

                if prev_hm.is_none()
                    && let Some(si) = candidate_shape
                    && let Some(pos) = self.lit_shapes[si]
                        .keys
                        .iter()
                        .position(|&k| k == expected_kw)
                {
                    let exp_kt = self.emit_load_lit_shape_kt(bx, si);
                    let exp_ar = self.lit_shapes[si].keys.len() as i64;
                    let ar_eq = bx.ins().icmp_imm(IntCC::Equal, map_arity, exp_ar);
                    let kt_eq = bx.ins().icmp(IntCC::Equal, actual_kt, exp_kt);
                    let shape_ok = bx.ins().band(ar_eq, kt_eq);
                    let shape_hit_blk = bx.create_block();
                    bx.ins().brif(shape_ok, shape_hit_blk, &[], dyn_ic_blk, &[]);

                    bx.switch_to_block(shape_hit_blk);
                    let hit_val = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        obj_ptr,
                        (16 + pos * 8) as i32,
                    );
                    self.write_x(bx, dst, hit_val);
                    bx.ins().jump(cont_blk, &[BlockArg::Value(obj_ptr)]);
                } else {
                    bx.ins().jump(dyn_ic_blk, &[]);
                }

                bx.switch_to_block(dyn_ic_blk);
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
                let expected_kt = bx.ins().bxor_imm(
                    ic_masked,
                    ((SPACE_DETACHED as i64) << 3) | (TAG_TUPLE as i64),
                );
                let val_idx = bx.ins().band_imm(ic32, 0x1F);
                let idx_ok = bx.ins().icmp(IntCC::UnsignedLessThan, val_idx, map_arity);
                let nz_ic = bx.ins().icmp_imm(IntCC::NotEqual, ic32, 0);
                let kt_eq = bx.ins().icmp(IntCC::Equal, actual_kt, expected_kt);
                let hit_kt = bx.ins().band(nz_ic, kt_eq);
                let hit = bx.ins().band(hit_kt, idx_ok);
                let hit_blk = bx.create_block();
                bx.ins().brif(hit, hit_blk, &[], slow_blk, &[]);

                bx.switch_to_block(hit_blk);
                let val_off = bx.ins().ishl_imm(val_idx, 3);
                let kt_ptr = self.resolve_direct_ptr(bx, actual_kt);
                let key_ptr = bx.ins().iadd(kt_ptr, val_off);
                let actual_key = bx.ins().load(types::I64, MemFlags::trusted(), key_ptr, 8);
                let key_ok = bx
                    .ins()
                    .icmp_imm(IntCC::Equal, actual_key, expected_kw.0 as i64);
                let store_blk = bx.create_block();
                bx.ins().brif(key_ok, store_blk, &[], slow_blk, &[]);

                bx.switch_to_block(store_blk);
                let val_ptr = bx.ins().iadd(obj_ptr, val_off);
                let hit_val = bx.ins().load(types::I64, MemFlags::trusted(), val_ptr, 16);
                self.write_x(bx, dst, hit_val);
                let z_dyn = bx.ins().iconst(types::I64, 0);
                bx.ins().jump(cont_blk, &[BlockArg::Value(z_dyn)]);

                let saved_x = self.known_x;
                let saved_y = self.known_y;
                bx.switch_to_block(slow_blk);
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                self.emit_check_sentinel(bx, r, None);
                let z_slow = bx.ins().iconst(types::I64, 0);
                bx.ins().jump(cont_blk, &[BlockArg::Value(z_slow)]);

                bx.switch_to_block(cont_blk);
                let dom_shape_ptr = bx.block_params(cont_blk)[0];
                self.known_x = saved_x;
                self.known_y = saved_y;
                if map_reg < TRACKED_X_REGS && dst != map_reg {
                    self.known_x[map_reg] = self.known_x[map_reg].refine(KnownRegType::Map);
                    if let Some(si) = candidate_shape {
                        self.hoisted_flat_maps[map_reg] = Some(HoistedFlatMap {
                            shape_obj_ptr: dom_shape_ptr,
                            shape_idx: si,
                        });
                    }
                }
                self.set_x_type(dst, KnownRegType::Unknown);
                false
            }
            x if x == Opcode::BGetMapElements as u8 => {
                // Multi-key (`1..=8`) block-hoisted `FlatMap` (`LitFlatMapShape` 1-guard constant-offset
                // loads + hoisted `MapKeyIC` fast path), plus `rt_map_get` fallback!
                let desc_opt = self.module.map_ops.get(insn.imm_u32() as usize);
                let atom_ic_entries: Option<Vec<(Reg16, usize, RawWord)>> =
                    desc_opt.and_then(|d| {
                        if d.entries.is_empty() || d.entries.len() > 8 {
                            return None;
                        }
                        let mut out = Vec::with_capacity(d.entries.len());
                        for &(k_op, dst_u16, ic_idx) in &*d.entries {
                            if k_op.kind() == Op16::KIND_LIT14
                                && let Some(&kw) =
                                    self.module.root_literals.get(k_op.payload_u16() as usize)
                                && kw.is_atom()
                                && is_inlinable_lit(kw, self.frozen_atom_limit)
                            {
                                out.push((Reg16(dst_u16), ic_idx as usize, kw));
                            } else {
                                return None;
                            }
                        }
                        Some(out)
                    });

                if let Some(entries) = atom_ic_entries {
                    self.inline_fast_ops += 1;
                    let fail_pc_opt = desc_opt.map(|d| d.fail_pc).filter(|&f| f != NO_FAIL_PC);
                    if let Some(fpc) = fail_pc_opt {
                        let fail_types = self.known_x;
                        self.propagate_types_to(fpc, &fail_types);
                    }
                    let map_op = insn.op_a16();
                    let map_x = (map_op.kind() == Op16::KIND_X)
                        .then(|| (map_op.payload_u16() as usize) & (MAX_X_REGS - 1))
                        .filter(|&r| r < TRACKED_X_REGS);
                    let dst_overwrites_map = map_x.is_some_and(|mr| {
                        entries
                            .iter()
                            .any(|&(dreg, _, _)| !dreg.is_y() && dreg.index() == mr)
                    });
                    let prev_hm = map_x.and_then(|mr| self.hoisted_flat_maps[mr]);
                    let candidate_shape = prev_hm
                        .map(|hm| hm.shape_idx)
                        .or_else(|| {
                            map_x.and_then(|mr| {
                                self.block_lit_shape_hints
                                    .get(&(self.cur_block_rel, mr))
                                    .copied()
                            })
                        })
                        .or_else(|| {
                            let m: Vec<usize> = self
                                .lit_shapes
                                .iter()
                                .enumerate()
                                .filter(|(_, s)| {
                                    entries.iter().all(|&(_, _, kw)| s.keys.contains(&kw))
                                })
                                .map(|(i, _)| i)
                                .collect();
                            (m.len() == 1).then(|| m[0])
                        })
                        .filter(|&si| {
                            entries
                                .iter()
                                .all(|&(_, _, kw)| self.lit_shapes[si].keys.contains(&kw))
                        });

                    let cont_blk = bx.create_block();
                    bx.append_block_param(cont_blk, types::I64); // dominating shape_obj_ptr (0 if miss)
                    let slow_blk = bx.create_block();
                    let full_check_blk = bx.create_block();

                    // Already-hoisted `LitFlatMapShape` fast path (`1` non-zero check + `[ptr + 16 + pos * 8]` loads)!
                    if let Some(hm) = prev_hm
                        && entries
                            .iter()
                            .all(|&(_, _, kw)| self.lit_shapes[hm.shape_idx].keys.contains(&kw))
                    {
                        let fast_ok = bx.ins().icmp_imm(IntCC::NotEqual, hm.shape_obj_ptr, 0);
                        let fast_load_blk = bx.create_block();
                        bx.ins()
                            .brif(fast_ok, fast_load_blk, &[], full_check_blk, &[]);

                        bx.switch_to_block(fast_load_blk);
                        let mut vals = Vec::with_capacity(entries.len());
                        for &(dst_reg, _, kw) in &entries {
                            let pos = self.lit_shapes[hm.shape_idx]
                                .keys
                                .iter()
                                .position(|&k| k == kw)
                                .unwrap();
                            let v = bx.ins().load(
                                types::I64,
                                MemFlags::trusted(),
                                hm.shape_obj_ptr,
                                (16 + pos * 8) as i32,
                            );
                            vals.push((dst_reg, v));
                        }
                        for (dst_reg, v) in vals {
                            self.write_reg16(bx, dst_reg, v);
                        }
                        bx.ins()
                            .jump(cont_blk, &[BlockArg::Value(hm.shape_obj_ptr)]);
                    } else {
                        bx.ins().jump(full_check_blk, &[]);
                    }

                    bx.switch_to_block(full_check_blk);
                    let map_w = self.read_op16(bx, map_op);
                    let known_flat = self.op_known_type(map_op) == KnownRegType::FlatMap;
                    let hdr_blk = bx.create_block();
                    if known_flat {
                        bx.ins().jump(hdr_blk, &[]);
                    } else {
                        let tag = bx.ins().band_imm(map_w, TAG_MASK as i64);
                        let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                        let low5 = bx.ins().band_imm(map_w, 0x1F);
                        let not_det = bx.ins().icmp_imm(
                            IntCC::NotEqual,
                            low5,
                            ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
                        );
                        let ok_box = bx.ins().band(is_box, not_det);
                        bx.ins().brif(ok_box, hdr_blk, &[], slow_blk, &[]);
                    }

                    bx.switch_to_block(hdr_blk);
                    let obj_ptr = self.resolve_direct_ptr(bx, map_w);
                    let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                    let ic_blk = bx.create_block();
                    if known_flat {
                        bx.ins().jump(ic_blk, &[]);
                    } else if entries.len() == 1 {
                        let (dst_reg, _, expected_kw) = entries[0];
                        let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                        let is_flat = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                        let champ_blk = bx.create_block();
                        bx.ins().brif(is_flat, ic_blk, &[], champ_blk, &[]);

                        bx.switch_to_block(champ_blk);
                        let champ_hit_blk = bx.create_block();
                        bx.append_block_param(champ_hit_blk, types::I64);
                        let champ_miss_blk = bx.create_block();
                        let champ_deep_blk = bx.create_block();
                        self.emit_champ_const_imm_lookup(
                            bx,
                            obj_ptr,
                            hdr,
                            expected_kw,
                            champ_hit_blk,
                            champ_miss_blk,
                            champ_deep_blk,
                        );

                        bx.switch_to_block(champ_hit_blk);
                        let hit_v = bx.block_params(champ_hit_blk)[0];
                        self.write_reg16(bx, dst_reg, hit_v);
                        let z_ch = bx.ins().iconst(types::I64, 0);
                        bx.ins().jump(cont_blk, &[BlockArg::Value(z_ch)]);

                        bx.switch_to_block(champ_miss_blk);
                        if let Some(fpc) = fail_pc_opt {
                            self.emit_jump_with_backedge_check(bx, pc, fpc);
                        } else {
                            bx.ins().jump(slow_blk, &[]);
                        }

                        bx.switch_to_block(champ_deep_blk);
                        if let Some(fpc) = fail_pc_opt {
                            let kw_v = bx.ins().iconst(types::I64, expected_kw.0 as i64);
                            let deep_v = self.emit_callout(bx, OFF_H_MAP_GET, map_w, kw_v);
                            let found =
                                bx.ins()
                                    .icmp_imm(IntCC::NotEqual, deep_v, NON_VALUE_RAW as i64);
                            let deep_hit_blk = bx.create_block();
                            self.emit_branch_with_backedge_check(bx, found, pc, deep_hit_blk, fpc);
                            bx.switch_to_block(deep_hit_blk);
                            self.write_reg16(bx, dst_reg, deep_v);
                            let z_dp = bx.ins().iconst(types::I64, 0);
                            bx.ins().jump(cont_blk, &[BlockArg::Value(z_dp)]);
                        } else {
                            bx.ins().jump(slow_blk, &[]);
                        }
                    } else {
                        let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                        let is_flat = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                        bx.ins().brif(is_flat, ic_blk, &[], slow_blk, &[]);
                    }

                    bx.switch_to_block(ic_blk);
                    let map_arity = bx.ins().ushr_imm(hdr, 15);
                    let actual_kt = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 8);
                    let dyn_ic_blk = bx.create_block();

                    if prev_hm.is_none()
                        && let Some(si) = candidate_shape
                    {
                        let exp_kt = self.emit_load_lit_shape_kt(bx, si);
                        let exp_ar = self.lit_shapes[si].keys.len() as i64;
                        let ar_eq = bx.ins().icmp_imm(IntCC::Equal, map_arity, exp_ar);
                        let kt_eq = bx.ins().icmp(IntCC::Equal, actual_kt, exp_kt);
                        let shape_ok = bx.ins().band(ar_eq, kt_eq);
                        let shape_hit_blk = bx.create_block();
                        bx.ins().brif(shape_ok, shape_hit_blk, &[], dyn_ic_blk, &[]);

                        bx.switch_to_block(shape_hit_blk);
                        let mut vals = Vec::with_capacity(entries.len());
                        for &(dst_reg, _, kw) in &entries {
                            let pos = self.lit_shapes[si]
                                .keys
                                .iter()
                                .position(|&k| k == kw)
                                .unwrap();
                            let v = bx.ins().load(
                                types::I64,
                                MemFlags::trusted(),
                                obj_ptr,
                                (16 + pos * 8) as i32,
                            );
                            vals.push((dst_reg, v));
                        }
                        for (dst_reg, v) in vals {
                            self.write_reg16(bx, dst_reg, v);
                        }
                        bx.ins().jump(cont_blk, &[BlockArg::Value(obj_ptr)]);
                    } else {
                        bx.ins().jump(dyn_ic_blk, &[]);
                    }

                    bx.switch_to_block(dyn_ic_blk);
                    let ic_base = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        self.val_ctx,
                        OFF_CTX_IC_TABLE_PTR,
                    );
                    let mut kt_ptr_opt: Option<Value> = None;
                    let mut fetched = Vec::with_capacity(entries.len());
                    for (i, &(dst_reg, ic_idx, expected_kw)) in entries.iter().enumerate() {
                        let ic32 =
                            bx.ins()
                                .uload32(MemFlags::trusted(), ic_base, (ic_idx * 4) as i32);
                        let val_idx = bx.ins().band_imm(ic32, 0x1F);
                        let idx_ok = bx.ins().icmp(IntCC::UnsignedLessThan, val_idx, map_arity);
                        let nz_ic = bx.ins().icmp_imm(IntCC::NotEqual, ic32, 0);
                        let hit = if i == 0 {
                            let ic_shr = bx.ins().ushr_imm(ic32, 2);
                            let ic_masked = bx.ins().band_imm(ic_shr, !7i64);
                            let expected_kt = bx.ins().bxor_imm(
                                ic_masked,
                                ((SPACE_DETACHED as i64) << 3) | (TAG_TUPLE as i64),
                            );
                            let kt_eq = bx.ins().icmp(IntCC::Equal, actual_kt, expected_kt);
                            let kt_low5 = bx.ins().band_imm(actual_kt, 0x1F);
                            let kt_not_det = bx.ins().icmp_imm(
                                IntCC::NotEqual,
                                kt_low5,
                                ((SPACE_DETACHED as i64) << 3) | (TAG_TUPLE as i64),
                            );
                            let hit_kt = bx.ins().band(nz_ic, kt_eq);
                            let hit_idx = bx.ins().band(hit_kt, idx_ok);
                            bx.ins().band(hit_idx, kt_not_det)
                        } else {
                            bx.ins().band(nz_ic, idx_ok)
                        };
                        let hit_blk = bx.create_block();
                        bx.ins().brif(hit, hit_blk, &[], slow_blk, &[]);

                        bx.switch_to_block(hit_blk);
                        let kt_ptr = *kt_ptr_opt
                            .get_or_insert_with(|| self.resolve_direct_ptr(bx, actual_kt));
                        let val_off = bx.ins().ishl_imm(val_idx, 3);
                        let key_ptr = bx.ins().iadd(kt_ptr, val_off);
                        let actual_key = bx.ins().load(types::I64, MemFlags::trusted(), key_ptr, 8);
                        let key_ok =
                            bx.ins()
                                .icmp_imm(IntCC::Equal, actual_key, expected_kw.0 as i64);
                        let next_blk = bx.create_block();
                        bx.ins().brif(key_ok, next_blk, &[], slow_blk, &[]);

                        bx.switch_to_block(next_blk);
                        let val_ptr = bx.ins().iadd(obj_ptr, val_off);
                        let hit_val = bx.ins().load(types::I64, MemFlags::trusted(), val_ptr, 16);
                        fetched.push((dst_reg, hit_val));
                    }

                    for (dst_reg, hit_val) in fetched {
                        self.write_reg16(bx, dst_reg, hit_val);
                    }
                    let z_dyn = bx.ins().iconst(types::I64, 0);
                    bx.ins().jump(cont_blk, &[BlockArg::Value(z_dyn)]);

                    let mut post_types = self.known_x;
                    if let Some(mr) = map_x
                        && !dst_overwrites_map
                    {
                        post_types[mr] = post_types[mr].refine(KnownRegType::Map);
                    }
                    for &(dst_reg, _, _) in &entries {
                        if !dst_reg.is_y() && dst_reg.index() < TRACKED_X_REGS {
                            post_types[dst_reg.index()] = KnownRegType::Unknown;
                        }
                    }
                    let saved_y = self.known_y;

                    bx.switch_to_block(slow_blk);
                    let a = bx.ins().iconst(types::I64, pc as i64);
                    let b = bx.ins().iconst(types::I64, insn.0 as i64);
                    let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                    self.emit_check_sentinel(bx, r, None);
                    let z_slow = bx.ins().iconst(types::I64, 0);
                    bx.ins().jump(cont_blk, &[BlockArg::Value(z_slow)]);

                    bx.switch_to_block(cont_blk);
                    let dom_shape_ptr = bx.block_params(cont_blk)[0];
                    self.known_x = post_types;
                    self.known_y = saved_y;
                    for &(dst_reg, _, _) in &entries {
                        if dst_reg.is_y() && dst_reg.index() < TRACKED_Y_REGS {
                            self.known_y[dst_reg.index()] = KnownRegType::Unknown;
                        }
                    }
                    if let Some(mr) = map_x
                        && !dst_overwrites_map
                        && let Some(si) = candidate_shape
                    {
                        self.hoisted_flat_maps[mr] = Some(HoistedFlatMap {
                            shape_obj_ptr: dom_shape_ptr,
                            shape_idx: si,
                        });
                    }
                    false
                } else if let Some(desc) = desc_opt
                    && desc.fail_pc != NO_FAIL_PC
                    && desc.entries.len() == 1
                    && let Some(const_kw) =
                        const_word_of_op16(self.module, desc.entries[0].0, self.frozen_atom_limit)
                    && (const_kw.0 & 0b110) == 0
                {
                    // 1-key compile-time constant immediate (`TAG_SMALL` / `NIL` / `EMPTY_TUPLE`)
                    // `BGetMapElements` with inline CHAMP `HDR_HAMT_NODE` root fast path!
                    self.inline_fast_ops += 1;
                    let fail_pc = desc.fail_pc;
                    let fail_types = self.known_x;
                    self.propagate_types_to(fail_pc, &fail_types);
                    let dst_reg = Reg16(desc.entries[0].1);
                    let map_w = self.read_op16(bx, insn.op_a16());

                    let tag = bx.ins().band_imm(map_w, TAG_MASK as i64);
                    let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                    let chk_det_blk = bx.create_block();
                    let hdr_blk = bx.create_block();
                    let miss_blk = bx.create_block();
                    let helper_blk = bx.create_block();
                    let hit_blk = bx.create_block();
                    bx.append_block_param(hit_blk, types::I64);
                    let cont_blk = bx.create_block();
                    bx.ins().brif(is_box, chk_det_blk, &[], miss_blk, &[]);

                    bx.switch_to_block(chk_det_blk);
                    let low5 = bx.ins().band_imm(map_w, 0x1F);
                    let not_det = bx.ins().icmp_imm(
                        IntCC::NotEqual,
                        low5,
                        ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
                    );
                    bx.ins().brif(not_det, hdr_blk, &[], helper_blk, &[]);

                    bx.switch_to_block(hdr_blk);
                    let obj_ptr = self.resolve_direct_ptr(bx, map_w);
                    let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                    self.emit_champ_const_imm_lookup(
                        bx, obj_ptr, hdr, const_kw, hit_blk, miss_blk, helper_blk,
                    );

                    bx.switch_to_block(hit_blk);
                    let hit_v = bx.block_params(hit_blk)[0];
                    self.write_reg16(bx, dst_reg, hit_v);
                    bx.ins().jump(cont_blk, &[]);

                    bx.switch_to_block(helper_blk);
                    let key_v = bx.ins().iconst(types::I64, const_kw.0 as i64);
                    let val = self.emit_callout(bx, OFF_H_MAP_GET, map_w, key_v);
                    let found = bx
                        .ins()
                        .icmp_imm(IntCC::NotEqual, val, NON_VALUE_RAW as i64);
                    let helper_hit_blk = bx.create_block();
                    self.emit_branch_with_backedge_check(bx, found, pc, helper_hit_blk, fail_pc);
                    bx.switch_to_block(helper_hit_blk);
                    self.write_reg16(bx, dst_reg, val);
                    bx.ins().jump(cont_blk, &[]);

                    bx.switch_to_block(miss_blk);
                    self.emit_jump_with_backedge_check(bx, pc, fail_pc);

                    bx.switch_to_block(cont_blk);
                    self.set_reg16_type(dst_reg, KnownRegType::Unknown);
                    false
                } else if let Some(desc) = desc_opt
                    && desc.fail_pc != NO_FAIL_PC
                    && !desc.entries.is_empty()
                    && desc.entries.len() <= 8
                {
                    // Multi-key / non-atom `BGetMapElements` via direct `rt_map_get` loop.
                    self.inline_fast_ops += 1;
                    let fail_pc = desc.fail_pc;
                    let pairs: Vec<(Op16, Reg16)> = desc
                        .entries
                        .iter()
                        .map(|&(k_op, dst_u16, _)| (k_op, Reg16(dst_u16)))
                        .collect();
                    let map_w = self.read_op16(bx, insn.op_a16());
                    let key_vals: Vec<(Value, Reg16)> = pairs
                        .into_iter()
                        .map(|(k_op, dst_reg)| (self.read_op16(bx, k_op), dst_reg))
                        .collect();
                    // Write each matched destination in entry order before checking the next key,
                    // matching `exec_get_map_elements` and OTP 29 partial-write semantics on miss.
                    for (key_w, dst_reg) in key_vals {
                        let val = self.emit_callout(bx, OFF_H_MAP_GET, map_w, key_w);
                        let found = bx
                            .ins()
                            .icmp_imm(IntCC::NotEqual, val, NON_VALUE_RAW as i64);
                        let next_blk = bx.create_block();
                        self.emit_branch_with_backedge_check(bx, found, pc, next_blk, fail_pc);
                        bx.switch_to_block(next_blk);
                        self.write_reg16(bx, dst_reg, val);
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
            x if x == Opcode::BPutMapExact as u8 => {
                let desc_idx = insn.imm_u32() as usize;
                if self
                    .module
                    .map_ops
                    .get(desc_idx)
                    .is_some_and(|d| d.entries.len() == 1)
                {
                    self.inline_fast_ops += 1;
                    let d_arg = bx.ins().iconst(types::I64, desc_idx as i64);
                    let z_arg = bx.ins().iconst(types::I64, 0);
                    let fast_res = self.emit_callout(bx, OFF_H_PUT_MAP_EXACT_1, d_arg, z_arg);
                    let ok = bx
                        .ins()
                        .icmp_imm(IntCC::NotEqual, fast_res, NON_VALUE_RAW as i64);
                    let ok_blk = bx.create_block();
                    let slow_blk = bx.create_block();
                    let cont_blk = bx.create_block();
                    bx.ins().brif(ok, ok_blk, &[], slow_blk, &[]);

                    bx.switch_to_block(ok_blk);
                    self.write_reg16(bx, insn.reg_a16(), fast_res);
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
                    bx.ins().jump(self.fault_bad_insn_blk, &[]);
                    return true;
                };
                let fail_pc = desc.fail_pc;
                let pass_blk = self.target_block((pc + 1) as u32);
                let atom_ic_entries: Option<Vec<(usize, RawWord)>> =
                    if fail_pc != NO_FAIL_PC && !desc.entries.is_empty() && desc.entries.len() <= 8
                    {
                        let mut out = Vec::with_capacity(desc.entries.len());
                        let mut all_atom = true;
                        for &(k_op, _, ic_idx) in &*desc.entries {
                            if k_op.kind() == Op16::KIND_LIT14
                                && let Some(&kw) =
                                    self.module.root_literals.get(k_op.payload_u16() as usize)
                                && kw.is_atom()
                                && is_inlinable_lit(kw, self.frozen_atom_limit)
                            {
                                out.push((ic_idx as usize, kw));
                            } else {
                                all_atom = false;
                                break;
                            }
                        }
                        all_atom.then_some(out)
                    } else {
                        None
                    };

                if let Some(entries) = atom_ic_entries {
                    self.inline_fast_ops += 1;
                    let map_x = (insn.op_a16().kind() == Op16::KIND_X)
                        .then(|| insn.op_a16().payload_u16() as usize)
                        .filter(|&r| r < TRACKED_X_REGS);
                    if let Some(mr) = map_x
                        && let Some(hm) = self.hoisted_flat_maps[mr]
                        && entries
                            .iter()
                            .all(|&(_, kw)| self.lit_shapes[hm.shape_idx].keys.contains(&kw))
                    {
                        let hoisted_ok = bx.ins().icmp_imm(IntCC::NotEqual, hm.shape_obj_ptr, 0);
                        let fallback_blk = bx.create_block();
                        bx.ins().brif(hoisted_ok, pass_blk, &[], fallback_blk, &[]);
                        bx.switch_to_block(fallback_blk);
                    }

                    let map_w = self.read_op16(bx, insn.op_a16());
                    let tag = bx.ins().band_imm(map_w, TAG_MASK as i64);
                    let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                    let hdr_blk = bx.create_block();
                    let ic_blk = bx.create_block();
                    let hamt_blk = bx.create_block();
                    let slow_blk = bx.create_block();
                    self.emit_branch_with_backedge_check(bx, is_box, pc, hdr_blk, fail_pc);

                    bx.switch_to_block(hdr_blk);
                    let obj_ptr = self.resolve_direct_ptr(bx, map_w);
                    let hdr = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 0);
                    let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                    let is_flat = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                    bx.ins().brif(is_flat, ic_blk, &[], hamt_blk, &[]);

                    bx.switch_to_block(ic_blk);
                    let ic_base = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        self.val_ctx,
                        OFF_CTX_IC_TABLE_PTR,
                    );
                    let map_arity = bx.ins().ushr_imm(hdr, 15);
                    let actual_kt = bx.ins().load(types::I64, MemFlags::trusted(), obj_ptr, 8);
                    let kt_ptr = self.resolve_direct_ptr(bx, actual_kt);
                    for (i, &(ic_idx, expected_kw)) in entries.iter().enumerate() {
                        let ic32 =
                            bx.ins()
                                .uload32(MemFlags::trusted(), ic_base, (ic_idx * 4) as i32);
                        let val_idx = bx.ins().band_imm(ic32, 0x1F);
                        let idx_ok = bx.ins().icmp(IntCC::UnsignedLessThan, val_idx, map_arity);
                        let nz_ic = bx.ins().icmp_imm(IntCC::NotEqual, ic32, 0);
                        let hit = if i == 0 {
                            let ic_shr = bx.ins().ushr_imm(ic32, 2);
                            let ic_masked = bx.ins().band_imm(ic_shr, !7i64);
                            let expected_kt = bx.ins().bxor_imm(
                                ic_masked,
                                ((SPACE_DETACHED as i64) << 3) | (TAG_TUPLE as i64),
                            );
                            let kt_eq = bx.ins().icmp(IntCC::Equal, actual_kt, expected_kt);
                            let hit_kt = bx.ins().band(nz_ic, kt_eq);
                            bx.ins().band(hit_kt, idx_ok)
                        } else {
                            bx.ins().band(nz_ic, idx_ok)
                        };
                        let hit_blk = bx.create_block();
                        bx.ins().brif(hit, hit_blk, &[], slow_blk, &[]);

                        bx.switch_to_block(hit_blk);
                        let val_off = bx.ins().ishl_imm(val_idx, 3);
                        let key_ptr = bx.ins().iadd(kt_ptr, val_off);
                        let actual_key = bx.ins().load(types::I64, MemFlags::trusted(), key_ptr, 8);
                        let key_ok =
                            bx.ins()
                                .icmp_imm(IntCC::Equal, actual_key, expected_kw.0 as i64);
                        let next_blk = bx.create_block();
                        bx.ins().brif(key_ok, next_blk, &[], slow_blk, &[]);
                        bx.switch_to_block(next_blk);
                    }
                    bx.ins().jump(pass_blk, &[]);

                    // Non-FlatMap (HAMT or non-map boxed): direct `rt_map_get` loop with zero `with_synced_env`.
                    bx.switch_to_block(hamt_blk);
                    for &(_, expected_kw) in &entries {
                        let key_w = bx.ins().iconst(types::I64, expected_kw.0 as i64);
                        let val = self.emit_callout(bx, OFF_H_MAP_GET, map_w, key_w);
                        let found = bx
                            .ins()
                            .icmp_imm(IntCC::NotEqual, val, NON_VALUE_RAW as i64);
                        let next_blk = bx.create_block();
                        self.emit_branch_with_backedge_check(bx, found, pc, next_blk, fail_pc);
                        bx.switch_to_block(next_blk);
                    }
                    bx.ins().jump(pass_blk, &[]);

                    // FlatMap IC miss: populate `ic_table` via `exec_has_map_fields`.
                    bx.switch_to_block(slow_blk);
                    let a = bx.ins().iconst(types::I64, x as i64);
                    let b = bx.ins().iconst(types::I64, insn.0 as i64);
                    let res = self.emit_callout(bx, OFF_H_CMP_OR_TEST, a, b);
                    let ok = bx.ins().icmp_imm(IntCC::NotEqual, res, 0);
                    self.emit_branch_with_backedge_check(bx, ok, pc, pass_blk, fail_pc);
                    true
                } else if fail_pc != NO_FAIL_PC
                    && !desc.entries.is_empty()
                    && desc.entries.len() <= 8
                {
                    // Multi-key / non-atom `BHasMapFields` via direct `rt_map_get` loop.
                    self.inline_fast_ops += 1;
                    let key_ops: Vec<Op16> =
                        desc.entries.iter().map(|&(k_op, _, _)| k_op).collect();
                    let map_w = self.read_op16(bx, insn.op_a16());
                    let key_vals: Vec<Value> = key_ops
                        .into_iter()
                        .map(|k_op| self.read_op16(bx, k_op))
                        .collect();
                    for key_w in key_vals {
                        let val = self.emit_callout(bx, OFF_H_MAP_GET, map_w, key_w);
                        let found = bx
                            .ins()
                            .icmp_imm(IntCC::NotEqual, val, NON_VALUE_RAW as i64);
                        let next_blk = bx.create_block();
                        self.emit_branch_with_backedge_check(bx, found, pc, next_blk, fail_pc);
                        bx.switch_to_block(next_blk);
                    }
                    bx.ins().jump(pass_blk, &[]);
                    true
                } else {
                    let a = bx.ins().iconst(types::I64, x as i64);
                    let b = bx.ins().iconst(types::I64, insn.0 as i64);
                    let res = self.emit_callout(bx, OFF_H_CMP_OR_TEST, a, b);
                    let ok = bx.ins().icmp_imm(IntCC::NotEqual, res, 0);
                    self.emit_branch_with_backedge_check(bx, ok, pc, pass_blk, fail_pc);
                    true
                }
            }
            // ================================================================
            // 100% Inline Hardware XMM Floating-Point (`BFconv`..`BFnegate`)
            // ================================================================
            x if x == Opcode::BFconv as u8 => {
                self.inline_fast_ops += 1;
                let dst_fr = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let src_op = insn.op_b16();
                self.emit_fconv_into_freg(bx, pc, insn, src_op, dst_fr);
                false
            }
            x if x == Opcode::BFload as u8 => {
                self.inline_fast_ops += 1;
                let dst_fr = (insn.a16() as usize) & (NUM_F_REGS - 1);
                let src_op = insn.op_b16();
                if src_op.kind() == Op16::KIND_X {
                    let sidx = (src_op.payload_u16() as usize) & (MAX_X_REGS - 1);
                    if sidx < 6
                        && self.active_tier2.as_ref().is_some_and(|t2| {
                            ((t2.plan.float_mask | t2.plan.temp_float_mask) & (1u8 << sidx)) != 0
                        })
                    {
                        let fv = bx.use_var(self.var_loop_f64[sidx]);
                        self.def_freg(bx, dst_fr, fv);
                        return false;
                    }
                    if sidx < 6
                        && let Some(cfr) = self.x_unboxed_fr[sidx]
                    {
                        let fv = bx.use_var(self.var_fr[cfr as usize]);
                        self.def_freg(bx, dst_fr, fv);
                        return false;
                    }
                }
                if src_op.kind() == Op16::KIND_LIT14
                    && let Some(&lit_w) =
                        self.module.root_literals.get(src_op.payload_u16() as usize)
                    && lit_w.ptr_space() == SPACE_LITERAL
                    && lit_w.tag() == TAG_BOXED
                    && let idx = lit_w.ptr_index()
                    && let Some(&hdr) = self.lit_words.get(idx)
                    && (hdr.0 & HDR_SUBTAG_MASK) == HDR_FLOAT
                    && let Some(&bits_w) = self.lit_words.get(idx + 1)
                {
                    let fv = bx.ins().f64const(f64::from_bits(bits_w.0));
                    self.def_freg(bx, dst_fr, fv);
                    return false;
                }
                let src_ty = self.op_known_type(src_op);
                let src = self.read_op16(bx, src_op);
                if src_ty == KnownRegType::FiniteFloat {
                    let obj_ptr = self.resolve_direct_ptr(bx, src);
                    let f_val = bx.ins().load(types::F64, MemFlags::trusted(), obj_ptr, 8);
                    self.def_freg(bx, dst_fr, f_val);
                    if src_op.kind() == Op16::KIND_X {
                        let sidx = (src_op.payload_u16() as usize) & (MAX_X_REGS - 1);
                        if sidx < 6 {
                            self.x_unboxed_fr[sidx] = Some(dst_fr as u8);
                        }
                    }
                    return false;
                }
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
                self.def_freg(bx, dst_fr, f_val);
                bx.ins().jump(cont_blk, &[]);

                let saved_x = self.known_x;
                let saved_y = self.known_y;
                bx.switch_to_block(err_blk);
                let packed = bx
                    .ins()
                    .iconst(types::I64, ((pc as i64) << 32) | (x as i64));
                let raw_i = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_RAISE_CLAUSE, packed, raw_i);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                self.known_x = saved_x;
                self.known_y = saved_y;
                false
            }
            x if x == Opcode::BFstore as u8 => {
                self.inline_fast_ops += 1;
                let src_fr = (insn.b16() as usize) & (NUM_F_REGS - 1);
                let dst_reg = insn.reg_a16();
                if !dst_reg.is_y() && dst_reg.index() < 6 {
                    let didx = dst_reg.index();
                    if self.active_tier2.as_ref().is_some_and(|t2| {
                        ((t2.plan.float_mask | t2.plan.temp_float_mask) & (1u8 << didx)) != 0
                    }) {
                        let fv = bx.use_var(self.var_fr[src_fr]);
                        bx.def_var(self.var_loop_f64[didx], fv);
                        if let Some(t2) = &mut self.active_tier2 {
                            t2.materialized_mask &= !(1u8 << didx);
                        }
                        self.set_x_type(didx, KnownRegType::FiniteFloat);
                        return false;
                    }
                }
                let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, 2);
                let hdr = bx
                    .ins()
                    .iconst(types::I64, RawWord::float_header().0 as i64);
                let fv = bx.use_var(self.var_fr[src_fr]);
                bx.ins().store(MemFlags::trusted(), hdr, slot_ptr, 0);
                bx.ins().store(MemFlags::trusted(), fv, slot_ptr, 8);
                let shifted = bx.ins().ishl_imm(old_top, 5);
                let tagged = bx.ins().bor_imm(shifted, TAG_BOXED as i64);
                self.write_reg16(bx, dst_reg, tagged);
                self.set_reg16_type(dst_reg, KnownRegType::FiniteFloat);
                if !dst_reg.is_y() && dst_reg.index() < 6 {
                    self.x_unboxed_fr[dst_reg.index()] = Some(src_fr as u8);
                }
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
                if fail_pc != NO_FAIL_PC {
                    let fail_types = self.known_x;
                    self.propagate_types_to(fail_pc, &fail_types);
                }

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
                self.def_freg(bx, dst, res);
                bx.ins().jump(cont_blk, &[]);

                let saved_x = self.known_x;
                let saved_y = self.known_y;
                bx.switch_to_block(err_blk);
                if fail_pc != NO_FAIL_PC {
                    self.emit_jump_with_backedge_check(bx, pc, fail_pc);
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
                self.known_x = saved_x;
                self.known_y = saved_y;
                false
            }
            x if x == Opcode::BFnegate as u8 => {
                self.inline_fast_ops += 1;
                let dst = (insn.flags_u8() as usize) & (NUM_F_REGS - 1);
                let src = bx.use_var(self.var_fr[(insn.a16() as usize) & (NUM_F_REGS - 1)]);
                let neg = bx.ins().fneg(src);
                self.def_freg(bx, dst, neg);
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
            // ================================================================
            // Inline Closures (`BMakeFun3`, `BCallFun`), `try`/`catch` Frames,
            // and Hardware `bswap` Bit-Syntax Matching (`Bs*` & `BBs*`)
            // ================================================================
            x if x == Opcode::BMakeFun3 as u8 => {
                if let Some(desc) = self.module.make_funs.get(insn.imm_u32() as usize)
                    && desc.env.len() <= 6
                {
                    self.inline_fast_ops += 1;
                    let env_ops: Vec<Op16> = desc.env.to_vec();
                    let env_len = env_ops.len();
                    let lam_idx = desc.lambda_idx;
                    let (slot_ptr, old_top) = self.emit_young_bump_alloc(bx, (2 + env_len) as u32);
                    let has_cs = bx.ins().load(
                        types::I32,
                        MemFlags::trusted(),
                        self.val_ctx,
                        OFF_CTX_HAS_CODE_SERVER,
                    );
                    let cs_cond = bx.ins().icmp_imm(IntCC::NotEqual, has_cs, 0);
                    let hdr_id = bx.ins().iconst(
                        types::I64,
                        RawWord::closure_header(env_len, CLOSURE_FLAG_HAS_MOD_ID).0 as i64,
                    );
                    let hdr_atom = bx
                        .ins()
                        .iconst(types::I64, RawWord::closure_header(env_len, 0).0 as i64);
                    let hdr_val = bx.ins().select(cs_cond, hdr_id, hdr_atom);

                    // The generation's funs name its runtime fun entry (`JitTurnCtx::fun_entry_id`).
                    let feid32 = self.load_cur_fun_entry_id32(bx);
                    let feid64 = bx.ins().uextend(types::I64, feid32);
                    let packed_id = bx.ins().bor_imm(feid64, ((lam_idx as u64) << 32) as i64);
                    let packed_atom = bx.ins().iconst(
                        types::I64,
                        ((self.module.name_atom as u64) | ((lam_idx as u64) << 32)) as i64,
                    );
                    let packed_val = bx.ins().select(cs_cond, packed_id, packed_atom);

                    bx.ins().store(MemFlags::trusted(), hdr_val, slot_ptr, 0);
                    bx.ins().store(MemFlags::trusted(), packed_val, slot_ptr, 8);
                    for (i, env_op) in env_ops.into_iter().enumerate() {
                        let ev = self.read_op16(bx, env_op);
                        bx.ins()
                            .store(MemFlags::trusted(), ev, slot_ptr, ((2 + i) * 8) as i32);
                    }
                    let shifted = bx.ins().ishl_imm(old_top, 5);
                    let fun_w = bx.ins().bor_imm(shifted, TAG_BOXED as i64);
                    self.write_reg16(bx, insn.reg_a16(), fun_w);
                    false
                } else {
                    let a = bx.ins().iconst(types::I64, pc as i64);
                    let b = bx.ins().iconst(types::I64, insn.0 as i64);
                    let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                    self.emit_check_sentinel(bx, r, None);
                    false
                }
            }
            x if x == Opcode::BCallFun as u8 => {
                let call_arity = insn.flags_u8() as usize;
                let matching_lams: Vec<(usize, u16, u32)> = self
                    .module
                    .lambdas
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| {
                        (l.arity as usize) == call_arity
                            && (l.num_free as usize) <= 6
                            && call_arity + (l.num_free as usize) <= MAX_X_REGS
                            && self.in_range(l.entry_pc)
                    })
                    .map(|(idx, l)| (idx, l.num_free, l.entry_pc))
                    .collect();

                if !matching_lams.is_empty()
                    && matching_lams.len() <= 12
                    && dreamvm_core_exec::beam_ops::tail_dealloc_after_call_fun(self.module, pc)
                        .is_none()
                {
                    self.inline_fast_ops += 1;
                    let fun_w = self.read_op16(bx, insn.op_a16());
                    let slow_blk = bx.create_block();
                    let cont_blk = bx.create_block();

                    let tag = bx.ins().band_imm(fun_w, TAG_MASK as i64);
                    let is_box = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_BOXED as i64);
                    let low5 = bx.ins().band_imm(fun_w, 0x1F);
                    let not_det = bx.ins().icmp_imm(
                        IntCC::NotEqual,
                        low5,
                        ((SPACE_DETACHED as i64) << 3) | (TAG_BOXED as i64),
                    );
                    let ok_ptr = bx.ins().band(is_box, not_det);
                    let hdr_blk = bx.create_block();
                    bx.ins().brif(ok_ptr, hdr_blk, &[], slow_blk, &[]);

                    bx.switch_to_block(hdr_blk);
                    let cls_ptr = self.resolve_direct_ptr(bx, fun_w);
                    let hdr = bx.ins().load(types::I64, MemFlags::trusted(), cls_ptr, 0);
                    let packed = bx.ins().load(types::I64, MemFlags::trusted(), cls_ptr, 8);
                    let low15 = bx.ins().band_imm(hdr, 0x7FFF);
                    let exp_low15 = ((CLOSURE_FLAG_HAS_MOD_ID as i64) << 7) | (HDR_CLOSURE as i64);
                    let is_mod_cls = bx.ins().icmp_imm(IntCC::Equal, low15, exp_low15);

                    // A fun of this code's entry runs this code when this generation is
                    // the one its entry runs (`JitModView::fun_generation`).
                    let entry32 = self.load_cur_fun_entry_id32(bx);
                    let entry64 = bx.ins().uextend(types::I64, entry32);
                    let cls_mod32 = bx.ins().ireduce(types::I32, packed);
                    let same_entry = bx.ins().icmp(IntCC::Equal, cls_mod32, entry32);
                    let views_len = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        self.val_ctx,
                        OFF_CTX_MOD_VIEWS_LEN,
                    );
                    let in_views = bx.ins().icmp(IntCC::UnsignedLessThan, entry64, views_len);
                    let ok_entry = bx.ins().band(is_mod_cls, same_entry);
                    let ok_entry = bx.ins().band(ok_entry, in_views);
                    let generation_blk = bx.create_block();
                    let lam_check_blk = bx.create_block();
                    bx.ins().brif(ok_entry, generation_blk, &[], slow_blk, &[]);

                    bx.switch_to_block(generation_blk);
                    let views_base = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        self.val_ctx,
                        OFF_CTX_MOD_VIEWS_PTR,
                    );
                    let view_off = bx.ins().imul_imm(entry64, SIZE_JIT_MOD_VIEW as i64);
                    let view_ptr = bx.ins().iadd(views_base, view_off);
                    let generation = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        view_ptr,
                        OFF_MV_FUN_GENERATION,
                    );
                    let cur_mod32 = bx.ins().load(
                        types::I32,
                        MemFlags::trusted(),
                        self.val_ctx,
                        OFF_CTX_ACTIVE_MOD_ID,
                    );
                    let cur_mod64 = bx.ins().uextend(types::I64, cur_mod32);
                    let runs_here = bx.ins().icmp(IntCC::Equal, generation, cur_mod64);
                    bx.ins().brif(runs_here, lam_check_blk, &[], slow_blk, &[]);

                    bx.switch_to_block(lam_check_blk);
                    let env_len64 = bx.ins().ushr_imm(hdr, 15);
                    let lam_idx64 = bx.ins().ushr_imm(packed, 32);

                    for (lam_idx, num_free, entry_pc) in matching_lams {
                        let m_idx = bx.ins().icmp_imm(IntCC::Equal, lam_idx64, lam_idx as i64);
                        let m_env = bx.ins().icmp_imm(IntCC::Equal, env_len64, num_free as i64);
                        let hit = bx.ins().band(m_idx, m_env);
                        let hit_blk = bx.create_block();
                        let next_blk = bx.create_block();
                        bx.ins().brif(hit, hit_blk, &[], next_blk, &[]);

                        bx.switch_to_block(hit_blk);
                        for i in 0..(num_free as usize) {
                            let ev = bx.ins().load(
                                types::I64,
                                MemFlags::trusted(),
                                cls_ptr,
                                ((2 + i) * 8) as i32,
                            );
                            self.write_x(bx, call_arity + i, ev);
                        }
                        self.emit_push_beam_frame_inline(bx, (pc + 1) as u32);
                        let tblk = self.target_block(entry_pc);
                        self.emit_reds_step_and_jump(bx, entry_pc, tblk);

                        bx.switch_to_block(next_blk);
                    }
                    bx.ins().jump(slow_blk, &[]);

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
            x if x == Opcode::BCatch as u8 || x == Opcode::BTry as u8 => {
                self.inline_fast_ops += 1;
                let kind_byte = if x == Opcode::BCatch as u8 {
                    CatchKind::LegacyCatch as u8
                } else {
                    CatchKind::StructuredTry as u8
                };
                let y_idx = insn.a16() as usize;
                let handler_pc = insn.imm_u32();
                let kd = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_CATCH_DEPTH,
                );
                let kcap = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_CATCH_FRAMES_CAP,
                );
                let has_slack = bx.ins().icmp(IntCC::UnsignedLessThan, kd, kcap);
                let fast_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(has_slack, fast_blk, &[], slow_blk, &[]);

                bx.switch_to_block(fast_blk);
                let cv = bx.ins().iconst(types::I64, CATCH_VAL_RAW as i64);
                self.write_y(bx, y_idx, cv);
                let kf_base = bx.ins().load(
                    types::I64,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_CATCH_FRAMES_PTR,
                );
                let kd64 = bx.ins().uextend(types::I64, kd);
                let kf_off = bx.ins().imul_imm(kd64, SIZE_CATCH_FRAME);
                let kf_ptr = bx.ins().iadd(kf_base, kf_off);
                let kind8 = bx.ins().iconst(types::I8, kind_byte as i64);
                let cur_mod = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_ACTIVE_MOD_ID,
                );
                let hpc32 = bx.ins().iconst(types::I32, handler_pc as i64);
                let cdepth = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_CALL_DEPTH,
                );
                let ydepth = bx.use_var(self.var_y_top);
                bx.ins()
                    .store(MemFlags::trusted(), kind8, kf_ptr, OFF_KF_KIND);
                bx.ins()
                    .store(MemFlags::trusted(), cur_mod, kf_ptr, OFF_KF_MOD_ID);
                bx.ins()
                    .store(MemFlags::trusted(), hpc32, kf_ptr, OFF_KF_HANDLER_PC);
                bx.ins()
                    .store(MemFlags::trusted(), cdepth, kf_ptr, OFF_KF_CALL_DEPTH);
                bx.ins()
                    .store(MemFlags::trusted(), ydepth, kf_ptr, OFF_KF_Y_STACK_DEPTH);
                let next_kd = bx.ins().iadd_imm(kd, 1);
                bx.ins().store(
                    MemFlags::trusted(),
                    next_kd,
                    self.val_ctx,
                    OFF_CTX_CATCH_DEPTH,
                );
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(slow_blk);
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::BTryEnd as u8 || x == Opcode::BTryCase as u8 => {
                self.inline_fast_ops += 1;
                let kd = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_CATCH_DEPTH,
                );
                let nz = bx.ins().icmp_imm(IntCC::NotEqual, kd, 0);
                let dec = bx.ins().iadd_imm(kd, -1);
                let new_kd = bx.ins().select(nz, dec, kd);
                bx.ins().store(
                    MemFlags::trusted(),
                    new_kd,
                    self.val_ctx,
                    OFF_CTX_CATCH_DEPTH,
                );
                let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                self.write_y(bx, insn.a16() as usize, nil_v);
                if x == Opcode::BTryCase as u8 {
                    let x3 = self.read_x(bx, 3);
                    self.write_x(bx, 0, x3);
                }
                false
            }
            x if x == Opcode::BCatchEnd as u8 => {
                self.inline_fast_ops += 1;
                let x0 = self.read_x(bx, 0);
                let is_exc = bx.ins().icmp_imm(IntCC::Equal, x0, NON_VALUE_RAW as i64);
                let fast_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(is_exc, slow_blk, &[], fast_blk, &[]);

                bx.switch_to_block(fast_blk);
                let kd = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_ctx,
                    OFF_CTX_CATCH_DEPTH,
                );
                let nz = bx.ins().icmp_imm(IntCC::NotEqual, kd, 0);
                let dec = bx.ins().iadd_imm(kd, -1);
                let new_kd = bx.ins().select(nz, dec, kd);
                bx.ins().store(
                    MemFlags::trusted(),
                    new_kd,
                    self.val_ctx,
                    OFF_CTX_CATCH_DEPTH,
                );
                let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                self.write_y(bx, insn.a16() as usize, nil_v);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(slow_blk);
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::BBuildStacktrace as u8 => {
                self.inline_fast_ops += 1;
                let raw = self.read_x(bx, 0);
                let is_nil = bx.ins().icmp_imm(IntCC::Equal, raw, NIL_RAW as i64);
                let tag = bx.ins().band_imm(raw, TAG_MASK as i64);
                let is_cons = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_CONS as i64);
                let already_list = bx.ins().bor(is_nil, is_cons);
                let check_tup_blk = bx.create_block();
                let tup_load_blk = bx.create_block();
                let nil_blk = bx.create_block();
                let done_blk = bx.create_block();
                bx.ins()
                    .brif(already_list, done_blk, &[], check_tup_blk, &[]);

                bx.switch_to_block(check_tup_blk);
                let is_tup = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_TUPLE as i64);
                bx.ins().brif(is_tup, tup_load_blk, &[], nil_blk, &[]);

                bx.switch_to_block(tup_load_blk);
                let ptr = self.resolve_direct_ptr(bx, raw);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                let e1 = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 8);
                let ok_h = bx
                    .ins()
                    .icmp_imm(IntCC::Equal, hdr, RawWord::tuple_header(3).0 as i64);
                let ok_c = bx.ins().icmp_imm(IntCC::Equal, e1, CATCH_VAL_RAW as i64);
                let ok_tr = bx.ins().band(ok_h, ok_c);
                let set_e3_blk = bx.create_block();
                bx.ins().brif(ok_tr, set_e3_blk, &[], nil_blk, &[]);

                // Built frames are the list; raw ones are built by the helper.
                bx.switch_to_block(set_e3_blk);
                let e3 = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 24);
                let e3_nil = bx.ins().icmp_imm(IntCC::Equal, e3, NIL_RAW as i64);
                let e3_tag = bx.ins().band_imm(e3, TAG_MASK as i64);
                let e3_cons = bx.ins().icmp_imm(IntCC::Equal, e3_tag, TAG_CONS as i64);
                let e3_list = bx.ins().bor(e3_nil, e3_cons);
                let list_blk = bx.create_block();
                let build_blk = bx.create_block();
                bx.ins().brif(e3_list, list_blk, &[], build_blk, &[]);

                bx.switch_to_block(list_blk);
                self.write_x(bx, 0, e3);
                bx.ins().jump(done_blk, &[]);

                bx.switch_to_block(build_blk);
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(done_blk, &[]);

                bx.switch_to_block(nil_blk);
                let nil_v = bx.ins().iconst(types::I64, NIL_RAW as i64);
                self.write_x(bx, 0, nil_v);
                bx.ins().jump(done_blk, &[]);

                bx.switch_to_block(done_blk);
                false
            }
            x if x == Opcode::BsStartMatch as u8 => {
                self.emit_inline_bs_start_match(bx, pc, insn, false)
            }
            x if x == Opcode::BBsStartMatch4 as u8 => {
                self.emit_inline_bs_start_match(bx, pc, insn, true)
            }
            x if x == Opcode::BsGetU8 as u8 => self.emit_inline_bs_get_int(bx, pc, insn, 8, false),
            x if x == Opcode::BsGetU16Be as u8 => {
                self.emit_inline_bs_get_int(bx, pc, insn, 16, false)
            }
            x if x == Opcode::BsGetU32Be as u8 => {
                self.emit_inline_bs_get_int(bx, pc, insn, 32, false)
            }
            x if x == Opcode::BBsGetU8 as u8 => self.emit_inline_bs_get_int(bx, pc, insn, 8, true),
            x if x == Opcode::BBsGetU16Be as u8 => {
                self.emit_inline_bs_get_int(bx, pc, insn, 16, true)
            }
            x if x == Opcode::BBsGetU32Be as u8 => {
                self.emit_inline_bs_get_int(bx, pc, insn, 32, true)
            }
            x if x == Opcode::BsGetBinaryReg as u8 => {
                self.emit_inline_bs_get_binary(bx, pc, insn, false)
            }
            x if x == Opcode::BBsGetBinary as u8 => {
                self.emit_inline_bs_get_binary(bx, pc, insn, true)
            }
            x if x == Opcode::BBsGetPos as u8 => {
                self.inline_fast_ops += 1;
                let mc = self.read_op16(bx, insn.op_b16());
                let low5 = bx.ins().band_imm(mc, 0x17);
                let is_yo = bx.ins().icmp_imm(IntCC::Equal, low5, TAG_BOXED as i64);
                let hdr_blk = bx.create_block();
                let ok_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(is_yo, hdr_blk, &[], slow_blk, &[]);

                bx.switch_to_block(hdr_blk);
                let ptr = self.resolve_direct_ptr(bx, mc);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                let is_mc = bx.ins().icmp_imm(IntCC::Equal, hdr, HDR_MATCH_CTX as i64);
                bx.ins().brif(is_mc, ok_blk, &[], slow_blk, &[]);

                bx.switch_to_block(ok_blk);
                let bit_off = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 16);
                let shifted = bx.ins().ishl_imm(bit_off, 3);
                let sm = bx.ins().bor_imm(shifted, TAG_SMALL as i64);
                self.write_reg16(bx, insn.reg_a16(), sm);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(slow_blk);
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                self.set_reg16_small(insn.reg_a16(), true);
                false
            }
            x if x == Opcode::BBsSetPos as u8 => {
                self.inline_fast_ops += 1;
                let mc = self.read_op16(bx, insn.op_b16());
                let pos = self.read_op16(bx, insn.op_c16());
                let low5 = bx.ins().band_imm(mc, 0x17);
                let is_yo = bx.ins().icmp_imm(IntCC::Equal, low5, TAG_BOXED as i64);
                let p_tag = bx.ins().band_imm(pos, TAG_MASK as i64);
                let is_sm = bx.ins().icmp_imm(IntCC::Equal, p_tag, TAG_SMALL as i64);
                let non_neg = bx.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, pos, 0);
                let ok1 = bx.ins().band(is_yo, is_sm);
                let ok2 = bx.ins().band(ok1, non_neg);
                let hdr_blk = bx.create_block();
                let set_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let cont_blk = bx.create_block();
                bx.ins().brif(ok2, hdr_blk, &[], slow_blk, &[]);

                bx.switch_to_block(hdr_blk);
                let ptr = self.resolve_direct_ptr(bx, mc);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                let is_mc = bx.ins().icmp_imm(IntCC::Equal, hdr, HDR_MATCH_CTX as i64);
                bx.ins().brif(is_mc, set_blk, &[], slow_blk, &[]);

                bx.switch_to_block(set_blk);
                let new_off = bx.ins().ushr_imm(pos, 3);
                bx.ins().store(MemFlags::trusted(), new_off, ptr, 16);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(slow_blk);
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(cont_blk, &[]);

                bx.switch_to_block(cont_blk);
                false
            }
            x if x == Opcode::BsJumpIfTailZero as u8 => {
                self.inline_fast_ops += 1;
                let mc = self.read_x(bx, insn.a());
                let low5 = bx.ins().band_imm(mc, 0x17);
                let is_yo = bx.ins().icmp_imm(IntCC::Equal, low5, TAG_BOXED as i64);
                let hdr_blk = bx.create_block();
                let cmp_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let fall_blk = self.target_block((pc + 1) as u32);
                bx.ins().brif(is_yo, hdr_blk, &[], slow_blk, &[]);

                bx.switch_to_block(hdr_blk);
                let ptr = self.resolve_direct_ptr(bx, mc);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                let is_mc = bx.ins().icmp_imm(IntCC::Equal, hdr, HDR_MATCH_CTX as i64);
                bx.ins().brif(is_mc, cmp_blk, &[], slow_blk, &[]);

                bx.switch_to_block(cmp_blk);
                let bit_off = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 16);
                let bit_lim = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 24);
                let not_empty = bx.ins().icmp(IntCC::NotEqual, bit_off, bit_lim);
                self.emit_branch_with_backedge_check(bx, not_empty, pc, fall_blk, insn.imm_u32());

                bx.switch_to_block(slow_blk);
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(fall_blk, &[]);
                true
            }
            x if x == Opcode::BBsTestTail as u8 => {
                let Some(&desc) = self.module.bs_tails.get(insn.imm_u32() as usize) else {
                    bx.ins().jump(self.fault_bad_insn_blk, &[]);
                    return true;
                };
                self.inline_fast_ops += 1;
                let mc = self.read_op16(bx, desc.ctx);
                let low5 = bx.ins().band_imm(mc, 0x17);
                let is_yo = bx.ins().icmp_imm(IntCC::Equal, low5, TAG_BOXED as i64);
                let hdr_blk = bx.create_block();
                let cmp_blk = bx.create_block();
                let slow_blk = bx.create_block();
                let pass_blk = self.target_block((pc + 1) as u32);
                bx.ins().brif(is_yo, hdr_blk, &[], slow_blk, &[]);

                bx.switch_to_block(hdr_blk);
                let ptr = self.resolve_direct_ptr(bx, mc);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                let is_mc = bx.ins().icmp_imm(IntCC::Equal, hdr, HDR_MATCH_CTX as i64);
                bx.ins().brif(is_mc, cmp_blk, &[], slow_blk, &[]);

                bx.switch_to_block(cmp_blk);
                let bit_off = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 16);
                let bit_lim = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 24);
                let rem = bx.ins().isub(bit_lim, bit_off);
                let bits_c = bx.ins().iconst(types::I64, desc.bits as i64);
                let ok = if desc.exact {
                    bx.ins().icmp(IntCC::Equal, rem, bits_c)
                } else {
                    let ge = bx
                        .ins()
                        .icmp(IntCC::UnsignedGreaterThanOrEqual, rem, bits_c);
                    if desc.unit > 1 {
                        let rem_after = bx.ins().isub(rem, bits_c);
                        let div_ok = if desc.unit.is_power_of_two() {
                            let m = bx.ins().band_imm(rem_after, (desc.unit - 1) as i64);
                            bx.ins().icmp_imm(IntCC::Equal, m, 0)
                        } else {
                            let m = bx.ins().urem_imm(rem_after, desc.unit as i64);
                            bx.ins().icmp_imm(IntCC::Equal, m, 0)
                        };
                        bx.ins().band(ge, div_ok)
                    } else {
                        ge
                    }
                };
                self.emit_branch_with_backedge_check(bx, ok, pc, pass_blk, desc.fail_pc);

                bx.switch_to_block(slow_blk);
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, insn.0 as i64);
                let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
                self.emit_check_sentinel(bx, r, None);
                bx.ins().jump(pass_blk, &[]);
                true
            }
            x if x == Opcode::BBsGeneral as u8 => {
                let skip_info = self
                    .module
                    .bs_generals
                    .get(insn.imm_u32() as usize)
                    .and_then(|d| {
                        if let BsGeneralOp::Skip {
                            ctx,
                            size_units,
                            unit,
                        } = d.op
                        {
                            Some((d.fail_pc, ctx, size_units, unit))
                        } else {
                            None
                        }
                    });
                if let Some((fail_pc, ctx_op, size_op, unit)) = skip_info {
                    self.inline_fast_ops += 1;
                    let mc = self.read_op16(bx, ctx_op);
                    let sz_w = self.read_op16(bx, size_op);
                    let low5 = bx.ins().band_imm(mc, 0x17);
                    let is_yo = bx.ins().icmp_imm(IntCC::Equal, low5, TAG_BOXED as i64);
                    let non_neg = bx.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, sz_w, 0);
                    let sane_cap =
                        bx.ins()
                            .icmp_imm(IntCC::UnsignedLessThanOrEqual, sz_w, 1i64 << 48);
                    let sz_range_ok = bx.ins().band(non_neg, sane_cap);
                    let pre_ok = if self.op_is_known_small(size_op) {
                        bx.ins().band(is_yo, sz_range_ok)
                    } else {
                        let sz_tag = bx.ins().band_imm(sz_w, TAG_MASK as i64);
                        let is_sm = bx.ins().icmp_imm(IntCC::Equal, sz_tag, TAG_SMALL as i64);
                        let sz_ok = bx.ins().band(is_sm, sz_range_ok);
                        bx.ins().band(is_yo, sz_ok)
                    };
                    let hdr_blk = bx.create_block();
                    let skip_blk = bx.create_block();
                    let store_blk = bx.create_block();
                    let slow_blk = bx.create_block();
                    let cont_blk = bx.create_block();
                    bx.ins().brif(pre_ok, hdr_blk, &[], slow_blk, &[]);

                    bx.switch_to_block(hdr_blk);
                    let ptr = self.resolve_direct_ptr(bx, mc);
                    let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                    let is_mc = bx.ins().icmp_imm(IntCC::Equal, hdr, HDR_MATCH_CTX as i64);
                    bx.ins().brif(is_mc, skip_blk, &[], slow_blk, &[]);

                    bx.switch_to_block(skip_blk);
                    let skip_bits = if unit == 8 {
                        sz_w
                    } else if unit == 1 {
                        bx.ins().ushr_imm(sz_w, 3)
                    } else {
                        let sz_u = bx.ins().ushr_imm(sz_w, 3);
                        bx.ins().imul_imm(sz_u, unit as i64)
                    };
                    let bit_off = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 16);
                    let bit_lim = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 24);
                    let rem = bx.ins().isub(bit_lim, bit_off);
                    let fits = bx
                        .ins()
                        .icmp(IntCC::UnsignedGreaterThanOrEqual, rem, skip_bits);
                    if fail_pc != NO_FAIL_PC {
                        self.emit_branch_with_backedge_check(bx, fits, pc, store_blk, fail_pc);
                    } else {
                        bx.ins().brif(fits, store_blk, &[], slow_blk, &[]);
                    }

                    bx.switch_to_block(store_blk);
                    let new_off = bx.ins().iadd(bit_off, skip_bits);
                    bx.ins().store(MemFlags::trusted(), new_off, ptr, 16);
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
            // ================================================================
            // Selective-Receive & Marker Fast Path (`BRecvMarker` / `BLoopRec` / `BLoopRecEnd` / `BRemoveMessage`)
            // ================================================================
            x if x == Opcode::BRecvMarker as u8 => {
                self.inline_fast_ops += 1;
                match insn.flags_u8() {
                    0 => {
                        let a = bx.ins().iconst(types::I64, 0);
                        let b = bx.ins().iconst(types::I64, 0);
                        let slot_w = self.emit_callout(bx, OFF_H_RECV_MARKER, a, b);
                        self.write_reg16(bx, insn.reg_a16(), slot_w);
                        self.set_reg16_small(insn.reg_a16(), true);
                        false
                    }
                    1 => {
                        let m_w = self.read_op16(bx, insn.op_a16());
                        let r_w = self.read_op16(bx, insn.op_b16());
                        let m_tag = bx.ins().band_imm(m_w, TAG_MASK as i64);
                        let is_sm = bx.ins().icmp_imm(IntCC::Equal, m_tag, TAG_SMALL as i64);
                        let non_neg = bx.ins().icmp_imm(IntCC::SignedGreaterThanOrEqual, m_w, 0);
                        let ok = bx.ins().band(is_sm, non_neg);
                        let call_blk = bx.create_block();
                        let cont_blk = bx.create_block();
                        bx.ins().brif(ok, call_blk, &[], cont_blk, &[]);

                        bx.switch_to_block(call_blk);
                        let slot_raw = bx.ins().ushr_imm(m_w, 3);
                        let slot2 = bx.ins().band_imm(slot_raw, 3);
                        let slot_sh = bx.ins().ishl_imm(slot2, 8);
                        let a = bx.ins().bor_imm(slot_sh, 1);
                        let _ = self.emit_callout(bx, OFF_H_RECV_MARKER, a, r_w);
                        bx.ins().jump(cont_blk, &[]);

                        bx.switch_to_block(cont_blk);
                        false
                    }
                    kind => {
                        let r_w = self.read_op16(bx, insn.op_a16());
                        let a = bx.ins().iconst(types::I64, if kind == 2 { 2 } else { 3 });
                        let _ = self.emit_callout(bx, OFF_H_RECV_MARKER, a, r_w);
                        false
                    }
                }
            }
            x if x == Opcode::BLoopRec as u8 => {
                self.inline_fast_ops += 1;
                let fail_pc = insn.imm_u32();
                let a = bx.ins().iconst(types::I64, pc as i64);
                let b = bx.ins().iconst(types::I64, 0);
                let r = self.emit_callout(bx, OFF_H_LOOP_REC, a, b);
                self.emit_check_sentinel(bx, r, Some(fail_pc));
                self.write_reg16(bx, insn.reg_a16(), r);
                false
            }
            x if x == Opcode::BLoopRecEnd as u8 => {
                self.inline_fast_ops += 1;
                self.block_verified_slack = 0;
                let cur = bx.ins().load(
                    types::I32,
                    MemFlags::trusted(),
                    self.val_actor,
                    OFF_ACTOR_SAVE_CURSOR,
                );
                let next = bx.ins().iadd_imm(cur, 1);
                let is_max = bx.ins().icmp_imm(IntCC::Equal, cur, -1);
                let sat = bx.ins().select(is_max, cur, next);
                bx.ins().store(
                    MemFlags::trusted(),
                    sat,
                    self.val_actor,
                    OFF_ACTOR_SAVE_CURSOR,
                );
                let target_pc = insn.imm_u32();
                let tblk = self.target_block(target_pc);
                self.emit_reds_step_and_jump(bx, target_pc, tblk);
                true
            }
            x if x == Opcode::BRemoveMessage as u8 => {
                self.inline_fast_ops += 1;
                let z = bx.ins().iconst(types::I64, 0);
                let _ = self.emit_callout(bx, OFF_H_REMOVE_MESSAGE, z, z);
                false
            }
            x if x == Opcode::BNop as u8 && insn.flags_u8() == 0 => {
                self.inline_fast_ops += 1;
                false
            }
            x if x == Opcode::BCoverageFunc as u8 || x == Opcode::BExecutableLine as u8 => {
                self.inline_fast_ops += 1;
                if self.frozen_atom_limit.is_none()
                    && let Some(cov) = self.module.coverage.as_deref()
                {
                    let counters = if x == Opcode::BCoverageFunc as u8 {
                        &cov.func_counters
                    } else {
                        &cov.line_counters
                    };
                    if let Some(slot_ref) = counters.get(insn.imm_u32() as usize) {
                        let addr_usize = core::ptr::from_ref(slot_ref) as usize;
                        let addr = bx.ins().iconst(types::I64, addr_usize as i64);
                        let one = bx.ins().iconst(types::I64, 1);
                        if insn.flags_u8() != 0 {
                            let _ = bx.ins().atomic_rmw(
                                types::I64,
                                MemFlags::trusted(),
                                cranelift_codegen::ir::AtomicRmwOp::Add,
                                addr,
                                one,
                            );
                        } else {
                            bx.ins().atomic_store(MemFlags::trusted(), one, addr);
                        }
                    }
                }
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

    fn emit_load_lit_shape_kt(&self, bx: &mut FunctionBuilder<'_>, shape_idx: usize) -> Value {
        let lits_base = self.load_cur_root_lits_ptr(bx);
        match self.lit_shapes[shape_idx].source {
            LitFlatMapKeySource::TupleRoot(root_idx) => {
                let byte_off = root_idx.saturating_mul(8);
                if let Ok(off32) = i32::try_from(byte_off) {
                    bx.ins()
                        .load(types::I64, MemFlags::trusted(), lits_base, off32)
                } else {
                    let addr = bx.ins().iadd_imm(lits_base, byte_off as i64);
                    bx.ins().load(types::I64, MemFlags::trusted(), addr, 0)
                }
            }
            LitFlatMapKeySource::FlatMapRoot(root_idx) => {
                let byte_off = root_idx.saturating_mul(8);
                let map_w = if let Ok(off32) = i32::try_from(byte_off) {
                    bx.ins()
                        .load(types::I64, MemFlags::trusted(), lits_base, off32)
                } else {
                    let addr = bx.ins().iadd_imm(lits_base, byte_off as i64);
                    bx.ins().load(types::I64, MemFlags::trusted(), addr, 0)
                };
                let map_ptr = self.resolve_direct_ptr(bx, map_w);
                bx.ins().load(types::I64, MemFlags::trusted(), map_ptr, 8)
            }
        }
    }

    fn emit_fconv_into_freg(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        pc: usize,
        insn: Insn,
        src_op: Op16,
        dst_fr: usize,
    ) {
        if src_op.kind() == Op16::KIND_X {
            let sidx = (src_op.payload_u16() as usize) & (MAX_X_REGS - 1);
            if sidx < 6
                && self.active_tier2.as_ref().is_some_and(|t2| {
                    ((t2.plan.float_mask | t2.plan.temp_float_mask) & (1u8 << sidx)) != 0
                })
            {
                let fv = bx.use_var(self.var_loop_f64[sidx]);
                self.def_freg(bx, dst_fr, fv);
                return;
            }
            if sidx < 6
                && let Some(cfr) = self.x_unboxed_fr[sidx]
            {
                let fv = bx.use_var(self.var_fr[cfr as usize]);
                self.def_freg(bx, dst_fr, fv);
                return;
            }
        }
        let src_ty = self.op_known_type(src_op);
        let src = self.read_op16(bx, src_op);
        if src_ty == KnownRegType::SmallI61 {
            let i_val = bx.ins().sshr_imm(src, 3);
            let f_sm = bx.ins().fcvt_from_sint(types::F64, i_val);
            self.def_freg(bx, dst_fr, f_sm);
            return;
        }
        if src_ty == KnownRegType::FiniteFloat {
            let obj_ptr = self.resolve_direct_ptr(bx, src);
            let f_box = bx.ins().load(types::F64, MemFlags::trusted(), obj_ptr, 8);
            self.def_freg(bx, dst_fr, f_box);
            return;
        }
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
        self.def_freg(bx, dst_fr, f_sm);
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
        self.def_freg(bx, dst_fr, f_box);
        bx.ins().jump(cont_blk, &[]);

        let mut post_x = self.known_x;
        let post_y = self.known_y;
        if insn.op_byte() == Opcode::BBifCall as u8 {
            let site = self.module.bif_sites[insn.imm_u32() as usize];
            if !site.dst.is_y() && site.dst.index() < TRACKED_X_REGS {
                post_x[site.dst.index()] = KnownRegType::Unknown;
            }
        }
        bx.switch_to_block(err_blk);
        let a = bx.ins().iconst(types::I64, pc as i64);
        let b = bx.ins().iconst(types::I64, insn.0 as i64);
        let r = self.emit_callout(bx, OFF_H_EXEC_COMPLEX, a, b);
        self.emit_check_sentinel(bx, r, None);
        if insn.op_byte() == Opcode::BBifCall as u8 {
            // `erlang:float(BigInt)` wrote an `HDR_FLOAT` word into `site.dst`; load it into `dst_fr`.
            let site = self.module.bif_sites[insn.imm_u32() as usize];
            let res_w = self.read_reg16(bx, site.dst);
            let res_ptr = self.resolve_direct_ptr(bx, res_w);
            let f_big = bx.ins().load(types::F64, MemFlags::trusted(), res_ptr, 8);
            self.def_freg(bx, dst_fr, f_big);
        } else {
            let fregs_base = bx.ins().load(
                types::I64,
                MemFlags::trusted(),
                self.val_ctx,
                OFF_CTX_FREGS_PTR,
            );
            let f_big = bx.ins().load(
                types::F64,
                MemFlags::trusted(),
                fregs_base,
                (dst_fr * 8) as i32,
            );
            self.def_freg(bx, dst_fr, f_big);
        }
        bx.ins().jump(cont_blk, &[]);

        bx.switch_to_block(cont_blk);
        self.known_x = post_x;
        self.known_y = post_y;
    }
}

/// Multi-module native JIT execution engine caching compiled `SealedNativeArtifact`s per
/// [`CodeModule`] instance and [`SandboxSurface`] (whole-module for `<= 512` insns, per function
/// for larger modules), publishing module and function entries with their compiled owner.
#[cfg(feature = "jit")]
pub struct JitEngine {
    compiler: Arc<JitCompiler>,
    sandbox_compilers: [Option<Arc<JitCompiler>>; 5],
    cache: CompiledCache,
}

/// [`CodeModule::instance_id`] and the surface its code was compiled for. Copies of a
/// [`CodeServer`] hold different instances under one `mod_id`.
#[cfg(feature = "jit")]
type CompiledKey = (u64, SandboxSurface);

/// The compiled units of a [`JitEngine`].
#[cfg(feature = "jit")]
struct CompiledCache {
    compiled_by_id: HashMap<CompiledKey, Arc<CompiledModule>>,
    compiled_funcs: HashMap<(u64, usize, SandboxSurface), Arc<CompiledModule>>,
    /// What each `mod_id` was last compiled as, for lookups by `mod_id`.
    latest: HashMap<u32, CompiledKey>,
    instances: crate::runtime::CachedInstances,
}

#[cfg(feature = "jit")]
impl CompiledCache {
    fn new() -> Self {
        Self {
            compiled_by_id: HashMap::new(),
            compiled_funcs: HashMap::new(),
            latest: HashMap::new(),
            instances: crate::runtime::CachedInstances::new(),
        }
    }

    fn insert_module(
        &mut self,
        mod_id: u32,
        module: &Arc<CodeModule>,
        compiled: Arc<CompiledModule>,
    ) {
        let key = (module.instance_id(), compiled.sandbox_surface);
        self.compiled_funcs
            .retain(|&(instance, _, surface), _| (instance, surface) != key);
        self.compiled_by_id.insert(key, compiled);
        self.inserted(mod_id, module, key);
    }

    fn insert_function(
        &mut self,
        mod_id: u32,
        module: &Arc<CodeModule>,
        func_idx: usize,
        compiled: Arc<CompiledModule>,
    ) {
        let key = (module.instance_id(), compiled.sandbox_surface);
        self.compiled_by_id.remove(&key);
        self.compiled_funcs
            .insert((key.0, func_idx, key.1), compiled);
        self.inserted(mod_id, module, key);
    }

    fn inserted(&mut self, mod_id: u32, module: &Arc<CodeModule>, key: CompiledKey) {
        self.latest.insert(mod_id, key);
        self.instances.insert(module);
        if self.instances.sweep() {
            let live = &self.instances;
            self.compiled_by_id.retain(|key, _| live.contains(key.0));
            self.compiled_funcs.retain(|key, _| live.contains(key.0));
            self.latest.retain(|_, key| live.contains(key.0));
        }
    }
}

#[cfg(feature = "jit")]
impl JitEngine {
    pub fn new(want_disasm: bool) -> Result<Self, JitCompileError> {
        Self::new_with_preemption(want_disasm, true)
    }

    pub fn new_with_preemption(
        want_disasm: bool,
        preemption_enabled: bool,
    ) -> Result<Self, JitCompileError> {
        Self::new_with_sandbox(
            want_disasm,
            preemption_enabled,
            dreamvm_core_code::SandboxSurface::TrustedNode,
        )
    }

    /// Creates a [`JitEngine`] with explicit preemption mode and [`dreamvm_core_code::SandboxSurface`].
    pub fn new_with_sandbox(
        want_disasm: bool,
        preemption_enabled: bool,
        sandbox_surface: dreamvm_core_code::SandboxSurface,
    ) -> Result<Self, JitCompileError> {
        Ok(Self {
            compiler: Arc::new(
                JitCompiler::new_host_with_preemption(want_disasm, preemption_enabled)?
                    .with_sandbox_surface(sandbox_surface),
            ),
            sandbox_compilers: [None, None, None, None, None],
            cache: CompiledCache::new(),
        })
    }

    #[must_use]
    pub fn with_sandbox_surface(mut self, surface: dreamvm_core_code::SandboxSurface) -> Self {
        let mut inner = JitCompiler::new_host_with_preemption(
            self.compiler.want_disasm,
            self.compiler.preemption_enabled,
        )
        .unwrap_or_else(|_| panic!("host ISA initialized"))
        .with_sandbox_surface(surface);
        if let Some(p) = &self.compiler.perf_profiler {
            inner.set_perf_profiler(Arc::clone(p));
        }
        self.compiler = Arc::new(inner);
        self
    }

    #[inline]
    #[must_use]
    pub fn sandbox_surface(&self) -> dreamvm_core_code::SandboxSurface {
        self.compiler.sandbox_surface()
    }

    fn compiler_for_surface(
        &mut self,
        surface: dreamvm_core_code::SandboxSurface,
    ) -> Result<Arc<JitCompiler>, JitCompileError> {
        let eff = match (surface as u8).min(self.compiler.sandbox_surface() as u8) {
            v if v == self.compiler.sandbox_surface() as u8 => {
                return Ok(Arc::clone(&self.compiler));
            }
            v => dreamvm_core_code::SandboxSurface::from_u8(v)
                .unwrap_or(dreamvm_core_code::SandboxSurface::PureScript),
        };
        let slot = &mut self.sandbox_compilers[eff as usize];
        if let Some(c) = slot {
            return Ok(Arc::clone(c));
        }
        let mut c = JitCompiler::new_host_with_preemption(
            self.compiler.want_disasm,
            self.compiler.preemption_enabled,
        )?
        .with_sandbox_surface(eff);
        if let Some(p) = &self.compiler.perf_profiler {
            c.set_perf_profiler(Arc::clone(p));
        }
        let arc = Arc::new(c);
        *slot = Some(Arc::clone(&arc));
        Ok(arc)
    }

    #[inline]
    #[must_use]
    pub fn preemption_enabled(&self) -> bool {
        self.compiler.preemption_enabled()
    }

    pub fn with_perf_profiler(
        want_disasm: bool,
        profiler: Arc<Mutex<crate::perf_jit::PerfJitProfiler>>,
    ) -> Result<Self, JitCompileError> {
        Ok(Self {
            compiler: Arc::new(JitCompiler::new_host(want_disasm)?.with_perf_profiler(profiler)),
            sandbox_compilers: [None, None, None, None, None],
            cache: CompiledCache::new(),
        })
    }

    /// Registers a pre-linked Tier-1 `.text` AOT [`StaticNativeArtifact`] for `mod_id` after
    /// verifying `module.aot_key() == expected_aot_key` (`0` runtime JIT compilations).
    pub fn register_static_aot(
        &mut self,
        code_server: &CodeServer,
        mod_id: u32,
        expected_aot_key: [u8; 32],
        artifact: StaticNativeArtifact,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        let eff_surface = dreamvm_core_code::SandboxSurface::from_u8(
            (code_server.sandbox_surface() as u8).min(self.compiler.sandbox_surface() as u8),
        )
        .unwrap_or(dreamvm_core_code::SandboxSurface::PureScript);
        if (artifact.sandbox_surface() as u8) > (eff_surface as u8) {
            return Err(JitCompileError::CodegenError(format!(
                "static AOT artifact surface {:?} exceeds active sandbox surface {eff_surface:?}",
                artifact.sandbox_surface()
            )));
        }
        let module = code_server
            .get_arc_by_id(mod_id)
            .ok_or_else(|| JitCompileError::CodegenError(format!("unknown mod_id {mod_id}")))?;
        if code_server.coverage_mode() != dreamvm_core_code::CoverageMode::None {
            return Err(JitCompileError::NotAdmitted {
                insns: module.insns.len(),
            });
        }
        let compiled = bind_static_aot_module(module, expected_aot_key, artifact)?;
        self.cache
            .insert_module(mod_id, module, Arc::clone(&compiled));
        Ok(compiled)
    }

    pub fn get_or_compile(
        &mut self,
        code_server: &CodeServer,
        mod_id: u32,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        self.get_or_compile_with_atoms(code_server, mod_id, None)
    }

    pub fn get_or_compile_with_atoms(
        &mut self,
        code_server: &CodeServer,
        mod_id: u32,
        atoms: Option<&AtomTable>,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        let module = code_server
            .get_arc_by_id(mod_id)
            .ok_or_else(|| JitCompileError::CodegenError(format!("unknown mod_id {mod_id}")))?;
        let epoch = module.jit_epoch();
        let lits = code_server.global_literals();
        let compiler = self.compiler_for_surface(code_server.sandbox_surface())?;
        self.get_or_compile_module_with(mod_id, module, epoch, &compiler, atoms, Some(&lits))
    }

    /// Compiles a single BEAM function `func_idx` of `mod_id` and publishes its RX entry pointer
    /// into `CodeModule::func_jit_slots[func_idx]`.
    pub fn get_or_compile_function(
        &mut self,
        code_server: &CodeServer,
        mod_id: u32,
        func_idx: usize,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        self.get_or_compile_function_with_atoms(code_server, mod_id, func_idx, None)
    }

    pub fn get_or_compile_function_with_atoms(
        &mut self,
        code_server: &CodeServer,
        mod_id: u32,
        func_idx: usize,
        atoms: Option<&AtomTable>,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        let module = code_server
            .get_arc_by_id(mod_id)
            .ok_or_else(|| JitCompileError::CodegenError(format!("unknown mod_id {mod_id}")))?;
        let epoch = module.jit_epoch();
        let lits = code_server.global_literals();
        let compiler = self.compiler_for_surface(code_server.sandbox_surface())?;
        self.get_or_compile_func_module_with(
            mod_id,
            module,
            epoch,
            func_idx,
            &compiler,
            atoms,
            Some(&lits),
        )
    }

    /// Compiles the appropriate unit covering `pc` (whole-module for `<= 512` insns or any module
    /// already published whole-module, or the enclosing BEAM function for larger modules and
    /// modules already published by function).
    pub fn get_or_compile_for_pc(
        &mut self,
        code_server: &CodeServer,
        mod_id: u32,
        pc: u32,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        self.get_or_compile_for_pc_with_atoms(code_server, mod_id, pc, None)
    }

    pub fn get_or_compile_for_pc_with_atoms(
        &mut self,
        code_server: &CodeServer,
        mod_id: u32,
        pc: u32,
        atoms: Option<&AtomTable>,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        let module = code_server
            .get_arc_by_id(mod_id)
            .ok_or_else(|| JitCompileError::CodegenError(format!("unknown mod_id {mod_id}")))?;
        let epoch = module.jit_epoch();
        let lits = code_server.global_literals();
        let compiler = self.compiler_for_surface(code_server.sandbox_surface())?;
        let func_idx = module.func_slot_index_containing_pc(pc);
        let is_split = module.whole_module_claim(core::sync::atomic::Ordering::Acquire)
            == dreamvm_core_code::WHOLE_MODULE_SPLIT;
        if (module.uses_whole_module_jit() && !is_split)
            || module.module_rx_entry(core::sync::atomic::Ordering::Acquire) != 0
        {
            match self.get_or_compile_module_with(
                mod_id,
                module,
                epoch,
                &compiler,
                atoms,
                Some(&lits),
            ) {
                // A function can have been published first.
                Err(JitCompileError::NotPublished) => self
                    .published_unit(mod_id, module, func_idx, compiler.sandbox_surface())
                    .ok_or(JitCompileError::NotPublished),
                compiled => compiled,
            }
        } else {
            let func_idx = func_idx.ok_or(JitCompileError::NotAdmitted { insns: 0 })?;
            self.get_or_compile_func_module_with(
                mod_id,
                module,
                epoch,
                func_idx,
                &compiler,
                atoms,
                Some(&lits),
            )
        }
    }

    /// The native code a turn enters at `pc`, compiled if needed, or `None` to interpret.
    fn code_to_enter(
        &mut self,
        code_server: &CodeServer,
        mod_id: u32,
        pc: u32,
        atoms: &AtomTable,
    ) -> Result<Option<Arc<CompiledModule>>, JitCompileError> {
        match self.get_or_compile_for_pc_with_atoms(code_server, mod_id, pc, Some(atoms)) {
            Ok(code) => Ok(Some(code)),
            Err(e) if e.leaves_interpreted() => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Compiles `module` (registered as `mod_id`) as a whole-module unit unless already compiled
    /// for this exact `CodeModule`, and publishes its native entry so interpreter turns switch to it.
    /// `epoch` is the module's from before `compiler` was chosen for its surface.
    fn get_or_compile_module_with(
        &mut self,
        mod_id: u32,
        module: &Arc<CodeModule>,
        epoch: u32,
        compiler: &JitCompiler,
        atoms: Option<&AtomTable>,
        literal_words: Option<&[RawWord]>,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        let surface = compiler.sandbox_surface();
        if let Some(existing) = self.published_unit(mod_id, module, None, surface) {
            return Ok(existing);
        }
        if module.insns.len() > JIT_FUNC_INSN_LIMIT || !module.debug_line_sites.is_empty() {
            return Err(JitCompileError::NotAdmitted {
                insns: module.insns.len(),
            });
        }
        if !module.accepts_jit_code(None) {
            return Err(JitCompileError::NotPublished);
        }
        let compiled = compiler.compile_module_with_context(module, atoms, literal_words)?;
        self.publish_unit(mod_id, module, epoch, None, compiled)
    }

    /// The code `module` runs for the whole module, or else for function `func_idx`, if it
    /// can be entered on `surface`. Caches what it finds.
    fn published_unit(
        &mut self,
        mod_id: u32,
        module: &Arc<CodeModule>,
        func_idx: Option<usize>,
        surface: SandboxSurface,
    ) -> Option<Arc<CompiledModule>> {
        if let Some(code) = crate::runtime::published_module(module) {
            if !code.runs_on(surface) {
                return None;
            }
            self.cache.insert_module(mod_id, module, Arc::clone(&code));
            return Some(code);
        }
        let func_idx = func_idx?;
        let owner = Arc::clone(module.func_jit_keepalive(func_idx)?);
        let code = owner.downcast::<CompiledModule>().ok()?;
        if !code.runs_on(surface) {
            return None;
        }
        self.cache
            .insert_function(mod_id, module, func_idx, Arc::clone(&code));
        Some(code)
    }

    /// Publishes the code `compiled` from `module` at `epoch`, for the whole module or for
    /// function `func_idx`, and returns what the module runs now: code that was published
    /// first stays. Code the module did not take is dropped, so it is never entered.
    fn publish_unit(
        &mut self,
        mod_id: u32,
        module: &Arc<CodeModule>,
        epoch: u32,
        func_idx: Option<usize>,
        compiled: CompiledModule,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        let compiled = Arc::new(compiled);
        match func_idx {
            None => compiled.publish_module(module, epoch)?,
            Some(func_idx) => compiled.publish_function(module, epoch, func_idx)?,
        };
        self.published_unit(mod_id, module, func_idx, compiled.sandbox_surface)
            .ok_or(JitCompileError::NotPublished)
    }

    #[allow(clippy::too_many_arguments)]
    fn get_or_compile_func_module_with(
        &mut self,
        mod_id: u32,
        module: &Arc<CodeModule>,
        epoch: u32,
        func_idx: usize,
        compiler: &JitCompiler,
        atoms: Option<&AtomTable>,
        literal_words: Option<&[RawWord]>,
    ) -> Result<Arc<CompiledModule>, JitCompileError> {
        let surface = compiler.sandbox_surface();
        if let Some(existing) = self.published_unit(mod_id, module, Some(func_idx), surface) {
            return Ok(existing);
        }
        if !admits_function(module, func_idx) {
            module.mark_func_jit_refused(epoch, func_idx);
            let insns = module
                .function_pc_range(func_idx)
                .map_or(0, |(s, e)| e.saturating_sub(s));
            return Err(JitCompileError::NotAdmitted { insns });
        }
        if !module.accepts_jit_code(Some(func_idx)) {
            return Err(JitCompileError::NotPublished);
        }
        let compiled = compiler
            .compile_function_with_context(module, func_idx, atoms, literal_words)
            .inspect_err(|_| module.mark_func_jit_refused(epoch, func_idx))?;
        self.publish_unit(mod_id, module, epoch, Some(func_idx), compiled)
    }

    /// Compiles and publishes the claimed unit of `mod_id`. The claim is settled either
    /// way: a unit that fails to compile stays interpreted.
    fn compile_claimed(
        &mut self,
        code_server: &CodeServer,
        mod_id: u32,
        token: JitClaimToken,
    ) -> Result<(), JitCompileError> {
        let (module, epoch) = (token.module(), token.epoch());
        let lits = code_server.global_literals();
        let compiled = self
            .compiler_for_surface(code_server.sandbox_surface())
            .and_then(|compiler| match token.claim() {
                JitTierClaim::WholeModule => self.get_or_compile_module_with(
                    mod_id,
                    module,
                    epoch,
                    &compiler,
                    None,
                    Some(&lits),
                ),
                JitTierClaim::Function(fi) => self.get_or_compile_func_module_with(
                    mod_id,
                    module,
                    epoch,
                    fi,
                    &compiler,
                    None,
                    Some(&lits),
                ),
            });
        token.finish();
        compiled.map(drop)
    }

    /// The code `mod_id` was last compiled to: the whole module, or one of its functions.
    pub fn compiled_module(&self, mod_id: u32) -> Option<&Arc<CompiledModule>> {
        let key = self.cache.latest.get(&mod_id)?;
        self.cache.compiled_by_id.get(key).or_else(|| {
            self.cache
                .compiled_funcs
                .iter()
                .find(|&(&(instance, _, surface), _)| (instance, surface) == *key)
                .map(|(_, c)| c)
        })
    }

    /// The code function `func_idx` of `mod_id` was last compiled to, alone or with its module.
    pub fn compiled_function(&self, mod_id: u32, func_idx: usize) -> Option<&Arc<CompiledModule>> {
        let key = self.cache.latest.get(&mod_id)?;
        self.cache
            .compiled_funcs
            .get(&(key.0, func_idx, key.1))
            .or_else(|| self.cache.compiled_by_id.get(key))
    }

    /// The number of module instances with compiled code.
    pub fn compiled_module_count(&self) -> usize {
        self.cache.instances.len()
    }

    pub fn compiled_function_count(&self) -> usize {
        self.cache.compiled_funcs.len()
    }

    /// Executes `mod_name:fun_name(args...)` 100% through Cranelift-compiled native RX machine code
    /// across preemptive reduction slices (`reds = 128` per turn), multi-module `ExportIC` switches,
    /// and tight `Young` heap capacities. Arguments must be immediate BEAM words.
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
        let (res, _) = self.execute_beam_mfa_with_stats(
            code_server,
            atoms,
            mod_name,
            fun_name,
            args,
            young_cap,
            old_cap,
        )?;
        Ok(res)
    }

    /// Executes `mod_name:fun_name(args...)` eagerly in native RX machine code and returns `TieredExecStats`
    /// (including `native_ext_calls` via `24 B` `ExportIC`s and `helper_callouts`).
    /// Arguments must be immediate BEAM words.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_beam_mfa_with_stats(
        &mut self,
        code_server: &CodeServer,
        atoms: &AtomTable,
        mod_name: &str,
        fun_name: &str,
        args: &[RawWord],
        young_cap: usize,
        old_cap: usize,
    ) -> Result<(Option<BeamExecResult>, TieredExecStats), JitCompileError> {
        self.run_mfa_driver(
            code_server,
            atoms,
            mod_name,
            fun_name,
            args,
            young_cap,
            old_cap,
            false,
        )
    }

    /// Executes `mod_name:fun_name(args...)` under lock-free warmup tier-up:
    /// runs in the interpreter until [`CodeModule::try_claim_tierup`] wins its CAS
    /// (`state >= 8` for whole-module units, weighted `hotness >= 256` for per-function units),
    /// compiles and publishes `rx_entry_ptr`, and runs subsequent turns natively. Arguments must
    /// be immediate BEAM words.
    #[allow(clippy::too_many_arguments)]
    pub fn execute_tiered_mfa(
        &mut self,
        code_server: &CodeServer,
        atoms: &AtomTable,
        mod_name: &str,
        fun_name: &str,
        args: &[RawWord],
        young_cap: usize,
        old_cap: usize,
    ) -> Result<(Option<BeamExecResult>, TieredExecStats), JitCompileError> {
        self.run_mfa_driver(
            code_server,
            atoms,
            mod_name,
            fun_name,
            args,
            young_cap,
            old_cap,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_mfa_driver(
        &mut self,
        code_server: &CodeServer,
        atoms: &AtomTable,
        mod_name: &str,
        fun_name: &str,
        args: &[RawWord],
        young_cap: usize,
        old_cap: usize,
        tiered_warmup: bool,
    ) -> Result<(Option<BeamExecResult>, TieredExecStats), JitCompileError> {
        crate::runtime::check_mfa_args(args)?;
        let mut stats = TieredExecStats::default();
        let Ok(arity) = u8::try_from(args.len()) else {
            return Ok((None, stats));
        };
        atoms.attach_node_table(Arc::clone(&code_server.nodes));
        atoms.attach_fun_table(Arc::clone(&code_server.fun_identities));
        let mod_atom = atoms.intern(mod_name);
        let fun_atom = atoms.intern(fun_name);
        let Some((start_mod_id, entry_pc)) = code_server.resolve_export(mod_atom, fun_atom, arity)
        else {
            return Ok((None, stats));
        };
        let Some(module_arc) = code_server.get_arc_by_id(start_mod_id).cloned() else {
            return Ok((None, stats));
        };

        let mut actor = Actor::new_beam(RawWord::pid(1, 1), module_arc, young_cap, old_cap);
        actor
            .exec
            .heap
            .adopt_literals(&code_server.global_literals());
        if let ExecutionHome::Beam(beam) = &mut actor.exec.home {
            beam.active_mod_id = start_mod_id;
        }
        actor.hot.pc = entry_pc;
        actor.reserve_x_regs(args.len());
        for (i, &arg) in args.iter().enumerate() {
            actor.set_reg(i, arg);
        }

        let mut wheel = LocalTimerWheel::new(0);
        let mut outbox = Vec::new();
        let mut xregs = XRegFile::new();
        let mut fregs = [0.0f64; NUM_F_REGS];

        let preemp = self.preemption_enabled();
        for _ in 0..100_000 {
            actor.hot.reds = if preemp { 128 } else { u32::MAX };
            let mut interpret_here = false;
            let outcome = loop {
                let active_mod_id = match &actor.exec.home {
                    ExecutionHome::Beam(beam) => beam.active_mod_id,
                    _ => unreachable!(),
                };
                let Some(active_mod) = code_server.get_arc_by_id(active_mod_id) else {
                    break TurnOutcome::fault(FAULT_BAD_PC);
                };

                if tiered_warmup && let Some(token) = active_mod.try_claim_tierup(actor.hot.pc) {
                    let res = self.compile_claimed(code_server, active_mod_id, token);
                    if res.is_ok() {
                        stats.tiered_compilations += 1;
                    }
                }

                // A BIF call parked in the last turn resumes in the interpreter.
                let can_compile_eager = !tiered_warmup
                    && if active_mod.uses_whole_module_jit() {
                        admits(active_mod)
                    } else {
                        active_mod
                            .func_slot_index_containing_pc(actor.hot.pc)
                            .is_some_and(|fi| admits_function(active_mod, fi))
                    };
                let use_native = (can_compile_eager
                    || (tiered_warmup && active_mod.rx_entry_for_pc(actor.hot.pc) != 0))
                    && actor.parked_bif_mfa().is_none()
                    && !interpret_here;
                let compiled = if use_native {
                    self.code_to_enter(code_server, active_mod_id, actor.hot.pc, atoms)?
                } else {
                    None
                };

                let Some(mut compiled) = compiled else {
                    let handed_back = core::mem::take(&mut interpret_here);
                    stats.interp_turns += 1;
                    let mut osr_yielded = false;
                    let out = {
                        let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                            unreachable!()
                        };
                        let x_window = xregs.load(&actor.hot.x, &actor.exec.x_ext);
                        let mut active_id = beam.active_mod_id;
                        let mut env = InterpTurnEnv {
                            raising_bif: None,
                            self_pid: actor.hot.pid,
                            regs: xregs.regs(),
                            x_window,
                            fregs: &mut fregs,
                            pc: &mut actor.hot.pc,
                            reductions_left: &mut actor.hot.reds,
                            msg_head: &mut actor.hot.msg_head,
                            save_cursor: &mut actor.hot.save_cursor,
                            heap: &mut actor.exec.heap,
                            gc_reductions: &mut actor.exec.gc_reductions,
                            mailbox: &mut actor.exec.mailbox,
                            cold_suspended: &mut actor.exec.cold_suspended,
                            call_frames: &mut beam.call_frames,
                            catch_frames: &mut beam.catch_frames,
                            saved_words: &mut beam.saved_words,
                            young_stack_watermark: &mut beam.young_stack_watermark,
                            ic_table: &mut beam.ic_table,
                            module: active_mod,
                            active_mod_id: &mut active_id,
                            code_server: Some(code_server),
                            atoms: Some(atoms),
                            timer_wheel: &mut wheel,
                            outbox: &mut outbox,
                        };
                        let o = run_turn_with_kernel_osr_tracked(
                            &mut env,
                            None,
                            tiered_warmup,
                            &mut osr_yielded,
                        );
                        let x_window = env.x_window;
                        beam.active_mod_id = active_id;
                        xregs.save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
                        actor.hot.young_top = actor.exec.heap.young_top as u32;
                        actor.hot.young_limit = if actor.exec.heap.needs_gc
                            || actor
                                .exec
                                .cold_suspended
                                .as_ref()
                                .is_some_and(|c| c.max_heap.size > 0)
                        {
                            0
                        } else {
                            actor.exec.heap.young_alloc_limit() as u32
                        };
                        actor.hot.y_top = beam.saved_words.len() as u32;
                        o
                    };
                    let post_id = match &actor.exec.home {
                        ExecutionHome::Beam(b) => b.active_mod_id,
                        _ => active_mod_id,
                    };
                    if let Some(post_mod) = code_server.get_arc_by_id(post_id)
                        && let Some(token) = post_mod.try_claim_tierup(actor.hot.pc)
                    {
                        let res = self.compile_claimed(code_server, post_id, token);
                        if res.is_ok() {
                            stats.tiered_compilations += 1;
                        }
                    }
                    if let Some(token) = active_mod.try_claim_tierup(actor.hot.pc) {
                        let res = self.compile_claimed(code_server, active_mod_id, token);
                        if res.is_ok() {
                            stats.tiered_compilations += 1;
                        }
                    }
                    if out == TurnOutcome::YIELD
                        && actor.hot.reds > 0
                        && actor.parked_bif_mfa().is_none()
                        && (osr_yielded
                            || (!handed_back
                                && code_server
                                    .get_by_id(post_id)
                                    .is_some_and(|m| m.rx_entry_for_pc(actor.hot.pc) != 0)))
                    {
                        continue;
                    }
                    break out;
                };

                stats.native_turns += 1;
                actor.hot.young_top = actor.exec.heap.young_top as u32;
                actor.hot.young_limit = if actor.exec.heap.needs_gc
                    || actor
                        .exec
                        .cold_suspended
                        .as_ref()
                        .is_some_and(|c| c.max_heap.size > 0)
                {
                    0
                } else {
                    actor.exec.heap.young_alloc_limit() as u32
                };
                actor.hot.y_top = match &actor.exec.home {
                    ExecutionHome::Beam(b) => b.saved_words.len() as u32,
                    _ => 0,
                };

                let raw_pair = {
                    let mut ctx = JitTurnCtx::new(JitRustEnv {
                        exec: &mut actor.exec,
                        module: active_mod,
                        active_mod_id,
                        code_server: Some(code_server),
                        atoms: Some(atoms),
                        timer_wheel: &mut wheel,
                        outbox: &mut outbox,
                        xregs: &mut xregs,
                        fregs: &mut fregs,
                        kernel: None,
                        callout_count: 0,
                    });
                    let pair = loop {
                        let p = compiled
                            .artifact
                            .enter_jit_module(&mut actor.hot, &mut ctx)
                            .map_err(JitCompileError::LoaderError)?;
                        if !preemp
                            && p.kind == RAW_KIND_MODULE_SWITCH
                            && actor.hot.reds == 0
                            && !ctx.has_parked_bif()
                        {
                            actor.hot.reds = u32::MAX;
                        }
                        if p.kind != RAW_KIND_MODULE_SWITCH
                            || (preemp && actor.hot.reds == 0)
                            || ctx.has_parked_bif()
                            || (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) != 0
                            || code_server.has_every_process_breakpoints()
                        {
                            break p;
                        }
                        let next_mod_id = ctx.active_mod_id;
                        let Some(next_mod) = code_server.get_arc_by_id(next_mod_id) else {
                            break p;
                        };
                        if tiered_warmup && next_mod.rx_entry_for_pc(actor.hot.pc) == 0 {
                            next_mod.note_warmup_call(actor.hot.pc);
                            if let Some(token) = next_mod.try_claim_tierup(actor.hot.pc) {
                                let res = self.compile_claimed(code_server, next_mod_id, token);
                                if res.is_ok() {
                                    stats.tiered_compilations += 1;
                                }
                            }
                            if next_mod.rx_entry_for_pc(actor.hot.pc) == 0 {
                                break p;
                            }
                        } else if !tiered_warmup {
                            let can_next = if next_mod.uses_whole_module_jit() {
                                admits(next_mod)
                            } else {
                                next_mod
                                    .func_slot_index_containing_pc(actor.hot.pc)
                                    .is_some_and(|fi| admits_function(next_mod, fi))
                            };
                            if !can_next {
                                break p;
                            }
                        }
                        let Some(next) =
                            self.code_to_enter(code_server, next_mod_id, actor.hot.pc, atoms)?
                        else {
                            break p;
                        };
                        ctx.switch_to_module_in_place(next_mod_id, next_mod);
                        compiled = next;
                    };
                    ctx.sync_native_depths_into_exec(&actor.hot);
                    stats.native_ext_calls += ctx.native_ext_calls;
                    stats.helper_callouts += ctx.rust_env.callout_count;
                    pair
                };

                if let ExecutionHome::Beam(beam) = &mut actor.exec.home
                    && let Some(cur_arc) = code_server.get_arc_by_id(beam.active_mod_id)
                    && !Arc::ptr_eq(&beam.module, cur_arc)
                {
                    beam.module = Arc::clone(cur_arc);
                }

                if raw_pair.kind == RAW_KIND_INTERPRET {
                    interpret_here = true;
                    continue;
                }
                if raw_pair.kind == RAW_KIND_MODULE_SWITCH {
                    if !preemp && actor.hot.reds == 0 && actor.parked_bif_mfa().is_none() {
                        actor.hot.reds = u32::MAX;
                    }
                    if (preemp && actor.hot.reds == 0)
                        || actor.parked_bif_mfa().is_some()
                        || (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) != 0
                        || code_server.has_every_process_breakpoints()
                    {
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
                    return Ok((Some(BeamExecResult::Ok { actor, value: val }), stats));
                }
                TurnOutcomeView::Yield | TurnOutcomeView::Trap => continue,
                TurnOutcomeView::Fault(FAULT_UNCAUGHT_EXCEPTION) => {
                    let class = actor.reg(0);
                    let reason = actor.reg(1);
                    return Ok((
                        Some(BeamExecResult::Exception {
                            actor,
                            class,
                            reason,
                        }),
                        stats,
                    ));
                }
                TurnOutcomeView::Fault(code) => {
                    return Ok((Some(BeamExecResult::Fault { actor, code }), stats));
                }
                TurnOutcomeView::WaitingRecv
                | TurnOutcomeView::WaitingTimer(_)
                | TurnOutcomeView::EnterNative
                | TurnOutcomeView::WaitingNative => {
                    return Ok((Some(BeamExecResult::Fault { actor, code: 999 }), stats));
                }
            }
        }
        Ok((None, stats))
    }

    /// Runs a multi-actor `SimCluster` until quiescence executing every `BeamHome` turn
    /// through Cranelift-compiled native RX machine code (`SealedNativeArtifact`).
    pub fn run_sim_cluster_until_quiescent(
        &mut self,
        cluster: &mut SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, JitCompileError> {
        self.run_sim_cluster_driver(cluster, reduction_budget, max_turns, false)
    }

    /// Runs a multi-actor `SimCluster` with lock-free `FuncJitSlot` warmup tier-up
    /// (`JIT_WARMUP_THRESHOLD = 8`): cold one-shot compiler/boot modules execute in the
    /// interpreter while hot application and stdlib modules automatically compile to sealed
    /// W^X RX native machine code and execute natively.
    pub fn run_sim_cluster_tiered_until_quiescent(
        &mut self,
        cluster: &mut SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, JitCompileError> {
        self.run_sim_cluster_driver(cluster, reduction_budget, max_turns, true)
    }

    fn run_sim_cluster_driver(
        &mut self,
        cluster: &mut SimCluster,
        reduction_budget: u32,
        max_turns: usize,
        tiered_warmup: bool,
    ) -> Result<usize, JitCompileError> {
        let mut compile_err: Option<JitCompileError> = None;
        let turns = {
            let mut runner = |actor: &mut Actor,
                              cs: &CodeServer,
                              atoms: &AtomTable,
                              dir: &dreamvm_core_actor::PidSlotDirectory,
                              xregs: &mut XRegFile,
                              fregs: &mut [f64; NUM_F_REGS],
                              timer_wheel: &mut LocalTimerWheel,
                              outbox: &mut Vec<dreamvm_core_actor::OutboundMsg>,
                              events: &mut Vec<dreamvm_core_exec::cluster::KernelTurnEvent>,
                              terminate_self: &mut Option<dreamvm_core_actor::DetachedTerm>,
                              default_young_cap: usize,
                              default_old_cap: usize|
             -> TurnOutcome {
                if compile_err.is_some() {
                    return TurnOutcome::fault(FAULT_BAD_PC);
                }
                let mut interpret_here = false;
                loop {
                    let active_mod_id = match &actor.exec.home {
                        ExecutionHome::Beam(b) => b.active_mod_id,
                        _ => return TurnOutcome::fault(FAULT_BAD_PC),
                    };
                    let Some(active_mod) = cs.get_arc_by_id(active_mod_id) else {
                        return TurnOutcome::fault(FAULT_BAD_PC);
                    };
                    let allow_tierup = tiered_warmup && !cs.boot_in_progress();
                    if allow_tierup && let Some(token) = active_mod.try_claim_tierup(actor.hot.pc) {
                        let res = self.compile_claimed(cs, active_mod_id, token);
                        if let Err(e) = res
                            && !e.leaves_interpreted()
                        {
                            compile_err = Some(e);
                            return TurnOutcome::fault(FAULT_BAD_PC);
                        }
                    }

                    // A BIF call parked in the last turn resumes in the interpreter.
                    let can_compile_eager = !tiered_warmup
                        && if active_mod.uses_whole_module_jit() {
                            admits(active_mod)
                        } else {
                            active_mod
                                .func_slot_index_containing_pc(actor.hot.pc)
                                .is_some_and(|fi| admits_function(active_mod, fi))
                        };
                    let use_native = (can_compile_eager
                        || (tiered_warmup && active_mod.rx_entry_for_pc(actor.hot.pc) != 0))
                        && actor.parked_bif_mfa().is_none()
                        && !interpret_here;
                    let compiled = if use_native {
                        match self.code_to_enter(cs, active_mod_id, actor.hot.pc, atoms) {
                            Ok(code) => code,
                            Err(e) => {
                                compile_err = Some(e);
                                return TurnOutcome::fault(FAULT_BAD_PC);
                            }
                        }
                    } else {
                        None
                    };

                    let Some(mut compiled) = compiled else {
                        let handed_back = core::mem::take(&mut interpret_here);
                        let mut osr_yielded = false;
                        let out = {
                            let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                                return TurnOutcome::fault(FAULT_BAD_PC);
                            };
                            let x_window = xregs.load(&actor.hot.x, &actor.exec.x_ext);
                            let mut active_id = beam.active_mod_id;
                            let mut env = InterpTurnEnv {
                                raising_bif: None,
                                self_pid: actor.hot.pid,
                                regs: xregs.regs(),
                                x_window,
                                fregs,
                                pc: &mut actor.hot.pc,
                                reductions_left: &mut actor.hot.reds,
                                msg_head: &mut actor.hot.msg_head,
                                save_cursor: &mut actor.hot.save_cursor,
                                heap: &mut actor.exec.heap,
                                gc_reductions: &mut actor.exec.gc_reductions,
                                mailbox: &mut actor.exec.mailbox,
                                cold_suspended: &mut actor.exec.cold_suspended,
                                call_frames: &mut beam.call_frames,
                                catch_frames: &mut beam.catch_frames,
                                saved_words: &mut beam.saved_words,
                                young_stack_watermark: &mut beam.young_stack_watermark,
                                ic_table: &mut beam.ic_table,
                                module: active_mod,
                                active_mod_id: &mut active_id,
                                code_server: Some(cs),
                                atoms: Some(atoms),
                                timer_wheel,
                                outbox,
                            };
                            let mut kctx = dreamvm_core_exec::cluster::KernelTurnCtx {
                                dir,
                                gates: &mut actor.hot.gates,
                                trap_exit: &mut actor.hot.trap_exit,
                                links: &mut actor.exec.links,
                                monitored_by: &actor.exec.monitors,
                                events,
                                terminate_self: None,
                                default_young_cap,
                                default_old_cap,
                                total_reds_base: actor.hot.total_reds,
                                turn_budget: reduction_budget,
                                answering_for_rust_home: false,
                            };
                            let o = run_turn_with_kernel_osr_tracked(
                                &mut env,
                                Some(&mut kctx),
                                allow_tierup,
                                &mut osr_yielded,
                            );
                            let x_window = env.x_window;
                            *terminate_self = kctx.terminate_self;
                            beam.active_mod_id = active_id;
                            if let Some(cur_arc) = cs.get_arc_by_id(active_id)
                                && !Arc::ptr_eq(&beam.module, cur_arc)
                            {
                                beam.module = Arc::clone(cur_arc);
                            }
                            xregs.save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
                            actor.hot.young_top = actor.exec.heap.young_top as u32;
                            actor.hot.y_top = beam.saved_words.len() as u32;
                            o
                        };
                        let post_id = match &actor.exec.home {
                            ExecutionHome::Beam(b) => b.active_mod_id,
                            _ => active_mod_id,
                        };
                        if !cs.boot_in_progress() {
                            if let Some(post_mod) = cs.get_arc_by_id(post_id)
                                && let Some(token) = post_mod.try_claim_tierup(actor.hot.pc)
                            {
                                let res = self.compile_claimed(cs, post_id, token);
                                if let Err(e) = res
                                    && !e.leaves_interpreted()
                                {
                                    compile_err = Some(e);
                                    return TurnOutcome::fault(FAULT_BAD_PC);
                                }
                            }
                            if let Some(token) = active_mod.try_claim_tierup(actor.hot.pc) {
                                let res = self.compile_claimed(cs, active_mod_id, token);
                                if let Err(e) = res
                                    && !e.leaves_interpreted()
                                {
                                    compile_err = Some(e);
                                    return TurnOutcome::fault(FAULT_BAD_PC);
                                }
                            }
                        }
                        if out == TurnOutcome::YIELD
                            && actor.hot.reds > 0
                            && terminate_self.is_none()
                            && actor.parked_bif_mfa().is_none()
                            && (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) == 0
                            && !cs.has_every_process_breakpoints()
                            && (osr_yielded
                                || (!handed_back
                                    && cs
                                        .get_by_id(post_id)
                                        .is_some_and(|m| m.rx_entry_for_pc(actor.hot.pc) != 0)))
                        {
                            continue;
                        }
                        return out;
                    };

                    actor.hot.young_top = actor.exec.heap.young_top as u32;
                    actor.hot.young_limit = if actor.exec.heap.needs_gc
                        || actor
                            .exec
                            .cold_suspended
                            .as_ref()
                            .is_some_and(|c| c.max_heap.size > 0)
                    {
                        0
                    } else {
                        actor.exec.heap.young_alloc_limit() as u32
                    };
                    actor.hot.y_top = match &actor.exec.home {
                        ExecutionHome::Beam(b) => b.saved_words.len() as u32,
                        _ => 0,
                    };

                    let raw_pair = {
                        let mut ctx = JitTurnCtx::new(JitRustEnv {
                            exec: &mut actor.exec,
                            module: active_mod,
                            active_mod_id,
                            code_server: Some(cs),
                            atoms: Some(atoms),
                            timer_wheel,
                            outbox,
                            xregs,
                            fregs,
                            kernel: Some(JitKernelHooks {
                                dir,
                                events,
                                terminate_self,
                                default_young_cap,
                                default_old_cap,
                                turn_budget: reduction_budget,
                            }),
                            callout_count: 0,
                        });
                        let pair = loop {
                            let p = match compiled
                                .artifact
                                .enter_jit_module(&mut actor.hot, &mut ctx)
                            {
                                Ok(p) => p,
                                Err(e) => {
                                    ctx.sync_native_depths_into_exec(&actor.hot);
                                    compile_err = Some(JitCompileError::LoaderError(e));
                                    return TurnOutcome::fault(FAULT_BAD_PC);
                                }
                            };
                            let preemp = self.compiler.preemption_enabled();
                            if !preemp
                                && p.kind == RAW_KIND_MODULE_SWITCH
                                && actor.hot.reds == 0
                                && !ctx.has_parked_bif()
                            {
                                actor.hot.reds = u32::MAX;
                            }
                            if p.kind != RAW_KIND_MODULE_SWITCH
                                || (preemp && actor.hot.reds == 0)
                                || ctx.has_parked_bif()
                                || (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE)
                                    != 0
                                || cs.has_every_process_breakpoints()
                                || ctx
                                    .rust_env
                                    .kernel
                                    .as_ref()
                                    .is_some_and(|k| k.terminate_self.is_some())
                            {
                                break p;
                            }
                            let next_mod_id = ctx.active_mod_id;
                            let Some(next_mod) = cs.get_arc_by_id(next_mod_id) else {
                                break p;
                            };
                            if tiered_warmup && next_mod.rx_entry_for_pc(actor.hot.pc) == 0 {
                                if cs.boot_in_progress() {
                                    break p;
                                }
                                next_mod.note_warmup_call(actor.hot.pc);
                                if let Some(token) = next_mod.try_claim_tierup(actor.hot.pc) {
                                    let res = self.compile_claimed(cs, next_mod_id, token);
                                    if let Err(e) = res
                                        && !e.leaves_interpreted()
                                    {
                                        ctx.sync_native_depths_into_exec(&actor.hot);
                                        compile_err = Some(e);
                                        return TurnOutcome::fault(FAULT_BAD_PC);
                                    }
                                }
                                if next_mod.rx_entry_for_pc(actor.hot.pc) == 0 {
                                    break p;
                                }
                            } else if !tiered_warmup {
                                let can_next = if next_mod.uses_whole_module_jit() {
                                    admits(next_mod)
                                } else {
                                    next_mod
                                        .func_slot_index_containing_pc(actor.hot.pc)
                                        .is_some_and(|fi| admits_function(next_mod, fi))
                                };
                                if !can_next {
                                    break p;
                                }
                            }
                            let next =
                                match self.code_to_enter(cs, next_mod_id, actor.hot.pc, atoms) {
                                    Ok(Some(code)) => code,
                                    Ok(None) => break p,
                                    Err(e) => {
                                        ctx.sync_native_depths_into_exec(&actor.hot);
                                        compile_err = Some(e);
                                        return TurnOutcome::fault(FAULT_BAD_PC);
                                    }
                                };
                            ctx.switch_to_module_in_place(next_mod_id, next_mod);
                            compiled = next;
                        };
                        ctx.sync_native_depths_into_exec(&actor.hot);
                        pair
                    };

                    if let ExecutionHome::Beam(beam) = &mut actor.exec.home
                        && let Some(cur_arc) = cs.get_arc_by_id(beam.active_mod_id)
                        && !Arc::ptr_eq(&beam.module, cur_arc)
                    {
                        beam.module = Arc::clone(cur_arc);
                    }

                    if raw_pair.kind == RAW_KIND_INTERPRET {
                        interpret_here = true;
                        continue;
                    }
                    if raw_pair.kind == RAW_KIND_MODULE_SWITCH {
                        let preemp = self.compiler.preemption_enabled();
                        if !preemp && actor.hot.reds == 0 && actor.parked_bif_mfa().is_none() {
                            actor.hot.reds = u32::MAX;
                        }
                        if terminate_self.is_some()
                            || (preemp && actor.hot.reds == 0)
                            || actor.parked_bif_mfa().is_some()
                            || (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE) != 0
                            || cs.has_every_process_breakpoints()
                        {
                            return TurnOutcome::YIELD;
                        }
                        continue;
                    }
                    return raw_pair
                        .into_turn_outcome()
                        .unwrap_or(TurnOutcome::fault(FAULT_BAD_PC));
                }
            };
            cluster.run_until_quiescent_with(reduction_budget, max_turns, Some(&mut runner))
        };
        if let Some(e) = compile_err {
            return Err(e);
        }
        Ok(turns)
    }
}

/// Thread-safe multi-scheduler Cranelift JIT service:
/// - Hot turns borrow `CompiledModule` directly from `CodeModule::jit_keepalive_ref()` with **zero**
///   locks and **zero** `Arc` reference-count operations across all `<N>` OS scheduler threads.
/// - A unit that wins its `try_claim_tierup()` CAS is compiled on the engine's
///   `dream-jit` thread, never on a scheduler: compiling can take far longer than a time slice,
///   and every process on that scheduler, timers included, would wait for it. Turns keep
///   interpreting the module until its native entry is published.
#[cfg(feature = "jit")]
#[derive(Clone)]
pub struct SharedJitEngine {
    inner: Arc<Mutex<JitEngine>>,
    compiler: Arc<JitCompiler>,
    large_unit_compiler: Arc<JitCompiler>,
    compiles: Arc<BackgroundCompiles>,
    max_general_workers: usize,
    static_aot: Arc<StaticAotArtifactMap>,
    _sender: Arc<CompileSenderGuard>,
}

#[cfg(feature = "jit")]
struct CompileJob {
    mod_id: u32,
    /// Releases the claim if the job is dropped before it ran.
    token: JitClaimToken,
    unit_insns: usize,
    literals: dreamvm_core_heap::literal_pool::LiteralSnapshot,
    sandbox_surface: dreamvm_core_code::SandboxSurface,
}

#[cfg(feature = "jit")]
struct CompileQueueState {
    jobs: std::collections::VecDeque<CompileJob>,
    in_flight: usize,
    live_workers: usize,
    spawned_general: usize,
    spawned_fast: bool,
    closed: bool,
}

#[cfg(all(test, feature = "jit"))]
#[path = "tests/compile_claims.rs"]
mod compile_claims;

/// The `dream-jit` workers' small-first LIFO queue and in-flight compile counter.
#[cfg(feature = "jit")]
struct BackgroundCompiles {
    state: Mutex<CompileQueueState>,
    work_ready: std::sync::Condvar,
    settled: std::sync::Condvar,
}

#[cfg(feature = "jit")]
struct CompileSenderGuard(Arc<BackgroundCompiles>);

#[cfg(feature = "jit")]
impl Drop for CompileSenderGuard {
    fn drop(&mut self) {
        let mut st = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        st.closed = true;
        let cancelled = core::mem::take(&mut st.jobs);
        self.0.work_ready.notify_all();
        self.0.cancel(st, cancelled);
    }
}

#[cfg(feature = "jit")]
impl BackgroundCompiles {
    fn pop_next(&self, fast_lane_only: bool) -> Option<CompileJob> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if st.closed {
                return None;
            }
            // Prioritize small hot loops/modules (`<= 256`, then `<= 512` insns) in LIFO order so
            // sub-millisecond tier-ups never wait behind multi-thousand-instruction library compiles.
            if let Some(pos) = st.jobs.iter().rposition(|j| j.unit_insns <= 256) {
                let job = st.jobs.remove(pos);
                st.in_flight += 1;
                return job;
            }
            if let Some(pos) = st
                .jobs
                .iter()
                .rposition(|j| j.unit_insns <= JIT_WHOLE_MODULE_LIMIT)
            {
                let job = st.jobs.remove(pos);
                st.in_flight += 1;
                return job;
            }
            if !fast_lane_only && let Some(job) = st.jobs.pop_back() {
                st.in_flight += 1;
                return Some(job);
            }
            st = self.work_ready.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Counts `count` jobs in flight as done.
    fn finish(&self, count: usize) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.in_flight = st.in_flight.saturating_sub(count);
        if st.jobs.is_empty() && st.in_flight == 0 {
            self.settled.notify_all();
        }
    }

    /// Accounts for a counted worker that exited or never started. Jobs none of the
    /// remaining workers would take are cancelled, so their units can be claimed again:
    /// every job without workers, and those too large for the fast lane without general
    /// workers.
    fn on_worker_exit(&self, fast_lane_only: bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.live_workers = st.live_workers.saturating_sub(1);
        if fast_lane_only {
            st.spawned_fast = false;
        } else {
            st.spawned_general = st.spawned_general.saturating_sub(1);
        }
        let jobs = core::mem::take(&mut st.jobs);
        let (kept, cancelled) = if st.live_workers == 0 {
            (Default::default(), jobs)
        } else if st.spawned_general == 0 {
            jobs.into_iter()
                .partition(|job| job.unit_insns <= JIT_WHOLE_MODULE_LIMIT)
        } else {
            (jobs, Default::default())
        };
        st.jobs = kept;
        self.cancel(st, cancelled);
    }

    /// Drops jobs taken off the queue, which releases their claims. They count as in
    /// flight until then, so a waiter for `settled` finds the claims released.
    fn cancel(
        &self,
        mut st: std::sync::MutexGuard<'_, CompileQueueState>,
        cancelled: std::collections::VecDeque<CompileJob>,
    ) {
        let count = cancelled.len();
        st.in_flight += count;
        drop(st);
        drop(cancelled);
        self.finish(count);
    }
}

/// Counts a dequeued compile as finished even if compiling it panics.
#[cfg(feature = "jit")]
struct FinishOnDrop<'a>(&'a BackgroundCompiles);

#[cfg(feature = "jit")]
impl Drop for FinishOnDrop<'_> {
    fn drop(&mut self) {
        self.0.finish(1);
    }
}

/// Reports its worker's exit, by return or by panic.
#[cfg(feature = "jit")]
struct WorkerExitGuard<'a> {
    compiles: &'a BackgroundCompiles,
    fast_lane_only: bool,
}

#[cfg(feature = "jit")]
impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        self.compiles.on_worker_exit(self.fast_lane_only);
    }
}

/// Builds the compiler for a job on a lower surface than `base` compiles for.
#[cfg(feature = "jit")]
fn scoped_background_compiler(
    base: &JitCompiler,
    single_pass: bool,
    surface: SandboxSurface,
) -> Result<JitCompiler, JitCompileError> {
    let mut compiler = if single_pass {
        JitCompiler::new_host_single_pass_with_preemption(base.want_disasm, base.preemption_enabled)
    } else {
        JitCompiler::new_host_with_preemption(base.want_disasm, base.preemption_enabled)
    }?
    .with_sandbox_surface(surface);
    if let Some(p) = &base.perf_profiler {
        compiler.set_perf_profiler(Arc::clone(p));
    }
    Ok(compiler)
}

/// Compiles `job` with `compiler` and publishes it. A job without a compiler for its
/// surface, and one that does not compile, leaves its unit interpreted for good. The
/// compiler panicking counts as that too: it would panic again on the next claim.
#[cfg(feature = "jit")]
fn execute_background_compile_job(
    engine: &Mutex<JitEngine>,
    compiler: Option<&JitCompiler>,
    job: CompileJob,
) {
    let module = job.token.module();
    if module.module_rx_entry(core::sync::atomic::Ordering::Acquire) != 0 {
        return;
    }
    let compile = |compiler: &JitCompiler| match job.token.claim() {
        JitTierClaim::WholeModule => admits(module)
            .then(|| compiler.compile_module_with_context(module, None, Some(&job.literals))),
        JitTierClaim::Function(fi) => admits_function(module, fi)
            .then(|| compiler.compile_function_with_context(module, fi, None, Some(&job.literals))),
    };
    let compiled = compiler.and_then(|compiler| {
        std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| compile(compiler)))
            .ok()
            .flatten()?
            .ok()
    });
    if let Some(compiled) = compiled.map(Arc::new) {
        let mut eng = engine.lock().unwrap_or_else(|e| e.into_inner());
        let epoch = job.token.epoch();
        match job.token.claim() {
            JitTierClaim::WholeModule => {
                if let Ok(true) = compiled.publish_module(module, epoch) {
                    eng.cache.insert_module(job.mod_id, module, compiled);
                }
            }
            JitTierClaim::Function(fi) => {
                if let Ok(true) = compiled.publish_function(module, epoch, fi) {
                    eng.cache.insert_function(job.mod_id, module, fi, compiled);
                }
            }
        }
    }
    job.token.finish();
}

#[cfg(feature = "jit")]
impl SharedJitEngine {
    pub fn new(want_disasm: bool) -> Result<Self, JitCompileError> {
        Self::new_with_preemption(want_disasm, true)
    }

    /// Creates a [`SharedJitEngine`] with explicit `preemption_enabled` (`false` elides all
    /// loop backedge and call reduction checks for [`dreamvm_core_actor::SlicePreemptionPolicy::Cooperative`]).
    pub fn new_with_preemption(
        want_disasm: bool,
        preemption_enabled: bool,
    ) -> Result<Self, JitCompileError> {
        Self::new_with_sandbox(
            want_disasm,
            preemption_enabled,
            dreamvm_core_code::SandboxSurface::TrustedNode,
        )
    }

    /// Creates a [`SharedJitEngine`] configured for `sandbox_surface`.
    pub fn new_with_sandbox(
        want_disasm: bool,
        preemption_enabled: bool,
        sandbox_surface: dreamvm_core_code::SandboxSurface,
    ) -> Result<Self, JitCompileError> {
        let jit_engine =
            JitEngine::new_with_sandbox(want_disasm, preemption_enabled, sandbox_surface)?;
        let compiler = Arc::clone(&jit_engine.compiler);
        let large_unit_compiler =
            JitCompiler::new_host_single_pass_with_preemption(want_disasm, preemption_enabled)
                .map_or_else(
                    |_| Arc::clone(&compiler),
                    |c| Arc::new(c.with_sandbox_surface(sandbox_surface)),
                );
        let inner = Arc::new(Mutex::new(jit_engine));
        let compiles = Arc::new(BackgroundCompiles {
            state: Mutex::new(CompileQueueState {
                jobs: std::collections::VecDeque::new(),
                in_flight: 0,
                live_workers: 0,
                spawned_general: 0,
                spawned_fast: false,
                closed: false,
            }),
            work_ready: std::sync::Condvar::new(),
            settled: std::sync::Condvar::new(),
        });
        let sender = Arc::new(CompileSenderGuard(Arc::clone(&compiles)));
        let max_general_workers =
            std::thread::available_parallelism().map_or(2, |n| (n.get() / 4).clamp(2, 4));
        Ok(Self {
            inner,
            compiler,
            large_unit_compiler,
            compiles,
            max_general_workers,
            static_aot: Arc::new(HashMap::new()),
            _sender: sender,
        })
    }

    #[inline]
    #[must_use]
    pub fn sandbox_surface(&self) -> dreamvm_core_code::SandboxSurface {
        self.compiler.sandbox_surface()
    }

    #[inline]
    #[must_use]
    pub fn preemption_enabled(&self) -> bool {
        self.compiler.preemption_enabled()
    }

    /// Registers linked `.text` AOT module constructors keyed by `.beam` SHA-256 so demand-loaded
    /// modules bind their static `.text` entries on first execution without Cranelift recompilation.
    #[must_use]
    pub fn with_static_aot_artifacts(mut self, by_hash: StaticAotArtifactMap) -> Self {
        self.static_aot = Arc::new(by_hash);
        self
    }

    /// Attempts to bind a registered static `.text` AOT artifact onto `module` when not yet bound
    /// and its compiled [`dreamvm_core_code::SandboxSurface`] does not exceed `target_surface`.
    pub fn try_bind_static_aot(
        &self,
        module: &CodeModule,
        target_surface: dreamvm_core_code::SandboxSurface,
    ) -> bool {
        if module.coverage.is_some()
            || module.jit_keepalive_ref().is_some()
            || self.static_aot.is_empty()
            || module.whole_module_claim(core::sync::atomic::Ordering::Acquire)
                == dreamvm_core_code::WHOLE_MODULE_SPLIT
        {
            return false;
        }
        let eff_surface = dreamvm_core_code::SandboxSurface::from_u8(
            (target_surface as u8).min(self.compiler.sandbox_surface() as u8),
        )
        .unwrap_or(dreamvm_core_code::SandboxSurface::PureScript);
        let Some(&make_fn) = self.static_aot.get(&module.aot_key()) else {
            return false;
        };
        let artifact = make_fn();
        if (artifact.sandbox_surface() as u8) > (eff_surface as u8) {
            return false;
        }
        crate::runtime::bind_static_aot_module(module, module.aot_key(), artifact).is_ok()
    }

    /// Number of OS background `dream-jit` worker threads currently alive (`0` until a tier-up
    /// claim is queued).
    #[must_use]
    pub fn live_worker_count(&self) -> usize {
        self.compiles
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .live_workers
    }

    fn spawn_worker_thread(&self, name: String, fast_lane_only: bool, stack_size: usize) {
        let engine = Arc::clone(&self.inner);
        let worker_compiler = Arc::clone(&self.compiler);
        let worker_large_compiler = Arc::clone(&self.large_unit_compiler);
        let worker_compiles = Arc::clone(&self.compiles);
        if std::thread::Builder::new()
            .name(name)
            .stack_size(stack_size)
            .spawn(move || {
                let _worker_exit = WorkerExitGuard {
                    compiles: &worker_compiles,
                    fast_lane_only,
                };
                while let Some(job) = worker_compiles.pop_next(fast_lane_only) {
                    let _finished = FinishOnDrop(&worker_compiles);
                    // Dropped first on a panic, so its claim is released before it counts
                    // as finished.
                    let job = job;
                    let use_large = job.unit_insns > 1024;
                    let base = if use_large {
                        &*worker_large_compiler
                    } else {
                        &*worker_compiler
                    };
                    let scoped = (job.sandbox_surface != base.sandbox_surface())
                        .then(|| scoped_background_compiler(base, use_large, job.sandbox_surface))
                        .transpose();
                    let compiler = scoped.as_ref().ok().map(|c| c.as_ref().unwrap_or(base));
                    execute_background_compile_job(&engine, compiler, job);
                }
            })
            .is_err()
        {
            self.compiles.on_worker_exit(fast_lane_only);
        }
    }

    /// Queues the claimed unit of `mod_id` for the `dream-jit` workers (spawning worker threads
    /// lazily on demand and scaling general workers up to `max_general_workers` on backlog).
    fn compile_in_background(&self, cs: &CodeServer, mod_id: u32, token: JitClaimToken) {
        let module = token.module();
        let unit_insns = match token.claim() {
            JitTierClaim::WholeModule => module.insns.len(),
            JitTierClaim::Function(fi) => module
                .function_pc_range(fi)
                .map_or(usize::MAX, |(s, e)| e.saturating_sub(s)),
        };
        let is_fast_job = unit_insns <= JIT_WHOLE_MODULE_LIMIT;
        let literals = cs.global_literals();
        let mut to_spawn: Vec<(String, bool)> = Vec::new();
        {
            let mut st = self
                .compiles
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if st.closed {
                return;
            }
            let eff_surface = dreamvm_core_code::SandboxSurface::from_u8(
                (cs.sandbox_surface() as u8).min(self.compiler.sandbox_surface() as u8),
            )
            .unwrap_or(dreamvm_core_code::SandboxSurface::PureScript);
            st.jobs.push_back(CompileJob {
                mod_id,
                token,
                unit_insns,
                literals,
                sandbox_surface: eff_surface,
            });
            if is_fast_job && !st.spawned_fast {
                st.spawned_fast = true;
                st.live_workers += 1;
                to_spawn.push(("dream-jit-fast".to_owned(), true));
            }
            let pending_load = st.jobs.len() + st.in_flight;
            let active_cap = st.spawned_general + usize::from(st.spawned_fast && is_fast_job);
            if (!is_fast_job && st.spawned_general == 0)
                || (st.spawned_general < self.max_general_workers && pending_load > active_cap)
            {
                let idx = st.spawned_general;
                st.spawned_general += 1;
                st.live_workers += 1;
                let tname = if idx == 0 {
                    "dream-jit".to_owned()
                } else {
                    format!("dream-jit-{idx}")
                };
                to_spawn.push((tname, false));
            }
        }
        for (name, fast_only) in to_spawn {
            // A compile job can force a module's lazy type table, which reads the
            // module's debug-info type attributes with a recursive parser; give
            // workers the execution-thread stack rather than the 2 MiB default.
            self.spawn_worker_thread(name, fast_only, dreamvm_core_exec::BEAM_INTERP_STACK_SIZE);
        }
        self.compiles.work_ready.notify_all();
    }

    /// The number of compiled modules once every queued compile has finished.
    pub fn compiled_module_count(&self) -> usize {
        let st = self
            .compiles
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let settled = self
            .compiles
            .settled
            .wait_while(st, |q| !q.jobs.is_empty() || q.in_flight > 0)
            .unwrap_or_else(|e| e.into_inner());
        drop(settled);
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .compiled_module_count()
    }

    pub fn run_sim_cluster_tiered_until_quiescent(
        &self,
        cluster: &mut SimCluster,
        reduction_budget: u32,
        max_turns: usize,
    ) -> Result<usize, JitCompileError> {
        let mut runner = (self.custom_beam_factory(reduction_budget))();
        Ok(cluster.run_until_quiescent_with(
            reduction_budget,
            max_turns,
            Some(&mut *runner as &mut dreamvm_core_exec::cluster::CustomBeamFn<'_>),
        ))
    }

    /// Runs `cluster` until quiescence while dynamically loading the active per-turn reduction
    /// budget from `budget` (`Ordering::Relaxed`) at the start of every turn.
    pub fn run_sim_cluster_tiered_with_handle(
        &self,
        cluster: &mut SimCluster,
        budget: &SliceBudgetHandle,
        max_turns: usize,
    ) -> Result<usize, JitCompileError> {
        let mut runner = (self.custom_beam_factory_with_handle(budget.clone()))();
        let outer_budget = budget.load_turn_budget();
        Ok(cluster.run_until_quiescent_with(
            outer_budget,
            max_turns,
            Some(&mut *runner as &mut dreamvm_core_exec::cluster::CustomBeamFn<'_>),
        ))
    }

    pub fn park_sim_cluster_until_halt_or_stop(
        &self,
        cluster: &mut SimCluster,
        reduction_budget: u32,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Option<i32> {
        let mut runner = (self.custom_beam_factory(reduction_budget))();
        cluster.park_until_halt_or_stop(
            reduction_budget,
            stop_flag,
            Some(&mut *runner as &mut dreamvm_core_exec::cluster::CustomBeamFn<'_>),
        )
    }

    /// Parks `cluster` in daemon mode while dynamically loading per-turn reduction budgets from `budget`.
    pub fn park_sim_cluster_with_handle(
        &self,
        cluster: &mut SimCluster,
        budget: &SliceBudgetHandle,
        stop_flag: &core::sync::atomic::AtomicBool,
    ) -> Option<i32> {
        let mut runner = (self.custom_beam_factory_with_handle(budget.clone()))();
        let outer_budget = budget.load_turn_budget();
        cluster.park_until_halt_or_stop(
            outer_budget,
            stop_flag,
            Some(&mut *runner as &mut dreamvm_core_exec::cluster::CustomBeamFn<'_>),
        )
    }

    pub fn custom_beam_factory(
        &self,
        reduction_budget: u32,
    ) -> dreamvm_core_exec::cluster::CustomBeamFactory {
        self.build_custom_beam_factory(None, reduction_budget)
    }

    /// Builds a scheduler `CustomBeamFactory` whose turns read `budget.load_turn_budget()`
    /// (`Ordering::Relaxed`, `0` inner-loop cost), supporting live `SliceBudgetHandle::set_reductions`
    /// updates and fixed `Cooperative` (`u32::MAX`) execution.
    pub fn custom_beam_factory_with_handle(
        &self,
        budget: SliceBudgetHandle,
    ) -> dreamvm_core_exec::cluster::CustomBeamFactory {
        let init = budget.load_turn_budget();
        self.build_custom_beam_factory(Some(budget), init)
    }

    fn build_custom_beam_factory(
        &self,
        budget_handle: Option<SliceBudgetHandle>,
        fallback_budget: u32,
    ) -> dreamvm_core_exec::cluster::CustomBeamFactory {
        let shared = self.clone();
        Arc::new(move || {
            let shared_c = shared.clone();
            let handle_c = budget_handle.clone();
            Box::new(
                move |actor: &mut Actor,
                      cs: &CodeServer,
                      atoms: &AtomTable,
                      dir: &dreamvm_core_actor::PidSlotDirectory,
                      xregs: &mut XRegFile,
                      fregs: &mut [f64; NUM_F_REGS],
                      timer_wheel: &mut LocalTimerWheel,
                      outbox: &mut Vec<dreamvm_core_actor::OutboundMsg>,
                      events: &mut Vec<dreamvm_core_exec::cluster::KernelTurnEvent>,
                      terminate_self: &mut Option<dreamvm_core_actor::DetachedTerm>,
                      default_young_cap: usize,
                      default_old_cap: usize|
                      -> TurnOutcome {
                    let seeded_reds = actor.hot.reds;
                    let reduction_budget = match &handle_c {
                        Some(h) => {
                            let dyn_b = h.load_turn_budget();
                            actor.hot.reds = dyn_b;
                            dyn_b
                        }
                        None => fallback_budget,
                    };
                    let mut interpret_here = false;
                    let outcome = loop {
                        let active_mod_id = match &actor.exec.home {
                            ExecutionHome::Beam(b) => b.active_mod_id,
                            _ => break TurnOutcome::fault(FAULT_BAD_PC),
                        };
                        let Some(active_mod) = cs.get_arc_by_id(active_mod_id) else {
                            break TurnOutcome::fault(FAULT_BAD_PC);
                        };
                        if active_mod.jit_keepalive_ref().is_none()
                            && cs.coverage_mode() == dreamvm_core_code::CoverageMode::None
                        {
                            shared_c.try_bind_static_aot(active_mod, cs.sandbox_surface());
                        }
                        let boot_suppress = cs.boot_in_progress();
                        if !boot_suppress
                            && let Some(token) = active_mod.try_claim_tierup(actor.hot.pc)
                        {
                            shared_c.compile_in_background(cs, active_mod_id, token);
                        }

                        // A BIF call parked in the last turn resumes in the interpreter, as does
                        // a pc the compiled code has no entry for.
                        let compiled_opt = if actor.parked_bif_mfa().is_none() && !interpret_here {
                            crate::runtime::enterable_code(
                                active_mod,
                                actor.hot.pc,
                                cs.sandbox_surface(),
                            )
                        } else {
                            None
                        };

                        let Some(compiled) = compiled_opt else {
                            let handed_back = core::mem::take(&mut interpret_here);
                            let mut osr_yielded = false;
                            let out = {
                                let ExecutionHome::Beam(beam) = &mut actor.exec.home else {
                                    break TurnOutcome::fault(FAULT_BAD_PC);
                                };
                                let x_window = xregs.load(&actor.hot.x, &actor.exec.x_ext);
                                let mut active_id = beam.active_mod_id;
                                let mut env = InterpTurnEnv {
                                    raising_bif: None,
                                    self_pid: actor.hot.pid,
                                    regs: xregs.regs(),
                                    x_window,
                                    fregs,
                                    pc: &mut actor.hot.pc,
                                    reductions_left: &mut actor.hot.reds,
                                    msg_head: &mut actor.hot.msg_head,
                                    save_cursor: &mut actor.hot.save_cursor,
                                    heap: &mut actor.exec.heap,
                                    gc_reductions: &mut actor.exec.gc_reductions,
                                    mailbox: &mut actor.exec.mailbox,
                                    cold_suspended: &mut actor.exec.cold_suspended,
                                    call_frames: &mut beam.call_frames,
                                    catch_frames: &mut beam.catch_frames,
                                    saved_words: &mut beam.saved_words,
                                    young_stack_watermark: &mut beam.young_stack_watermark,
                                    ic_table: &mut beam.ic_table,
                                    module: active_mod,
                                    active_mod_id: &mut active_id,
                                    code_server: Some(cs),
                                    atoms: Some(atoms),
                                    timer_wheel,
                                    outbox,
                                };
                                let mut kctx = dreamvm_core_exec::cluster::KernelTurnCtx {
                                    dir,
                                    gates: &mut actor.hot.gates,
                                    trap_exit: &mut actor.hot.trap_exit,
                                    links: &mut actor.exec.links,
                                    monitored_by: &actor.exec.monitors,
                                    events,
                                    terminate_self: None,
                                    default_young_cap,
                                    default_old_cap,
                                    total_reds_base: actor.hot.total_reds,
                                    turn_budget: reduction_budget,
                                    answering_for_rust_home: false,
                                };
                                let o = run_turn_with_kernel_osr_tracked(
                                    &mut env,
                                    Some(&mut kctx),
                                    !boot_suppress,
                                    &mut osr_yielded,
                                );
                                let x_window = env.x_window;
                                *terminate_self = kctx.terminate_self;
                                beam.active_mod_id = active_id;
                                if let Some(cur_arc) = cs.get_arc_by_id(active_id)
                                    && !Arc::ptr_eq(&beam.module, cur_arc)
                                {
                                    beam.module = Arc::clone(cur_arc);
                                }
                                xregs.save(x_window, &mut actor.hot.x, &mut actor.exec.x_ext);
                                actor.hot.young_top = actor.exec.heap.young_top as u32;
                                actor.hot.y_top = beam.saved_words.len() as u32;
                                o
                            };
                            let post_id = match &actor.exec.home {
                                ExecutionHome::Beam(b) => b.active_mod_id,
                                _ => active_mod_id,
                            };
                            if !cs.boot_in_progress() {
                                if let Some(post_mod) = cs.get_arc_by_id(post_id) {
                                    if post_mod.jit_keepalive_ref().is_none()
                                        && cs.coverage_mode()
                                            == dreamvm_core_code::CoverageMode::None
                                    {
                                        shared_c
                                            .try_bind_static_aot(post_mod, cs.sandbox_surface());
                                    }
                                    if let Some(token) = post_mod.try_claim_tierup(actor.hot.pc) {
                                        shared_c.compile_in_background(cs, post_id, token);
                                    }
                                }
                                if let Some(token) = active_mod.try_claim_tierup(actor.hot.pc) {
                                    shared_c.compile_in_background(cs, active_mod_id, token);
                                }
                            }
                            if out == TurnOutcome::YIELD
                                && actor.hot.reds > 0
                                && terminate_self.is_none()
                                && actor.parked_bif_mfa().is_none()
                                && (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE)
                                    == 0
                                && !cs.has_every_process_breakpoints()
                                && (osr_yielded
                                    || (!handed_back
                                        && cs.get_by_id(post_id).is_some_and(|m| {
                                            m.jit_keepalive_for_pc(actor.hot.pc).is_some()
                                        })))
                            {
                                continue;
                            }
                            break out;
                        };

                        actor.hot.young_top = actor.exec.heap.young_top as u32;
                        actor.hot.young_limit = if actor.exec.heap.needs_gc
                            || actor
                                .exec
                                .cold_suspended
                                .as_ref()
                                .is_some_and(|c| c.max_heap.size > 0)
                        {
                            0
                        } else {
                            actor.exec.heap.young_alloc_limit() as u32
                        };
                        actor.hot.y_top = match &actor.exec.home {
                            ExecutionHome::Beam(b) => b.saved_words.len() as u32,
                            _ => 0,
                        };

                        let raw_pair = {
                            let mut ctx = JitTurnCtx::new(JitRustEnv {
                                exec: &mut actor.exec,
                                module: active_mod,
                                active_mod_id,
                                code_server: Some(cs),
                                atoms: Some(atoms),
                                timer_wheel,
                                outbox,
                                xregs,
                                fregs,
                                kernel: Some(JitKernelHooks {
                                    dir,
                                    events,
                                    terminate_self,
                                    default_young_cap,
                                    default_old_cap,
                                    turn_budget: reduction_budget,
                                }),
                                callout_count: 0,
                            });
                            let mut cur_compiled = compiled;
                            let pair = loop {
                                let p = match cur_compiled
                                    .artifact
                                    .enter_jit_module(&mut actor.hot, &mut ctx)
                                {
                                    Ok(p) => p,
                                    Err(_) => {
                                        ctx.sync_native_depths_into_exec(&actor.hot);
                                        break crate::helpers::RawOutcomePair {
                                            kind: crate::helpers::RAW_KIND_FAULT,
                                            payload: FAULT_BAD_PC as u64,
                                        };
                                    }
                                };
                                let preemp = shared_c.preemption_enabled();
                                if !preemp
                                    && p.kind == RAW_KIND_MODULE_SWITCH
                                    && actor.hot.reds == 0
                                    && !ctx.has_parked_bif()
                                {
                                    actor.hot.reds = u32::MAX;
                                }
                                if p.kind != RAW_KIND_MODULE_SWITCH
                                    || (preemp && actor.hot.reds == 0)
                                    || ctx.has_parked_bif()
                                    || (actor.hot.gates
                                        & dreamvm_core_actor::gate_bits::JIT_EXCLUDE)
                                        != 0
                                    || cs.has_every_process_breakpoints()
                                    || ctx
                                        .rust_env
                                        .kernel
                                        .as_ref()
                                        .is_some_and(|k| k.terminate_self.is_some())
                                {
                                    break p;
                                }
                                let next_mod_id = ctx.active_mod_id;
                                let Some(next_mod) = cs.get_arc_by_id(next_mod_id) else {
                                    break p;
                                };
                                if next_mod.jit_keepalive_ref().is_none()
                                    && cs.coverage_mode() == dreamvm_core_code::CoverageMode::None
                                {
                                    shared_c.try_bind_static_aot(next_mod, cs.sandbox_surface());
                                }
                                let next_compiled = crate::runtime::enterable_code(
                                    next_mod,
                                    actor.hot.pc,
                                    cs.sandbox_surface(),
                                );
                                let Some(next_c) = next_compiled else {
                                    if !cs.boot_in_progress() {
                                        next_mod.note_warmup_call(actor.hot.pc);
                                        if let Some(token) = next_mod.try_claim_tierup(actor.hot.pc)
                                        {
                                            shared_c.compile_in_background(cs, next_mod_id, token);
                                        }
                                    }
                                    break p;
                                };
                                ctx.switch_to_module_in_place(next_mod_id, next_mod);
                                cur_compiled = next_c;
                            };
                            ctx.sync_native_depths_into_exec(&actor.hot);
                            pair
                        };

                        if let ExecutionHome::Beam(beam) = &mut actor.exec.home
                            && let Some(cur_arc) = cs.get_arc_by_id(beam.active_mod_id)
                            && !Arc::ptr_eq(&beam.module, cur_arc)
                        {
                            beam.module = Arc::clone(cur_arc);
                        }

                        if raw_pair.kind == RAW_KIND_INTERPRET {
                            interpret_here = true;
                            continue;
                        }
                        if raw_pair.kind == RAW_KIND_MODULE_SWITCH {
                            let preemp = shared_c.preemption_enabled();
                            if !preemp && actor.hot.reds == 0 && actor.parked_bif_mfa().is_none() {
                                actor.hot.reds = u32::MAX;
                            }
                            if terminate_self.is_some()
                                || (preemp && actor.hot.reds == 0)
                                || actor.parked_bif_mfa().is_some()
                                || (actor.hot.gates & dreamvm_core_actor::gate_bits::JIT_EXCLUDE)
                                    != 0
                                || cs.has_every_process_breakpoints()
                            {
                                break TurnOutcome::YIELD;
                            }
                            continue;
                        }
                        break raw_pair
                            .into_turn_outcome()
                            .unwrap_or(TurnOutcome::fault(FAULT_BAD_PC));
                    };

                    if handle_c.is_some() && reduction_budget != seeded_reds {
                        let used = reduction_budget.saturating_sub(actor.hot.reds);
                        if used <= seeded_reds {
                            actor.hot.reds = seeded_reds - used;
                        } else {
                            actor.hot.reds = 0;
                            let extra = u64::from(used - seeded_reds);
                            let cold = actor.cold_mut();
                            cold.reductions_overdraft =
                                cold.reductions_overdraft.saturating_add(extra);
                        }
                    }
                    outcome
                },
            )
        })
    }
}

#[cfg(test)]
mod spec_verified_tier2_tests {
    use super::*;
    use dreamvm_core_code::FunctionDesc;
    use dreamvm_core_code::type_table::{
        FuncTypeSummary, LazyTypeTable, ModuleTypeTable, NO_SPEC_TEXT, NO_STRING_IDX,
        TypeSourceFlags,
    };

    fn to_code_slice<T: Copy>(
        src: &[T],
    ) -> Box<[T], dreamvm_core_heap::OriginAlloc<dreamvm_core_heap::Code>> {
        let mut out = Vec::with_capacity_in(src.len(), dreamvm_core_heap::OriginAlloc::new());
        out.extend_from_slice(src);
        out.into_boxed_slice()
    }

    fn make_entry_type_module(
        atoms: &AtomTable,
        spec_verified: bool,
        param_tags: TypeTagBits,
        source: TypeSourceFlags,
    ) -> CodeModule {
        let mod_atom = atoms.intern("spec_guard_mod");
        let fun_atom = atoms.intern("work");
        let insns = [
            Insn::pack_rrr(Opcode::BAdd, 0, Reg16::x(0).0, Reg16::x(0).0, Reg16::x(0).0),
            Insn::pack_rrr(Opcode::BReturn, 0, 0, 0, 0),
        ];
        let mut lits = Vec::new();
        let mut attrs_lit = RawWord::nil();
        if spec_verified {
            let key = atoms.intern("dreamvm_spec_verified");
            lits.push(RawWord::atom(ATOM_TRUE));
            lits.push(RawWord::nil());
            lits.push(RawWord::tuple_header(2));
            lits.push(RawWord::atom(key));
            lits.push(RawWord::direct(TAG_CONS, SPACE_LITERAL, 0));
            lits.push(RawWord::direct(TAG_TUPLE, SPACE_LITERAL, 2));
            lits.push(RawWord::nil());
            attrs_lit = RawWord::direct(TAG_CONS, SPACE_LITERAL, 5);
        }
        let mut m = CodeModule::new(mod_atom, &insns, std::sync::Arc::from(lits), &[], 0);
        m.attributes_lit = attrs_lit;
        m.exports.insert((fun_atom, 1), 0);
        m.functions = to_code_slice(&[FunctionDesc {
            fun_atom,
            arity: 1,
            is_exported: true,
            func_info_pc: 0,
            entry_pc: 0,
        }]);
        let mut tbl = ModuleTypeTable::empty();
        tbl.module_name = to_code_slice(b"spec_guard_mod");
        tbl.functions = to_code_slice(&[FuncTypeSummary {
            fun_atom,
            arity: 1,
            is_exported: true,
            source,
            param_offset: 0,
            ret: ParamTypeSummary::any(),
            sig_fingerprint: 1,
            spec_text_idx: NO_SPEC_TEXT,
            fun_name_idx: NO_STRING_IDX,
        }]);
        let mut p = ParamTypeSummary::from_tags(param_tags);
        p.source = source;
        tbl.param_types = to_code_slice(&[p]);
        m.type_table = LazyTypeTable::ready(tbl);
        m
    }

    #[test]
    fn spec_verified_enables_entry_type_plan_and_retains_open_world_guards() {
        let atoms = AtomTable::new();
        let unverified = make_entry_type_module(
            &atoms,
            false,
            TypeTagBits::FINITE_FLOAT,
            TypeSourceFlags::ERLANG_SPEC,
        );
        let plan_unv = discover_tier2_entry_type_plan(
            &unverified,
            &unverified.functions[0],
            0,
            unverified.insns.len(),
            6,
            Some(&atoms),
            &unverified.literal_pool,
        )
        .expect("unverified plan");
        assert!(!plan_unv.spec_verified);
        assert!(matches!(
            plan_unv.param_guards[0],
            Some((EntryParamGuard::FiniteFloat, KnownRegType::FiniteFloat))
        ));

        let verified_float = make_entry_type_module(
            &atoms,
            true,
            TypeTagBits::FINITE_FLOAT,
            TypeSourceFlags::ERLANG_SPEC | TypeSourceFlags::SPEC_VERIFIED,
        );
        let plan_vf = discover_tier2_entry_type_plan(
            &verified_float,
            &verified_float.functions[0],
            0,
            verified_float.insns.len(),
            6,
            Some(&atoms),
            &verified_float.literal_pool,
        )
        .expect("verified float plan");
        assert!(plan_vf.spec_verified);
        assert!(matches!(
            plan_vf.param_guards[0],
            Some((EntryParamGuard::FiniteFloat, KnownRegType::FiniteFloat))
        ));

        let verified_int = make_entry_type_module(
            &atoms,
            true,
            TypeTagBits::INTEGER,
            TypeSourceFlags::ERLANG_SPEC | TypeSourceFlags::SPEC_VERIFIED,
        );
        let plan_vi = discover_tier2_entry_type_plan(
            &verified_int,
            &verified_int.functions[0],
            0,
            verified_int.insns.len(),
            6,
            Some(&atoms),
            &verified_int.literal_pool,
        )
        .expect("verified integer plan");
        assert!(plan_vi.spec_verified);
        assert!(matches!(
            plan_vi.param_guards[0],
            Some((EntryParamGuard::SmallI61 { .. }, KnownRegType::SmallI61))
        ));
    }

    #[test]
    fn jit_compiler_new_for_triple_rejects_unsupported_architectures() {
        use core::str::FromStr as _;

        for unsupported in [
            "riscv64gc-unknown-linux-gnu",
            "s390x-unknown-linux-gnu",
            "i686-unknown-linux-gnu",
            "aarch64_be-unknown-linux-gnu",
        ] {
            let triple = Triple::from_str(unsupported).expect("valid target-lexicon triple");
            let err = JitCompiler::new_for_triple(triple, false, true)
                .err()
                .unwrap_or_else(|| panic!("expected Err for unsupported triple `{unsupported}`"));
            assert!(
                matches!(err, JitCompileError::CodegenError(ref msg) if msg.contains("unsupported JIT target architecture")),
                "unexpected error for `{unsupported}`: {err:?}"
            );
        }
    }

    #[test]
    fn self_loop_float_literal_unboxing_uses_global_literals_on_loaded_modules() {
        let atoms = AtomTable::new();
        let mod_atom = atoms.intern("float_loop_mod");
        let fun_atom = atoms.intern("step");
        let insns = [
            Insn::pack_rrr(
                Opcode::BAdd,
                0,
                Reg16::x(0).0,
                Op16::x_reg(0).0,
                Op16::literal_idx14(0).0,
            ),
            Insn::pack_ri32(Opcode::BCallOnly, 0, 1, 0),
        ];
        // `CodeModule::new` reserves index 0 as `Nil` via `LiteralSnapshot::from_words` when
        // word 0 is `Nil`, placing our boxed float at index 1.
        let lits = vec![
            RawWord::nil(),
            RawWord::float_header(),
            RawWord(1.5_f64.to_bits()),
        ];
        let root_lits = [RawWord::direct(TAG_BOXED, SPACE_LITERAL, 1)];
        let mut m = CodeModule::new(mod_atom, &insns, std::sync::Arc::from(lits), &root_lits, 0);
        m.exports.insert((fun_atom, 1), 0);
        m.functions = to_code_slice(&[FunctionDesc {
            fun_atom,
            arity: 1,
            is_exported: true,
            func_info_pc: 0,
            entry_pc: 0,
        }]);
        let mut tbl = ModuleTypeTable::empty();
        tbl.module_name = to_code_slice(b"float_loop_mod");
        tbl.functions = to_code_slice(&[FuncTypeSummary {
            fun_atom,
            arity: 1,
            is_exported: true,
            source: TypeSourceFlags::ERLANG_SPEC,
            param_offset: 0,
            ret: ParamTypeSummary::any(),
            sig_fingerprint: 1,
            spec_text_idx: NO_SPEC_TEXT,
            fun_name_idx: NO_STRING_IDX,
        }]);
        let mut p = ParamTypeSummary::from_tags(TypeTagBits::FINITE_FLOAT);
        p.source = TypeSourceFlags::ERLANG_SPEC;
        tbl.param_types = to_code_slice(&[p]);
        m.type_table = LazyTypeTable::ready(tbl);

        let mut server = dreamvm_core_code::CodeServer::new();
        let loaded = server.register_module(m);
        assert!(loaded.literal_pool.len() <= 1);

        let global_lits = server.global_literals();
        let is_leader = [true, false];
        let plan = discover_tier2_self_loop(
            &loaded,
            &loaded.functions[0],
            0,
            loaded.insns.len(),
            6,
            None,
            &is_leader,
            0,
            loaded.insns.len(),
            Some(&atoms),
            &global_lits,
        )
        .expect("self-loop plan discovered with relocated float literal");
        assert_eq!(plan.float_mask, 1);
    }
}
