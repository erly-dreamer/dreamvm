#![forbid(unsafe_code)]

//! Tier-1 Open-World `.text` AOT Object Compiler (`#![forbid(unsafe_code)]`).
//!
//! Lowers a [`CodeModule`] against a deterministic [`FrozenAtomBase`] into a relocatable
//! native `.o` ELF/Mach-O/COFF object via `cranelift-object` (`ObjectModule`) for supported
//! `x86` and `arm64` targets, emitting:
//! - One 16-byte-aligned module dispatcher (`entry_symbol`) using the target calling convention
//!   selected by [`target_call_conv`] (`CallConv::AppleAarch64` on Darwin AArch64,
//!   `CallConv::SystemV` elsewhere),
//! - All eligible 16-byte-aligned `CallConv::Tail` fast function entries (`func_fast_symbols`)
//!   connected via linker-resolved colocated PC-relative call relocations,
//! - Zero hardware traps (beyond Cranelift's guarded integer div/rem annotations) and zero
//!   stackmaps (`SafeLoaderError::UnexpectedTraps` / `UnexpectedStackMaps`), and
//! - Zero baked runtime literal-pool or fun-entry addresses (`SPACE_LITERAL` compounds load
//!   through `ctx.root_lits_ptr` and closures load `ctx.fun_entry_id` dynamically), allowing
//!   hot-code replacement to swap modules via `ModuleEpoch` and `ExportIC` invalidation without
//!   relinking AOT code.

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
    ClosedCalleeSpec, ClosedExtCalleeMap, ClosedPureLeaf, PureBaseClause, detect_closed_pure_leaf,
    detect_pure_base_clause, is_fast_callable_func, is_whole_mod_module_info_or_dead,
    lower_pc_range_with_sandbox, make_entry_call_sig, make_fast_call_sig, target_call_conv,
};
use crate::runtime::{JitCompileError, SafeLoaderError};

/// Target and preemption configuration for offline AOT `.o` object emission.
#[derive(Clone, Debug)]
pub struct AotCompileOptions {
    /// Explicit cross-target triple for a supported `x86` or `arm64` target.
    ///
    /// When `None`, selects the host ISA: with `feature = "jit"` enabled, this uses
    /// `cranelift-native` (inferring host CPU feature flags and mapping lookup failure to
    /// [`JitCompileError::HostIsaUnavailable`]); with `aot-emit` alone, it looks up
    /// `Triple::host()` directly with baseline ISA settings (mapping lookup failure to
    /// [`JitCompileError::CodegenError`]).
    pub target_triple: Option<Triple>,
    /// Whether generated AOT code emits loop/call reduction preemption checks (`true` by default;
    /// `false` for [`dreamvm_core_actor::SlicePreemptionPolicy::Cooperative`]).
    pub preemption_enabled: bool,
    /// Host capability surface under which inline BIF lowering is permitted.
    pub sandbox_surface: dreamvm_core_code::SandboxSurface,
}

impl Default for AotCompileOptions {
    fn default() -> Self {
        Self {
            target_triple: None,
            preemption_enabled: true,
            sandbox_surface: dreamvm_core_code::SandboxSurface::TrustedNode,
        }
    }
}

/// Portable metadata describing the symbols and `.beam` identity of an AOT `.o` object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AotModuleMeta {
    /// Erlang module name resolved from `FrozenAtomBase`.
    pub module_name: String,
    /// [`CodeModule::aot_key`] of the module lowered into this object.
    pub aot_key: [u8; 32],
    /// Exported entry symbol (`JitModuleEntryFn`) using the target convention chosen by
    /// [`target_call_conv`] (`CallConv::AppleAarch64` on Darwin AArch64, `CallConv::SystemV`
    /// elsewhere).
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

