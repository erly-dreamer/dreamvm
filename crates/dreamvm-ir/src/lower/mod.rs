//! IR lowering pass: `ModuleRepr` -> `DreamModule`.
//!
//! Walks the decoded `erly_beam_disasm::Function` list from a `ModuleRepr`,
//! maps each opcode to its `Instruction` variant, validates operand shapes,
//! and builds the flat instruction vector plus the `Label -> offset` table.

mod bs;

mod operand;

mod instructions;

use std::cell::RefCell;

use dreamvm_loader::{LiteralIndex, ModuleRepr, RawRecordDefault};
use dreamvm_term::BifResolver;
use erly_beam_disasm::{Lambda, Operand as DisasmOperand};
use erly_symbols::Atom;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{
    BreakpointLineTable, CanonicalLocalFunProjection, DreamModule, FunctionIr, Instruction,
    IrError, Label, LabelOffsets, LineMap, LocalFunDeclaration, LocalFunDeclarationError,
    LocalFunDeclarations, LoweringProvenance, ModuleAtomIndex, ModuleMetadata, ModuleTermIndex,
    ModuleValue, OperandTypeFacts, PortableAtomImageBuilder, PortableLocalFun,
    PortableModuleAtomImage, PortableModuleTerm, PortableModuleTermImage, PortableTermImageId,
    RecordDef, RecordFieldDef,
};

use instructions::lower_instruction_into;
use operand::portable_inline_etf;

struct ModuleLoweringContext<'a> {
    atoms: PortableAtomImageBuilder,
    term_image_id: PortableTermImageId,
    source_literals: &'a dreamvm_loader::PortableModuleLiteralImage,
    appended: RefCell<Vec<PortableModuleTerm>>,
}

impl<'a> ModuleLoweringContext<'a> {
    fn for_module(module: &'a ModuleRepr) -> Result<Self, IrError> {
        let context = Self {
            atoms: PortableAtomImageBuilder::new(),
            term_image_id: PortableTermImageId::mint(),
            source_literals: &module.literal_image,
            appended: RefCell::new(Vec::new()),
        };
        for atom in &module.atoms {
            context.atoms.intern(atom)?;
        }
        for literal in module.literal_image.iter() {
            context.intern_etf_atoms(literal)?;
        }
        if let Some(attributes) = &module.attributes {
            context.intern_etf_atoms(attributes)?;
        }
        if let Some(compile_info) = &module.compile_info {
            context.intern_etf_atoms(compile_info)?;
        }
        Ok(context)
    }

    fn intern_etf_atoms(&self, term: &erly_etf::Term) -> Result<(), IrError> {
        match term {
            erly_etf::Term::Atom(atom) => {
                self.atoms.intern(atom)?;
            }
            erly_etf::Term::Tuple(elements) => {
                for element in elements {
                    self.intern_etf_atoms(element)?;
                }
            }
            erly_etf::Term::List { elements, tail } => {
                for element in elements {
                    self.intern_etf_atoms(element)?;
                }
                self.intern_etf_atoms(tail)?;
            }
            erly_etf::Term::Map(pairs) => {
                for (key, value) in pairs {
                    self.intern_etf_atoms(key)?;
                    self.intern_etf_atoms(value)?;
                }
            }
            erly_etf::Term::Export(export) => {
                self.atoms.intern(&export.module)?;
                self.atoms.intern(&export.function)?;
            }
            erly_etf::Term::NativeRecord(record) => {
                self.atoms.intern(&record.module)?;
                self.atoms.intern(&record.name)?;
                for (field, value) in &record.fields {
                    self.atoms.intern(field)?;
                    self.intern_etf_atoms(value)?;
                }
            }
            erly_etf::Term::NewFun(fun) => {
                self.atoms.intern(&fun.module)?;
                self.atoms.intern(fun.pid.node())?;
                for value in &fun.free_vars {
                    self.intern_etf_atoms(value)?;
                }
            }
            erly_etf::Term::Pid(pid) => {
                self.atoms.intern(pid.node())?;
            }
            erly_etf::Term::Port(port) => {
                self.atoms.intern(port.node())?;
            }
            erly_etf::Term::Reference(reference) => {
                self.atoms.intern(reference.node())?;
            }
            erly_etf::Term::SmallInteger(_)
            | erly_etf::Term::Integer(_)
            | erly_etf::Term::BigInt(_)
            | erly_etf::Term::Float(_)
            | erly_etf::Term::Nil
            | erly_etf::Term::Binary(_)
            | erly_etf::Term::BitBinary(_) => {}
        }
        Ok(())
    }

    fn finish(self) -> (PortableModuleAtomImage, PortableModuleTermImage) {
        (
            self.atoms.finish(),
            PortableModuleTermImage::from_parts_with_id(
                self.term_image_id,
                self.source_literals.clone(),
                self.appended.into_inner(),
            ),
        )
    }

