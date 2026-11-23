#![forbid(unsafe_code)]

//! Tier-1 Open-World `.text` AOT Object Compiler (`#![forbid(unsafe_code)]`).
//!
//! Lowers a [`CodeModule`] against a deterministic [`FrozenAtomBase`] into a relocatable
//! native `.o` ELF/Mach-O/COFF object via `cranelift-object` (`ObjectModule`), emitting:
//! - One 16-byte-aligned `CallConv::SystemV` module dispatcher (`entry_symbol`),
//! - All eligible 16-byte-aligned `CallConv::Tail` fast function entries (`func_fast_symbols`)
//!   connected via linker-resolved colocated PC-relative call relocations,
//! - Zero hardware traps (beyond Cranelift's guarded integer div/rem annotations) and zero
//!   stackmaps (`SafeLoaderError::UnexpectedTraps` / `UnexpectedStackMaps`), and
//! - Zero baked runtime addresses (`SPACE_LITERAL` compounds load from `ctx.root_lits_ptr`
//!   and closures load `ctx.fun_entry_id` dynamically), preserving 100% open-world OTP
//!   hot-code reload (`code:load_binary/3` bumps `ModuleEpoch` and invalidates `ExportIC`).

use std::collections::{HashMap, HashSet};

use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{Function, TrapCode, UserFuncName};
use cranelift_codegen::isa::OwnedTargetIsa;
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Linkage, Module, ModuleReloc};
use cranelift_object::{ObjectBuilder, ObjectModule};
use dreamvm_core_code::{CodeModule, JIT_FUNC_INSN_LIMIT, JumpTableDesc, Opcode};
use dreamvm_core_word::FrozenAtomBase;
use target_lexicon::Triple;

use crate::compiler::{
    PureBaseClause, detect_pure_base_clause, is_fast_callable_func,
    is_whole_mod_module_info_or_dead, lower_pc_range, make_entry_call_sig, make_fast_call_sig,
};
use crate::runtime::{JitCompileError, SafeLoaderError};

/// Portable metadata describing the symbols and `.beam` identity of an AOT `.o` object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AotModuleMeta {
    /// Erlang module name resolved from `FrozenAtomBase`.
    pub module_name: String,
    /// Exact SHA-256 digest of the `.beam` file lowered into this object.
    pub beam_sha256: [u8; 32],
    /// Exported `CallConv::SystemV` entry symbol (`JitModuleEntryFn`).
    pub entry_symbol: String,
    /// Per-function (`0..module.functions.len()`) optional `CallConv::Tail` fast symbols.
    pub func_fast_symbols: Vec<Option<String>>,
}

/// Relocatable `.o` native object bytes paired with its [`AotModuleMeta`] symbol manifest.
#[derive(Clone, Debug)]
pub struct AotCompiledObject {
    /// Relocatable ELF/Mach-O/COFF `.o` bytes emitted by `cranelift-object`.
    pub object_bytes: Vec<u8>,
    /// Symbol manifest and `.beam` SHA-256 identity.
    pub meta: AotModuleMeta,
    /// Inline fast operations lowered across `entry_fn` and `fast_F_k` bodies.
    pub inline_fast_ops: usize,
    /// Runtime helper callout sites emitted across `entry_fn` and `fast_F_k` bodies.
    pub helper_callouts_emitted: usize,
}

fn build_aot_isa(target_triple: Option<Triple>) -> Result<OwnedTargetIsa, JitCompileError> {
    let mut flag_builder = settings::builder();
    let _ = flag_builder.set("opt_level", "speed");
    let _ = flag_builder.set("preserve_frame_pointers", "true");
    let _ = flag_builder.set("is_pic", "true");
    #[cfg(not(debug_assertions))]
    let _ = flag_builder.set("enable_verifier", "false");
    let flags = settings::Flags::new(flag_builder);

    match target_triple {
        #[cfg(feature = "jit")]
        None => {
            let isa_builder =
                cranelift_native::builder().map_err(JitCompileError::HostIsaUnavailable)?;
            isa_builder
                .finish(flags)
                .map_err(|e| JitCompileError::CodegenError(e.to_string()))
        }
        #[cfg(not(feature = "jit"))]
        None => {
            let isa_builder = cranelift_codegen::isa::lookup(Triple::host())
                .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
            isa_builder
                .finish(flags)
                .map_err(|e| JitCompileError::CodegenError(e.to_string()))
        }
        Some(triple) => {
            let isa_builder = cranelift_codegen::isa::lookup(triple)
                .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
            isa_builder
                .finish(flags)
                .map_err(|e| JitCompileError::CodegenError(e.to_string()))
        }
    }
}

