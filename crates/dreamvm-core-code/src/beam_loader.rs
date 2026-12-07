//! Real OTP 29 `.beam` loader (`#![forbid(unsafe_code)]`) over `erly-beam`'s
//! parser and `disasm` feature:
//! - Materializes `LitT` and inline compound literals (`Tuple`, `List`, `Binary`, `BitBinary`,
//!   `Float`, `FlatMap` + canonical keys tuple, `HAMT` `> 32` keys, `Export`) directly into
//!   `CodeModule`'s `SPACE_LITERAL` word buffer (`0` runtime deserialization per turn!).
//! - Lowers OTP 29 bytecode into a 1-word-per-PC `BytecodeStream` (`Box<[Insn], OriginAlloc<Code>>`)
//!   and `OriginAlloc<Code>`-accounted side-tables (`JumpTableDesc`, `ExportIC`, `MapKeyIC`,
//!   `BifIC`, `FunctionDesc`, `BifSiteDesc`, `TupleBuildDesc`, `UpdateRecordDesc`).

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_heap::bs_create::{BSF_ALIGNED, BSF_EXACT, BSF_LITTLE, BSF_NATIVE, BSF_SIGNED};
use dreamvm_core_heap::hamt::alloc_hamt_from_pairs;
use dreamvm_core_heap::literal_pool::LiteralSnapshot;
use dreamvm_core_heap::region::{RegionOwner, compute_flatmap_flags, pack_bytes_le_into_slice};
use dreamvm_core_heap::term_cmp::map_key_cmp;
use dreamvm_core_word::{
    AtomTable, CLOSURE_FLAG_EXT_FUN, RawWord, SMALL_MAX, SMALL_MIN, SPACE_LITERAL, SPACE_OLD,
    SPACE_YOUNG, TAG_BOXED, TAG_CONS, TAG_TUPLE,
};
use erly_beam::disasm::{
    Alloc, AllocKind, BeamType, BeamTypeBound, BeamTypeKind, DisasmError, ExecutableTables,
    Instruction as DisasmInsn, Operand, disassemble_executable, validate_executable_structure,
};
use erly_beam::{
    AtomEncoding, BeamError, LineFile, NativeRecordDefault, ParsedBeam, decode_recs_chunk,
};
use erly_etf::{Sign, Term};
use sha2::Digest;

use crate::{
    BS_START_PC24_NO_FAIL, BS_START_PC24_RESUME, BifIC, BifSiteDesc, BsBinaryDesc, BsCreateBinDesc,
    BsCreateSegOp, BsGeneralDesc, BsGeneralOp, BsTailDesc, CodeModule, CoverageMode, DebugLineSite,
    DisasmFunDesc, ExportIC, ExtCallDesc, ExtCallInlineKind, FunLabelDesc, FuncJitSlot,
    FunctionDesc, ImportDesc, InlineBifKind, Insn, InsnTypeHints, JumpTableDesc, LambdaDesc,
    LineSpanEntry, MAX_ARG, MAX_X_REGS, MakeFunDesc, MapKeyIC, MapOpDesc, ModuleCoverage,
    NO_FAIL_PC, NO_FAIL_PC24, NUM_F_REGS, NativeRecordOp, Op16, Opcode, RecordDefDesc,
    RecvMarkerTable, Reg16, RegTypeHint, TaggedTupleDesc, TupleBuildDesc, TypeTestKind,
    UpdateRecordDesc, alloc_code_slice, alloc_code_vec_with,
};

const FLATMAP_LITERAL_LIMIT: usize = 32;
// OTP's executable loader bounds Y operands by MAX_REG (beam_file.c).
const MAX_Y_REGS: u32 = 1024;

#[derive(Debug)]
pub enum BeamLoadError {
    Format(BeamError),
    Disasm(DisasmError),
    ObsoleteAtomTable,
    RegOutOfRange {
        kind: &'static str,
        index: u32,
    },
    /// A function, call, or import arity above OTP's `MAX_ARG` (255).
    ArityOutOfRange {
        op: &'static str,
        arity: u64,
    },
    LabelNotFound(u32),
    /// A label defined twice (`asm_load.c`: "label %d defined more than once").
    DuplicateLabel(u32),
    /// A label number at or above the `Code` header's label count.
    LabelOutOfRange {
        label: u32,
        count: u32,
    },
    LiteralPoolOverflow,
    PcOverflow,
    MalformedOperand {
        op: &'static str,
        detail: &'static str,
    },
    /// A value OTP's loader accepts but DREAM's instruction encoding cannot hold,
    /// such as a stack frame of more than 65535 words. The load fails instead of
    /// truncating the value.
    ImplementationLimit {
        op: &'static str,
        what: &'static str,
    },
    RecordChunk(&'static str),
    MissingLocalRecordDefinition(String),
    DebugInfoChunk(crate::debug_info::DebugInfoChunkError),
    /// The module named a new atom and the atom table is full. OTP stops the emulator
    /// here; DREAM fails the load and keeps running.
    AtomTableFull(dreamvm_core_word::AtomTableFull),
}

impl From<BeamError> for BeamLoadError {
    fn from(e: BeamError) -> Self {
        match e {
            BeamError::RecsChunk(rc) => Self::RecordChunk(rc.detail),
            other => Self::Format(other),
        }
    }
}

impl From<DisasmError> for BeamLoadError {
    fn from(e: DisasmError) -> Self {
        Self::Disasm(e)
    }
}

/// Return an executable `.beam` module's 16-byte MD5 digest after structural admission
/// (`erts_internal:beamfile_module_md5/1`), validating executable framing, atom table
/// encoding, literals, line table, instruction structure, and optional `Recs` / `DbgB`
/// chunks without constructing a [`CodeModule`].
pub fn beamfile_module_md5(bytes: &[u8]) -> Result<[u8; 16], BeamLoadError> {
    // OTP's raw `erts_internal:beamfile_module_md5/1` inspects uncompressed IFF `FOR1...BEAM`
    // bytes only (`code:module_md5/1` decompresses gzip streams before calling it).
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return Err(erly_beam::BeamError::InvalidMagic.into());
    }
    let parsed = ParsedBeam::parse_executable(bytes)?;
    if parsed.atom_encoding() == AtomEncoding::Latin1Obsolete {
        return Err(BeamLoadError::ObsoleteAtomTable);
    }
    let literals = parsed.literals().transpose()?.unwrap_or_default();
    parsed.lines().transpose()?;
    erly_beam::disasm::validate_executable_structure(&parsed, &literals)?;
    if let Some(recs_chunk) = parsed.chunk(b"Recs") {
        decode_recs_chunk(recs_chunk.data, parsed.atoms(), &literals)?;
    }
    if let Some(dbgb_chunk) = parsed.chunk(b"DbgB") {
        crate::debug_info::decode_dbgb_chunk(dbgb_chunk.data, parsed.atoms(), &literals)
            .map_err(BeamLoadError::DebugInfoChunk)?;
    }
    Ok(parsed.module_md5())
}

/// Probes the declared module name and MD5 digest of a `.beam` binary (plain or gzipped)
/// without lowering its bytecode stream.
///
/// This is deliberately lighter than executable admission: it validates the
/// container framing and decodes the atom table, digest, and nothing else. It
/// neither validates executable instruction structure, literals, or the line
/// table, checks `Recs` / `DbgB` chunks, nor rejects the obsolete atom
/// encoding. Use [`beamfile_module_md5`] or [`load_beam_module`] when the
/// module must pass executable admission too.
pub fn probe_beam_module_meta(bytes: &[u8]) -> Result<(String, [u8; 16]), BeamLoadError> {
    let parsed = ParsedBeam::parse_executable(bytes)?;
    let mod_name = parsed
        .atoms()
        .first()
        .map(|a| a.as_str().to_owned())
        .unwrap_or_default();
    Ok((mod_name, parsed.module_md5()))
}

/// How a module is lowered at load time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadOptions {
    /// Instrument each `debug_line` of kind `line` for line breakpoints, as
    /// OTP's loader does while debugger support and its line-breakpoint
    /// instrumentation are on (`instrumenting_line_breakpoints` in `ops.tab`).
    pub line_breakpoints: bool,
    /// Active runtime coverage mode (`code:set_coverage_mode/1`) latched when lowering.
    pub coverage_mode: CoverageMode,
    /// Whether entry-patch lowering may resolve process-global `dreamvm dev` BIFs.
    pub include_dev_bifs: bool,
}

const BEAMFILE_EXECUTABLE_LINE: u32 = 1;
const BEAMFILE_FORCE_LINE_COUNTERS: u32 = 2;

#[inline]
fn is_synthesized_module_info(name: &str, arity: u32) -> bool {
    name == "module_info" && (arity == 0 || arity == 1)
}

#[inline]
fn extract_executable_line_operands(insn: &DisasmInsn) -> Option<(u32, u32)> {
    if insn.op.name != "executable_line" {
        return None;
    }
    let (Some(Operand::U(loc_idx)), Some(Operand::U(cover_id))) =
        (insn.args.first(), insn.args.get(1))
    else {
        return None;
    };
    Some((
        u32::try_from(*loc_idx).ok()?,
        u32::try_from(*cover_id).ok()?,
    ))
}

/// Parses and lowers a compiled OTP 29 `.beam` binary into an immutable `CodeModule`
/// accounted under `OriginAlloc<Code>` with `LitT` materialized in `SPACE_LITERAL`.
/// The caller's atom admission policy applies to both atom-table entries and
/// literal names, including the module and function names of external funs.
/// Atom admission is not transactional: atoms interned before a later step
/// fails stay in the table; the module itself is only published on success.
/// Bit-syntax match instructions that need an eight-bit unit field reject
/// larger units with [`BeamLoadError::ImplementationLimit`].
pub fn load_beam_module(bytes: &[u8], atoms: &AtomTable) -> Result<CodeModule, BeamLoadError> {
    load_beam_module_with(bytes, atoms, LoadOptions::default())
}

/// [`load_beam_module`] with explicit [`LoadOptions`].
pub fn load_beam_module_with(
    bytes: &[u8],
    atoms: &AtomTable,
    options: LoadOptions,
) -> Result<CodeModule, BeamLoadError> {
    let raw_sha256: [u8; 32] = sha2::Sha256::digest(bytes).into();
    let parsed = ParsedBeam::parse_executable(bytes)?;
    if parsed.atom_encoding() == AtomEncoding::Latin1Obsolete {
        return Err(BeamLoadError::ObsoleteAtomTable);
    }
    let exports_raw = parsed.exports()?;
    let imports_raw = parsed.imports()?;
    let locals_raw = parsed.locals()?;
    let lit_terms = parsed.literals().transpose()?.unwrap_or_default();
    validate_executable_structure(&parsed, &lit_terms)?;
    let line_table = parsed.lines().transpose()?;
    let md5 = parsed.module_md5();
    let attributes_etf = parsed.attributes().transpose()?;
    let compile_info_etf = parsed.compile_info().transpose()?;
    let disasm = disassemble_executable(
        &parsed,
        ExecutableTables {
            imports: &imports_raw,
            literals: &lit_terms,
            lines: line_table.as_ref(),
        },
    )?;

    // OTP's `beam_file.c` puts every atom-chunk entry into the atom table before the
    // code is lowered, so later lookups by name only find existing atoms.
    for atom in parsed.atoms() {
        atoms
            .try_intern(atom.as_str())
            .map_err(BeamLoadError::AtomTableFull)?;
    }
    let mod_atom = atoms.intern(disasm.module.as_str());

    // Resolve effective load-time coverage mode. `BEAMFILE_FORCE_LINE_COUNTERS` is a
    // compiler-side instruction (`beam_asm.erl:line_bits/2`) that selects `LineCounters`
    // for the module regardless of how many valid executable-line entries it carries,
    // and overrides even `CoverageMode::None` (OTP admits such modules with empty line
    // coverage; function coverage stays per-function). Unforced `Line | LineCounters`
    // without `BEAMFILE_EXECUTABLE_LINE` or without any valid `loc_idx > 0`
    // `executable_line` instruction falls back to `CoverageMode::None`.
    let line_flags = line_table.as_ref().map_or(0, |lt| lt.flags);
    let mut line_slots = HashMap::new();
    let mut cov_line_entries: Vec<(u32, u32)> = Vec::new();
    let effective_cov_mode = if options.coverage_mode == CoverageMode::None
        && (line_flags & BEAMFILE_FORCE_LINE_COUNTERS) == 0
    {
        CoverageMode::None
    } else {
        if let Some(lt) = line_table.as_ref()
            && (line_flags & (BEAMFILE_EXECUTABLE_LINE | BEAMFILE_FORCE_LINE_COUNTERS)) != 0
        {
            for (f_idx, func) in disasm.functions.iter().enumerate() {
                // OTP starts a new line position at each function. Within a
                // function only consecutive references to a location share it.
                let mut previous = None;
                for (i_idx, insn) in func.instructions.iter().enumerate() {
                    if let Some((loc_idx, cover_id)) = extract_executable_line_operands(insn)
                        && loc_idx > 0
                        && let Some(entry) = lt.entries.get((loc_idx - 1) as usize)
                    {
                        let slot = if let Some((loc, slot)) = previous
                            && loc == loc_idx
                        {
                            cov_line_entries[slot as usize].1 = cover_id;
                            slot
                        } else {
                            let slot = cov_line_entries.len() as u32;
                            cov_line_entries.push((entry.line, cover_id));
                            slot
                        };
                        line_slots.insert((f_idx, i_idx), slot);
                        previous = Some((loc_idx, slot));
                    } else if insn.op.name == "debug_line"
                        || (insn.op.name == "line"
                            && previous.is_some_and(|(loc, _)| {
                                !matches!(insn.args.first(), Some(Operand::U(idx)) if *idx == u64::from(loc))
                            }))
                    {
                        previous = None;
                    }
                }
            }
        }
        if (line_flags & BEAMFILE_FORCE_LINE_COUNTERS) != 0 {
            CoverageMode::LineCounters
        } else {
            match options.coverage_mode {
                CoverageMode::None => CoverageMode::None,
                CoverageMode::Function => CoverageMode::Function,
                CoverageMode::FunctionCounters => CoverageMode::FunctionCounters,
                CoverageMode::Line | CoverageMode::LineCounters => {
                    if (line_flags & BEAMFILE_EXECUTABLE_LINE) != 0 && !cov_line_entries.is_empty()
                    {
                        options.coverage_mode
                    } else {
                        CoverageMode::None
                    }
                }
            }
        }
    };
    if !effective_cov_mode.is_line_mode() {
        line_slots.clear();
        cov_line_entries.clear();
    }

    let emit_func_probes = matches!(
        effective_cov_mode,
        CoverageMode::Function | CoverageMode::FunctionCounters
    );
    let mut func_cov_slots: Vec<u32> = Vec::new();
    let mut cov_func_entries: Vec<(u32, u8)> = Vec::new();
    let mut cov_func_line_ranges: Vec<(u32, u32)> = Vec::new();
    let mut cov_func_line_slots: Vec<u32> = Vec::new();
    if effective_cov_mode != CoverageMode::None {
        func_cov_slots.reserve(disasm.functions.len());
        for (f_idx, func) in disasm.functions.iter().enumerate() {
            if is_synthesized_module_info(func.name.as_str(), func.arity) {
                func_cov_slots.push(u32::MAX);
            } else {
                let slot = cov_func_entries.len() as u32;
                let fun_atom = atoms.intern(func.name.as_str());
                let arity = u8::try_from(func.arity).unwrap_or(u8::MAX);
                cov_func_entries.push((fun_atom, arity));
                func_cov_slots.push(if emit_func_probes { slot } else { u32::MAX });
                if effective_cov_mode.is_line_mode() {
                    let start = cov_func_line_slots.len() as u32;
                    for i_idx in 0..func.instructions.len() {
                        if let Some(&lslot) = line_slots.get(&(f_idx, i_idx))
                            && cov_func_line_slots[start as usize..].last() != Some(&lslot)
                        {
                            cov_func_line_slots.push(lslot);
                        }
                    }
                    let len = (cov_func_line_slots.len() as u32) - start;
                    cov_func_line_ranges.push((start, len));
                }
            }
        }
    }

    // Pass 1: Compute exact 1-word-per-PC addresses for every `label` in the module.
    // Each label is below the `Code` header's count and defined once (`asm_load.c`).
    let label_count = code_header_label_count(&parsed)?;
    let mut label_to_pc: HashMap<u32, u32> = HashMap::new();
    let mut scan_pc: u32 = 0;
    for (f_idx, func) in disasm.functions.iter().enumerate() {
        let fn_cov_slot = func_cov_slots.get(f_idx).copied().unwrap_or(u32::MAX);
        for (i_idx, insn) in func.instructions.iter().enumerate() {
            if insn.op.name == "label" {
                let lbl = extract_u32(insn.args.first(), "label", "id")?;
                if lbl >= label_count {
                    return Err(BeamLoadError::LabelOutOfRange {
                        label: lbl,
                        count: label_count,
                    });
                }
                if label_to_pc.insert(lbl, scan_pc).is_some() {
                    return Err(BeamLoadError::DuplicateLabel(lbl));
                }
                if lbl == func.entry && fn_cov_slot != u32::MAX {
                    scan_pc = scan_pc.checked_add(1).ok_or(BeamLoadError::PcOverflow)?;
                }
            } else {
                let count =
                    insn_word_count(insn, options, line_slots.contains_key(&(f_idx, i_idx)))?;
                scan_pc = scan_pc
                    .checked_add(count as u32)
                    .ok_or(BeamLoadError::PcOverflow)?;
            }
        }
    }
    if scan_pc >= NO_FAIL_PC24 {
        return Err(BeamLoadError::PcOverflow);
    }

    // Build `exports: HashMap<(fun_atom, arity), entry_pc>` + `exports_table`.
    let mut exports: HashMap<(u32, u8), u32> = HashMap::with_capacity(exports_raw.len());
    let mut exports_table: Vec<FunLabelDesc> = Vec::with_capacity(exports_raw.len());
    for exp in &exports_raw {
        let fun_atom = atoms.intern(exp.name.as_str());
        let entry_pc = *label_to_pc
            .get(&exp.label)
            .ok_or(BeamLoadError::LabelNotFound(exp.label))?;
        exports_table.push(FunLabelDesc {
            fun_atom,
            arity: exp.arity,
            label: exp.label,
            entry_pc,
        });
        if let Ok(arity_u8) = u8::try_from(exp.arity) {
            exports.insert((fun_atom, arity_u8), entry_pc);
        }
    }

    let mut imports_table: Vec<ImportDesc> = Vec::with_capacity(imports_raw.len());
    for imp in &imports_raw {
        imports_table.push(ImportDesc {
            mod_atom: atoms.intern(imp.module.as_str()),
            fun_atom: atoms.intern(imp.name.as_str()),
            arity: imp.arity,
        });
    }

    let mut locals_table: Vec<FunLabelDesc> = Vec::with_capacity(locals_raw.len());
    for loc in &locals_raw {
        locals_table.push(FunLabelDesc {
            fun_atom: atoms.intern(loc.name.as_str()),
            arity: loc.arity,
            label: loc.label,
            // OTP bounds LocT fields only as `label >= 0` (beam_file.c
            // `parse_export_table`, shared with ExpT) and reads LocT for JIT
            // assembly dumps, so a label no `label` instruction defines stays
            // loadable. Publish the module-wide no-PC sentinel rather than 0,
            // which is a real first-instruction position.
            entry_pc: label_to_pc.get(&loc.label).copied().unwrap_or(NO_FAIL_PC24),
        });
    }

    // Build `lambdas` table in `FunT` (`old_index`) order, upserting duplicate
    // `(index, callable_arity)` declarations like OTP's `erts_fun_entry_put`
    // during load finalization (`erts/emulator/beam/jit/asm_load.c`): within one
    // module the comparator's module and code digest are constant, so the first
    // matching declaration establishes `(old_index, old_uniq)` and the last one
    // supplies the `(fun_atom, entry_pc)` code address. OTP compares the signed
    // `arity - num_free`; DREAM compacts that callable arity into the
    // non-negative `0..=u8::MAX` range (saturating), and the ordinary compiler
    // emits a callable arity inside that range for every valid module (its
    // validator asserts nonnegativity for `make_fun3`), which is the domain
    // where this fold and OTP's upsert agree.
    let mut raw_lambdas: Vec<(u32, u8, u16, u32, u32, u32, u32)> =
        Vec::with_capacity(disasm.lambdas.len());
    for (ordinal, lam) in disasm.lambdas.iter().enumerate() {
        let entry_pc = *label_to_pc
            .get(&lam.label)
            .ok_or(BeamLoadError::LabelNotFound(lam.label))?;
        let callable_arity = lam.arity.saturating_sub(lam.num_free);
        raw_lambdas.push((
            atoms.intern(lam.function.as_str()),
            u8::try_from(callable_arity).unwrap_or(u8::MAX),
            u16::try_from(lam.num_free).unwrap_or(u16::MAX),
            entry_pc,
            lam.index,
            ordinal as u32,
            lam.old_uniq,
        ));
    }
    #[derive(Clone, Copy)]
    struct LambdaFold {
        old_index: u32,
        old_uniq: u32,
        fun_atom: u32,
        entry_pc: u32,
    }
    let mut lambda_bounds: HashMap<(u32, u8), LambdaFold> =
        HashMap::with_capacity(raw_lambdas.len());
    for &(fun_atom, arity, _num_free, entry_pc, index, old_index, old_uniq) in &raw_lambdas {
        lambda_bounds
            .entry((index, arity))
            .and_modify(|fold| {
                fold.fun_atom = fun_atom;
                fold.entry_pc = entry_pc;
            })
            .or_insert(LambdaFold {
                old_index,
                old_uniq,
                fun_atom,
                entry_pc,
            });
    }
    let mut lambdas: Vec<LambdaDesc> = Vec::with_capacity(raw_lambdas.len());
    for &(_, arity, num_free, _, index, _, _) in &raw_lambdas {
        // Pass 1 inserted a fold for every `(index, arity)` key these same raw
        // rows carry, so the lookup cannot miss.
        let fold = lambda_bounds
            .get(&(index, arity))
            .copied()
            .expect("pass 1 inserted every (index, arity) fold");
        lambdas.push(LambdaDesc {
            fun_atom: fold.fun_atom,
            arity,
            num_free,
            entry_pc: fold.entry_pc,
            index,
            old_index: fold.old_index,
            old_uniq: fold.old_uniq,
        });
    }

    // Pass 2: Materialize `SPACE_LITERAL` values and lower instructions + side-tables.
    let mut ctx = LowerCtx::new(mod_atom, atoms, &label_to_pc);
    ctx.line_breakpoints = options.line_breakpoints;
    ctx.coverage_mode = effective_cov_mode;
    ctx.include_dev_bifs = options.include_dev_bifs;
    for t in &lit_terms {
        let w = ctx.materialize_etf_term(t)?;
        ctx.lit_table_roots.push(w);
    }
    let attributes_lit = match &attributes_etf {
        Some(t) => ctx.materialize_etf_term(t)?,
        None => RawWord::nil(),
    };
    let compile_info_lit = match &compile_info_etf {
        Some(t) => ctx.materialize_etf_term(t)?,
        None => RawWord::nil(),
    };
    if let Some(recs_chunk) = parsed.chunk(b"Recs") {
        ctx.decode_and_intern_recs_chunk(recs_chunk.data, parsed.atoms(), &lit_terms)?;
    }
    // A chunk of another version is ignored, as OTP ignores it.
    let debug_info = match parsed.chunk(b"DbgB") {
        Some(dbgb_chunk) => {
            crate::debug_info::decode_dbgb_chunk(dbgb_chunk.data, parsed.atoms(), &lit_terms)
                .map_err(BeamLoadError::DebugInfoChunk)?
        }
        None => None,
    };
    let has_debug_table = debug_info.is_some();
    // Match OTP's `beamfile_read_lines` (`erts/emulator/beam/beam_file.c`):
    // `Line` wire index 0 (`LineFile::Source`) unconditionally resolves to
    // `{module}.erl`, while explicit `LineFile::Named(_)` entries live in the
    // `Line` chunk `fname_table`.
    let default_source = format!("{}.erl", disasm.module.as_str());
    let named_files: std::collections::HashSet<&str> = line_table
        .as_ref()
        .map(|lt| lt.files.iter().map(String::as_str).collect())
        .unwrap_or_default();
    let mut line_files_vec: Vec<String> = Vec::new();
    let mut line_file_ids: HashMap<String, u16> = HashMap::new();
    let mut line_spans: Vec<LineSpanEntry> = Vec::new();

    let mut functions: Vec<FunctionDesc> = Vec::with_capacity(disasm.functions.len());
    let mut disasm_functions: Vec<DisasmFunDesc> = Vec::with_capacity(disasm.functions.len());
    let mut on_load_entry_pc: Option<u32> = None;

    for (f_idx, func) in disasm.functions.iter().enumerate() {
        let fun_atom = atoms.intern(func.name.as_str());
        let arity = u8::try_from(func.arity).unwrap_or(u8::MAX);
        let func_info_pc = ctx.insns.len() as u32;
        let entry_pc = *label_to_pc
            .get(&func.entry)
            .ok_or(BeamLoadError::LabelNotFound(func.entry))?;
        if func.instructions.iter().any(|i| i.op.name == "on_load") {
            on_load_entry_pc = Some(entry_pc);
        }
        let is_exported = exports.contains_key(&(fun_atom, arity));
        let func_idx = functions.len() as u32;
        let fn_cov_slot = func_cov_slots.get(f_idx).copied().unwrap_or(u32::MAX);
        functions.push(FunctionDesc {
            fun_atom,
            arity,
            is_exported,
            func_info_pc,
            entry_pc,
        });
        disasm_functions.push(DisasmFunDesc {
            fun_atom,
            arity: func.arity,
            entry_label: func.entry,
            raw_insn_count: func.instructions.len() as u32,
        });

        for (i_idx, insn) in func.instructions.iter().enumerate() {
            let cur_pc = ctx.insns.len() as u32;
            let resolved_loc: Option<(&str, u32)> = if let Some(loc) = &insn.location {
                let loc_file: &str = &loc.file;
                let file = if !loc_file.is_empty() && named_files.contains(loc_file) {
                    loc_file
                } else {
                    default_source.as_str()
                };
                Some((file, loc.line))
            } else {
                let marker_loc_idx = match insn.op.name {
                    "executable_line" => match insn.args.first() {
                        Some(Operand::U(idx)) => Some(*idx),
                        _ => None,
                    },
                    "debug_line" => match (insn.args.first(), insn.args.get(1)) {
                        (Some(Operand::Atom(Some(kind))), Some(Operand::U(idx)))
                            if kind.as_str() != "entry" =>
                        {
                            Some(*idx)
                        }
                        _ => None,
                    },
                    _ => None,
                };
                marker_loc_idx.and_then(|idx| {
                    if idx == 0 {
                        return None;
                    }
                    let lt = line_table.as_ref()?;
                    let entry = lt.entries.get(usize::try_from(idx - 1).ok()?)?;
                    let file = match &entry.file {
                        LineFile::Source => default_source.as_str(),
                        // A `Named` index resolves into the same `files` the
                        // `named_files` set was built from, so no membership
                        // re-check is needed here.
                        LineFile::Named(i) => lt.files.get(*i as usize)?.as_str(),
                    };
                    Some((file, entry.line))
                })
            };
            if let Some((file_str, line_num)) = resolved_loc {
                let file_idx_opt = if let Some(&id) = line_file_ids.get(file_str) {
                    Some(id)
                } else if let Ok(id) = u16::try_from(line_files_vec.len()) {
                    let owned = file_str.to_owned();
                    line_files_vec.push(owned.clone());
                    line_file_ids.insert(owned, id);
                    Some(id)
                } else {
                    None
                };
                if let Some(file_idx) = file_idx_opt {
                    let entry = LineSpanEntry {
                        pc: cur_pc,
                        file_idx,
                        line: line_num,
                    };
                    if let Some(last) = line_spans.last_mut()
                        && last.pc == cur_pc
                    {
                        *last = entry;
                    } else {
                        line_spans.push(entry);
                    }
                }
            }

            if insn.op.name == "debug_line" {
                ctx.debug_line = resolved_loc.map_or(0, |(_, line)| line);
            }
            let before = ctx.insns.len();
            let line_slot = line_slots.get(&(f_idx, i_idx)).copied();
            ctx.lower_one(insn, func_idx, line_slot)?;
            let emitted = ctx.insns.len() - before;
            ctx.record_insn_type_hints(before, insn);
            debug_assert_eq!(
                emitted,
                insn_word_count(insn, options, line_slot.is_some())?,
                "Pass 1 / Pass 2 PC mismatch on opcode {}",
                insn.op.name
            );
            if insn.op.name == "label"
                && fn_cov_slot != u32::MAX
                && extract_u32(insn.args.first(), "label", "id")? == func.entry
            {
                ctx.insns.push(Insn::pack_ri32(
                    Opcode::BCoverageFunc,
                    u8::from(effective_cov_mode.is_function_counters()),
                    0,
                    fn_cov_slot,
                ));
                ctx.insn_type_hints.push(InsnTypeHints::default());
            }
        }
    }

    // `code:get_debug_info/1` lists only the items an instrumented `debug_line`
    // located (`asm_load.c` sets `location_index` on `i_debug_line`).
    let debug_info_lit = match &debug_info {
        Some(info) if options.line_breakpoints => {
            let mut item_lines = vec![None; info.items.len()];
            for &(item, line) in &ctx.debug_item_lines {
                if let Some(slot) = item_lines.get_mut(item) {
                    *slot = Some(line);
                }
            }
            let entries = crate::debug_info::debug_info_entries(info, &item_lines);
            ctx.materialize_debug_info(&entries)?
        }
        _ => RawWord::nil(),
    };

    let drmt_raw = parsed
        .chunk(crate::type_table::DRMT_CHUNK_ID)
        .map(|c| c.data);
    let dbgi_raw = parsed.chunk(b"Dbgi").map(|c| c.data);
    let type_table = crate::type_table::build_lazy_beam_type_table(
        mod_atom,
        disasm.module.as_str(),
        atoms,
        parsed.atoms(),
        dbgi_raw,
        attributes_etf.as_ref(),
        drmt_raw,
        &exports_raw,
        &disasm.functions,
        &mut |sorted_key_atoms| ctx.intern_struct_key_tuple_root(sorted_key_atoms),
    );

    let coverage = (effective_cov_mode != CoverageMode::None).then(|| {
        let fc_len = if emit_func_probes {
            cov_func_entries.len()
        } else {
            0
        };
        Arc::new(ModuleCoverage {
            mode: effective_cov_mode,
            func_counters: alloc_code_vec_with(fc_len, |_| core::sync::atomic::AtomicU64::new(0)),
            func_entries: alloc_code_slice(&cov_func_entries),
            func_line_ranges: alloc_code_slice(&cov_func_line_ranges),
            func_line_slots: alloc_code_slice(&cov_func_line_slots),
            line_counters: alloc_code_vec_with(cov_line_entries.len(), |_| {
                core::sync::atomic::AtomicU64::new(0)
            }),
            line_entries: alloc_code_slice(&cov_line_entries),
        })
    });

    Ok(ctx.finish(
        functions,
        exports,
        lambdas,
        on_load_entry_pc,
        coverage,
        BeamLoadedMeta {
            md5,
            raw_sha256,
            attributes_lit,
            compile_info_lit,
            has_debug_table,
            debug_info_lit,
            imports_table,
            exports_table,
            locals_table,
            disasm_functions,
            line_files: line_files_vec,
            line_spans,
            type_table,
        },
    ))
}