fn ensure_supported_aot_arch(arch: target_lexicon::Architecture) -> Result<(), JitCompileError> {
    if !matches!(
        arch,
        target_lexicon::Architecture::X86_64
            | target_lexicon::Architecture::Aarch64(target_lexicon::Aarch64Architecture::Aarch64)
    ) {
        return Err(JitCompileError::CodegenError(format!(
            "unsupported AOT target architecture `{arch}`: only x86_64 and little-endian aarch64 are supported"
        )));
    }
    Ok(())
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
            let isa = isa_builder
                .finish(flags)
                .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
            ensure_supported_aot_arch(isa.triple().architecture)?;
            Ok(isa)
        }
        #[cfg(not(feature = "jit"))]
        None => {
            let host = Triple::host();
            ensure_supported_aot_arch(host.architecture)?;
            let isa_builder = cranelift_codegen::isa::lookup(host)
                .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
            let isa = isa_builder
                .finish(flags)
                .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
            ensure_supported_aot_arch(isa.triple().architecture)?;
            Ok(isa)
        }
        Some(triple) => {
            ensure_supported_aot_arch(triple.architecture)?;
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

fn is_aot_admitted(code_mod: &CodeModule) -> bool {
    !code_mod.insns.is_empty()
        && code_mod.insns.len() <= JIT_FUNC_INSN_LIMIT
        && code_mod.debug_line_sites.is_empty()
        && code_mod.coverage.is_none()
}

struct EligibleAotFastFunc {
    func_idx: usize,
    symbol_name: String,
    is_exported: bool,
}

fn collect_eligible_aot_fast_funcs(code_mod: &CodeModule, stem: &str) -> Vec<EligibleAotFastFunc> {
    let mut bcall_targets: HashSet<u32> = HashSet::new();
    for insn in &code_mod.insns {
        if insn.op_byte() == Opcode::BCall as u8 {
            bcall_targets.insert(insn.imm_u32());
        }
    }
    let mut out = Vec::new();
    for (func_idx, fd) in code_mod.functions.iter().enumerate() {
        let Some((fs, fe)) = code_mod.function_pc_range(func_idx) else {
            continue;
        };
        if is_whole_mod_module_info_or_dead(code_mod, fd, fs, fe, false, &bcall_targets) {
            continue;
        }
        if is_fast_callable_func(code_mod, func_idx) {
            out.push(EligibleAotFastFunc {
                func_idx,
                symbol_name: format!("dreamvm_aot_fast_{stem}_f{func_idx}"),
                is_exported: code_mod.find_export(fd.fun_atom, fd.arity) == Some(fd.entry_pc),
            });
        }
    }
    out
}

/// Whole-program closed-world symbol and pure-leaf index built across a closed `.beam` set
/// for `--codegen aot-closed`.
#[derive(Clone, Debug, Default)]
pub struct ClosedWorldAotContext {
    callees: HashMap<(u32, u32, u8), ClosedCalleeSpec>,
}

impl ClosedWorldAotContext {
    /// Indexes all uniquely named, AOT-admitted [`CodeModule`]s in `modules` against `frozen_atoms`,
    /// recording exported `CallConv::Tail` `fast_F_k` symbols and `<= 8`-instruction pure leaf bodies.
    #[must_use]
    pub fn from_modules(modules: &[&CodeModule], frozen_atoms: &FrozenAtomBase) -> Self {
        let frozen_limit = Some(frozen_atoms.len() as u32);
        let mut mod_counts: HashMap<u32, usize> = HashMap::with_capacity(modules.len());
        for &m in modules {
            *mod_counts.entry(m.name_atom).or_insert(0) += 1;
        }

        let mut callees = HashMap::new();
        for &code_mod in modules {
            if mod_counts.get(&code_mod.name_atom).copied().unwrap_or(0) != 1 {
                continue;
            }
            if !is_aot_admitted(code_mod) {
                continue;
            }
            let Ok(module_name) = validate_frozen_atoms_coverage(code_mod, frozen_atoms) else {
                continue;
            };
            let stem = sanitize_symbol_stem(&module_name, &code_mod.raw_sha256);
            for eligible in collect_eligible_aot_fast_funcs(code_mod, &stem) {
                if !eligible.is_exported {
                    continue;
                }
                let fd = code_mod.functions[eligible.func_idx];
                let base_clause =
                    detect_pure_base_clause(code_mod, eligible.func_idx, frozen_limit);
                let pure_leaf = detect_closed_pure_leaf(
                    code_mod,
                    eligible.func_idx,
                    frozen_limit,
                    Some(frozen_atoms),
                );
                callees.insert(
                    (code_mod.name_atom, fd.fun_atom, fd.arity),
                    ClosedCalleeSpec {
                        symbol_name: eligible.symbol_name,
                        base_clause,
                        pure_leaf,
                    },
                );
            }
        }
        Self { callees }
    }

    /// Number of exported `CallConv::Tail` callees indexed in the closed world.
    #[must_use]
    pub fn callee_count(&self) -> usize {
        self.callees.len()
    }

    /// Number of exported callees eligible for `<= 8`-instruction cross-module SSA leaf inlining.
    #[must_use]
    pub fn inlinable_leaf_count(&self) -> usize {
        self.callees
            .values()
            .filter(|c| c.pure_leaf.is_some())
            .count()
    }
}

/// Compiles `modules` as a closed-world set (`--codegen aot-closed`), emitting linker-resolved
/// `Linkage::Import` direct `call rel32` / `bl` cross-module calls and inlining
/// `<= 8`-instruction pure leaf callees across module boundaries.
///
/// Callers are responsible for filtering inputs: [`ClosedWorldAotContext::from_modules`] indexes
/// only uniquely named AOT-admitted modules, and this batch submits every module in `modules` to
/// [`compile_module_aot_object_with_options`] in order, returning immediately on the first error.
pub fn compile_closed_world_aot_modules(
    modules: &[&CodeModule],
    frozen_atoms: &FrozenAtomBase,
    target_triple: Option<Triple>,
) -> Result<Vec<AotCompiledObject>, JitCompileError> {
    compile_closed_world_aot_modules_with_options(
        modules,
        frozen_atoms,
        &AotCompileOptions {
            target_triple,
            ..AotCompileOptions::default()
        },
    )
}

/// Compiles `modules` as a closed-world set using explicit [`AotCompileOptions`].
///
/// Callers supply the admitted module set; every module in `modules` is compiled in order and the
/// batch stops at the first [`JitCompileError`].
pub fn compile_closed_world_aot_modules_with_options(
    modules: &[&CodeModule],
    frozen_atoms: &FrozenAtomBase,
    options: &AotCompileOptions,
) -> Result<Vec<AotCompiledObject>, JitCompileError> {
    let world = ClosedWorldAotContext::from_modules(modules, frozen_atoms);
    let mut out = Vec::with_capacity(modules.len());
    for &m in modules {
        out.push(compile_module_aot_object_with_options(
            m,
            frozen_atoms,
            Some(&world),
            options,
        )?);
    }
    Ok(out)
}

/// Compiles `code_mod` offline against `frozen_atoms` into a relocatable `.o` object
/// (`ELF` / `Mach-O` / `COFF`) plus portable [`AotModuleMeta`].
pub fn compile_module_aot_object(
    code_mod: &CodeModule,
    frozen_atoms: &FrozenAtomBase,
    target_triple: Option<Triple>,
) -> Result<AotCompiledObject, JitCompileError> {
    compile_module_aot_object_with_world(code_mod, frozen_atoms, target_triple, None)
}

/// Compiles `code_mod` offline against `frozen_atoms`, optionally resolving cross-module
/// `BCallExt` / `BCallExtOnly` targets directly against `closed_world`.
pub fn compile_module_aot_object_with_world(
    code_mod: &CodeModule,
    frozen_atoms: &FrozenAtomBase,
    target_triple: Option<Triple>,
    closed_world: Option<&ClosedWorldAotContext>,
) -> Result<AotCompiledObject, JitCompileError> {
    compile_module_aot_object_with_options(
        code_mod,
        frozen_atoms,
        closed_world,
        &AotCompileOptions {
            target_triple,
            ..AotCompileOptions::default()
        },
    )
}

/// Compiles `code_mod` offline against `frozen_atoms` using explicit [`AotCompileOptions`].
pub fn compile_module_aot_object_with_options(
    code_mod: &CodeModule,
    frozen_atoms: &FrozenAtomBase,
    closed_world: Option<&ClosedWorldAotContext>,
    options: &AotCompileOptions,
) -> Result<AotCompiledObject, JitCompileError> {
    if !is_aot_admitted(code_mod) {
        return Err(JitCompileError::NotAdmitted {
            insns: code_mod.insns.len(),
        });
    }
    let module_name = validate_frozen_atoms_coverage(code_mod, frozen_atoms)?;
    let frozen_limit = Some(frozen_atoms.len() as u32);
    let float_atom_id = frozen_atoms.lookup("float");
    let phash2_atom_id = frozen_atoms.lookup("phash2");
    let lit_words: &[dreamvm_core_word::RawWord] = &code_mod.literal_pool[..];
    let isa = build_aot_isa(options.target_triple.clone())?;
    let entry_call_conv = target_call_conv(isa.triple());
    let preemption_enabled = options.preemption_enabled;

    let stem = sanitize_symbol_stem(&module_name, &code_mod.raw_sha256);
    let obj_builder = ObjectBuilder::new(
        isa,
        format!("{stem}.o"),
        cranelift_module::default_libcall_names(),
    )
    .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
    let mut obj_mod = ObjectModule::new(obj_builder);

    let sig_entry = make_entry_call_sig(entry_call_conv);
    let sig_fast = make_fast_call_sig();
    let entry_symbol = format!("dreamvm_aot_entry_{stem}");
    let entry_func_id = obj_mod
        .declare_function(&entry_symbol, Linkage::Export, &sig_entry)
        .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;

    let mut fast_funcs: Vec<(usize, FuncId)> = Vec::new();
    let mut fast_by_entry_pc: HashMap<u32, (usize, u8, Option<PureBaseClause>)> = HashMap::new();
    let mut fast_id_by_entry_pc: HashMap<u32, (FuncId, u8, Option<PureBaseClause>)> =
        HashMap::new();
    let mut local_export_fast: HashMap<(u32, u8), FuncId> = HashMap::new();
    let mut func_fast_symbols: Vec<Option<String>> = vec![None; code_mod.functions.len()];

    for eligible in collect_eligible_aot_fast_funcs(code_mod, &stem) {
        let func_idx = eligible.func_idx;
        let fd = code_mod.functions[func_idx];
        let fid = obj_mod
            .declare_function(&eligible.symbol_name, Linkage::Export, &sig_fast)
            .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
        let base_clause = detect_pure_base_clause(code_mod, func_idx, frozen_limit);
        fast_funcs.push((func_idx, fid));
        fast_by_entry_pc.insert(fd.entry_pc, (func_idx, fd.arity, base_clause));
        fast_id_by_entry_pc.insert(fd.entry_pc, (fid, fd.arity, base_clause));
        if eligible.is_exported {
            local_export_fast.insert((fd.fun_atom, fd.arity), fid);
        }
        func_fast_symbols[func_idx] = Some(eligible.symbol_name);
    }

    type ClosedExtDecl = (
        (u32, u32, u8),
        FuncId,
        Option<PureBaseClause>,
        Option<ClosedPureLeaf>,
    );
    // Declare `Linkage::Import` (or co-located local export) symbols once per referenced
    // closed-world callee, including `pure_leaf` callees so the caller can guard inline leaves
    // against `ExportIC.target_rx_ptr == (func_addr(imp_fref) | EXPORT_IC_RX_FAST_TAG)` across
    // hot-code reload or purge!
    let mut closed_ext_decls: Vec<ClosedExtDecl> = Vec::new();
    if let Some(world) = closed_world {
        let mut imported_by_sym: HashMap<String, FuncId> = HashMap::new();
        let mut seen_mfa: HashSet<(u32, u32, u8)> = HashSet::new();
        for ext in &code_mod.ext_calls {
            let mfa = (ext.mod_atom, ext.fun_atom, ext.arity);
            if !seen_mfa.insert(mfa) {
                continue;
            }
            let Some(spec) = world.callees.get(&mfa) else {
                continue;
            };
            let fid_opt = if ext.mod_atom == code_mod.name_atom {
                local_export_fast.get(&(ext.fun_atom, ext.arity)).copied()
            } else if let Some(&existing) = imported_by_sym.get(&spec.symbol_name) {
                Some(existing)
            } else {
                let fid = obj_mod
                    .declare_function(&spec.symbol_name, Linkage::Import, &sig_fast)
                    .map_err(|e| JitCompileError::CodegenError(e.to_string()))?;
                imported_by_sym.insert(spec.symbol_name.clone(), fid);
                Some(fid)
            };
            if let Some(fid) = fid_opt {
                closed_ext_decls.push((mfa, fid, spec.base_clause, spec.pure_leaf));
            }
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

    let import_closed_ext =
        |obj_mod: &mut ObjectModule, func: &mut Function| -> Option<ClosedExtCalleeMap> {
            if closed_ext_decls.is_empty() {
                return None;
            }
            let mut map = HashMap::with_capacity(closed_ext_decls.len());
            for &(mfa, fid, bc, leaf) in &closed_ext_decls {
                let fref = obj_mod.declare_func_in_func(fid, func);
                map.insert(mfa, (fref, bc, leaf));
            }
            Some(map)
        };

    let mut fb_ctx = FunctionBuilderContext::new();
    let mut entry_func =
        Function::with_name_signature(UserFuncName::user(0, entry_func_id.as_u32()), sig_entry);
    let pre_entry = import_colocated_fast(&mut obj_mod, &mut entry_func);
    let pre_closed_entry = import_closed_ext(&mut obj_mod, &mut entry_func);
    let (mut inline_fast_ops, mut helper_callouts_emitted) = {
        let mut bx = FunctionBuilder::new(&mut entry_func, &mut fb_ctx);
        let counts = lower_pc_range_with_sandbox(
            &mut bx,
            code_mod,
            0,
            code_mod.insns.len(),
            &fast_by_entry_pc,
            None,
            Some(pre_entry),
            pre_closed_entry,
            frozen_limit,
            float_atom_id,
            phash2_atom_id,
            None,
            Some(lit_words),
            entry_call_conv,
            preemption_enabled,
            options.sandbox_surface,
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
        let pre_closed_fast = import_closed_ext(&mut obj_mod, &mut ffunc);
        let (f_ops, f_calls) = {
            let mut bx = FunctionBuilder::new(&mut ffunc, &mut fb_ctx);
            let counts = lower_pc_range_with_sandbox(
                &mut bx,
                code_mod,
                f_start,
                f_end,
                &fast_by_entry_pc,
                Some((fd.entry_pc, fd.arity)),
                Some(pre_fast),
                pre_closed_fast,
                frozen_limit,
                float_atom_id,
                phash2_atom_id,
                None,
                Some(lit_words),
                entry_call_conv,
                preemption_enabled,
                options.sandbox_surface,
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
            aot_key: code_mod.aot_key(),
            entry_symbol,
            func_fast_symbols,
        },
        inline_fast_ops,
        helper_callouts_emitted,
    })
}