fn sanitize_symbol_stem(module_name: &str, sha256: &[u8; 32]) -> String {
    let mut out = String::with_capacity(module_name.len() + 20);
    for ch in module_name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        out.push_str("anon");
    }
    out.push('_');
    for &b in &sha256[..8] {
        use core::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Validates that every immediate atom ID baked into instruction operands or dispatch tables
/// of `code_mod` belongs to `frozen_atoms` (`1..=frozen_atoms.len()`).
fn validate_frozen_atoms_coverage(
    code_mod: &CodeModule,
    frozen_atoms: &FrozenAtomBase,
) -> Result<String, JitCompileError> {
    let frozen_len = frozen_atoms.len();
    let check_id = |atom_id: u32| -> Result<(), JitCompileError> {
        if atom_id == 0 || (atom_id as usize) > frozen_len {
            return Err(JitCompileError::UnfrozenAtom {
                atom_id,
                frozen_len,
            });
        }
        Ok(())
    };

    check_id(code_mod.name_atom)?;
    let mod_name = frozen_atoms
        .get_str(code_mod.name_atom)
        .ok_or(JitCompileError::UnfrozenAtom {
            atom_id: code_mod.name_atom,
            frozen_len,
        })?
        .to_owned();

    for fd in &*code_mod.functions {
        check_id(fd.fun_atom)?;
    }
    for exp in &*code_mod.exports_table {
        check_id(exp.fun_atom)?;
    }
    for imp in &*code_mod.imports_table {
        check_id(imp.mod_atom)?;
        check_id(imp.fun_atom)?;
    }
    for lam in &*code_mod.lambdas {
        check_id(lam.fun_atom)?;
    }
    for tt in &code_mod.tagged_tuples {
        check_id(tt.tag_atom)?;
    }
    for jt in &code_mod.jump_tables {
        if let JumpTableDesc::SortedWord { keys, .. } = jt {
            for kw in &**keys {
                if let Some(aid) = kw.as_atom() {
                    check_id(aid)?;
                }
            }
        }
    }
    for &insn in &code_mod.insns {
        let op = insn.op_byte();
        if op == Opcode::LoadAtom as u8
            || op == Opcode::MapGetAtomIc as u8
            || op == Opcode::MapUpdateExactIc as u8
        {
            check_id(insn.imm_u32())?;
        }
    }
    Ok(mod_name)
}

fn define_aligned_aot_function(
    obj_mod: &mut ObjectModule,
    func_id: FuncId,
    func: Function,
) -> Result<(), JitCompileError> {
    let mut ctx = Context::for_function(func);
    let mut ctrl = ControlPlane::default();
    let _ = ctx
        .compile(obj_mod.isa(), &mut ctrl)
        .map_err(|e| JitCompileError::CodegenError(format!("{e:?}")))?;
    let compiled = ctx
        .compiled_code()
        .ok_or_else(|| JitCompileError::CodegenError("missing compiled code".to_owned()))?;

    let unexpected_traps = compiled
        .buffer
        .traps()
        .iter()
        .filter(|t| {
            t.code != TrapCode::INTEGER_DIVISION_BY_ZERO && t.code != TrapCode::INTEGER_OVERFLOW
        })
        .count();
    if unexpected_traps != 0 {
        return Err(JitCompileError::LoaderError(
            SafeLoaderError::UnexpectedTraps(unexpected_traps),
        ));
    }
    let stackmaps = compiled.buffer.user_stack_maps().len();
    if stackmaps != 0 {
        return Err(JitCompileError::LoaderError(
            SafeLoaderError::UnexpectedStackMaps(stackmaps),
        ));
    }

    let module_relocs: Vec<ModuleReloc> = compiled
        .buffer
        .relocs()
        .iter()
        .map(|rel| ModuleReloc::from_mach_reloc(rel, &ctx.func, func_id))
        .collect();
    // Enforce >= 16-byte symbol alignment so `EXPORT_IC_RX_FAST_TAG` (`0b01`) and
    // `EXPORT_IC_RX_SYSV_TAG` (`0b10`) low-bit ABI tags remain lossless on every OS/linker.
    let align = 16u64.max(u64::from(compiled.buffer.alignment));
    obj_mod
        .define_function_bytes(func_id, align, compiled.buffer.data(), &module_relocs)
        .map_err(|e| JitCompileError::CodegenError(e.to_string()))
}

/// Compiles `code_mod` offline against `frozen_atoms` into a relocatable `.o` object
/// (`ELF` / `Mach-O` / `COFF`) plus portable [`AotModuleMeta`].
pub fn compile_module_aot_object(
    code_mod: &CodeModule,
    frozen_atoms: &FrozenAtomBase,
    target_triple: Option<Triple>,
) -> Result<AotCompiledObject, JitCompileError> {
    if code_mod.insns.is_empty()
        || code_mod.insns.len() > JIT_FUNC_INSN_LIMIT
        || !code_mod.debug_line_sites.is_empty()
    {
        return Err(JitCompileError::NotAdmitted {
            insns: code_mod.insns.len(),
        });
    }
    let module_name = validate_frozen_atoms_coverage(code_mod, frozen_atoms)?;
    let frozen_limit = Some(frozen_atoms.len() as u32);
    let float_atom_id = frozen_atoms.lookup("float");
    let lit_words: &[dreamvm_core_word::RawWord] = &code_mod.literal_pool[..];
    let isa = build_aot_isa(target_triple)?;

    let stem = sanitize_symbol_stem(&module_name, &code_mod.raw_sha256);
    let obj_builder = ObjectBuilder::new(
        isa,
        format!("{stem}.o"),
        cranelift_module::default_libcall_names(),
    )
    .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
    let mut obj_mod = ObjectModule::new(obj_builder);

    let mut bcall_targets: HashSet<u32> = HashSet::new();
    for insn in &code_mod.insns {
        if insn.op_byte() == Opcode::BCall as u8 {
            bcall_targets.insert(insn.imm_u32());
        }
    }

    let sig_entry = make_entry_call_sig();
    let sig_fast = make_fast_call_sig();
    let entry_symbol = format!("dreamvm_aot_entry_{stem}");
    let entry_func_id = obj_mod
        .declare_function(&entry_symbol, Linkage::Export, &sig_entry)
        .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;

    let mut fast_funcs: Vec<(usize, FuncId)> = Vec::new();
    let mut fast_by_entry_pc: HashMap<u32, (usize, u8, Option<PureBaseClause>)> = HashMap::new();
    let mut fast_id_by_entry_pc: HashMap<u32, (FuncId, u8, Option<PureBaseClause>)> =
        HashMap::new();
    let mut func_fast_symbols: Vec<Option<String>> = vec![None; code_mod.functions.len()];

    for (func_idx, fd) in code_mod.functions.iter().enumerate() {
        let Some((fs, fe)) = code_mod.function_pc_range(func_idx) else {
            continue;
        };
        if is_whole_mod_module_info_or_dead(code_mod, fd, fs, fe, false, &bcall_targets) {
            continue;
        }
        if is_fast_callable_func(code_mod, func_idx) {
            let sym = format!("dreamvm_aot_fast_{stem}_f{func_idx}");
            let fid = obj_mod
                .declare_function(&sym, Linkage::Export, &sig_fast)
                .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
            let base_clause = detect_pure_base_clause(code_mod, func_idx, frozen_limit);
            fast_funcs.push((func_idx, fid));
            fast_by_entry_pc.insert(fd.entry_pc, (func_idx, fd.arity, base_clause));
            fast_id_by_entry_pc.insert(fd.entry_pc, (fid, fd.arity, base_clause));
            func_fast_symbols[func_idx] = Some(sym);
        }
    }

    let import_colocated_fast = |obj_mod: &mut ObjectModule, func: &mut Function| {
        let mut map = HashMap::with_capacity(fast_id_by_entry_pc.len());
        for (&ep, &(fid, arity, bc)) in &fast_id_by_entry_pc {
            let fref = obj_mod.declare_func_in_func(fid, func);
            map.insert(ep, (fref, arity, bc));
        }
        map
    };

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut entry_func =
        Function::with_name_signature(UserFuncName::user(0, entry_func_id.as_u32()), sig_entry);
    let pre_entry = import_colocated_fast(&mut obj_mod, &mut entry_func);
    let (mut inline_fast_ops, mut helper_callouts_emitted) = {
        let mut bx = FunctionBuilder::new(&mut entry_func, &mut fb_ctx);
        let counts = lower_pc_range(
            &mut bx,
            code_mod,
            0,
            code_mod.insns.len(),
            &fast_by_entry_pc,
            None,
            Some(pre_entry),
            frozen_limit,
            float_atom_id,
            Some(lit_words),
        );
        bx.finalize();
        counts
    };
    define_aligned_aot_function(&mut obj_mod, entry_func_id, entry_func)?;

    for &(func_idx, fid) in &fast_funcs {
        let Some((f_start, f_end)) = code_mod.function_pc_range(func_idx) else {
            continue;
        };
        let fd = code_mod.functions[func_idx];
        let mut ffunc =
            Function::with_name_signature(UserFuncName::user(1, fid.as_u32()), sig_fast.clone());
        let pre_fast = import_colocated_fast(&mut obj_mod, &mut ffunc);
        let (f_ops, f_calls) = {
            let mut bx = FunctionBuilder::new(&mut ffunc, &mut fb_ctx);
            let counts = lower_pc_range(
                &mut bx,
                code_mod,
                f_start,
                f_end,
                &fast_by_entry_pc,
                Some((fd.entry_pc, fd.arity)),
                Some(pre_fast),
                frozen_limit,
                float_atom_id,
                Some(lit_words),
            );
            bx.finalize();
            counts
        };
        inline_fast_ops += f_ops;
        helper_callouts_emitted += f_calls;
        define_aligned_aot_function(&mut obj_mod, fid, ffunc)?;
    }

    let product = obj_mod.finish();
    let object_bytes = product
        .emit()
        .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;

    Ok(AotCompiledObject {
        object_bytes,
        meta: AotModuleMeta {
            module_name,
            beam_sha256: code_mod.raw_sha256,
            entry_symbol,
            func_fast_symbols,
        },
        inline_fast_ops,
        helper_callouts_emitted,
    })
}
