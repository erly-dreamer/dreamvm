//! IR lowering pass: `ModuleRepr` -> `DreamModule`.
//!
//! Walks the decoded `erly_beam_disasm::Function` list from a `ModuleRepr`,
//! maps each opcode to its `Instruction` variant, validates operand shapes,
//! and builds the flat instruction vector plus the `Label -> offset` table.

use dreamvm_loader::ModuleRepr;
use dreamvm_term::{AtomIndex, BifRef, BifResolver, OffHeapTerm, Term};
use erly_beam_disasm::{Lambda, Opcode, Operand as DisasmOperand};
use erly_symbols::Atom;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    AtomLowerer, BreakpointLineTable, BsConstructSegment, BsFieldFlags, BsMatchCommand,
    BsStartMode, CanonicalLocalFunProjection, DreamModule, ExtFunc, FReg, FunctionIr, Instruction,
    IrError, Label, LabelOffsets, LineMap, LocalFunDeclaration, LocalFunDeclarationError,
    LocalFunDeclarations, LoweringProvenance, MakeFun3Args, ModuleMetadata, Operand, OperandRole,
    OperandTypeFacts, RecordDef, RecordFieldDef, Register, project_fact, term_nil,
};

#[derive(Debug)]
struct ValidatedLocalFunPlan<'a> {
    source: &'a [Lambda],
    target_functions: Vec<usize>,
    canonical: Vec<CanonicalLocalFunProjection>,
    rows: Vec<LocalFunDeclaration>,
}

struct LocalFunLoweringContext<'a> {
    source: &'a [Lambda],
    declarations: &'a LocalFunDeclarations,
    new_uniq: Option<[u8; 16]>,
}