/// Parses and lowers a Gleam `1.19.2` `.beam` binary paired with its `.cache` `ModuleInterface`
/// sidecar (`erly_syntax::gleam_cache`), populating `CodeModule::type_table` with custom ADT variant
/// arities and `Int`/`Float` parameter/return types. The atoms [`load_beam_module`] admitted
/// stay admitted if the sidecar payload is malformed; no module value is published then.
pub fn load_beam_module_with_gleam_cache(
    beam_bytes: &[u8],
    gleam_cache_bytes: &[u8],
    atoms: &AtomTable,
) -> Result<CodeModule, BeamLoadError> {
    let mut module = load_beam_module(beam_bytes, atoms)?;
    let iface = erly_syntax::gleam_cache::parse(gleam_cache_bytes).map_err(|error| {
        BeamLoadError::MalformedOperand {
            op: "gleam_cache",
            detail: match &error {
                erly_syntax::gleam_cache::GleamCacheError::TooLarge { .. } => {
                    "Gleam .cache ModuleInterface payload exceeds the size limit"
                }
                // `parse` rejects oversized inputs up front; everything else
                // it returns is a decode failure.
                _ => "malformed Gleam 1.19.2 .cache ModuleInterface payload",
            },
        }
    })?;
    module
        .type_table
        .attach_gleam_interface(&iface, &[], &module.exports, atoms);
    Ok(module)
}

/// Whether a `debug_line` is a line marker rather than a function entry.
fn is_debug_line_marker(insn: &DisasmInsn) -> bool {
    matches!(insn.args.first(), Some(Operand::Atom(Some(kind))) if kind.as_str() != "entry")
}

fn operand_type_hint(arg: Option<&Operand>) -> RegTypeHint {
    match arg {
        Some(Operand::TypedReg { typ, .. }) => beam_type_to_hint(typ),
        _ => RegTypeHint::UNKNOWN,
    }
}

fn beam_type_to_hint(typ: &BeamType) -> RegTypeHint {
    match typ.kinds.as_slice() {
        [BeamTypeKind::Integer] => {
            if let Some(r) = typ.numeric_range
                && let (BeamTypeBound::Value(lo), BeamTypeBound::Value(hi)) = (r.low, r.high)
                && lo >= SMALL_MIN
                && hi <= SMALL_MAX
            {
                RegTypeHint::SMALL_I61
            } else {
                RegTypeHint::INTEGER
            }
        }
        [BeamTypeKind::Float] => RegTypeHint::FINITE_FLOAT,
        [BeamTypeKind::Float, BeamTypeKind::Integer] => RegTypeHint::NUMBER,
        [BeamTypeKind::Atom] => RegTypeHint::ATOM,
        [BeamTypeKind::Cons] => RegTypeHint::CONS,
        [BeamTypeKind::Nil] => RegTypeHint::NIL,
        [BeamTypeKind::Cons, BeamTypeKind::Nil] => RegTypeHint::LIST,
        [BeamTypeKind::Tuple] => RegTypeHint::TUPLE,
        [BeamTypeKind::Map] => RegTypeHint::MAP,
        [BeamTypeKind::Bitstring] => {
            if typ
                .bitstring_unit
                .is_some_and(|u| u >= 8 && u.is_multiple_of(8))
            {
                RegTypeHint::BINARY
            } else {
                RegTypeHint::BITSTRING
            }
        }
        [BeamTypeKind::Pid] => RegTypeHint::PID,
        [BeamTypeKind::Port] => RegTypeHint::PORT,
        [BeamTypeKind::Reference] => RegTypeHint::REFERENCE,
        [BeamTypeKind::Fun] => RegTypeHint::FUN,
        _ => RegTypeHint::UNKNOWN,
    }
}

/// The label count of the `Code` chunk header, which the disassembler has validated.
fn code_header_label_count(parsed: &ParsedBeam) -> Result<u32, BeamLoadError> {
    parsed
        .chunk(b"Code")
        .and_then(|code| code.data.get(12..16))
        .and_then(|word| word.try_into().ok())
        .map(u32::from_be_bytes)
        .ok_or(BeamLoadError::MalformedOperand {
            op: "label",
            detail: "Code header without a label count",
        })
}

/// Exact number of `Insn` words emitted for a single `erly_beam::disasm::Instruction`.
fn insn_word_count(
    insn: &DisasmInsn,
    options: LoadOptions,
    emit_line_probe: bool,
) -> Result<usize, BeamLoadError> {
    match insn.op.name {
        // An instrumented line marker is `BDebugLine`, the `erts_internal:breakpoint/4`
        // call, and `BDebugLineRestore`.
        "debug_line" if options.line_breakpoints && is_debug_line_marker(insn) => Ok(3),
        "executable_line" if emit_line_probe => Ok(1),
        "label" | "line" | "executable_line" | "debug_line" | "int_code_end" => Ok(0),
        "init_yregs" => {
            let Some(Operand::List(items)) = insn.args.first() else {
                return Err(BeamLoadError::MalformedOperand {
                    op: "init_yregs",
                    detail: "expected register list",
                });
            };
            Ok(items.len())
        }
        // A tail call of `erlang:hibernate/0` becomes call, `[deallocate]`, return.
        "call_ext_only" if calls_hibernate_0(insn.args.get(1)) => Ok(2),
        "call_ext_last" if calls_hibernate_0(insn.args.get(1)) => {
            let dealloc = tail_dealloc(insn.args.get(2), insn.op.name)?;
            Ok(if dealloc > 0 { 3 } else { 2 })
        }
        "call_last" | "call_ext_last" => {
            let dealloc = tail_dealloc(insn.args.get(2), insn.op.name)?;
            Ok(if dealloc > 0 { 2 } else { 1 })
        }
        "apply_last" => {
            let dealloc = tail_dealloc(insn.args.get(1), "apply_last")?;
            Ok(if dealloc > 0 { 2 } else { 1 })
        }
        "allocate_heap" | "allocate_heap_zero" => {
            let heap_need = extract_alloc_words(insn.args.get(1), insn.op.name)?;
            Ok(if heap_need > u32::from(u16::MAX) {
                2
            } else {
                1
            })
        }
        "bs_match" => {
            let Some(Operand::List(items)) = insn.args.get(2) else {
                return Err(BeamLoadError::MalformedOperand {
                    op: "bs_match",
                    detail: "expected command list",
                });
            };
            count_bs_match_commands(items)
        }
        _ => Ok(1),
    }
}

struct BeamLoadedMeta {
    md5: [u8; 16],
    raw_sha256: [u8; 32],
    attributes_lit: RawWord,
    compile_info_lit: RawWord,
    has_debug_table: bool,
    debug_info_lit: RawWord,
    imports_table: Vec<ImportDesc>,
    exports_table: Vec<FunLabelDesc>,
    locals_table: Vec<FunLabelDesc>,
    disasm_functions: Vec<DisasmFunDesc>,
    line_files: Vec<String>,
    line_spans: Vec<LineSpanEntry>,
    type_table: crate::type_table::LazyTypeTable,
}

struct LowerCtx<'a> {
    mod_atom: u32,
    atoms: &'a AtomTable,
    label_to_pc: &'a HashMap<u32, u32>,
    lit_words: Vec<RawWord>,
    lit_table_roots: Vec<RawWord>,
    root_literals: Vec<RawWord>,
    lit_chunk_cache: HashMap<u32, Op16>,
    raw_root_cache: HashMap<u64, Op16>,
    insns: Vec<Insn>,
    insn_type_hints: Vec<InsnTypeHints>,
    jump_tables: Vec<JumpTableDesc>,
    ext_calls: Vec<ExtCallDesc>,
    ext_call_inline_kinds: Vec<ExtCallInlineKind>,
    ext_call_dedup: HashMap<(u32, u32, u8), u32>,
    /// How many `ExportIC` slots this module carries. The caches carry no
    /// construction-time identity, only the resolved destination published
    /// at runtime.
    export_ic_count: usize,
    bif_ic_keys: Vec<u64>,
    map_key_ic_atoms: Vec<u32>,
    bif_sites: Vec<BifSiteDesc>,
    bif_inline_kinds: Vec<InlineBifKind>,
    tagged_tuples: Vec<TaggedTupleDesc>,
    tuple_builds: Vec<TupleBuildDesc>,
    update_records: Vec<UpdateRecordDesc>,
    make_funs: Vec<MakeFunDesc>,
    map_ops: Vec<MapOpDesc>,
    bs_binaries: Vec<BsBinaryDesc>,
    bs_tails: Vec<BsTailDesc>,
    bs_generals: Vec<BsGeneralDesc>,
    bs_creates: Vec<BsCreateBinDesc>,
    record_defs: Vec<RecordDefDesc>,
    native_record_ops: Vec<NativeRecordOp>,
    /// Running [`CodeModule::x_regs_needed`] bound.
    x_regs_needed: u32,
    /// [`LoadOptions::line_breakpoints`].
    line_breakpoints: bool,
    coverage_mode: CoverageMode,
    include_dev_bifs: bool,
    /// The line of the `debug_line` being lowered.
    debug_line: u32,
    debug_line_sites: Vec<DebugLineSite>,
    /// `(DbgB item index, line)` of each instrumented `debug_line`.
    debug_item_lines: Vec<(usize, u32)>,
}

impl<'a> LowerCtx<'a> {
    fn new(mod_atom: u32, atoms: &'a AtomTable, label_to_pc: &'a HashMap<u32, u32>) -> Self {
        Self {
            mod_atom,
            atoms,
            label_to_pc,
            lit_words: vec![RawWord::nil()],
            lit_table_roots: Vec::new(),
            root_literals: Vec::new(),
            lit_chunk_cache: HashMap::new(),
            raw_root_cache: HashMap::new(),
            insns: Vec::new(),
            insn_type_hints: Vec::new(),
            jump_tables: Vec::new(),
            ext_calls: Vec::new(),
            ext_call_inline_kinds: Vec::new(),
            ext_call_dedup: HashMap::new(),
            export_ic_count: 0,
            bif_ic_keys: Vec::new(),
            map_key_ic_atoms: Vec::new(),
            bif_sites: Vec::new(),
            bif_inline_kinds: Vec::new(),
            tagged_tuples: Vec::new(),
            tuple_builds: Vec::new(),
            update_records: Vec::new(),
            make_funs: Vec::new(),
            map_ops: Vec::new(),
            bs_binaries: Vec::new(),
            bs_tails: Vec::new(),
            bs_generals: Vec::new(),
            bs_creates: Vec::new(),
            record_defs: Vec::new(),
            native_record_ops: Vec::new(),
            x_regs_needed: 0,
            line_breakpoints: false,
            coverage_mode: CoverageMode::None,
            include_dev_bifs: false,
            debug_line: 0,
            debug_line_sites: Vec::new(),
            debug_item_lines: Vec::new(),
        }
    }

