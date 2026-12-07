#![forbid(unsafe_code)]

//! `#![forbid(unsafe_code)]` Cranelift compiler for `dreamvm-core-heap` [`CompiledMatchSpec`]
//! specifications, sealed into RX pages behind `SafeArtifactLoader` (`SAFE_SIG_MATCH_SPEC`).
//!
//! Compiles multi-clause head destructuring, repeated `$1..$N` bindings, guards (arithmetic vs
//! exact equality including IEEE `+0.0` vs `-0.0` and lossless `i61 -> f64` numeric promotion,
//! type predicates, `andalso`/`orelse`/`and`/`or`/`not`, `{element, K, Tuple}`), and common result
//! projections (`true`, `'$_'`, `'$$'`, `$N`, flat tuples) into pure bounds-checked native leaf
//! functions with zero external relocations, zero traps, and zero stackmaps. Rows hitting complex
//! compound comparisons or non-flat body constructors return [`MS_JIT_FALLBACK_INTERP`] (`u64::MAX`)
//! so `dreamvm-core-heap`'s reference interpreter finishes with exact OTP 29 semantics.

use std::cell::RefCell;
use std::sync::Arc;

use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{
    AbiParam, Block, Function, InstBuilder, MemFlagsData as MemFlags, Signature, Value, types,
};
use cranelift_codegen::isa::OwnedTargetIsa;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use dreamvm_core_heap::match_spec::{
    CompiledMatchSpec, CompiledMatchSpecAccel, MS_JIT_FALLBACK_INTERP, MS_JIT_MATCH_ALL_BINDINGS,
    MS_JIT_MATCH_TRUE, MS_JIT_MATCH_TUPLE, MS_JIT_MATCH_WHOLE_ROW, MS_JIT_MATCH_WORD,
    MS_JIT_MAX_SLOTS, MS_JIT_NO_MATCH, MsIrBody, MsIrClause, MsIrCmpOp, MsIrGuard, MsIrOperand,
    MsIrPat, MsIrSpec, MsIrTypeOp, register_match_spec_jit_compiler,
};
use dreamvm_core_word::{
    ATOM_FALSE, ATOM_TRUE, EMPTY_TUPLE_RAW, HDR_BIG_INT, HDR_EXTERNAL_ID, HDR_FLATMAP, HDR_FLOAT,
    HDR_HAMT_NODE, HDR_HEAP_BIN, HDR_REFC_BIN, HDR_SUB_BIN, HDR_SUBTAG_MASK, IMM_ATOM_TAG,
    IMM_BYTE_MASK, IMM_PID_TAG, IMM_PORT_TAG, NIL_RAW, NON_VALUE_RAW, RawWord, SPACE_DETACHED,
    TAG_BOXED, TAG_CONS, TAG_MASK, TAG_SMALL, TAG_TUPLE,
};
use target_lexicon::Triple;

use crate::compiler::target_call_conv;
use crate::runtime::JitCompileError;
use crate::safe_loader::SealedNativeArtifact;

const DETACHED_CONS_LOW5: i64 = (((SPACE_DETACHED as u64) << 3) | TAG_CONS) as i64;
const DETACHED_TUPLE_LOW5: i64 = (((SPACE_DETACHED as u64) << 3) | TAG_TUPLE) as i64;
const DETACHED_BOXED_LOW5: i64 = (((SPACE_DETACHED as u64) << 3) | TAG_BOXED) as i64;
const ATOM_TRUE_RAW: i64 = RawWord::atom(ATOM_TRUE).0 as i64;
const ATOM_FALSE_RAW: i64 = RawWord::atom(ATOM_FALSE).0 as i64;
const MAX_EXACT_F64_ABS_I64: i64 = 1_i64 << 53;

/// Sealed RX native `MatchSpec` evaluator implementing [`CompiledMatchSpecAccel`].
struct JitCompiledMatchSpec {
    artifact: SealedNativeArtifact,
}

impl CompiledMatchSpecAccel for JitCompiledMatchSpec {
    #[inline]
    fn eval_row(
        &self,
        root: RawWord,
        row_words: &[RawWord],
        out_slots: &mut [RawWord; MS_JIT_MAX_SLOTS],
    ) -> u64 {
        self.artifact
            .enter_match_spec(root, row_words, out_slots)
            .unwrap_or(MS_JIT_FALLBACK_INTERP)
    }
}

/// Cranelift `MatchSpec` compiler (`#![forbid(unsafe_code)]`).
pub struct MatchSpecJitCompiler {
    isa: OwnedTargetIsa,
}

impl MatchSpecJitCompiler {
    /// Creates a host-ISA `MatchSpec` compiler.
    fn new_host() -> Result<Self, JitCompileError> {
        let mut flag_builder = settings::builder();
        let _ = flag_builder.set("opt_level", "speed");
        let _ = flag_builder.set("preserve_frame_pointers", "true");
        #[cfg(not(debug_assertions))]
        let _ = flag_builder.set("enable_verifier", "false");
        let isa_builder = crate::compiler::host_isa_builder()?;
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
        Ok(Self { isa })
    }

    /// Compiles match-spec IR for an explicit target and returns bytes and optional disassembly.
    /// Use it for offline machine-code and calling-convention inspection.
    pub fn compile_ir_for_triple(
        triple: Triple,
        want_disasm: bool,
        spec: &MsIrSpec,
    ) -> Result<(Vec<u8>, Option<String>), JitCompileError> {
        let mut flag_builder = settings::builder();
        let _ = flag_builder.set("opt_level", "speed");
        let _ = flag_builder.set("preserve_frame_pointers", "true");
        #[cfg(not(debug_assertions))]
        let _ = flag_builder.set("enable_verifier", "false");
        crate::compiler::ensure_supported_jit_arch(triple.architecture)?;
        let isa_builder = cranelift_codegen::isa::lookup(triple)
            .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
        Self { isa }.compile_ir_raw(spec, want_disasm)
    }

    /// Compiles `spec` to raw machine-code bytes and optional VCode disassembly, verifying zero
    /// external relocations, zero traps, and zero stackmaps.
    fn compile_ir_raw(
        &self,
        spec: &MsIrSpec,
        want_disasm: bool,
    ) -> Result<(Vec<u8>, Option<String>), JitCompileError> {
        validate_ir_spec(spec)?;
        let ptr_ty = self.isa.pointer_type();
        if ptr_ty != types::I64 {
            return Err(JitCompileError::CodegenError(
                "MatchSpec JIT requires 64-bit target pointer width".to_owned(),
            ));
        }

        let call_conv = target_call_conv(self.isa.triple());
        let mut sig = Signature::new(call_conv);
        sig.params.push(AbiParam::new(types::I64)); // root: u64
        sig.params.push(AbiParam::new(ptr_ty)); // words_ptr: *const u64
        sig.params.push(AbiParam::new(ptr_ty)); // words_len: usize
        sig.params.push(AbiParam::new(ptr_ty)); // out_ptr: *mut u64
        sig.returns.push(AbiParam::new(types::I64)); // status: u64

        let mut func =
            Function::with_name_signature(cranelift_codegen::ir::UserFuncName::user(0, 0), sig);
        let mut fn_ctx = FunctionBuilderContext::new();
        {
            let mut bx = FunctionBuilder::new(&mut func, &mut fn_ctx);
            let entry_blk = bx.create_block();
            bx.append_block_params_for_function_params(entry_blk);
            bx.switch_to_block(entry_blk);

            let params = bx.block_params(entry_blk);
            let val_root = params[0];
            let val_words_ptr = params[1];
            let val_words_len = params[2];
            let val_out_ptr = params[3];

            let mut slot_vars = Vec::with_capacity(spec.slots);
            let non_val = bx.ins().iconst(types::I64, NON_VALUE_RAW as i64);
            for _ in 0..spec.slots {
                let v = bx.declare_var(types::I64);
                bx.def_var(v, non_val);
                slot_vars.push(v);
            }

            let fallback_blk = bx.create_block();
            let no_match_blk = bx.create_block();
            let first_clause_blk = bx.create_block();
            bx.ins().jump(first_clause_blk, &[]);

            let mut lower = MsFuncLower {
                val_root,
                val_words_ptr,
                val_words_len,
                val_out_ptr,
                slots: spec.slots,
                slot_vars,
                fallback_blk,
            };

            let mut cur_clause_blk = first_clause_blk;
            for (idx, clause) in spec.clauses.iter().enumerate() {
                let next_fail_blk = if idx + 1 < spec.clauses.len() {
                    bx.create_block()
                } else {
                    no_match_blk
                };
                bx.switch_to_block(cur_clause_blk);
                lower.emit_clause(&mut bx, clause, next_fail_blk);
                cur_clause_blk = next_fail_blk;
            }

            bx.switch_to_block(no_match_blk);
            let ret_none = bx.ins().iconst(types::I64, MS_JIT_NO_MATCH as i64);
            bx.ins().return_(&[ret_none]);

            bx.switch_to_block(fallback_blk);
            let ret_fb = bx.ins().iconst(types::I64, MS_JIT_FALLBACK_INTERP as i64);
            bx.ins().return_(&[ret_fb]);

            bx.seal_all_blocks();
            bx.finalize();
        }

        let mut ctx = Context::for_function(func);
        ctx.set_disasm(want_disasm);
        let mut ctrl = ControlPlane::default();
        let compiled = ctx
            .compile(&*self.isa, &mut ctrl)
            .map_err(|e| JitCompileError::CodegenError(format!("{e:?}")))?;

        let relocs = compiled.buffer.relocs().len();
        let traps = compiled.buffer.traps().len();
        let stackmaps = compiled.buffer.user_stack_maps().len();
        if relocs != 0 {
            return Err(JitCompileError::LoaderError(
                crate::runtime::SafeLoaderError::UnexpectedRelocations(relocs),
            ));
        }
        if traps != 0 {
            return Err(JitCompileError::LoaderError(
                crate::runtime::SafeLoaderError::UnexpectedTraps(traps),
            ));
        }
        if stackmaps != 0 {
            return Err(JitCompileError::LoaderError(
                crate::runtime::SafeLoaderError::UnexpectedStackMaps(stackmaps),
            ));
        }

        let code = compiled.buffer.data().to_vec();
        let disasm = compiled.vcode.clone();
        Ok((code, disasm))
    }
}