    fn intern_atom(&self, atom: &Atom) -> Result<ModuleAtomIndex, IrError> {
        self.atoms.intern(atom)
    }

    fn append_portable_term(&self, term: PortableModuleTerm) -> Result<ModuleTermIndex, IrError> {
        match &term {
            PortableModuleTerm::Etf(term) => self.intern_etf_atoms(term)?,
            PortableModuleTerm::LocalFun(fun) => {
                self.atoms.intern(&fun.module)?;
                self.atoms.intern(&fun.function)?;
            }
        }
        let mut appended = self.appended.borrow_mut();
        let ordinal = self
            .source_literals
            .len()
            .checked_add(appended.len())
            .ok_or(IrError::ModuleTermImageIndexOverflow)?;
        let index = ModuleTermIndex::from_ordinal(self.term_image_id, ordinal)?;
        appended
            .try_reserve(1)
            .map_err(|_| IrError::ModuleTermImageStorage)?;
        appended.push(term);
        Ok(index)
    }

    fn exact_source_literal(
        &self,
        index: LiteralIndex,
        value: &erly_etf::Term,
    ) -> Result<ModuleValue, IrError> {
        if self.source_literals.get(index) != Some(value) {
            return Err(IrError::LiteralProvenanceMismatch { index: index.get() });
        }
        Ok(ModuleValue::Image(ModuleTermIndex::from_ordinal(
            self.term_image_id,
            index.get() as usize,
        )?))
    }
}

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
    portable_roots: &'a [Option<ModuleTermIndex>],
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
        portable: &ModuleLoweringContext<'_>,
    ) -> Result<LocalFunDeclarations, IrError> {
        let mut rows = self.rows;
        for (ordinal, lambda) in self.source.iter().enumerate() {
            let target = &functions[self.target_functions[ordinal]];
            rows.push(LocalFunDeclaration {
                declared_function: portable.intern_atom(&lambda.function)?,
                function: portable.intern_atom(&target.name)?,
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
/// - [`IrError::ModuleAtomImageStorage`] if portable atom-image storage cannot
///   be reserved.
/// - [`IrError::ModuleAtomImageIndexOverflow`] if the image exceeds its locus
///   domain.
/// - [`IrError::Disasm`] for a disassembler failure.
/// - [`IrError::ChunkDecode`] for malformed module-level ETF metadata.
pub fn lower(module: &ModuleRepr, bif_resolver: &impl BifResolver) -> Result<DreamModule, IrError> {
    // Validate and allocate the complete declaration projection before the
    // first executable-instruction publication.
    let local_fun_plan = ValidatedLocalFunPlan::validate(module)?;
    let lowering_context = ModuleLoweringContext::for_module(module)?;
    let name = lowering_context.intern_atom(&module.name)?;
    let local_funs = local_fun_plan.lower(&module.functions, &lowering_context)?;
    let local_fun_new_uniq = match module.source_identity {
        dreamvm_loader::BeamSourceIdentity::RawBeam(_) => Some(module.md5),
        dreamvm_loader::BeamSourceIdentity::Synthetic => None,
    };
    let mut portable_local_fun_roots = Vec::new();
    portable_local_fun_roots
        .try_reserve_exact(module.lambdas.len())
        .map_err(|_| IrError::ModuleTermImageStorage)?;
    for (ordinal, lambda) in module.lambdas.iter().enumerate() {
        if lambda.num_free != 0 {
            portable_local_fun_roots.push(None);
            continue;
        }
        let declaration = &local_funs.rows()[ordinal];
        let root = lowering_context.append_portable_term(PortableModuleTerm::LocalFun(
            PortableLocalFun {
                module: lambda.module.clone(),
                function: lowering_context.atoms.resolve(declaration.function),
                arity: declaration.callable_arity,
                fun_label: declaration.fun_label,
                index: declaration.index,
                old_index: declaration.old_index,
                old_uniq: declaration.old_uniq,
                new_uniq: local_fun_new_uniq,
            },
        ))?;
        portable_local_fun_roots.push(Some(root));
    }
    let local_fun_context = LocalFunLoweringContext {
        source: &module.lambdas,
        declarations: &local_funs,
        portable_roots: &portable_local_fun_roots,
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

    // The frame `{file, _}` rule is documented on [`resolve_frame_file`].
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
        let func_name_idx = lowering_context.intern_atom(&func.name)?;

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
                &lowering_context,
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
                let file = resolve_frame_file(&loc.file, &named_files, &module_source_default);
                for (i, ir) in instructions.iter().enumerate().skip(before) {
                    if matches!(ir, Instruction::Line { .. } | Instruction::DebugLine { .. }) {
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
                    if matches!(ir, Instruction::Line { .. } | Instruction::DebugLine { .. }) {
                        line_map.push(i, file, line);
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
    let exported: std::collections::HashSet<(ModuleAtomIndex, u32)> = module
        .exports
        .iter()
        .map(|e| Ok((lowering_context.intern_atom(&e.name)?, e.arity)))
        .collect::<Result<_, IrError>>()?;
    let exports: Vec<(ModuleAtomIndex, u32)> = functions
        .iter()
        .map(|f| (f.name, f.arity))
        .filter(|key| exported.contains(key))
        .collect();
    let imports = module
        .imports
        .iter()
        .map(|import| {
            Ok((
                lowering_context.intern_atom(&import.module)?,
                lowering_context.intern_atom(&import.name)?,
                import.arity,
            ))
        })
        .collect::<Result<Vec<_>, IrError>>()?;

    // Attr and CInf are complete portable roots in the same module image as
    // executable literals. Runtime activation validates and builds them with
    // the rest of the cohort under one exact VM identity.
    let attributes = match &module.attributes {
        Some(value) => {
            Some(lowering_context.append_portable_term(PortableModuleTerm::Etf(value.clone()))?)
        }
        None => None,
    };
    let compile = match &module.compile_info {
        Some(value) => {
            Some(lowering_context.append_portable_term(PortableModuleTerm::Etf(value.clone()))?)
        }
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

    let records = lower_record_defs(&module.records, &lowering_context)?;
    let (select_val_index_slots, select_val_indices) =
        crate::build_select_val_indices(&instructions);
    let (atom_image, literal_image) = lowering_context.finish();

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
        atom_image,
        name,
        imports,
        functions,
        instructions,
        literal_image,
        select_val_index_slots,
        select_val_indices,
        label_offsets,
        metadata,
        line_map,
        breakpoint_lines,
        operand_type_facts,
        lowering_provenance,
        native_process_entry: false,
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

/// Lower the loader's raw `"Recs"` definitions into portable module values.
fn lower_record_defs(
    raw: &[dreamvm_loader::RawRecordDef],
    atom_table: &ModuleLoweringContext<'_>,
) -> Result<Vec<RecordDef>, IrError> {
    let mut out = Vec::with_capacity(raw.len());
    for def in raw {
        let name = atom_table.intern_atom(&def.name)?;
        let mut fields = Vec::with_capacity(def.fields.len());
        for field in &def.fields {
            let field_name = atom_table.intern_atom(&field.name)?;
            let default = match &field.default {
                Some(RawRecordDefault::Inline(value)) => {
                    Some(portable_inline_etf(atom_table, value)?)
                }
                Some(RawRecordDefault::Literal { index, value }) => {
                    Some(atom_table.exact_source_literal(*index, value)?)
                }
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
///   * A NAMED entry's fname literal (`LineFile::Named`, wire fname index >= 1:
///     an `-include`d header, an escript header, an absolute-path `erlc`
///     build) is emitted verbatim, directory component intact
///     (`erts_build_mfa_item` copies `fname_ptr[file]`, `utils.c:3435`). An
///     escript header carrying `/tmp/foo.escript` reports
///     `{file, "/tmp/foo.escript"}`.
///
///   * The module's own source (the `LineFile::Source` entry, wire fname index
///     0) is always the implicit `<module>.erl`. The C loader builds that name
///     from the module atom plus a `.erl` suffix (`beam_file.c`,
///     `beamfile_read_line`: `names[0] = erts_atom_to_string(module, ".erl")`)
///     and never consults the `CInf` `source` path for the frame file. A
///     `lists` module compiled from `/buildroot/.../lists.erl` still reports
///     `{file, "lists.erl"}`.
///
/// We distinguish the two by membership in `named_files`: a resolved file that
/// is one of the named strings is verbatim, anything else is the module's own
/// source and collapses to `<module>.erl`, whether the `CInf` source was a
/// full path, a basename, or empty.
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
/// sentinel, otherwise `entries[index - 1]` names the line. Returns `None` for a sentinel or out-of-range index --
/// the marker then contributes nothing, leaving the prior active location in
/// effect.
fn resolve_marker_location<'a>(
    location_index: u64,
    line_table: Option<&'a erly_beam_format::LineTable>,
    named_files: &std::collections::HashSet<&str>,
    default: &'a str,
) -> Option<(&'a str, u32)> {
    if location_index == 0 {
        return None;
    }
    let table = line_table?;
    let entry = table
        .entries
        .get(usize::try_from(location_index - 1).ok()?)?;
    let file = match &entry.file {
        erly_beam_format::LineFile::Source => default,
        erly_beam_format::LineFile::Named(i) => {
            let named = table.files.get(*i as usize)?;
            resolve_frame_file(named, named_files, default)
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
                Instruction::Label { .. }
                    | Instruction::Line { .. }
                    | Instruction::DebugLine { .. }
                    | Instruction::FuncInfo { .. }
            )
        })
        .map(|(i, _)| i)
}

#[cfg(test)]
mod tests;