    fn finish(
        mut self,
        functions: Vec<FunctionDesc>,
        exports: HashMap<(u32, u8), u32>,
        lambdas: Vec<LambdaDesc>,
        on_load_entry_pc: Option<u32>,
        coverage: Option<Arc<ModuleCoverage>>,
        meta: BeamLoadedMeta,
    ) -> CodeModule {
        // Patch NIF stub entries (`crypto:hash_nif/2`, `zstd:*_nif`, `zlib:*_nif`, `re:*`, etc.)
        // to `BCallExtOnly` so intra-module local calls (`BCall`/`BCallOnly`) and local funs
        // (`fun compress_stream_nif/3`) dispatch directly to `CoreBifRegistry` in both Interp & JIT.
        // A fast path that declines some calls keeps the Erlang entry those calls run.
        let module_name = self.atoms.resolve(self.mod_atom);
        let mut nif_stub_entries = Vec::new();
        if module_name.as_deref() != Some("erlang") {
            let mod_atom = self.mod_atom;
            for fd in &functions {
                let fun_name = self.atoms.resolve(fd.fun_atom);
                let declines =
                    module_name
                        .as_deref()
                        .zip(fun_name.as_deref())
                        .is_some_and(|(m, f)| {
                            dreamvm_core_bif::CoreBifRegistry::declines_to_erlang(m, f, fd.arity)
                        });
                let kernel_bif = module_name
                    .as_deref()
                    .zip(fun_name.as_deref())
                    .is_some_and(|(m, f)| crate::is_kernel_bif_stub(m, f, fd.arity));
                if on_load_entry_pc != Some(fd.entry_pc)
                    && !declines
                    && (kernel_bif
                        || dreamvm_core_bif::CoreBifRegistry::resolve_atoms_for_entry_patch_checked(
                            self.atoms,
                            mod_atom,
                            fd.fun_atom,
                            fd.arity,
                            self.include_dev_bifs,
                        )
                        .is_some())
                {
                    let ext_idx = self.intern_ext_call(mod_atom, fd.fun_atom, fd.arity);
                    let ep = fd.entry_pc as usize;
                    let patch_pc = if self
                        .insns
                        .get(ep)
                        .is_some_and(|i| i.op_byte() == Opcode::BCoverageFunc as u8)
                    {
                        ep + 1
                    } else {
                        ep
                    };
                    if let Some(slot) = self.insns.get_mut(patch_pc) {
                        if !kernel_bif {
                            nif_stub_entries.push(crate::NifStubEntry {
                                pc: patch_pc as u32,
                                fun_atom: fd.fun_atom,
                                arity: fd.arity,
                                original: *slot,
                            });
                        }
                        *slot =
                            Insn::pack_ri32(Opcode::BCallExtOnly, 0, u16::from(fd.arity), ext_idx);
                    }
                }
            }
        }

        let mut jt = Vec::with_capacity_in(self.jump_tables.len(), OriginAlloc::new());
        jt.extend(self.jump_tables);

        let mut tb = Vec::with_capacity_in(self.tuple_builds.len(), OriginAlloc::new());
        tb.extend(self.tuple_builds);

        let mut ur = Vec::with_capacity_in(self.update_records.len(), OriginAlloc::new());
        ur.extend(self.update_records);

        let mut mf = Vec::with_capacity_in(self.make_funs.len(), OriginAlloc::new());
        mf.extend(self.make_funs);

        let mut mo = Vec::with_capacity_in(self.map_ops.len(), OriginAlloc::new());
        mo.extend(self.map_ops);

        let mut bgen = Vec::with_capacity_in(self.bs_generals.len(), OriginAlloc::new());
        bgen.extend(self.bs_generals);

        let mut bcr = Vec::with_capacity_in(self.bs_creates.len(), OriginAlloc::new());
        bcr.extend(self.bs_creates);

        let mut rdefs = Vec::with_capacity_in(self.record_defs.len(), OriginAlloc::new());
        rdefs.extend(self.record_defs);

        let mut nops = Vec::with_capacity_in(self.native_record_ops.len(), OriginAlloc::new());
        nops.extend(self.native_record_ops);

        let export_ics = alloc_code_vec_with(self.export_ic_count, |_| ExportIC::new());
        let bif_ics =
            alloc_code_vec_with(self.bif_ic_keys.len(), |i| BifIC::new(self.bif_ic_keys[i]));
        let ic_count = self.map_key_ic_atoms.len();
        let map_key_ics =
            alloc_code_vec_with(ic_count, |i| MapKeyIC::new(self.map_key_ic_atoms[i]));
        let slot_len = functions.len().max(1);
        let func_jit_slots = alloc_code_vec_with(slot_len, |_| FuncJitSlot::new());
        let func_fast_rx_ptrs =
            alloc_code_vec_with(slot_len, |_| core::sync::atomic::AtomicU64::new(0));
        let func_jit_keepalives = alloc_code_vec_with(slot_len, |_| std::sync::OnceLock::new());
        self.insn_type_hints
            .resize(self.insns.len(), InsnTypeHints::default());
        let x_regs_needed = functions
            .iter()
            .map(|fd| u32::from(fd.arity))
            .fold(self.x_regs_needed, u32::max);

        CodeModule {
            name_atom: self.mod_atom,
            flags: core::sync::atomic::AtomicU8::new(0),
            on_load_entry_pc,
            insns: crate::CodeSlice::from_boxed(alloc_code_slice(&self.insns)),
            literal_pool: LiteralSnapshot::from_words(&self.lit_words),
            literal_block: None,
            root_literals: alloc_code_slice(&self.root_literals),
            jump_tables: jt,
            recv_markers: RecvMarkerTable::new(&[]),
            export_ics,
            map_key_ics,
            bif_ics,
            functions: alloc_code_slice(&functions),
            exports,
            ext_calls: alloc_code_slice(&self.ext_calls),
            ext_call_inline_kinds: alloc_code_slice(&self.ext_call_inline_kinds),
            insn_type_hints: alloc_code_slice(&self.insn_type_hints),
            bif_sites: alloc_code_slice(&self.bif_sites),
            bif_inline_kinds: alloc_code_slice(&self.bif_inline_kinds),
            tagged_tuples: alloc_code_slice(&self.tagged_tuples),
            tuple_builds: tb,
            update_records: ur,
            lambdas: alloc_code_slice(&lambdas),
            make_funs: mf,
            map_ops: mo,
            bs_binaries: alloc_code_slice(&self.bs_binaries),
            bs_tails: alloc_code_slice(&self.bs_tails),
            bs_generals: bgen.into_boxed_slice(),
            bs_creates: bcr.into_boxed_slice(),
            record_defs: rdefs.into_boxed_slice(),
            native_record_ops: nops.into_boxed_slice(),
            nif_stub_entries: alloc_code_slice(&nif_stub_entries),
            md5: meta.md5,
            fun_entry_id: u32::MAX,
            raw_sha256: meta.raw_sha256,
            attributes_lit: meta.attributes_lit,
            compile_info_lit: meta.compile_info_lit,
            has_debug_table: meta.has_debug_table,
            line_breakpoints_instrumented: self.line_breakpoints,
            debug_line_sites: alloc_code_slice(&self.debug_line_sites),
            cow_line_debug: false,
            cow_line_sites: alloc_code_slice(&[]),
            debug_info_lit: meta.debug_info_lit,
            coverage,
            lit_table_roots: alloc_code_slice(&self.lit_table_roots),
            imports_table: alloc_code_slice(&meta.imports_table),
            exports_table: alloc_code_slice(&meta.exports_table),
            locals_table: alloc_code_slice(&meta.locals_table),
            disasm_functions: alloc_code_slice(&meta.disasm_functions),
            line_files: alloc_code_vec_with(meta.line_files.len(), |i| {
                alloc_code_slice(meta.line_files[i].as_bytes())
            }),
            line_spans: alloc_code_slice(&meta.line_spans),
            type_table: meta.type_table,
            func_jit_slots,
            func_fast_rx_ptrs,
            func_jit_keepalives,
            pending_func_tierup: core::sync::atomic::AtomicU32::new(u32::MAX),
            module_rx_entry_ptr: core::sync::atomic::AtomicU64::new(0),
            jit_keepalive: std::sync::OnceLock::new(),
            whole_module_claim: core::sync::atomic::AtomicU8::new(crate::WHOLE_MODULE_IDLE),
            jit_state: std::sync::Mutex::default(),
            instance_id: crate::next_code_module_instance_id(),
            ic_count,
            x_regs_needed,
        }
    }

    fn resolve_label(&self, lbl: u32) -> Result<u32, BeamLoadError> {
        if lbl == 0 {
            return Ok(NO_FAIL_PC);
        }
        self.label_to_pc
            .get(&lbl)
            .copied()
            .ok_or(BeamLoadError::LabelNotFound(lbl))
    }

    fn resolve_label_pc24(&self, lbl: u32) -> Result<u32, BeamLoadError> {
        if lbl == 0 {
            return Ok(NO_FAIL_PC24);
        }
        let pc = *self
            .label_to_pc
            .get(&lbl)
            .ok_or(BeamLoadError::LabelNotFound(lbl))?;
        if pc >= NO_FAIL_PC24 {
            return Err(BeamLoadError::PcOverflow);
        }
        Ok(pc)
    }

    fn intern_root_word(&mut self, word: RawWord) -> Result<Op16, BeamLoadError> {
        if let Some(val) = word.as_small()
            && (Op16::SMALL14_MIN..=Op16::SMALL14_MAX).contains(&val)
        {
            return Ok(Op16::small_imm14(val as i16));
        }
        // Only deduplicate immediates by raw bit-pattern so distinct `LitT` heap literals keep identity.
        if !word.is_direct_ptr()
            && let Some(&cached) = self.raw_root_cache.get(&word.0)
        {
            return Ok(cached);
        }
        let idx = u16::try_from(self.root_literals.len())
            .ok()
            .filter(|&i| i < 0x4000)
            .ok_or(BeamLoadError::LiteralPoolOverflow)?;
        self.root_literals.push(word);
        let op = Op16::literal_idx14(idx);
        if !word.is_direct_ptr() {
            self.raw_root_cache.insert(word.0, op);
        }
        Ok(op)
    }

    /// The compact operand for literal-table ordinal `ord`: the cached operand,
    /// else the ordinal's already-materialized `LitT` root, else a fresh
    /// materialization of the term when the ordinal has no root.
    fn intern_lit_chunk(&mut self, ord: u32, fallback: &Term) -> Result<Op16, BeamLoadError> {
        if let Some(&cached) = self.lit_chunk_cache.get(&ord) {
            return Ok(cached);
        }
        let word = match self.lit_table_roots.get(ord as usize).copied() {
            Some(w) => w,
            None => self.materialize_etf_term(fallback)?,
        };
        let idx = u16::try_from(self.root_literals.len())
            .ok()
            .filter(|&i| i < 0x4000)
            .ok_or(BeamLoadError::LiteralPoolOverflow)?;
        self.root_literals.push(word);
        let op = Op16::literal_idx14(idx);
        self.lit_chunk_cache.insert(ord, op);
        Ok(op)
    }

    fn intern_struct_key_tuple_root(&mut self, sorted_key_atoms: &[u32]) -> Option<u32> {
        if sorted_key_atoms.is_empty() || sorted_key_atoms.len() > 32 {
            return None;
        }
        let root_idx = u32::try_from(self.root_literals.len()).ok()?;
        if root_idx >= 0x4000 {
            return None;
        }
        let idx = self.lit_words.len();
        self.lit_words
            .push(RawWord::tuple_header(sorted_key_atoms.len()));
        for &aid in sorted_key_atoms {
            self.lit_words.push(RawWord::atom(aid));
        }
        let tup_w = RawWord::direct(TAG_TUPLE, SPACE_LITERAL, idx);
        self.root_literals.push(tup_w);
        Some(root_idx)
    }

    fn lower_dst_reg(
        &self,
        op_arg: Option<&Operand>,
        op_name: &'static str,
    ) -> Result<Reg16, BeamLoadError> {
        let Some(arg) = op_arg else {
            return Err(BeamLoadError::MalformedOperand {
                op: op_name,
                detail: "missing destination register",
            });
        };
        Self::unwrap_reg(arg, op_name)
    }

    fn unwrap_reg(arg: &Operand, op_name: &'static str) -> Result<Reg16, BeamLoadError> {
        match arg {
            Operand::XReg(idx) => {
                if (*idx as usize) >= MAX_X_REGS {
                    return Err(BeamLoadError::RegOutOfRange {
                        kind: "X",
                        index: *idx,
                    });
                }
                Ok(Reg16::x(*idx as u16))
            }
            Operand::YReg(idx) => {
                let y = y_reg_index(*idx)?;
                Ok(Reg16::y(y))
            }
            Operand::TypedReg { reg, .. } => Self::unwrap_reg(reg, op_name),
            _ => Err(BeamLoadError::MalformedOperand {
                op: op_name,
                detail: "expected X or Y register",
            }),
        }
    }

    fn lower_src_op(
        &mut self,
        op_arg: Option<&Operand>,
        op_name: &'static str,
    ) -> Result<Op16, BeamLoadError> {
        let Some(arg) = op_arg else {
            return Err(BeamLoadError::MalformedOperand {
                op: op_name,
                detail: "missing source operand",
            });
        };
        self.lower_operand_ref(arg, op_name)
    }

    fn lower_operand_ref(
        &mut self,
        arg: &Operand,
        op_name: &'static str,
    ) -> Result<Op16, BeamLoadError> {
        match arg {
            Operand::XReg(idx) => {
                if (*idx as usize) >= MAX_X_REGS {
                    return Err(BeamLoadError::RegOutOfRange {
                        kind: "X",
                        index: *idx,
                    });
                }
                Ok(Op16::x_reg(*idx as u16))
            }
            Operand::YReg(idx) => {
                let y = y_reg_index(*idx)?;
                Ok(Op16::y_reg(y))
            }
            Operand::TypedReg { reg, .. } => self.lower_operand_ref(reg, op_name),
            Operand::U(u) => {
                let raw = self.alloc_lit_u64(*u);
                self.intern_root_word(raw)
            }
            Operand::Integer(v) => {
                let raw = self.alloc_lit_i64(*v);
                self.intern_root_word(raw)
            }
            Operand::BigInteger(big) | Operand::UOverflow(big) => {
                let raw = self.alloc_lit_bigint(big.sign == Sign::Negative, &big.digits);
                self.intern_root_word(raw)
            }
            Operand::Char(cp) => self.intern_root_word(RawWord::small(*cp as i64)),
            Operand::Atom(None) => self.intern_root_word(RawWord::nil()),
            Operand::Atom(Some(atom)) => {
                let id = self.atoms.intern(atom.as_str());
                self.intern_root_word(RawWord::atom(id))
            }
            Operand::Float(f) => {
                let w = self.alloc_lit_float(*f);
                self.intern_root_word(w)
            }
            Operand::Literal { index, value } => {
                let ord = index.get();
                self.intern_lit_chunk(ord, value)
            }
            Operand::Lambda(lam) if lam.num_free == 0 => {
                let packed = (self.mod_atom as u64) | ((lam.old_index as u64) << 32);
                let idx = self.lit_words.len();
                self.lit_words.push(RawWord::closure_header(0, 0));
                self.lit_words.push(RawWord(packed));
                let w = RawWord::direct(TAG_BOXED, SPACE_LITERAL, idx);
                self.intern_root_word(w)
            }
            _ => Err(BeamLoadError::MalformedOperand {
                op: op_name,
                detail: "unsupported source operand variant",
            }),
        }
    }

    fn alloc_lit_u64(&mut self, val: u64) -> RawWord {
        if val <= SMALL_MAX as u64 {
            return RawWord::small(val as i64);
        }
        let idx = self.lit_words.len();
        self.lit_words.push(RawWord::big_int_header(false, 1));
        self.lit_words.push(RawWord(val));
        RawWord::direct(TAG_BOXED, SPACE_LITERAL, idx)
    }

    fn alloc_lit_i64(&mut self, val: i64) -> RawWord {
        if let Some(sm) = RawWord::try_from_i64(val) {
            return sm;
        }
        let idx = self.lit_words.len();
        self.lit_words.push(RawWord::big_int_header(val < 0, 1));
        self.lit_words.push(RawWord(val.unsigned_abs()));
        RawWord::direct(TAG_BOXED, SPACE_LITERAL, idx)
    }

    fn alloc_lit_bigint(&mut self, is_negative: bool, digits_le: &[u8]) -> RawWord {
        let mut active = digits_le.len();
        while active > 0 && digits_le[active - 1] == 0 {
            active -= 1;
        }
        if active == 0 {
            return RawWord::small(0);
        }
        let trimmed = &digits_le[..active];
        let (chunks, rem) = trimmed.as_chunks::<8>();
        let mut limbs: Vec<u64> = Vec::with_capacity(chunks.len() + usize::from(!rem.is_empty()));
        for c in chunks {
            limbs.push(u64::from_le_bytes(*c));
        }
        if !rem.is_empty() {
            let mut buf = [0u8; 8];
            buf[..rem.len()].copy_from_slice(rem);
            limbs.push(u64::from_le_bytes(buf));
        }
        // The byte trim left a nonzero final byte, and little-endian packing
        // keeps it in the highest limb (a padded final group included), so the
        // limbs are already normalized.
        if limbs.len() == 1 {
            let mag = limbs[0];
            if !is_negative && mag <= SMALL_MAX as u64 {
                return RawWord::small(mag as i64);
            }
            if is_negative && mag <= dreamvm_core_word::SMALL_MIN.unsigned_abs() {
                return RawWord::small((mag as i64).wrapping_neg());
            }
        }
        let idx = self.lit_words.len();
        self.lit_words
            .push(RawWord::big_int_header(is_negative, limbs.len()));
        for limb in limbs {
            self.lit_words.push(RawWord(limb));
        }
        RawWord::direct(TAG_BOXED, SPACE_LITERAL, idx)
    }

    fn alloc_lit_float(&mut self, val: f64) -> RawWord {
        let idx = self.lit_words.len();
        self.lit_words.push(RawWord::float_header());
        self.lit_words.push(RawWord(val.to_bits()));
        RawWord::direct(TAG_BOXED, SPACE_LITERAL, idx)
    }

    fn alloc_lit_heap_bin(&mut self, bytes: &[u8]) -> RawWord {
        let idx = self.lit_words.len();
        let data_words = bytes.len().div_ceil(8);
        self.lit_words.push(RawWord::heap_bin_header(bytes.len()));
        let start = self.lit_words.len();
        self.lit_words.resize(start + data_words, RawWord(0));
        pack_bytes_le_into_slice(&mut self.lit_words[start..], bytes);
        RawWord::direct(TAG_BOXED, SPACE_LITERAL, idx)
    }

    /// Materializes an arbitrary ETF `LitT` term tree directly into `SPACE_LITERAL`.
    fn materialize_etf_term(&mut self, term: &Term) -> Result<RawWord, BeamLoadError> {
        match term {
            Term::SmallInteger(u) => Ok(RawWord::small(*u as i64)),
            Term::Integer(i) => Ok(self.alloc_lit_i64(*i as i64)),
            Term::BigInt(b) => Ok(self.alloc_lit_bigint(b.sign == Sign::Negative, &b.digits)),
            Term::Float(ef) => Ok(self.alloc_lit_float(ef.value())),
            // Literal-chunk atoms need not appear in the atom chunk.
            Term::Atom(a) => self
                .atoms
                .try_intern(a.as_str())
                .map(RawWord::atom)
                .map_err(BeamLoadError::AtomTableFull),
            Term::Nil => Ok(RawWord::nil()),
            Term::Tuple(elems) => {
                let mut child_words = Vec::with_capacity(elems.len());
                for e in elems {
                    child_words.push(self.materialize_etf_term(e)?);
                }
                Ok(self.push_lit_tuple(&child_words))
            }
            Term::List { elements, tail } => {
                let mut cur = self.materialize_etf_term(tail)?;
                for elem in elements.iter().rev() {
                    let h = self.materialize_etf_term(elem)?;
                    let idx = self.lit_words.len();
                    self.lit_words.push(h);
                    self.lit_words.push(cur);
                    cur = RawWord::direct(TAG_CONS, SPACE_LITERAL, idx);
                }
                Ok(cur)
            }
            Term::Binary(bytes) => Ok(self.alloc_lit_heap_bin(bytes)),
            Term::BitBinary(bb) => {
                let bytes = bb.bytes();
                let rem_bits = bb.bits_in_last_byte();
                let orig = self.alloc_lit_heap_bin(bytes);
                if bytes.is_empty() || rem_bits == 8 {
                    Ok(orig)
                } else {
                    let idx = self.lit_words.len();
                    self.lit_words.push(RawWord::sub_bin_header(rem_bits, 0));
                    self.lit_words.push(orig);
                    self.lit_words.push(RawWord(0));
                    self.lit_words.push(RawWord((bytes.len() - 1) as u64));
                    Ok(RawWord::direct(TAG_BOXED, SPACE_LITERAL, idx))
                }
            }
            Term::Map(pairs) => {
                let mut kv: Vec<(RawWord, RawWord)> = Vec::with_capacity(pairs.len());
                for (k, v) in pairs {
                    let kw = self.materialize_etf_term(k)?;
                    let vw = self.materialize_etf_term(v)?;
                    kv.push((kw, vw));
                }
                // Both representations take their pairs in map-key order; OTP rejects a
                // literal map with a repeated key.
                if !self.sort_lit_map_pairs(&mut kv) {
                    return Err(BeamLoadError::MalformedOperand {
                        op: "LitT",
                        detail: "literal map repeats a key",
                    });
                }
                if kv.len() <= FLATMAP_LITERAL_LIMIT {
                    let keys: Vec<RawWord> = kv.iter().map(|(k, _)| *k).collect();
                    let vals: Vec<RawWord> = kv.iter().map(|(_, v)| *v).collect();
                    let flags = compute_flatmap_flags(&keys);
                    let kt_word = self.push_lit_tuple(&keys);

                    let fm_idx = self.lit_words.len();
                    self.lit_words
                        .push(RawWord::flatmap_header(vals.len(), flags));
                    self.lit_words.push(kt_word);
                    self.lit_words.extend_from_slice(&vals);
                    Ok(RawWord::direct(TAG_BOXED, SPACE_LITERAL, fm_idx))
                } else {
                    Ok(self.materialize_large_hamt_literal(&kv))
                }
            }
            Term::Export(exp) => {
                let m = self
                    .atoms
                    .try_intern(exp.module.as_str())
                    .map_err(BeamLoadError::AtomTableFull)?;
                let f = self
                    .atoms
                    .try_intern(exp.function.as_str())
                    .map_err(BeamLoadError::AtomTableFull)?;
                let packed = ((m as u64) << 32) | (f as u64);
                let idx = self.lit_words.len();
                self.lit_words
                    .push(RawWord::closure_header(1, CLOSURE_FLAG_EXT_FUN));
                self.lit_words.push(RawWord(packed));
                self.lit_words.push(RawWord::small(exp.arity as i64));
                Ok(RawWord::direct(TAG_BOXED, SPACE_LITERAL, idx))
            }
            _ => Err(BeamLoadError::MalformedOperand {
                op: "LitT",
                detail: "unsupported literal ETF variant",
            }),
        }
    }

    /// `code:get_debug_info/1`'s literal list. Preserves OTP's `[frame_size, vars, calls]`
    /// field order; `compute_flatmap_flags` clears `FLATMAP_FLAG_SORTED_CANON` whenever
    /// atom IDs are not sorted, and `compare.rs` checks `FLATMAP_FLAG_SORTED_CANON`.
    fn materialize_debug_info(
        &mut self,
        entries: &[crate::debug_info::DebugInfoEntry],
    ) -> Result<RawWord, BeamLoadError> {
        let keys = [
            RawWord::atom(self.atoms.intern("frame_size")),
            RawWord::atom(self.atoms.intern("vars")),
            RawWord::atom(self.atoms.intern("calls")),
        ];
        let flags = compute_flatmap_flags(&keys);
        let mut list = RawWord::nil();
        for entry in entries.iter().rev() {
            let vals = [
                self.materialize_etf_term(&entry.frame_size)?,
                self.materialize_etf_term(&entry.vars)?,
                self.materialize_etf_term(&entry.calls)?,
            ];
            let line = self.materialize_etf_term(&entry.line)?;
            let kt_word = self.push_lit_tuple(&keys);
            let map_idx = self.lit_words.len();
            self.lit_words
                .push(RawWord::flatmap_header(vals.len(), flags));
            self.lit_words.push(kt_word);
            self.lit_words.extend_from_slice(&vals);
            let map = RawWord::direct(TAG_BOXED, SPACE_LITERAL, map_idx);
            let pair = self.push_lit_tuple(&[line, map]);
            let cons_idx = self.lit_words.len();
            self.lit_words.push(pair);
            self.lit_words.push(list);
            list = RawWord::direct(TAG_CONS, SPACE_LITERAL, cons_idx);
        }
        Ok(list)
    }

