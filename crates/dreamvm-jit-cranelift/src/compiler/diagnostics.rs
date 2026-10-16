//! JitError and the opt-in native diagnostic capture taken while lowering.

use super::*;

// ---------------------------------------------------------------------------
// JitError
// ---------------------------------------------------------------------------

/// Errors produced by the JIT compiler.
#[derive(Debug, thiserror::Error)]
pub enum JitError {
    /// A BEAM opcode outside the supported JIT set was encountered.
    #[error("unsupported opcode for JIT: {name}")]
    UnsupportedOpcode {
        /// Opcode variant name.
        name: &'static str,
    },

    /// A portable atom coordinate does not belong to the module being
    /// compiled.
    #[error("foreign module atom coordinate reached JIT compilation")]
    ForeignAtomLocus,

    /// Portable material could not bind through the exact activated owner.
    #[error(transparent)]
    MaterialBinding(#[from] MaterialBindingError),

    /// Cranelift module error.
    #[error("cranelift module error: {0}")]
    Module(#[from] cranelift_module::ModuleError),

    /// The requested function was not found in the module.
    #[error("function not found: {name:?}/{arity}")]
    FunctionNotFound {
        /// Function atom index.
        name: AtomIndex,
        /// Function arity.
        arity: u32,
    },

    /// An opt-in native diagnostic could not preserve the schema's complete
    /// evidence contract. Normal compilation never enters this path.
    #[error("native diagnostic capture failed: {message}")]
    DiagnosticCapture {
        /// Exact capture invariant that could not be represented truthfully.
        message: String,
    },
}

// Opt-in native diagnostic capture.

/// Compile-scoped collector for one exact native definition.
///
/// The collector owns no global or thread-local state. Existing compiler and
/// artifact APIs do not allocate diagnostic data; their inner calls pass
/// `None`. The observed entry points accept this batch explicitly and append a
/// record only when the selected entry-label/role is emitted.
pub struct NativeDiagnosticBatch {
    selected: NativeFunctionIdentity,
    pub(super) comparison: NativeDiagnosticArtifactKey,
    records: Vec<NativeDiagnosticRecord>,
    #[cfg(feature = "test-observability")]
    current_native_definitions: Vec<JitCurrentNativeDefinitionSnapshot>,
}

impl NativeDiagnosticBatch {
    /// Select one exact definition and the static artifact used only as the
    /// matched AOT/JIT comparison key.
    pub fn new(selected: NativeFunctionIdentity, comparison: &PersistentArtifactKey) -> Self {
        Self {
            selected,
            comparison: NativeDiagnosticArtifactKey::new(comparison),
            records: Vec::new(),
            #[cfg(feature = "test-observability")]
            current_native_definitions: Vec::new(),
        }
    }

    /// Return the exact selected entry-label/role identity.
    pub const fn selected(&self) -> NativeFunctionIdentity {
        self.selected
    }

    /// Return the canonical static comparison identity.
    pub const fn comparison_artifact(&self) -> &NativeDiagnosticArtifactKey {
        &self.comparison
    }

    /// Return records captured by observed compiler invocations.
    pub fn records(&self) -> &[NativeDiagnosticRecord] {
        &self.records
    }

    /// Consume the compile-scoped collector.
    pub fn into_records(self) -> Vec<NativeDiagnosticRecord> {
        self.records
    }

    /// Join the selected current-native definitions to validated VM-neutral
    /// execution facts.
    ///
    /// The returned definition counters describe static emitted work. Dynamic
    /// native entry and outcome counts remain in
    /// [`dreamvm_native_code::NativeBoundarySnapshot`] and use a separate
    /// execution denominator.
    ///
    /// # Errors
    ///
    /// Returns [`JitCurrentNativeObservationError`] when `execution` does not
    /// bind to the exact activated owner's module, names a different function,
    /// or this batch retained no selected definition.
    #[cfg(feature = "test-observability")]
    pub fn current_native_observation_packet(
        &self,
        owner: &ActivatedExecutionModule,
        execution: &CompilerExecutionIr,
    ) -> Result<JitCurrentNativeObservationPacket, JitCurrentNativeObservationError> {
        build_current_native_packet(
            owner,
            execution,
            self.selected,
            &self.current_native_definitions,
        )
    }

    pub(super) fn wants(
        &self,
        source: dreamvm_ir::BeamSourceIdentity,
        function: NativeFunctionIdentity,
    ) -> bool {
        function == self.selected
            && matches!(source, dreamvm_ir::BeamSourceIdentity::RawBeam(raw) if raw == self.comparison.raw_beam())
    }

    pub(super) fn push(&mut self, capture: DiagnosticDefinitionCapture) -> Result<(), JitError> {
        #[cfg(feature = "test-observability")]
        {
            let (record, current_native) = capture.finish()?;
            self.push_record(record)?;
            self.current_native_definitions.push(current_native);
            Ok(())
        }
        #[cfg(not(feature = "test-observability"))]
        self.push_record(capture.finish()?)
    }

    pub(super) fn push_record(&mut self, record: NativeDiagnosticRecord) -> Result<(), JitError> {
        // Run the strict standalone validator while the producer still owns
        // every piece of evidence. This catches noncanonical construction at
        // the compiler boundary instead of persisting a record no reader can
        // accept.
        let bytes = record
            .canonical_bytes()
            .map_err(|error| JitError::DiagnosticCapture {
                message: error.to_string(),
            })?;
        NativeDiagnosticRecord::decode(&bytes).map_err(|error| JitError::DiagnosticCapture {
            message: error.to_string(),
        })?;
        self.records.push(record);
        Ok(())
    }
}

pub(super) struct DiagnosticDefinitionCapture {
    pub(super) definition: NativeDiagnosticDefinition,
    producer: NativeDiagnosticProducerIdentity,
    comparison_artifact: NativeDiagnosticArtifactKey,
    recipe: NativeEmissionRecipe,
    symbol: String,
    catalog_entry: Option<u32>,
    pub(super) function_names: BTreeMap<u32, NativeFunctionIdentity>,
    pub(super) lowering: DiagnosticLoweringCapture,
    pub(super) pending_evidence: Option<PendingCompilerEvidence>,
    #[cfg(feature = "test-observability")]
    pub(super) current_native: Option<JitCurrentNativeDefinitionSnapshot>,
    pub(super) placement: Option<NativeCodePlacement>,
}

pub(super) struct PendingCompilerEvidence {
    pub(super) raw_clif: NativeDiagnosticText,
    pub(super) canonical_clif: NativeDiagnosticText,
    pub(super) vcode: Option<NativeDiagnosticText>,
    pub(super) machine_code: NativeDiagnosticBytes,
    pub(super) source_ranges: Vec<NativeMachineSourceRange>,
    #[cfg_attr(not(feature = "test-observability"), allow(dead_code))]
    pub(super) machine_stack_slots: usize,
    pub(super) frame_to_fp_offset: u32,
    pub(super) alignment: u32,
    pub(super) relocations: Vec<NativeDiagnosticRelocation>,
}

impl DiagnosticDefinitionCapture {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn static_artifact(
        module: &DreamModule,
        func_ir: &FunctionIr,
        function: NativeFunctionIdentity,
        artifact: ArtifactKeyDigest,
        producer: NativeDiagnosticProducerIdentity,
        comparison_artifact: NativeDiagnosticArtifactKey,
        recipe: NativeEmissionRecipe,
        symbol: String,
        catalog_entry: Option<u32>,
        source_ips: &[usize],
        function_names: BTreeMap<u32, NativeFunctionIdentity>,
    ) -> Result<Self, JitError> {
        let dreamvm_ir::BeamSourceIdentity::RawBeam(raw) = module.metadata.source_identity else {
            return Err(JitError::DiagnosticCapture {
                message: "static diagnostic source is synthetic".to_owned(),
            });
        };
        Ok(Self {
            definition: NativeDiagnosticDefinition::static_artifact(
                raw,
                artifact,
                function,
                diagnostic_navigation(module, func_ir),
            ),
            producer,
            comparison_artifact,
            recipe,
            symbol,
            catalog_entry,
            function_names,
            lowering: DiagnosticLoweringCapture::new(source_ips),
            pending_evidence: None,
            #[cfg(feature = "test-observability")]
            current_native: None,
            placement: None,
        })
    }

    pub(super) fn finish(self) -> Result<FinishedDiagnosticCapture, JitError> {
        #[cfg(feature = "test-observability")]
        let current_native = self
            .current_native
            .ok_or_else(|| JitError::DiagnosticCapture {
                message: format!(
                    "definition {:?} has no current-native work observation",
                    self.definition.shared()
                ),
            })?;
        let pending = self
            .pending_evidence
            .ok_or_else(|| JitError::DiagnosticCapture {
                message: format!(
                    "definition {:?} has no compiled evidence",
                    self.definition.shared()
                ),
            })?;
        let placement = self.placement.ok_or_else(|| JitError::DiagnosticCapture {
            message: format!(
                "definition {:?} has no final placement",
                self.definition.shared()
            ),
        })?;
        let record = NativeDiagnosticRecord::Definition(NativeDefinitionDiagnostic {
            definition: self.definition,
            producer: self.producer,
            comparison_artifact: Some(self.comparison_artifact),
            backend: NativeDiagnosticBackend::Cranelift,
            recipe: self.recipe,
            symbol: self.symbol,
            catalog_entry: self.catalog_entry,
            sources: self.lowering.sources,
            decisions: self.lowering.decisions,
            evidence: Box::new(NativeCompilerEvidence {
                raw_clif: pending.raw_clif,
                canonical_clif: pending.canonical_clif,
                vcode: pending.vcode,
                machine_code: pending.machine_code,
                placement,
                source_ranges: pending.source_ranges,
                frame_to_fp_offset: pending.frame_to_fp_offset,
                alignment: pending.alignment,
                relocations: pending.relocations,
            }),
        });
        #[cfg(feature = "test-observability")]
        return Ok((record, current_native));
        #[cfg(not(feature = "test-observability"))]
        Ok(record)
    }
}

#[cfg(feature = "test-observability")]
type FinishedDiagnosticCapture = (NativeDiagnosticRecord, JitCurrentNativeDefinitionSnapshot);
#[cfg(not(feature = "test-observability"))]
type FinishedDiagnosticCapture = NativeDiagnosticRecord;

pub(super) fn diagnostic_navigation(
    module: &DreamModule,
    func_ir: &FunctionIr,
) -> Vec<NativeDiagnosticMfa> {
    vec![NativeDiagnosticMfa::new(
        module.module_name().as_str(),
        module
            .atom(func_ir.name)
            .expect("a diagnostic function belongs to its module image")
            .as_str(),
        func_ir.arity,
        func_ir.entry.0,
    )]
}

pub(super) struct DiagnosticLoweringCapture {
    pub(super) sources: Vec<NativeSourceSite>,
    beam_sources: HashMap<usize, NativeSourceId>,
    synthetic_sources: HashMap<(SyntheticSourceKind, Option<usize>), NativeSourceId>,
    pub(super) decisions: Vec<NativeSemanticDecision>,
    fact_ids: HashMap<(usize, OperandRole), NativeTypeFactId>,
    next_fact: usize,
    #[cfg(feature = "test-observability")]
    pub(super) current_native: Rc<RefCell<CurrentNativeLoweringObservation>>,
}

#[cfg(test)]
pub(super) fn diagnostic_isa() -> Result<OwnedTargetIsa, cranelift_module::ModuleError> {
    let mut flags = settings::builder();
    flags.set("preserve_frame_pointers", "true")?;
    // Keep these explicit here because `JITBuilder::with_flags` used to set
    // them internally. Moving ISA ownership into DREAM must not change the
    // shipped relocation policy.
    flags.set("use_colocated_libcalls", "false")?;
    flags.set("is_pic", "false")?;
    let isa_builder = cranelift_native::builder().unwrap_or_else(|message| {
        panic!("host machine is not supported: {message}");
    });
    Ok(isa_builder.finish(settings::Flags::new(flags))?)
}

pub(super) fn diagnostic_producer(
    comparison: &NativeDiagnosticArtifactKey,
    isa: &dyn TargetIsa,
    cpu_profile: CpuProfile,
    per_function_sections: bool,
) -> Result<NativeDiagnosticProducerIdentity, JitError> {
    let key = comparison.decode_key();
    let mut dimensions = key.dimensions().clone();
    dimensions.compiler = CompilerIdentity {
        backend: "cranelift".to_owned(),
        version: cranelift_codegen::VERSION.to_owned(),
        shared_flags: isa
            .flags()
            .iter()
            .map(|value| (value.name.to_owned(), value.value_string()))
            .collect(),
    };
    dimensions.target = TargetSpec {
        triple: isa.triple().to_string(),
        object_format: ObjectFormat::Elf,
        endianness: if isa.endianness() == cranelift_codegen::ir::Endianness::Little {
            Endianness::Little
        } else {
            Endianness::Big
        },
        pointer_width: isa.pointer_type().bits() as u8,
        cpu_profile,
        isa_flags: isa
            .isa_flags()
            .into_iter()
            .map(|value| (value.name.to_owned(), value.value_string()))
            .collect(),
    };
    let flags = isa.flags();
    dimensions.codegen = CodegenPolicy {
        optimization_level: flags.opt_level().to_string(),
        calling_convention: match isa.default_call_conv() {
            CallConv::SystemV => "system_v".to_owned(),
            other => format!("{other:?}").to_ascii_lowercase(),
        },
        relocation_model: if flags.is_pic() {
            "pic".to_owned()
        } else {
            "non_pic".to_owned()
        },
        code_model: "small".to_owned(),
        preserve_frame_pointers: flags.preserve_frame_pointers(),
        unwind: flags.unwind_info(),
        per_function_sections,
        use_colocated_libcalls: flags.use_colocated_libcalls(),
    };
    NativeDiagnosticProducerIdentity::new(comparison.raw_beam(), dimensions).map_err(|error| {
        JitError::DiagnosticCapture {
            message: format!("diagnostic producer identity: {error}"),
        }
    })
}

impl DiagnosticLoweringCapture {
    pub(super) fn new(source_ips: &[usize]) -> Self {
        let mut sources = Vec::new();
        let mut beam_sources = HashMap::new();
        for &offset in source_ips {
            if beam_sources.contains_key(&offset) {
                continue;
            }
            let id = NativeSourceId::from_index(sources.len())
                .expect("one native definition source table fits u32");
            sources.push(NativeSourceSite::new(
                id,
                NativeSourceLocation::BeamInstruction {
                    offset: offset as u64,
                },
            ));
            beam_sources.insert(offset, id);
        }
        Self {
            sources,
            beam_sources,
            synthetic_sources: HashMap::new(),
            decisions: Vec::new(),
            fact_ids: HashMap::new(),
            next_fact: 0,
            #[cfg(feature = "test-observability")]
            current_native: Rc::new(RefCell::new(CurrentNativeLoweringObservation::default())),
        }
    }

    pub(super) fn beam(&self, offset: usize) -> NativeSourceId {
        self.beam_sources[&offset]
    }

    pub(super) fn synthetic(
        &mut self,
        kind: SyntheticSourceKind,
        nearest_beam_offset: Option<usize>,
    ) -> NativeSourceId {
        let key = (kind, nearest_beam_offset);
        if let Some(&id) = self.synthetic_sources.get(&key) {
            return id;
        }
        let id = NativeSourceId::from_index(self.sources.len())
            .expect("one native definition source table fits u32");
        self.sources.push(NativeSourceSite::new(
            id,
            NativeSourceLocation::Synthetic {
                kind,
                nearest_beam_offset: nearest_beam_offset.map(|offset| offset as u64),
            },
        ));
        self.synthetic_sources.insert(key, id);
        id
    }

    pub(super) fn set_beam_source(&self, builder: &mut FunctionBuilder<'_>, offset: usize) {
        builder.set_srcloc(SourceLoc::new(self.beam(offset).cranelift_bits()));
    }

    pub(super) fn set_synthetic_source(
        &mut self,
        builder: &mut FunctionBuilder<'_>,
        kind: SyntheticSourceKind,
        nearest_beam_offset: Option<usize>,
    ) {
        let source = self.synthetic(kind, nearest_beam_offset);
        builder.set_srcloc(SourceLoc::new(source.cranelift_bits()));
    }

    pub(super) fn record_available_facts(
        &mut self,
        module: &DreamModule,
        instr: &Instruction,
        offset: usize,
    ) {
        let source = self.beam(offset);
        for role in [
            OperandRole::A,
            OperandRole::B,
            OperandRole::C,
            OperandRole::Src,
            OperandRole::Dst,
        ] {
            let Some(fact) = module.operand_type_facts.get(offset, role) else {
                continue;
            };
            let Some(value) = diagnostic_operand_value(instr, role) else {
                continue;
            };
            let fact_id = NativeTypeFactId::from_index(self.next_fact)
                .expect("one native definition fact table fits u32");
            self.next_fact += 1;
            self.fact_ids.insert((offset, role), fact_id);
            self.decisions
                .push(NativeSemanticDecision::TypeFactAvailable {
                    fact_id,
                    source,
                    value,
                    fact: match fact.kind {
                        TypeFactKind::SmallInteger => NativeTypeFact::SmallInteger,
                        TypeFactKind::Integer => NativeTypeFact::Integer,
                        TypeFactKind::Float => NativeTypeFact::Float,
                    },
                });
        }
    }

    pub(super) fn guard(&mut self, source: NativeSourceId, kind: NativeGuardKind) {
        self.decisions.push(NativeSemanticDecision::Guard {
            source,
            kind,
            disposition: NativeGuardDisposition::Emitted,
        });
    }

    pub(super) fn helper(&mut self, source: NativeSourceId, helper: NativeHelper) {
        self.decisions
            .push(NativeSemanticDecision::HelperCall { source, helper });
    }

    pub(super) fn exit(&mut self, source: NativeSourceId, kind: NativeExitKind) {
        self.decisions
            .push(NativeSemanticDecision::Exit { source, kind });
    }

    pub(super) fn consume_fact(&mut self, offset: usize, role: OperandRole) {
        let fact_id = self.fact_ids[&(offset, role)];
        self.decisions
            .push(NativeSemanticDecision::TypeFactConsumed {
                fact_id,
                source: self.beam(offset),
            });
        let guard = self.synthetic(SyntheticSourceKind::Guard, Some(offset));
        self.decisions.push(NativeSemanticDecision::Guard {
            source: guard,
            kind: NativeGuardKind::Type,
            disposition: NativeGuardDisposition::Elided,
        });
    }

    pub(super) fn materialization(
        &mut self,
        offset: usize,
        kind: ArtifactMaterialKind,
        ordinal: usize,
    ) -> Result<(), JitError> {
        let ordinal = u32::try_from(ordinal).map_err(|_| JitError::DiagnosticCapture {
            message: "diagnostic material ordinal does not fit u32".to_owned(),
        })?;
        let source = self.synthetic(SyntheticSourceKind::Material, Some(offset));
        self.decisions
            .push(NativeSemanticDecision::Materialization {
                source,
                kind,
                ordinal,
            });
        Ok(())
    }
}

fn diagnostic_operand_value(
    instr: &Instruction,
    role: OperandRole,
) -> Option<NativeDiagnosticValue> {
    let operand = match (instr, role) {
        (Instruction::GcBif2 { a, .. } | Instruction::Bif2 { a, .. }, OperandRole::A) => Some(a),
        (Instruction::GcBif2 { b, .. } | Instruction::Bif2 { b, .. }, OperandRole::B) => Some(b),
        (Instruction::IsInteger { src, .. }, OperandRole::Src) => Some(src),
        (
            Instruction::BsStartMatch3 { src, .. } | Instruction::BsStartMatch4 { src, .. },
            OperandRole::Src,
        ) => Some(src),
        _ => None,
    };
    if role == OperandRole::Dst {
        return Some(NativeDiagnosticValue::Result);
    }
    match operand? {
        Operand::Register(Register::X(index)) => Some(NativeDiagnosticValue::X(u32::from(*index))),
        Operand::Register(Register::Y(index)) => Some(NativeDiagnosticValue::Y(u32::from(*index))),
        Operand::Literal(_) => None,
    }
}

pub(super) fn capture_compiler_evidence(
    function: &Function,
    context: &Context,
    identity: NativeFunctionIdentity,
    function_names: &BTreeMap<u32, NativeFunctionIdentity>,
    source_count: usize,
    alignment: u32,
) -> Result<PendingCompilerEvidence, JitError> {
    if !function.sized_stack_slots.is_empty() || !function.dynamic_stack_slots.is_empty() {
        return Err(JitError::DiagnosticCapture {
            message: "schema 1 cannot represent CLIF stack slots".to_owned(),
        });
    }
    let compiled = context
        .compiled_code()
        .ok_or_else(|| JitError::DiagnosticCapture {
            message: "Cranelift returned no compiled code after define_function".to_owned(),
        })?;
    let (machine_stack_slots, frame_to_fp_offset) =
        if let Some(frame) = compiled.buffer.frame_layout() {
            if !frame.stackslots.is_empty() {
                return Err(JitError::DiagnosticCapture {
                    message: "schema 1 cannot represent machine stack slots".to_owned(),
                });
            }
            (frame.stackslots.iter().count(), frame.frame_to_fp_offset)
        } else {
            (0, 0)
        };

    let mut canonical = function.clone();
    canonical.name = UserFuncName::User(UserExternalName::new(
        u32::from(identity.role().code()),
        identity.entry_label(),
    ));
    let user_names: Vec<_> = canonical
        .params
        .user_named_funcs()
        .iter()
        .map(|(reference, name)| (reference, name.clone()))
        .collect();
    for (reference, name) in user_names {
        if name.namespace != 0 {
            return Err(JitError::DiagnosticCapture {
                message: format!(
                    "cannot canonicalize product-specific user name u{}:{}",
                    name.namespace, name.index
                ),
            });
        }
        let target =
            function_names
                .get(&name.index)
                .ok_or_else(|| JitError::DiagnosticCapture {
                    message: format!(
                        "no typed native identity resolves product function id {}",
                        name.index
                    ),
                })?;
        canonical.params.reset_user_func_name(
            reference,
            UserExternalName::new(u32::from(target.role().code()), target.entry_label()),
        );
    }

    let mut source_ranges = Vec::new();
    for range in compiled.buffer.get_srclocs_sorted() {
        let Some(source) = NativeSourceId::from_cranelift_bits(range.loc.bits()) else {
            continue;
        };
        if source.index() >= source_count {
            return Err(JitError::DiagnosticCapture {
                message: format!(
                    "machine source id {} is outside the definition source table",
                    source.index()
                ),
            });
        }
        if range.start < range.end {
            source_ranges.push(NativeMachineSourceRange {
                start: range.start,
                end: range.end,
                source,
            });
        }
    }

    let mut relocations = Vec::new();
    for relocation in compiled.buffer.relocs() {
        let (kind, width) = diagnostic_relocation_kind(relocation.kind)?;
        relocations.push(NativeDiagnosticRelocation {
            offset: relocation.offset,
            width,
            kind,
            backend_kind: format!("{:?}", relocation.kind),
            target: diagnostic_relocation_target(
                &relocation.target,
                function,
                identity,
                function_names,
            )?,
            addend: relocation.addend,
        });
    }

    Ok(PendingCompilerEvidence {
        raw_clif: NativeDiagnosticText::new(function.display().to_string()),
        canonical_clif: NativeDiagnosticText::new(canonical.display().to_string()),
        vcode: compiled.vcode.clone().map(NativeDiagnosticText::new),
        machine_code: NativeDiagnosticBytes::new(compiled.code_buffer().to_vec()),
        source_ranges,
        machine_stack_slots,
        frame_to_fp_offset,
        alignment,
        relocations,
    })
}

fn diagnostic_relocation_target(
    target: &FinalizedRelocTarget,
    function: &Function,
    identity: NativeFunctionIdentity,
    function_names: &BTreeMap<u32, NativeFunctionIdentity>,
) -> Result<NativeDiagnosticRelocationTarget, JitError> {
    match target {
        FinalizedRelocTarget::ExternalName(ExternalName::User(reference)) => {
            let name = function
                .params
                .user_named_funcs()
                .get(*reference)
                .ok_or_else(|| JitError::DiagnosticCapture {
                    message: format!("relocation names missing user reference {reference}"),
                })?;
            if name.namespace != 0 {
                return Err(JitError::DiagnosticCapture {
                    message: format!(
                        "relocation uses unsupported user namespace u{}:{}",
                        name.namespace, name.index
                    ),
                });
            }
            let target = function_names.get(&name.index).copied().ok_or_else(|| {
                JitError::DiagnosticCapture {
                    message: format!(
                        "relocation function id {} has no typed native identity",
                        name.index
                    ),
                }
            })?;
            Ok(NativeDiagnosticRelocationTarget::Definition(target))
        }
        FinalizedRelocTarget::ExternalName(name) => Ok(NativeDiagnosticRelocationTarget::Symbol(
            name.display(Some(&function.params)).to_string(),
        )),
        FinalizedRelocTarget::Func(0) => Ok(NativeDiagnosticRelocationTarget::Definition(identity)),
        FinalizedRelocTarget::Func(offset) => Err(JitError::DiagnosticCapture {
            message: format!(
                "diagnostic schema 1 cannot retain intra-function relocation target offset {offset}"
            ),
        }),
    }
}

fn diagnostic_relocation_kind(
    relocation: Reloc,
) -> Result<(NativeDiagnosticRelocationKind, u8), JitError> {
    match relocation {
        Reloc::Abs4 => Ok((NativeDiagnosticRelocationKind::Absolute, 4)),
        Reloc::Abs8 => Ok((NativeDiagnosticRelocationKind::Absolute, 8)),
        Reloc::X86PCRel4 | Reloc::X86SecRel => Ok((NativeDiagnosticRelocationKind::PcRelative, 4)),
        Reloc::X86CallPCRel4 | Reloc::X86CallPLTRel4 => {
            Ok((NativeDiagnosticRelocationKind::Call, 4))
        }
        Reloc::X86GOTPCRel4 => Ok((NativeDiagnosticRelocationKind::GotRelative, 4)),
        other => Err(JitError::DiagnosticCapture {
            message: format!("schema 1 has no relocation family for {other:?}"),
        }),
    }
}