impl<'a> ValidatedLocalFunPlan<'a> {
    fn validate(module: &'a ModuleRepr) -> Result<Self, IrError> {
        let mut canonical_lookup: FxHashMap<(u32, u32), usize> = FxHashMap::default();
        canonical_lookup
            .try_reserve(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;
        let mut canonical: Vec<CanonicalLocalFunProjection> = Vec::new();
        canonical
            .try_reserve_exact(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;
        let mut target_functions = Vec::new();
        target_functions
            .try_reserve_exact(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;
        let mut rows = Vec::new();
        rows.try_reserve_exact(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;

        if module.lambdas.is_empty() {
            return Ok(Self {
                source: &module.lambdas,
                target_functions,
                canonical,
                rows,
            });
        }

        let mut requested_labels = FxHashSet::default();
        requested_labels
            .try_reserve(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;
        requested_labels.extend(module.lambdas.iter().map(|lambda| lambda.label));
        let mut label_owners = FxHashMap::default();
        label_owners
            .try_reserve(requested_labels.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;
        for (function_index, function) in module.functions.iter().enumerate() {
            for instruction in &function.instructions {
                let [DisasmOperand::U(raw_label)] = instruction.args.as_slice() else {
                    continue;
                };
                if instruction.op.name != "label" {
                    continue;
                }
                let label = u32::try_from(*raw_label)
                    .map_err(|_| IrError::LabelNumberOutOfRange { label: *raw_label })?;
                if !requested_labels.contains(&label) {
                    continue;
                }
                if label_owners.insert(label, function_index).is_some() {
                    return Err(IrError::AmbiguousLabelOwner { label });
                }
            }
        }
        let mut target_labels = FxHashSet::default();
        target_labels
            .try_reserve(module.lambdas.len())
            .map_err(|_| IrError::LocalFunDeclarationStorage)?;

        for (ordinal, lambda) in module.lambdas.iter().enumerate() {
            let invalid = |reason| IrError::InvalidLocalFunDeclaration {
                row: ordinal,
                reason,
            };
            if lambda.module != module.name {
                return Err(invalid(LocalFunDeclarationError::ModuleMismatch));
            }
            i32::try_from(lambda.old_index)
                .map_err(|_| invalid(LocalFunDeclarationError::LegacyIndexOverflow))?;
            let ordinal_u32 = u32::try_from(ordinal)
                .map_err(|_| invalid(LocalFunDeclarationError::LegacyIndexOverflow))?;
            if lambda.old_index != ordinal_u32 {
                return Err(invalid(LocalFunDeclarationError::TablePositionMismatch));
            }
            let callable_arity = lambda
                .arity
                .checked_sub(lambda.num_free)
                .ok_or_else(|| invalid(LocalFunDeclarationError::FreeArityExceedsTotal))?;
            u8::try_from(callable_arity)
                .map_err(|_| invalid(LocalFunDeclarationError::CallableArityOverflow))?;
            let target_function = label_owners
                .get(&lambda.label)
                .copied()
                .ok_or_else(|| invalid(LocalFunDeclarationError::MissingTarget))?;
            if !target_labels.insert(lambda.label) {
                return Err(invalid(LocalFunDeclarationError::DuplicateTarget));
            }
            target_functions.push(target_function);

            if let Some(&projection_index) = canonical_lookup.get(&(lambda.index, callable_arity)) {
                canonical[projection_index].last_ordinal = ordinal;
            } else {
                canonical_lookup.insert((lambda.index, callable_arity), canonical.len());
                canonical.push(CanonicalLocalFunProjection {
                    key: (lambda.index, callable_arity),
                    first_ordinal: ordinal,
                    last_ordinal: ordinal,
                });
            }
        }

        canonical.sort_unstable_by_key(|projection| projection.key);

        Ok(Self {
            source: &module.lambdas,
            target_functions,
            canonical,
            rows,
        })
    }

    fn lower(
        self,
        functions: &[erly_beam_disasm::Function],
        atom_table: &impl AtomLowerer,
    ) -> Result<LocalFunDeclarations, IrError> {
        let mut rows = self.rows;
        for (ordinal, lambda) in self.source.iter().enumerate() {
            let target = &functions[self.target_functions[ordinal]];
            rows.push(LocalFunDeclaration {
                declared_function: atom_table.try_lower_atom(&lambda.function)?,
                function: atom_table.try_lower_atom(&target.name)?,
                total_arity: lambda.arity,
                callable_arity: lambda.arity - lambda.num_free,
                fun_label: lambda.label,
                index: lambda.index,
                old_index: i32::try_from(lambda.old_index)
                    .expect("complete FunT validation proves signed old_index"),
                num_free: lambda.num_free,
                old_uniq: lambda.old_uniq,
            });
        }
        Ok(LocalFunDeclarations {
            rows,
            canonical: self.canonical,
        })
    }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Lower a loaded [`ModuleRepr`] into a [`DreamModule`].
///
/// Walks the already-decoded instruction list in `module.functions`, maps
/// each `erly_beam_disasm::Instruction` to a DREAM `Instruction` variant,
/// validates operand shapes, and assembles the flat instruction vector with
/// a `Label -> offset` index.
///
/// `bif_resolver` is called for every BIF MFA encountered in the bytecode
/// (gc_bif1/2, bif1/2). An unrecognised MFA returns
/// [`IrError::UnknownBif`]. The canonical implementor is
/// `dreamvm_bif_erlang::BifTable`.
///
/// # Errors
///
/// - [`IrError::UnsupportedOpcode`] for an opcode with no complete DREAM
///   lowering.
/// - [`IrError::OperandMismatch`] when an operand list has the wrong shape
///   (wrong count, wrong tag, or out-of-range value).
/// - [`IrError::UnknownBif`] for a BIF MFA the resolver does not recognise.
/// - [`IrError::LabelOutOfRange`] if any instruction refers to a label that
///   was not defined in the module.
/// - [`IrError::AtomLowering`] if an atom cannot be interned.
/// - [`IrError::Disasm`] for a disassembler failure.
/// - [`IrError::ChunkDecode`] for malformed module-level ETF metadata.
pub fn lower(
    module: &ModuleRepr,
    atom_table: &impl AtomLowerer,
    bif_resolver: &impl BifResolver,
) -> Result<DreamModule, IrError> {
    // Validate and allocate the complete declaration projection before the
    // first atom-table mutation or executable-instruction publication.
    let local_fun_plan = ValidatedLocalFunPlan::validate(module)?;
    // A module's literal cons chains are owned by the `DreamModule`, which no
    // process collector traces, so they must use the off-heap RAII form rather
    // than a process's collectable young region. Lowering can run inside a
    // process slot (an autoload triggered mid-execution -- code_server's
    // `code:load_binary` runs in the code_server process), which installs that
    // process's arena as `current_arena`; without this guard a literal `[X|Y]`
    // would bump the running process's region and be reclaimed by its next
    // collection, leaving the module's literal table dangling. The scope forces
    // every `Term::cons` below into the off-heap form and restores the prior
    // arena on return. It is inert when the arena feature is disabled.
    let _off_heap = dreamvm_term::OffHeapScope::enter();

    let name: AtomIndex = atom_table.try_lower_atom(&module.name)?;
    let local_funs = local_fun_plan.lower(&module.functions, atom_table)?;
    let local_fun_new_uniq = match module.source_identity {
        dreamvm_loader::BeamSourceIdentity::RawBeam(_) => Some(module.md5),
        dreamvm_loader::BeamSourceIdentity::Synthetic => None,
    };
    let local_fun_context = LocalFunLoweringContext {
        source: &module.lambdas,
        declarations: &local_funs,
        new_uniq: local_fun_new_uniq,
    };

    let mut instructions: Vec<Instruction> = Vec::new();
    let mut label_offsets = LabelOffsets::new();
    let mut functions: Vec<FunctionIr> = Vec::new();
    let mut line_map = LineMap::default();
    let mut breakpoint_lines = BreakpointLineTable::default();
    let mut lowering_provenance = LoweringProvenance::default();
    // Compiler-proven operand types from the `Type` chunk. Populated as a pure
    // overlay alongside the instruction stream; the stream itself is unchanged.
    let mut operand_type_facts = OperandTypeFacts::default();

    // How OTP names a stack frame's `{file, _}` slot, replicated:
    //
    //   * The module's own source -- the `Line` chunk's `LineFile::Source`
    //     entry (wire fname index 0) -- is ALWAYS rendered as the implicit
    //     `<module>.erl`. The C loader builds this name from the module atom
    //     plus a `.erl` suffix (`beam_file.c::beamfile_read_line` -> the
    //     `names[0] = erts_atom_to_string(module, ".erl")` literal) and the
    //     `CInf` `source` path is NEVER consulted for the frame file -- so a
    //     module compiled from `/buildroot/otp/lib/stdlib/src/lists.erl` still
    //     reports `{file, "lists.erl"}`.
    //
    //   * Any OTHER source file -- a `-include`d header or the explicit script
    //     path an escript / absolute-path `erlc` build records as a NAMED entry
    //     (`LineFile::Named`, wire fname index >= 1) -- is rendered VERBATIM
    //     from the `Line` chunk's fname literal (`erts_build_mfa_item` emits
    //     `fname_ptr[file]` unchanged, `utils.c:3435`). So an escript whose
    //     header line carries `/tmp/foo.escript` reports
    //     `{file, "/tmp/foo.escript"}`, directory component intact.
    //
    // `erly-beam-disasm` flattens both into `instr.location.file`: a
    // `LineFile::Source` resolves to the `CInf` `source` string (empty for a
    // `+deterministic` build whose `source` key was stripped), a
    // `LineFile::Named` to the verbatim `Line`-chunk file string. The verbatim
    // named strings are exactly `line_table.files`; any resolved file NOT in
    // that set is the module's own source and must collapse to `<module>.erl`
    // (regardless of whether the `CInf` source was a full path, a basename, or
    // empty). [`resolve_frame_file`] applies that rule.
    let module_source_default = format!("{}.erl", module.name.as_str());
    let named_files: std::collections::HashSet<&str> = module
        .line_table
        .as_ref()
        .map(|lt| lt.files.iter().map(String::as_str).collect())
        .unwrap_or_default();

    for func in &module.functions {
        // Record per-function metadata. The entry label matches the
        // `erly_beam_disasm::Function::entry` field (the label immediately
        // following `func_info`).
        let entry = Label(func.entry);

        // We need the function's name as an AtomIndex. The name comes from
        // `func_info`'s second operand; we use `func.name` directly here
        // since `erly-beam-disasm` already resolved it.
        let func_name_idx = atom_table.try_lower_atom(&func.name)?;

        functions.push(FunctionIr {
            name: func_name_idx,
            arity: func.arity,
            entry,
        });

        // Record where this function's lowered instructions begin so the
        // `-nifs([...])` BIF-intercept rewrite below can locate the
        // `NifStart` marker without re-scanning the whole module.
        let func_start = instructions.len();

        // Lower each instruction in this function body.
        // `lower_instruction` may emit 0, 1, or 2 IR instructions for a
        // single bytecode instruction (e.g. call_last emits Deallocate +
        // CallOnly; int_code_end emits nothing).
        for instr in &func.instructions {
            let before = instructions.len();
            lower_instruction_into(
                instr,
                atom_table,
                bif_resolver,
                &local_fun_context,
                &mut instructions,
                &mut operand_type_facts,
            )?;
            if matches!(instr.op.name, "call_last" | "call_ext_last") {
                debug_assert_eq!(instructions.len(), before + 2);
                debug_assert!(matches!(
                    instructions[before],
                    Instruction::Deallocate { .. }
                ));
                debug_assert!(matches!(
                    instructions[before + 1],
                    Instruction::CallOnly { .. } | Instruction::CallExtOnly { .. }
                ));
                lowering_provenance.record_atomic_tail_call(before, before + 1);
            }
            // Record label_offsets for any Label instructions emitted.
            // In practice a single bytecode instruction never emits more than
            // one Label, but we walk the range defensively.
            for (i, ir) in instructions.iter().enumerate().skip(before) {
                if let Instruction::Label { n } = ir {
                    label_offsets.insert(Label(*n), i);
                }
            }
            // Record the resolved source location for any `Line` instruction
            // emitted from this bytecode op. `erly-beam-disasm` already
            // resolved the `line` opcode's index against the `Line` chunk
            // (and the `CInf` `source` key for the primary file) into
            // `instr.location`; we index it by the lowered IP so the
            // interpreter can attribute stack frames to a `{file, line}`.
            // A bare `line 0` (the no-location sentinel) carries
            // `location: None` and is skipped, leaving the prior active
            // location in effect (matching OTP, where index 0 means "no
            // location update").
            if let Some(loc) = &instr.location {
                // Resolve the file string the way OTP names a frame's
                // `{file, _}` slot: a `LineFile::Named` (in `named_files`) is
                // used verbatim, anything else (the module's own source, or an
                // empty `+deterministic` source) collapses to `<module>.erl`.
                let file = resolve_frame_file(&loc.file, &named_files, &module_source_default);
                for (i, ir) in instructions.iter().enumerate().skip(before) {
                    if matches!(ir, Instruction::Line { .. }) {
                        line_map.push(i, file, loc.line);
                    }
                }
            }
            // The instrumentation markers (`executable_line`, `debug_line`)
            // carry a `Line`-chunk index in the same operand space as `line`,
            // but `erly-beam-disasm` resolves `instr.location` only for `line`
            // itself. Resolve theirs here so their lowered `Line` instruction
            // lands in the same `LineMap` OTP's loader puts them in, and record
            // the `line`-kind `debug_line` markers as breakpoint sites.
            else if let Some(marker) = instrumentation_marker(instr)
                && let Some((file, line)) = resolve_marker_location(
                    marker.location_index,
                    module.line_table.as_ref(),
                    &named_files,
                    &module_source_default,
                )
            {
                for (i, ir) in instructions.iter().enumerate().skip(before) {
                    if matches!(ir, Instruction::Line { .. }) {
                        line_map.push(i, &file, line);
                    }
                }
                if marker.breakpoint_site {
                    // `functions` already holds this function (pushed above), so
                    // its index is the last one.
                    breakpoint_lines.push((functions.len() - 1) as u32, line);
                }
            }
        }

        // `-nifs([...])` BIF-intercept rewrite.
        //
        // A function declared in a `-nifs([...])` attribute starts with the
        // `nif_start` opcode and its body is the compiler-emitted stub
        // `erlang:nif_error(undef)`. Cross-module `call_ext` already
        // intercepts at the BIF level (see `op_call_ext`), but an
        // intra-module local call (`call`/`call_only`) jumps directly to
        // the function entry, hits the `NifStart` no-op, and runs the
        // stub -- raising `undef` for a function DREAM actually provides
        // natively. Concrete trigger: `prim_tty:init/1` calls local
        // `tty_create(...)` (line 220 of `lib/kernel/src/prim_tty.erl`);
        // without this rewrite the shell boot crashes at `proc_lib:
        // init_fail/3` from `user_drv`'s catch arm.
        //
        // Fix: when the function body's first instruction is `NifStart`
        // and the `(module, function, arity)` triple resolves to a
        // registered BIF, replace `NifStart` with
        // `NifStartBifIntercept { bif, arity }`. The dispatcher then
        // reads the args from x_regs, dispatches the BIF, and
        // tail-returns -- exactly the shape `call_ext` would have taken
        // had this been a cross-module call.
        //
        // If no native BIF is registered for the MFA, the stub runs and
        // surfaces `undef` -- matching the C BEAM behaviour for a
        // `-nifs([...])` function whose NIF failed to load.
        if let Some(first_idx) = first_body_instruction_index(&instructions, func_start)
            && matches!(instructions[first_idx], Instruction::NifStart)
            && let Some(bif_ref) =
                bif_resolver.resolve_nif_intercept(&module.name, &func.name, func.arity)
        {
            instructions[first_idx] = Instruction::NifStartBifIntercept {
                bif: bif_ref,
                arity: func.arity,
            };
        }
    }

    // Post-pass: fuse the fun last-call triples.
    //
    // The C BEAM loader collapses `call_fun Arity | deallocate D | return` into
    // a single `i_call_fun_last Arity D` (and the `call_fun2` analogue) --
    // `erts/emulator/beam/emu/ops.tab`. The fused op is a tail call: it
    // deallocates the frame *before* invoking the fun, so a fun call in tail
    // position grows no stack and leaves no caller frame in the callee's
    // stacktrace. Without it, every polymorphic tail fun call (e.g.
    // `gen:do_for_proc/2`, hence every `gen_server:call` to a named server)
    // accumulates a stale frame -- an O(N) stack on tail-fun loops and an extra
    // frame in `process_info(_, current_stacktrace)` / crash-report client
    // stacktraces vs C BEAM.
    //
    // Length-preserving in-place fusion keeps `label_offsets` / `line_map` /
    // `operand_type_facts` (all keyed by absolute IR index) valid: only index
    // `i` is rewritten; the now-dead
    // `Deallocate` + `Return` at `i+1` / `i+2` are never reached (the tail call
    // transfers control to the fun, which returns through the original caller).
    // Strict adjacency is safe because labels are their own `Instruction::Label`
    // entries -- a label between the ops would break the triple match, exactly
    // as it breaks the C BEAM loader's contiguous-pattern transform.
    fuse_call_fun_last(&mut instructions);

    // Post-pass: verify every label reference resolves.
    check_label_refs(&instructions, &label_offsets)?;

    // Reflection metadata for `erlang:get_module_info`.
    //
    // Exports: OTP's `module_info(exports)` does NOT echo the on-disk ExpT
    // chunk order. `erlang:get_module_info` walks the runtime's funtab
    // (`functions_in_module` in erl_bif_info.c) and the export table built
    // alongside it, so the observable order is the function-definition
    // (code/funtab) order -- identical to `module_info(functions)` for the
    // exported subset. The raw ExpT chunk is in atom-index order, which is
    // neither source order nor a stable sort across OTP versions, so echoing
    // it diverges from C BEAM (e.g. eunit's autoexport test discovery, which
    // runs tests in `module_info(exports)` order). Build the export list by
    // filtering the in-order `functions` list to the exported {name, arity}
    // set, reproducing C BEAM's funtab-order result.
    let exported: std::collections::HashSet<(AtomIndex, u32)> = module
        .exports
        .iter()
        .map(|e| Ok((atom_table.try_lower_atom(&e.name)?, e.arity)))
        .collect::<Result<_, IrError>>()?;
    let exports: Vec<(AtomIndex, u32)> = functions
        .iter()
        .map(|f| (f.name.clone(), f.arity))
        .filter(|key| exported.contains(key))
        .collect();
    let imports = module
        .imports
        .iter()
        .map(|import| {
            Ok((
                atom_table.try_lower_atom(&import.module)?,
                atom_table.try_lower_atom(&import.name)?,
                import.arity,
            ))
        })
        .collect::<Result<Vec<_>, IrError>>()?;

    // Attributes / compile info: lower the ETF blob to a dreamvm_term::Term
    // once at load time so the runtime returns it verbatim. Chunk-level
    // literals have no owning opcode, so we use the `Chunk` context which
    // wraps unsupported-variant failures as `IrError::ChunkDecode`.
    let attributes = match &module.attributes {
        Some(t) => Some(OffHeapTerm::detach(&convert_etf_to_term(
            LiteralContext::Chunk("attributes"),
            t,
            atom_table,
        )?)),
        None => None,
    };
    let compile = match &module.compile_info {
        Some(t) => Some(OffHeapTerm::detach(&convert_etf_to_term(
            LiteralContext::Chunk("compile_info"),
            t,
            atom_table,
        )?)),
        None => None,
    };

    let metadata = ModuleMetadata {
        source_identity: module.source_identity,
        synthetic_generation: crate::SyntheticModuleGeneration::for_source_identity(
            module.source_identity,
        ),
        exports,
        attributes,
        compile,
        md5: module.md5,
        local_funs,
    };

    // Native-record definitions ("Recs" chunk). Defaults are converted here
    // under the `OffHeapScope` guard above, so each default `Term` is the
    // immortal off-heap form -- safe to store in the module (VM-owned,
    // process-independent) and to share into a process-heap record instance at
    // creation without a process GC ever freeing it (arc-A discipline).
    let records = lower_record_defs(&module.records, atom_table)?;
    let (select_val_index_slots, select_val_indices) =
        crate::build_select_val_indices(&instructions);

    // The JIT trusts these compiler-proven operand types to elide runtime tag /
    // overflow guards, so DREAM keeps facts only from Type-chunk versions whose
    // semantics it knows. OTP structurally validates and trusts v3/v4 but
    // discards v2 wholesale (`init_fallback_type_table`); an unknown/absent
    // version -- or the `DREAM_JIT_NO_TYPE_FACTS` kill-switch -- degrades to an
    // empty table. Gating here, at the table's sole producer, makes "trusted"
    // a structural invariant: every downstream JIT consumer sees only facts it
    // may trust, with no per-consumer version check, and an untrusted module is
    // byte-identical to one with no `Type` chunk (guards do their job).
    let operand_type_facts = if type_chunk_version_trusted(module.type_chunk_version) {
        operand_type_facts
    } else {
        OperandTypeFacts::default()
    };

    Ok(DreamModule {
        name,
        imports,
        functions,
        instructions,
        select_val_index_slots,
        select_val_indices,
        label_offsets,
        metadata,
        line_map,
        breakpoint_lines,
        operand_type_facts,
        lowering_provenance,
        function_index: std::sync::OnceLock::new(),
        exported_function_index: std::sync::OnceLock::new(),
        entry_ip_index: std::sync::OnceLock::new(),
        export_call_cache: std::sync::OnceLock::new(),
        jit_skip: std::sync::OnceLock::new(),
        records,
    })
}

/// Whether the compiler-proven operand types decoded from a `Type` chunk of
/// this `version` may be used for JIT guard and overflow elision.
///
/// Mirrors OTP's own posture: OTP structurally validates and trusts the v3
/// (OTP 27/28) and v4 (OTP 29) chunk formats, but discards the older v2 (OTP
/// 26) format wholesale and never relies on it. `None` (no chunk, or a
/// version this build never saw) is likewise untrusted. Trust is deliberately
/// conservative: an untrusted module keeps no facts and every JIT consumer
/// falls back to its runtime guard, so a version we do not understand
/// degrades to slower-but-correct, never to a wrong elision.
///
/// `DREAM_JIT_NO_TYPE_FACTS` (any value) forces the untrusted path regardless
/// of version. This provides a diagnostic and measurement control. It is read
/// once per module load, not per operand.
pub(crate) fn type_chunk_version_trusted(version: Option<u32>) -> bool {
    if std::env::var_os("DREAM_JIT_NO_TYPE_FACTS").is_some() {
        return false;
    }
    // v3 = OTP 27/28, v4 = OTP 29. See `erly_beam_disasm` VERSION_27 / VERSION_29.
    matches!(version, Some(3) | Some(4))
}

/// Lower the loader's raw `"Recs"` definitions into [`RecordDef`]s, interning
/// atoms and converting each default literal to a `dreamvm_term::Term`.
fn lower_record_defs(
    raw: &[dreamvm_loader::RawRecordDef],
    atom_table: &impl AtomLowerer,
) -> Result<Vec<RecordDef>, IrError> {
    let mut out = Vec::with_capacity(raw.len());
    for def in raw {
        let name = atom_table.try_lower_atom(&def.name)?;
        let mut fields = Vec::with_capacity(def.fields.len());
        for field in &def.fields {
            let field_name = atom_table.try_lower_atom(&field.name)?;
            let default = match &field.default {
                Some(etf) => Some(OffHeapTerm::detach(&convert_etf_to_term(
                    LiteralContext::Chunk("Recs"),
                    etf,
                    atom_table,
                )?)),
                None => None,
            };
            fields.push(RecordFieldDef {
                name: field_name,
                default,
            });
        }
        out.push(RecordDef {
            name,
            is_exported: def.is_exported,
            fields,
        });
    }
    Ok(out)
}

/// Resolve a line-table file string to the value OTP names in a stacktrace
/// `{file, _}` slot.
///
/// `resolved` is what `erly-beam-disasm` produced for the line: the `CInf`
/// `source` for a `LineFile::Source` entry (empty for a `+deterministic`
/// build), or the `Line` chunk's own file string for a `LineFile::Named`
/// (header / `-include`d / escript) entry. `named_files` is the verbatim set of
/// `LineFile::Named` strings (`LineTable::files`); `default` is the implicit
/// `<module>.erl`.
///
/// The OTP rule:
///
///   * A NAMED entry's fname literal is emitted verbatim, directory component
///     intact. An escript header carrying `/tmp/foo.escript`, or an
///     absolute-path `erlc` build, reports `{file, "/tmp/foo.escript"}`.
///
///   * The module's own source (the `LineFile::Source` entry, wire fname index
///     0) is always the implicit `<module>.erl`; the `CInf` `source` path is
///     never consulted for the frame file. A `lists` module compiled from
///     `/buildroot/.../lists.erl` still reports `{file, "lists.erl"}`.
///
/// We distinguish the two by membership in `named_files`: a resolved file that
/// is one of the named strings is verbatim, anything else is the module's own
/// source and collapses to `<module>.erl`.
fn resolve_frame_file<'a>(
    resolved: &'a str,
    named_files: &std::collections::HashSet<&str>,
    default: &'a str,
) -> &'a str {
    if named_files.contains(resolved) {
        // A `LineFile::Named` fname literal: emitted verbatim.
        resolved
    } else {
        // The module's own source (`LineFile::Source`), or an empty
        // `+deterministic` source: the implicit `<module>.erl`.
        default
    }
}

/// What a coverage / line-debugger instrumentation marker contributes.
struct InstrumentationMarker {
    /// The marker's `Line`-chunk location index (1-based; 0 is "no location").
    location_index: u64,
    /// Whether the marker is a line-breakpoint site, i.e. a point
    /// `erl_debugger:breakpoint/3` may arm. Only a `line`-kind `debug_line` is.
    breakpoint_site: bool,
}

/// Classify a decoded bytecode instruction as a coverage / line-debugger marker.
///
/// Returns `None` for every other opcode, and for the `entry`-kind `debug_line`
/// that OTP deletes at load before it can contribute a line-table entry
/// (`erts/emulator/beam/emu/ops.tab`: `debug_line a==am_entry u u u => _`) --
/// matching the `lower_instruction_into` arm, which emits nothing for it.
fn instrumentation_marker(instr: &erly_beam_disasm::Instruction) -> Option<InstrumentationMarker> {
    match instr.op.name {
        "executable_line" => match instr.args.first() {
            Some(DisasmOperand::U(index)) => Some(InstrumentationMarker {
                location_index: *index,
                breakpoint_site: false,
            }),
            _ => None,
        },
        "debug_line" => match (instr.args.first(), instr.args.get(1)) {
            (Some(DisasmOperand::Atom(Some(kind))), Some(DisasmOperand::U(index)))
                if kind.as_str() != "entry" =>
            {
                Some(InstrumentationMarker {
                    location_index: *index,
                    breakpoint_site: true,
                })
            }
            _ => None,
        },
        _ => None,
    }
}

/// Resolve an instrumentation marker's `Line`-chunk index to `(file, line)`.
///
/// Mirrors `erly-beam-disasm`'s `resolve_location` (which only runs for the
/// `line` opcode) plus [`resolve_frame_file`]: index 0 is the no-location
/// sentinel, otherwise `entries[index - 1]` names the line, and a
/// `LineFile::Named` file is verbatim while the module's own source collapses
/// to `<module>.erl`. Returns `None` for a sentinel or out-of-range index --
/// the marker then contributes nothing, leaving the prior active location in
/// effect.
fn resolve_marker_location(
    location_index: u64,
    line_table: Option<&erly_beam_format::LineTable>,
    named_files: &std::collections::HashSet<&str>,
    default: &str,
) -> Option<(String, u32)> {
    if location_index == 0 {
        return None;
    }
    let table = line_table?;
    let entry = table
        .entries
        .get(usize::try_from(location_index - 1).ok()?)?;
    let file = match &entry.file {
        erly_beam_format::LineFile::Source => default.to_owned(),
        erly_beam_format::LineFile::Named(i) => {
            let named = table.files.get(*i as usize)?;
            resolve_frame_file(named, named_files, default).to_owned()
        }
    };
    Some((file, entry.line))
}

/// Walk all label references in the lowered instruction stream and verify
/// each one exists in `label_offsets`. Label::NO_FAIL (0) is always valid.
/// Fuse `CallFun`/`CallFun2` + `Deallocate` + `Return` triples into the
/// `CallFunLast`/`CallFun2Last` tail-call ops, mirroring the C BEAM loader's
/// `call_fun ... deallocate D ... return => i_call_fun_last Arity D` transform.
///
/// Length-preserving: only the `CallFun*` slot at `i` is rewritten; the dead
/// `Deallocate`/`Return` at `i+1`/`i+2` are left in place so IR-index-keyed
/// side tables (`label_offsets`, `line_map`) stay valid. Strict adjacency
/// matching is sound because `Instruction::Label` is its own stream entry, so
/// any label between the ops breaks the triple (just as it would in the C BEAM
/// loader's contiguous pattern).
fn fuse_call_fun_last(instructions: &mut [Instruction]) {
    if instructions.len() < 3 {
        return;
    }
    for i in 0..instructions.len() - 2 {
        let (Instruction::Deallocate { n }, Instruction::Return) =
            (&instructions[i + 1], &instructions[i + 2])
        else {
            continue;
        };
        let dealloc = *n;
        let fused = match &instructions[i] {
            Instruction::CallFun { arity } => Instruction::CallFunLast {
                arity: *arity,
                dealloc,
            },
            Instruction::CallFun2 { arity, fun_reg } => Instruction::CallFun2Last {
                arity: *arity,
                fun_reg: *fun_reg,
                dealloc,
            },
            _ => continue,
        };
        instructions[i] = fused;
    }
}

pub(crate) fn check_label_refs(
    instructions: &[Instruction],
    label_offsets: &LabelOffsets,
) -> Result<(), IrError> {
    let mut missing = None;
    for instr in instructions {
        instr.visit_label_targets(&mut |label| {
            if missing.is_none() && !label_offsets.contains_key(&label) {
                missing = Some(label);
            }
        });
        if let Some(label) = missing {
            return Err(IrError::LabelOutOfRange { label: label.0 });
        }
    }
    Ok(())
}

/// Locate the index of the first "real" instruction in a function body,
/// skipping the [`Instruction::Label`], [`Instruction::Line`], and
/// [`Instruction::FuncInfo`] prologue that the OTP compiler emits before
/// the first executable opcode.
///
/// `func_start` is the index in `instructions` where the function's lowered
/// stream begins. Returns `None` when the function has no body instructions
/// (an empty function never appears in valid `.beam` output but the check is
/// defensive).
///
/// Used by the `-nifs([...])` BIF-intercept rewrite to find the `NifStart`
/// marker without making assumptions about exactly how much prologue the
/// compiler chose to emit (some functions have `Line` markers between
/// `FuncInfo` and the entry label, others do not).
fn first_body_instruction_index(instructions: &[Instruction], func_start: usize) -> Option<usize> {
    instructions
        .iter()
        .enumerate()
        .skip(func_start)
        .find(|(_, ir)| {
            !matches!(
                ir,
                Instruction::Label { .. } | Instruction::Line { .. } | Instruction::FuncInfo { .. }
            )
        })
        .map(|(i, _)| i)
}

// ---------------------------------------------------------------------------
// Per-instruction lowering
// ---------------------------------------------------------------------------

/// Record a compiler-proven type fact for the operand at `args[pos]`, if it is a
/// `TypedReg` whose type projects to a JIT-actionable fact.
///
/// `ip` is the absolute offset the lowered instruction will occupy in the
/// module-wide stream (`out.len()` captured just before the `out.push`). This is
/// the same offset a JIT consumer holds while iterating `module.instructions`,
/// so `(ip, role)` is the shared key. The strip in [`lower_operand_val`] is
/// untouched: the produced `Operand` stream stays byte-identical; the fact goes
/// ONLY to the side table. A no-op for non-`TypedReg` operands and for typed
/// operands the projection rejects (unions, `any`, non-numeric kinds).
fn record_operand_fact(
    facts: &mut OperandTypeFacts,
    ip: usize,
    role: OperandRole,
    args: &[DisasmOperand],
    pos: usize,
) {
    if let Some(DisasmOperand::TypedReg { typ, .. }) = args.get(pos)
        && let Some(fact) = project_fact(typ)
    {
        facts.record(ip, role, fact);
    }
}

/// Lower one `erly_beam_disasm::Instruction`, appending 0, 1, or 2 DREAM
/// `Instruction`s into `out`.
///
/// Most opcodes emit exactly one instruction. `call_last` and
/// `call_ext_last` emit `Deallocate` followed by `CallOnly`/`CallExtOnly`.
/// `int_code_end` emits nothing.
fn lower_instruction_into(
    instr: &erly_beam_disasm::Instruction,
    atom_table: &impl AtomLowerer,
    bif_resolver: &impl BifResolver,
    local_funs: &LocalFunLoweringContext<'_>,
    out: &mut Vec<Instruction>,
    facts: &mut OperandTypeFacts,
) -> Result<(), IrError> {
    let op = instr.op;
    let args = &instr.args;

    match op.name {
        // ------------------------------------------------------------------
        // label/1
        // ------------------------------------------------------------------
        "label" => {
            let n = require_u(op, args, 0, "label index")?;
            out.push(Instruction::Label { n });
        }

        // ------------------------------------------------------------------
        // line/1  -- source location hint; carried raw.
        // ------------------------------------------------------------------
        "line" => {
            let index = require_u(op, args, 0, "line index")?;
            out.push(Instruction::Line { index });
        }

        // ------------------------------------------------------------------
        // executable_line/2, debug_line/4 -- coverage / line-debugger markers.
        //
        // `cover:compile_beam/1` (OTP 27+ native coverage) instruments a module
        // with one `executable_line Location Index` per executable source line;
        // `+beam_debug_info` emits `debug_line Kind Location Index Live` for the
        // line-level debugger. Both carry a `Location` operand in the SAME index
        // space as the ordinary `line` opcode -- an index into the `Line`
        // chunk -- and OTP's loader records each one in the module's line table
        // (`jit/asm_load.c` `op_executable_line_II` / `op_i_debug_line_IIt`, both
        // calling `add_line_entry`). That table is what
        // `erts_find_next_code_for_line` walks, so the markers are what make
        // `erl_debugger:breakpoint/3` answer `{unsupported, Line}` rather than
        // `{badkey, Line}` on an instrumented line. Lowering them to `Line`
        // reproduces that: the same location index enters DREAM's `LineMap`.
        //
        // The `entry` kind is the exception: it marks a function head, and OTP
        // deletes it before any line entry is added (`emu/ops.tab` and
        // `jit/*/ops.tab`: `debug_line a==am_entry u u u => _`, which precedes
        // both other `debug_line` rules). Emitting nothing for it is what makes
        // a breakpoint on a function head answer `{unsupported, Line}` off the
        // ordinary `line` marker that precedes `func_info`, exactly as in OTP.
        //
        // Which of these are *breakpoint sites* is recorded separately, by the
        // caller in [`lower`], into the module's [`crate::BreakpointLineTable`]:
        // only a `line`-kind `debug_line` is one. `executable_line` is a
        // coverage point, and DREAM has no coverage-collection substrate (the
        // per-line counter bump + `code:get_coverage/2` retrieval), so it
        // contributes a location and nothing else.
        //
        // OTP source: `lib/compiler/src/genop.tab` opcodes 183/184;
        // `erts/emulator/beam/emu/ops.tab`, `erts/emulator/beam/jit/asm_load.c`.
        // ------------------------------------------------------------------
        "executable_line" => {
            let index = require_u(op, args, 0, "executable_line location index")?;
            out.push(Instruction::Line { index });
        }
        "debug_line" => {
            let kind = require_atom(op, args, 0, "debug_line kind")?;
            let index = require_u(op, args, 1, "debug_line location index")?;
            if kind.as_str() != "entry" {
                out.push(Instruction::Line { index });
            }
        }

        // ------------------------------------------------------------------
        // func_info/3
        // ------------------------------------------------------------------
        "func_info" => {
            expect_arg_count(op, args, 3)?;
            let module_atom = require_atom(op, args, 0, "module atom")?;
            let func_atom = require_atom(op, args, 1, "function atom")?;
            let arity = require_u(op, args, 2, "arity")?;
            let module_idx = atom_table.try_lower_atom(&module_atom)?;
            let func_idx = atom_table.try_lower_atom(&func_atom)?;
            out.push(Instruction::FuncInfo {
                module: module_idx,
                function: func_idx,
                arity,
            });
        }

        // ------------------------------------------------------------------
        // return/0
        // ------------------------------------------------------------------
        "return" => {
            expect_arg_count(op, args, 0)?;
            out.push(Instruction::Return);
        }

        // ------------------------------------------------------------------
        // move/2
        // ------------------------------------------------------------------
        "move" => {
            expect_arg_count(op, args, 2)?;
            let src = match get_arg(op, args, 0, "src")? {
                DisasmOperand::Lambda(lambda) => lower_lambda_literal(
                    op,
                    lambda,
                    local_funs.source,
                    local_funs.declarations,
                    atom_table,
                    local_funs.new_uniq,
                )?,
                _ => lower_operand(op, args, 0, "src", atom_table)?,
            };
            let dst = require_dst_reg(op, args, 1, "dst")?;
            let ip = out.len();
            record_operand_fact(facts, ip, OperandRole::Src, args, 0);
            record_operand_fact(facts, ip, OperandRole::Dst, args, 1);
            out.push(Instruction::Move { src, dst });
        }

        // ------------------------------------------------------------------
        // allocate/2  (also handles allocate_zero/2)
        // ------------------------------------------------------------------
        "allocate" | "allocate_zero" => {
            expect_arg_count(op, args, 2)?;
            let stack_need = require_u_as_u16(op, args, 0, "stack_need")?;
            let live = require_u_as_u16(op, args, 1, "live")?;
            out.push(Instruction::Allocate { stack_need, live });
        }

        // ------------------------------------------------------------------
        // allocate_heap/3 -- stack-frame allocation with an instruction-boundary
        // heap reservation.
        // ------------------------------------------------------------------
        "allocate_heap" => {
            expect_arg_count(op, args, 3)?;
            let stack_need = require_u_as_u16(op, args, 0, "stack_need")?;
            let heap_need = require_u_or_alloc_words(op, args, 1, "heap_need")?;
            let live = require_u_as_u16(op, args, 2, "live")?;
            out.push(Instruction::AllocateHeap {
                stack_need,
                heap_need,
                live,
            });
        }

        // ------------------------------------------------------------------
        // deallocate/1
        // ------------------------------------------------------------------
        "deallocate" => {
            expect_arg_count(op, args, 1)?;
            let n = require_u_as_u16(op, args, 0, "n")?;
            out.push(Instruction::Deallocate { n });
        }

        // ------------------------------------------------------------------
        // call/2
        // ------------------------------------------------------------------
        "call" => {
            expect_arg_count(op, args, 2)?;
            let arity = require_u(op, args, 0, "arity")?;
            let label = require_label(op, args, 1, "label")?;
            out.push(Instruction::Call { arity, label });
        }

        // ------------------------------------------------------------------
        // call_only/2
        // ------------------------------------------------------------------
        "call_only" => {
            expect_arg_count(op, args, 2)?;
            let arity = require_u(op, args, 0, "arity")?;
            let label = require_label(op, args, 1, "label")?;
            out.push(Instruction::CallOnly { arity, label });
        }

        // ------------------------------------------------------------------
        // call_last/3 -- tail call + deallocate
        //
        // Operands: arity, label, deallocate_n.
        // Lowered as Deallocate { n } followed by CallOnly { arity, label }.
        // This makes the frame cleanup explicit in the IR; the interpreter
        // sees the standard two-instruction sequence.
        // ------------------------------------------------------------------
        "call_last" => {
            expect_arg_count(op, args, 3)?;
            let arity = require_u(op, args, 0, "arity")?;
            let label = require_label(op, args, 1, "label")?;
            let dealloc_n = require_u_as_u16(op, args, 2, "deallocate_n")?;
            out.push(Instruction::Deallocate { n: dealloc_n });
            out.push(Instruction::CallOnly { arity, label });
        }

        // ------------------------------------------------------------------
        // call_ext/2
        // ------------------------------------------------------------------
        "call_ext" => {
            expect_arg_count(op, args, 2)?;
            let arity = require_u(op, args, 0, "arity")?;
            let dest = require_ext_func(op, args, 1, "dest", atom_table, bif_resolver)?;
            out.push(Instruction::CallExt { arity, dest });
        }

        // ------------------------------------------------------------------
        // call_ext_only/2
        // ------------------------------------------------------------------
        "call_ext_only" => {
            expect_arg_count(op, args, 2)?;
            let arity = require_u(op, args, 0, "arity")?;
            let dest = require_ext_func(op, args, 1, "dest", atom_table, bif_resolver)?;
            out.push(Instruction::CallExtOnly { arity, dest });
        }

        // ------------------------------------------------------------------
        // call_ext_last/3 -- tail external call + deallocate
        //
        // Lowered as Deallocate { n } followed by CallExtOnly { arity, dest }.
        // ------------------------------------------------------------------
        "call_ext_last" => {
            expect_arg_count(op, args, 3)?;
            let arity = require_u(op, args, 0, "arity")?;
            let dest = require_ext_func(op, args, 1, "dest", atom_table, bif_resolver)?;
            let dealloc_n = require_u_as_u16(op, args, 2, "deallocate_n")?;
            out.push(Instruction::Deallocate { n: dealloc_n });
            out.push(Instruction::CallExtOnly { arity, dest });
        }

        // ------------------------------------------------------------------
        // is_eq_exact/3
        // ------------------------------------------------------------------
        "is_eq_exact" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let a = lower_operand(op, args, 1, "a", atom_table)?;
            let b = lower_operand(op, args, 2, "b", atom_table)?;
            out.push(Instruction::IsEqExact { fail, a, b });
        }

        // ------------------------------------------------------------------
        // is_ge/3
        // ------------------------------------------------------------------
        "is_ge" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let a = lower_operand(op, args, 1, "a", atom_table)?;
            let b = lower_operand(op, args, 2, "b", atom_table)?;
            out.push(Instruction::IsGe { fail, a, b });
        }

        // ------------------------------------------------------------------
        // is_lt/3 -- less-than guard; branches to fail if a >= b.
        // OTP source: beam_opcodes opcode 39.
        // ------------------------------------------------------------------
        "is_lt" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let a = lower_operand(op, args, 1, "a", atom_table)?;
            let b = lower_operand(op, args, 2, "b", atom_table)?;
            out.push(Instruction::IsLt { fail, a, b });
        }

        // ------------------------------------------------------------------
        // is_integer/2
        // ------------------------------------------------------------------
        "is_integer" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            let ip = out.len();
            record_operand_fact(facts, ip, OperandRole::Src, args, 1);
            out.push(Instruction::IsInteger { fail, src });
        }

        // ------------------------------------------------------------------
        // is_atom/2
        // ------------------------------------------------------------------
        "is_atom" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsAtom { fail, src });
        }