    /// Appends an ordinary tuple to the literal area; `{}` is the immediate empty tuple.
    fn push_lit_tuple(&mut self, elems: &[RawWord]) -> RawWord {
        if elems.is_empty() {
            return RawWord::EMPTY_TUPLE;
        }
        let idx = self.lit_words.len();
        self.lit_words.push(RawWord::tuple_header(elems.len()));
        self.lit_words.extend_from_slice(elems);
        RawWord::direct(TAG_TUPLE, SPACE_LITERAL, idx)
    }

    /// Sorts literal map pairs into map-key order. Returns `false` for duplicate keys.
    fn sort_lit_map_pairs(&self, kv: &mut [(RawWord, RawWord)]) -> bool {
        if kv.len() < 2 {
            return true;
        }
        if kv.iter().all(|(k, _)| k.is_atom()) {
            kv.sort_unstable_by_key(|(k, _)| k.0);
            return kv.windows(2).all(|w| w[0].0 != w[1].0);
        }
        let owner = RegionOwner::with_literals(8, 8, LiteralSnapshot::from_words(&self.lit_words));
        let atoms = self.atoms;
        // A freshly built scratch owner has zero young and old tops, so its
        // read view always opens; a `false` here could only mean a heap
        // invariant broke, never "the keys were unique".
        owner
            .with_turn_read(RawWord::nil(), |read, _| {
                kv.sort_by(|(ka, _), (kb, _)| map_key_cmp(read, Some(atoms), *ka, *kb));
                kv.windows(2).all(|w| {
                    map_key_cmp(read, Some(atoms), w[0].0, w[1].0) != core::cmp::Ordering::Equal
                })
            })
            .expect("freshly built scratch owner always opens its zero-top read view")
    }

    fn materialize_large_hamt_literal(&mut self, kv: &[(RawWord, RawWord)]) -> RawWord {
        let mut owner = RegionOwner::with_literals(
            (kv.len() * 8).max(256),
            64,
            LiteralSnapshot::from_words(&self.lit_words),
        );
        let (mut root, ov) = owner
            .with_heap_mut(|heap| alloc_hamt_from_pairs(heap, Some(self.atoms), kv))
            .expect("valid scratch HAMT owner");
        if ov.is_some() {
            owner.collect_minor(core::slice::from_mut(&mut root), ov.as_ref());
        }
        let mut memo = HashMap::new();
        self.copy_owner_word_into_literal(&owner, root, &mut memo)
    }

    fn copy_owner_word_into_literal(
        &mut self,
        owner: &RegionOwner,
        word: RawWord,
        memo: &mut HashMap<u64, RawWord>,
    ) -> RawWord {
        if !word.is_direct_ptr() || word.ptr_space() == SPACE_LITERAL {
            return word;
        }
        if let Some(&cached) = memo.get(&word.0) {
            return cached;
        }
        let slice = match word.ptr_space() {
            SPACE_YOUNG => &owner.young[..owner.young_top],
            SPACE_OLD => &owner.old[..owner.old_top],
            _ => return word,
        };
        let src_idx = word.ptr_index();
        let tag = word.tag();
        if tag == TAG_CONS {
            let h = self.copy_owner_word_into_literal(owner, slice[src_idx], memo);
            let t = self.copy_owner_word_into_literal(owner, slice[src_idx + 1], memo);
            let dst_idx = self.lit_words.len();
            self.lit_words.push(h);
            self.lit_words.push(t);
            let out = RawWord::direct(TAG_CONS, SPACE_LITERAL, dst_idx);
            memo.insert(word.0, out);
            return out;
        }
        let hdr = slice[src_idx];
        // A trie node: a head's size word is a small integer, which copies as itself.
        let children_len = RawWord::hamt_node_words(hdr.0) - 1;
        let mut copied = Vec::with_capacity(1 + children_len);
        copied.push(hdr);
        for i in 0..children_len {
            copied.push(self.copy_owner_word_into_literal(owner, slice[src_idx + 1 + i], memo));
        }
        let dst_idx = self.lit_words.len();
        self.lit_words.extend_from_slice(&copied);
        let out = RawWord::direct(tag, SPACE_LITERAL, dst_idx);
        memo.insert(word.0, out);
        out
    }

    fn intern_ext_call(&mut self, mod_atom: u32, fun_atom: u32, arity: u8) -> u32 {
        if let Some(&idx) = self.ext_call_dedup.get(&(mod_atom, fun_atom, arity)) {
            return idx;
        }
        let export_ic_idx = self.export_ic_count as u32;
        self.export_ic_count += 1;

        let bif_ic_idx = self.bif_ic_keys.len() as u32;
        let mfa_packed = ((mod_atom as u64) << 32) | ((fun_atom as u64) << 8) | (arity as u64);
        self.bif_ic_keys.push(mfa_packed);

        let inline_kind = self
            .atoms
            .with_pair_str(mod_atom, fun_atom, |m, f| match (m, f, arity) {
                ("erlang", "++", 2) => ExtCallInlineKind::ErlangListAppend2,
                ("lists", "reverse", 2) => ExtCallInlineKind::ListsReverse2,
                _ => ExtCallInlineKind::None,
            })
            .unwrap_or(ExtCallInlineKind::None);

        let idx = self.ext_calls.len() as u32;
        self.ext_calls.push(ExtCallDesc {
            mod_atom,
            fun_atom,
            arity,
            export_ic_idx,
            bif_ic_idx,
        });
        self.ext_call_inline_kinds.push(inline_kind);
        self.ext_call_dedup.insert((mod_atom, fun_atom, arity), idx);
        idx
    }

    fn record_insn_type_hints(&mut self, before_pc: usize, insn: &DisasmInsn) {
        self.insn_type_hints
            .resize(self.insns.len(), InsnTypeHints::default());
        let emitted = self.insns.len().saturating_sub(before_pc);
        if emitted == 0 {
            return;
        }
        let args = &insn.args;
        let op = insn.op.name;
        if op == "bs_match" {
            let ctx_hint = operand_type_hint(args.get(1));
            if ctx_hint != RegTypeHint::UNKNOWN {
                for slot in &mut self.insn_type_hints[before_pc..] {
                    slot.a = ctx_hint;
                }
            }
            return;
        }
        if emitted != 1 {
            return;
        }
        let (a_arg, b_arg): (Option<&Operand>, Option<&Operand>) = match op {
            "move" | "select_val" | "select_tuple_arity" | "get_list" | "get_hd" | "get_tl"
            | "get_tuple_element" | "fconv" => (args.first(), None),
            "fmove" if try_extract_freg(args.first()).is_none() => (args.first(), None),
            "is_integer" | "is_float" | "is_number" | "is_atom" | "is_pid" | "is_reference"
            | "is_port" | "is_nil" | "is_binary" | "is_bitstr" | "is_list" | "is_nonempty_list"
            | "is_tuple" | "is_map" | "is_boolean" | "is_function" | "test_arity"
            | "is_tagged_tuple" | "get_map_elements" | "has_map_fields" | "put_map_assoc"
            | "put_map_exact" | "bs_start_match3" => (args.get(1), None),
            "bs_start_match4" | "bif1" => (args.get(2), None),
            "gc_bif1" => (args.get(3), None),
            "put_list" => (args.first(), args.get(1)),
            "is_lt" | "is_ge" | "is_eq_exact" | "is_ne_exact" | "is_eq" | "is_ne"
            | "bs_skip_bits2" => (args.get(1), args.get(2)),
            "bif2" => (args.get(2), args.get(3)),
            "gc_bif2" => (args.get(3), args.get(4)),
            "bs_get_integer2" | "bs_get_binary2" => (args.get(1), args.get(3)),
            _ => (None, None),
        };
        let ha = operand_type_hint(a_arg);
        let hb = operand_type_hint(b_arg);
        if ha != RegTypeHint::UNKNOWN || hb != RegTypeHint::UNKNOWN {
            self.insn_type_hints[before_pc] = InsnTypeHints { a: ha, b: hb };
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn alloc_bif_site(
        &mut self,
        mod_atom: u32,
        fun_atom: u32,
        arity: u8,
        live: u8,
        dst: Reg16,
        fail_pc: u32,
        args: [Op16; 3],
    ) -> u32 {
        let bif_ic_idx = self.bif_ic_keys.len() as u32;
        let mfa_packed = ((mod_atom as u64) << 32) | ((fun_atom as u64) << 8) | (arity as u64);
        self.bif_ic_keys.push(mfa_packed);
        let inline_kind = if self
            .atoms
            .with_str(mod_atom, |m| m == "erlang")
            .unwrap_or(false)
        {
            self.atoms
                .with_str(fun_atom, |f| match (f, arity) {
                    ("self", 0) => InlineBifKind::Self0,
                    ("node", 0) => InlineBifKind::Node0,
                    ("hd", 1) => InlineBifKind::Hd1,
                    ("tl", 1) => InlineBifKind::Tl1,
                    ("tuple_size", 1) => InlineBifKind::TupleSize1,
                    ("map_size", 1) => InlineBifKind::MapSize1,
                    ("byte_size", 1) => InlineBifKind::ByteSize1,
                    ("bit_size", 1) => InlineBifKind::BitSize1,
                    ("element", 2) => InlineBifKind::Element2,
                    _ => InlineBifKind::None,
                })
                .unwrap_or(InlineBifKind::None)
        } else {
            InlineBifKind::None
        };
        let site_idx = self.bif_sites.len() as u32;
        self.bif_sites.push(BifSiteDesc {
            mod_atom,
            fun_atom,
            arity,
            live,
            dst,
            fail_pc,
            args,
            bif_ic_idx,
        });
        self.bif_inline_kinds.push(inline_kind);
        site_idx
    }

    /// Raises `x_regs_needed` to cover every X register `args` names, plus the
    /// argument registers an arity-carrying call reads (`apply` also reads the module
    /// and function after its arguments, `call_fun` the fun).
    fn note_x_regs(&mut self, op: &str, args: &[Operand]) {
        fn scan(arg: &Operand, need: &mut u32) {
            match arg {
                Operand::XReg(idx) => *need = (*need).max(idx.saturating_add(1)),
                Operand::TypedReg { reg, .. } => scan(reg, need),
                Operand::List(items) => items.iter().for_each(|item| scan(item, need)),
                _ => {}
            }
        }
        let mut need = self.x_regs_needed;
        args.iter().for_each(|arg| scan(arg, &mut need));
        if matches!(
            op,
            "try" | "try_case" | "catch" | "catch_end" | "build_stacktrace" | "raw_raise"
        ) {
            need = need.max(4);
        }
        let (arity_pos, extra) = match op {
            "call" | "call_only" | "call_last" | "call_ext" | "call_ext_only" | "call_ext_last" => {
                (0, 0)
            }
            "apply" | "apply_last" => (0, 2),
            "call_fun" => (0, 1),
            "call_fun2" => (1, 0),
            _ => (usize::MAX, 0),
        };
        if let Some(&Operand::U(arity)) = args.get(arity_pos) {
            let implied = u32::try_from(arity.saturating_add(extra)).unwrap_or(u32::MAX);
            need = need.max(implied);
        }
        self.x_regs_needed = need.min(MAX_X_REGS as u32);
    }

    fn lower_one(
        &mut self,
        insn: &DisasmInsn,
        func_idx: u32,
        line_slot: Option<u32>,
    ) -> Result<(), BeamLoadError> {
        let op = insn.op.name;
        let args = &insn.args;
        self.note_x_regs(op, args);

        match op {
            "debug_line" if self.line_breakpoints && is_debug_line_marker(insn) => {
                let live = extract_u32(args.get(3), op, "live")?;
                let live16 = u16::try_from(live).map_err(|_| BeamLoadError::MalformedOperand {
                    op: "debug_line",
                    detail: "live register count out of range",
                })?;
                self.x_regs_needed = self.x_regs_needed.max(live.max(4)).min(MAX_X_REGS as u32);
                if let Some(Operand::U(index)) = args.get(2)
                    && let Some(item) = usize::try_from(*index).ok().and_then(|i| i.checked_sub(1))
                {
                    self.debug_item_lines.push((item, self.debug_line));
                }
                let pc = self.insns.len() as u32;
                self.debug_line_sites.push(DebugLineSite {
                    pc,
                    line: self.debug_line,
                });
                let (m, f) = (
                    self.atoms.intern("erts_internal"),
                    self.atoms.intern("breakpoint"),
                );
                let ext_idx = self.intern_ext_call(m, f, 4);
                self.insns
                    .push(Insn::pack_ri32(Opcode::BDebugLine, 0, live16, 0));
                self.insns
                    .push(Insn::pack_ri32(Opcode::BCallExt, 4, 0, ext_idx));
                self.insns
                    .push(Insn::pack_ri32(Opcode::BDebugLineRestore, 0, live16, 0));
            }

            "executable_line" => {
                if let Some(slot) = line_slot {
                    self.insns.push(Insn::pack_ri32(
                        Opcode::BExecutableLine,
                        u8::from(self.coverage_mode.is_line_counters()),
                        0,
                        slot,
                    ));
                }
            }

            "label" | "line" | "debug_line" | "int_code_end" => {}

            "func_info" => {
                let arity = extract_arity(args.get(2), op)?;
                self.insns
                    .push(Insn::pack_ri32(Opcode::BFuncInfo, arity, 0, func_idx));
            }

            "allocate" | "allocate_zero" => {
                let need = u16_field(
                    extract_u32(args.first(), op, "stack_need")?,
                    op,
                    "stack need",
                )?;
                let live = u16_field(extract_u32(args.get(1), op, "live")?, op, "live")?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BAllocate, 0, need, 0, live));
            }

            "allocate_heap" | "allocate_heap_zero" => {
                let need = u16_field(
                    extract_u32(args.first(), op, "stack_need")?,
                    op,
                    "stack need",
                )?;
                let heap_need = extract_alloc_words(args.get(1), op)?;
                let live = u16_field(extract_u32(args.get(2), op, "live")?, op, "live")?;
                match u16::try_from(heap_need) {
                    Ok(heap_need) => {
                        self.insns
                            .push(Insn::pack_rrr(Opcode::BAllocate, 0, need, heap_need, live))
                    }
                    // The frame, then a heap test for a need too large to share its word
                    // (`insn_word_count` counts both).
                    Err(_) => {
                        self.insns
                            .push(Insn::pack_rrr(Opcode::BAllocate, 0, need, 0, live));
                        self.insns
                            .push(Insn::pack_ri32(Opcode::BTestHeap, 0, live, heap_need));
                    }
                }
            }

            "deallocate" => {
                let n = u16_field(extract_u32(args.first(), op, "n")?, op, "stack words")?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BDeallocate, 0, n, 0, 0));
            }