fn validate_ir_spec(spec: &MsIrSpec) -> Result<(), JitCompileError> {
    if spec.slots > MS_JIT_MAX_SLOTS || spec.clauses.is_empty() {
        return Err(JitCompileError::CodegenError(
            "MatchSpec IR exceeds slot limit or has zero clauses".to_owned(),
        ));
    }
    for clause in &spec.clauses {
        validate_ir_pat(&clause.head, spec.slots)?;
        for guard in &clause.guards {
            validate_ir_guard(guard, spec.slots)?;
        }
        validate_ir_body(&clause.body, spec.slots)?;
    }
    Ok(())
}

fn validate_ir_slot(slot: u16, slots: usize) -> Result<(), JitCompileError> {
    if usize::from(slot) >= slots {
        return Err(JitCompileError::CodegenError(format!(
            "MatchSpec IR variable slot {slot} out of bounds for {slots} slots"
        )));
    }
    Ok(())
}

fn validate_ir_pat(pat: &MsIrPat, slots: usize) -> Result<(), JitCompileError> {
    match pat {
        MsIrPat::Wildcard
        | MsIrPat::Nil
        | MsIrPat::Imm(_)
        | MsIrPat::BoxedFloat(_)
        | MsIrPat::CompoundTagFallback(_) => Ok(()),
        MsIrPat::Var(slot) => validate_ir_slot(*slot, slots),
        MsIrPat::Tuple(elems) => {
            let max_off = elems
                .len()
                .checked_add(1)
                .and_then(|n| n.checked_mul(8))
                .and_then(|b| i32::try_from(b).ok());
            if max_off.is_none() {
                return Err(JitCompileError::CodegenError(
                    "MatchSpec IR tuple pattern exceeds native offset range".to_owned(),
                ));
            }
            for elem in elems {
                validate_ir_pat(elem, slots)?;
            }
            Ok(())
        }
        MsIrPat::Cons(hd, tl) => {
            validate_ir_pat(hd, slots)?;
            validate_ir_pat(tl, slots)
        }
    }
}

fn validate_ir_operand(op: &MsIrOperand, slots: usize) -> Result<(), JitCompileError> {
    match op {
        MsIrOperand::Var(slot) => validate_ir_slot(*slot, slots),
        MsIrOperand::Imm(_) | MsIrOperand::ConstFloat(_) | MsIrOperand::WholeRow => Ok(()),
        MsIrOperand::TupleElem1Based {
            tuple,
            index_1based,
        } => {
            let valid_off = *index_1based >= 1
                && index_1based
                    .checked_add(1)
                    .and_then(|n| i64::try_from(n).ok())
                    .is_some()
                && index_1based
                    .checked_mul(8)
                    .and_then(|b| i32::try_from(b).ok())
                    .is_some();
            if !valid_off {
                return Err(JitCompileError::CodegenError(format!(
                    "MatchSpec IR tuple element index {index_1based} out of range"
                )));
            }
            validate_ir_operand(tuple, slots)
        }
    }
}

fn validate_ir_guard(guard: &MsIrGuard, slots: usize) -> Result<(), JitCompileError> {
    match guard {
        MsIrGuard::BoolConst(_) | MsIrGuard::FallbackInterp => Ok(()),
        MsIrGuard::OperandBool(op) | MsIrGuard::IsType { arg: op, .. } => {
            validate_ir_operand(op, slots)
        }
        MsIrGuard::Cmp { lhs, rhs, .. } => {
            validate_ir_operand(lhs, slots)?;
            validate_ir_operand(rhs, slots)
        }
        MsIrGuard::Not(inner) => validate_ir_guard(inner, slots),
        MsIrGuard::AndAlso(items) | MsIrGuard::OrElse(items) => {
            if items.is_empty() {
                return Err(JitCompileError::CodegenError(
                    "MatchSpec IR short-circuit boolean group cannot be empty".to_owned(),
                ));
            }
            for item in items {
                validate_ir_guard(item, slots)?;
            }
            Ok(())
        }
        MsIrGuard::And(items) | MsIrGuard::Or(items) => {
            for item in items {
                validate_ir_guard(item, slots)?;
            }
            Ok(())
        }
    }
}

fn validate_ir_body(body: &MsIrBody, slots: usize) -> Result<(), JitCompileError> {
    match body {
        MsIrBody::True | MsIrBody::WholeRow | MsIrBody::AllBindings | MsIrBody::FallbackInterp => {
            Ok(())
        }
        MsIrBody::Operand(op) => validate_ir_operand(op, slots),
        MsIrBody::FlatTuple(elems) => {
            if elems.len() > MS_JIT_MAX_SLOTS {
                return Err(JitCompileError::CodegenError(
                    "MatchSpec tuple projection exceeds native result slots".to_owned(),
                ));
            }
            for elem in elems {
                validate_ir_operand(elem, slots)?;
            }
            Ok(())
        }
    }
}

thread_local! {
    static THREAD_MS_JIT_COMPILER: RefCell<Option<MatchSpecJitCompiler>> = const { RefCell::new(None) };
}

fn compile_match_spec_hook(ms: &CompiledMatchSpec) -> Option<Arc<dyn CompiledMatchSpecAccel>> {
    let ir = ms.export_jit_ir()?;
    THREAD_MS_JIT_COMPILER.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.is_none() {
            *borrow = MatchSpecJitCompiler::new_host().ok();
        }
        let compiler = borrow.as_ref()?;
        let (code, _) = compiler.compile_ir_raw(&ir, false).ok()?;
        let artifact = SealedNativeArtifact::seal_match_spec(&code).ok()?;
        Some(Arc::new(JitCompiledMatchSpec { artifact }) as Arc<dyn CompiledMatchSpecAccel>)
    })
}

/// Installs `dreamvm-core-jit`'s Cranelift `MatchSpec` compiler hook into `dreamvm-core-heap`.
/// Safe to call any number of times.
pub fn install_match_spec_jit_hook() {
    register_match_spec_jit_compiler(compile_match_spec_hook);
}

struct MsFuncLower {
    val_root: Value,
    val_words_ptr: Value,
    val_words_len: Value,
    val_out_ptr: Value,
    slots: usize,
    slot_vars: Vec<Variable>,
    fallback_blk: Block,
}