        // ------------------------------------------------------------------
        // gc_bif2/6
        // ------------------------------------------------------------------
        "gc_bif2" => {
            expect_arg_count(op, args, 6)?;
            let fail = require_label(op, args, 0, "fail")?;
            let live = require_u(op, args, 1, "live")?;
            let bif = require_bif(op, args, 2, "bif", atom_table, bif_resolver)?;
            let a = lower_operand(op, args, 3, "a", atom_table)?;
            let b = lower_operand(op, args, 4, "b", atom_table)?;
            let dst = require_dst_reg(op, args, 5, "dst")?;
            let ip = out.len();
            record_operand_fact(facts, ip, OperandRole::A, args, 3);
            record_operand_fact(facts, ip, OperandRole::B, args, 4);
            record_operand_fact(facts, ip, OperandRole::Dst, args, 5);
            out.push(Instruction::GcBif2 {
                fail,
                live,
                bif,
                a,
                b,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // gc_bif1/5
        // ------------------------------------------------------------------
        "gc_bif1" => {
            expect_arg_count(op, args, 5)?;
            let fail = require_label(op, args, 0, "fail")?;
            let live = require_u(op, args, 1, "live")?;
            let bif = require_bif(op, args, 2, "bif", atom_table, bif_resolver)?;
            let a = lower_operand(op, args, 3, "a", atom_table)?;
            let dst = require_dst_reg(op, args, 4, "dst")?;
            let ip = out.len();
            record_operand_fact(facts, ip, OperandRole::A, args, 3);
            record_operand_fact(facts, ip, OperandRole::Dst, args, 4);
            out.push(Instruction::GcBif1 {
                fail,
                live,
                bif,
                a,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // gc_bif3/7 (3-arg GC-safe BIF; OTP opcode 152)
        // ------------------------------------------------------------------
        "gc_bif3" => {
            expect_arg_count(op, args, 7)?;
            let fail = require_label(op, args, 0, "fail")?;
            let live = require_u(op, args, 1, "live")?;
            let bif = require_bif(op, args, 2, "bif", atom_table, bif_resolver)?;
            let a = lower_operand(op, args, 3, "a", atom_table)?;
            let b = lower_operand(op, args, 4, "b", atom_table)?;
            let c = lower_operand(op, args, 5, "c", atom_table)?;
            let dst = require_dst_reg(op, args, 6, "dst")?;
            let ip = out.len();
            record_operand_fact(facts, ip, OperandRole::A, args, 3);
            record_operand_fact(facts, ip, OperandRole::B, args, 4);
            record_operand_fact(facts, ip, OperandRole::C, args, 5);
            record_operand_fact(facts, ip, OperandRole::Dst, args, 6);
            out.push(Instruction::GcBif3 {
                fail,
                live,
                bif,
                a,
                b,
                c,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // bif2/5 (non-GC 2-arg BIF; older form seen in compare.beam)
        // ------------------------------------------------------------------
        "bif2" => {
            expect_arg_count(op, args, 5)?;
            let fail = require_label(op, args, 0, "fail")?;
            let bif = require_bif(op, args, 1, "bif", atom_table, bif_resolver)?;
            let a = lower_operand(op, args, 2, "a", atom_table)?;
            let b = lower_operand(op, args, 3, "b", atom_table)?;
            let dst = require_dst_reg(op, args, 4, "dst")?;
            let ip = out.len();
            record_operand_fact(facts, ip, OperandRole::A, args, 2);
            record_operand_fact(facts, ip, OperandRole::B, args, 3);
            record_operand_fact(facts, ip, OperandRole::Dst, args, 4);
            out.push(Instruction::Bif2 {
                fail,
                bif,
                a,
                b,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // bif1/4 (non-GC 1-arg BIF; seen in guards.beam)
        // ------------------------------------------------------------------
        "bif1" => {
            expect_arg_count(op, args, 4)?;
            let fail = require_label(op, args, 0, "fail")?;
            let bif = require_bif(op, args, 1, "bif", atom_table, bif_resolver)?;
            let a = lower_operand(op, args, 2, "a", atom_table)?;
            let dst = require_dst_reg(op, args, 3, "dst")?;
            let ip = out.len();
            record_operand_fact(facts, ip, OperandRole::A, args, 2);
            record_operand_fact(facts, ip, OperandRole::Dst, args, 3);
            out.push(Instruction::Bif1 { fail, bif, a, dst });
        }

        // ------------------------------------------------------------------
        // bif3/6 (non-GC 3-arg BIF; OTP opcode 185, seen in inet_db / rand)
        // ------------------------------------------------------------------
        "bif3" => {
            expect_arg_count(op, args, 6)?;
            let fail = require_label(op, args, 0, "fail")?;
            let bif = require_bif(op, args, 1, "bif", atom_table, bif_resolver)?;
            let a = lower_operand(op, args, 2, "a", atom_table)?;
            let b = lower_operand(op, args, 3, "b", atom_table)?;
            let c = lower_operand(op, args, 4, "c", atom_table)?;
            let dst = require_dst_reg(op, args, 5, "dst")?;
            let ip = out.len();
            record_operand_fact(facts, ip, OperandRole::A, args, 2);
            record_operand_fact(facts, ip, OperandRole::B, args, 3);
            record_operand_fact(facts, ip, OperandRole::C, args, 4);
            record_operand_fact(facts, ip, OperandRole::Dst, args, 5);
            out.push(Instruction::Bif3 {
                fail,
                bif,
                a,
                b,
                c,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // Float-arithmetic family.
        //
        // OTP genop: fmove/2 (96), fconv/2 (97), fadd/4 (98), fsub/4 (99),
        // fmul/4 (100), fdiv/4 (101), fnegate/3 (102).
        // ------------------------------------------------------------------
        "fconv" => {
            expect_arg_count(op, args, 2)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            let dst = require_freg(op, args, 1, "dst")?;
            out.push(Instruction::Fconv { src, dst });
        }

        // fmove has two directions, distinguished by which side is a float
        // register (OTP `ops.tab:1337-1338`: `fmove l d => fstore`,
        // `fmove dq l => fload`).
        "fmove" => {
            expect_arg_count(op, args, 2)?;
            let raw_src = get_arg(op, args, 0, "src")?;
            let raw_dst = get_arg(op, args, 1, "dst")?;
            match (is_float_reg(raw_src), is_float_reg(raw_dst)) {
                (true, false) => {
                    // FR -> term register: box the float (fstore).
                    let src = require_freg(op, args, 0, "src")?;
                    let dst = require_dst_reg(op, args, 1, "dst")?;
                    out.push(Instruction::FmoveFromFReg { src, dst });
                }
                (false, true) => {
                    // term/float-literal -> FR: load into the bank (fload).
                    let src = lower_operand(op, args, 0, "src", atom_table)?;
                    let dst = require_freg(op, args, 1, "dst")?;
                    out.push(Instruction::FmoveToFReg { src, dst });
                }
                _ => {
                    return Err(mismatch(
                        op,
                        "fmove",
                        "exactly one operand must be a float register",
                    ));
                }
            }
        }

        "fadd" | "fsub" | "fmul" | "fdiv" => {
            expect_arg_count(op, args, 4)?;
            let fail = require_label(op, args, 0, "fail")?;
            let a = require_freg(op, args, 1, "a")?;
            let b = require_freg(op, args, 2, "b")?;
            let dst = require_freg(op, args, 3, "dst")?;
            out.push(match op.name {
                "fadd" => Instruction::Fadd { fail, a, b, dst },
                "fsub" => Instruction::Fsub { fail, a, b, dst },
                "fmul" => Instruction::Fmul { fail, a, b, dst },
                "fdiv" => Instruction::Fdiv { fail, a, b, dst },
                _ => unreachable!("matched on the four float-arith names above"),
            });
        }

        "fnegate" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = require_freg(op, args, 1, "src")?;
            let dst = require_freg(op, args, 2, "dst")?;
            out.push(Instruction::Fnegate { fail, src, dst });
        }

        // ------------------------------------------------------------------
        // bif0/2 -- opcode-constrained 0-arg BIF (no fail label).
        //
        // Operands: import_index (resolved to ExtFunc), dst_reg.
        // OTP only admits erlang:self/0 and erlang:node/0 here. Its generated
        // loader transformations specialize those two MFAs to `bif0`; an
        // arbitrary import-table entry is not an opaque zero-argument call.
        // Dispatched at runtime via BifTable then ProcessBifTable (same
        // fallback chain as CallExt). arity in the ExtFunc is always 0.
        //
        // OTP source: beam_opcodes opcode 9.
        // ------------------------------------------------------------------
        "bif0" => {
            expect_arg_count(op, args, 2)?;
            // arg 0 is the import-table reference (resolved to ExtFunc by
            // erly-beam-disasm's resolve pass); arg 1 is the destination.
            let dest = require_bif0_target(op, args, 0, atom_table, bif_resolver)?;
            let dst = require_dst_reg(op, args, 1, "dst")?;
            out.push(Instruction::Bif0 { dest, dst });
        }

        // ------------------------------------------------------------------
        // select_val/3
        // ------------------------------------------------------------------
        "select_val" => {
            expect_arg_count(op, args, 3)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            let fail = require_label(op, args, 1, "fail")?;
            let cases = lower_select_list(op, args, 2, atom_table)?;
            out.push(Instruction::SelectVal { src, fail, cases });
        }

        // ------------------------------------------------------------------
        // put_list/3 -- build a cons cell: [head | tail] -> dst
        // ------------------------------------------------------------------
        "put_list" => {
            expect_arg_count(op, args, 3)?;
            let head = lower_operand(op, args, 0, "head", atom_table)?;
            let tail = lower_operand(op, args, 1, "tail", atom_table)?;
            let dst = require_dst_reg(op, args, 2, "dst")?;
            out.push(Instruction::PutList { head, tail, dst });
        }

        // ------------------------------------------------------------------
        // put_tuple2/2 -- build a tuple from an inline element list.
        //
        // Operands: dst_reg, {list, [elem, ...]}
        // ------------------------------------------------------------------
        "put_tuple2" => {
            expect_arg_count(op, args, 2)?;
            let dst = require_dst_reg(op, args, 0, "dst")?;
            // arg 1 is a List of element operands.
            let raw = get_arg(op, args, 1, "elements")?;
            let items = match raw {
                DisasmOperand::List(items) => items,
                other => {
                    return Err(mismatch(
                        op,
                        "elements",
                        &format!(
                            "expected List for put_tuple2 elements, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            let mut elements = Vec::with_capacity(items.len());
            for item in items {
                elements.push(lower_operand_val(op, item, "element", atom_table)?);
            }
            out.push(Instruction::PutTuple { dst, elements });
        }

        // ------------------------------------------------------------------
        // get_tuple_element/3 -- extract element at index from a tuple.
        //
        // Operands: src_reg, index, dst_reg
        // ------------------------------------------------------------------
        "get_tuple_element" => {
            expect_arg_count(op, args, 3)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            let index = require_u(op, args, 1, "index")?;
            let dst = require_dst_reg(op, args, 2, "dst")?;
            out.push(Instruction::GetTupleElement { src, index, dst });
        }

        // ------------------------------------------------------------------
        // is_tagged_tuple/4 -- test that src is a tagged tuple.
        //
        // In the BEAM assembly the test opcode wraps this:
        //   {test, is_tagged_tuple, {f,L}, [Src, Arity, {atom, Tag}]}
        // The disassembler emits it as opcode name "is_tagged_tuple" with
        // args [fail_label, src, arity, tag_atom].
        // ------------------------------------------------------------------
        "is_tagged_tuple" => {
            expect_arg_count(op, args, 4)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            let arity = require_u(op, args, 2, "arity")?;
            let tag = require_atom(op, args, 3, "tag")?;
            let tag_idx = atom_table.try_lower_atom(&tag)?;
            out.push(Instruction::IsTaggedTuple {
                fail,
                src,
                arity,
                tag: tag_idx,
            });
        }

        // ------------------------------------------------------------------
        // is_pid/2 -- type test: fail if src is not a Pid
        // ------------------------------------------------------------------
        "is_pid" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsPid { fail, src });
        }

        // ------------------------------------------------------------------
        // is_list/2 -- type test: fail if src is not a list (cons or nil)
        // ------------------------------------------------------------------
        "is_list" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsList { fail, src });
        }

        // ------------------------------------------------------------------
        // is_nil/2 -- type test: fail if src is not nil
        // ------------------------------------------------------------------
        "is_nil" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsNil { fail, src });
        }

        // ------------------------------------------------------------------
        // is_any_native_record/2 -- OTP-29 native-record guard (opcode 186).
        //
        // Checks whether `src` is a native record.
        // ------------------------------------------------------------------
        "is_any_native_record" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsAnyNativeRecord { fail, src });
        }

        // ------------------------------------------------------------------
        // is_native_record/4 -- OTP-29 named native-record type-test (opcode 187).
        //
        // Checks whether `rec` is the native record `name` from `module`.
        // Operands: Lbl Rec Module Name
        // ------------------------------------------------------------------
        "is_native_record" => {
            expect_arg_count(op, args, 4)?;
            let fail = require_label(op, args, 0, "fail")?;
            let rec = lower_operand(op, args, 1, "rec", atom_table)?;
            let module = lower_operand(op, args, 2, "module", atom_table)?;
            let name = lower_operand(op, args, 3, "name", atom_table)?;
            out.push(Instruction::IsNativeRecord {
                fail,
                rec,
                module,
                name,
            });
        }

        // ------------------------------------------------------------------
        // get_record_elements/3 -- OTP-29 native-record field extraction
        // (opcode 188).
        //
        // Extracts named fields from a native record into registers. Jumps to
        // `fail` if any field name is absent from the record.
        // Operands: Lbl Rec {list, [FieldName, Register, ...]}
        // ------------------------------------------------------------------
        "get_record_elements" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let rec = lower_operand(op, args, 1, "rec", atom_table)?;
            // arg 2: {list, [field_atom, dst_reg, field_atom, dst_reg, ...]}.
            let raw_list = get_arg(op, args, 2, "elements")?;
            let items = match raw_list {
                DisasmOperand::List(items) => items,
                other => {
                    return Err(mismatch(
                        op,
                        "elements",
                        &format!(
                            "expected List for get_record_elements, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            if items.len() % 2 != 0 {
                return Err(mismatch(
                    op,
                    "elements",
                    "get_record_elements list must have an even number of elements",
                ));
            }
            let mut elements = Vec::with_capacity(items.len() / 2);
            for chunk in items.chunks_exact(2) {
                let field = lower_operand_val(op, &chunk[0], "field", atom_table)?;
                let dst = operand_to_register(op, &chunk[1], "dst")?;
                elements.push((field, dst));
            }
            out.push(Instruction::GetRecordElements {
                fail,
                rec,
                elements,
            });
        }

        // ------------------------------------------------------------------
        // is_record_accessible/3 -- OTP-29 native-record visibility guard
        // (opcode 190).
        //
        // Checks export visibility of a native record's fields.
        // Operands: Lbl Rec Scope
        // ------------------------------------------------------------------
        "is_record_accessible" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let rec = lower_operand(op, args, 1, "rec", atom_table)?;
            let scope = lower_operand(op, args, 2, "scope", atom_table)?;
            out.push(Instruction::IsRecordAccessible { fail, rec, scope });
        }

        // ------------------------------------------------------------------
        // get_record_field/5 -- OTP-29 single-field native-record read
        // (opcode 191).
        //
        // Gets a single named field from a native record. `Id` is a local
        // record-name atom, a `{Module, Name}` tuple literal (external), or the
        // atom `'_'` (wildcard). When `Lbl` is 0 a failure raises an exception;
        // otherwise it branches to `Lbl`.
        // Operands: Lbl Rec Id Field Dst
        // ------------------------------------------------------------------
        "get_record_field" => {
            expect_arg_count(op, args, 5)?;
            let fail = require_label(op, args, 0, "fail")?;
            let rec = lower_operand(op, args, 1, "rec", atom_table)?;
            let id = lower_operand(op, args, 2, "id", atom_table)?;
            let field = lower_operand(op, args, 3, "field", atom_table)?;
            let dst = require_dst_reg(op, args, 4, "dst")?;
            out.push(Instruction::GetRecordField {
                fail,
                rec,
                id,
                field,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // put_record/6 -- OTP-29 native-record construction / update
        // (opcode 189).
        //
        // Operands: Lbl Id Src Dst Live {list, [FieldAtom, Val, ...]}
        //
        // Lbl  -- reserved fail label (always 0 in OTP 29; kept for shape).
        // Id   -- record identity: an atom for local records (compiler emits
        //         the record name directly), or a {Module, Name} literal tuple
        //         for externally-exported records.
        // Src  -- nil for fresh creation; X/Y register for update-copy.
        // Dst  -- destination X/Y register for the resulting record.
        // Live -- number of live X-registers at the allocation point.
        // list -- alternating [field_atom, value, ...] pairs in field order.
        //
        // OTP source: `lib/compiler/src/genop.tab` opcode 189;
        //   `erts/emulator/beam/erl_record.c`.
        // ------------------------------------------------------------------
        "put_record" => {
            expect_arg_count(op, args, 6)?;
            let fail = require_label(op, args, 0, "fail")?;
            let id = lower_operand(op, args, 1, "id", atom_table)?;
            let src = lower_operand(op, args, 2, "src", atom_table)?;
            let dst = require_dst_reg(op, args, 3, "dst")?;
            let live = require_u(op, args, 4, "live")?;
            // arg 5: {list, [field_atom, val, field_atom, val, ...]}
            let raw_list = get_arg(op, args, 5, "updates")?;
            let items = match raw_list {
                DisasmOperand::List(items) => items,
                other => {
                    return Err(mismatch(
                        op,
                        "updates",
                        &format!(
                            "expected List for put_record updates, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            if items.len() % 2 != 0 {
                return Err(mismatch(
                    op,
                    "updates",
                    "put_record updates list must have an even number of elements",
                ));
            }
            let mut updates = Vec::with_capacity(items.len() / 2);
            for chunk in items.chunks_exact(2) {
                let field = lower_operand_val(op, &chunk[0], "field", atom_table)?;
                let val = lower_operand_val(op, &chunk[1], "val", atom_table)?;
                updates.push((field, val));
            }
            out.push(Instruction::PutRecord {
                fail,
                id,
                src,
                dst,
                live,
                updates,
            });
        }

        // ------------------------------------------------------------------
        // swap/2 -- swap two registers
        //
        // Operands: reg_a, reg_b (both must be X- or Y-registers)
        // ------------------------------------------------------------------
        "swap" => {
            expect_arg_count(op, args, 2)?;
            let a = require_dst_reg(op, args, 0, "a")?;
            let b = require_dst_reg(op, args, 1, "b")?;
            out.push(Instruction::Swap { a, b });
        }

        // ------------------------------------------------------------------
        // test_heap/2 -- heap pre-allocation and live-root hint.
        //
        // Operands: heap_need, live
        //
        // In OTP 28+ the first operand may be an AllocList instead of a
        // plain U(n). An AllocList encodes typed allocations (words, floats,
        // funs). Sum all word-kind entries to get the total heap_need. The IR
        // retains both fields so the runtime can collect and resize before the
        // following construction instructions.
        // ------------------------------------------------------------------
        "test_heap" => {
            expect_arg_count(op, args, 2)?;
            let heap_need = require_u_or_alloc_words(op, args, 0, "heap_need")?;
            let live = require_u(op, args, 1, "live")?;
            out.push(Instruction::TestHeap { heap_need, live });
        }

        // ------------------------------------------------------------------
        // init_yregs/1 -- zero a set of Y-registers.
        //
        // Operand: {list, [Y(n), ...]}
        // ------------------------------------------------------------------
        "init_yregs" => {
            expect_arg_count(op, args, 1)?;
            let raw = get_arg(op, args, 0, "regs")?;
            let items = match raw {
                DisasmOperand::List(items) => items,
                other => {
                    return Err(mismatch(
                        op,
                        "regs",
                        &format!(
                            "expected List for init_yregs, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            let mut regs = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    DisasmOperand::YReg(n) => {
                        let idx = u16::try_from(*n)
                            .map_err(|_| mismatch(op, "regs", "YReg index > u16"))?;
                        regs.push(idx);
                    }
                    DisasmOperand::TypedReg { reg, .. } => {
                        if let DisasmOperand::YReg(n) = reg.as_ref() {
                            let idx = u16::try_from(*n)
                                .map_err(|_| mismatch(op, "regs", "YReg index > u16"))?;
                            regs.push(idx);
                        } else {
                            return Err(mismatch(op, "regs", "expected YReg in init_yregs list"));
                        }
                    }
                    other => {
                        return Err(mismatch(
                            op,
                            "regs",
                            &format!(
                                "expected YReg in init_yregs list, got {:?}",
                                std::mem::discriminant(other)
                            ),
                        ));
                    }
                }
            }
            out.push(Instruction::InitYregs { regs });
        }

        // ------------------------------------------------------------------
        // send/0 -- send X[1] to X[0]; return message in X[0].
        //
        // The BEAM `send` opcode takes no operands; the target is X[0] and
        // the message is X[1] by convention.
        // ------------------------------------------------------------------
        "send" => {
            expect_arg_count(op, args, 0)?;
            out.push(Instruction::Send);
        }

        // ------------------------------------------------------------------
        // loop_rec/2 -- receive-loop entry: peek at mailbox or jump to fail.
        //
        // Operands: fail_label, dst_register
        // ------------------------------------------------------------------
        "loop_rec" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let dst = require_dst_reg(op, args, 1, "dst")?;
            out.push(Instruction::LoopRec { fail, dst });
        }

        // ------------------------------------------------------------------
        // loop_rec_end/1 -- advance mailbox save-pointer and retry.
        //
        // Operands: start_label (the loop_rec instruction to jump to)
        // ------------------------------------------------------------------
        "loop_rec_end" => {
            expect_arg_count(op, args, 1)?;
            let start = require_label(op, args, 0, "start")?;
            out.push(Instruction::LoopRecEnd { start });
        }

        // ------------------------------------------------------------------
        // remove_message/0 -- remove the current message from the mailbox.
        // ------------------------------------------------------------------
        "remove_message" => {
            expect_arg_count(op, args, 0)?;
            out.push(Instruction::RemoveMessage);
        }

        // ------------------------------------------------------------------
        // wait/1 -- block until a new message arrives.
        //
        // Operand: start_label (the loop_rec instruction to jump to on wake)
        // ------------------------------------------------------------------
        "wait" => {
            expect_arg_count(op, args, 1)?;
            let start = require_label(op, args, 0, "start")?;
            out.push(Instruction::Wait { start });
        }

        // ------------------------------------------------------------------
        // int_code_end/0 -- module-level terminator; skip entirely.
        //
        // The disassembler already strips this from function bodies in most
        // cases, but we handle it defensively here. Emitting a fake Line
        // instruction would silently inflate the instruction count and
        // interfere with snapshot tests.
        // ------------------------------------------------------------------
        "int_code_end" => {
            // Emit nothing.
        }

        // ==================================================================
        // Control flow, exceptions, and receive timers
        // ==================================================================

        // ------------------------------------------------------------------
        // jump/1 -- unconditional branch to label.
        //
        // OTP source: beam_opcodes opcode 61; instrs.tab jump/1.
        // ------------------------------------------------------------------
        "jump" => {
            expect_arg_count(op, args, 1)?;
            let label = require_label(op, args, 0, "label")?;
            out.push(Instruction::Jump { label });
        }

        // ------------------------------------------------------------------
        // case_end/1 -- raise {case_clause, Src}.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab case_end/1.
        // ------------------------------------------------------------------
        "case_end" => {
            expect_arg_count(op, args, 1)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            out.push(Instruction::CaseEnd { src });
        }

        // ------------------------------------------------------------------
        // get_hd/2 -- extract head of a cons cell.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab get_hd/2.
        // ------------------------------------------------------------------
        "get_hd" => {
            expect_arg_count(op, args, 2)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            let dst = require_dst_reg(op, args, 1, "dst")?;
            out.push(Instruction::GetHd { src, dst });
        }

        // ------------------------------------------------------------------
        // get_tl/2 -- extract tail of a cons cell.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab get_tl/2.
        // ------------------------------------------------------------------
        "get_tl" => {
            expect_arg_count(op, args, 2)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            let dst = require_dst_reg(op, args, 1, "dst")?;
            out.push(Instruction::GetTl { src, dst });
        }

        // ------------------------------------------------------------------
        // get_list/3 -- split cons into head and tail.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab get_list/3.
        // ------------------------------------------------------------------
        "get_list" => {
            expect_arg_count(op, args, 3)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            let hd = require_dst_reg(op, args, 1, "hd")?;
            let tl = require_dst_reg(op, args, 2, "tl")?;
            out.push(Instruction::GetList { src, hd, tl });
        }

        // ------------------------------------------------------------------
        // get_map_elements/3 -- destructure a map by key list.
        //
        // Operands: fail_label, src_reg, {list, [key, dst, key, dst, ...]}
        //
        // OTP source: erts/emulator/beam/jit/x86/instr_map.cpp
        // emit_i_get_map_elements (line 422).
        // ------------------------------------------------------------------
        "get_map_elements" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            let raw_list = get_arg(op, args, 2, "pairs")?;
            let items = match raw_list {
                DisasmOperand::List(items) => items,
                other => {
                    return Err(mismatch(
                        op,
                        "pairs",
                        &format!(
                            "expected List for get_map_elements, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            if items.len() % 2 != 0 {
                return Err(mismatch(
                    op,
                    "pairs",
                    "get_map_elements list must have even count",
                ));
            }
            let mut pairs = Vec::with_capacity(items.len() / 2);
            for chunk in items.chunks_exact(2) {
                // Key may be a literal atom/integer or a register (dynamic key).
                let key = lower_operand_val(op, &chunk[0], "key", atom_table)?;
                let dst = operand_to_register(op, &chunk[1], "dst")?;
                pairs.push((key, dst));
            }
            out.push(Instruction::GetMapElements { fail, src, pairs });
        }

        // ------------------------------------------------------------------
        // has_map_fields/3 -- check map has all specified keys.
        //
        // Operands: fail_label, src, {list, [key1, key2, ...]}
        //
        // OTP source: opcode 157.
        // ------------------------------------------------------------------
        "has_map_fields" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            let raw_list = get_arg(op, args, 2, "keys")?;
            let items = match raw_list {
                DisasmOperand::List(items) => items,
                other => {
                    return Err(mismatch(
                        op,
                        "keys",
                        &format!(
                            "expected List for has_map_fields, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            let mut keys = Vec::with_capacity(items.len());
            for item in items {
                keys.push(lower_operand_val(op, item, "key", atom_table)?);
            }
            out.push(Instruction::HasMapFields { fail, src, keys });
        }

        // ------------------------------------------------------------------
        // put_map_assoc/5 -- build new map by inserting/updating keys.
        //
        // Operands: fail_label, src, dst, live, {list, [key, val, ...]}
        //
        // OTP source: erts/emulator/beam/emu/ops.tab put_map_assoc -> i_put_map_assoc.
        // ------------------------------------------------------------------
        "put_map_assoc" => {
            // arity 5: fail, src, dst, live, list
            if args.len() != 5 {
                return Err(IrError::OperandMismatch {
                    opcode: op,
                    reason: format!("expected 5 operands for put_map_assoc, got {}", args.len()),
                });
            }
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            let dst = require_dst_reg(op, args, 2, "dst")?;
            let live = require_u(op, args, 3, "live")?;
            let pairs = lower_map_pair_list(op, args, 4, atom_table)?;
            out.push(Instruction::PutMapAssoc {
                fail,
                src,
                dst,
                live,
                pairs,
            });
        }

        // ------------------------------------------------------------------
        // put_map_exact/5 -- update existing keys only; fail if absent.
        //
        // Operands: fail_label, src, dst, live, {list, [key, val, ...]}
        //
        // OTP source: erts/emulator/beam/emu/ops.tab put_map_exact -> sorted_put_map_exact.
        // ------------------------------------------------------------------
        "put_map_exact" => {
            if args.len() != 5 {
                return Err(IrError::OperandMismatch {
                    opcode: op,
                    reason: format!("expected 5 operands for put_map_exact, got {}", args.len()),
                });
            }
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            let dst = require_dst_reg(op, args, 2, "dst")?;
            let live = require_u(op, args, 3, "live")?;
            let pairs = lower_map_pair_list(op, args, 4, atom_table)?;
            out.push(Instruction::PutMapExact {
                fail,
                src,
                dst,
                live,
                pairs,
            });
        }

        // ------------------------------------------------------------------
        // is_map/2 -- type-test guard; branch to fail if not a map.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab is_map/2.
        // ------------------------------------------------------------------
        "is_map" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsMap { fail, src });
        }

        // ------------------------------------------------------------------
        // is_tuple/2 -- type-test guard; branch to fail if not a tuple.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab is_tuple/2.
        // ------------------------------------------------------------------
        "is_tuple" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsTuple { fail, src });
        }

        // ------------------------------------------------------------------
        // select_tuple_arity/3 -- dispatch on tuple arity.
        //
        // Operands: src, fail_label, {list, [arity, label, ...]}
        //
        // OTP source: erts/emulator/beam/emu/select_instrs.tab
        // i_select_tuple_arity / i_select_tuple_arity2.
        // ------------------------------------------------------------------
        "select_tuple_arity" => {
            expect_arg_count(op, args, 3)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            let fail = require_label(op, args, 1, "fail")?;
            // arg 2 is {list, [arity_u, label, arity_u, label, ...]}
            let raw_list = get_arg(op, args, 2, "cases")?;
            let items = match raw_list {
                DisasmOperand::List(items) => items,
                other => {
                    return Err(mismatch(
                        op,
                        "cases",
                        &format!(
                            "expected List for select_tuple_arity, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            if items.len() % 2 != 0 {
                return Err(mismatch(
                    op,
                    "cases",
                    "select_tuple_arity list must have even count",
                ));
            }
            let mut cases = Vec::with_capacity(items.len() / 2);
            for chunk in items.chunks_exact(2) {
                let arity = match &chunk[0] {
                    DisasmOperand::U(n) => u32::try_from(*n)
                        .map_err(|_| mismatch(op, "arity", "arity value overflows u32"))?,
                    other => {
                        return Err(mismatch(
                            op,
                            "arity",
                            &format!(
                                "expected U for arity in select_tuple_arity, got {:?}",
                                std::mem::discriminant(other)
                            ),
                        ));
                    }
                };
                let label = match &chunk[1] {
                    DisasmOperand::Label(n) => Label(*n),
                    other => {
                        return Err(mismatch(
                            op,
                            "label",
                            &format!(
                                "expected Label in select_tuple_arity list, got {:?}",
                                std::mem::discriminant(other)
                            ),
                        ));
                    }
                };
                cases.push((arity, label));
            }
            out.push(Instruction::SelectTupleArity { src, fail, cases });
        }

        // ------------------------------------------------------------------
        // trim/2 -- shrink Y-register frame by `words` slots.
        //
        // Operands: words (to discard), remaining (still live).
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab i_trim/1.
        // ------------------------------------------------------------------
        "trim" => {
            expect_arg_count(op, args, 2)?;
            let words = require_u_as_u16(op, args, 0, "words")?;
            let remaining = require_u_as_u16(op, args, 1, "remaining")?;
            out.push(Instruction::Trim { words, remaining });
        }

        // ------------------------------------------------------------------
        // update_record/5 -- copy-update tuple with selected fields.
        //
        // Operands: hint_atom, size_u, src, dst, {list, [offset_u, val, ...]}
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab i_update_record_copy/5.
        // ------------------------------------------------------------------
        "update_record" => {
            // Arity 5: hint, size, src, dst, {list, [offset, val, ...]}
            if args.len() != 5 {
                return Err(IrError::OperandMismatch {
                    opcode: op,
                    reason: format!("expected 5 operands for update_record, got {}", args.len()),
                });
            }
            // The current runtime always copies, but the bytecode operand must
            // still have the compiler's atom shape (`copy` or `reuse`).
            let _hint = require_atom(op, args, 0, "hint")?;
            let size = require_u(op, args, 1, "size")?;
            let src = lower_operand(op, args, 2, "src", atom_table)?;
            let dst = require_dst_reg(op, args, 3, "dst")?;
            // arg 4: {list, [offset_u, val, offset_u, val, ...]}
            let raw_list = get_arg(op, args, 4, "updates")?;
            let items = match raw_list {
                DisasmOperand::List(items) => items,
                other => {
                    return Err(mismatch(
                        op,
                        "updates",
                        &format!(
                            "expected List for update_record updates, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            if items.len() % 2 != 0 {
                return Err(mismatch(
                    op,
                    "updates",
                    "update_record list must have even count",
                ));
            }
            let mut updates = Vec::with_capacity(items.len() / 2);
            for chunk in items.chunks_exact(2) {
                let offset = match &chunk[0] {
                    DisasmOperand::U(n) => u32::try_from(*n)
                        .map_err(|_| mismatch(op, "offset", "offset overflows u32"))?,
                    other => {
                        return Err(mismatch(
                            op,
                            "offset",
                            &format!(
                                "expected U for update_record offset, got {:?}",
                                std::mem::discriminant(other)
                            ),
                        ));
                    }
                };
                let val = lower_operand_val(op, &chunk[1], "val", atom_table)?;
                updates.push((offset, val));
            }
            out.push(Instruction::UpdateRecord {
                size,
                src,
                dst,
                updates,
            });
        }

        // ------------------------------------------------------------------
        // wait_timeout/2 -- block until message or timeout.
        //
        // Operands: start_label, timeout_value (integer ms or atom 'infinity').
        //
        // OTP source: erts/emulator/beam/emu/msg_instrs.tab wait_timeout_*.
        // ------------------------------------------------------------------
        "wait_timeout" => {
            expect_arg_count(op, args, 2)?;
            let start = require_label(op, args, 0, "start")?;
            let timeout = lower_operand(op, args, 1, "timeout", atom_table)?;
            out.push(Instruction::WaitTimeout { start, timeout });
        }

        // ------------------------------------------------------------------
        // timeout/0 -- receive-timeout expiry marker.
        //
        // OTP source: erts/emulator/beam/emu/msg_instrs.tab timeout/0.
        // ------------------------------------------------------------------
        "timeout" => {
            expect_arg_count(op, args, 0)?;
            out.push(Instruction::Timeout);
        }

        // ==================================================================
        // Additional guards and data operations
        // ==================================================================

        // ------------------------------------------------------------------
        // is_nonempty_list/2 -- type-test guard; branch to fail if src is not
        // a cons cell.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab is_nonempty_list/2.
        // Semantics: if (is_not_list($Src)) { $FAIL($Fail); }
        // (`is_not_list` checks the cons tag, rejecting nil.)
        // ------------------------------------------------------------------
        "is_nonempty_list" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsNonemptyList { fail, src });
        }

        // ------------------------------------------------------------------
        // badrecord/1 -- raise error:{badrecord, Src}.
        //
        // Emitted by the compiler after a failed is_tagged_tuple guard when
        // the value was a tuple but not the expected record shape.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab badrecord/1.
        // Semantics: c_p->fvalue = $Src; c_p->freason = EXC_BADRECORD;
        //            goto find_func_info;
        // ------------------------------------------------------------------
        "badrecord" => {
            expect_arg_count(op, args, 1)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            out.push(Instruction::BadRecord { src });
        }

        // ------------------------------------------------------------------
        // catch/2 -- push catch frame; store handler label in Y register.
        //
        // Operands: Y-register slot, handler label.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab catch/2.
        // Semantics: c_p->catches++; $Y = $Fail;
        // ------------------------------------------------------------------
        "catch" => {
            expect_arg_count(op, args, 2)?;
            let y = require_y_reg(op, args, 0, "y")?;
            let fail = require_label(op, args, 1, "fail")?;
            out.push(Instruction::Catch { y, fail });
        }

        // ------------------------------------------------------------------
        // catch_end/1 -- pop catch frame; transform exception if present.
        //
        // Operand: Y-register slot (identifies the frame to pop).
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab catch_end/1.
        // ------------------------------------------------------------------
        "catch_end" => {
            expect_arg_count(op, args, 1)?;
            let y = require_y_reg(op, args, 0, "y")?;
            out.push(Instruction::CatchEnd { y });
        }

        // ------------------------------------------------------------------
        // try/2 -- push try frame; store handler label in Y register.
        //
        // Operands: Y-register slot, handler label.
        //
        // OTP source: `try` is the same instruction as `catch` at bytecode
        // level in modern OTP; the compiler emits `try` and `try_case` /
        // `try_end` for the structured try/catch syntax, and `catch` /
        // `catch_end` for the legacy catch form.
        // ------------------------------------------------------------------
        "try" => {
            expect_arg_count(op, args, 2)?;
            let y = require_y_reg(op, args, 0, "y")?;
            let fail = require_label(op, args, 1, "fail")?;
            out.push(Instruction::Try { y, fail });
        }

        // ------------------------------------------------------------------
        // try_case/1 -- enter try exception handler; X[0] = X[3] (class).
        //
        // Operand: Y-register slot (identifies the frame to pop).
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab try_case/1.
        // Semantics: $try_end($Y); x(0) = x(3);
        // ------------------------------------------------------------------
        "try_case" => {
            expect_arg_count(op, args, 1)?;
            let y = require_y_reg(op, args, 0, "y")?;
            out.push(Instruction::TryCase { y });
        }

        // ------------------------------------------------------------------
        // try_end/1 -- pop try frame on normal (non-exception) exit.
        //
        // Operand: Y-register slot (identifies the frame to pop).
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab try_end/1.
        // Semantics: c_p->catches--; make_blank($Y);
        // ------------------------------------------------------------------
        "try_end" => {
            expect_arg_count(op, args, 1)?;
            let y = require_y_reg(op, args, 0, "y")?;
            out.push(Instruction::TryEnd { y });
        }

        // ------------------------------------------------------------------
        // raise/2 -- re-raise an exception; opcode 108 (OTP genop.tab).
        //
        // Operands: [trace_src, reason_src].
        //   - trace_src: the stacktrace (typically X[2] or nil).
        //   - reason_src: the exception reason/value (typically X[1]).
        // The exception class is implicitly X[0] (set by a preceding try_case).
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab i_raise.
        // Semantics: raise_trace = x(2); raise_value = x(1); goto find_func_info;
        // ------------------------------------------------------------------
        "raise" => {
            expect_arg_count(op, args, 2)?;
            let trace = lower_operand(op, args, 0, "trace", atom_table)?;
            let reason = lower_operand(op, args, 1, "reason", atom_table)?;
            out.push(Instruction::Raise { trace, reason });
        }

        // ------------------------------------------------------------------
        // make_fun3 {Lambda, Dst, {list, EnvOperands}} -- build a closure.
        //
        // Operands: [Lambda, Dst, List(env_operands)].
        //   - Lambda: resolved from FunT; carries module/function/arity/
        //     label/index/old_index/num_free/old_uniq.
        //   - Dst: destination register for the closure.
        //   - EnvList: List of env operands (length == Lambda.num_free).
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab i_make_fun3.
        // Semantics: allocate ErlFunThing with num_free env slots from regs.
        // ------------------------------------------------------------------
        "make_fun3" => {
            expect_arg_count(op, args, 3)?;
            // Arg 0: Lambda from FunT.
            let lambda = match get_arg(op, args, 0, "lambda")? {
                DisasmOperand::Lambda(lam) => lam.clone(),
                other => {
                    return Err(mismatch(
                        op,
                        "lambda",
                        &format!("expected Lambda, got {:?}", std::mem::discriminant(other)),
                    ));
                }
            };
            let source_ordinal = usize::try_from(lambda.old_index)
                .map_err(|_| mismatch(op, "old_index", "FunT table position does not fit usize"))?;
            let source = local_funs
                .source
                .get(source_ordinal)
                .ok_or_else(|| mismatch(op, "lambda", "FunT table position is out of range"))?;
            if source != &lambda {
                return Err(mismatch(
                    op,
                    "lambda",
                    "instruction lambda does not equal its complete FunT row",
                ));
            }
            let source_row = &local_funs.declarations.rows()[source_ordinal];
            let (first, last) = local_funs
                .declarations
                .canonical_projection(source_row.index, source_row.callable_arity)
                .expect("validated FunT row has one canonical projection");
            // Arg 1: destination register.
            let dst = require_dst_reg(op, args, 1, "dst")?;
            // Arg 2: List of environment operands (num_free items).
            let env_list = match get_arg(op, args, 2, "env")? {
                DisasmOperand::List(items) => items.clone(),
                other => {
                    return Err(mismatch(
                        op,
                        "env",
                        &format!(
                            "expected List for env operands, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            if env_list.len() != source_row.num_free as usize {
                return Err(mismatch(
                    op,
                    "env",
                    "environment length does not equal the FunT row num_free",
                ));
            }
            let mut env = Vec::with_capacity(env_list.len());
            for item in &env_list {
                env.push(lower_operand_val(op, item, "env_item", atom_table)?);
            }
            out.push(Instruction::MakeFun3(Box::new(MakeFun3Args {
                module: atom_table.try_lower_atom(&lambda.module)?,
                function: last.function.clone(),
                arity: source_row.callable_arity,
                fun_label: last.fun_label,
                num_free: source_row.num_free,
                dst,
                env,
                index: source_row.index,
                old_index: first.old_index,
                old_uniq: first.old_uniq,
            })));
        }

        // ------------------------------------------------------------------
        // call_fun/1 -- call fun in X[arity] with X[0..arity-1] as args.
        //
        // Operand: U(arity).
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab i_call_fun.
        // Semantics: fun term is in X[arity]; args in X[0..arity-1].
        // ------------------------------------------------------------------
        "call_fun" => {
            expect_arg_count(op, args, 1)?;
            let arity = require_u(op, args, 0, "arity")?;
            out.push(Instruction::CallFun { arity });
        }

        // ------------------------------------------------------------------
        // call_fun2 {Tag, Arity, FunReg} -- call fun with type annotation.
        //
        // Operands: [Tag, U(arity), FunReg].
        //   - Tag: Lambda or Atom annotation (used by JIT; ignored here).
        //   - Arity: call arity (U).
        //   - FunReg: register holding the fun term.
        //
        // DREAM treats call_fun2 identically to call_fun at the interpreted
        // level; the type annotation is a JIT hint only.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab i_call_fun2.
        // ------------------------------------------------------------------
        "call_fun2" => {
            expect_arg_count(op, args, 3)?;
            // Arg 0: tag (Lambda or Atom annotation -- skip at IR level).
            let arity = require_u(op, args, 1, "arity")?;
            let fun_reg = require_dst_reg(op, args, 2, "fun_reg")?;
            out.push(Instruction::CallFun2 { arity, fun_reg });
        }

        // ------------------------------------------------------------------
        // apply/1 -- apply M:F(args) where M=X[arity], F=X[arity+1].
        //
        // Operand: U(arity) -- the argument count; M and F are in X[arity]
        // and X[arity+1] respectively.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab i_apply.
        // Semantics: M = reg(arity); F = reg(arity+1); call M:F(X[0..arity-1]).
        // ------------------------------------------------------------------
        "apply" => {
            expect_arg_count(op, args, 1)?;
            let arity = require_u(op, args, 0, "arity")?;
            out.push(Instruction::Apply { arity });
        }

        // ------------------------------------------------------------------
        // apply_last/2 -- tail-call M:F(args) then deallocate.
        //
        // Operands: [U(arity), U(dealloc)].
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab i_apply_last.
        // ------------------------------------------------------------------
        "apply_last" => {
            expect_arg_count(op, args, 2)?;
            let arity = require_u(op, args, 0, "arity")?;
            let dealloc = require_u_as_u16(op, args, 1, "dealloc")?;
            out.push(Instruction::ApplyLast { arity, dealloc });
        }

        // ==================================================================
        // Tuple guards and receive markers
        // ==================================================================

        // ------------------------------------------------------------------
        // test_arity/3 -- tuple arity guard.
        //
        // Operands: [Fail, Src, U(arity)].
        //
        // Always follows an `is_tuple` test.  Branches to `fail` if the
        // tuple in `src` does not have exactly `arity` elements.
        //
        // OTP source: erts/emulator/beam/emu/instrs.tab test_arity/3.
        // ------------------------------------------------------------------
        "test_arity" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            let arity = require_u(op, args, 2, "arity")?;
            out.push(Instruction::TestArity { fail, src, arity });
        }

        // ------------------------------------------------------------------
        // recv_marker_reserve/1 -- reserve a receive marker slot.
        //
        // Operand: Dst register (X or Y).
        //
        // OTP source: erts/emulator/beam/emu/msg_instrs.tab
        // recv_marker_reserve(Dst) { $Dst = erts_msgq_recv_marker_insert(c_p); }
        //
        // The marker optimization is not implemented. The interpreter stores
        // OTP's `undefined` no-marker sentinel in Dst.
        // ------------------------------------------------------------------
        "recv_marker_reserve" => {
            expect_arg_count(op, args, 1)?;
            let dst = require_dst_reg(op, args, 0, "dst")?;
            out.push(Instruction::RecvMarkerReserve { dst });
        }

        // ------------------------------------------------------------------
        // recv_marker_bind/2 -- bind marker to a reference.
        //
        // Operands: [MarkerReg, ReferenceReg].
        //
        // OTP source: erts/emulator/beam/emu/msg_instrs.tab
        // recv_marker_bind(Marker, Reference) { erts_msgq_recv_marker_bind(...); }
        //
        // Currently a no-op because DREAM has no receive-marker cursor.
        // ------------------------------------------------------------------
        "recv_marker_bind" => {
            expect_arg_count(op, args, 2)?;
            let marker = require_dst_reg(op, args, 0, "marker")?;
            let reference = require_dst_reg(op, args, 1, "reference")?;
            out.push(Instruction::RecvMarkerBind { marker, reference });
        }

        // ------------------------------------------------------------------
        // recv_marker_clear/1 -- release a receive marker.
        //
        // Operand: ReferenceReg.
        //
        // OTP source: erts/emulator/beam/emu/msg_instrs.tab
        // recv_marker_clear(Reference) { erts_msgq_recv_marker_clear(...); }
        //
        // Currently a no-op because DREAM has no receive-marker cursor.
        // ------------------------------------------------------------------
        "recv_marker_clear" => {
            expect_arg_count(op, args, 1)?;
            let reference = require_dst_reg(op, args, 0, "reference")?;
            out.push(Instruction::RecvMarkerClear { reference });
        }

        // ------------------------------------------------------------------
        // recv_marker_use/1 -- activate a reserved marker.
        //
        // Operand: ReferenceReg.
        //
        // OTP source: erts/emulator/beam/emu/msg_instrs.tab
        // recv_marker_use(Reference) { erts_msgq_recv_marker_set_save(...); }
        //
        // Currently a no-op because DREAM has no receive-marker cursor.
        // ------------------------------------------------------------------
        "recv_marker_use" => {
            expect_arg_count(op, args, 1)?;
            let reference = require_dst_reg(op, args, 0, "reference")?;
            out.push(Instruction::RecvMarkerUse { reference });
        }

        // ------------------------------------------------------------------
        // bs_start_match3/4 + bs_start_match4/4 -- begin a binary match context.
        //
        // bs_start_match3 raw operands: [Fail, Src, U(live), Dst].
        //   OTP source: erts/emulator/beam/emu/ops.tab:1246 (bs_start_match3
        //   Fail Bin Live Ctx). This is the form OTP 28 emits in .beam files;
        //   bs_start_match4 lowers to it at load time, so the .beam carries the
        //   3-form directly.
        //
        // bs_start_match4 raw operands: [Fail, U(live), Src, Dst].
        //   OTP source: erts/emulator/beam/emu/ops.tab:1240 (bs_start_match4
        //   Fail Live Src Ctx). Handled for completeness.
        //
        // Fail may be `no_fail` or `resume` instead of a label. OTP assigns
        // distinct allocation and control contracts to those atoms, so the
        // typed IR retains the mode rather than collapsing both to label 0.
        // ------------------------------------------------------------------
        "bs_start_match3" => {
            expect_arg_count(op, args, 4)?;
            let mode = lower_bs_start_mode(op, args, 0)?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            let live = require_u(op, args, 2, "live")?;
            let dst = require_dst_reg(op, args, 3, "dst")?;
            out.push(Instruction::BsStartMatch3 {
                mode,
                src,
                live,
                dst,
            });
        }
        "bs_start_match4" => {
            expect_arg_count(op, args, 4)?;
            let mode = lower_bs_start_mode(op, args, 0)?;
            let live = require_u(op, args, 1, "live")?;
            let src = lower_operand(op, args, 2, "src", atom_table)?;
            let dst = require_dst_reg(op, args, 3, "dst")?;
            out.push(Instruction::BsStartMatch4 {
                mode,
                live,
                src,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // bs_get_tail/3 -- extract remaining binary tail from a match context.
        //
        // Raw operands: [Src, Dst, U(live)].
        //
        // OTP source: erts/emulator/beam/emu/bs_instrs.tab i_bs_get_tail.
        // ------------------------------------------------------------------
        "bs_get_tail" => {
            expect_arg_count(op, args, 3)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            let dst = require_dst_reg(op, args, 1, "dst")?;
            let live = require_u(op, args, 2, "live")?;
            out.push(Instruction::BsGetTail { src, dst, live });
        }

        // ------------------------------------------------------------------
        // bs_get_position/3 -- save the current match position into a register.
        // Raw operands: [Ctx, Dst, U(live)].
        // OTP source: erts/emulator/beam/emu/ops.tab:1275 i_bs_get_position.
        // ------------------------------------------------------------------
        "bs_get_position" => {
            expect_arg_count(op, args, 3)?;
            let ctx = lower_operand(op, args, 0, "ctx", atom_table)?;
            let dst = require_dst_reg(op, args, 1, "dst")?;
            let live = require_u(op, args, 2, "live")?;
            out.push(Instruction::BsGetPosition { ctx, dst, live });
        }

        // ------------------------------------------------------------------
        // bs_set_position/2 -- restore a saved match position.
        // Raw operands: [Ctx, Pos].
        // OTP source: erts/emulator/beam/emu/ops.tab:1277 bs_set_position.
        // ------------------------------------------------------------------
        "bs_set_position" => {
            expect_arg_count(op, args, 2)?;
            let ctx = lower_operand(op, args, 0, "ctx", atom_table)?;
            let pos = lower_operand(op, args, 1, "pos", atom_table)?;
            out.push(Instruction::BsSetPosition { ctx, pos });
        }

        // ------------------------------------------------------------------
        // bs_match/3 -- multi-command binary pattern match (OTP 25+ opcode).
        //
        // Raw operands: [Fail, Ctx, List(commands)]. The command list is a
        // flat operand sequence; each command begins with an atom selector.
        //
        // OTP source: erts/emulator/beam/emu/ops.tab:1102 bs_match; command
        // decode mirrors lib/compiler/src/beam_disasm.erl:1462
        // (resolve_bs_match_commands).
        // ------------------------------------------------------------------
        "bs_match" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ctx = lower_operand(op, args, 1, "ctx", atom_table)?;
            let cmd_list = match get_arg(op, args, 2, "commands")? {
                DisasmOperand::List(items) => items,
                other => {
                    return Err(mismatch(
                        op,
                        "commands",
                        &format!(
                            "expected List for bs_match commands, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            let commands = lower_bs_match_commands(op, cmd_list)?;
            out.push(Instruction::BsMatch {
                fail,
                ctx,
                commands,
            });
        }

        // ------------------------------------------------------------------
        // bs_create_bin/6 -- combined binary construction (OTP 25+ opcode).
        //
        // Raw operands: [Fail, U(alloc), U(live), U(unit), Dst, List(segs)].
        // The segment op-list is a flat sequence of 6-operand groups
        // [Type, Seg, Unit, Flags, Val, Size]; the erly resolve pass has
        // already upgraded {string} segments' Val to Operand::String.
        //
        // OTP source: erts/emulator/beam/emu/ops.tab bs_create_bin; op-list
        // shape per lib/compiler/src/beam_disasm.erl:1444
        // (resolve_bs_create_bin_list) and beam_ssa_codegen.erl:1908
        // (bs_args). Verified against OTP 28.3: binary construction emits
        // ONLY bs_create_bin (no legacy bs_init/bs_put).
        // ------------------------------------------------------------------
        "bs_create_bin" => {
            expect_arg_count(op, args, 6)?;
            let fail = require_label(op, args, 0, "fail")?;
            // Per OTP 28: alloc is `{u,Heap}` in beam_disasm:resolve_inst, but
            // the BEAM compact-term tag z=3 (alloc list) is also accepted at
            // this position when the build needs fun / float / extra-words
            // allocation. erly decodes the z=3 form as Operand::AllocList
            // directly, OTP's resolve_alloc_list sums word counts inline.
            // DREAM doesn't use the field (heap hint); we sum words for parity
            // with OTP's get_alloc semantics so a debug consumer sees a sane
            // number, and accept either shape.
            let alloc = require_u_or_alloc_words(op, args, 1, "alloc")?;
            let live = require_u(op, args, 2, "live")?;
            let unit = require_u(op, args, 3, "unit")?;
            let dst = require_dst_reg(op, args, 4, "dst")?;
            let seg_list = match get_arg(op, args, 5, "segments")? {
                DisasmOperand::List(items) => items,
                other => {
                    return Err(mismatch(
                        op,
                        "segments",
                        &format!(
                            "expected List for bs_create_bin segments, got {:?}",
                            std::mem::discriminant(other)
                        ),
                    ));
                }
            };
            let segments = lower_bs_create_bin_segments(op, seg_list, atom_table)?;
            out.push(Instruction::BsCreateBin {
                fail,
                alloc,
                live,
                unit,
                dst,
                segments,
            });
        }

        // ------------------------------------------------------------------
        // bs_skip_bits2/5 -- legacy skip-bits in a match context.
        //
        // Operands: Fail Ms Sz Unit Flags. The flags operand is ignored --
        // skip semantics carry no bit-layout; only the position advances.
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1208`.
        // ------------------------------------------------------------------
        "bs_skip_bits2" => {
            expect_arg_count(op, args, 5)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            let size = lower_operand(op, args, 2, "size", atom_table)?;
            let unit = require_u(op, args, 3, "unit")?;
            // args[4] = Flags; ignored (skip carries no layout).
            out.push(Instruction::BsSkipBits2 {
                fail,
                ms,
                size,
                unit,
            });
        }

        // ------------------------------------------------------------------
        // bs_test_tail2/3 -- assert the match context has exactly N bits
        // remaining; branch to fail if not.
        //
        // Operands: Fail Ms Bits. `Bits` is a compile-time unsigned literal
        // (`u`) -- the exact bit count.
        //
        // OTP source: `lib/compiler/src/genop.tab:451` (opcode 121, arity 3);
        // `lib/compiler/src/beam_disasm.erl:1141` (resolve_inst form);
        // JIT implementation: `erts/emulator/beam/jit/x86/instr_bs.cpp:379`.
        //
        // The OTP 25+ compiler folds this into `ensure_exactly` inside a
        // `bs_match` command list. The standalone opcode remains in `.beam`
        // files compiled with OTP <= 24 and must be handled for backward
        // compat.
        // ------------------------------------------------------------------
        "bs_test_tail2" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            let bits = require_u(op, args, 2, "bits")?;
            out.push(Instruction::BsTestTail2 {
                fail,
                ms,
                bits: bits as u64,
            });
        }

        // ------------------------------------------------------------------
        // bs_match_string/4 -- match a literal byte string in the match
        // context.
        //
        // Operands: Fail Ms Bits String. `Bits` is the count of bits the
        // string covers (`u`); `String` is the `StrT`-resolved byte buffer
        // (Operand::String).
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1305`.
        // ------------------------------------------------------------------
        "bs_match_string" => {
            expect_arg_count(op, args, 4)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            let bits = require_u(op, args, 2, "bits")?;
            let string = match get_arg(op, args, 3, "string")? {
                DisasmOperand::String(s) => s.clone(),
                other => {
                    return Err(IrError::OperandMismatch {
                        opcode: op,
                        reason: format!(
                            "bs_match_string operand 3 (string): expected String literal, got {other:?}"
                        ),
                    });
                }
            };
            out.push(Instruction::BsMatchString {
                fail,
                ms,
                bits,
                string,
            });
        }

        // ------------------------------------------------------------------
        // bs_get_integer2/7 -- legacy fixed-size integer extract from a
        // match context.
        //
        // Operands: Fail Ms Live Sz Unit Flags Dst. `Sz` is `sq` (source
        // or literal) -- a register read or an integer literal. The OTP 28
        // compiler emits this for cases bs_match's Integer command can't
        // consume; Elixir.URI.beam is the Phase 5 surface.
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1163`.
        // ------------------------------------------------------------------
        "bs_get_integer2" => {
            expect_arg_count(op, args, 7)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            let live = require_u(op, args, 2, "live")?;
            let size = lower_operand(op, args, 3, "size", atom_table)?;
            let unit = require_u(op, args, 4, "unit")?;
            let flags = bs_flags(op, args, 5, "flags")?;
            let dst = require_dst_reg(op, args, 6, "dst")?;
            out.push(Instruction::BsGetInteger2 {
                fail,
                ms,
                live,
                size,
                unit,
                flags,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // bs_get_float2/7 -- legacy fixed-size float extract from a match
        // context. Sibling of bs_get_integer2; the bs_match command list
        // does not fold floats.
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1180`.
        // ------------------------------------------------------------------
        "bs_get_float2" => {
            expect_arg_count(op, args, 7)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            let live = require_u(op, args, 2, "live")?;
            let size = lower_operand(op, args, 3, "size", atom_table)?;
            let unit = require_u(op, args, 4, "unit")?;
            let flags = bs_flags(op, args, 5, "flags")?;
            let dst = require_dst_reg(op, args, 6, "dst")?;
            out.push(Instruction::BsGetFloat2 {
                fail,
                ms,
                live,
                size,
                unit,
                flags,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // bs_get_binary2/7 -- legacy fixed-size binary extract from a match
        // context.
        //
        // Operands: Fail Ms Live Sz Unit Flags Dst. `Sz` is `sq` (source or
        // literal): an integer (unit count), a register, or the atom `all`
        // (take all remaining bits). The atom case is split out into the
        // `size_all` flag so the interpreter does not have to compare against
        // an interned atom every dispatch.
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1190`.
        // ------------------------------------------------------------------
        "bs_get_binary2" => {
            expect_arg_count(op, args, 7)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            let live = require_u(op, args, 2, "live")?;
            let (size, size_all) = match get_arg(op, args, 3, "size")? {
                DisasmOperand::Atom(Some(a)) if a.as_str() == "all" => {
                    // Placeholder size operand; ignored when size_all is set.
                    (owned_literal(Term::from(0i64)), true)
                }
                raw => (lower_operand_val(op, raw, "size", atom_table)?, false),
            };
            let unit = require_u(op, args, 4, "unit")?;
            let flags = bs_flags(op, args, 5, "flags")?;
            let dst = require_dst_reg(op, args, 6, "dst")?;
            out.push(Instruction::BsGetBinary2 {
                fail,
                ms,
                live,
                size,
                size_all,
                unit,
                flags,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // bs_get_utf8/5 -- one UTF-8 code point from a match context.
        //
        // Operands: Fail Ms Live Flags Dst. OTP rewrites this to
        // `i_bs_get_utf8 Ms Fail Dst` (`ops.tab:1286`), dropping Live (GC
        // hint) and Flags (UTF-8 carries no endianness). DREAM lowers
        // directly to that shape.
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1286`.
        // ------------------------------------------------------------------
        "bs_get_utf8" => {
            expect_arg_count(op, args, 5)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            // args[2] = Live (GC hint); args[3] = Flags (no UTF-8 endianness);
            // both intentionally dropped.
            let dst = require_dst_reg(op, args, 4, "dst")?;
            out.push(Instruction::BsGetUtf8 { fail, ms, dst });
        }

        // ------------------------------------------------------------------
        // bs_skip_utf8/4 -- decode + discard one UTF-8 code point.
        //
        // Operands: Fail Ms Live Flags. OTP rewrites this to
        // `i_bs_get_utf8 Ms Fail x` (`ops.tab:1287`), routing through the
        // same body as `bs_get_utf8` with the scratch X register as the
        // destination. DREAM models the skip explicitly to avoid a
        // scratch-register convention -- the helper decodes, commits the
        // context advance on success, and never writes a destination.
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1287`.
        // ------------------------------------------------------------------
        "bs_skip_utf8" => {
            expect_arg_count(op, args, 4)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            // args[2] = Live (GC hint); args[3] = Flags (no UTF-8 endianness);
            // both intentionally dropped.
            out.push(Instruction::BsSkipUtf8 { fail, ms });
        }

        // ------------------------------------------------------------------
        // bs_get_utf16/5 -- one UTF-16 code point from a match context.
        //
        // Operands: Fail Ms Live Flags Dst. OTP's `ops.tab:1291` rewrite
        // expands to a get_utf16(...) macro; DREAM keeps Flags because
        // UTF-16 carries an endianness choice but drops the Live GC hint.
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1291`.
        // ------------------------------------------------------------------
        "bs_get_utf16" => {
            expect_arg_count(op, args, 5)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            // args[2] = Live (GC hint), dropped.
            let flags = bs_flags(op, args, 3, "flags")?;
            let dst = require_dst_reg(op, args, 4, "dst")?;
            out.push(Instruction::BsGetUtf16 {
                fail,
                ms,
                flags,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // bs_get_utf32/5 -- one UTF-32 code point from a match context.
        //
        // Operands: Fail Ms Live Flags Dst. OTP composes this from
        // bs_get_integer2 + i_bs_validate_unicode_retract (ops.tab:1296);
        // DREAM folds the read + validate into a single IR variant whose
        // interp handler commits only on a successful validation. Live is
        // dropped (GC hint).
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1296`.
        // ------------------------------------------------------------------
        "bs_get_utf32" => {
            expect_arg_count(op, args, 5)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            // args[2] = Live (GC hint), dropped.
            let flags = bs_flags(op, args, 3, "flags")?;
            let dst = require_dst_reg(op, args, 4, "dst")?;
            out.push(Instruction::BsGetUtf32 {
                fail,
                ms,
                flags,
                dst,
            });
        }

        // ------------------------------------------------------------------
        // bs_skip_utf16/4 -- decode + discard one UTF-16 code point.
        //
        // Operands: Fail Ms Unit Flags. OTP's `emu/ops.tab:1292` rewrites
        // this to `bs_get_utf16 Fail Ms Unit Flags x`, routing through the
        // same `erts_bs_get_utf16` body with the scratch X register as the
        // destination. DREAM models the skip explicitly to avoid a
        // scratch-register convention -- the handler decodes, commits the
        // context advance on success, and never writes a destination.
        // Flags carry the endianness choice (BSF_LITTLE); Unit is always 8
        // for UTF-16 and is dropped.
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1292`.
        // ------------------------------------------------------------------
        "bs_skip_utf16" => {
            expect_arg_count(op, args, 4)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            // args[2] = Unit (always 8 for UTF-16), dropped.
            let flags = bs_flags(op, args, 3, "flags")?;
            out.push(Instruction::BsSkipUtf16 { fail, ms, flags });
        }

        // ------------------------------------------------------------------
        // bs_skip_utf32/4 -- decode + discard one UTF-32 code point.
        //
        // Operands: Fail Ms Live Flags. OTP's `emu/ops.tab:1305` rewrites
        // this to a `bs_get_integer2 + i_bs_validate_unicode_retract` pair
        // (speculative 32-bit read + codepoint validation with retract on
        // failure). DREAM folds the read + validate into a single IR variant
        // with commit-on-success semantics (same strategy as BsGetUtf32).
        // Live is the GC hint, dropped.
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1305`.
        // ------------------------------------------------------------------
        "bs_skip_utf32" => {
            expect_arg_count(op, args, 4)?;
            let fail = require_label(op, args, 0, "fail")?;
            let ms = lower_operand(op, args, 1, "ms", atom_table)?;
            // args[2] = Live (GC hint), dropped.
            let flags = bs_flags(op, args, 3, "flags")?;
            out.push(Instruction::BsSkipUtf32 { fail, ms, flags });
        }

        // ------------------------------------------------------------------
        // bs_init_writable/0 -- initialise a writable binary in X(0).
        //
        // Zero-arity opcode; the size source and destination wrapper moves
        // are emitted by the compiler around it (see the Instruction docs).
        // The IR variant carries no operands -- the interpreter overwrites
        // X(0) with an empty binary directly.
        //
        // OTP source: `erts/emulator/beam/emu/ops.tab:1321`.
        // ------------------------------------------------------------------
        "bs_init_writable" => {
            expect_arg_count(op, args, 0)?;
            out.push(Instruction::BsInitWritable);
        }

        // ------------------------------------------------------------------
        // Additional type tests and exception operations.
        // ------------------------------------------------------------------

        // is_ne_exact/3 -- branches to fail if a =:= b.
        // OTP source: opcode 44.
        "is_ne_exact" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let a = lower_operand(op, args, 1, "a", atom_table)?;
            let b = lower_operand(op, args, 2, "b", atom_table)?;
            out.push(Instruction::IsNeExact { fail, a, b });
        }

        // is_eq/3 -- structural equality (==, with numeric coercion).
        // OTP source: opcode 41.
        "is_eq" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let a = lower_operand(op, args, 1, "a", atom_table)?;
            let b = lower_operand(op, args, 2, "b", atom_table)?;
            out.push(Instruction::IsEq { fail, a, b });
        }

        // is_ne/3 -- structural inequality (/=).
        // OTP source: opcode 42.
        "is_ne" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let a = lower_operand(op, args, 1, "a", atom_table)?;
            let b = lower_operand(op, args, 2, "b", atom_table)?;
            out.push(Instruction::IsNe { fail, a, b });
        }

        // is_float/2
        // OTP source: opcode 46.
        "is_float" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsFloat { fail, src });
        }

        // is_number/2 -- integer or float.
        // OTP source: opcode 47.
        "is_number" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsNumber { fail, src });
        }

        // is_reference/2
        // OTP source: opcode 50.
        "is_reference" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsReference { fail, src });
        }

        // is_port/2
        // OTP source: opcode 51.
        "is_port" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsPort { fail, src });
        }

        // is_binary/2
        // OTP source: opcode 53.
        "is_binary" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsBinary { fail, src });
        }

        // is_function/2 -- any-arity fun test.
        // OTP source: opcode 77.
        "is_function" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsFunction { fail, src });
        }

        // is_function2/3 -- fun test with arity check.
        // OTP source: opcode 115.
        "is_function2" => {
            expect_arg_count(op, args, 3)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            let arity = lower_operand(op, args, 2, "arity", atom_table)?;
            out.push(Instruction::IsFunction2 { fail, src, arity });
        }

        // is_boolean/2 -- atom true or false.
        // OTP source: opcode 114.
        "is_boolean" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsBoolean { fail, src });
        }

        // is_bitstr/2 -- bitstring (binary or sub-binary).
        // OTP source: opcode 129. `is_bitstr` is the only spelling: it is
        // what `genop.tab` names and what `beam_disasm` resolves to, so
        // there is no `is_bitstring` opcode to alias.
        "is_bitstr" => {
            expect_arg_count(op, args, 2)?;
            let fail = require_label(op, args, 0, "fail")?;
            let src = lower_operand(op, args, 1, "src", atom_table)?;
            out.push(Instruction::IsBitstring { fail, src });
        }

        // badmatch/1 -- raise error:{badmatch, Src}.
        // OTP source: opcode 72.
        "badmatch" => {
            expect_arg_count(op, args, 1)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            out.push(Instruction::Badmatch { src });
        }

        // raw_raise/0 -- re-raise current exception from X[0]/X[1]/X[2].
        // OTP source: opcode 161.
        "raw_raise" => {
            expect_arg_count(op, args, 0)?;
            out.push(Instruction::RawRaise);
        }

        // build_stacktrace/0 -- build a proper stacktrace list from X[0].
        // OTP source: opcode 160.
        "build_stacktrace" => {
            expect_arg_count(op, args, 0)?;
            out.push(Instruction::BuildStacktrace);
        }

        // nif_start/0 -- compile-time marker for functions whose body is a
        // NIF stub. The post-pass rewrites this marker when the function has a
        // registered native BIF; otherwise the compiler stub remains active.
        // OTP opcode 179.
        "nif_start" => {
            expect_arg_count(op, args, 0)?;
            out.push(Instruction::NifStart);
        }

        // on_load/0 -- compile-time marker for the `-on_load(F/0).` callback.
        // The code server records the containing function and the scheduler
        // runs it while the module is staged. The marker itself has no dispatch
        // effect. OTP opcode 149.
        "on_load" => {
            expect_arg_count(op, args, 0)?;
            out.push(Instruction::OnLoad);
        }

        // try_case_end/1 -- raise error:{try_clause, Src} when no try-of clause matches.
        // OTP source: opcode 107.
        "try_case_end" => {
            expect_arg_count(op, args, 1)?;
            let src = lower_operand(op, args, 0, "src", atom_table)?;
            out.push(Instruction::TryCaseEnd { src });
        }

        // if_end/0 -- raise error:if_clause when no if clause matches.
        // OTP source: opcode 73.
        "if_end" => {
            expect_arg_count(op, args, 0)?;
            out.push(Instruction::IfEnd);
        }

        // ------------------------------------------------------------------
        // All other opcodes: unsupported.
        // ------------------------------------------------------------------
        _ => return Err(IrError::UnsupportedOpcode(op)),
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Binary-match lowering helpers
// ---------------------------------------------------------------------------

/// Lower the exact source mode of a `bs_start_match*` instruction.
fn lower_bs_start_mode(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
) -> Result<BsStartMode, IrError> {
    match get_arg(op, args, pos, "fail")? {
        DisasmOperand::Label(n) => Ok(BsStartMode::Branch(Label(*n))),
        DisasmOperand::Atom(Some(atom)) if atom.as_str() == "no_fail" => Ok(BsStartMode::NoFail),
        DisasmOperand::Atom(Some(atom)) if atom.as_str() == "resume" => Ok(BsStartMode::Resume),
        DisasmOperand::Atom(Some(atom)) => Err(mismatch(
            op,
            "fail",
            &format!(
                "expected no_fail or resume atom for bs_start_match mode, got {}",
                atom.as_str()
            ),
        )),
        other => Err(mismatch(
            op,
            "fail",
            &format!(
                "expected Label, no_fail, or resume for bs_start_match mode, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
    }
}

/// Decode the flat `bs_match` command list into typed [`BsMatchCommand`]s.
///
/// The list is a flat operand sequence; each command begins with an atom
/// selector that determines how many of the following operands it consumes.
fn lower_bs_match_commands(
    op: Opcode,
    items: &[DisasmOperand],
) -> Result<Vec<BsMatchCommand>, IrError> {
    let mut cmds = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let selector = match &items[i] {
            DisasmOperand::Atom(Some(a)) => a.as_str(),
            other => {
                return Err(mismatch(
                    op,
                    "bs_match command",
                    &format!(
                        "expected atom selector, got {:?}",
                        std::mem::discriminant(other)
                    ),
                ));
            }
        };
        i += 1;
        match selector {
            // {ensure_at_least, Size, Unit}
            "ensure_at_least" => {
                let size = bs_bit_count(op, items, i, "ensure_at_least size")?;
                let unit = bs_u32(op, items, i + 1, "ensure_at_least unit")?;
                i += 2;
                cmds.push(match size {
                    BsBitCount::Fits(size) => BsMatchCommand::EnsureAtLeast { size, unit },
                    BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {ensure_exactly, Stride}
            "ensure_exactly" => {
                let stride = bs_bit_count(op, items, i, "ensure_exactly stride")?;
                i += 1;
                cmds.push(match stride {
                    BsBitCount::Fits(stride) => BsMatchCommand::EnsureExactly { stride },
                    BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {integer, Live, Flags, Size, Unit, Dst}
            "integer" => {
                let live = bs_u32(op, items, i, "integer live")?;
                let flags = bs_flags(op, items, i + 1, "integer flags")?;
                let size = bs_bit_count(op, items, i + 2, "integer size")?;
                let unit = bs_u32(op, items, i + 3, "integer unit")?;
                let dst = bs_reg(op, items, i + 4, "integer dst")?;
                i += 5;
                cmds.push(match bs_fixed_field_size(size, unit) {
                    BsBitCount::Fits(size) => BsMatchCommand::Integer {
                        live,
                        flags,
                        size,
                        unit,
                        dst,
                    },
                    BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {binary, Live, Flags, Size, Unit, Dst}; Size may be `all` (atom).
            "binary" => {
                let live = bs_u32(op, items, i, "binary live")?;
                let flags = bs_flags(op, items, i + 1, "binary flags")?;
                let size = bs_size_or_all(op, items, i + 2, "binary size")?;
                let unit = bs_u32(op, items, i + 3, "binary unit")?;
                let dst = bs_reg(op, items, i + 4, "binary dst")?;
                i += 5;
                cmds.push(match size {
                    BsSizeOrAll::All => BsMatchCommand::Binary {
                        live,
                        flags,
                        size: None,
                        unit,
                        dst,
                    },
                    BsSizeOrAll::Fits(size) => {
                        match bs_fixed_field_size(BsBitCount::Fits(size), unit) {
                            BsBitCount::Fits(size) => BsMatchCommand::Binary {
                                live,
                                flags,
                                size: Some(size),
                                unit,
                                dst,
                            },
                            BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                        }
                    }
                    BsSizeOrAll::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {'=:=', nil, Bits, Value}
            "=:=" => {
                bs_nil(op, items, i, "=:= live placeholder")?;
                let bits = bs_bit_count(op, items, i + 1, "=:= bits")?;
                let value = bs_i64(op, items, i + 2, "=:= value")?;
                i += 3;
                cmds.push(match bits {
                    BsBitCount::Fits(bits) => BsMatchCommand::Eq { bits, value },
                    BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {skip, Stride}
            "skip" => {
                let stride = bs_bit_count(op, items, i, "skip stride")?;
                i += 1;
                cmds.push(match stride {
                    BsBitCount::Fits(stride) => BsMatchCommand::Skip { stride },
                    BsBitCount::Unsatisfiable => BsMatchCommand::NeverMatches,
                });
            }
            // {get_tail, Live, Unit, Dst}
            "get_tail" => {
                let live = bs_u32(op, items, i, "get_tail live")?;
                let unit = bs_u32(op, items, i + 1, "get_tail unit")?;
                let dst = bs_reg(op, items, i + 2, "get_tail dst")?;
                i += 3;
                cmds.push(BsMatchCommand::GetTail { live, unit, dst });
            }
            // {utf8, Live, Flags, Dst} -- decode one UTF-8 code point.
            // OTP 29 emits standalone bs_get_utf8 instead; this arm is
            // present for forward-compat with compilers that fold utf8
            // into a bs_match command list.
            "utf8" => {
                let live = bs_u32(op, items, i, "utf8 live")?;
                let flags = bs_flags(op, items, i + 1, "utf8 flags")?;
                let dst = bs_reg(op, items, i + 2, "utf8 dst")?;
                i += 3;
                cmds.push(BsMatchCommand::Utf8 { live, flags, dst });
            }
            // {utf16, Live, Flags, Dst} -- decode one UTF-16 code point.
            "utf16" => {
                let live = bs_u32(op, items, i, "utf16 live")?;
                let flags = bs_flags(op, items, i + 1, "utf16 flags")?;
                let dst = bs_reg(op, items, i + 2, "utf16 dst")?;
                i += 3;
                cmds.push(BsMatchCommand::Utf16 { live, flags, dst });
            }
            // {utf32, Live, Flags, Dst} -- read 32 bits as a Unicode scalar.
            "utf32" => {
                let live = bs_u32(op, items, i, "utf32 live")?;
                let flags = bs_flags(op, items, i + 1, "utf32 flags")?;
                let dst = bs_reg(op, items, i + 2, "utf32 dst")?;
                i += 3;
                cmds.push(BsMatchCommand::Utf32 { live, flags, dst });
            }
            other => {
                return Err(mismatch(
                    op,
                    "bs_match command",
                    &format!("unsupported bs_match command `{other}`"),
                ));
            }
        }
    }
    Ok(cmds)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BsBitCount {
    Fits(u64),
    Unsatisfiable,
}

/// Classify the final width of a fixed integer or binary command.
///
/// OTP's `bs_match` generator multiplies the encoded size by its field unit
/// before issuing the fixed read. Compiler-produced commands are bounded to a
/// much smaller width, but a structurally valid hand-assembled command can
/// carry any unsigned-word pair. DREAM match contexts represent bit positions
/// with `usize`, so a positive product outside that domain cannot match any
/// representable context and lowers to [`BsBitCount::Unsatisfiable`].
fn bs_fixed_field_size(size: BsBitCount, unit: u32) -> BsBitCount {
    let BsBitCount::Fits(size) = size else {
        return BsBitCount::Unsatisfiable;
    };
    let bits = u128::from(size) * u128::from(unit);
    if usize::try_from(bits).is_ok() {
        BsBitCount::Fits(size)
    } else {
        BsBitCount::Unsatisfiable
    }
}

/// Read a non-negative bs_match bit count without truncating wide integers.
///
/// A positive value past `u64` is a valid compact-term operand whose match is
/// semantically impossible in DREAM's bounded bitstring representation. A
/// negative value is malformed at a size position and remains a typed loader
/// error. This classifier is deliberately local to combined bs_match command
/// lists; standalone dynamic field sizes keep their existing lowering path.
fn bs_bit_count(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<BsBitCount, IrError> {
    match items.get(idx) {
        Some(DisasmOperand::U(n)) => Ok(BsBitCount::Fits(*n)),
        Some(DisasmOperand::Integer(n)) => u64::try_from(*n)
            .map(BsBitCount::Fits)
            .map_err(|_| mismatch(op, what, "negative integer where bit count expected")),
        Some(DisasmOperand::UOverflow(value)) => {
            if value.sign == erly_etf::Sign::Negative {
                return Err(mismatch(
                    op,
                    what,
                    "negative UOverflow where bit count expected",
                ));
            }
            Ok(BsBitCount::Unsatisfiable)
        }
        Some(DisasmOperand::BigInteger(value)) => {
            if value.sign == erly_etf::Sign::Negative {
                return Err(mismatch(
                    op,
                    what,
                    "negative big integer where bit count expected",
                ));
            }
            Ok(erly_etf::bigint_to_u64(value)
                .map(BsBitCount::Fits)
                .unwrap_or(BsBitCount::Unsatisfiable))
        }
        Some(other) => Err(mismatch(
            op,
            what,
            &format!(
                "expected U/Integer/UOverflow/BigInteger, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Read a `U`/`Integer` operand from a bs_match command list as `u64`.
fn bs_u64(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<u64, IrError> {
    match items.get(idx) {
        Some(DisasmOperand::U(n)) => Ok(*n),
        Some(DisasmOperand::Integer(n)) => {
            u64::try_from(*n).map_err(|_| mismatch(op, what, "negative integer where u64 expected"))
        }
        Some(DisasmOperand::UOverflow(_)) => Err(mismatch(
            op,
            what,
            "UOverflow value exceeds the required u64 operand",
        )),
        Some(DisasmOperand::BigInteger(value)) if value.sign == erly_etf::Sign::Negative => Err(
            mismatch(op, what, "negative big integer where u64 expected"),
        ),
        Some(DisasmOperand::BigInteger(value)) => erly_etf::bigint_to_u64(value)
            .ok_or_else(|| mismatch(op, what, "BigInteger value exceeds u64")),
        Some(other) => Err(mismatch(
            op,
            what,
            &format!(
                "expected U/Integer, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Require the nil placeholder used by the bs_match equality command.
fn bs_nil(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<(), IrError> {
    match items.get(idx) {
        Some(DisasmOperand::Atom(None)) => Ok(()),
        Some(other) => Err(mismatch(
            op,
            what,
            &format!("expected nil, got {:?}", std::mem::discriminant(other)),
        )),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Read a `U`/`Integer` operand from a bs_match command list as `u32`.
fn bs_u32(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<u32, IrError> {
    let n = bs_u64(op, items, idx, what)?;
    u32::try_from(n).map_err(|_| mismatch(op, what, "value exceeds u32"))
}

/// Read a signed `Integer`/`U` operand from a bs_match command list as `i64`.
fn bs_i64(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<i64, IrError> {
    match items.get(idx) {
        Some(DisasmOperand::Integer(n)) => Ok(*n),
        Some(DisasmOperand::U(n)) => {
            i64::try_from(*n).map_err(|_| mismatch(op, what, "U value overflows i64"))
        }
        Some(other) => Err(mismatch(
            op,
            what,
            &format!(
                "expected Integer/U, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Read a destination register from a bs_match command list.
fn bs_reg(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<Register, IrError> {
    match items.get(idx) {
        Some(raw) => operand_to_register(op, raw, what),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Read a binary-segment size: either a `U`/`Integer` count of units, or the
/// `all` atom (extract the remaining bits), which maps to `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BsSizeOrAll {
    All,
    Fits(u64),
    Unsatisfiable,
}

fn bs_size_or_all(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<BsSizeOrAll, IrError> {
    match items.get(idx) {
        Some(DisasmOperand::Atom(Some(a))) if a.as_str() == "all" => Ok(BsSizeOrAll::All),
        Some(
            DisasmOperand::U(_)
            | DisasmOperand::Integer(_)
            | DisasmOperand::UOverflow(_)
            | DisasmOperand::BigInteger(_),
        ) => Ok(match bs_bit_count(op, items, idx, what)? {
            BsBitCount::Fits(size) => BsSizeOrAll::Fits(size),
            BsBitCount::Unsatisfiable => BsSizeOrAll::Unsatisfiable,
        }),
        Some(other) => Err(mismatch(
            op,
            what,
            &format!(
                "expected U/Integer/all, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
        None => Err(mismatch(op, what, "command list truncated")),
    }
}

/// Decode a bs_match field-flags operand into [`BsFieldFlags`].
///
/// The flags arrive as a literal list of flag atoms (`[signed]`, `[little]`,
/// ...) or `[]` / nil for the default.
fn bs_flags(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    what: &'static str,
) -> Result<BsFieldFlags, IrError> {
    let mut flags = BsFieldFlags::default();
    let atoms: Vec<String> = match items.get(idx) {
        // Empty flag set: nil atom or an empty literal list.
        Some(DisasmOperand::Atom(None)) => Vec::new(),
        Some(DisasmOperand::Literal(term)) => collect_flag_atoms(term),
        // A bare U bitfield (some encodings carry the raw BSF_* bits).
        Some(DisasmOperand::U(bits)) => return Ok(BsFieldFlags::from_bits(*bits)),
        Some(other) => {
            return Err(mismatch(
                op,
                what,
                &format!(
                    "expected flag list/nil/U, got {:?}",
                    std::mem::discriminant(other)
                ),
            ));
        }
        None => return Err(mismatch(op, what, "command list truncated")),
    };
    for a in atoms {
        match a.as_str() {
            "little" => flags.little = true,
            "signed" => flags.signed = true,
            "native" => flags.native = true,
            // `big`/`unsigned`/`aligned` are the defaults / non-semantic hints.
            "big" | "unsigned" | "aligned" => {}
            _ => {}
        }
    }
    Ok(flags)
}

/// Collect the atom names from an erly-etf list literal of flag atoms.
fn collect_flag_atoms(term: &erly_etf::Term) -> Vec<String> {
    use erly_etf::Term as E;
    match term {
        E::Nil => Vec::new(),
        E::List { elements, .. } => elements
            .iter()
            .filter_map(|e| match e {
                E::Atom(a) => Some(a.to_string()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// Decode the flat `bs_create_bin` op-list into typed [`BsConstructSegment`]s.
///
/// The list is a flat sequence of 6-operand segment groups
/// `[Type, Seg, Unit, Flags, Val, Size]`. `Type` is an atom selecting the
/// segment kind; `Seg` is a JIT-only segment index (ignored); `Unit` is the
/// bits-per-unit; `Flags` is `nil` or a literal flag list; `Val` is the value
/// operand (already upgraded to `Operand::String` for `string` segments by
/// the erly resolve pass); `Size` is a unit count, a register, or the atom
/// `all` / `undefined`.
fn lower_bs_create_bin_segments(
    op: Opcode,
    items: &[DisasmOperand],
    atom_table: &impl AtomLowerer,
) -> Result<Vec<BsConstructSegment>, IrError> {
    const GROUP: usize = 6;
    let mut segments = Vec::new();
    let mut base = 0;
    while base < items.len() {
        if base + GROUP > items.len() {
            return Err(mismatch(
                op,
                "bs_create_bin segment",
                "op-list not a multiple of 6 operands",
            ));
        }
        let type_name = match &items[base] {
            DisasmOperand::Atom(Some(a)) => a.as_str(),
            other => {
                return Err(mismatch(
                    op,
                    "bs_create_bin segment type",
                    &format!("expected atom, got {:?}", std::mem::discriminant(other)),
                ));
            }
        };
        // items[base + 1] = Seg, the source-level segment number the compiler
        // bakes in. OTP reports it verbatim in the `format_bs_fail` `cause`
        // tuple, so it is preserved (not discarded) for byte-faithful
        // binary-construction error messages.
        let seg = bs_u32(op, items, base + 1, "segment number")?;
        let unit = bs_u32(op, items, base + 2, "segment unit")?;
        let flags = bs_flags(op, items, base + 3, "segment flags")?;
        let value = lower_operand_val(op, &items[base + 4], "segment value", atom_table)?;
        // items[base + 5] = Size (a unit count, a register, or `all`/`undefined`).

        let segment = match type_name {
            "integer" => BsConstructSegment::Integer {
                seg,
                flags,
                size: lower_operand_val(op, &items[base + 5], "integer size", atom_table)?,
                unit,
                value,
            },
            "binary" | "bytes" => BsConstructSegment::Binary {
                seg,
                size: bs_construct_size_or_all(op, items, base + 5, atom_table)?,
                unit,
                value,
            },
            "utf8" => BsConstructSegment::Utf8 { seg, value },
            "utf16" => BsConstructSegment::Utf16 { seg, flags, value },
            "utf32" => BsConstructSegment::Utf32 { seg, flags, value },
            "float" => BsConstructSegment::Float {
                seg,
                flags,
                size: lower_operand_val(op, &items[base + 5], "float size", atom_table)?,
                unit,
                value,
            },
            "string" => {
                let bytes = match &items[base + 4] {
                    DisasmOperand::String(b) => b.clone(),
                    other => {
                        return Err(mismatch(
                            op,
                            "string segment value",
                            &format!(
                                "expected resolved String, got {:?}",
                                std::mem::discriminant(other)
                            ),
                        ));
                    }
                };
                BsConstructSegment::String { seg, bytes }
            }
            "private_append" => BsConstructSegment::Append {
                seg,
                value,
                unit,
                private: true,
            },
            "append" => BsConstructSegment::Append {
                seg,
                value,
                unit,
                private: false,
            },
            other => {
                return Err(mismatch(
                    op,
                    "bs_create_bin segment",
                    &format!("unsupported segment type `{other}`"),
                ));
            }
        };
        segments.push(segment);
        base += GROUP;
    }
    Ok(segments)
}

/// Read a `bs_create_bin` binary-segment size: a register/literal unit count,
/// or the `all` atom (the whole source binary), which maps to `None`.
fn bs_construct_size_or_all(
    op: Opcode,
    items: &[DisasmOperand],
    idx: usize,
    atom_table: &impl AtomLowerer,
) -> Result<Option<Operand>, IrError> {
    match &items[idx] {
        DisasmOperand::Atom(Some(a)) if a.as_str() == "all" => Ok(None),
        other => Ok(Some(lower_operand_val(
            op,
            other,
            "binary size",
            atom_table,
        )?)),
    }
}

// ---------------------------------------------------------------------------
// Operand lowering helpers
// ---------------------------------------------------------------------------

fn owned_literal(term: Term) -> Operand {
    Operand::Literal(OffHeapTerm::detach(&term))
}

fn lower_lambda_literal(
    op: Opcode,
    lambda: &Lambda,
    source_lambdas: &[Lambda],
    local_funs: &LocalFunDeclarations,
    atom_table: &impl AtomLowerer,
    new_uniq: Option<[u8; 16]>,
) -> Result<Operand, IrError> {
    let ordinal = usize::try_from(lambda.old_index)
        .map_err(|_| mismatch(op, "old_index", "FunT table position does not fit usize"))?;
    if source_lambdas.get(ordinal) != Some(lambda) {
        return Err(mismatch(
            op,
            "lambda",
            "operand lambda does not equal its complete FunT row",
        ));
    }
    let source = &local_funs.rows()[ordinal];
    if source.num_free != 0 {
        return Err(mismatch(
            op,
            "lambda",
            "literal lambda carries free variables without an environment",
        ));
    }
    let (first, last) = local_funs
        .canonical_projection(source.index, source.callable_arity)
        .expect("validated FunT row has one canonical projection");
    Ok(owned_literal(Term::fun(dreamvm_term::FunClosure {
        module: atom_table.try_lower_atom(&lambda.module)?,
        function: last.function.clone(),
        arity: source.callable_arity,
        fun_label: last.fun_label,
        env: Vec::new(),
        index: source.index,
        old_index: first.old_index,
        old_uniq: first.old_uniq,
        new_uniq: new_uniq.map(Box::new),
        kind: dreamvm_term::FunKind::Local,
        creator: None,
    })))
}

/// Lower one disasm operand at position `pos` into a DREAM `Operand`.
///
/// Handles `XReg`, `YReg`, `Atom`, `Integer`, `Literal`, `Nil`, `Char`,
/// and `TypedReg` (stripped to the inner register). Everything else is
/// an `OperandMismatch`.
fn lower_operand(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
    atom_table: &impl AtomLowerer,
) -> Result<Operand, IrError> {
    let raw = get_arg(op, args, pos, name)?;
    lower_operand_val(op, raw, name, atom_table)
}

/// Convert a single `DisasmOperand` reference to a DREAM `Operand`.
fn lower_operand_val(
    op: Opcode,
    raw: &DisasmOperand,
    name: &'static str,
    atom_table: &impl AtomLowerer,
) -> Result<Operand, IrError> {
    match raw {
        DisasmOperand::XReg(n) => {
            let idx = u16::try_from(*n).map_err(|_| mismatch(op, name, "XReg index > u16"))?;
            Ok(Operand::Register(Register::X(idx)))
        }
        DisasmOperand::YReg(n) => {
            let idx = u16::try_from(*n).map_err(|_| mismatch(op, name, "YReg index > u16"))?;
            Ok(Operand::Register(Register::Y(idx)))
        }
        DisasmOperand::Atom(Some(atom)) => {
            let atom_idx = atom_table.try_lower_atom(atom)?;
            Ok(owned_literal(Term::atom_indexed(atom_idx)))
        }
        DisasmOperand::Atom(None) => {
            // Nil atom -- maps to Term::Nil (the empty list, per BEAM convention).
            Ok(owned_literal(term_nil()))
        }
        DisasmOperand::Integer(n) => Ok(owned_literal(Term::from(*n))),
        DisasmOperand::BigInteger(b) => Ok(owned_literal(bigint_to_term(b))),
        DisasmOperand::Float(v) => Ok(owned_literal(Term::from(*v))),
        DisasmOperand::U(n) => {
            // Bare unsigned integer in operand position: treat as integer literal.
            // (Rare in real code but valid for some opcodes like `line`.)
            let signed =
                i64::try_from(*n).map_err(|_| mismatch(op, name, "U value overflows i64"))?;
            Ok(owned_literal(Term::from(signed)))
        }
        DisasmOperand::Literal(term) => {
            let dream_term =
                convert_etf_to_term(LiteralContext::Operand { op, name }, term, atom_table)?;
            Ok(owned_literal(dream_term))
        }
        DisasmOperand::TypedReg { reg, .. } => {
            // Strip the type annotation; the underlying register is what matters.
            lower_operand_val(op, reg, name, atom_table)
        }
        DisasmOperand::Char(cp) => {
            // Character codepoint: represent as integer (BEAM uses small-int).
            let n = i64::from(*cp);
            Ok(owned_literal(Term::from(n)))
        }
        DisasmOperand::String(bytes) => {
            // Inline binary string (from bs_put_string / move of a binary literal).
            // Represented as a Binary term.
            Ok(owned_literal(Term::binary(bytes.clone())))
        }
        DisasmOperand::Lambda(_) => Err(mismatch(
            op,
            name,
            "Lambda bypassed complete FunT canonicalization",
        )),
        other => Err(mismatch(
            op,
            name,
            &format!("unexpected operand tag {:?}", std::mem::discriminant(other)),
        )),
    }
}

// ---------------------------------------------------------------------------
// Operand accessors for specific shapes
// ---------------------------------------------------------------------------

/// Require a `Label(n)` operand at `pos`.
fn require_label(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<Label, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::Label(n) => Ok(Label(*n)),
        other => Err(mismatch(
            op,
            name,
            &format!("expected Label, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Require a `U(n)` operand at `pos` and convert to `u32`.
fn require_u(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<u32, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::U(n) => {
            u32::try_from(*n).map_err(|_| mismatch(op, name, "U value exceeds u32"))
        }
        other => Err(mismatch(
            op,
            name,
            &format!("expected U, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Accept either a plain `U(n)` or an `AllocList` at `pos`; for the AllocList
/// case the entry values are summed (OTP's `get_alloc` semantics: each entry
/// contributes its word/float/fun count to the heap hint). `test_heap` and
/// `bs_create_bin` both encounter this shape.
fn require_u_or_alloc_words(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<u32, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::U(n) => {
            u32::try_from(*n).map_err(|_| mismatch(op, name, "U value exceeds u32"))
        }
        DisasmOperand::AllocList(allocs) => Ok(allocs.iter().map(|a| a.value as u32).sum()),
        other => Err(mismatch(
            op,
            name,
            &format!(
                "expected U or AllocList, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
    }
}

/// Require a `U(n)` operand at `pos` and convert to `u16`.
fn require_u_as_u16(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<u16, IrError> {
    let n = require_u(op, args, pos, name)?;
    u16::try_from(n).map_err(|_| mismatch(op, name, "U value exceeds u16"))
}

/// Require an `Atom(Some(_))` operand at `pos` and return the `Atom`.
fn require_atom(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<Atom, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::Atom(Some(atom)) => Ok(atom.clone()),
        DisasmOperand::Atom(None) => Err(mismatch(op, name, "nil atom where named atom required")),
        other => Err(mismatch(
            op,
            name,
            &format!("expected Atom, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Returns `true` iff `raw` is a float register (`{fr,N}`), unwrapping a
/// `TypedReg` annotation if present.
fn is_float_reg(raw: &DisasmOperand) -> bool {
    match raw {
        DisasmOperand::FloatReg(_) => true,
        DisasmOperand::TypedReg { reg, .. } => is_float_reg(reg),
        _ => false,
    }
}

/// Require a `FloatReg(n)` operand at `pos` and return it as an [`FReg`].
///
/// Used by the float-arithmetic family (`fconv`/`fmove`/`fadd`/`fsub`/`fmul`/
/// `fdiv`/`fnegate`), whose float-register operands address BEAM's separate
/// float-register bank rather than the X/Y register files.
fn require_freg(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<FReg, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::FloatReg(n) => Ok(FReg(*n)),
        DisasmOperand::TypedReg { reg, .. } => {
            if let DisasmOperand::FloatReg(n) = reg.as_ref() {
                Ok(FReg(*n))
            } else {
                Err(mismatch(op, name, "expected FloatReg inside TypedReg"))
            }
        }
        other => Err(mismatch(
            op,
            name,
            &format!("expected FloatReg, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Require a destination register (XReg or YReg, or TypedReg wrapping one).
fn require_dst_reg(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<Register, IrError> {
    let raw = get_arg(op, args, pos, name)?;
    operand_to_register(op, raw, name)
}

/// Require a `YReg(n)` operand at `pos` and return the index as `u16`.
///
/// Used by `catch`, `catch_end`, `try`, `try_case`, and `try_end` which
/// operate on a specific Y-register slot.
fn require_y_reg(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<u16, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::YReg(n) => {
            u16::try_from(*n).map_err(|_| mismatch(op, name, "YReg index > u16"))
        }
        DisasmOperand::TypedReg { reg, .. } => {
            if let DisasmOperand::YReg(n) = reg.as_ref() {
                u16::try_from(*n).map_err(|_| mismatch(op, name, "YReg index > u16"))
            } else {
                Err(mismatch(
                    op,
                    name,
                    "expected YReg, got XReg inside TypedReg",
                ))
            }
        }
        other => Err(mismatch(
            op,
            name,
            &format!("expected YReg, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Extract a `Register` from a raw operand (handles TypedReg stripping).
fn operand_to_register(
    op: Opcode,
    raw: &DisasmOperand,
    name: &'static str,
) -> Result<Register, IrError> {
    match raw {
        DisasmOperand::XReg(n) => {
            let idx = u16::try_from(*n).map_err(|_| mismatch(op, name, "XReg index > u16"))?;
            Ok(Register::X(idx))
        }
        DisasmOperand::YReg(n) => {
            let idx = u16::try_from(*n).map_err(|_| mismatch(op, name, "YReg index > u16"))?;
            Ok(Register::Y(idx))
        }
        DisasmOperand::TypedReg { reg, .. } => operand_to_register(op, reg, name),
        other => Err(mismatch(
            op,
            name,
            &format!(
                "expected XReg/YReg, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
    }
}

/// Require an `ExtFunc` operand at `pos` and lower to `ExtFunc`.
///
/// The static-BIF resolution is cached on the returned [`ExtFunc::bif_ref`]
/// via `bif_resolver`, so the interpreter's per-call `call_ext` path is a
/// bare index read instead of a `String`-allocating `HashMap` lookup. The
/// resolver runs once per call site (cold lower-time path), not per call.
fn require_ext_func(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
    atom_table: &impl AtomLowerer,
    bif_resolver: &impl BifResolver,
) -> Result<ExtFunc, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::ExtFunc {
            module,
            function,
            arity,
        } => {
            let bif_ref = bif_resolver.resolve_static_bif(module, function, *arity);
            let mut ext = ExtFunc::new(
                atom_table.try_lower_atom(module)?,
                atom_table.try_lower_atom(function)?,
                *arity,
            );
            if let Some(bif_ref) = bif_ref {
                ext.set_bif_ref(bif_ref);
            } else if let Some(process_index) =
                bif_resolver.resolve_process_bif_index(module, function, *arity)
            {
                ext.set_process_bif(process_index);
            }
            Ok(ext)
        }
        other => Err(mismatch(
            op,
            name,
            &format!("expected ExtFunc, got {:?}", std::mem::discriminant(other)),
        )),
    }
}

/// Require one of the two MFAs OTP's loader admits for the `bif0` opcode.
///
/// The generated OTP operation table specializes only `erlang:self/0` and
/// `erlang:node/0` to `bif0`. Accepting an arbitrary import here would erase
/// that proof and incorrectly let semantic consumers treat a trapping or
/// raising runtime call as infallible.
fn require_bif0_target(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    atom_table: &impl AtomLowerer,
    bif_resolver: &impl BifResolver,
) -> Result<ExtFunc, IrError> {
    let valid = matches!(
        get_arg(op, args, pos, "dest")?,
        DisasmOperand::ExtFunc {
            module,
            function,
            arity: 0,
        } if module.as_str() == "erlang"
            && matches!(function.as_str(), "self" | "node")
    );
    if !valid {
        return Err(mismatch(
            op,
            "dest",
            "bif0 target must be erlang:self/0 or erlang:node/0",
        ));
    }
    require_ext_func(op, args, pos, "dest", atom_table, bif_resolver)
}

/// Require a BIF reference at `pos`, resolving via `ExtFunc` MFA to a
/// `BifRef` index using the provided resolver.
///
/// `bif_resolver` maps the MFA to the sequential array index used by
/// `dreamvm-bif-erlang::BifTable`. If the MFA is not registered,
/// `IrError::UnknownBif` is returned.
fn require_bif(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    name: &'static str,
    atom_table: &impl AtomLowerer,
    bif_resolver: &impl BifResolver,
) -> Result<BifRef, IrError> {
    match get_arg(op, args, pos, name)? {
        DisasmOperand::ExtFunc {
            module,
            function,
            arity,
        } => {
            // A BifRef is only a live dispatch handle. Retain admission of
            // its canonical MFA atoms even on the successful path so a
            // relocatable producer can replace that handle with the stable
            // `{module, function, arity}` identity. The same bound values
            // label an UnknownBif error without a second admission attempt.
            let module_index = atom_table.try_lower_atom(module)?;
            let function_index = atom_table.try_lower_atom(function)?;
            match bif_resolver.resolve_bif(module, function, *arity) {
                Some(bif) => Ok(bif),
                None => Err(IrError::UnknownBif {
                    module: module_index,
                    function: function_index,
                    arity: *arity,
                }),
            }
        }
        other => Err(mismatch(
            op,
            name,
            &format!(
                "expected ExtFunc (BIF MFA), got {:?}",
                std::mem::discriminant(other)
            ),
        )),
    }
}

/// Lower a `{list, [key_operand, val_operand, ...]}` pair list for
/// `put_map_assoc` / `put_map_exact`.
///
/// Returns a `Vec<(Operand, Operand)>` with one pair per map update.
fn lower_map_pair_list(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    atom_table: &impl AtomLowerer,
) -> Result<Vec<(Operand, Operand)>, IrError> {
    let raw = get_arg(op, args, pos, "pairs")?;
    let items = match raw {
        DisasmOperand::List(items) => items,
        other => {
            return Err(mismatch(
                op,
                "pairs",
                &format!(
                    "expected List for map pair list, got {:?}",
                    std::mem::discriminant(other)
                ),
            ));
        }
    };
    if items.len() % 2 != 0 {
        return Err(mismatch(op, "pairs", "map pair list must have even count"));
    }
    let mut pairs = Vec::with_capacity(items.len() / 2);
    for chunk in items.chunks_exact(2) {
        let key = lower_operand_val(op, &chunk[0], "key", atom_table)?;
        let val = lower_operand_val(op, &chunk[1], "val", atom_table)?;
        pairs.push((key, val));
    }
    Ok(pairs)
}

/// Lower the case list for `select_val`.
///
/// The third operand of `select_val` is a `List` containing alternating
/// value / label pairs: `[v1, l1, v2, l2, ...]`.
fn lower_select_list(
    op: Opcode,
    args: &[DisasmOperand],
    pos: usize,
    atom_table: &impl AtomLowerer,
) -> Result<Vec<(OffHeapTerm, Label)>, IrError> {
    let raw = get_arg(op, args, pos, "cases")?;
    let items = match raw {
        DisasmOperand::List(items) => items,
        other => {
            return Err(mismatch(
                op,
                "cases",
                &format!(
                    "expected List for select_val cases, got {:?}",
                    std::mem::discriminant(other)
                ),
            ));
        }
    };

    if items.len() % 2 != 0 {
        return Err(mismatch(
            op,
            "cases",
            "select_val case list must have an even number of elements",
        ));
    }

    let mut cases = Vec::with_capacity(items.len() / 2);
    for pair in items.chunks_exact(2) {
        let val_op = &pair[0];
        let lbl_op = &pair[1];
        let term = lower_to_term(op, val_op, "case value", atom_table)?;
        let label = match lbl_op {
            DisasmOperand::Label(n) => Label(*n),
            other => {
                return Err(mismatch(
                    op,
                    "case label",
                    &format!(
                        "expected Label in select_val list, got {:?}",
                        std::mem::discriminant(other)
                    ),
                ));
            }
        };
        cases.push((OffHeapTerm::detach(&term), label));
    }
    Ok(cases)
}

/// Convert a `DisasmOperand` to a raw `Term` (for literal positions like
/// `select_val` case values).
fn lower_to_term(
    op: Opcode,
    raw: &DisasmOperand,
    name: &'static str,
    atom_table: &impl AtomLowerer,
) -> Result<Term, IrError> {
    match raw {
        DisasmOperand::Integer(n) => Ok(Term::from(*n)),
        DisasmOperand::BigInteger(b) => Ok(bigint_to_term(b)),
        DisasmOperand::U(n) => {
            let signed =
                i64::try_from(*n).map_err(|_| mismatch(op, name, "U value overflows i64"))?;
            Ok(Term::from(signed))
        }
        DisasmOperand::Atom(Some(atom)) => {
            let atom_idx = atom_table.try_lower_atom(atom)?;
            Ok(Term::atom_indexed(atom_idx))
        }
        DisasmOperand::Atom(None) => Ok(term_nil()),
        DisasmOperand::Literal(t) => {
            convert_etf_to_term(LiteralContext::Operand { op, name }, t, atom_table)
        }
        DisasmOperand::Char(cp) => Ok(Term::from(i64::from(*cp))),
        other => Err(mismatch(
            op,
            name,
            &format!(
                "expected value operand, got {:?}",
                std::mem::discriminant(other)
            ),
        )),
    }
}

/// Convert the canonical `erly_etf::BigInt` wire shape (sign + little-endian
/// base-256 digits) to a DREAM integer `Term`, eagerly demoting to a small
/// `Int` when the value fits `i64`.
///
/// This is the single conversion point shared by every site that can produce
/// an arbitrary-precision integer: the SMALL_BIG_EXT / LARGE_BIG_EXT literal
/// table (`erly_etf::Term::BigInt`) and the inline `i`-tag operand spill
/// (`erly_beam_disasm::Operand::BigInteger`). OTP's decoder normalises a
/// bignum that fits a fixnum back to a small term, and the inline path
/// mirrors it. `Term::bigint` enforces that demote-when-fits invariant,
/// which is required for `=:=` and `Ord` consistency.
fn bigint_to_term(b: &erly_etf::BigInt) -> Term {
    let sign = match b.sign {
        erly_etf::Sign::Negative => num_bigint::Sign::Minus,
        erly_etf::Sign::Positive => num_bigint::Sign::Plus,
    };
    Term::bigint(num_bigint::BigInt::from_bytes_le(sign, &b.digits))
}

/// Where a literal ETF blob came from. Used by [`convert_etf_to_term`] to
/// produce a context-appropriate [`IrError`] on an unsupported variant: an
/// instruction-operand literal wraps as `OperandMismatch` (with its owning
/// opcode); a whole-chunk literal (Attr / CInf) wraps as `ChunkDecode` (no
/// opcode); a whole-chunk literal (Attr / CInf) wraps as `ChunkDecode` (no
/// owning opcode, since the chunk lives at the module level).
///
/// `Copy` so recursive descent through nested tuples / lists / maps can
/// re-use the context without per-level cloning.
#[derive(Debug, Clone, Copy)]
enum LiteralContext {
    /// Inside an instruction's operand list (the
    /// `DisasmOperand::Literal(...)` path).
    Operand {
        /// The opcode whose operand contained the literal.
        op: Opcode,
        /// Symbolic operand name for the error message
        /// (e.g. `"segments"`, `"args"`).
        name: &'static str,
    },
    /// A whole-chunk ETF blob from `ModuleRepr` (e.g. attributes, compile
    /// info). Carries only the chunk identifier; the owning instruction
    /// concept does not apply at module scope.
    Chunk(&'static str),
}

impl LiteralContext {
    /// Wrap an unsupported-variant reason into the right [`IrError`] for
    /// this context.
    fn unsupported(self, reason: &str) -> IrError {
        match self {
            LiteralContext::Operand { op, name } => mismatch(op, name, reason),
            LiteralContext::Chunk(chunk) => IrError::ChunkDecode {
                chunk,
                reason: reason.to_string(),
            },
        }
    }
}

/// Convert an `erly_etf::Term` to a DREAM `Term`.
///
/// Only the subset of ETF term shapes that can appear as BEAM literal-table
/// entries (instruction operands) or whole-chunk ETF blobs (`Attr`,
/// `CInf`) is handled. Unsupported shapes produce an
/// [`IrError::OperandMismatch`] when called from an instruction-operand
/// context and an [`IrError::ChunkDecode`] when called from a chunk-data
/// context, via [`LiteralContext`].
fn convert_etf_to_term(
    ctx: LiteralContext,
    etf: &erly_etf::Term,
    atom_table: &impl AtomLowerer,
) -> Result<Term, IrError> {
    use erly_etf::Term as E;
    match etf {
        E::SmallInteger(n) => Ok(Term::from(i64::from(*n))),
        E::Integer(n) => Ok(Term::from(*n)),
        E::Float(v) => Ok(Term::from(v.value())),
        E::Atom(a) => {
            let atom_idx = atom_table.try_lower_atom(a)?;
            Ok(Term::atom_indexed(atom_idx))
        }
        E::Nil => Ok(term_nil()),
        E::Binary(bytes) => Ok(Term::binary(bytes.clone())),
        E::Tuple(elems) => {
            let dream_elems: Result<Vec<Term>, IrError> = elems
                .iter()
                .map(|e| convert_etf_to_term(ctx, e, atom_table))
                .collect();
            Ok(Term::tuple(dream_elems?))
        }
        E::List { elements, tail } => {
            // Build a cons-chain from the list elements.
            let tail_term = convert_etf_to_term(ctx, tail, atom_table)?;
            let result = elements.iter().rev().try_fold(tail_term, |acc, elem| {
                let head = convert_etf_to_term(ctx, elem, atom_table)?;
                Ok::<Term, IrError>(Term::cons(head, acc))
            })?;
            Ok(result)
        }
        E::Map(pairs) => {
            // ETF map -> DREAM Repr::Map(Vec<(Term, Term)>).
            //
            // Map literals appear in OTP 18+ .beam files for code that uses
            // the map syntax directly in pattern position or as a literal
            // value (e.g. supervisor SupFlags = #{strategy => one_for_one}).
            //
            // `Repr::Map` invariant (per docs/crates/dreamvm-bif-maps.md):
            // keys must be sorted by BEAM term order (`Term::cmp`) so that
            // binary search, sorted-merge, and equality all work correctly.
            //
            // ETF MAP_EXT (erly-etf::Term::Map) does NOT guarantee sorted
            // order -- the wire format is insertion-ordered per erly-etf's
            // decoder.  We sort here so every `Repr::Map` that enters the VM
            // from the literal table satisfies the invariant.  This is the
            // canonical sort point for literal maps; maps constructed at
            // runtime (e.g. put_map_assoc) sort at the instruction handler.
            let dream_pairs: Result<Vec<(Term, Term)>, IrError> = pairs
                .iter()
                .map(|(k, v)| {
                    let dk = convert_etf_to_term(ctx, k, atom_table)?;
                    let dv = convert_etf_to_term(ctx, v, atom_table)?;
                    Ok((dk, dv))
                })
                .collect();
            // `map_from_pairs` sorts (stable, BEAM term order) and
            // de-duplicates by key with last-value-wins -- matching
            // OTP `erl_map.c::flatmap_from_validated_list`.
            Ok(Term::map_from_pairs(dream_pairs?))
        }
        E::Export(export) => {
            // `fun M:F/A` literal (EXPORT_EXT) -- a reference to an external
            // function. Represented as an external FunClosure with no env; the
            // interpreter dispatches it via ExtFunc resolution at call time
            // (the `fun_label` is unused for external funs, hence the sentinel).
            //
            // OTP source: `erts/emulator/beam/erl_fun.h:87` (`is_external_fun`).
            let module = atom_table.try_lower_atom(&export.module)?;
            let function = atom_table.try_lower_atom(&export.function)?;
            Ok(Term::fun(dreamvm_term::FunClosure {
                module,
                function,
                arity: u32::from(export.arity),
                // External funs dispatch by MFA, not by label. `u32::MAX` is the
                // "resolve at call time" sentinel that CallFun/CallFun2 honour.
                fun_label: u32::MAX,
                env: Vec::new(),
                index: 0,
                old_index: 0,
                old_uniq: 0,
                // External funs return `undefined` for new_uniq (no module checksum).
                new_uniq: None,
                kind: dreamvm_term::FunKind::External,
                creator: None,
            }))
        }
        E::NewFun(new_fun) => {
            // Compiled closure literal arriving via ETF (NEW_FUN_EXT) -- e.g. a
            // `term_to_binary`/distribution round-trip. A local closure.
            //
            // `fun_label` is left at the "resolve at call time" sentinel
            // (`u32::MAX`): an ETF-decoded fun carries `index` and `old_uniq`
            // but no entry label, and the loader has no FunT table to map them
            // against at this point (OTP resolves a NEW_FUN_EXT against the
            // *loaded* module's fun table at decode/call time via
            // `erts_fun_entry_get_or_make_stub`, not in the loader --
            // `external.c` decode + `emu_load.c:629-668`). The modern OTP
            // compiler never emits NEW_FUN_EXT into a `.beam` LitT chunk --
            // every fun (including zero-free-var funs) is built by `make_fun3`,
            // whose Lambda operand path resolves `fun_label` from the FunT entry
            // -- so this arm is reached only for ETF-sourced funs.
            //
            // NEW_FUN_EXT carries no function-name atom; OTP derives the name
            // from the resolved fun entry. Until the entry is resolved DREAM
            // has no name, so `function` mirrors `module` as a placeholder.
            let module = atom_table.try_lower_atom(&new_fun.module)?;
            let function = module.clone();
            let env: Result<Vec<Term>, IrError> = new_fun
                .free_vars
                .iter()
                .map(|v| convert_etf_to_term(ctx, v, atom_table))
                .collect();
            Ok(Term::fun(dreamvm_term::FunClosure {
                module,
                function,
                arity: u32::from(new_fun.arity),
                fun_label: u32::MAX,
                env: env?,
                index: new_fun.index,
                old_index: new_fun.old_index,
                old_uniq: u32::try_from(new_fun.old_uniq).unwrap_or(0),
                // NEW_FUN_EXT carries a `uniq` field (16-byte MD5) on the wire.
                // Use it directly so a re-encode round-trips faithfully, and so
                // fun_info/2 returns the correct binary.
                new_uniq: Some(Box::new(new_fun.uniq)),
                kind: dreamvm_term::FunKind::Local,
                // NEW_FUN_EXT carries the creator pid on the wire; thread it
                // through so a re-encode (term_to_binary) round-trips faithfully.
                creator: Some(dreamvm_term::Pid::external(new_fun.pid.clone())),
            }))
        }
        E::BigInt(b) => Ok(bigint_to_term(b)),
        E::BitBinary(bb) => {
            // A sub-byte bitstring literal (BIT_BINARY_EXT, tag 77) -- e.g. a
            // `<<X:4>>` literal in the LitT chunk. erly-etf decoded and
            // validated the OTP bit-count rule (`bits_in_last_byte` in 1..=8 for
            // a non-empty buffer, 0 only for `<<>>`); the significant bits are
            // stored MSB-first with the last byte's high bits live, so the bit
            // length is `(len-1)*8 + bits_in_last_byte` (0 for an empty buffer).
            // `Term::bitstring` demotes a byte-aligned result back to
            // `Repr::Binary` (the canonical-repr invariant). This mirrors
            // `dreamvm_etf::etf_to_dream`'s BIT_BINARY_EXT arm; the literal path
            // is a distinct ETF->Term converter and needs the same wiring.
            // OTP source: `erts/emulator/beam/external.c` `dec_term`
            // BIT_BINARY_EXT.
            let bytes = bb.bytes();
            let bit_len = if bytes.is_empty() {
                0
            } else {
                (bytes.len() as u64 - 1) * 8 + u64::from(bb.bits_in_last_byte())
            };
            Ok(Term::bitstring(std::sync::Arc::from(bytes), 0, bit_len))
        }
        other => Err(ctx.unsupported(&format!(
            "unsupported literal term shape: {:?}",
            std::mem::discriminant(other)
        ))),
    }
}

// ---------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------

/// Check that `args` has exactly `expected` elements.
fn expect_arg_count(op: Opcode, args: &[DisasmOperand], expected: usize) -> Result<(), IrError> {
    if args.len() != expected {
        return Err(IrError::OperandMismatch {
            opcode: op,
            reason: format!("expected {} operands, got {}", expected, args.len()),
        });
    }
    Ok(())
}

/// Get argument at `pos`, returning `OperandMismatch` if out of range.
fn get_arg<'a>(
    op: Opcode,
    args: &'a [DisasmOperand],
    pos: usize,
    name: &'static str,
) -> Result<&'a DisasmOperand, IrError> {
    args.get(pos).ok_or_else(|| IrError::OperandMismatch {
        opcode: op,
        reason: format!("missing operand {pos} ({name})"),
    })
}

/// Construct an `OperandMismatch` error.
fn mismatch(op: Opcode, name: &'static str, reason: &str) -> IrError {
    IrError::OperandMismatch {
        opcode: op,
        reason: format!("operand {name}: {reason}"),
    }
}

#[cfg(test)]
mod fun_old_index_failure_order_tests {
    use std::cell::Cell;

    use erly_beam_disasm::{Function, Instruction as DisasmInstruction, Lambda};

    use super::*;

    struct CountingLowerer(Cell<usize>);

    impl AtomLowerer for CountingLowerer {
        fn lower_atom(&self, _atom: &erly_symbols::Atom) -> AtomIndex {
            panic!("fallible lowering must use try_lower_atom")
        }

        fn try_lower_atom(&self, atom: &erly_symbols::Atom) -> Result<AtomIndex, IrError> {
            self.0.set(self.0.get() + 1);
            Ok(AtomIndex::pack(atom.clone(), 0, 0))
        }
    }

    struct NoBifs;

    impl BifResolver for NoBifs {
        fn resolve_bif(
            &self,
            _module: &erly_symbols::Atom,
            _function: &erly_symbols::Atom,
            _arity: u32,
        ) -> Option<dreamvm_term::BifRef> {
            None
        }
    }

    fn base_lambda() -> Lambda {
        Lambda {
            module: erly_symbols::Atom::known("old_index_failure_order"),
            function: erly_symbols::Atom::known("-probe/0-fun-0-"),
            arity: 0,
            label: 2,
            index: 37,
            old_index: 0,
            num_free: 0,
            old_uniq: 9,
        }
    }

    fn module_with(lambda: Lambda) -> ModuleRepr {
        let module = erly_symbols::Atom::known("old_index_failure_order");
        let function = erly_symbols::Atom::known("-probe/0-fun-0-");
        let instruction = |name, num, args: Vec<DisasmOperand>| DisasmInstruction {
            op: Opcode {
                num,
                name,
                arity: u8::try_from(args.len()).unwrap(),
                deprecated: false,
            },
            args,
            location: None,
        };
        ModuleRepr {
            source_identity: dreamvm_loader::BeamSourceIdentity::Synthetic,
            name: module.clone(),
            atoms: vec![module.clone(), function.clone()],
            exports: Vec::new(),
            imports: Vec::new(),
            locals: Vec::new(),
            functions: vec![Function {
                name: function.clone(),
                arity: 0,
                entry: 2,
                instructions: vec![
                    instruction("label", 1, vec![DisasmOperand::U(1)]),
                    instruction(
                        "func_info",
                        2,
                        vec![
                            DisasmOperand::Atom(Some(module)),
                            DisasmOperand::Atom(Some(function)),
                            DisasmOperand::U(0),
                        ],
                    ),
                    instruction("label", 1, vec![DisasmOperand::U(2)]),
                    instruction("return", 19, Vec::new()),
                ],
            }],
            lambdas: vec![lambda],
            type_chunk_version: None,
            literals: Vec::new(),
            line_table: None,
            attributes: None,
            compile_info: None,
            md5: [0; 16],
            records: Vec::new(),
        }
    }

    fn rejects_before_atoms(module: &ModuleRepr, expected: impl FnOnce(&IrError) -> bool) {
        let lowerer = CountingLowerer(Cell::new(0));
        let error = lower(module, &lowerer, &NoBifs).unwrap_err();
        assert!(expected(&error), "unexpected error: {error:?}");
        assert_eq!(lowerer.0.get(), 0, "validation precedes atom admission");
    }

    #[test]
    fn complete_funt_validation_rejects_every_new_row_error_before_atoms() {
        let cases = [
            (
                {
                    let mut row = base_lambda();
                    row.module = erly_symbols::Atom::known("foreign");
                    row
                },
                LocalFunDeclarationError::ModuleMismatch,
            ),
            (
                {
                    let mut row = base_lambda();
                    row.old_index = i32::MAX as u32 + 1;
                    row
                },
                LocalFunDeclarationError::LegacyIndexOverflow,
            ),
            (
                {
                    let mut row = base_lambda();
                    row.old_index = 1;
                    row
                },
                LocalFunDeclarationError::TablePositionMismatch,
            ),
            (
                {
                    let mut row = base_lambda();
                    row.num_free = 1;
                    row
                },
                LocalFunDeclarationError::FreeArityExceedsTotal,
            ),
            (
                {
                    let mut row = base_lambda();
                    row.arity = 256;
                    row
                },
                LocalFunDeclarationError::CallableArityOverflow,
            ),
            (
                {
                    let mut row = base_lambda();
                    row.label = 99;
                    row
                },
                LocalFunDeclarationError::MissingTarget,
            ),
        ];
        for (row, reason) in cases {
            rejects_before_atoms(&module_with(row), |error| {
                matches!(
                    error,
                    IrError::InvalidLocalFunDeclaration { row: 0, reason: actual }
                        if *actual == reason
                )
            });
        }
    }

    #[test]
    fn ambiguous_requested_label_rejects_before_atoms() {
        let mut module = module_with(base_lambda());
        module.functions.push(Function {
            name: erly_symbols::Atom::known("other"),
            arity: 0,
            entry: 2,
            instructions: vec![DisasmInstruction {
                op: Opcode {
                    num: 1,
                    name: "label",
                    arity: 1,
                    deprecated: false,
                },
                args: vec![DisasmOperand::U(2)],
                location: None,
            }],
        });
        rejects_before_atoms(&module, |error| {
            matches!(error, IrError::AmbiguousLabelOwner { label: 2 })
        });
    }

    #[test]
    fn duplicate_funt_target_rejects_the_second_row_before_atoms() {
        let mut module = module_with(base_lambda());
        let mut duplicate = base_lambda();
        duplicate.index = 91;
        duplicate.old_index = 1;
        module.lambdas.push(duplicate);
        rejects_before_atoms(&module, |error| {
            matches!(
                error,
                IrError::InvalidLocalFunDeclaration {
                    row: 1,
                    reason: LocalFunDeclarationError::DuplicateTarget,
                }
            )
        });
    }

    #[test]
    fn valid_complete_funt_reaches_atom_admission_and_publication() {
        let lowerer = CountingLowerer(Cell::new(0));
        let module = lower(&module_with(base_lambda()), &lowerer, &NoBifs).unwrap();
        assert!(lowerer.0.get() > 0);
        assert_eq!(module.metadata.local_funs.rows().len(), 1);
        assert_eq!(
            module.metadata.local_funs.rows()[0].old_index,
            0,
            "the validated ordinal is retained"
        );
    }
}

#[cfg(test)]
mod fuse_call_fun_last_tests {
    use super::*;

    /// `call_fun | deallocate D | return` fuses into `CallFunLast` in place;
    /// the now-dead `Deallocate`/`Return` are left untouched (length-preserving
    /// so IR-index-keyed side tables stay valid).
    #[test]
    fn fuses_call_fun_triple_in_place() {
        let mut code = vec![
            Instruction::CallFun { arity: 1 },
            Instruction::Deallocate { n: 2 },
            Instruction::Return,
        ];
        fuse_call_fun_last(&mut code);
        assert_eq!(
            code[0],
            Instruction::CallFunLast {
                arity: 1,
                dealloc: 2
            }
        );
        assert_eq!(code[1], Instruction::Deallocate { n: 2 });
        assert_eq!(code[2], Instruction::Return);
    }

    /// The `call_fun2` analogue fuses into `CallFun2Last`, carrying `fun_reg`.
    #[test]
    fn fuses_call_fun2_triple() {
        let mut code = vec![
            Instruction::CallFun2 {
                arity: 3,
                fun_reg: Register::X(5),
            },
            Instruction::Deallocate { n: 4 },
            Instruction::Return,
        ];
        fuse_call_fun_last(&mut code);
        assert_eq!(
            code[0],
            Instruction::CallFun2Last {
                arity: 3,
                fun_reg: Register::X(5),
                dealloc: 4
            }
        );
    }

    /// A non-tail `call_fun` (not followed by `deallocate | return`) is left as
    /// the plain `CallFun` -- only the strict triple fuses.
    #[test]
    fn leaves_non_tail_call_fun_untouched() {
        let mut code = vec![
            Instruction::CallFun { arity: 1 },
            Instruction::Return, // no Deallocate between -> not the triple
        ];
        let before = code.clone();
        fuse_call_fun_last(&mut code);
        assert_eq!(code, before);
    }

    /// A label between the ops (its own stream entry) breaks the triple, so the
    /// `call_fun` is NOT fused -- a jump target after the call must keep the
    /// non-tail return semantics.
    #[test]
    fn label_between_ops_blocks_fusion() {
        let mut code = vec![
            Instruction::CallFun { arity: 1 },
            Instruction::Label { n: 42 },
            Instruction::Deallocate { n: 1 },
            Instruction::Return,
        ];
        let before = code.clone();
        fuse_call_fun_last(&mut code);
        assert_eq!(
            code, before,
            "a label between the ops must block the fusion"
        );
    }
}

#[cfg(test)]
mod check_label_refs_tests {
    use super::*;

    /// Every branch target reaches validation, not just the subset an
    /// enumerated match happened to list. `Instruction::for_each_label` is
    /// exhaustive, so this covers the categories that a hand-maintained list
    /// had missed: comparison and type-test guards, float arithmetic,
    /// bitstring matching, map field tests, and native-record construction.
    #[test]
    fn rejects_an_out_of_range_label_on_every_branching_category() {
        let bad = Label(99);
        let branching = [
            Instruction::IsNe {
                fail: bad,
                a: Operand::Register(Register::X(0)),
                b: Operand::Register(Register::X(1)),
            },
            Instruction::IsBitstring {
                fail: bad,
                src: Operand::Register(Register::X(0)),
            },
            Instruction::IsFunction2 {
                fail: bad,
                src: Operand::Register(Register::X(0)),
                arity: Operand::Register(Register::X(2)),
            },
            Instruction::Fadd {
                fail: bad,
                a: FReg(0),
                b: FReg(1),
                dst: FReg(2),
            },
            Instruction::BsMatchString {
                fail: bad,
                ms: Operand::Register(Register::X(0)),
                bits: 8,
                string: vec![0],
            },
            Instruction::BsGetUtf8 {
                fail: bad,
                ms: Operand::Register(Register::X(0)),
                dst: Register::X(1),
            },
            Instruction::HasMapFields {
                fail: bad,
                src: Operand::Register(Register::X(0)),
                keys: vec![Operand::Register(Register::X(1))],
            },
            Instruction::PutRecord {
                fail: bad,
                id: Operand::Register(Register::X(0)),
                src: Operand::Register(Register::X(2)),
                dst: Register::X(1),
                live: 1,
                updates: Vec::new(),
            },
        ];

        let offsets = LabelOffsets::from_iter([(Label(1), 0usize)]);
        for instruction in branching {
            let error = check_label_refs(std::slice::from_ref(&instruction), &offsets)
                .expect_err("an out-of-range branch target must be rejected");
            assert!(
                matches!(error, IrError::LabelOutOfRange { label: 99 }),
                "{instruction:?} reported {error:?}"
            );
        }
    }

    /// `Label::NO_FAIL` is the "no branch" operand, not a target to resolve.
    #[test]
    fn accepts_the_no_fail_sentinel() {
        let offsets = LabelOffsets::from_iter([(Label(1), 0usize)]);
        let code = [
            Instruction::IsBitstring {
                fail: Label::NO_FAIL,
                src: Operand::Register(Register::X(0)),
            },
            Instruction::Jump { label: Label(1) },
        ];
        assert!(check_label_refs(&code, &offsets).is_ok());
    }
}