            "trim" => {
                let words = u16_field(extract_u32(args.first(), op, "words")?, op, "stack words")?;
                let rem = u16_field(
                    extract_u32(args.get(1), op, "remaining")?,
                    op,
                    "stack words",
                )?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BTrim, 0, words, rem, 0));
            }

            "test_heap" => {
                let heap_need = extract_alloc_words(args.first(), op)?;
                let live = u16_field(extract_u32(args.get(1), op, "live")?, op, "live")?;
                self.insns
                    .push(Insn::pack_ri32(Opcode::BTestHeap, 0, live, heap_need));
            }

            "init_yregs" => {
                let Some(Operand::List(items)) = args.first() else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected YReg list",
                    });
                };
                for item in items {
                    let reg = Self::unwrap_reg(item, op)?;
                    self.insns.push(Insn::pack_rrr(
                        Opcode::BInitYreg,
                        0,
                        reg.index() as u16,
                        0,
                        0,
                    ));
                }
            }

            "move" => {
                let src = self.lower_src_op(args.first(), op)?;
                let dst = self.lower_dst_reg(args.get(1), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BMove, 0, dst.0, src.0, 0));
            }

            "swap" => {
                let a = self.lower_dst_reg(args.first(), op)?;
                let b = self.lower_dst_reg(args.get(1), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BSwap, 0, a.0, b.0, 0));
            }

            "return" => {
                self.insns.push(Insn::pack_rrr(Opcode::BReturn, 0, 0, 0, 0));
            }

            "jump" => {
                let lbl = extract_label(args.first(), op)?;
                let target_pc = self.resolve_label(lbl)?;
                self.insns.push(Insn::jump(target_pc));
            }

            "call" => {
                let arity = extract_arity(args.first(), op)?;
                let lbl = extract_label(args.get(1), op)?;
                let target_pc = self.resolve_label(lbl)?;
                self.insns
                    .push(Insn::pack_ri32(Opcode::BCall, arity, 0, target_pc));
            }

            "call_only" => {
                let arity = extract_arity(args.first(), op)?;
                let lbl = extract_label(args.get(1), op)?;
                let target_pc = self.resolve_label(lbl)?;
                self.insns
                    .push(Insn::pack_ri32(Opcode::BCallOnly, arity, 0, target_pc));
            }

            "call_last" => {
                let arity = extract_arity(args.first(), op)?;
                let lbl = extract_label(args.get(1), op)?;
                let dealloc = tail_dealloc(args.get(2), op)?;
                let target_pc = self.resolve_label(lbl)?;
                if dealloc > 0 {
                    self.insns
                        .push(Insn::pack_rrr(Opcode::BDeallocate, 0, dealloc, 0, 0));
                }
                self.insns
                    .push(Insn::pack_ri32(Opcode::BCallOnly, arity, 0, target_pc));
            }

            // `erlang:hibernate/0` waits in its caller and then returns `ok` to it, so a
            // tail call of it waits before the caller's frame goes, as OTP's loader
            // rewrites it (`call_ext_only` and `call_ext_last` of `erlang:hibernate/0` in
            // `erts/emulator/beam/emu/ops.tab`). Waiting after the return would report the
            // wrong current function, and with no caller left would end the process.
            "call_ext_only" | "call_ext_last" if calls_hibernate_0(args.get(1)) => {
                let arity = extract_arity(args.first(), op)?;
                let (m, f, a) = self.extract_ext_func(args.get(1), op)?;
                let ext_idx = self.intern_ext_call(m, f, a);
                self.insns
                    .push(Insn::pack_ri32(Opcode::BCallExt, arity, 0, ext_idx));
                if op == "call_ext_last" {
                    let dealloc = tail_dealloc(args.get(2), op)?;
                    if dealloc > 0 {
                        self.insns
                            .push(Insn::pack_rrr(Opcode::BDeallocate, 0, dealloc, 0, 0));
                    }
                }
                self.insns.push(Insn::pack_rrr(Opcode::BReturn, 0, 0, 0, 0));
            }

            "call_ext" | "call_ext_only" => {
                let arity = extract_arity(args.first(), op)?;
                let (m, f, a) = self.extract_ext_func(args.get(1), op)?;
                let ext_idx = self.intern_ext_call(m, f, a);
                let code = if op == "call_ext" {
                    Opcode::BCallExt
                } else {
                    Opcode::BCallExtOnly
                };
                self.insns.push(Insn::pack_ri32(code, arity, 0, ext_idx));
            }

            "call_ext_last" => {
                let arity = extract_arity(args.first(), op)?;
                let (m, f, a) = self.extract_ext_func(args.get(1), op)?;
                let dealloc = tail_dealloc(args.get(2), op)?;
                let ext_idx = self.intern_ext_call(m, f, a);
                if dealloc > 0 {
                    self.insns
                        .push(Insn::pack_rrr(Opcode::BDeallocate, 0, dealloc, 0, 0));
                }
                self.insns
                    .push(Insn::pack_ri32(Opcode::BCallExtOnly, arity, 0, ext_idx));
            }

            // --- Unary Type Tests (`BIsType`) ---
            "is_integer" | "is_float" | "is_number" | "is_atom" | "is_pid" | "is_reference"
            | "is_port" | "is_nil" | "is_binary" | "is_bitstr" | "is_list" | "is_nonempty_list"
            | "is_tuple" | "is_map" | "is_boolean" | "is_function" => {
                let kind = match op {
                    "is_integer" => TypeTestKind::Integer,
                    "is_float" => TypeTestKind::Float,
                    "is_number" => TypeTestKind::Number,
                    "is_atom" => TypeTestKind::Atom,
                    "is_pid" => TypeTestKind::Pid,
                    "is_reference" => TypeTestKind::Reference,
                    "is_port" => TypeTestKind::Port,
                    "is_nil" => TypeTestKind::Nil,
                    "is_binary" => TypeTestKind::Binary,
                    "is_bitstr" => TypeTestKind::Bitstr,
                    "is_list" => TypeTestKind::List,
                    "is_nonempty_list" => TypeTestKind::NonemptyList,
                    "is_tuple" => TypeTestKind::Tuple,
                    "is_map" => TypeTestKind::Map,
                    "is_boolean" => TypeTestKind::Boolean,
                    "is_function" => TypeTestKind::Function,
                    _ => unreachable!(),
                };
                let lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(lbl)?;
                let src = self.lower_src_op(args.get(1), op)?;
                self.insns
                    .push(Insn::pack_ri32(Opcode::BIsType, kind as u8, src.0, fail_pc));
            }

            "is_function2" => {
                let lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label_pc24(lbl)?;
                let src = self.lower_src_op(args.get(1), op)?;
                let arity_op = self.lower_src_op(args.get(2), op)?;
                self.insns.push(Insn::pack_ab_pc24(
                    Opcode::BIsFunction2,
                    src.0,
                    arity_op.0,
                    fail_pc,
                ));
            }

            // --- Binary Relational & Equality Guards (1-word `pack_ab_pc24`) ---
            "is_lt" | "is_ge" | "is_eq_exact" | "is_ne_exact" | "is_eq" | "is_ne" => {
                let code = match op {
                    "is_lt" => Opcode::BIsLt,
                    "is_ge" => Opcode::BIsGe,
                    "is_eq_exact" => Opcode::BIsEqExact,
                    "is_ne_exact" => Opcode::BIsNeExact,
                    "is_eq" => Opcode::BIsEq,
                    "is_ne" => Opcode::BIsNe,
                    _ => unreachable!(),
                };
                let lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label_pc24(lbl)?;
                let lhs = self.lower_src_op(args.get(1), op)?;
                let rhs = self.lower_src_op(args.get(2), op)?;
                self.insns
                    .push(Insn::pack_ab_pc24(code, lhs.0, rhs.0, fail_pc));
            }

            "test_arity" => {
                let lbl = extract_label(args.first(), op)?;
                let src = self.lower_src_op(args.get(1), op)?;
                let arity = extract_u32(args.get(2), op, "arity")?;
                if let Ok(arity) = u16::try_from(arity) {
                    let fail_pc = self.resolve_label_pc24(lbl)?;
                    self.insns.push(Insn::pack_ab_pc24(
                        Opcode::BTestArity,
                        src.0,
                        arity,
                        fail_pc,
                    ));
                } else {
                    // The tuple dispatch table holds a full-width arity.
                    let pass_pc = self.insns.len() as u32 + 1;
                    let table = self.jump_tables.len() as u32;
                    self.jump_tables.push(JumpTableDesc::tuple_arity(
                        vec![(arity, pass_pc)],
                        self.resolve_label(lbl)?,
                    ));
                    self.insns
                        .push(Insn::pack_ri32(Opcode::BSelectTupleArity, 0, src.0, table));
                }
            }

            "is_tagged_tuple" => {
                let lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(lbl)?;
                let src = self.lower_src_op(args.get(1), op)?;
                let arity = extract_u32(args.get(2), op, "arity")?;
                let tag_atom = self.extract_atom_id(args.get(3), op)?;
                let desc_idx = self.tagged_tuples.len() as u32;
                self.tagged_tuples.push(TaggedTupleDesc {
                    fail_pc,
                    arity,
                    tag_atom,
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BIsTaggedTuple, 0, src.0, desc_idx));
            }

            "select_val" => {
                let src = self.lower_src_op(args.first(), op)?;
                let fail_lbl = extract_label(args.get(1), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let jt = self.lower_select_val_table(args.get(2), fail_pc)?;
                let jt_idx = self.jump_tables.len() as u32;
                self.jump_tables.push(jt);
                self.insns
                    .push(Insn::pack_ri32(Opcode::BSelectVal, 0, src.0, jt_idx));
            }

            "select_tuple_arity" => {
                let src = self.lower_src_op(args.first(), op)?;
                let fail_lbl = extract_label(args.get(1), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let Some(Operand::List(items)) = args.get(2) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected arity-label list",
                    });
                };
                let mut pairs = Vec::with_capacity(items.len() / 2);
                for [arity_op, lbl_op] in operand_pairs(items, op)? {
                    let arity = extract_u32(Some(arity_op), op, "arity")?;
                    let lbl = extract_label(Some(lbl_op), op)?;
                    pairs.push((arity, self.resolve_label(lbl)?));
                }
                keep_first_key(&mut pairs);
                let jt_idx = self.jump_tables.len() as u32;
                self.jump_tables
                    .push(JumpTableDesc::tuple_arity(pairs, fail_pc));
                self.insns
                    .push(Insn::pack_ri32(Opcode::BSelectTupleArity, 0, src.0, jt_idx));
            }

            // --- Lists & Tuples ---
            "put_list" => {
                let head = self.lower_src_op(args.first(), op)?;
                let tail = self.lower_src_op(args.get(1), op)?;
                let dst = self.lower_dst_reg(args.get(2), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BPutList, 0, dst.0, head.0, tail.0));
            }

            "get_list" => {
                let src = self.lower_src_op(args.first(), op)?;
                let hd = self.lower_dst_reg(args.get(1), op)?;
                let tl = self.lower_dst_reg(args.get(2), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BGetList, 0, src.0, hd.0, tl.0));
            }

            "get_hd" => {
                let src = self.lower_src_op(args.first(), op)?;
                let dst = self.lower_dst_reg(args.get(1), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BGetHd, 0, dst.0, src.0, 0));
            }

            "get_tl" => {
                let src = self.lower_src_op(args.first(), op)?;
                let dst = self.lower_dst_reg(args.get(1), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BGetTl, 0, dst.0, src.0, 0));
            }

            "put_tuple2" => {
                let dst = self.lower_dst_reg(args.first(), op)?;
                let Some(Operand::List(items)) = args.get(1) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected element list",
                    });
                };
                if items.len() == 2 {
                    let e0 = self.lower_operand_ref(&items[0], op)?;
                    let e1 = self.lower_operand_ref(&items[1], op)?;
                    self.insns
                        .push(Insn::pack_rrr(Opcode::BPutTuple2, 0, dst.0, e0.0, e1.0));
                } else {
                    let mut elems = Vec::with_capacity(items.len());
                    for item in items {
                        elems.push(self.lower_operand_ref(item, op)?);
                    }
                    let desc_idx = self.tuple_builds.len() as u32;
                    self.tuple_builds.push(TupleBuildDesc {
                        elems: alloc_code_slice(&elems),
                    });
                    self.insns
                        .push(Insn::pack_ri32(Opcode::BPutTuple, 0, dst.0, desc_idx));
                }
            }

            "get_tuple_element" => {
                let src = self.lower_src_op(args.first(), op)?;
                let idx0 = extract_u32(args.get(1), op, "index")?;
                // OTP's MAX_ARITYVAL is the largest one-based tuple index.
                if idx0 >= (1 << 24) - 1 {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "tuple element index exceeds OTP's arity limit",
                    });
                }
                let dst = self.lower_dst_reg(args.get(2), op)?;
                self.insns.push(Insn::pack_rrr(
                    Opcode::BGetTupleElem,
                    (idx0 >> 16) as u8,
                    dst.0,
                    src.0,
                    idx0 as u16,
                ));
            }

            "update_record" => {
                // args: [hint_atom, size_u, src, dst, {list, [offset_1based, val, ...]}].
                // `Size` is `u` per OTP's `genop.tab`. The descriptor keeps it as the
                // source tuple's exact arity, and the loader validates the command
                // grammar: every update offset must name a field of a `Size`-tuple.
                let size = extract_u32(args.get(1), op, "size")?;
                let src = self.lower_src_op(args.get(2), op)?;
                let dst = self.lower_dst_reg(args.get(3), op)?;
                let Some(Operand::List(items)) = args.get(4) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected update list",
                    });
                };
                let mut updates = Vec::with_capacity(items.len() / 2);
                for [off_op, val_item] in operand_pairs(items, op)? {
                    let offset_1based = extract_u32(Some(off_op), op, "offset")?;
                    if offset_1based == 0 || offset_1based > size {
                        return Err(BeamLoadError::MalformedOperand {
                            op,
                            detail: "update offset outside the record size",
                        });
                    }
                    let val_op = self.lower_operand_ref(val_item, op)?;
                    updates.push((offset_1based, val_op));
                }
                let desc_idx = self.update_records.len() as u32;
                self.update_records.push(UpdateRecordDesc {
                    size,
                    src,
                    updates: alloc_code_slice(&updates),
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BUpdateRecord, 0, dst.0, desc_idx));
            }

            // --- `bif0..3` & `gc_bif1..3` ---
            "bif0" => {
                let (m, f, _) = self.extract_ext_func(args.first(), op)?;
                let dst = self.lower_dst_reg(args.get(1), op)?;
                let site_idx = self.alloc_bif_site(m, f, 0, 0, dst, NO_FAIL_PC, [Op16(0); 3]);
                self.insns
                    .push(Insn::pack_ri32(Opcode::BBifCall, 0, dst.0, site_idx));
            }

            "bif1" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let (m, f, _) = self.extract_ext_func(args.get(1), op)?;
                let a0 = self.lower_src_op(args.get(2), op)?;
                let dst = self.lower_dst_reg(args.get(3), op)?;
                self.emit_bif1(m, f, 0, dst, fail_pc, a0);
            }

            "gc_bif1" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let live = live_count_u8(args.get(1), op)?;
                let (m, f, _) = self.extract_ext_func(args.get(2), op)?;
                let a0 = self.lower_src_op(args.get(3), op)?;
                let dst = self.lower_dst_reg(args.get(4), op)?;
                self.emit_bif1(m, f, live, dst, fail_pc, a0);
            }

            "bif2" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let (m, f, _) = self.extract_ext_func(args.get(1), op)?;
                let a0 = self.lower_src_op(args.get(2), op)?;
                let a1 = self.lower_src_op(args.get(3), op)?;
                let dst = self.lower_dst_reg(args.get(4), op)?;
                self.emit_bif2(m, f, 0, dst, fail_pc, a0, a1);
            }

            "gc_bif2" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let live = live_count_u8(args.get(1), op)?;
                let (m, f, _) = self.extract_ext_func(args.get(2), op)?;
                let a0 = self.lower_src_op(args.get(3), op)?;
                let a1 = self.lower_src_op(args.get(4), op)?;
                let dst = self.lower_dst_reg(args.get(5), op)?;
                self.emit_bif2(m, f, live, dst, fail_pc, a0, a1);
            }

            "bif3" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let (m, f, _) = self.extract_ext_func(args.get(1), op)?;
                let a0 = self.lower_src_op(args.get(2), op)?;
                let a1 = self.lower_src_op(args.get(3), op)?;
                let a2 = self.lower_src_op(args.get(4), op)?;
                let dst = self.lower_dst_reg(args.get(5), op)?;
                let site_idx = self.alloc_bif_site(m, f, 3, 0, dst, fail_pc, [a0, a1, a2]);
                self.insns
                    .push(Insn::pack_ri32(Opcode::BBifCall, 3, dst.0, site_idx));
            }

            "gc_bif3" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let live = live_count_u8(args.get(1), op)?;
                let (m, f, _) = self.extract_ext_func(args.get(2), op)?;
                let a0 = self.lower_src_op(args.get(3), op)?;
                let a1 = self.lower_src_op(args.get(4), op)?;
                let a2 = self.lower_src_op(args.get(5), op)?;
                let dst = self.lower_dst_reg(args.get(6), op)?;
                let site_idx = self.alloc_bif_site(m, f, 3, live, dst, fail_pc, [a0, a1, a2]);
                self.insns
                    .push(Insn::pack_ri32(Opcode::BBifCall, 3, dst.0, site_idx));
            }

            // --- Clause / Match Fault Terminators ---
            "badmatch" => {
                let src = self.lower_src_op(args.first(), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BBadmatch, 0, src.0, 0, 0));
            }

            "case_end" => {
                let src = self.lower_src_op(args.first(), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BCaseEnd, 0, src.0, 0, 0));
            }

            "if_end" => {
                self.insns.push(Insn::pack_rrr(Opcode::BIfEnd, 0, 0, 0, 0));
            }

            "badrecord" => {
                let src = self.lower_src_op(args.first(), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BBadrecord, 0, src.0, 0, 0));
            }

            "try_case_end" => {
                let src = self.lower_src_op(args.first(), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BTryCaseEnd, 0, src.0, 0, 0));
            }

            // --- BEAM Actor Send & Receive ---
            "send" => {
                self.insns
                    .push(Insn::pack_rrr(Opcode::BBeamSend, 0, 0, 0, 0));
            }

            "loop_rec" => {
                let lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(lbl)?;
                let dst = self.lower_dst_reg(args.get(1), op)?;
                self.insns
                    .push(Insn::pack_ri32(Opcode::BLoopRec, 0, dst.0, fail_pc));
            }

            "loop_rec_end" => {
                let lbl = extract_label(args.first(), op)?;
                let start_pc = self.resolve_label(lbl)?;
                self.insns
                    .push(Insn::pack_ri32(Opcode::BLoopRecEnd, 0, 0, start_pc));
            }

            "remove_message" => {
                self.insns
                    .push(Insn::pack_rrr(Opcode::BRemoveMessage, 0, 0, 0, 0));
            }

            "wait" => {
                let lbl = extract_label(args.first(), op)?;
                let start_pc = self.resolve_label(lbl)?;
                self.insns
                    .push(Insn::pack_ri32(Opcode::BWait, 0, 0, start_pc));
            }

            "wait_timeout" => {
                let lbl = extract_label(args.first(), op)?;
                let start_pc = self.resolve_label(lbl)?;
                let timeout = self.lower_src_op(args.get(1), op)?;
                self.insns.push(Insn::pack_ri32(
                    Opcode::BWaitTimeout,
                    0,
                    timeout.0,
                    start_pc,
                ));
            }

            "timeout" => {
                self.insns
                    .push(Insn::pack_rrr(Opcode::BTimeout, 0, 0, 0, 0));
            }

            "nif_start" => {
                let func_idx = u16_field(func_idx, op, "function index")?;
                let bif_ic_idx = self.bif_ic_keys.len() as u32;
                self.bif_ic_keys.push((self.mod_atom as u64) << 32);
                self.insns
                    .push(Insn::pack_ri32(Opcode::BNop, 1, func_idx, bif_ic_idx));
            }

            "on_load" | "fclearerror" | "fcheckerror" => {
                self.insns.push(Insn::pack_rrr(Opcode::BNop, 0, 0, 0, 0));
            }

            "recv_marker_reserve" => {
                let dst = self.lower_dst_reg(args.first(), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BRecvMarker, 0, dst.0, 0, 0));
            }

            "recv_marker_bind" => {
                let marker = self.lower_src_op(args.first(), op)?;
                let ref_op = self.lower_src_op(args.get(1), op)?;
                self.insns.push(Insn::pack_rrr(
                    Opcode::BRecvMarker,
                    1,
                    marker.0,
                    ref_op.0,
                    0,
                ));
            }

            "recv_marker_use" => {
                let ref_op = self.lower_src_op(args.first(), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BRecvMarker, 2, ref_op.0, 0, 0));
            }

            "recv_marker_clear" => {
                let ref_op = self.lower_src_op(args.first(), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BRecvMarker, 3, ref_op.0, 0, 0));
            }

            // --- Closures & Dynamic Apply (`make_fun3`, `call_fun`, `call_fun2`, `apply*`) ---
            "make_fun3" => {
                let Some(Operand::Lambda(lam)) = args.first() else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected Lambda",
                    });
                };
                let dst = self.lower_dst_reg(args.get(1), op)?;
                let Some(Operand::List(env_items)) = args.get(2) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected env list",
                    });
                };
                if env_items.is_empty() {
                    let packed = (self.mod_atom as u64) | ((lam.old_index as u64) << 32);
                    let idx = self.lit_words.len();
                    self.lit_words.push(RawWord::closure_header(0, 0));
                    self.lit_words.push(RawWord(packed));
                    let w = RawWord::direct(TAG_BOXED, SPACE_LITERAL, idx);
                    let lit_op = self.intern_root_word(w)?;
                    self.insns
                        .push(Insn::pack_rrr(Opcode::BMove, 0, dst.0, lit_op.0, 0));
                } else {
                    let mut env_ops = Vec::with_capacity(env_items.len());
                    for item in env_items {
                        env_ops.push(self.lower_operand_ref(item, op)?);
                    }
                    let desc_idx = self.make_funs.len() as u32;
                    self.make_funs.push(MakeFunDesc {
                        lambda_idx: lam.old_index,
                        env: alloc_code_slice(&env_ops),
                    });
                    self.insns
                        .push(Insn::pack_ri32(Opcode::BMakeFun3, 0, dst.0, desc_idx));
                }
            }

            "call_fun" => {
                let arity = extract_arity(args.first(), op)?;
                let fun_op = Op16::x_reg(u16::from(arity));
                self.insns
                    .push(Insn::pack_rrr(Opcode::BCallFun, arity, fun_op.0, 0, 0));
            }

            "call_fun2" => {
                let arity = extract_arity(args.get(1), op)?;
                let fun_op = self.lower_src_op(args.get(2), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BCallFun, arity, fun_op.0, 0, 0));
            }

            "apply" => {
                let arity = extract_arity(args.first(), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BApply, arity, 0, 0, 0));
            }

            "apply_last" => {
                let arity = extract_arity(args.first(), op)?;
                let dealloc = tail_dealloc(args.get(1), op)?;
                if dealloc > 0 {
                    self.insns
                        .push(Insn::pack_rrr(Opcode::BDeallocate, 0, dealloc, 0, 0));
                }
                self.insns
                    .push(Insn::pack_rrr(Opcode::BApply, arity, 1, 0, 0));
            }

            // --- Maps (`put_map_assoc`, `put_map_exact`, `get_map_elements`, `has_map_fields`) ---
            "put_map_assoc" | "put_map_exact" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let src = self.lower_src_op(args.get(1), op)?;
                let dst = self.lower_dst_reg(args.get(2), op)?;
                // The compiler's live count stays a checked operand of the
                // command grammar, but no descriptor stores it: neither
                // execution engine reads it.
                extract_u32(args.get(3), op, "live")?;
                let Some(Operand::List(items)) = args.get(4) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected map K/V list",
                    });
                };
                let mut entries = Vec::with_capacity(items.len() / 2);
                // Only the association form prepares a pre-sorted literal keys
                // tuple, so the exact form skips the static-key collection.
                let is_assoc = op == "put_map_assoc";
                let mut all_static_keys = if is_assoc {
                    Vec::with_capacity(items.len() / 2)
                } else {
                    Vec::new()
                };
                let mut static_ok = is_assoc;
                for [k_item, v_item] in operand_pairs(items, op)? {
                    let k_op = self.lower_operand_ref(k_item, op)?;
                    let v_op = self.lower_operand_ref(v_item, op)?;
                    let ic_idx = self.maybe_alloc_map_key_ic(k_op);
                    if is_assoc {
                        match self.const_word_of_op16(k_op) {
                            Some(kw) => all_static_keys.push(kw),
                            None => static_ok = false,
                        }
                    }
                    entries.push((k_op, v_op.0, ic_idx));
                }
                let literal_key_tuple = if is_assoc
                    && static_ok
                    && !all_static_keys.is_empty()
                    && all_static_keys.len() <= FLATMAP_LITERAL_LIMIT
                {
                    let mut kv_tmp: Vec<(RawWord, RawWord)> = all_static_keys
                        .iter()
                        .map(|&k| (k, RawWord::nil()))
                        .collect();
                    // A repeated key coalesces at run time, so the interpreter can never
                    // reuse a tuple that keeps both copies.
                    if self.sort_lit_map_pairs(&mut kv_tmp) {
                        let sorted_keys: Vec<RawWord> = kv_tmp.iter().map(|(k, _)| *k).collect();
                        Some(self.push_lit_tuple(&sorted_keys))
                    } else {
                        None
                    }
                } else {
                    None
                };
                let desc_idx = self.map_ops.len() as u32;
                self.map_ops.push(MapOpDesc {
                    fail_pc,
                    src,
                    literal_key_tuple,
                    entries: alloc_code_slice(&entries),
                });
                let code = if op == "put_map_assoc" {
                    Opcode::BPutMapAssoc
                } else {
                    Opcode::BPutMapExact
                };
                self.insns.push(Insn::pack_ri32(code, 0, dst.0, desc_idx));
            }

            "get_map_elements" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let src = self.lower_src_op(args.get(1), op)?;
                let Some(Operand::List(items)) = args.get(2) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected key-dst list",
                    });
                };
                let mut entries = Vec::with_capacity(items.len() / 2);
                for [k_item, dst_item] in operand_pairs(items, op)? {
                    let k_op = self.lower_operand_ref(k_item, op)?;
                    let dst_reg = Self::unwrap_reg(dst_item, op)?;
                    let ic_idx = self.maybe_alloc_map_key_ic(k_op);
                    entries.push((k_op, dst_reg.0, ic_idx));
                }
                let desc_idx = self.map_ops.len() as u32;
                self.map_ops.push(MapOpDesc {
                    fail_pc,
                    src,
                    literal_key_tuple: None,
                    entries: alloc_code_slice(&entries),
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BGetMapElements, 0, src.0, desc_idx));
            }

            "has_map_fields" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let src = self.lower_src_op(args.get(1), op)?;
                let Some(Operand::List(items)) = args.get(2) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected key list",
                    });
                };
                let mut entries = Vec::with_capacity(items.len());
                for k_item in items {
                    let k_op = self.lower_operand_ref(k_item, op)?;
                    let ic_idx = self.maybe_alloc_map_key_ic(k_op);
                    entries.push((k_op, 0, ic_idx));
                }
                let desc_idx = self.map_ops.len() as u32;
                self.map_ops.push(MapOpDesc {
                    fail_pc,
                    src,
                    literal_key_tuple: None,
                    entries: alloc_code_slice(&entries),
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BHasMapFields, 0, src.0, desc_idx));
            }

            // --- Structured Exceptions (`catch*`, `try*`, `raise`, `raw_raise`, `build_stacktrace`) ---
            "catch" | "try" => {
                let y = self.lower_y_slot(args.first(), op)?;
                let fail_lbl = extract_label(args.get(1), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let code = if op == "catch" {
                    Opcode::BCatch
                } else {
                    Opcode::BTry
                };
                self.insns.push(Insn::pack_ri32(code, 0, y, fail_pc));
            }

            "catch_end" | "try_end" | "try_case" => {
                let y = self.lower_y_slot(args.first(), op)?;
                let code = match op {
                    "catch_end" => Opcode::BCatchEnd,
                    "try_end" => Opcode::BTryEnd,
                    _ => Opcode::BTryCase,
                };
                self.insns.push(Insn::pack_rrr(code, 0, y, 0, 0));
            }

            "raise" => {
                let trace = self.lower_src_op(args.first(), op)?;
                let reason = self.lower_src_op(args.get(1), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BRaise, 0, trace.0, reason.0, 0));
            }

            "raw_raise" => {
                self.insns
                    .push(Insn::pack_rrr(Opcode::BRawRaise, 0, 0, 0, 0));
            }

            "build_stacktrace" => {
                self.insns
                    .push(Insn::pack_rrr(Opcode::BBuildStacktrace, 0, 0, 0, 0));
            }

            // --- Inline `WorkerScratch::fregs: [f64; 16]` Float Instructions ---
            "fconv" => {
                let src = self.lower_src_op(args.first(), op)?;
                let dst_fr = extract_freg(args.get(1), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BFconv, 0, dst_fr as u16, src.0, 0));
            }

            "fmove" => {
                if let Some(src_fr) = try_extract_freg(args.first()) {
                    if src_fr >= NUM_F_REGS {
                        return Err(BeamLoadError::RegOutOfRange {
                            kind: "FR",
                            index: src_fr as u32,
                        });
                    }
                    let dst = self.lower_dst_reg(args.get(1), op)?;
                    self.insns
                        .push(Insn::pack_rrr(Opcode::BFstore, 0, dst.0, src_fr as u16, 0));
                } else {
                    let src = self.lower_src_op(args.first(), op)?;
                    let dst_fr = extract_freg(args.get(1), op)?;
                    self.insns
                        .push(Insn::pack_rrr(Opcode::BFload, 0, dst_fr as u16, src.0, 0));
                }
            }

            "fadd" | "fsub" | "fmul" | "fdiv" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let fa = extract_freg(args.get(1), op)? as u16;
                let fb = extract_freg(args.get(2), op)? as u16;
                let dst = extract_freg(args.get(3), op)? as u8;
                let code = match op {
                    "fadd" => Opcode::BFadd,
                    "fsub" => Opcode::BFsub,
                    "fmul" => Opcode::BFmul,
                    _ => Opcode::BFdiv,
                };
                self.insns
                    .push(Insn::pack_ri32(code, dst, (fa << 8) | fb, fail_pc));
            }

            "fnegate" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let src = extract_freg(args.get(1), op)? as u16;
                let dst = extract_freg(args.get(2), op)? as u8;
                self.insns
                    .push(Insn::pack_ri32(Opcode::BFnegate, dst, src, fail_pc));
            }

            // --- Zero-`ColdSlot` OTP 29 Bit-Syntax Matching (`bs_start_match*`, `bs_match`, `bs_get_*`) ---
            "bs_start_match3" | "bs_start_match4" => {
                let pc24 = match args.first() {
                    Some(Operand::Label(lbl)) => {
                        let resolved = self.resolve_label(*lbl)?;
                        if resolved == NO_FAIL_PC {
                            BS_START_PC24_NO_FAIL
                        } else if resolved >= BS_START_PC24_RESUME {
                            // The top two pc24 values are the `no_fail` and
                            // `resume` sentinels; a real label at or above the
                            // lower one would alias them or truncate.
                            return Err(BeamLoadError::PcOverflow);
                        } else {
                            resolved
                        }
                    }
                    Some(Operand::Atom(Some(a))) if a.as_str() == "resume" => BS_START_PC24_RESUME,
                    Some(Operand::Atom(Some(a))) if a.as_str() == "no_fail" => {
                        BS_START_PC24_NO_FAIL
                    }
                    _ => {
                        return Err(BeamLoadError::MalformedOperand {
                            op,
                            detail: "expected Label, resume, or no_fail",
                        });
                    }
                };
                let src_idx = if op == "bs_start_match3" { 1 } else { 2 };
                let src = self.lower_src_op(args.get(src_idx), op)?;
                let dst = self.lower_dst_reg(args.get(3), op)?;
                self.insns.push(Insn::pack_ab_pc24(
                    Opcode::BBsStartMatch4,
                    dst.0,
                    src.0,
                    pc24,
                ));
            }

            "bs_get_position" => {
                let ctx = self.lower_src_op(args.first(), op)?;
                let dst = self.lower_dst_reg(args.get(1), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BBsGetPos, 0, dst.0, ctx.0, 0));
            }

            "bs_set_position" => {
                let ctx = self.lower_src_op(args.first(), op)?;
                let pos = self.lower_src_op(args.get(1), op)?;
                self.insns
                    .push(Insn::pack_rrr(Opcode::BBsSetPos, 0, 0, ctx.0, pos.0));
            }

            "bs_get_tail" => {
                let ctx = self.lower_src_op(args.first(), op)?;
                let dst = self.lower_dst_reg(args.get(1), op)?;
                let desc_idx = self.bs_binaries.len() as u32;
                self.bs_binaries.push(BsBinaryDesc {
                    fail_pc: NO_FAIL_PC,
                    ctx,
                    size: Op16::small_imm14(0),
                    unit: 1,
                    size_all: true,
                    preserve_pos: true,
                    dst,
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BBsGetBinary, 0, dst.0, desc_idx));
            }

            "bs_test_tail2" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let ctx = self.lower_src_op(args.get(1), op)?;
                match args.get(2) {
                    Some(Operand::U(bits)) => {
                        let desc_idx = self.bs_tails.len() as u32;
                        self.bs_tails.push(BsTailDesc {
                            fail_pc,
                            ctx,
                            bits: *bits,
                            unit: 1,
                            exact: true,
                        });
                        self.insns
                            .push(Insn::pack_ri32(Opcode::BBsTestTail, 0, ctx.0, desc_idx));
                    }
                    Some(Operand::UOverflow(_)) => {
                        self.emit_bs_never_matches(fail_pc);
                    }
                    _ => {
                        return Err(BeamLoadError::MalformedOperand {
                            op,
                            detail: "expected U bit count",
                        });
                    }
                }
            }

            "bs_get_integer2" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let ctx = self.lower_src_op(args.get(1), op)?;
                let unit = extract_u32(args.get(4), op, "unit")?;
                let (signed, little) = parse_bs_flags(args.get(5), op)?;
                let dst = self.lower_dst_reg(args.get(6), op)?;
                if let Some(static_units) = try_extract_u64(args.get(3))
                    && let Some(total_bits) = static_units.checked_mul(unit as u64)
                    && !signed
                    && !little
                    && matches!(total_bits, 8 | 16 | 32)
                    && fail_pc < 0xFF_FFFE
                {
                    let fast_op = match total_bits {
                        8 => Opcode::BBsGetU8,
                        16 => Opcode::BBsGetU16Be,
                        _ => Opcode::BBsGetU32Be,
                    };
                    self.insns
                        .push(Insn::pack_ab_pc24(fast_op, dst.0, ctx.0, fail_pc));
                } else if matches!(args.get(3), Some(Operand::UOverflow(_))) {
                    self.emit_bs_never_matches(fail_pc);
                } else {
                    let size_units = self.lower_src_op(args.get(3), op)?;
                    let desc_idx = self.bs_generals.len() as u32;
                    self.bs_generals.push(BsGeneralDesc {
                        fail_pc,
                        op: BsGeneralOp::Int {
                            ctx,
                            size_units,
                            unit: compact_match_unit(unit, op)?,
                            signed,
                            little,
                            dst,
                        },
                    });
                    self.insns
                        .push(Insn::pack_ri32(Opcode::BBsGeneral, 0, 0, desc_idx));
                }
            }

            "bs_get_binary2" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let ctx = self.lower_src_op(args.get(1), op)?;
                let unit = compact_match_unit(extract_u32(args.get(4), op, "unit")?, op)?;
                let dst = self.lower_dst_reg(args.get(6), op)?;
                if matches!(args.get(3), Some(Operand::UOverflow(_))) {
                    self.emit_bs_never_matches(fail_pc);
                } else {
                    let (size, size_all) = match args.get(3) {
                        Some(Operand::Atom(Some(a))) if a.as_str() == "all" => {
                            (Op16::small_imm14(0), true)
                        }
                        _ => (self.lower_src_op(args.get(3), op)?, false),
                    };
                    let desc_idx = self.bs_binaries.len() as u32;
                    self.bs_binaries.push(BsBinaryDesc {
                        fail_pc,
                        ctx,
                        size,
                        unit,
                        size_all,
                        preserve_pos: false,
                        dst,
                    });
                    self.insns
                        .push(Insn::pack_ri32(Opcode::BBsGetBinary, 0, dst.0, desc_idx));
                }
            }

            "bs_skip_bits2" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let ctx = self.lower_src_op(args.get(1), op)?;
                let unit = extract_u32(args.get(3), op, "unit")?;
                if matches!(args.get(2), Some(Operand::UOverflow(_))) {
                    self.emit_bs_never_matches(fail_pc);
                } else {
                    let size_units = self.lower_src_op(args.get(2), op)?;
                    let desc_idx = self.bs_generals.len() as u32;
                    self.bs_generals.push(BsGeneralDesc {
                        fail_pc,
                        op: BsGeneralOp::Skip {
                            ctx,
                            size_units,
                            unit,
                        },
                    });
                    self.insns
                        .push(Insn::pack_ri32(Opcode::BBsGeneral, 0, 0, desc_idx));
                }
            }

            "bs_match_string" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let ctx = self.lower_src_op(args.get(1), op)?;
                let bits = extract_u32(args.get(2), op, "bits")?;
                let Some(Operand::String(bytes)) = args.get(3) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected String",
                    });
                };
                let desc_idx = self.bs_generals.len() as u32;
                self.bs_generals.push(BsGeneralDesc {
                    fail_pc,
                    op: BsGeneralOp::MatchString {
                        ctx,
                        bits,
                        bytes: alloc_code_slice(bytes),
                    },
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BBsGeneral, 0, 0, desc_idx));
            }

            "bs_match" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let ctx = self.lower_src_op(args.get(1), op)?;
                let Some(Operand::List(items)) = args.get(2) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected command list",
                    });
                };
                self.lower_bs_match_list(fail_pc, ctx, items)?;
            }

            "bs_create_bin" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let alloc_words = extract_alloc_words(args.get(1), op)?;
                let _live = extract_u32(args.get(2), op, "live")?;
                let _unit = extract_u32(args.get(3), op, "unit")?;
                let dst = self.lower_dst_reg(args.get(4), op)?;
                let Some(Operand::List(items)) = args.get(5) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected segment list",
                    });
                };
                let segs = self.lower_bs_create_segments(items)?;
                let desc_idx = self.bs_creates.len() as u32;
                self.bs_creates.push(BsCreateBinDesc {
                    fail_pc,
                    dst,
                    alloc_words,
                    segs,
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BBsCreateBin, 0, dst.0, desc_idx));
            }

            "bs_init_writable" => {
                self.insns
                    .push(Insn::pack_rrr(Opcode::BBsInitWritable, 0, 0, 0, 0));
            }

            "bs_get_float2" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let ctx = self.lower_src_op(args.get(1), op)?;
                let unit = compact_match_unit(extract_u32(args.get(4), op, "unit")?, op)?;
                let (_, little) = parse_bs_flags(args.get(5), op)?;
                let dst = self.lower_dst_reg(args.get(6), op)?;
                if matches!(args.get(3), Some(Operand::UOverflow(_))) {
                    self.emit_bs_never_matches(fail_pc);
                } else {
                    let size_units = self.lower_src_op(args.get(3), op)?;
                    let desc_idx = self.bs_generals.len() as u32;
                    self.bs_generals.push(BsGeneralDesc {
                        fail_pc,
                        op: BsGeneralOp::Float {
                            ctx,
                            size_units,
                            unit,
                            little,
                            dst,
                        },
                    });
                    self.insns
                        .push(Insn::pack_ri32(Opcode::BBsGeneral, 0, 0, desc_idx));
                }
            }

            "bs_get_utf8" | "bs_get_utf16" | "bs_get_utf32" | "bs_skip_utf8" | "bs_skip_utf16"
            | "bs_skip_utf32" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let ctx = self.lower_src_op(args.get(1), op)?;
                let (_, little) = parse_bs_flags(args.get(3), op)?;
                let dst = if op.starts_with("bs_get_") {
                    Some(self.lower_dst_reg(args.get(4), op)?)
                } else {
                    None
                };
                let gop = match op {
                    "bs_get_utf8" | "bs_skip_utf8" => BsGeneralOp::Utf8 { ctx, dst },
                    "bs_get_utf16" | "bs_skip_utf16" => BsGeneralOp::Utf16 { ctx, little, dst },
                    _ => BsGeneralOp::Utf32 { ctx, little, dst },
                };
                let desc_idx = self.bs_generals.len() as u32;
                self.bs_generals.push(BsGeneralDesc { fail_pc, op: gop });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BBsGeneral, 0, 0, desc_idx));
            }

            "put_record" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let is_create = matches!(args.get(2), Some(Operand::Atom(None)));
                if is_create && let Some(Operand::Atom(Some(rec_name))) = args.get(1) {
                    let rec_atom = self.atoms.intern(rec_name.as_str());
                    if !self.record_defs.iter().any(|r| r.name_atom == rec_atom) {
                        return Err(BeamLoadError::MissingLocalRecordDefinition(
                            rec_name.as_str().to_string(),
                        ));
                    }
                }
                let id = self.lower_src_op(args.get(1), op)?;
                let src = self.lower_src_op(args.get(2), op)?;
                let dst = self.lower_dst_reg(args.get(3), op)?;
                let Some(Operand::List(items)) = args.get(5) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected update pair list",
                    });
                };
                let mut updates = Vec::with_capacity(items.len() / 2);
                for [f_op, v_op] in operand_pairs(items, op)? {
                    let f_atom = self.extract_atom_id(Some(f_op), op)?;
                    // OTP's validator requires unique keys, so creation and update
                    // never disagree about which assignment of a field wins.
                    if updates.iter().any(|&(field, _)| field == f_atom) {
                        return Err(BeamLoadError::MalformedOperand {
                            op,
                            detail: "repeated record field",
                        });
                    }
                    let v = self.lower_operand_ref(v_op, op)?;
                    updates.push((f_atom, v));
                }
                let desc_idx = self.native_record_ops.len() as u32;
                self.native_record_ops.push(NativeRecordOp::Put {
                    fail_pc,
                    id,
                    src,
                    dst,
                    updates: alloc_code_slice(&updates),
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BNativeRecord, 0, dst.0, desc_idx));
            }

            "get_record_elements" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let src = self.lower_src_op(args.get(1), op)?;
                let Some(Operand::List(items)) = args.get(2) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected field-dst list",
                    });
                };
                let mut elems = Vec::with_capacity(items.len() / 2);
                for [f_op, d_op] in operand_pairs(items, op)? {
                    let f_atom = self.extract_atom_id(Some(f_op), op)?;
                    let dst = Self::unwrap_reg(d_op, op)?;
                    elems.push((f_atom, dst));
                }
                let desc_idx = self.native_record_ops.len() as u32;
                self.native_record_ops.push(NativeRecordOp::GetElements {
                    fail_pc,
                    src,
                    elems: alloc_code_slice(&elems),
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BNativeRecord, 0, 0, desc_idx));
            }

            "get_record_field" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let src = self.lower_src_op(args.get(1), op)?;
                let id = self.lower_src_op(args.get(2), op)?;
                let field_atom = self.extract_atom_id(args.get(3), op)?;
                let dst = self.lower_dst_reg(args.get(4), op)?;
                let desc_idx = self.native_record_ops.len() as u32;
                self.native_record_ops.push(NativeRecordOp::GetField {
                    fail_pc,
                    src,
                    id,
                    field_atom,
                    dst,
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BNativeRecord, 0, dst.0, desc_idx));
            }

            "is_any_native_record" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let src = self.lower_src_op(args.get(1), op)?;
                let desc_idx = self.native_record_ops.len() as u32;
                self.native_record_ops.push(NativeRecordOp::IsNativeRecord {
                    fail_pc,
                    src,
                    target: None,
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BNativeRecord, 0, 0, desc_idx));
            }

            "is_native_record" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let src = self.lower_src_op(args.get(1), op)?;
                let mod_atom = self.extract_atom_id(args.get(2), op)?;
                let name_atom = self.extract_atom_id(args.get(3), op)?;
                let desc_idx = self.native_record_ops.len() as u32;
                self.native_record_ops.push(NativeRecordOp::IsNativeRecord {
                    fail_pc,
                    src,
                    target: Some((mod_atom, name_atom)),
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BNativeRecord, 0, 0, desc_idx));
            }

            "is_record_accessible" => {
                let fail_lbl = extract_label(args.first(), op)?;
                let fail_pc = self.resolve_label(fail_lbl)?;
                let src = self.lower_src_op(args.get(1), op)?;
                // `ops.tab` takes the scope as an atom: `external`, or any other
                // (`auto_local`) for a record of this module's own.
                let Some(Operand::Atom(Some(scope))) = args.get(2) else {
                    return Err(BeamLoadError::MalformedOperand {
                        op,
                        detail: "expected scope atom",
                    });
                };
                let external_only = scope.as_str() == "external";
                let desc_idx = self.native_record_ops.len() as u32;
                self.native_record_ops.push(NativeRecordOp::IsAccessible {
                    fail_pc,
                    src,
                    external_only,
                });
                self.insns
                    .push(Insn::pack_ri32(Opcode::BNativeRecord, 0, 0, desc_idx));
            }

            _ => {
                // The raw OTP opcode number rides in the immediate so a
                // diagnostic can name the gap; the runtimes fault with the
                // fixed `FAULT_UNIMPLEMENTED_BEAM_OP` reason.
                tracing::warn!(
                    opcode = insn.op.num,
                    mnemonic = insn.op.name,
                    "no BEAM opcode lowering; executing it faults with FAULT_UNIMPLEMENTED_BEAM_OP"
                );
                self.insns.push(Insn::pack_ri32(
                    Opcode::BUnimplemented,
                    0,
                    0,
                    insn.op.num as u32,
                ));
            }
        }
        Ok(())
    }

    fn emit_bs_never_matches(&mut self, fail_pc: u32) {
        let desc_idx = self.bs_generals.len() as u32;
        self.bs_generals.push(BsGeneralDesc {
            fail_pc,
            op: BsGeneralOp::NeverMatches,
        });
        self.insns
            .push(Insn::pack_ri32(Opcode::BBsGeneral, 0, 0, desc_idx));
    }

    fn lower_bs_match_list(
        &mut self,
        fail_pc: u32,
        ctx: Op16,
        items: &[Operand],
    ) -> Result<(), BeamLoadError> {
        if items.is_empty() {
            self.insns.push(Insn::pack_rrr(Opcode::BNop, 0, 0, 0, 0));
            return Ok(());
        }
        let mut i = 0usize;
        while i < items.len() {
            let Some(Operand::Atom(Some(sel_atom))) = items.get(i) else {
                return Err(BeamLoadError::MalformedOperand {
                    op: "bs_match",
                    detail: "expected atom command selector",
                });
            };
            i += 1;
            match sel_atom.as_str() {
                "ensure_at_least" => {
                    let unit = extract_u32(items.get(i + 1), "bs_match", "unit")?.max(1);
                    match items.get(i) {
                        Some(Operand::U(size)) => {
                            let desc_idx = self.bs_tails.len() as u32;
                            self.bs_tails.push(BsTailDesc {
                                fail_pc,
                                ctx,
                                bits: *size,
                                unit,
                                exact: false,
                            });
                            self.insns.push(Insn::pack_ri32(
                                Opcode::BBsTestTail,
                                0,
                                ctx.0,
                                desc_idx,
                            ));
                        }
                        Some(Operand::UOverflow(_)) => self.emit_bs_never_matches(fail_pc),
                        _ => {
                            return Err(BeamLoadError::MalformedOperand {
                                op: "bs_match",
                                detail: "ensure_at_least size",
                            });
                        }
                    }
                    i += 2;
                }
                "ensure_exactly" => {
                    match items.get(i) {
                        Some(Operand::U(stride)) => {
                            let desc_idx = self.bs_tails.len() as u32;
                            self.bs_tails.push(BsTailDesc {
                                fail_pc,
                                ctx,
                                bits: *stride,
                                unit: 1,
                                exact: true,
                            });
                            self.insns.push(Insn::pack_ri32(
                                Opcode::BBsTestTail,
                                0,
                                ctx.0,
                                desc_idx,
                            ));
                        }
                        Some(Operand::UOverflow(_)) => self.emit_bs_never_matches(fail_pc),
                        _ => {
                            return Err(BeamLoadError::MalformedOperand {
                                op: "bs_match",
                                detail: "ensure_exactly stride",
                            });
                        }
                    }
                    i += 1;
                }
                "integer" => {
                    let (signed, little) = parse_bs_flags(items.get(i + 1), "bs_match")?;
                    let unit = extract_u32(items.get(i + 3), "bs_match", "unit")?;
                    let dst = self.lower_dst_reg(items.get(i + 4), "bs_match")?;
                    if let Some(sz) = try_extract_u64(items.get(i + 2))
                        && let Some(total_bits) = sz.checked_mul(unit as u64)
                    {
                        if !signed
                            && !little
                            && matches!(total_bits, 8 | 16 | 32)
                            && fail_pc < 0xFF_FFFE
                        {
                            let fast_op = match total_bits {
                                8 => Opcode::BBsGetU8,
                                16 => Opcode::BBsGetU16Be,
                                _ => Opcode::BBsGetU32Be,
                            };
                            self.insns
                                .push(Insn::pack_ab_pc24(fast_op, dst.0, ctx.0, fail_pc));
                        } else if let Ok(bits_i64) = i64::try_from(total_bits)
                            && let Some(raw) = RawWord::try_from_i64(bits_i64)
                        {
                            let size_op = self.intern_root_word(raw)?;
                            let desc_idx = self.bs_generals.len() as u32;
                            self.bs_generals.push(BsGeneralDesc {
                                fail_pc,
                                op: BsGeneralOp::Int {
                                    ctx,
                                    size_units: size_op,
                                    unit: 1,
                                    signed,
                                    little,
                                    dst,
                                },
                            });
                            self.insns
                                .push(Insn::pack_ri32(Opcode::BBsGeneral, 0, 0, desc_idx));
                        } else {
                            self.emit_bs_never_matches(fail_pc);
                        }
                    } else {
                        self.emit_bs_never_matches(fail_pc);
                    }
                    i += 5;
                }
                "binary" => {
                    let unit = compact_match_unit(
                        extract_u32(items.get(i + 3), "bs_match", "unit")?,
                        "bs_match",
                    )?;
                    let dst = self.lower_dst_reg(items.get(i + 4), "bs_match")?;
                    match items.get(i + 2) {
                        Some(Operand::Atom(Some(a))) if a.as_str() == "all" => {
                            let desc_idx = self.bs_binaries.len() as u32;
                            self.bs_binaries.push(BsBinaryDesc {
                                fail_pc,
                                ctx,
                                size: Op16::small_imm14(0),
                                unit,
                                size_all: true,
                                preserve_pos: false,
                                dst,
                            });
                            self.insns.push(Insn::pack_ri32(
                                Opcode::BBsGetBinary,
                                0,
                                dst.0,
                                desc_idx,
                            ));
                        }
                        Some(Operand::UOverflow(_)) => self.emit_bs_never_matches(fail_pc),
                        Some(sz_arg) => {
                            let size = self.lower_operand_ref(sz_arg, "bs_match")?;
                            let desc_idx = self.bs_binaries.len() as u32;
                            self.bs_binaries.push(BsBinaryDesc {
                                fail_pc,
                                ctx,
                                size,
                                unit,
                                size_all: false,
                                preserve_pos: false,
                                dst,
                            });
                            self.insns.push(Insn::pack_ri32(
                                Opcode::BBsGetBinary,
                                0,
                                dst.0,
                                desc_idx,
                            ));
                        }
                        None => {
                            return Err(BeamLoadError::MalformedOperand {
                                op: "bs_match",
                                detail: "binary size",
                            });
                        }
                    }
                    i += 5;
                }
                "=:=" => {
                    let val = match items.get(i + 2) {
                        Some(Operand::Integer(v)) => *v,
                        Some(Operand::U(u)) => *u as i64,
                        _ => {
                            return Err(BeamLoadError::MalformedOperand {
                                op: "bs_match",
                                detail: "=:= value",
                            });
                        }
                    };
                    match items.get(i + 1) {
                        Some(Operand::U(bits)) => {
                            let desc_idx = self.bs_generals.len() as u32;
                            self.bs_generals.push(BsGeneralDesc {
                                fail_pc,
                                op: BsGeneralOp::EqBits {
                                    ctx,
                                    bits: *bits,
                                    value: val,
                                },
                            });
                            self.insns
                                .push(Insn::pack_ri32(Opcode::BBsGeneral, 0, 0, desc_idx));
                        }
                        Some(Operand::UOverflow(_)) => self.emit_bs_never_matches(fail_pc),
                        _ => {
                            return Err(BeamLoadError::MalformedOperand {
                                op: "bs_match",
                                detail: "=:= bits",
                            });
                        }
                    }
                    i += 3;
                }
                "skip" => {
                    match items.get(i) {
                        Some(Operand::U(stride)) => {
                            if let Ok(s_i64) = i64::try_from(*stride)
                                && let Some(raw) = RawWord::try_from_i64(s_i64)
                            {
                                let size_units = self.intern_root_word(raw)?;
                                let desc_idx = self.bs_generals.len() as u32;
                                self.bs_generals.push(BsGeneralDesc {
                                    fail_pc,
                                    op: BsGeneralOp::Skip {
                                        ctx,
                                        size_units,
                                        unit: 1,
                                    },
                                });
                                self.insns.push(Insn::pack_ri32(
                                    Opcode::BBsGeneral,
                                    0,
                                    0,
                                    desc_idx,
                                ));
                            } else {
                                self.emit_bs_never_matches(fail_pc);
                            }
                        }
                        Some(Operand::UOverflow(_)) => self.emit_bs_never_matches(fail_pc),
                        _ => {
                            return Err(BeamLoadError::MalformedOperand {
                                op: "bs_match",
                                detail: "skip stride",
                            });
                        }
                    }
                    i += 1;
                }
                "get_tail" => {
                    let dst = self.lower_dst_reg(items.get(i + 2), "bs_match")?;
                    let desc_idx = self.bs_binaries.len() as u32;
                    self.bs_binaries.push(BsBinaryDesc {
                        fail_pc: NO_FAIL_PC,
                        ctx,
                        size: Op16::small_imm14(0),
                        unit: 1,
                        size_all: true,
                        preserve_pos: true,
                        dst,
                    });
                    self.insns
                        .push(Insn::pack_ri32(Opcode::BBsGetBinary, 0, dst.0, desc_idx));
                    i += 3;
                }
                _ => {
                    return Err(BeamLoadError::MalformedOperand {
                        op: "bs_match",
                        detail: "unsupported bs_match command",
                    });
                }
            }
        }
        Ok(())
    }

    fn lower_bs_create_segments(
        &mut self,
        items: &[Operand],
    ) -> Result<Box<[BsCreateSegOp], OriginAlloc<dreamvm_core_heap::Code>>, BeamLoadError> {
        const GROUP: usize = 6;
        if !items.len().is_multiple_of(GROUP) {
            return Err(BeamLoadError::MalformedOperand {
                op: "bs_create_bin",
                detail: "segment list length not a multiple of 6",
            });
        }
        let mut out: Vec<BsCreateSegOp, OriginAlloc<dreamvm_core_heap::Code>> =
            Vec::with_capacity_in(items.len() / GROUP, OriginAlloc::new());
        let mut base = 0usize;
        while base + GROUP <= items.len() {
            let Some(Operand::Atom(Some(type_atom))) = items.get(base) else {
                return Err(BeamLoadError::MalformedOperand {
                    op: "bs_create_bin",
                    detail: "expected atom segment type",
                });
            };
            let seg = extract_u32(items.get(base + 1), "bs_create_bin", "seg")?;
            let unit = extract_u32(items.get(base + 2), "bs_create_bin", "unit")?
                .min(u16::MAX as u32) as u16;
            let flags = parse_bs_flags_bits(items.get(base + 3), "bs_create_bin")?;
            let seg_op = match type_atom.as_str() {
                "string" => {
                    let Some(Operand::String(bytes)) = items.get(base + 4) else {
                        return Err(BeamLoadError::MalformedOperand {
                            op: "bs_create_bin",
                            detail: "expected String for string segment",
                        });
                    };
                    BsCreateSegOp::String {
                        seg,
                        bytes: alloc_code_slice(bytes),
                    }
                }
                "integer" => {
                    let value = self.lower_operand_ref(&items[base + 4], "bs_create_bin")?;
                    let size = self.lower_operand_ref(&items[base + 5], "bs_create_bin")?;
                    BsCreateSegOp::Integer {
                        seg,
                        flags,
                        unit,
                        size,
                        value,
                    }
                }
                "float" => {
                    let value = self.lower_operand_ref(&items[base + 4], "bs_create_bin")?;
                    let size = self.lower_operand_ref(&items[base + 5], "bs_create_bin")?;
                    BsCreateSegOp::Float {
                        seg,
                        flags,
                        unit,
                        size,
                        value,
                    }
                }
                "binary" | "bytes" => {
                    let value = self.lower_operand_ref(&items[base + 4], "bs_create_bin")?;
                    let size = match &items[base + 5] {
                        Operand::Atom(Some(a)) if a.as_str() == "all" => None,
                        other => Some(self.lower_operand_ref(other, "bs_create_bin")?),
                    };
                    BsCreateSegOp::Binary {
                        seg,
                        unit,
                        size,
                        value,
                    }
                }
                "utf8" => {
                    let value = self.lower_operand_ref(&items[base + 4], "bs_create_bin")?;
                    BsCreateSegOp::Utf8 { seg, value }
                }
                "utf16" => {
                    let value = self.lower_operand_ref(&items[base + 4], "bs_create_bin")?;
                    BsCreateSegOp::Utf16 { seg, flags, value }
                }
                "utf32" => {
                    let value = self.lower_operand_ref(&items[base + 4], "bs_create_bin")?;
                    BsCreateSegOp::Utf32 { seg, flags, value }
                }
                "append" => {
                    let value = self.lower_operand_ref(&items[base + 4], "bs_create_bin")?;
                    BsCreateSegOp::Append {
                        seg,
                        unit,
                        private: false,
                        value,
                    }
                }
                "private_append" => {
                    let value = self.lower_operand_ref(&items[base + 4], "bs_create_bin")?;
                    BsCreateSegOp::Append {
                        seg,
                        unit,
                        private: true,
                        value,
                    }
                }
                _ => {
                    return Err(BeamLoadError::MalformedOperand {
                        op: "bs_create_bin",
                        detail: "unsupported bs_create_bin segment type",
                    });
                }
            };
            out.push(seg_op);
            base += GROUP;
        }
        Ok(out.into_boxed_slice())
    }

    fn emit_bif1(
        &mut self,
        mod_atom: u32,
        fun_atom: u32,
        live: u8,
        dst: Reg16,
        fail_pc: u32,
        a0: Op16,
    ) {
        if fail_pc == NO_FAIL_PC
            && self.atoms.with_str(mod_atom, |m| m == "erlang") == Some(true)
            && let Some(code) = self
                .atoms
                .with_str(fun_atom, |f| match f {
                    "-" => Some(Opcode::BNeg),
                    "bnot" => Some(Opcode::BBnot),
                    _ => None,
                })
                .flatten()
        {
            self.insns.push(Insn::pack_rrr(code, live, dst.0, a0.0, 0));
            return;
        }
        let site_idx = self.alloc_bif_site(
            mod_atom,
            fun_atom,
            1,
            live,
            dst,
            fail_pc,
            [a0, Op16(0), Op16(0)],
        );
        self.insns
            .push(Insn::pack_ri32(Opcode::BBifCall, 1, dst.0, site_idx));
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_bif2(
        &mut self,
        mod_atom: u32,
        fun_atom: u32,
        live: u8,
        dst: Reg16,
        fail_pc: u32,
        a0: Op16,
        a1: Op16,
    ) {
        if fail_pc == NO_FAIL_PC
            && self.atoms.with_str(mod_atom, |m| m == "erlang") == Some(true)
            && let Some(fast_op) = self
                .atoms
                .with_str(fun_atom, |f| match f {
                    "+" => Some(Opcode::BAdd),
                    "-" => Some(Opcode::BSub),
                    "*" => Some(Opcode::BMul),
                    "div" => Some(Opcode::BDiv),
                    "rem" => Some(Opcode::BRem),
                    "band" => Some(Opcode::BBand),
                    "bor" => Some(Opcode::BBor),
                    "bxor" => Some(Opcode::BBxor),
                    "bsl" => Some(Opcode::BBsl),
                    "bsr" => Some(Opcode::BBsr),
                    _ => None,
                })
                .flatten()
        {
            self.insns
                .push(Insn::pack_rrr(fast_op, live, dst.0, a0.0, a1.0));
            return;
        }
        let site_idx =
            self.alloc_bif_site(mod_atom, fun_atom, 2, live, dst, fail_pc, [a0, a1, Op16(0)]);
        self.insns
            .push(Insn::pack_ri32(Opcode::BBifCall, 2, dst.0, site_idx));
    }

    fn lower_select_val_table(
        &mut self,
        list_arg: Option<&Operand>,
        fail_pc: u32,
    ) -> Result<JumpTableDesc, BeamLoadError> {
        let Some(Operand::List(items)) = list_arg else {
            return Err(BeamLoadError::MalformedOperand {
                op: "select_val",
                detail: "expected case list",
            });
        };
        let mut pairs: Vec<(RawWord, u32)> = Vec::with_capacity(items.len() / 2);
        let mut all_imm = true;

        for [key_op, lbl_op] in operand_pairs(items, "select_val")? {
            let lbl = extract_label(Some(lbl_op), "select_val")?;
            let target_pc = self.resolve_label(lbl)?;
            if let Some(key_word) = self.operand_to_immediate_key(key_op)? {
                pairs.push((key_word, target_pc));
            } else {
                all_imm = false;
                break;
            }
        }

        if !all_imm {
            let mut lit_pairs: Vec<(Op16, u32)> = Vec::with_capacity(items.len() / 2);
            for [key_op, lbl_op] in operand_pairs(items, "select_val")? {
                let op16 = self.lower_operand_ref(key_op, "select_val")?;
                let lbl = extract_label(Some(lbl_op), "select_val")?;
                let target_pc = self.resolve_label(lbl)?;
                lit_pairs.push((op16, target_pc));
            }
            return Ok(JumpTableDesc::linear_literal(&lit_pairs, fail_pc));
        }

        // The literal form above tries its cases in order, so the first of a repeated
        // key wins. OTP's dense jump table is filled in order, so there the last case
        // of a repeated key wins; the table forms keep whichever case OTP selects.
        if otp_uses_jump_table(&pairs) {
            keep_last_key(&mut pairs);
        } else {
            keep_first_key(&mut pairs);
        }
        if pairs.len() >= 4
            && let Some(smalls) = pairs
                .iter()
                .map(|(k, _)| k.as_small())
                .collect::<Option<Vec<i64>>>()
            && let (Some(&min_small), Some(&max_small)) = (smalls.iter().min(), smalls.iter().max())
            && let Some(span) = max_small
                .checked_sub(min_small)
                .and_then(|d| d.checked_add(1))
                .and_then(|s| usize::try_from(s).ok())
            && span <= pairs.len().saturating_mul(4)
        {
            let mut dense = vec![fail_pc; span];
            for (&small, &(_, target)) in smalls.iter().zip(&pairs) {
                dense[(small - min_small) as usize] = target;
            }
            return Ok(JumpTableDesc::dense_int(min_small, &dense, fail_pc));
        }
        Ok(JumpTableDesc::sorted_word(pairs, fail_pc))
    }

    /// The immediate word a `select_val` key is, or `None` for a key the table must
    /// compare as a literal: a big integer, or a compound literal the literal path
    /// then validates.
    fn operand_to_immediate_key(&self, op: &Operand) -> Result<Option<RawWord>, BeamLoadError> {
        let small = |v: i64| RawWord::try_from_i64(v);
        Ok(match op {
            Operand::Integer(v) => small(*v),
            Operand::BigInteger(b) => small_bigint(b).map(RawWord::small),
            Operand::Char(c) => Some(RawWord::small(*c as i64)),
            Operand::Atom(None) => Some(RawWord::nil()),
            Operand::Atom(Some(a)) => Some(RawWord::atom(self.atoms.intern(a.as_str()))),
            Operand::Literal { value, .. } => match value {
                Term::SmallInteger(u) => Some(RawWord::small(i64::from(*u))),
                Term::Integer(i) => small(i64::from(*i)),
                Term::BigInt(b) => small_bigint(b).map(RawWord::small),
                Term::Atom(a) => Some(RawWord::atom(
                    self.atoms
                        .try_intern(a.as_str())
                        .map_err(BeamLoadError::AtomTableFull)?,
                )),
                Term::Nil => Some(RawWord::nil()),
                Term::Tuple(e) if e.is_empty() => Some(RawWord::EMPTY_TUPLE),
                _ => None,
            },
            _ => None,
        })
    }

    fn extract_ext_func(
        &self,
        arg: Option<&Operand>,
        op: &'static str,
    ) -> Result<(u32, u32, u8), BeamLoadError> {
        let Some(Operand::ExtFunc {
            module,
            function,
            arity,
        }) = arg
        else {
            return Err(BeamLoadError::MalformedOperand {
                op,
                detail: "expected ExtFunc",
            });
        };
        let m = self.atoms.intern(module.as_str());
        let f = self.atoms.intern(function.as_str());
        let a = u8::try_from(*arity).map_err(|_| BeamLoadError::ArityOutOfRange {
            op,
            arity: u64::from(*arity),
        })?;
        Ok((m, f, a))
    }

    fn extract_atom_id(
        &self,
        arg: Option<&Operand>,
        op: &'static str,
    ) -> Result<u32, BeamLoadError> {
        let Some(Operand::Atom(Some(a))) = arg else {
            return Err(BeamLoadError::MalformedOperand {
                op,
                detail: "expected named Atom",
            });
        };
        Ok(self.atoms.intern(a.as_str()))
    }

    fn const_word_of_op16(&self, op: Op16) -> Option<RawWord> {
        match op.kind() {
            Op16::KIND_SMALL14 => Some(RawWord::small(op.as_signed_i14())),
            Op16::KIND_LIT14 => self.root_literals.get(op.payload_u16() as usize).copied(),
            _ => None,
        }
    }

    fn maybe_alloc_map_key_ic(&mut self, key_op: Op16) -> u32 {
        if let Some(w) = self.const_word_of_op16(key_op)
            && let Some(atom_idx) = w.as_atom()
        {
            let ic_idx = self.map_key_ic_atoms.len() as u32;
            self.map_key_ic_atoms.push(atom_idx);
            ic_idx
        } else {
            u32::MAX
        }
    }

    fn lower_y_slot(&self, arg: Option<&Operand>, op: &'static str) -> Result<u16, BeamLoadError> {
        let reg = self.lower_dst_reg(arg, op)?;
        if !reg.is_y() {
            return Err(BeamLoadError::MalformedOperand {
                op,
                detail: "expected Y register",
            });
        }
        Ok(reg.index() as u16)
    }

    fn decode_and_intern_recs_chunk(
        &mut self,
        data: &[u8],
        beam_atoms: &[erly_symbols::Atom],
        literals: &[Term],
    ) -> Result<(), BeamLoadError> {
        for record in decode_recs_chunk(data, beam_atoms, literals)? {
            let mut field_atoms_raw: Vec<RawWord> = Vec::with_capacity(record.fields.len());
            let mut fields_out: Vec<(u32, Option<Op16>)> = Vec::with_capacity(record.fields.len());
            for field in record.fields {
                let f_atom = self.atoms.intern(field.name.as_str());
                field_atoms_raw.push(RawWord::atom(f_atom));
                let def_op = match field.default {
                    None => None,
                    Some(NativeRecordDefault::Literal { index: ord, term }) => {
                        Some(self.intern_lit_chunk(ord, &term)?)
                    }
                    Some(NativeRecordDefault::Inline(term)) => {
                        let w = self.materialize_etf_term(&term)?;
                        Some(self.intern_root_word(w)?)
                    }
                };
                fields_out.push((f_atom, def_op));
            }

            let keys_lit_word = self.push_lit_tuple(&field_atoms_raw);
            let rec_name_atom = self.atoms.intern(record.name.as_str());
            self.record_defs.push(RecordDefDesc {
                name_atom: rec_name_atom,
                is_exported: record.is_exported,
                keys_lit_word,
                fields: alloc_code_slice(&fields_out),
            });
        }
        Ok(())
    }
}