impl MsFuncLower {
    fn emit_clause(&mut self, bx: &mut FunctionBuilder<'_>, clause: &MsIrClause, fail_blk: Block) {
        if self.slots > 0 {
            let non_val = bx.ins().iconst(types::I64, NON_VALUE_RAW as i64);
            for &v in &self.slot_vars {
                bx.def_var(v, non_val);
            }
        }
        let mut bound_mask = 0u32;
        self.emit_pat(bx, &clause.head, self.val_root, &mut bound_mask, fail_blk);

        for guard in &clause.guards {
            let bval = self.emit_guard_bool(bx, guard, fail_blk);
            let next_blk = bx.create_block();
            let is_true = bx.ins().icmp_imm(IntCC::NotEqual, bval, 0);
            bx.ins().brif(is_true, next_blk, &[], fail_blk, &[]);
            bx.switch_to_block(next_blk);
        }

        self.emit_body(bx, &clause.body);
    }

    /// Emits a check that if `w` is a direct pointer (`TAG_CONS | TAG_TUPLE | TAG_BOXED`), its
    /// space bits MUST be `SPACE_DETACHED` (`3`), otherwise jumps to `fallback_blk`.
    fn guard_detached_if_ptr(&self, bx: &mut FunctionBuilder<'_>, w: Value) {
        let tag = bx.ins().band_imm(w, TAG_MASK as i64);
        let tag_m2 = bx.ins().iadd_imm(tag, -2);
        let is_ptr = bx.ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, tag_m2, 2);
        let chk_space_blk = bx.create_block();
        let ok_blk = bx.create_block();
        bx.ins().brif(is_ptr, chk_space_blk, &[], ok_blk, &[]);

        bx.switch_to_block(chk_space_blk);
        let space_bits = bx.ins().band_imm(w, 0b11_000);
        let is_det = bx.ins().icmp_imm(
            IntCC::Equal,
            space_bits,
            ((SPACE_DETACHED as u64) << 3) as i64,
        );
        bx.ins().brif(is_det, ok_blk, &[], self.fallback_blk, &[]);