fn try_extract_freg(arg: Option<&Operand>) -> Option<usize> {
    match arg? {
        Operand::FloatReg(idx) => Some(*idx as usize),
        Operand::TypedReg { reg, .. } => try_extract_freg(Some(reg)),
        _ => None,
    }
}

fn extract_freg(arg: Option<&Operand>, op: &'static str) -> Result<usize, BeamLoadError> {
    let Some(fr) = try_extract_freg(arg) else {
        return Err(BeamLoadError::MalformedOperand {
            op,
            detail: "expected FloatReg",
        });
    };
    if fr >= NUM_F_REGS {
        return Err(BeamLoadError::RegOutOfRange {
            kind: "FR",
            index: fr as u32,
        });
    }
    Ok(fr)
}

/// The value of a big-integer operand that fits a small integer, or `None`.
fn small_bigint(big: &erly_etf::BigInt) -> Option<i64> {
    if big.digits.len() > 8 {
        return None;
    }
    let mut mag: u128 = 0;
    for (i, &d) in big.digits.iter().enumerate() {
        mag |= (d as u128) << (i * 8);
    }
    let val: i128 = match big.sign {
        Sign::Positive => mag as i128,
        Sign::Negative => -(mag as i128),
    };
    (val >= (dreamvm_core_word::SMALL_MIN as i128) && val <= (SMALL_MAX as i128))
        .then_some(val as i64)
}

fn extract_u32(
    arg: Option<&Operand>,
    op: &'static str,
    field: &'static str,
) -> Result<u32, BeamLoadError> {
    match arg {
        Some(Operand::U(v)) => {
            u32::try_from(*v).map_err(|_| BeamLoadError::MalformedOperand { op, detail: field })
        }
        _ => Err(BeamLoadError::MalformedOperand { op, detail: field }),
    }
}

// OTP's `MAX_ARG` is exactly the `u8` range the lowered instructions carry.
const _: () = assert!(MAX_ARG == u8::MAX as usize);

/// Reads an arity operand, rejecting one above OTP's `MAX_ARG` as OTP's loader does.
fn extract_arity(arg: Option<&Operand>, op: &'static str) -> Result<u8, BeamLoadError> {
    match arg {
        Some(&Operand::U(arity)) => {
            u8::try_from(arity).map_err(|_| BeamLoadError::ArityOutOfRange { op, arity })
        }
        _ => Err(BeamLoadError::MalformedOperand {
            op,
            detail: "arity",
        }),
    }
}

fn extract_label(arg: Option<&Operand>, op: &'static str) -> Result<u32, BeamLoadError> {
    match arg {
        Some(Operand::Label(lbl)) => Ok(*lbl),
        _ => Err(BeamLoadError::MalformedOperand {
            op,
            detail: "expected Label",
        }),
    }
}

/// Reads a `gc_bif` live-register count into the [`BifSiteDesc::live`] field.
/// OTP's validator allows counts above the field's range; they saturate
/// instead of wrapping, and consumers bound the count to their own
/// tracked-register window.
fn live_count_u8(arg: Option<&Operand>, op: &'static str) -> Result<u8, BeamLoadError> {
    Ok(u8::try_from(extract_u32(arg, op, "live")?).unwrap_or(u8::MAX))
}

/// The heap words an allocation operand reserves, validated as OTP's
/// `marshal_allocation_list` (`beam_file.c`) does: at most three entries, each count
/// below `i32::MAX / 3`, and a total, weighted by OTP's 2-word floats and funs, of at
/// most `i32::MAX`. The words returned use DREAM's own float and fun sizes.
fn extract_alloc_words(arg: Option<&Operand>, op: &'static str) -> Result<u32, BeamLoadError> {
    const LIMIT: u64 = i32::MAX as u64;
    let malformed = |detail| BeamLoadError::MalformedOperand { op, detail };
    match arg {
        Some(Operand::U(v)) => u32::try_from(*v).map_err(|_| malformed("heap need above u32")),
        Some(Operand::AllocList(entries)) => {
            if entries.len() > 3 {
                return Err(malformed("allocation list longer than three entries"));
            }
            let (mut otp_total, mut words): (u64, u64) = (0, 0);
            for Alloc { kind, value } in entries {
                // `MAX(FLOAT_SIZE_OBJECT, ERL_FUN_SIZE + 1)` is 3 on a 64-bit emulator.
                if *value > LIMIT / 3 {
                    return Err(malformed("allocation count out of range"));
                }
                let (otp_size, dream_size) = match kind {
                    AllocKind::Words => (1, 1),
                    AllocKind::Floats => (2, 2),
                    AllocKind::Funs => (2, 4),
                };
                otp_total += otp_size * value;
                if otp_total > LIMIT {
                    return Err(malformed("allocation list total out of range"));
                }
                words += dream_size * value;
            }
            u32::try_from(words).map_err(|_| malformed("allocation list total out of range"))
        }
        _ => Err(malformed("expected U or AllocList")),
    }
}

fn y_reg_index(index: u32) -> Result<u16, BeamLoadError> {
    if index >= MAX_Y_REGS {
        return Err(BeamLoadError::RegOutOfRange { kind: "Y", index });
    }
    Ok(index as u16)
}

/// Whether a call operand names `erlang:hibernate/0`.
fn calls_hibernate_0(arg: Option<&Operand>) -> bool {
    matches!(
        arg,
        Some(Operand::ExtFunc { module, function, arity: 0 })
            if module.as_str() == "erlang" && function.as_str() == "hibernate"
    )
}

fn tail_dealloc(arg: Option<&Operand>, op: &'static str) -> Result<u16, BeamLoadError> {
    u16_field(extract_u32(arg, op, "dealloc")?, op, "dealloc")
}

fn compact_match_unit(unit: u32, op: &'static str) -> Result<u8, BeamLoadError> {
    u8::try_from(unit).map_err(|_| BeamLoadError::ImplementationLimit { op, what: "unit" })
}

/// A 16-bit instruction field, or [`BeamLoadError::ImplementationLimit`] for a value
/// OTP accepts that the field cannot hold.
fn u16_field(value: u32, op: &'static str, what: &'static str) -> Result<u16, BeamLoadError> {
    u16::try_from(value).map_err(|_| BeamLoadError::ImplementationLimit { op, what })
}