        bx.switch_to_block(ok_blk);
    }

    fn emit_pat(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        pat: &MsIrPat,
        subject: Value,
        bound_mask: &mut u32,
        fail_blk: Block,
    ) {
        match pat {
            MsIrPat::Wildcard => {}
            MsIrPat::Nil => {
                let ok_blk = bx.create_block();
                let eq = bx.ins().icmp_imm(IntCC::Equal, subject, NIL_RAW as i64);
                bx.ins().brif(eq, ok_blk, &[], fail_blk, &[]);
                bx.switch_to_block(ok_blk);
            }
            MsIrPat::Imm(raw) => {
                let ok_blk = bx.create_block();
                let eq = bx.ins().icmp_imm(IntCC::Equal, subject, raw.0 as i64);
                bx.ins().brif(eq, ok_blk, &[], fail_blk, &[]);
                bx.switch_to_block(ok_blk);
            }
            MsIrPat::BoxedFloat(expected_bits) => {
                self.guard_detached_if_ptr(bx, subject);
                let low5 = bx.ins().band_imm(subject, 0x1F);
                let is_box = bx.ins().icmp_imm(IntCC::Equal, low5, DETACHED_BOXED_LOW5);
                let b_bounds = bx.create_block();
                bx.ins().brif(is_box, b_bounds, &[], fail_blk, &[]);

                bx.switch_to_block(b_bounds);
                let idx = bx.ins().ushr_imm(subject, 5);
                let end_idx = bx.ins().iadd_imm(idx, 2);
                let in_b =
                    bx.ins()
                        .icmp(IntCC::UnsignedLessThanOrEqual, end_idx, self.val_words_len);
                let b_hdr = bx.create_block();
                bx.ins().brif(in_b, b_hdr, &[], fail_blk, &[]);

                bx.switch_to_block(b_hdr);
                let byte_off = bx.ins().ishl_imm(idx, 3);
                let ptr = bx.ins().iadd(self.val_words_ptr, byte_off);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
                let subtag = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                let is_flt = bx.ins().icmp_imm(IntCC::Equal, subtag, HDR_FLOAT as i64);
                let b_bits = bx.create_block();
                bx.ins().brif(is_flt, b_bits, &[], fail_blk, &[]);

                bx.switch_to_block(b_bits);
                let bits = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 8);
                let exp_v = bx.ins().iconst(types::I64, *expected_bits as i64);
                let eq_bits = bx.ins().icmp(IntCC::Equal, bits, exp_v);
                let ok_blk = bx.create_block();
                bx.ins().brif(eq_bits, ok_blk, &[], fail_blk, &[]);
                bx.switch_to_block(ok_blk);
            }
            MsIrPat::CompoundTagFallback(expected_tag) => {
                let tag = bx.ins().band_imm(subject, TAG_MASK as i64);
                let eq = bx.ins().icmp_imm(IntCC::Equal, tag, *expected_tag as i64);
                bx.ins().brif(eq, self.fallback_blk, &[], fail_blk, &[]);
                let unreachable_cont = bx.create_block();
                bx.switch_to_block(unreachable_cont);
            }
            MsIrPat::Var(slot) => {
                let s = usize::from(*slot);
                let bit = 1u32 << s;
                if (*bound_mask & bit) == 0 {
                    *bound_mask |= bit;
                    bx.def_var(self.slot_vars[s], subject);
                } else {
                    let prev = bx.use_var(self.slot_vars[s]);
                    let ok_blk = bx.create_block();
                    let neq_blk = bx.create_block();
                    let eq_word = bx.ins().icmp(IntCC::Equal, prev, subject);
                    bx.ins().brif(eq_word, ok_blk, &[], neq_blk, &[]);

                    bx.switch_to_block(neq_blk);
                    let p_tag = bx.ins().band_imm(prev, TAG_MASK as i64);
                    let s_tag = bx.ins().band_imm(subject, TAG_MASK as i64);
                    let same_tag = bx.ins().icmp(IntCC::Equal, p_tag, s_tag);
                    let tag_m2 = bx.ins().iadd_imm(p_tag, -2);
                    let is_ptr = bx.ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, tag_m2, 2);
                    let both_same_ptr = bx.ins().band(same_tag, is_ptr);
                    self.emit_exact_eq_same_ptr_or_fallback(
                        bx,
                        both_same_ptr,
                        prev,
                        subject,
                        ok_blk,
                        fail_blk,
                    );
                    bx.switch_to_block(ok_blk);
                }
            }
            MsIrPat::Tuple(elems) => {
                if elems.is_empty() {
                    let ok_blk = bx.create_block();
                    let eq = bx
                        .ins()
                        .icmp_imm(IntCC::Equal, subject, EMPTY_TUPLE_RAW as i64);
                    bx.ins().brif(eq, ok_blk, &[], fail_blk, &[]);
                    bx.switch_to_block(ok_blk);
                    return;
                }
                self.guard_detached_if_ptr(bx, subject);
                let arity = elems.len();
                let low5 = bx.ins().band_imm(subject, 0x1F);
                let is_tup = bx.ins().icmp_imm(IntCC::Equal, low5, DETACHED_TUPLE_LOW5);
                let b_bounds = bx.create_block();
                bx.ins().brif(is_tup, b_bounds, &[], fail_blk, &[]);

                bx.switch_to_block(b_bounds);
                let idx = bx.ins().ushr_imm(subject, 5);
                let end_idx = bx.ins().iadd_imm(idx, (1 + arity) as i64);
                let in_b =
                    bx.ins()
                        .icmp(IntCC::UnsignedLessThanOrEqual, end_idx, self.val_words_len);
                let b_hdr = bx.create_block();
                bx.ins().brif(in_b, b_hdr, &[], fail_blk, &[]);

                bx.switch_to_block(b_hdr);
                let byte_off = bx.ins().ishl_imm(idx, 3);
                let base_ptr = bx.ins().iadd(self.val_words_ptr, byte_off);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), base_ptr, 0);
                let expected_hdr = bx
                    .ins()
                    .iconst(types::I64, RawWord::tuple_header(arity).0 as i64);
                let ok_hdr = bx.ins().icmp(IntCC::Equal, hdr, expected_hdr);
                let b_elems = bx.create_block();
                bx.ins().brif(ok_hdr, b_elems, &[], fail_blk, &[]);

                bx.switch_to_block(b_elems);
                for (i, sub_pat) in elems.iter().enumerate() {
                    if matches!(sub_pat, MsIrPat::Wildcard) {
                        continue;
                    }
                    let elem_val = bx.ins().load(
                        types::I64,
                        MemFlags::trusted(),
                        base_ptr,
                        ((i + 1) * 8) as i32,
                    );
                    self.emit_pat(bx, sub_pat, elem_val, bound_mask, fail_blk);
                }
            }
            MsIrPat::Cons(hd_pat, tl_pat) => {
                self.guard_detached_if_ptr(bx, subject);
                let low5 = bx.ins().band_imm(subject, 0x1F);
                let is_cons = bx.ins().icmp_imm(IntCC::Equal, low5, DETACHED_CONS_LOW5);
                let b_bounds = bx.create_block();
                bx.ins().brif(is_cons, b_bounds, &[], fail_blk, &[]);

                bx.switch_to_block(b_bounds);
                let idx = bx.ins().ushr_imm(subject, 5);
                let end_idx = bx.ins().iadd_imm(idx, 2);
                let in_b =
                    bx.ins()
                        .icmp(IntCC::UnsignedLessThanOrEqual, end_idx, self.val_words_len);
                let b_cells = bx.create_block();
                bx.ins().brif(in_b, b_cells, &[], fail_blk, &[]);

                bx.switch_to_block(b_cells);
                let byte_off = bx.ins().ishl_imm(idx, 3);
                let base_ptr = bx.ins().iadd(self.val_words_ptr, byte_off);
                if !matches!(hd_pat.as_ref(), MsIrPat::Wildcard) {
                    let hd_val = bx.ins().load(types::I64, MemFlags::trusted(), base_ptr, 0);
                    self.emit_pat(bx, hd_pat, hd_val, bound_mask, fail_blk);
                }
                if !matches!(tl_pat.as_ref(), MsIrPat::Wildcard) {
                    let tl_val = bx.ins().load(types::I64, MemFlags::trusted(), base_ptr, 8);
                    self.emit_pat(bx, tl_pat, tl_val, bound_mask, fail_blk);
                }
            }
        }
    }

    fn emit_exact_eq_same_ptr_or_fallback(
        &self,
        bx: &mut FunctionBuilder<'_>,
        both_same_ptr: Value,
        a: Value,
        b: Value,
        eq_blk: Block,
        neq_blk: Block,
    ) {
        let ptr_chk_blk = bx.create_block();
        bx.ins().brif(both_same_ptr, ptr_chk_blk, &[], neq_blk, &[]);

        bx.switch_to_block(ptr_chk_blk);
        self.guard_detached_if_ptr(bx, a);
        self.guard_detached_if_ptr(bx, b);
        let a_low5 = bx.ins().band_imm(a, 0x1F);
        let b_low5 = bx.ins().band_imm(b, 0x1F);
        let a_box = bx.ins().icmp_imm(IntCC::Equal, a_low5, DETACHED_BOXED_LOW5);
        let b_box = bx.ins().icmp_imm(IntCC::Equal, b_low5, DETACHED_BOXED_LOW5);
        let both_box = bx.ins().band(a_box, b_box);
        let flt_chk_blk = bx.create_block();
        bx.ins()
            .brif(both_box, flt_chk_blk, &[], self.fallback_blk, &[]);

        bx.switch_to_block(flt_chk_blk);
        let idx_a = bx.ins().ushr_imm(a, 5);
        let idx_b = bx.ins().ushr_imm(b, 5);
        let end_a = bx.ins().iadd_imm(idx_a, 2);
        let end_b = bx.ins().iadd_imm(idx_b, 2);
        let in_a = bx
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, end_a, self.val_words_len);
        let in_b = bx
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, end_b, self.val_words_len);
        let both_in = bx.ins().band(in_a, in_b);
        let flt_load_blk = bx.create_block();
        bx.ins()
            .brif(both_in, flt_load_blk, &[], self.fallback_blk, &[]);

        bx.switch_to_block(flt_load_blk);
        let off_a = bx.ins().ishl_imm(idx_a, 3);
        let off_b = bx.ins().ishl_imm(idx_b, 3);
        let ptr_a = bx.ins().iadd(self.val_words_ptr, off_a);
        let ptr_b = bx.ins().iadd(self.val_words_ptr, off_b);
        let hdr_a = bx.ins().load(types::I64, MemFlags::trusted(), ptr_a, 0);
        let hdr_b = bx.ins().load(types::I64, MemFlags::trusted(), ptr_b, 0);
        let sub_a = bx.ins().band_imm(hdr_a, HDR_SUBTAG_MASK as i64);
        let sub_b = bx.ins().band_imm(hdr_b, HDR_SUBTAG_MASK as i64);
        let is_fa = bx.ins().icmp_imm(IntCC::Equal, sub_a, HDR_FLOAT as i64);
        let is_fb = bx.ins().icmp_imm(IntCC::Equal, sub_b, HDR_FLOAT as i64);
        let both_flt = bx.ins().band(is_fa, is_fb);
        let flt_cmp_blk = bx.create_block();
        bx.ins()
            .brif(both_flt, flt_cmp_blk, &[], self.fallback_blk, &[]);

        bx.switch_to_block(flt_cmp_blk);
        let bits_a = bx.ins().load(types::I64, MemFlags::trusted(), ptr_a, 8);
        let bits_b = bx.ins().load(types::I64, MemFlags::trusted(), ptr_b, 8);
        let same_bits = bx.ins().icmp(IntCC::Equal, bits_a, bits_b);
        bx.ins().brif(same_bits, eq_blk, &[], neq_blk, &[]);
    }

    /// Evaluates a non-`ConstFloat` operand to a `RawWord` `Value`, branching to `fail_blk` if
    /// `{element, K, Tuple}` fails (`badarg`).
    fn emit_operand_word(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        op: &MsIrOperand,
        fail_blk: Block,
    ) -> Option<Value> {
        match op {
            MsIrOperand::Var(slot) => Some(bx.use_var(self.slot_vars[usize::from(*slot)])),
            MsIrOperand::Imm(raw) => Some(bx.ins().iconst(types::I64, raw.0 as i64)),
            MsIrOperand::ConstFloat(_) => None,
            MsIrOperand::WholeRow => Some(self.val_root),
            MsIrOperand::TupleElem1Based {
                tuple,
                index_1based,
            } => {
                let Some(tup_w) = self.emit_operand_word(bx, tuple, fail_blk) else {
                    bx.ins().jump(fail_blk, &[]);
                    let cont = bx.create_block();
                    bx.switch_to_block(cont);
                    return Some(bx.ins().iconst(types::I64, NIL_RAW as i64));
                };
                self.guard_detached_if_ptr(bx, tup_w);
                let low5 = bx.ins().band_imm(tup_w, 0x1F);
                let is_tup = bx.ins().icmp_imm(IntCC::Equal, low5, DETACHED_TUPLE_LOW5);
                let b_bounds = bx.create_block();
                bx.ins().brif(is_tup, b_bounds, &[], fail_blk, &[]);

                bx.switch_to_block(b_bounds);
                let idx = bx.ins().ushr_imm(tup_w, 5);
                let end_idx = bx.ins().iadd_imm(idx, (1 + *index_1based) as i64);
                let in_b =
                    bx.ins()
                        .icmp(IntCC::UnsignedLessThanOrEqual, end_idx, self.val_words_len);
                let b_hdr = bx.create_block();
                bx.ins().brif(in_b, b_hdr, &[], fail_blk, &[]);

                bx.switch_to_block(b_hdr);
                let byte_off = bx.ins().ishl_imm(idx, 3);
                let base_ptr = bx.ins().iadd(self.val_words_ptr, byte_off);
                let hdr = bx.ins().load(types::I64, MemFlags::trusted(), base_ptr, 0);
                let subtag = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                let is_hdr_tup =
                    bx.ins()
                        .icmp_imm(IntCC::Equal, subtag, dreamvm_core_word::HDR_TUPLE as i64);
                let arity = bx.ins().ushr_imm(hdr, 15);
                let has_elem = bx.ins().icmp_imm(
                    IntCC::UnsignedGreaterThanOrEqual,
                    arity,
                    *index_1based as i64,
                );
                let ok_tup = bx.ins().band(is_hdr_tup, has_elem);
                let ok_blk = bx.create_block();
                bx.ins().brif(ok_tup, ok_blk, &[], fail_blk, &[]);

                bx.switch_to_block(ok_blk);
                let elem = bx.ins().load(
                    types::I64,
                    MemFlags::trusted(),
                    base_ptr,
                    (*index_1based * 8) as i32,
                );
                Some(elem)
            }
        }
    }

    /// Attempts to extract a lossless `types::F64` from an `MsIrOperand`:
    /// returns `(ok_i8, f64_val)` where `ok_i8 == 1` iff `op` is a `BoxedFloat`, `ConstFloat`, or
    /// `SmallI61` with `|val| <= 2^53`.
    fn emit_try_numeric_f64(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        op: &MsIrOperand,
        fail_blk: Block,
    ) -> (Value, Value) {
        if let MsIrOperand::ConstFloat(cf) = op {
            let one = bx.ins().iconst(types::I8, 1);
            let fv = bx.ins().f64const(*cf);
            return (one, fv);
        }
        let w = self
            .emit_operand_word(bx, op, fail_blk)
            .expect("ConstFloat handled above");
        self.emit_word_to_f64_checked(bx, w)
    }

    fn emit_word_to_f64_checked(&self, bx: &mut FunctionBuilder<'_>, w: Value) -> (Value, Value) {
        let merge_blk = bx.create_block();
        bx.append_block_param(merge_blk, types::I8);
        bx.append_block_param(merge_blk, types::F64);

        let z_i8 = bx.ins().iconst(types::I8, 0);
        let one_i8 = bx.ins().iconst(types::I8, 1);
        let z_f64 = bx.ins().f64const(0.0);

        let tag = bx.ins().band_imm(w, TAG_MASK as i64);
        let is_small = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
        let small_blk = bx.create_block();
        let non_small_blk = bx.create_block();
        bx.ins().brif(is_small, small_blk, &[], non_small_blk, &[]);

        bx.switch_to_block(small_blk);
        let sval = bx.ins().sshr_imm(w, 3);
        let biased = bx.ins().iadd_imm(sval, MAX_EXACT_F64_ABS_I64);
        let fits_f64 = bx.ins().icmp_imm(
            IntCC::UnsignedLessThanOrEqual,
            biased,
            2 * MAX_EXACT_F64_ABS_I64,
        );
        let small_conv_blk = bx.create_block();
        bx.ins().brif(
            fits_f64,
            small_conv_blk,
            &[],
            merge_blk,
            &[z_i8.into(), z_f64.into()],
        );
        bx.switch_to_block(small_conv_blk);
        let conv_f = bx.ins().fcvt_from_sint(types::F64, sval);
        bx.ins().jump(merge_blk, &[one_i8.into(), conv_f.into()]);

        bx.switch_to_block(non_small_blk);
        self.guard_detached_if_ptr(bx, w);
        let low5 = bx.ins().band_imm(w, 0x1F);
        let is_box = bx.ins().icmp_imm(IntCC::Equal, low5, DETACHED_BOXED_LOW5);
        let box_blk = bx.create_block();
        bx.ins().brif(
            is_box,
            box_blk,
            &[],
            merge_blk,
            &[z_i8.into(), z_f64.into()],
        );

        bx.switch_to_block(box_blk);
        let idx = bx.ins().ushr_imm(w, 5);
        let end_idx = bx.ins().iadd_imm(idx, 2);
        let in_b = bx
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, end_idx, self.val_words_len);
        let hdr_blk = bx.create_block();
        bx.ins()
            .brif(in_b, hdr_blk, &[], merge_blk, &[z_i8.into(), z_f64.into()]);

        bx.switch_to_block(hdr_blk);
        let byte_off = bx.ins().ishl_imm(idx, 3);
        let ptr = bx.ins().iadd(self.val_words_ptr, byte_off);
        let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
        let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
        let is_flt = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLOAT as i64);
        let load_flt_blk = bx.create_block();
        bx.ins().brif(
            is_flt,
            load_flt_blk,
            &[],
            merge_blk,
            &[z_i8.into(), z_f64.into()],
        );

        bx.switch_to_block(load_flt_blk);
        let fval = bx.ins().load(types::F64, MemFlags::trusted(), ptr, 8);
        bx.ins().jump(merge_blk, &[one_i8.into(), fval.into()]);

        bx.switch_to_block(merge_blk);
        let params = bx.block_params(merge_blk);
        (params[0], params[1])
    }

    /// Evaluates `guard` to `types::I8` (`1` = `true`, `0` = `false`).
    /// Branches to `fail_blk` if a guard expression evaluates to a non-boolean (`Fail` in OTP),
    /// or to `self.fallback_blk` if full interpreter precision is needed.
    fn emit_guard_bool(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        guard: &MsIrGuard,
        fail_blk: Block,
    ) -> Value {
        match guard {
            MsIrGuard::BoolConst(b) => bx.ins().iconst(types::I8, i64::from(*b)),
            MsIrGuard::OperandBool(op) => {
                let Some(w) = self.emit_operand_word(bx, op, fail_blk) else {
                    bx.ins().jump(fail_blk, &[]);
                    let cont = bx.create_block();
                    bx.switch_to_block(cont);
                    return bx.ins().iconst(types::I8, 0);
                };
                let is_t = bx.ins().icmp_imm(IntCC::Equal, w, ATOM_TRUE_RAW);
                let is_f = bx.ins().icmp_imm(IntCC::Equal, w, ATOM_FALSE_RAW);
                let is_bool = bx.ins().bor(is_t, is_f);
                let ok_blk = bx.create_block();
                bx.ins().brif(is_bool, ok_blk, &[], fail_blk, &[]);
                bx.switch_to_block(ok_blk);
                is_t
            }
            MsIrGuard::Not(inner) => {
                let b = self.emit_guard_bool(bx, inner, fail_blk);
                bx.ins().bxor_imm(b, 1)
            }
            MsIrGuard::AndAlso(items) => {
                let merge_blk = bx.create_block();
                bx.append_block_param(merge_blk, types::I8);
                let z_i8 = bx.ins().iconst(types::I8, 0);
                for (i, item) in items.iter().enumerate() {
                    let b = self.emit_guard_bool(bx, item, fail_blk);
                    if i + 1 == items.len() {
                        bx.ins().jump(merge_blk, &[b.into()]);
                    } else {
                        let next_blk = bx.create_block();
                        let cond = bx.ins().icmp_imm(IntCC::NotEqual, b, 0);
                        bx.ins()
                            .brif(cond, next_blk, &[], merge_blk, &[z_i8.into()]);
                        bx.switch_to_block(next_blk);
                    }
                }
                bx.switch_to_block(merge_blk);
                bx.block_params(merge_blk)[0]
            }
            MsIrGuard::OrElse(items) => {
                let merge_blk = bx.create_block();
                bx.append_block_param(merge_blk, types::I8);
                let one_i8 = bx.ins().iconst(types::I8, 1);
                for (i, item) in items.iter().enumerate() {
                    let b = self.emit_guard_bool(bx, item, fail_blk);
                    if i + 1 == items.len() {
                        bx.ins().jump(merge_blk, &[b.into()]);
                    } else {
                        let next_blk = bx.create_block();
                        let cond = bx.ins().icmp_imm(IntCC::NotEqual, b, 0);
                        bx.ins()
                            .brif(cond, merge_blk, &[one_i8.into()], next_blk, &[]);
                        bx.switch_to_block(next_blk);
                    }
                }
                bx.switch_to_block(merge_blk);
                bx.block_params(merge_blk)[0]
            }
            MsIrGuard::And(items) => {
                let mut acc = bx.ins().iconst(types::I8, 1);
                for item in items.iter().rev() {
                    let b = self.emit_guard_bool(bx, item, fail_blk);
                    acc = bx.ins().band(acc, b);
                }
                acc
            }
            MsIrGuard::Or(items) => {
                let mut acc = bx.ins().iconst(types::I8, 0);
                for item in items.iter().rev() {
                    let b = self.emit_guard_bool(bx, item, fail_blk);
                    acc = bx.ins().bor(acc, b);
                }
                acc
            }
            MsIrGuard::IsType { op, arg } => self.emit_is_type(bx, *op, arg, fail_blk),
            MsIrGuard::Cmp { op, lhs, rhs } => self.emit_cmp(bx, *op, lhs, rhs, fail_blk),
            MsIrGuard::FallbackInterp => {
                bx.ins().jump(self.fallback_blk, &[]);
                let cont = bx.create_block();
                bx.switch_to_block(cont);
                bx.ins().iconst(types::I8, 0)
            }
        }
    }

    fn emit_boxed_header_pred(
        &self,
        bx: &mut FunctionBuilder<'_>,
        w: Value,
        pred: impl FnOnce(&mut FunctionBuilder<'_>, Value) -> Value,
    ) -> Value {
        self.guard_detached_if_ptr(bx, w);
        let merge_blk = bx.create_block();
        bx.append_block_param(merge_blk, types::I8);
        let z_i8 = bx.ins().iconst(types::I8, 0);

        let low5 = bx.ins().band_imm(w, 0x1F);
        let is_box = bx.ins().icmp_imm(IntCC::Equal, low5, DETACHED_BOXED_LOW5);
        let b_bounds = bx.create_block();
        bx.ins()
            .brif(is_box, b_bounds, &[], merge_blk, &[z_i8.into()]);

        bx.switch_to_block(b_bounds);
        let idx = bx.ins().ushr_imm(w, 5);
        let in_b = bx
            .ins()
            .icmp(IntCC::UnsignedLessThan, idx, self.val_words_len);
        let b_hdr = bx.create_block();
        bx.ins().brif(in_b, b_hdr, &[], merge_blk, &[z_i8.into()]);

        bx.switch_to_block(b_hdr);
        let byte_off = bx.ins().ishl_imm(idx, 3);
        let ptr = bx.ins().iadd(self.val_words_ptr, byte_off);
        let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
        let res = pred(bx, hdr);
        bx.ins().jump(merge_blk, &[res.into()]);

        bx.switch_to_block(merge_blk);
        bx.block_params(merge_blk)[0]
    }

    fn emit_is_type(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        op: MsIrTypeOp,
        arg: &MsIrOperand,
        fail_blk: Block,
    ) -> Value {
        if matches!(arg, MsIrOperand::ConstFloat(_)) {
            let v = matches!(op, MsIrTypeOp::IsFloat | MsIrTypeOp::IsNumber);
            return bx.ins().iconst(types::I8, i64::from(v));
        }
        let w = self
            .emit_operand_word(bx, arg, fail_blk)
            .expect("ConstFloat handled above");

        match op {
            MsIrTypeOp::IsAtom => {
                let low8 = bx.ins().band_imm(w, IMM_BYTE_MASK as i64);
                bx.ins().icmp_imm(IntCC::Equal, low8, IMM_ATOM_TAG as i64)
            }
            MsIrTypeOp::IsBoolean => {
                let is_t = bx.ins().icmp_imm(IntCC::Equal, w, ATOM_TRUE_RAW);
                let is_f = bx.ins().icmp_imm(IntCC::Equal, w, ATOM_FALSE_RAW);
                bx.ins().bor(is_t, is_f)
            }
            MsIrTypeOp::IsList => {
                let is_nil = bx.ins().icmp_imm(IntCC::Equal, w, NIL_RAW as i64);
                let tag = bx.ins().band_imm(w, TAG_MASK as i64);
                let is_cons = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_CONS as i64);
                bx.ins().bor(is_nil, is_cons)
            }
            MsIrTypeOp::IsTuple => {
                let is_empty = bx.ins().icmp_imm(IntCC::Equal, w, EMPTY_TUPLE_RAW as i64);
                let tag = bx.ins().band_imm(w, TAG_MASK as i64);
                let is_tup = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_TUPLE as i64);
                bx.ins().bor(is_empty, is_tup)
            }
            MsIrTypeOp::IsInteger => {
                let tag = bx.ins().band_imm(w, TAG_MASK as i64);
                let is_small = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
                let is_big = self.emit_boxed_header_pred(bx, w, |bx, hdr| {
                    let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                    bx.ins().icmp_imm(IntCC::Equal, sub, HDR_BIG_INT as i64)
                });
                bx.ins().bor(is_small, is_big)
            }
            MsIrTypeOp::IsFloat => self.emit_boxed_header_pred(bx, w, |bx, hdr| {
                let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLOAT as i64)
            }),
            MsIrTypeOp::IsNumber => {
                let tag = bx.ins().band_imm(w, TAG_MASK as i64);
                let is_small = bx.ins().icmp_imm(IntCC::Equal, tag, TAG_SMALL as i64);
                let is_box_num = self.emit_boxed_header_pred(bx, w, |bx, hdr| {
                    let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                    let is_big = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_BIG_INT as i64);
                    let is_flt = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLOAT as i64);
                    bx.ins().bor(is_big, is_flt)
                });
                bx.ins().bor(is_small, is_box_num)
            }
            MsIrTypeOp::IsMap => self.emit_boxed_header_pred(bx, w, |bx, hdr| {
                let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                let is_fm = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLATMAP as i64);
                let is_hm = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_HAMT_NODE as i64);
                bx.ins().bor(is_fm, is_hm)
            }),
            MsIrTypeOp::IsBitstring => self.emit_boxed_header_pred(bx, w, |bx, hdr| {
                let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                let h1 = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_HEAP_BIN as i64);
                let h2 = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_REFC_BIN as i64);
                let h3 = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_SUB_BIN as i64);
                let h12 = bx.ins().bor(h1, h2);
                bx.ins().bor(h12, h3)
            }),
            MsIrTypeOp::IsBinary => self.emit_boxed_header_pred(bx, w, |bx, hdr| {
                let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                let h1 = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_HEAP_BIN as i64);
                let h2 = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_REFC_BIN as i64);
                let h3 = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_SUB_BIN as i64);
                let rem_bits = bx.ins().band_imm(hdr, 0b111 << 7);
                let byte_aligned = bx.ins().icmp_imm(IntCC::Equal, rem_bits, 0);
                let sub_aligned = bx.ins().band(h3, byte_aligned);
                let h12 = bx.ins().bor(h1, h2);
                bx.ins().bor(h12, sub_aligned)
            }),
            MsIrTypeOp::IsPid => {
                let low8 = bx.ins().band_imm(w, IMM_BYTE_MASK as i64);
                let is_loc = bx.ins().icmp_imm(IntCC::Equal, low8, IMM_PID_TAG as i64);
                let is_ext = self.emit_boxed_header_pred(bx, w, |bx, hdr| {
                    let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                    let is_eid = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_EXTERNAL_ID as i64);
                    let flags = bx.ins().ushr_imm(hdr, 7);
                    let kind = bx.ins().band_imm(flags, 0b11);
                    let is_pid_kind = bx.ins().icmp_imm(IntCC::Equal, kind, 0);
                    bx.ins().band(is_eid, is_pid_kind)
                });
                bx.ins().bor(is_loc, is_ext)
            }
            MsIrTypeOp::IsPort => {
                let low8 = bx.ins().band_imm(w, IMM_BYTE_MASK as i64);
                let is_loc = bx.ins().icmp_imm(IntCC::Equal, low8, IMM_PORT_TAG as i64);
                let is_ext = self.emit_boxed_header_pred(bx, w, |bx, hdr| {
                    let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
                    let is_eid = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_EXTERNAL_ID as i64);
                    let flags = bx.ins().ushr_imm(hdr, 7);
                    let kind = bx.ins().band_imm(flags, 0b11);
                    let is_port_kind = bx.ins().icmp_imm(IntCC::Equal, kind, 1);
                    bx.ins().band(is_eid, is_port_kind)
                });
                bx.ins().bor(is_loc, is_ext)
            }
        }
    }

    fn emit_cmp(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        op: MsIrCmpOp,
        lhs: &MsIrOperand,
        rhs: &MsIrOperand,
        fail_blk: Block,
    ) -> Value {
        if matches!(lhs, MsIrOperand::ConstFloat(_)) || matches!(rhs, MsIrOperand::ConstFloat(_)) {
            return self.emit_cmp_with_const_float(bx, op, lhs, rhs, fail_blk);
        }

        let a = self
            .emit_operand_word(bx, lhs, fail_blk)
            .expect("ConstFloat handled above");
        let b = self
            .emit_operand_word(bx, rhs, fail_blk)
            .expect("ConstFloat handled above");

        let merge_blk = bx.create_block();
        bx.append_block_param(merge_blk, types::I8);
        let one_i8 = bx.ins().iconst(types::I8, 1);
        let zero_i8 = bx.ins().iconst(types::I8, 0);

        // Fast path: both operands are `SmallI61` (`((a | b) & TAG_MASK) == 0`).
        let both_or = bx.ins().bor(a, b);
        let both_tag = bx.ins().band_imm(both_or, TAG_MASK as i64);
        let both_small = bx.ins().icmp_imm(IntCC::Equal, both_tag, 0);
        let fast_small_blk = bx.create_block();
        let slow_blk = bx.create_block();
        bx.ins()
            .brif(both_small, fast_small_blk, &[], slow_blk, &[]);

        bx.switch_to_block(fast_small_blk);
        let small_cc = match op {
            MsIrCmpOp::Lt => IntCC::SignedLessThan,
            MsIrCmpOp::Le => IntCC::SignedLessThanOrEqual,
            MsIrCmpOp::Gt => IntCC::SignedGreaterThan,
            MsIrCmpOp::Ge => IntCC::SignedGreaterThanOrEqual,
            MsIrCmpOp::ExactEq | MsIrCmpOp::Eq => IntCC::Equal,
            MsIrCmpOp::ExactNe | MsIrCmpOp::Ne => IntCC::NotEqual,
        };
        let fast_res = bx.ins().icmp(small_cc, a, b);
        bx.ins().jump(merge_blk, &[fast_res.into()]);

        bx.switch_to_block(slow_blk);
        match op {
            MsIrCmpOp::ExactEq | MsIrCmpOp::ExactNe => {
                let eq_res = if op == MsIrCmpOp::ExactEq {
                    one_i8
                } else {
                    zero_i8
                };
                let neq_res = if op == MsIrCmpOp::ExactEq {
                    zero_i8
                } else {
                    one_i8
                };
                let eq_blk = bx.create_block();
                let neq_blk = bx.create_block();
                let word_eq = bx.ins().icmp(IntCC::Equal, a, b);
                let chk_ptr_blk = bx.create_block();
                bx.ins().brif(word_eq, eq_blk, &[], chk_ptr_blk, &[]);

                bx.switch_to_block(chk_ptr_blk);
                let a_tag = bx.ins().band_imm(a, TAG_MASK as i64);
                let b_tag = bx.ins().band_imm(b, TAG_MASK as i64);
                let same_tag = bx.ins().icmp(IntCC::Equal, a_tag, b_tag);
                let a_m2 = bx.ins().iadd_imm(a_tag, -2);
                let is_ptr = bx.ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, a_m2, 2);
                let both_same_ptr = bx.ins().band(same_tag, is_ptr);
                self.emit_exact_eq_same_ptr_or_fallback(bx, both_same_ptr, a, b, eq_blk, neq_blk);

                bx.switch_to_block(eq_blk);
                bx.ins().jump(merge_blk, &[eq_res.into()]);

                bx.switch_to_block(neq_blk);
                bx.ins().jump(merge_blk, &[neq_res.into()]);
            }
            MsIrCmpOp::Eq | MsIrCmpOp::Ne => {
                // Fast check: if neither is a direct pointer (`TAG_SMALL` or `TAG_IMM`) and at
                // least one is `TAG_IMM` (`both_small` already false!), two immediates are `==`
                // iff `a == b`, and a `Small` vs `Imm` (`0 != 1`) is never `==` (`a != b`)!
                let a_tag = bx.ins().band_imm(a, TAG_MASK as i64);
                let b_tag = bx.ins().band_imm(b, TAG_MASK as i64);
                let a_non_ptr = bx.ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, a_tag, 1);
                let b_non_ptr = bx.ins().icmp_imm(IntCC::UnsignedLessThanOrEqual, b_tag, 1);
                let both_non_ptr = bx.ins().band(a_non_ptr, b_non_ptr);
                let imm_cmp_blk = bx.create_block();
                let num_chk_blk = bx.create_block();
                bx.ins()
                    .brif(both_non_ptr, imm_cmp_blk, &[], num_chk_blk, &[]);

                bx.switch_to_block(imm_cmp_blk);
                let cc = if op == MsIrCmpOp::Eq {
                    IntCC::Equal
                } else {
                    IntCC::NotEqual
                };
                let imm_res = bx.ins().icmp(cc, a, b);
                bx.ins().jump(merge_blk, &[imm_res.into()]);

                bx.switch_to_block(num_chk_blk);
                let (ok_a, fa) = self.emit_word_to_f64_checked(bx, a);
                let (ok_b, fb) = self.emit_word_to_f64_checked(bx, b);
                let both_f64 = bx.ins().band(ok_a, ok_b);
                let both_ok = bx.ins().icmp_imm(IntCC::NotEqual, both_f64, 0);
                let fcmp_blk = bx.create_block();
                bx.ins()
                    .brif(both_ok, fcmp_blk, &[], self.fallback_blk, &[]);

                bx.switch_to_block(fcmp_blk);
                let fcc = if op == MsIrCmpOp::Eq {
                    FloatCC::Equal
                } else {
                    FloatCC::NotEqual
                };
                let fres = bx.ins().fcmp(fcc, fa, fb);
                bx.ins().jump(merge_blk, &[fres.into()]);
            }
            MsIrCmpOp::Lt | MsIrCmpOp::Le | MsIrCmpOp::Gt | MsIrCmpOp::Ge => {
                let (ok_a, fa) = self.emit_word_to_f64_checked(bx, a);
                let (ok_b, fb) = self.emit_word_to_f64_checked(bx, b);
                let both_f64 = bx.ins().band(ok_a, ok_b);
                let both_ok = bx.ins().icmp_imm(IntCC::NotEqual, both_f64, 0);
                let fcmp_blk = bx.create_block();
                bx.ins()
                    .brif(both_ok, fcmp_blk, &[], self.fallback_blk, &[]);

                bx.switch_to_block(fcmp_blk);
                let fcc = match op {
                    MsIrCmpOp::Lt => FloatCC::LessThan,
                    MsIrCmpOp::Le => FloatCC::LessThanOrEqual,
                    MsIrCmpOp::Gt => FloatCC::GreaterThan,
                    MsIrCmpOp::Ge => FloatCC::GreaterThanOrEqual,
                    _ => unreachable!(),
                };
                let fres = bx.ins().fcmp(fcc, fa, fb);
                bx.ins().jump(merge_blk, &[fres.into()]);
            }
        }

        bx.switch_to_block(merge_blk);
        bx.block_params(merge_blk)[0]
    }

    fn emit_cmp_with_const_float(
        &mut self,
        bx: &mut FunctionBuilder<'_>,
        op: MsIrCmpOp,
        lhs: &MsIrOperand,
        rhs: &MsIrOperand,
        fail_blk: Block,
    ) -> Value {
        if let (MsIrOperand::ConstFloat(a), MsIrOperand::ConstFloat(b)) = (lhs, rhs) {
            let res = match op {
                MsIrCmpOp::ExactEq => a.to_bits() == b.to_bits(),
                MsIrCmpOp::ExactNe => a.to_bits() != b.to_bits(),
                MsIrCmpOp::Eq => a == b,
                MsIrCmpOp::Ne => a != b,
                MsIrCmpOp::Lt => a < b,
                MsIrCmpOp::Le => a <= b,
                MsIrCmpOp::Gt => a > b,
                MsIrCmpOp::Ge => a >= b,
            };
            return bx.ins().iconst(types::I8, i64::from(res));
        }

        if matches!(op, MsIrCmpOp::ExactEq | MsIrCmpOp::ExactNe) {
            let (cf, other) = match (lhs, rhs) {
                (MsIrOperand::ConstFloat(f), o) | (o, MsIrOperand::ConstFloat(f)) => (*f, o),
                _ => unreachable!(),
            };
            let w = self
                .emit_operand_word(bx, other, fail_blk)
                .expect("both ConstFloat handled above");
            let exp_bits = cf.to_bits();
            let is_eq = self.emit_boxed_float_bits_eq(bx, w, exp_bits);
            return if op == MsIrCmpOp::ExactEq {
                is_eq
            } else {
                bx.ins().bxor_imm(is_eq, 1)
            };
        }

        let (ok_a, fa) = self.emit_try_numeric_f64(bx, lhs, fail_blk);
        let (ok_b, fb) = self.emit_try_numeric_f64(bx, rhs, fail_blk);
        let both_f64 = bx.ins().band(ok_a, ok_b);
        let both_ok = bx.ins().icmp_imm(IntCC::NotEqual, both_f64, 0);
        let fcmp_blk = bx.create_block();
        bx.ins()
            .brif(both_ok, fcmp_blk, &[], self.fallback_blk, &[]);

        bx.switch_to_block(fcmp_blk);
        let fcc = match op {
            MsIrCmpOp::Lt => FloatCC::LessThan,
            MsIrCmpOp::Le => FloatCC::LessThanOrEqual,
            MsIrCmpOp::Gt => FloatCC::GreaterThan,
            MsIrCmpOp::Ge => FloatCC::GreaterThanOrEqual,
            MsIrCmpOp::Eq => FloatCC::Equal,
            MsIrCmpOp::Ne => FloatCC::NotEqual,
            MsIrCmpOp::ExactEq | MsIrCmpOp::ExactNe => unreachable!(),
        };
        bx.ins().fcmp(fcc, fa, fb)
    }

    fn emit_boxed_float_bits_eq(
        &self,
        bx: &mut FunctionBuilder<'_>,
        w: Value,
        expected_bits: u64,
    ) -> Value {
        self.guard_detached_if_ptr(bx, w);
        let merge_blk = bx.create_block();
        bx.append_block_param(merge_blk, types::I8);
        let z_i8 = bx.ins().iconst(types::I8, 0);

        let low5 = bx.ins().band_imm(w, 0x1F);
        let is_box = bx.ins().icmp_imm(IntCC::Equal, low5, DETACHED_BOXED_LOW5);
        let b_bounds = bx.create_block();
        bx.ins()
            .brif(is_box, b_bounds, &[], merge_blk, &[z_i8.into()]);

        bx.switch_to_block(b_bounds);
        let idx = bx.ins().ushr_imm(w, 5);
        let end_idx = bx.ins().iadd_imm(idx, 2);
        let in_b = bx
            .ins()
            .icmp(IntCC::UnsignedLessThanOrEqual, end_idx, self.val_words_len);
        let b_hdr = bx.create_block();
        bx.ins().brif(in_b, b_hdr, &[], merge_blk, &[z_i8.into()]);

        bx.switch_to_block(b_hdr);
        let byte_off = bx.ins().ishl_imm(idx, 3);
        let ptr = bx.ins().iadd(self.val_words_ptr, byte_off);
        let hdr = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 0);
        let sub = bx.ins().band_imm(hdr, HDR_SUBTAG_MASK as i64);
        let is_flt = bx.ins().icmp_imm(IntCC::Equal, sub, HDR_FLOAT as i64);
        let b_bits = bx.create_block();
        bx.ins()
            .brif(is_flt, b_bits, &[], merge_blk, &[z_i8.into()]);

        bx.switch_to_block(b_bits);
        let bits = bx.ins().load(types::I64, MemFlags::trusted(), ptr, 8);
        let exp_v = bx.ins().iconst(types::I64, expected_bits as i64);
        let eq = bx.ins().icmp(IntCC::Equal, bits, exp_v);
        bx.ins().jump(merge_blk, &[eq.into()]);

        bx.switch_to_block(merge_blk);
        bx.block_params(merge_blk)[0]
    }

    // A matched clause owns the result. The interpreter catches projection errors
    // as 'EXIT' and finishes the body, including any remaining tuple elements.
    fn emit_body(&mut self, bx: &mut FunctionBuilder<'_>, body: &MsIrBody) {
        match body {
            MsIrBody::True => {
                let code = bx.ins().iconst(types::I64, MS_JIT_MATCH_TRUE as i64);
                bx.ins().return_(&[code]);
            }
            MsIrBody::WholeRow => {
                let code = bx.ins().iconst(types::I64, MS_JIT_MATCH_WHOLE_ROW as i64);
                bx.ins().return_(&[code]);
            }
            MsIrBody::Operand(op) => {
                let Some(w) = self.emit_operand_word(bx, op, self.fallback_blk) else {
                    bx.ins().jump(self.fallback_blk, &[]);
                    return;
                };
                bx.ins().store(MemFlags::trusted(), w, self.val_out_ptr, 0);
                let code = bx.ins().iconst(types::I64, MS_JIT_MATCH_WORD as i64);
                bx.ins().return_(&[code]);
            }
            MsIrBody::AllBindings => {
                for i in 0..self.slots {
                    let v = bx.use_var(self.slot_vars[i]);
                    bx.ins()
                        .store(MemFlags::trusted(), v, self.val_out_ptr, (i * 8) as i32);
                }
                let status = ((self.slots as u64) << 8) | MS_JIT_MATCH_ALL_BINDINGS;
                let code = bx.ins().iconst(types::I64, status as i64);
                bx.ins().return_(&[code]);
            }
            MsIrBody::FlatTuple(elems) => {
                for (i, op) in elems.iter().enumerate() {
                    let Some(w) = self.emit_operand_word(bx, op, self.fallback_blk) else {
                        bx.ins().jump(self.fallback_blk, &[]);
                        return;
                    };
                    bx.ins()
                        .store(MemFlags::trusted(), w, self.val_out_ptr, (i * 8) as i32);
                }
                let status = ((elems.len() as u64) << 8) | MS_JIT_MATCH_TUPLE;
                let code = bx.ins().iconst(types::I64, status as i64);
                bx.ins().return_(&[code]);
            }
            MsIrBody::FallbackInterp => {
                bx.ins().jump(self.fallback_blk, &[]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuple_body_fits_the_fixed_result_slots() {
        let compiler = MatchSpecJitCompiler::new_host().unwrap();
        let operand = MsIrOperand::Imm(RawWord::small(1));
        let mut spec = MsIrSpec {
            slots: 0,
            clauses: vec![MsIrClause {
                head: MsIrPat::Wildcard,
                guards: vec![],
                body: MsIrBody::FlatTuple(vec![operand.clone(); MS_JIT_MAX_SLOTS]),
            }],
        };
        assert!(compiler.compile_ir_raw(&spec, false).is_ok());
        spec.clauses[0].body = MsIrBody::FlatTuple(vec![operand; MS_JIT_MAX_SLOTS + 1]);
        assert!(matches!(
            compiler.compile_ir_raw(&spec, false),
            Err(JitCompileError::CodegenError(message))
                if message == "MatchSpec tuple projection exceeds native result slots"
        ));
    }

    #[test]
    fn public_ir_compiler_rejects_invalid_slots_empty_short_circuit_and_zero_tuple_elem() {
        let triple = Triple::host();

        // Out-of-bounds variable in head pattern.
        let bad_head = MsIrSpec {
            slots: 1,
            clauses: vec![MsIrClause {
                head: MsIrPat::Var(1),
                guards: vec![],
                body: MsIrBody::True,
            }],
        };
        assert!(matches!(
            MatchSpecJitCompiler::compile_ir_for_triple(triple.clone(), false, &bad_head),
            Err(JitCompileError::CodegenError(msg)) if msg.contains("slot 1 out of bounds")
        ));

        // Out-of-bounds variable in guard operand.
        let bad_guard_var = MsIrSpec {
            slots: 0,
            clauses: vec![MsIrClause {
                head: MsIrPat::Wildcard,
                guards: vec![MsIrGuard::OperandBool(MsIrOperand::Var(0))],
                body: MsIrBody::True,
            }],
        };
        assert!(matches!(
            MatchSpecJitCompiler::compile_ir_for_triple(triple.clone(), false, &bad_guard_var),
            Err(JitCompileError::CodegenError(msg)) if msg.contains("slot 0 out of bounds")
        ));

        // Out-of-bounds variable in body operand.
        let bad_body_var = MsIrSpec {
            slots: 2,
            clauses: vec![MsIrClause {
                head: MsIrPat::Wildcard,
                guards: vec![],
                body: MsIrBody::Operand(MsIrOperand::Var(2)),
            }],
        };
        assert!(matches!(
            MatchSpecJitCompiler::compile_ir_for_triple(triple.clone(), false, &bad_body_var),
            Err(JitCompileError::CodegenError(msg)) if msg.contains("slot 2 out of bounds")
        ));

        // Empty short-circuit boolean groups.
        for empty_guard in [MsIrGuard::AndAlso(vec![]), MsIrGuard::OrElse(vec![])] {
            let bad_group = MsIrSpec {
                slots: 0,
                clauses: vec![MsIrClause {
                    head: MsIrPat::Wildcard,
                    guards: vec![empty_guard],
                    body: MsIrBody::True,
                }],
            };
            assert!(matches!(
                MatchSpecJitCompiler::compile_ir_for_triple(triple.clone(), false, &bad_group),
                Err(JitCompileError::CodegenError(msg))
                    if msg.contains("short-circuit boolean group cannot be empty")
            ));
        }

        // Invalid 0-based tuple element index.
        let bad_elem = MsIrSpec {
            slots: 0,
            clauses: vec![MsIrClause {
                head: MsIrPat::Wildcard,
                guards: vec![],
                body: MsIrBody::Operand(MsIrOperand::TupleElem1Based {
                    tuple: Box::new(MsIrOperand::WholeRow),
                    index_1based: 0,
                }),
            }],
        };
        assert!(matches!(
            MatchSpecJitCompiler::compile_ir_for_triple(triple, false, &bad_elem),
            Err(JitCompileError::CodegenError(msg)) if msg.contains("tuple element index 0")
        ));
    }
}