/// `items` as operand pairs, or [`BeamLoadError::MalformedOperand`] when one is left
/// over: OTP's loader finds no instruction for an odd-length pair list.
fn operand_pairs<'a>(
    items: &'a [Operand],
    op: &'static str,
) -> Result<&'a [[Operand; 2]], BeamLoadError> {
    let (pairs, rest) = items.as_chunks::<2>();
    if rest.is_empty() {
        Ok(pairs)
    } else {
        Err(BeamLoadError::MalformedOperand {
            op,
            detail: "odd-length pair list",
        })
    }
}

fn count_bs_match_commands(items: &[Operand]) -> Result<usize, BeamLoadError> {
    if items.is_empty() {
        return Ok(1);
    }
    let mut count = 0usize;
    let mut i = 0usize;
    while i < items.len() {
        let Some(Operand::Atom(Some(sel))) = items.get(i) else {
            return Err(BeamLoadError::MalformedOperand {
                op: "bs_match",
                detail: "expected atom command selector",
            });
        };
        let step = match sel.as_str() {
            "ensure_at_least" => 3,
            "ensure_exactly" | "skip" => 2,
            "integer" | "binary" => 6,
            // One admission rule with the lowering pass: selectors it refuses
            // (the standalone UTF operations) are refused here too.
            "=:=" | "get_tail" => 4,
            _ => {
                return Err(BeamLoadError::MalformedOperand {
                    op: "bs_match",
                    detail: "unknown bs_match command selector",
                });
            }
        };
        if i + step > items.len() {
            return Err(BeamLoadError::MalformedOperand {
                op: "bs_match",
                detail: "truncated bs_match command list",
            });
        }
        i += step;
        count += 1;
    }
    Ok(count)
}

/// Drops each later case of a repeated key, keeping the first (the order a chain of tests
/// would try them in).
fn keep_first_key<K: Copy + Eq + core::hash::Hash>(pairs: &mut Vec<(K, u32)>) {
    let mut seen = std::collections::HashSet::with_capacity(pairs.len());
    pairs.retain(|&(key, _)| seen.insert(key));
}

/// Drops each earlier case of a repeated key, keeping the last (the order a table
/// filled slot by slot ends up with).
fn keep_last_key<K: Copy + Eq + core::hash::Hash>(pairs: &mut Vec<(K, u32)>) {
    let mut seen = std::collections::HashSet::with_capacity(pairs.len());
    let mut kept: Vec<_> = pairs
        .iter()
        .rev()
        .copied()
        .filter(|&(key, _)| seen.insert(key))
        .collect();
    kept.reverse();
    *pairs = kept;
}

/// Whether the pinned OTP builds a dense jump table for these `select_val` cases
/// (`use_jump_tab` in `predicates.tab`, with the JIT's minimum of six cases): only
/// small-integer keys, and a key range no wider than twice the case count. Repeated
/// keys count as cases, as they do in OTP.
fn otp_uses_jump_table(pairs: &[(RawWord, u32)]) -> bool {
    const MIN_CASES: usize = 6;
    if pairs.len() < MIN_CASES {
        return false;
    }
    let Some(smalls) = pairs
        .iter()
        .map(|(k, _)| k.as_small())
        .collect::<Option<Vec<i64>>>()
    else {
        return false;
    };
    let (Some(&min), Some(&max)) = (smalls.iter().min(), smalls.iter().max()) else {
        return false;
    };
    i128::from(max) - i128::from(min) <= 2 * pairs.len() as i128
}

fn parse_bs_flags_bits(arg: Option<&Operand>, op: &'static str) -> Result<u8, BeamLoadError> {
    let mut bits_out: u8 = 0;
    match arg {
        Some(Operand::Atom(None)) => {}
        Some(Operand::U(bits)) => {
            bits_out = (*bits & 0x1F) as u8;
        }
        Some(Operand::Literal { value, .. }) => {
            bits_out = literal_flag_bits(value).ok_or(BeamLoadError::MalformedOperand {
                op,
                detail: "bs_flags literal is not a proper list of known flags",
            })?;
        }
        _ => {
            return Err(BeamLoadError::MalformedOperand {
                op,
                detail: "expected bs_flags list, nil, or U",
            });
        }
    }
    Ok(bits_out)
}

/// The bits of a literal flag list: the names `beam_asm:flag_to_bit/1` maps (and the two
/// legacy ones the interpreter still decodes), with `{anno, _}` marks adding none.
fn literal_flag_bits(value: &Term) -> Option<u8> {
    let Term::List { elements, tail } = value else {
        return matches!(value, Term::Nil).then_some(0);
    };
    if !matches!(**tail, Term::Nil) {
        return None;
    }
    elements.iter().try_fold(0u8, |bits, elem| match elem {
        Term::Atom(a) => Some(
            bits | match a.as_str() {
                "aligned" => BSF_ALIGNED,
                "little" => BSF_LITTLE,
                "signed" => BSF_SIGNED,
                "exact" => BSF_EXACT,
                "native" => BSF_NATIVE,
                "big" | "unsigned" => 0,
                _ => return None,
            },
        ),
        Term::Tuple(mark) if matches!(mark.as_slice(), [Term::Atom(a), _] if a.as_str() == "anno") => {
            Some(bits)
        }
        _ => None,
    })
}

fn parse_bs_flags(arg: Option<&Operand>, op: &'static str) -> Result<(bool, bool), BeamLoadError> {
    let bits = parse_bs_flags_bits(arg, op)?;
    let little =
        (bits & BSF_LITTLE) != 0 || ((bits & BSF_NATIVE) != 0 && cfg!(target_endian = "little"));
    let signed = (bits & BSF_SIGNED) != 0;
    Ok((signed, little))
}

fn try_extract_u64(arg: Option<&Operand>) -> Option<u64> {
    match arg {
        Some(Operand::U(u)) => Some(*u),
        Some(Operand::Integer(v)) if *v >= 0 => Some(*v as u64),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use erly_beam::disasm::Opcode as BeamOpcode;
    use std::process::Command;

    #[test]
    fn default_erlang_line_index_ignores_cinf_source_path() {
        // OTP's runtime loader (`beamfile_read_lines`) resolves `Line` wire
        // index 0 (`LineFile::Source`) to `{module}.erl`, never to the compile
        // host's `CInf` `source` path.
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src/nested");
        std::fs::create_dir_all(&src_dir).unwrap();
        let erl_path = src_dir.join("cinf_source_probe.erl");
        std::fs::write(
            &erl_path,
            "-module(cinf_source_probe).\n-export([f/0]).\nf() -> ok.\n",
        )
        .unwrap();
        let otp = dreamvm_test_toolchain::OtpInstallation::discover().expect("pinned OTP");
        let out = Command::new(otp.executable("erlc").expect("erlc"))
            .current_dir(&src_dir)
            .arg("+no_debug_info")
            .arg("cinf_source_probe.erl")
            .env("ERL_CRASH_DUMP", "/dev/null")
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run erlc");
        assert!(
            out.status.success(),
            "erlc failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let beam = std::fs::read(src_dir.join("cinf_source_probe.beam")).unwrap();

        let parsed = ParsedBeam::parse_executable(&beam).unwrap();
        let lt = parsed.lines().transpose().unwrap().expect("Line chunk");
        assert!(lt.files.is_empty(), "fname_table must be empty");

        let atoms = AtomTable::with_bootstrap();
        let module = load_beam_module(&beam, &atoms).unwrap();
        let files: Vec<&str> = module
            .line_files
            .iter()
            .filter_map(|file| core::str::from_utf8(file).ok())
            .collect();
        assert_eq!(
            files,
            vec!["cinf_source_probe.erl"],
            "wire index 0 must resolve to `{{module}}.erl` rather than `CInf`"
        );
    }

    fn instruction(name: &'static str, args: Vec<Operand>) -> DisasmInsn {
        DisasmInsn {
            op: BeamOpcode {
                num: 0,
                name,
                arity: args.len() as u8,
                deprecated: false,
            },
            args,
            location: None,
        }
    }

    #[test]
    fn destination_y_register_respects_otp_index_limit() {
        assert_eq!(
            LowerCtx::unwrap_reg(&Operand::YReg(1023), "move")
                .unwrap()
                .index(),
            1023
        );
        for index in [1024, 32768] {
            assert!(matches!(
                LowerCtx::unwrap_reg(&Operand::YReg(index), "move"),
                Err(BeamLoadError::RegOutOfRange { kind: "Y", index: actual }) if actual == index
            ));
        }
    }

    #[test]
    fn tail_frame_count_must_fit_before_sizing_or_lowering() {
        let atoms = AtomTable::with_bootstrap();
        let labels = HashMap::from([(1, 0)]);
        let mut ctx = LowerCtx::new(0, &atoms, &labels);
        for (name, args) in [
            (
                "call_last",
                vec![Operand::U(0), Operand::Label(1), Operand::U(65536)],
            ),
            (
                "call_ext_last",
                vec![
                    Operand::U(0),
                    Operand::ExtFunc {
                        module: erly_symbols::Atom::from_utf8(b"erlang").unwrap(),
                        function: erly_symbols::Atom::from_utf8(b"self").unwrap(),
                        arity: 0,
                    },
                    Operand::U(65536),
                ],
            ),
            ("apply_last", vec![Operand::U(0), Operand::U(65536)]),
        ] {
            let insn = instruction(name, args);
            assert!(matches!(
                insn_word_count(&insn, LoadOptions::default(), false),
                Err(BeamLoadError::ImplementationLimit { op, what: "dealloc" }) if op == name
            ));
            assert!(matches!(
                ctx.lower_one(&insn, 0, None),
                Err(BeamLoadError::ImplementationLimit { op, what: "dealloc" }) if op == name
            ));
        }
    }

    #[test]
    fn nif_start_keeps_its_own_function_index() {
        let atoms = AtomTable::with_bootstrap();
        let labels = HashMap::new();
        let mut ctx = LowerCtx::new(0, &atoms, &labels);
        let insn = instruction("nif_start", Vec::new());
        assert!(ctx.lower_one(&insn, u32::from(u16::MAX), None).is_ok());
        assert!(matches!(
            ctx.lower_one(&insn, u32::from(u16::MAX) + 1, None),
            Err(BeamLoadError::ImplementationLimit {
                op: "nif_start",
                what: "function index"
            })
        ));
    }

    #[test]
    fn gc_bif_live_counts_above_the_field_range_saturate() {
        let atoms = AtomTable::with_bootstrap();
        let labels = HashMap::from([(1, 8)]);
        let mut ctx = LowerCtx::new(0, &atoms, &labels);
        let insn = instruction(
            "gc_bif1",
            vec![
                Operand::Label(1),
                Operand::U(257),
                Operand::ExtFunc {
                    module: erly_symbols::Atom::from_utf8(b"erlang").unwrap(),
                    function: erly_symbols::Atom::from_utf8(b"abs").unwrap(),
                    arity: 1,
                },
                Operand::XReg(0),
                Operand::XReg(1),
            ],
        );
        ctx.lower_one(&insn, 0, None).unwrap();
        assert_eq!(
            ctx.bif_sites[0].live, 255,
            "live 257 saturates to the field maximum instead of wrapping to 1"
        );
    }

    #[test]
    fn update_record_rejects_non_unsigned_size_and_out_of_range_offsets() {
        let atoms = AtomTable::with_bootstrap();
        let labels = HashMap::new();
        let update_record = |size: Operand, offsets: &[u32]| {
            let mut ctx = LowerCtx::new(0, &atoms, &labels);
            let items = offsets
                .iter()
                .flat_map(|&off| [Operand::U(u64::from(off)), Operand::XReg(2)])
                .collect();
            ctx.lower_one(
                &instruction(
                    "update_record",
                    vec![
                        Operand::Atom(Some(erly_symbols::Atom::from_utf8(b"reuse").unwrap())),
                        size,
                        Operand::XReg(0),
                        Operand::XReg(1),
                        Operand::List(items),
                    ],
                ),
                0,
                None,
            )
        };
        // `Size` is typed `u` per OTP's `genop.tab`: an atom is malformed.
        assert!(matches!(
            update_record(
                Operand::Atom(Some(erly_symbols::Atom::from_utf8(b"two").unwrap())),
                &[1]
            ),
            Err(BeamLoadError::MalformedOperand { detail: "size", .. })
        ));
        // Every update offset must name a field of a `Size`-tuple.
        assert!(matches!(
            update_record(Operand::U(2), &[0]),
            Err(BeamLoadError::MalformedOperand { .. })
        ));
        assert!(matches!(
            update_record(Operand::U(2), &[3]),
            Err(BeamLoadError::MalformedOperand { .. })
        ));
        assert!(update_record(Operand::U(2), &[1, 2]).is_ok());
    }

    #[test]
    fn bs_match_sizing_and_lowering_admit_the_same_selectors() {
        let atoms = AtomTable::with_bootstrap();
        let labels = HashMap::from([(1, 8)]);
        for sel in ["utf8", "utf16", "utf32"] {
            // The sizing pass refuses the standalone UTF selectors exactly
            // like the lowering pass, instead of accepting a shape no
            // instruction can lower.
            let counted = count_bs_match_commands(&[Operand::Atom(Some(
                erly_symbols::Atom::from_utf8(sel.as_bytes()).unwrap(),
            ))]);
            assert!(
                matches!(&counted,
                    Err(BeamLoadError::MalformedOperand { detail, .. })
                        if *detail == "unknown bs_match command selector"
                ),
                "sizing pass must refuse {sel} like the lowering pass: {counted:?}"
            );
            let mut ctx = LowerCtx::new(0, &atoms, &labels);
            let lowered = ctx.lower_bs_match_list(
                NO_FAIL_PC,
                Op16::x_reg(0),
                &[Operand::Atom(Some(
                    erly_symbols::Atom::from_utf8(sel.as_bytes()).unwrap(),
                ))],
            );
            assert!(
                matches!(lowered,
                    Err(BeamLoadError::MalformedOperand { detail, .. })
                        if detail == "unsupported bs_match command"
                ),
                "lowering pass must refuse {sel}: {lowered:?}"
            );
        }
    }

    #[test]
    fn bs_start_match_fall_labels_reject_the_reserved_pc24_sentinels() {
        let atoms = AtomTable::with_bootstrap();
        let start_match = |labels: &HashMap<u32, u32>| {
            let mut ctx = LowerCtx::new(0, &atoms, labels);
            let insn = instruction(
                "bs_start_match4",
                vec![
                    Operand::Label(1),
                    Operand::U(1),
                    Operand::XReg(0),
                    Operand::XReg(1),
                ],
            );
            ctx.lower_one(&insn, 0, None)
        };
        // The two top pc24 values are the `no_fail`/`resume` sentinels: a label
        // at or above the lower one (or past the 24-bit field) must fail the
        // load instead of aliasing a sentinel or truncating.
        for pc in [
            BS_START_PC24_RESUME,
            BS_START_PC24_NO_FAIL,
            BS_START_PC24_NO_FAIL + 1,
        ] {
            let labels = HashMap::from([(1, pc)]);
            assert!(
                matches!(start_match(&labels), Err(BeamLoadError::PcOverflow)),
                "label pc {pc:#010x} must reject, not alias a reserved pc24 sentinel"
            );
        }
        let labels = HashMap::from([(1, BS_START_PC24_RESUME - 1)]);
        assert!(start_match(&labels).is_ok());
    }

    fn atom_op(name: &str) -> Operand {
        Operand::Atom(Some(
            erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap(),
        ))
    }

    /// Lowers `select_val` over `(key, label)` cases whose label `n` sits at pc `n * 10`.
    fn select_val_table(keys: &[(i64, u32)]) -> JumpTableDesc {
        let atoms = AtomTable::with_bootstrap();
        let labels: HashMap<u32, u32> = (0..=20).map(|n| (n, n * 10)).collect();
        let mut ctx = LowerCtx::new(0, &atoms, &labels);
        let cases = keys
            .iter()
            .flat_map(|&(key, lbl)| [Operand::Integer(key), Operand::Label(lbl)])
            .collect();
        let insn = instruction(
            "select_val",
            vec![Operand::XReg(0), Operand::Label(9), Operand::List(cases)],
        );
        ctx.lower_one(&insn, 0, None).unwrap();
        ctx.jump_tables.pop().expect("one table")
    }

    #[test]
    fn select_val_repeated_keys_follow_the_pinned_otp_table_choice() {
        // Dense: OTP fills its jump table in order, so the last case of a key wins
        // (checked against OTP 29.1.2: keys 1, 2, 3, 1, 4, 2 select cases 4, 6, 3, 5).
        let JumpTableDesc::DenseInt {
            min_val, targets, ..
        } = select_val_table(&[(1, 1), (2, 2), (3, 3), (1, 4), (4, 5), (2, 6)])
        else {
            panic!("expected a dense table");
        };
        assert_eq!(min_val, 1);
        assert_eq!(&*targets, &[40, 60, 30, 50]);
        // Under OTP's six-case minimum the first case wins, though the table is dense.
        let JumpTableDesc::DenseInt { targets, .. } =
            select_val_table(&[(1, 1), (2, 2), (3, 3), (1, 4), (4, 5)])
        else {
            panic!("expected a dense table");
        };
        assert_eq!(&*targets, &[10, 20, 30, 50]);
        // Sparse: sorted keys, one entry per key, first case wins.
        let JumpTableDesc::SortedWord { keys, targets, .. } =
            select_val_table(&[(1000, 1), (5, 2), (1000, 3), (70_000, 4), (5, 5)])
        else {
            panic!("expected a sorted table");
        };
        assert_eq!(keys.len(), 3);
        let at = |k: i64| keys.iter().position(|w| w.as_small() == Some(k)).unwrap();
        assert_eq!(targets[at(1000)], 10);
        assert_eq!(targets[at(5)], 20);
        assert_eq!(targets[at(70_000)], 40);
    }

    #[test]
    fn select_tuple_arity_keeps_the_first_case_of_a_repeated_arity() {
        let atoms = AtomTable::with_bootstrap();
        let labels: HashMap<u32, u32> = (0..=20).map(|n| (n, n * 10)).collect();
        let mut ctx = LowerCtx::new(0, &atoms, &labels);
        let cases = [(2, 1), (3, 2), (2, 3)]
            .into_iter()
            .flat_map(|(arity, lbl)| [Operand::U(arity), Operand::Label(lbl)])
            .collect();
        let insn = instruction(
            "select_tuple_arity",
            vec![Operand::XReg(0), Operand::Label(9), Operand::List(cases)],
        );
        ctx.lower_one(&insn, 0, None).unwrap();
        let Some(JumpTableDesc::TupleArity {
            arities, targets, ..
        }) = ctx.jump_tables.pop()
        else {
            panic!("expected a tuple-arity table");
        };
        assert_eq!(arities.len(), 2);
        let at = |a: u32| arities.iter().position(|&x| x == a).unwrap();
        assert_eq!(targets[at(2)], 10);
        assert_eq!(targets[at(3)], 20);
    }

    #[test]
    fn is_record_accessible_requires_an_atom_scope() {
        let atoms = AtomTable::with_bootstrap();
        let labels = HashMap::from([(1, 8)]);
        let lower = |scope: Option<Operand>| {
            let mut ctx = LowerCtx::new(0, &atoms, &labels);
            let mut args = vec![Operand::Label(1), Operand::XReg(0)];
            args.extend(scope);
            ctx.lower_one(&instruction("is_record_accessible", args), 0, None)
                .map(|()| match ctx.native_record_ops.pop() {
                    Some(NativeRecordOp::IsAccessible { external_only, .. }) => external_only,
                    _ => panic!("expected an accessibility test"),
                })
        };
        assert!(lower(Some(atom_op("external"))).unwrap());
        assert!(!lower(Some(atom_op("auto_local"))).unwrap());
        for scope in [None, Some(Operand::U(0)), Some(Operand::Atom(None))] {
            assert!(
                matches!(lower(scope), Err(BeamLoadError::MalformedOperand { .. })),
                "a scope that is not an atom must fail the load"
            );
        }
    }

    #[test]
    fn bs_flag_literals_must_be_proper_lists_of_known_flags() {
        use erly_etf::Term;
        let flags = |elements: Vec<Term>, tail: Term| Operand::Literal {
            index: erly_beam::disasm::LiteralIndex::new(0),
            value: Term::List {
                elements,
                tail: Box::new(tail),
            },
        };
        let atom = |name: &str| Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap());
        let bits = |arg: Operand| parse_bs_flags_bits(Some(&arg), "bs_get_integer2");
        assert_eq!(
            bits(flags(vec![atom("little"), atom("signed")], Term::Nil)).unwrap(),
            BSF_LITTLE | BSF_SIGNED
        );
        assert_eq!(
            bits(flags(
                vec![atom("big"), Term::Tuple(vec![atom("anno"), Term::Nil])],
                Term::Nil
            ))
            .unwrap(),
            0
        );
        for bad in [
            flags(vec![atom("little"), atom("sideways")], Term::Nil),
            flags(vec![Term::SmallInteger(4)], Term::Nil),
            flags(vec![atom("little")], atom("signed")),
            Operand::Literal {
                index: erly_beam::disasm::LiteralIndex::new(0),
                value: Term::Binary(vec![1]),
            },
        ] {
            assert!(
                matches!(bits(bad), Err(BeamLoadError::MalformedOperand { .. })),
                "an unsupported flag shape must be rejected, not truncated to a valid prefix"
            );
        }
    }

    #[test]
    fn put_map_assoc_prebuilds_a_key_tuple_only_for_distinct_literal_keys() {
        let atoms = AtomTable::with_bootstrap();
        let labels = HashMap::new();
        let key_tuple = |keys: &[&str]| {
            let mut ctx = LowerCtx::new(0, &atoms, &labels);
            let pairs = keys
                .iter()
                .flat_map(|k| [atom_op(k), Operand::XReg(1)])
                .collect();
            let insn = instruction(
                "put_map_assoc",
                vec![
                    Operand::Label(0),
                    Operand::XReg(0),
                    Operand::XReg(2),
                    Operand::U(1),
                    Operand::List(pairs),
                ],
            );
            ctx.lower_one(&insn, 0, None).unwrap();
            ctx.map_ops.pop().expect("map op").literal_key_tuple
        };
        assert!(key_tuple(&["b", "a"]).is_some());
        assert!(key_tuple(&["a", "b", "a"]).is_none());
    }
}
