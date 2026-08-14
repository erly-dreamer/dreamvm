//! Versioned relocatable encoding for one lowered module.
//!
//! The wire form is deliberately independent of Rust enum layout and VM-local
//! dispatch identities. Every enum receives an explicit tag; atoms are looked
//! up in the lowering-recorded admission plan; BIFs are written as MFAs; ETF
//! carries literal terms; and every derived runtime cache is rebuilt.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use dreamvm_loader::{BeamSourceIdentity, LoadedModuleInfo};
use dreamvm_term::{AtomIndex, BifRef, BifResolver, BifSymbolizer, OffHeapTerm};
use erly_symbols::{Atom, Mfa};

use crate::{
    AtomLowerer, BreakpointLineTable, BsConstructSegment, BsFieldFlags, BsMatchCommand,
    BsStartMode, CanonicalLocalFunProjection, DreamModule, ExtFunc, FReg, FactBound, FunctionIr,
    Instruction, Label, LabelOffsets, LineMap, LocalFunDeclaration, LocalFunDeclarations,
    LoweringProvenance, MakeFun3Args, ModuleMetadata, Operand, OperandRole, OperandTypeFact,
    OperandTypeFacts, RecordDef, RecordFieldDef, Register, TypeFactKind,
};

const MAGIC: &[u8; 8] = b"DREAMIR\0";
/// Exact version of the relocatable one-module wire schema.
pub const RELOCATABLE_IR_SCHEMA_VERSION: u32 = 9;

/// Atoms in first lowering-admission-attempt order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AtomAdmissionPlan {
    atoms: Vec<Atom>,
}

impl AtomAdmissionPlan {
    /// Construct a plan, rejecting duplicate canonical names.
    ///
    /// # Errors
    ///
    /// Returns [`RelocatableCodecError::DuplicateAtom`] when two entries share
    /// a canonical name. Admission order is the plan's meaning, so a repeat
    /// would make the replay ambiguous rather than merely redundant.
    pub fn new(atoms: Vec<Atom>) -> Result<Self, RelocatableCodecError> {
        let mut seen = HashSet::with_capacity(atoms.len());
        for atom in &atoms {
            if !seen.insert(atom.as_str()) {
                return Err(RelocatableCodecError::DuplicateAtom(
                    atom.as_str().to_owned(),
                ));
            }
        }
        Ok(Self { atoms })
    }

    /// Borrow the canonical atoms in replay order.
    pub fn atoms(&self) -> &[Atom] {
        &self.atoms
    }

    /// Number of unique admission attempts in the plan.
    pub fn len(&self) -> usize {
        self.atoms.len()
    }

    /// Whether the plan is empty.
    pub fn is_empty(&self) -> bool {
        self.atoms.is_empty()
    }
}

#[derive(Debug, Default)]
struct RecordingState {
    seen: HashSet<Atom>,
    atoms: Vec<Atom>,
}

/// [`AtomLowerer`] adapter that records each atom's first admission attempt.
///
/// Lowering uses `&self`, so the recorder uses a mutex for interior mutability.
/// The operation remains synchronous; no global registry or async runtime is
/// introduced.
pub struct RecordingAtomLowerer<'a, L> {
    inner: &'a L,
    state: Mutex<RecordingState>,
}

impl<'a, L> RecordingAtomLowerer<'a, L> {
    /// Wrap an existing atom lowerer.
    pub fn new(inner: &'a L) -> Self {
        Self {
            inner,
            state: Mutex::new(RecordingState::default()),
        }
    }

    /// Snapshot the unique atom plan in first-attempt order.
    ///
    /// # Panics
    ///
    /// Panics if the internal mutex is poisoned, which only happens if a
    /// prior call to [`RecordingAtomLowerer::plan`] or the `AtomLowerer`
    /// impl's `record` helper panicked while holding the lock.
    pub fn plan(&self) -> AtomAdmissionPlan {
        let state = self.state.lock().expect("atom-plan recorder poisoned");
        AtomAdmissionPlan {
            atoms: state.atoms.clone(),
        }
    }

    fn record(&self, atom: &Atom) {
        let mut state = self.state.lock().expect("atom-plan recorder poisoned");
        if state.seen.insert(atom.clone()) {
            state.atoms.push(atom.clone());
        }
    }
}

impl<L: AtomLowerer> AtomLowerer for RecordingAtomLowerer<'_, L> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.record(atom);
        self.inner.lower_atom(atom)
    }

    fn try_lower_atom(&self, atom: &Atom) -> Result<AtomIndex, crate::IrError> {
        self.record(atom);
        self.inner.try_lower_atom(atom)
    }
}

/// Hard correctness bounds for one relocatable module payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelocatableDecodeLimits {
    /// Maximum complete payload size.
    pub max_payload_bytes: usize,
    /// Maximum atoms in the admission plan.
    pub max_atoms: usize,
    /// Maximum instructions in one module.
    pub max_instructions: usize,
    /// Maximum entries in any other vector or table.
    pub max_collection_entries: usize,
    /// Maximum UTF-8 string length.
    pub max_string_bytes: usize,
    /// Maximum bytes in one ETF term.
    pub max_term_bytes: usize,
}

impl Default for RelocatableDecodeLimits {
    fn default() -> Self {
        Self {
            max_payload_bytes: 512 * 1024 * 1024,
            max_atoms: 1_048_576,
            max_instructions: 16_777_216,
            max_collection_entries: 16_777_216,
            max_string_bytes: 1024 * 1024,
            max_term_bytes: 128 * 1024 * 1024,
        }
    }
}

/// A decoded module plus the exact atom plan that was replayed to bind it.
#[derive(Debug)]
pub struct DecodedRelocatableModule {
    /// Fully bound module with all derived caches rebuilt empty or from content.
    pub module: DreamModule,
    /// Canonical atom replay order carried by the payload.
    pub atom_plan: AtomAdmissionPlan,
}

/// One relocatable payload that passed complete symbolic validation.
///
/// Preparation resolves every required BIF by MFA and constructs a complete
/// module in an isolated atom namespace. It therefore performs every fallible
/// format and structural check before a live atom owner is touched. The
/// prepared value then carries the validated admission plan and provenance
/// summary into one live binding pass without repeating symbolic validation.
pub struct PreparedRelocatableModule<'a> {
    bytes: &'a [u8],
    module_offset: usize,
    atom_plan: AtomAdmissionPlan,
    loaded: LoadedModuleInfo,
    source_identity: BeamSourceIdentity,
    keep_type_facts: bool,
    limits: RelocatableDecodeLimits,
    local_fun_storage: LocalFunDecodeStorage,
}

impl PreparedRelocatableModule<'_> {
    /// Atom names in the exact order that live binding will replay them.
    pub const fn atom_plan(&self) -> &AtomAdmissionPlan {
        &self.atom_plan
    }

    /// Module name, OTP MD5, and compiler-emitted `on_load` identity proved by
    /// the symbolic payload.
    pub const fn loaded_info(&self) -> &LoadedModuleInfo {
        &self.loaded
    }

    /// Bind the already-validated payload into live atom and BIF owners.
    ///
    /// A failure after this call starts may follow partial atom admission and
    /// is therefore an ordinary module-load failure, not an artifact retry
    /// signal.
    ///
    /// # Errors
    ///
    /// Returns [`RelocatableCodecError::AtomBinding`] when the live atom owner
    /// rejects a plan entry, typically because the atom table is at its cap,
    /// and [`RelocatableCodecError::BifBinding`] when a canonical MFA the
    /// payload needs is not registered in this VM. The payload's own shape and
    /// local-fun storage were already validated and reserved by
    /// [`prepare_relocatable_module`], so a failure here is about the target
    /// VM rather than the artifact.
    pub fn bind(
        self,
        atoms: &impl AtomLowerer,
        bifs: &impl BifResolver,
    ) -> Result<DecodedRelocatableModule, RelocatableCodecError> {
        let mut dec = Decoder::new_at_with_local_fun_storage(
            self.bytes,
            self.module_offset,
            atoms,
            bifs,
            self.limits,
            self.local_fun_storage,
        );
        dec.bind_plan(&self.atom_plan)?;
        let module = dec.module(self.source_identity, self.keep_type_facts)?;
        debug_assert_eq!(dec.remaining(), 0);
        Ok(DecodedRelocatableModule {
            module,
            atom_plan: self.atom_plan,
        })
    }
}

/// Typed failures at the relocatable IR format and binding boundary.
#[derive(Debug, thiserror::Error)]
pub enum RelocatableCodecError {
    /// The payload does not start with the relocatable IR magic.
    #[error("invalid relocatable IR magic")]
    InvalidMagic,
    /// Only the exact current pre-1.0 schema is accepted.
    #[error("unsupported relocatable IR schema version {0}")]
    UnsupportedVersion(u32),
    /// Reserved header bits must remain zero.
    #[error("non-zero relocatable IR header flags {0:#x}")]
    HeaderFlags(u32),
    /// Input ended before the declared field was complete.
    #[error("truncated relocatable IR payload")]
    Truncated,
    /// Bytes remained after the one declared module.
    #[error("{0} trailing bytes after relocatable IR module")]
    TrailingBytes(usize),
    /// A count or length exceeded its hard correctness bound.
    #[error("{what} {actual} exceeds limit {limit}")]
    Limit {
        /// The bounded field.
        what: &'static str,
        /// Decoded value.
        actual: u64,
        /// Configured maximum.
        limit: usize,
    },
    /// A wire `u64` could not fit the host's address space.
    #[error("{0} does not fit this host's address space")]
    HostSize(&'static str),
    /// Exact-capacity storage for a validated schema structure was unavailable.
    #[error("could not reserve relocatable IR storage for {0}")]
    Storage(&'static str),
    /// A tag was not defined by this schema.
    #[error("unknown {kind} tag {tag}")]
    UnknownTag {
        /// Tagged type name.
        kind: &'static str,
        /// Unknown numeric tag.
        tag: u32,
    },
    /// Boolean fields accept only zero and one.
    #[error("invalid boolean byte {0}")]
    InvalidBool(u8),
    /// A string was not valid UTF-8.
    #[error("invalid UTF-8 in {0}")]
    InvalidUtf8(&'static str),
    /// An atom name violated the canonical atom constraints.
    #[error("invalid atom name in admission plan")]
    InvalidAtom,
    /// The plan repeated one canonical atom.
    #[error("duplicate atom {0:?} in admission plan")]
    DuplicateAtom(String),
    /// An encoded field referenced an atom absent from the plan.
    #[error("atom {0:?} is absent from the admission plan")]
    AtomNotInPlan(String),
    /// An atom dictionary index was invalid.
    #[error("atom dictionary index {0} is out of range")]
    AtomIndex(u32),
    /// Replaying a valid plan failed against the live atom owner.
    #[error("could not bind atom {atom:?}: {reason}")]
    AtomBinding {
        /// Canonical atom name.
        atom: String,
        /// Live owner error.
        reason: String,
    },
    /// A live BIF handle had no canonical MFA identity.
    #[error("BIF handle {0} cannot be symbolized")]
    BifSymbolization(u32),
    /// A required canonical BIF MFA is absent from the target VM.
    #[error("required BIF {0} is not registered")]
    BifBinding(Mfa),
    /// ETF literal encoding or decoding failed.
    #[error("ETF literal error: {0}")]
    Etf(String),
    /// A decoded source file index was invalid.
    #[error("line-map file index {0} is out of range")]
    LineFileIndex(u32),
    /// A decoded instruction offset was outside the module.
    #[error("{what} instruction offset {ip} is outside {instructions} instructions")]
    InstructionOffset {
        /// Owning table.
        what: &'static str,
        /// Invalid offset.
        ip: u64,
        /// Instruction count.
        instructions: usize,
    },
    /// Structural module validation failed after decoding.
    #[error("decoded module is structurally invalid: {0}")]
    InvalidModule(String),
}

/// Encode one module with a schema-explicit, deterministic relocatable form.
///
/// # Errors
///
/// Returns [`RelocatableCodecError::AtomNotInPlan`] when the module names an
/// atom `atom_plan` does not admit, [`RelocatableCodecError::BifSymbolization`]
/// when `bifs` cannot give a live BIF handle a canonical MFA, and
/// [`RelocatableCodecError::Etf`] when a literal will not encode.
pub fn encode_relocatable_module(
    module: &DreamModule,
    atom_plan: &AtomAdmissionPlan,
    bifs: &impl BifSymbolizer,
) -> Result<Vec<u8>, RelocatableCodecError> {
    validate_local_fun_module(module)?;
    let mut enc = Encoder::new(atom_plan, bifs)?;
    enc.bytes.extend_from_slice(MAGIC);
    enc.u32(RELOCATABLE_IR_SCHEMA_VERSION);
    enc.u32(0);
    enc.atom_plan(atom_plan)?;
    enc.module(module)?;
    Ok(enc.bytes)
}

fn validate_local_fun_module(module: &DreamModule) -> Result<(), RelocatableCodecError> {
    let rows = module.metadata.local_funs.rows();
    let mut local_fun_shapes = Vec::new();
    local_fun_shapes
        .try_reserve_exact(rows.len())
        .map_err(|_| RelocatableCodecError::Storage("local-fun validation shapes"))?;
    local_fun_shapes.extend(rows.iter().map(|row| (row.fun_label, 0, 0)));
    local_fun_shapes.sort_unstable();
    if local_fun_shapes
        .windows(2)
        .any(|rows| rows[0].0 == rows[1].0)
    {
        return Err(RelocatableCodecError::InvalidModule(
            "multiple local-fun declarations name one target label".to_owned(),
        ));
    }
    if !rows.is_empty() {
        let mut owner_starts = Vec::new();
        owner_starts
            .try_reserve_exact(module.functions.len())
            .map_err(|_| RelocatableCodecError::Storage("local-fun function-owner ranges"))?;
        function_owner_starts(
            &module.name,
            &module.functions,
            &module.instructions,
            &module.label_offsets,
            &mut owner_starts,
        )?;
        for (ordinal, row) in rows.iter().enumerate() {
            if row.old_index
                != i32::try_from(ordinal)
                    .map_err(|_| RelocatableCodecError::HostSize("local-fun declaration ordinal"))?
                || row.total_arity.checked_sub(row.num_free) != Some(row.callable_arity)
                || u8::try_from(row.callable_arity).is_err()
            {
                return Err(RelocatableCodecError::InvalidModule(
                    "local-fun declaration is not canonical".to_owned(),
                ));
            }
            let owner = function_owner_for_label(
                &owner_starts,
                module.instructions.len(),
                &module.label_offsets,
                row.fun_label,
            )
            .ok_or_else(|| {
                RelocatableCodecError::InvalidModule(
                    "local-fun target label has no function owner".to_owned(),
                )
            })?;
            if module.functions[owner].name != row.function {
                return Err(RelocatableCodecError::InvalidModule(
                    "local-fun target function does not own its label".to_owned(),
                ));
            }
        }
    }
    local_fun_shapes.clear();
    local_fun_shapes.extend(
        rows.iter()
            .map(|row| (row.index, row.callable_arity, row.num_free)),
    );
    local_fun_shapes.sort_unstable();
    local_fun_shapes.dedup();
    for instruction in &module.instructions {
        let Instruction::MakeFun3(args) = instruction else {
            continue;
        };
        let (first, last) = module
            .metadata
            .local_funs
            .canonical_projection(args.index, args.arity)
            .ok_or_else(|| {
                RelocatableCodecError::InvalidModule(
                    "make_fun3 key is absent from local-fun declarations".to_owned(),
                )
            })?;
        if args.module != module.name
            || args.function != last.function
            || args.fun_label != last.fun_label
            || args.old_index != first.old_index
            || args.old_uniq != first.old_uniq
            || args.env.len() != args.num_free as usize
            || local_fun_shapes
                .binary_search(&(args.index, args.arity, args.num_free))
                .is_err()
        {
            return Err(RelocatableCodecError::InvalidModule(
                "make_fun3 does not match its canonical local-fun declaration".to_owned(),
            ));
        }
    }
    Ok(())
}

/// Validate one relocatable module without touching the live atom owner.
///
/// `source_identity` comes from the artifact directory that admitted this
/// payload; it is never read from the IR bytes. `keep_type_facts` is the live
/// type-fact trust decision made from that directory's source `Type` version
/// and the current diagnostic policy.
///
/// # Errors
///
/// Returns any [`RelocatableCodecError`] the payload earns: the header
/// variants for a foreign or stale artifact, [`RelocatableCodecError::Limit`]
/// and [`RelocatableCodecError::Truncated`] for a malformed one,
/// [`RelocatableCodecError::TrailingBytes`] when bytes follow the one declared
/// module, [`RelocatableCodecError::BifBinding`] when a required MFA is absent
/// from this VM, [`RelocatableCodecError::Storage`] when valid schema proof
/// storage is unavailable, and [`RelocatableCodecError::InvalidModule`] when
/// the decoded module fails structural validation. Every failure here happens
/// before any live owner is touched. Structural failures are artifact-retry
/// signals; storage failure is a host-resource fallback, not payload
/// corruption.
pub fn prepare_relocatable_module<'a>(
    bytes: &'a [u8],
    bifs: &impl BifResolver,
    source_identity: BeamSourceIdentity,
    keep_type_facts: bool,
    limits: RelocatableDecodeLimits,
) -> Result<PreparedRelocatableModule<'a>, RelocatableCodecError> {
    if bytes.len() > limits.max_payload_bytes {
        return Err(RelocatableCodecError::Limit {
            what: "payload bytes",
            actual: bytes.len() as u64,
            limit: limits.max_payload_bytes,
        });
    }
    // Validate the complete payload against an isolated symbolic namespace
    // before touching either live registry. This first pass constructs and
    // structurally validates a module, including ETF atoms, instruction tags,
    // label references, and the absence of trailing bytes. Its AtomIndex and
    // BifRef values are deliberately local placeholders.
    let validation_atoms = ValidationAtomLowerer::new(bytes, limits)?;
    let validation_bifs = ValidationBifResolver(bifs);
    let mut validation = Decoder::new(bytes, &validation_atoms, &validation_bifs, limits);
    let atom_plan = validation.header_and_atom_plan()?;
    let module_offset = validation.pos;
    validation.bind_plan(&atom_plan)?;
    let symbolic_module = validation.module(source_identity, keep_type_facts)?;
    if validation.remaining() != 0 {
        return Err(RelocatableCodecError::TrailingBytes(validation.remaining()));
    }
    let loaded = symbolic_loaded_info(&symbolic_module);
    let (mut local_fun_rows, mut local_fun_canonical) =
        symbolic_module.metadata.local_funs.into_storage();
    let mut local_fun_capture_shapes = std::mem::take(&mut validation.local_fun_capture_shapes);
    let mut local_fun_owner_starts = std::mem::take(&mut validation.local_fun_owner_starts);
    let local_fun_count = local_fun_rows.len();
    if local_fun_capture_shapes.capacity() < local_fun_count {
        local_fun_capture_shapes
            .try_reserve_exact(local_fun_count - local_fun_capture_shapes.len())
            .map_err(|_| RelocatableCodecError::Storage("local-fun capture shapes"))?;
    }
    local_fun_rows.clear();
    local_fun_canonical.clear();
    local_fun_capture_shapes.clear();
    local_fun_owner_starts.clear();

    Ok(PreparedRelocatableModule {
        bytes,
        module_offset,
        atom_plan,
        loaded,
        source_identity,
        keep_type_facts,
        limits,
        local_fun_storage: (
            local_fun_rows,
            local_fun_canonical,
            local_fun_capture_shapes,
            local_fun_owner_starts,
        ),
    })
}

/// Decode and bind one relocatable module through the prepared boundary.
///
/// # Errors
///
/// Returns whatever [`prepare_relocatable_module`] or
/// [`PreparedRelocatableModule::bind`] returns. Because the two phases are
/// collapsed here, the caller cannot tell a pre-binding validation failure
/// from a partially-applied binding failure; call the two separately when that
/// distinction decides whether to retry the artifact.
pub fn decode_relocatable_module(
    bytes: &[u8],
    atoms: &impl AtomLowerer,
    bifs: &impl BifResolver,
    source_identity: BeamSourceIdentity,
    keep_type_facts: bool,
    limits: RelocatableDecodeLimits,
) -> Result<DecodedRelocatableModule, RelocatableCodecError> {
    prepare_relocatable_module(bytes, bifs, source_identity, keep_type_facts, limits)?
        .bind(atoms, bifs)
}

fn symbolic_loaded_info(module: &DreamModule) -> LoadedModuleInfo {
    let on_load = module
        .functions
        .iter()
        .enumerate()
        .find_map(|(index, function)| {
            let start = module.label_offsets.get(&function.entry).copied()?;
            let end = module
                .functions
                .get(index + 1)
                .and_then(|next| module.label_offsets.get(&next.entry).copied())
                .unwrap_or(module.instructions.len());
            module.instructions[start..end]
                .iter()
                .any(|instruction| matches!(instruction, Instruction::OnLoad))
                .then(|| Mfa::new(module.name.atom().clone(), function.name.atom().clone(), 0))
        });
    LoadedModuleInfo {
        name: module.name.atom().clone(),
        md5: module.metadata.md5,
        on_load,
    }
}

fn function_entry_offsets(
    functions: &[FunctionIr],
    label_offsets: &LabelOffsets,
) -> Result<Vec<usize>, RelocatableCodecError> {
    let mut entries = Vec::with_capacity(functions.len());
    for function in functions {
        let entry = label_offsets.get(&function.entry).copied().ok_or_else(|| {
            RelocatableCodecError::InvalidModule(format!(
                "function entry label {} is absent",
                function.entry.0
            ))
        })?;
        if entries.last().is_some_and(|prior| entry <= *prior) {
            return Err(RelocatableCodecError::InvalidModule(
                "function entries are duplicated or not in code order".to_owned(),
            ));
        }
        entries.push(entry);
    }
    Ok(entries)
}

fn function_owner_starts(
    module: &AtomIndex,
    functions: &[FunctionIr],
    instructions: &[Instruction],
    label_offsets: &LabelOffsets,
    starts: &mut Vec<usize>,
) -> Result<(), RelocatableCodecError> {
    starts.clear();
    assert!(
        starts.capacity() >= functions.len(),
        "local-fun function-owner storage must be pre-reserved"
    );
    let mut latest_label = None;
    let mut prior_entry = None;
    let mut next_function = 0usize;
    for (ip, instruction) in instructions.iter().enumerate() {
        match instruction {
            Instruction::Label { .. } => latest_label = Some(ip),
            Instruction::FuncInfo {
                module: owner_module,
                function,
                arity,
            } if functions.get(next_function).is_some_and(|expected| {
                owner_module == module && function == &expected.name && arity == &expected.arity
            }) =>
            {
                let expected = &functions[next_function];
                let entry = *label_offsets.get(&expected.entry).ok_or_else(|| {
                    RelocatableCodecError::InvalidModule(
                        "local-fun function entry label is absent".to_owned(),
                    )
                })?;
                let start = latest_label.ok_or_else(|| {
                    RelocatableCodecError::InvalidModule(
                        "local-fun function has no pre-FuncInfo label".to_owned(),
                    )
                })?;
                if start >= ip || (entry < ip && entry != start) {
                    return Err(RelocatableCodecError::InvalidModule(
                        "local-fun function prelude is not in code order".to_owned(),
                    ));
                }
                if starts.last().is_some_and(|prior| start <= *prior)
                    || prior_entry.is_some_and(|prior| start <= prior)
                {
                    return Err(RelocatableCodecError::InvalidModule(
                        "local-fun function preludes overlap or repeat".to_owned(),
                    ));
                }
                starts.push(start);
                prior_entry = Some(entry);
                latest_label = None;
                next_function += 1;
            }
            Instruction::Line { .. } => {}
            _ => latest_label = None,
        }
    }
    if starts.len() != functions.len() {
        return Err(RelocatableCodecError::InvalidModule(
            "local-fun function preludes are incomplete".to_owned(),
        ));
    }
    Ok(())
}

fn function_owner_for_label(
    starts: &[usize],
    instruction_count: usize,
    label_offsets: &LabelOffsets,
    label: u32,
) -> Option<usize> {
    let target = *label_offsets.get(&Label(label))?;
    let position = starts.partition_point(|start| *start <= target);
    let owner = position.checked_sub(1)?;
    let end = starts.get(owner + 1).copied().unwrap_or(instruction_count);
    (target < end).then_some(owner)
}

fn first_body_instruction_index(
    instructions: &[Instruction],
    start: usize,
    end: usize,
) -> Option<usize> {
    instructions[start..end]
        .iter()
        .position(|instruction| {
            !matches!(
                instruction,
                Instruction::Label { .. } | Instruction::Line { .. } | Instruction::FuncInfo { .. }
            )
        })
        .map(|offset| start + offset)
}

fn validate_nif_start_layout(module: &DreamModule) -> Result<(), RelocatableCodecError> {
    let intercept_count = module
        .instructions
        .iter()
        .filter(|instruction| matches!(instruction, Instruction::NifStartBifIntercept { .. }))
        .count();
    if intercept_count == 0 {
        return Ok(());
    }
    let entries = function_entry_offsets(&module.functions, &module.label_offsets)?;
    let mut head_intercepts = 0;
    for (index, function) in module.functions.iter().enumerate() {
        let start = entries[index];
        let end = entries
            .get(index + 1)
            .copied()
            .unwrap_or(module.instructions.len());
        let Some(body) = first_body_instruction_index(&module.instructions, start, end) else {
            continue;
        };
        if let Instruction::NifStartBifIntercept { arity, .. } = &module.instructions[body] {
            head_intercepts += 1;
            if *arity != function.arity {
                return Err(RelocatableCodecError::InvalidModule(format!(
                    "nif_start intercept arity {} disagrees with containing function {}/{}",
                    arity,
                    function.name.atom(),
                    function.arity,
                )));
            }
        }
    }
    if head_intercepts != intercept_count {
        return Err(RelocatableCodecError::InvalidModule(
            "nif_start intercept is not the first body instruction of its function".to_owned(),
        ));
    }
    Ok(())
}

/// An immutable atom namespace used only by the pre-admission validation pass.
///
/// Constructing it parses just enough of the header to discover the admission
/// plan, but never calls an `AtomLowerer`. The actual decoder then parses the
/// complete payload into these plan-local identities.
struct ValidationAtomLowerer {
    atoms: HashMap<String, AtomIndex>,
}

impl ValidationAtomLowerer {
    fn new(bytes: &[u8], limits: RelocatableDecodeLimits) -> Result<Self, RelocatableCodecError> {
        let mut cursor = PlanDecoder::new(bytes, limits);
        let plan = cursor.header_and_atom_plan()?;
        let atoms = plan
            .atoms()
            .iter()
            .enumerate()
            .map(|(index, atom)| {
                let index = u32::try_from(index)
                    .map_err(|_| RelocatableCodecError::HostSize("validation atom index"))?;
                Ok((
                    atom.as_str().to_owned(),
                    AtomIndex::pack(atom.clone(), index, 0),
                ))
            })
            .collect::<Result<_, RelocatableCodecError>>()?;
        Ok(Self { atoms })
    }
}

impl AtomLowerer for ValidationAtomLowerer {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.atoms
            .get(atom.as_str())
            .cloned()
            .expect("validation atom came from the parsed admission plan")
    }
}

struct ValidationBifResolver<'a, B>(&'a B);

impl<B: BifResolver> BifResolver for ValidationBifResolver<'_, B> {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.0
            .resolve_bif(module, function, arity)
            .map(|_| BifRef::new(0))
    }

    fn resolve_nif_intercept(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.0
            .resolve_nif_intercept(module, function, arity)
            .map(|_| BifRef::new(0))
    }
}

struct PlanDecoder<'a> {
    bytes: &'a [u8],
    pos: usize,
    limits: RelocatableDecodeLimits,
}

impl<'a> PlanDecoder<'a> {
    fn new(bytes: &'a [u8], limits: RelocatableDecodeLimits) -> Self {
        Self {
            bytes,
            pos: 0,
            limits,
        }
    }

    fn header_and_atom_plan(&mut self) -> Result<AtomAdmissionPlan, RelocatableCodecError> {
        if self.take(MAGIC.len())? != MAGIC {
            return Err(RelocatableCodecError::InvalidMagic);
        }
        let version = self.u32()?;
        if version != RELOCATABLE_IR_SCHEMA_VERSION {
            return Err(RelocatableCodecError::UnsupportedVersion(version));
        }
        let flags = self.u32()?;
        if flags != 0 {
            return Err(RelocatableCodecError::HeaderFlags(flags));
        }
        let count = self.bounded_count("atom count", self.limits.max_atoms)?;
        let mut atoms = Vec::with_capacity(count);
        for _ in 0..count {
            let len = self.bounded_count("atom name", self.limits.max_string_bytes)?;
            let name = self.take(len)?;
            let atom = Atom::from_utf8(name).map_err(|_| RelocatableCodecError::InvalidAtom)?;
            atoms.push(atom);
        }
        AtomAdmissionPlan::new(atoms)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], RelocatableCodecError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(RelocatableCodecError::Truncated)?;
        if end > self.bytes.len() {
            return Err(RelocatableCodecError::Truncated);
        }
        let out = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn u32(&mut self) -> Result<u32, RelocatableCodecError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("four bytes"),
        ))
    }

    fn u64(&mut self) -> Result<u64, RelocatableCodecError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("eight bytes"),
        ))
    }

    fn bounded_count(
        &mut self,
        what: &'static str,
        limit: usize,
    ) -> Result<usize, RelocatableCodecError> {
        let count = self.u64()?;
        if count > limit as u64 {
            return Err(RelocatableCodecError::Limit {
                what,
                actual: count,
                limit,
            });
        }
        usize::try_from(count).map_err(|_| RelocatableCodecError::HostSize(what))
    }
}

impl<'a, A: AtomLowerer, B: BifResolver> Decoder<'a, A, B> {
    fn header_and_atom_plan(&mut self) -> Result<AtomAdmissionPlan, RelocatableCodecError> {
        if self.take(MAGIC.len())? != MAGIC {
            return Err(RelocatableCodecError::InvalidMagic);
        }
        let version = self.u32()?;
        if version != RELOCATABLE_IR_SCHEMA_VERSION {
            return Err(RelocatableCodecError::UnsupportedVersion(version));
        }
        let flags = self.u32()?;
        if flags != 0 {
            return Err(RelocatableCodecError::HeaderFlags(flags));
        }
        self.atom_plan()
    }
}

struct Encoder<'a, B> {
    bytes: Vec<u8>,
    atom_ids: HashMap<Atom, u32>,
    bifs: &'a B,
}

impl<'a, B: BifSymbolizer> Encoder<'a, B> {
    fn new(plan: &AtomAdmissionPlan, bifs: &'a B) -> Result<Self, RelocatableCodecError> {
        let mut atom_ids = HashMap::with_capacity(plan.len());
        for (id, atom) in plan.atoms.iter().enumerate() {
            let id = u32::try_from(id).map_err(|_| RelocatableCodecError::HostSize("atom id"))?;
            if atom_ids.insert(atom.clone(), id).is_some() {
                return Err(RelocatableCodecError::DuplicateAtom(
                    atom.as_str().to_owned(),
                ));
            }
        }
        Ok(Self {
            bytes: Vec::new(),
            atom_ids,
            bifs,
        })
    }

    fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    fn u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn i32(&mut self, value: i32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn i64(&mut self, value: i64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn count(&mut self, value: usize) -> Result<(), RelocatableCodecError> {
        self.u64(u64::try_from(value).map_err(|_| RelocatableCodecError::HostSize("count"))?);
        Ok(())
    }

    fn raw_bytes(&mut self, value: &[u8]) -> Result<(), RelocatableCodecError> {
        self.count(value.len())?;
        self.bytes.extend_from_slice(value);
        Ok(())
    }

    fn string(&mut self, value: &str) -> Result<(), RelocatableCodecError> {
        self.raw_bytes(value.as_bytes())
    }

    fn atom_plan(&mut self, plan: &AtomAdmissionPlan) -> Result<(), RelocatableCodecError> {
        self.count(plan.len())?;
        for atom in &plan.atoms {
            self.string(atom.as_str())?;
        }
        Ok(())
    }

    fn atom(&mut self, atom: &AtomIndex) -> Result<(), RelocatableCodecError> {
        let id =
            self.atom_ids.get(atom.atom()).copied().ok_or_else(|| {
                RelocatableCodecError::AtomNotInPlan(atom.atom().as_str().to_owned())
            })?;
        self.u32(id);
        Ok(())
    }

    fn bif(&mut self, bif: BifRef) -> Result<(), RelocatableCodecError> {
        let mfa = self
            .bifs
            .symbolize_bif(bif)
            .ok_or(RelocatableCodecError::BifSymbolization(bif.index()))?;
        self.atom_name(&mfa.module)?;
        self.atom_name(&mfa.function)?;
        self.u32(mfa.arity);
        Ok(())
    }

    fn atom_name(&mut self, atom: &Atom) -> Result<(), RelocatableCodecError> {
        let id = self
            .atom_ids
            .get(atom)
            .copied()
            .ok_or_else(|| RelocatableCodecError::AtomNotInPlan(atom.as_str().to_owned()))?;
        self.u32(id);
        Ok(())
    }

    fn term(&mut self, term: &OffHeapTerm) -> Result<(), RelocatableCodecError> {
        let etf = dreamvm_etf::dream_to_etf(term)
            .map_err(|err| RelocatableCodecError::Etf(err.to_string()))?;
        let bytes = erly_etf::encode_with_prefix(&etf);
        self.raw_bytes(&bytes)
    }

    fn optional_term(&mut self, term: Option<&OffHeapTerm>) -> Result<(), RelocatableCodecError> {
        self.bool(term.is_some());
        if let Some(term) = term {
            self.term(term)?;
        }
        Ok(())
    }

    fn register(&mut self, register: Register) {
        match register {
            Register::X(index) => {
                self.u8(0);
                self.u16(index);
            }
            Register::Y(index) => {
                self.u8(1);
                self.u16(index);
            }
        }
    }

    fn freg(&mut self, register: FReg) {
        self.u32(register.0);
    }

    fn label(&mut self, label: Label) {
        self.u32(label.0);
    }

    fn bs_start_mode(&mut self, mode: BsStartMode) {
        match mode {
            BsStartMode::Branch(label) => {
                self.u8(0);
                self.label(label);
            }
            BsStartMode::NoFail => self.u8(1),
            BsStartMode::Resume => self.u8(2),
        }
    }

    fn flags(&mut self, flags: BsFieldFlags) {
        self.bool(flags.little);
        self.bool(flags.signed);
        self.bool(flags.native);
    }

    fn operand(&mut self, operand: &Operand) -> Result<(), RelocatableCodecError> {
        match operand {
            Operand::Literal(term) => {
                self.u8(0);
                self.term(term)?;
            }
            Operand::Register(register) => {
                self.u8(1);
                self.register(*register);
            }
        }
        Ok(())
    }

    fn ext_func(&mut self, ext: &ExtFunc) -> Result<(), RelocatableCodecError> {
        self.atom(&ext.module)?;
        self.atom(&ext.function)?;
        self.u32(ext.arity);
        Ok(())
    }

    fn module(&mut self, module: &DreamModule) -> Result<(), RelocatableCodecError> {
        validate_nif_start_layout(module)?;
        self.atom(&module.name)?;
        self.count(module.functions.len())?;
        for function in &module.functions {
            self.atom(&function.name)?;
            self.u32(function.arity);
            self.label(function.entry);
        }

        self.count(module.instructions.len())?;
        for instruction in &module.instructions {
            self.instruction(instruction)?;
        }

        self.count(module.metadata.exports.len())?;
        for (name, arity) in &module.metadata.exports {
            self.atom(name)?;
            self.u32(*arity);
        }
        self.count(module.imports.len())?;
        for (import_module, function, arity) in &module.imports {
            self.atom(import_module)?;
            self.atom(function)?;
            self.u32(*arity);
        }
        self.optional_term(module.metadata.attributes.as_ref())?;
        self.optional_term(module.metadata.compile.as_ref())?;
        self.bytes.extend_from_slice(&module.metadata.md5);
        self.count(module.metadata.local_funs.rows().len())?;
        for row in module.metadata.local_funs.rows() {
            self.atom(&row.declared_function)?;
            self.u32(row.total_arity);
            self.u32(row.callable_arity);
            self.u32(row.fun_label);
            self.u32(row.index);
            self.i32(row.old_index);
            self.u32(row.num_free);
            self.u32(row.old_uniq);
        }

        self.count(module.line_map.files.len())?;
        for file in &module.line_map.files {
            self.string(file)?;
        }
        self.count(module.line_map.entries.len())?;
        for (ip, file, line) in &module.line_map.entries {
            self.u64(
                u64::try_from(*ip)
                    .map_err(|_| RelocatableCodecError::HostSize("line-map offset"))?,
            );
            self.u32(*file);
            self.u32(*line);
        }

        let breakpoint_entries: Vec<(u32, u32)> = module.breakpoint_lines.entries().collect();
        self.count(breakpoint_entries.len())?;
        for (function, line) in breakpoint_entries {
            self.u32(function);
            self.u32(line);
        }

        let mut facts: Vec<_> = module.operand_type_facts.iter().collect();
        facts.sort_by_key(|(key, _)| (key.ip, operand_role_tag(key.role)));
        self.count(facts.len())?;
        for (key, fact) in facts {
            self.u32(key.ip);
            self.u8(operand_role_tag(key.role));
            self.u8(type_fact_kind_tag(fact.kind));
            self.fact_bound(fact.low);
            self.fact_bound(fact.high);
        }

        self.count(module.records.len())?;
        for record in &module.records {
            self.atom(&record.name)?;
            self.bool(record.is_exported);
            self.count(record.fields.len())?;
            for field in &record.fields {
                self.atom(&field.name)?;
                self.optional_term(field.default.as_ref())?;
            }
        }
        self.count(module.lowering_provenance.atomic_tail_calls().len())?;
        for site in module.lowering_provenance.atomic_tail_calls() {
            self.u64(u64::try_from(site.deallocate).map_err(|_| {
                RelocatableCodecError::HostSize("atomic tail-call deallocate offset")
            })?);
            self.u64(
                u64::try_from(site.tail_call).map_err(|_| {
                    RelocatableCodecError::HostSize("atomic tail-call target offset")
                })?,
            );
        }
        Ok(())
    }

    fn fact_bound(&mut self, bound: FactBound) {
        match bound {
            FactBound::Open => self.u8(0),
            FactBound::Finite(value) => {
                self.u8(1);
                self.i64(value);
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn instruction(&mut self, instruction: &Instruction) -> Result<(), RelocatableCodecError> {
        match instruction {
            Instruction::FuncInfo {
                module,
                function,
                arity,
            } => {
                self.u32(1);
                self.atom(module)?;
                self.atom(function)?;
                self.u32(*arity);
            }
            Instruction::Label { n } => {
                self.u32(2);
                self.u32(*n);
            }
            Instruction::Line { index } => {
                self.u32(3);
                self.u32(*index);
            }
            // Persist only the compiler marker. Native coverage and the live
            // dispatch handle belong to the destination VM, while the
            // containing FunctionIr supplies the authoritative arity.
            Instruction::NifStart | Instruction::NifStartBifIntercept { .. } => self.u32(4),
            Instruction::OnLoad => self.u32(6),
            Instruction::Move { src, dst } => {
                self.u32(7);
                self.operand(src)?;
                self.register(*dst);
            }
            Instruction::Allocate { stack_need, live } => {
                self.u32(8);
                self.u16(*stack_need);
                self.u16(*live);
            }
            Instruction::AllocateHeap {
                stack_need,
                heap_need,
                live,
            } => {
                self.u32(9);
                self.u16(*stack_need);
                self.u32(*heap_need);
                self.u16(*live);
            }
            Instruction::Deallocate { n } => {
                self.u32(10);
                self.u16(*n);
            }
            Instruction::Return => self.u32(11),
            Instruction::Call { arity, label } => {
                self.u32(12);
                self.u32(*arity);
                self.label(*label);
            }
            Instruction::CallOnly { arity, label } => {
                self.u32(13);
                self.u32(*arity);
                self.label(*label);
            }
            Instruction::CallExt { arity, dest } => {
                self.u32(14);
                self.u32(*arity);
                self.ext_func(dest)?;
            }
            Instruction::CallExtOnly { arity, dest } => {
                self.u32(15);
                self.u32(*arity);
                self.ext_func(dest)?;
            }
            Instruction::IsEqExact { fail, a, b } => {
                self.u32(16);
                self.label(*fail);
                self.operand(a)?;
                self.operand(b)?;
            }
            Instruction::IsGe { fail, a, b } => {
                self.u32(17);
                self.label(*fail);
                self.operand(a)?;
                self.operand(b)?;
            }
            Instruction::IsLt { fail, a, b } => {
                self.u32(18);
                self.label(*fail);
                self.operand(a)?;
                self.operand(b)?;
            }
            Instruction::IsInteger { fail, src } => {
                self.u32(19);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsAtom { fail, src } => {
                self.u32(20);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::GcBif2 {
                fail,
                live,
                bif,
                a,
                b,
                dst,
            } => {
                self.u32(21);
                self.label(*fail);
                self.u32(*live);
                self.bif(*bif)?;
                self.operand(a)?;
                self.operand(b)?;
                self.register(*dst);
            }
            Instruction::GcBif1 {
                fail,
                live,
                bif,
                a,
                dst,
            } => {
                self.u32(22);
                self.label(*fail);
                self.u32(*live);
                self.bif(*bif)?;
                self.operand(a)?;
                self.register(*dst);
            }
            Instruction::GcBif3 {
                fail,
                live,
                bif,
                a,
                b,
                c,
                dst,
            } => {
                self.u32(23);
                self.label(*fail);
                self.u32(*live);
                self.bif(*bif)?;
                self.operand(a)?;
                self.operand(b)?;
                self.operand(c)?;
                self.register(*dst);
            }
            Instruction::Bif2 {
                fail,
                bif,
                a,
                b,
                dst,
            } => {
                self.u32(24);
                self.label(*fail);
                self.bif(*bif)?;
                self.operand(a)?;
                self.operand(b)?;
                self.register(*dst);
            }
            Instruction::Bif1 { fail, bif, a, dst } => {
                self.u32(25);
                self.label(*fail);
                self.bif(*bif)?;
                self.operand(a)?;
                self.register(*dst);
            }
            Instruction::Bif3 {
                fail,
                bif,
                a,
                b,
                c,
                dst,
            } => {
                self.u32(26);
                self.label(*fail);
                self.bif(*bif)?;
                self.operand(a)?;
                self.operand(b)?;
                self.operand(c)?;
                self.register(*dst);
            }
            Instruction::Bif0 { dest, dst } => {
                self.u32(27);
                self.ext_func(dest)?;
                self.register(*dst);
            }
            Instruction::SelectVal { src, fail, cases } => {
                self.u32(28);
                self.operand(src)?;
                self.label(*fail);
                self.count(cases.len())?;
                for (term, label) in cases {
                    self.term(term)?;
                    self.label(*label);
                }
            }
            Instruction::PutList { head, tail, dst } => {
                self.u32(29);
                self.operand(head)?;
                self.operand(tail)?;
                self.register(*dst);
            }
            Instruction::PutTuple { dst, elements } => {
                self.u32(30);
                self.register(*dst);
                self.operands(elements)?;
            }
            Instruction::GetTupleElement { src, index, dst } => {
                self.u32(31);
                self.operand(src)?;
                self.u32(*index);
                self.register(*dst);
            }
            Instruction::IsTaggedTuple {
                fail,
                src,
                arity,
                tag,
            } => {
                self.u32(32);
                self.label(*fail);
                self.operand(src)?;
                self.u32(*arity);
                self.atom(tag)?;
            }
            Instruction::IsPid { fail, src } => {
                self.u32(33);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsList { fail, src } => {
                self.u32(34);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsNil { fail, src } => {
                self.u32(35);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsAnyNativeRecord { fail, src } => {
                self.u32(36);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsNativeRecord {
                fail,
                rec,
                module,
                name,
            } => {
                self.u32(37);
                self.label(*fail);
                self.operand(rec)?;
                self.operand(module)?;
                self.operand(name)?;
            }
            Instruction::GetRecordElements {
                fail,
                rec,
                elements,
            } => {
                self.u32(38);
                self.label(*fail);
                self.operand(rec)?;
                self.count(elements.len())?;
                for (field, dst) in elements {
                    self.operand(field)?;
                    self.register(*dst);
                }
            }
            Instruction::IsRecordAccessible { fail, rec, scope } => {
                self.u32(39);
                self.label(*fail);
                self.operand(rec)?;
                self.operand(scope)?;
            }
            Instruction::GetRecordField {
                fail,
                rec,
                id,
                field,
                dst,
            } => {
                self.u32(40);
                self.label(*fail);
                self.operand(rec)?;
                self.operand(id)?;
                self.operand(field)?;
                self.register(*dst);
            }
            Instruction::PutRecord {
                fail,
                id,
                src,
                dst,
                live,
                updates,
            } => {
                self.u32(41);
                self.label(*fail);
                self.operand(id)?;
                self.operand(src)?;
                self.register(*dst);
                self.u32(*live);
                self.operand_pairs(updates)?;
            }
            Instruction::Swap { a, b } => {
                self.u32(42);
                self.register(*a);
                self.register(*b);
            }
            Instruction::TestHeap { heap_need, live } => {
                self.u32(43);
                self.u32(*heap_need);
                self.u32(*live);
            }
            Instruction::InitYregs { regs } => {
                self.u32(44);
                self.count(regs.len())?;
                for reg in regs {
                    self.u16(*reg);
                }
            }
            Instruction::Send => self.u32(45),
            Instruction::LoopRec { fail, dst } => {
                self.u32(46);
                self.label(*fail);
                self.register(*dst);
            }
            Instruction::LoopRecEnd { start } => {
                self.u32(47);
                self.label(*start);
            }
            Instruction::RemoveMessage => self.u32(48),
            Instruction::Wait { start } => {
                self.u32(49);
                self.label(*start);
            }
            Instruction::Jump { label } => {
                self.u32(50);
                self.label(*label);
            }
            Instruction::CaseEnd { src } => {
                self.u32(51);
                self.operand(src)?;
            }
            Instruction::GetHd { src, dst } => {
                self.u32(52);
                self.operand(src)?;
                self.register(*dst);
            }
            Instruction::GetTl { src, dst } => {
                self.u32(53);
                self.operand(src)?;
                self.register(*dst);
            }
            Instruction::GetList { src, hd, tl } => {
                self.u32(54);
                self.operand(src)?;
                self.register(*hd);
                self.register(*tl);
            }
            Instruction::GetMapElements { fail, src, pairs } => {
                self.u32(55);
                self.label(*fail);
                self.operand(src)?;
                self.count(pairs.len())?;
                for (key, dst) in pairs {
                    self.operand(key)?;
                    self.register(*dst);
                }
            }
            Instruction::HasMapFields { fail, src, keys } => {
                self.u32(56);
                self.label(*fail);
                self.operand(src)?;
                self.operands(keys)?;
            }
            Instruction::PutMapAssoc {
                fail,
                src,
                dst,
                live,
                pairs,
            } => {
                self.u32(57);
                self.label(*fail);
                self.operand(src)?;
                self.register(*dst);
                self.u32(*live);
                self.operand_pairs(pairs)?;
            }
            Instruction::PutMapExact {
                fail,
                src,
                dst,
                live,
                pairs,
            } => {
                self.u32(58);
                self.label(*fail);
                self.operand(src)?;
                self.register(*dst);
                self.u32(*live);
                self.operand_pairs(pairs)?;
            }
            Instruction::IsMap { fail, src } => {
                self.u32(59);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsTuple { fail, src } => {
                self.u32(60);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::SelectTupleArity { src, fail, cases } => {
                self.u32(61);
                self.operand(src)?;
                self.label(*fail);
                self.count(cases.len())?;
                for (arity, label) in cases {
                    self.u32(*arity);
                    self.label(*label);
                }
            }
            Instruction::Trim { words, remaining } => {
                self.u32(62);
                self.u16(*words);
                self.u16(*remaining);
            }
            Instruction::UpdateRecord {
                size,
                src,
                dst,
                updates,
            } => {
                self.u32(63);
                self.u32(*size);
                self.operand(src)?;
                self.register(*dst);
                self.count(updates.len())?;
                for (offset, value) in updates {
                    self.u32(*offset);
                    self.operand(value)?;
                }
            }
            Instruction::WaitTimeout { start, timeout } => {
                self.u32(64);
                self.label(*start);
                self.operand(timeout)?;
            }
            Instruction::Timeout => self.u32(65),
            Instruction::IsNonemptyList { fail, src } => {
                self.u32(66);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::BadRecord { src } => {
                self.u32(67);
                self.operand(src)?;
            }
            Instruction::Catch { y, fail } => {
                self.u32(68);
                self.u16(*y);
                self.label(*fail);
            }
            Instruction::CatchEnd { y } => {
                self.u32(69);
                self.u16(*y);
            }
            Instruction::Try { y, fail } => {
                self.u32(70);
                self.u16(*y);
                self.label(*fail);
            }
            Instruction::TryCase { y } => {
                self.u32(71);
                self.u16(*y);
            }
            Instruction::TryEnd { y } => {
                self.u32(72);
                self.u16(*y);
            }
            Instruction::Raise { trace, reason } => {
                self.u32(73);
                self.operand(trace)?;
                self.operand(reason)?;
            }
            Instruction::MakeFun3(args) => {
                self.u32(74);
                self.atom(&args.module)?;
                self.atom(&args.function)?;
                self.u32(args.arity);
                self.u32(args.fun_label);
                self.u32(args.num_free);
                self.register(args.dst);
                self.operands(&args.env)?;
                self.u32(args.index);
                self.i32(args.old_index);
                self.u32(args.old_uniq);
            }
            Instruction::CallFun { arity } => {
                self.u32(75);
                self.u32(*arity);
            }
            Instruction::CallFun2 { arity, fun_reg } => {
                self.u32(76);
                self.u32(*arity);
                self.register(*fun_reg);
            }
            Instruction::CallFunLast { arity, dealloc } => {
                self.u32(77);
                self.u32(*arity);
                self.u16(*dealloc);
            }
            Instruction::CallFun2Last {
                arity,
                fun_reg,
                dealloc,
            } => {
                self.u32(78);
                self.u32(*arity);
                self.register(*fun_reg);
                self.u16(*dealloc);
            }
            Instruction::Apply { arity } => {
                self.u32(79);
                self.u32(*arity);
            }
            Instruction::ApplyLast { arity, dealloc } => {
                self.u32(80);
                self.u32(*arity);
                self.u16(*dealloc);
            }
            Instruction::TestArity { fail, src, arity } => {
                self.u32(81);
                self.label(*fail);
                self.operand(src)?;
                self.u32(*arity);
            }
            Instruction::RecvMarkerReserve { dst } => {
                self.u32(82);
                self.register(*dst);
            }
            Instruction::RecvMarkerBind { marker, reference } => {
                self.u32(83);
                self.register(*marker);
                self.register(*reference);
            }
            Instruction::RecvMarkerClear { reference } => {
                self.u32(84);
                self.register(*reference);
            }
            Instruction::RecvMarkerUse { reference } => {
                self.u32(85);
                self.register(*reference);
            }
            Instruction::BsStartMatch4 {
                mode,
                live,
                src,
                dst,
            } => {
                self.u32(86);
                self.bs_start_mode(*mode);
                self.u32(*live);
                self.operand(src)?;
                self.register(*dst);
            }
            Instruction::BsGetTail { src, dst, live } => {
                self.u32(87);
                self.operand(src)?;
                self.register(*dst);
                self.u32(*live);
            }
            Instruction::BsMatch {
                fail,
                ctx,
                commands,
            } => {
                self.u32(88);
                self.label(*fail);
                self.operand(ctx)?;
                self.count(commands.len())?;
                for command in commands {
                    self.bs_match_command(command)?;
                }
            }
            Instruction::BsSkipBits2 {
                fail,
                ms,
                size,
                unit,
            } => {
                self.u32(89);
                self.label(*fail);
                self.operand(ms)?;
                self.operand(size)?;
                self.u32(*unit);
            }
            Instruction::BsTestTail2 { fail, ms, bits } => {
                self.u32(90);
                self.label(*fail);
                self.operand(ms)?;
                self.u64(*bits);
            }
            Instruction::BsMatchString {
                fail,
                ms,
                bits,
                string,
            } => {
                self.u32(91);
                self.label(*fail);
                self.operand(ms)?;
                self.u32(*bits);
                self.raw_bytes(string)?;
            }
            Instruction::BsGetInteger2 {
                fail,
                ms,
                live,
                size,
                unit,
                flags,
                dst,
            } => {
                self.u32(92);
                self.label(*fail);
                self.operand(ms)?;
                self.u32(*live);
                self.operand(size)?;
                self.u32(*unit);
                self.flags(*flags);
                self.register(*dst);
            }
            Instruction::BsGetFloat2 {
                fail,
                ms,
                live,
                size,
                unit,
                flags,
                dst,
            } => {
                self.u32(93);
                self.label(*fail);
                self.operand(ms)?;
                self.u32(*live);
                self.operand(size)?;
                self.u32(*unit);
                self.flags(*flags);
                self.register(*dst);
            }
            Instruction::BsGetBinary2 {
                fail,
                ms,
                live,
                size,
                size_all,
                unit,
                flags,
                dst,
            } => {
                self.u32(94);
                self.label(*fail);
                self.operand(ms)?;
                self.u32(*live);
                self.operand(size)?;
                self.bool(*size_all);
                self.u32(*unit);
                self.flags(*flags);
                self.register(*dst);
            }
            Instruction::BsStartMatch3 {
                mode,
                src,
                live,
                dst,
            } => {
                self.u32(95);
                self.bs_start_mode(*mode);
                self.operand(src)?;
                self.u32(*live);
                self.register(*dst);
            }
            Instruction::BsGetPosition { ctx, dst, live } => {
                self.u32(96);
                self.operand(ctx)?;
                self.register(*dst);
                self.u32(*live);
            }
            Instruction::BsSetPosition { ctx, pos } => {
                self.u32(97);
                self.operand(ctx)?;
                self.operand(pos)?;
            }
            Instruction::BsCreateBin {
                fail,
                alloc,
                live,
                unit,
                dst,
                segments,
            } => {
                self.u32(98);
                self.label(*fail);
                self.u32(*alloc);
                self.u32(*live);
                self.u32(*unit);
                self.register(*dst);
                self.count(segments.len())?;
                for segment in segments {
                    self.bs_construct_segment(segment)?;
                }
            }
            Instruction::BsGetUtf8 { fail, ms, dst } => {
                self.u32(99);
                self.label(*fail);
                self.operand(ms)?;
                self.register(*dst);
            }
            Instruction::BsGetUtf16 {
                fail,
                ms,
                flags,
                dst,
            } => {
                self.u32(100);
                self.label(*fail);
                self.operand(ms)?;
                self.flags(*flags);
                self.register(*dst);
            }
            Instruction::BsGetUtf32 {
                fail,
                ms,
                flags,
                dst,
            } => {
                self.u32(101);
                self.label(*fail);
                self.operand(ms)?;
                self.flags(*flags);
                self.register(*dst);
            }
            Instruction::BsSkipUtf8 { fail, ms } => {
                self.u32(102);
                self.label(*fail);
                self.operand(ms)?;
            }
            Instruction::BsSkipUtf16 { fail, ms, flags } => {
                self.u32(103);
                self.label(*fail);
                self.operand(ms)?;
                self.flags(*flags);
            }
            Instruction::BsSkipUtf32 { fail, ms, flags } => {
                self.u32(104);
                self.label(*fail);
                self.operand(ms)?;
                self.flags(*flags);
            }
            Instruction::BsInitWritable => self.u32(105),
            Instruction::Fconv { src, dst } => {
                self.u32(106);
                self.operand(src)?;
                self.freg(*dst);
            }
            Instruction::FmoveToFReg { src, dst } => {
                self.u32(107);
                self.operand(src)?;
                self.freg(*dst);
            }
            Instruction::FmoveFromFReg { src, dst } => {
                self.u32(108);
                self.freg(*src);
                self.register(*dst);
            }
            Instruction::Fadd { fail, a, b, dst } => {
                self.u32(109);
                self.label(*fail);
                self.freg(*a);
                self.freg(*b);
                self.freg(*dst);
            }
            Instruction::Fsub { fail, a, b, dst } => {
                self.u32(110);
                self.label(*fail);
                self.freg(*a);
                self.freg(*b);
                self.freg(*dst);
            }
            Instruction::Fmul { fail, a, b, dst } => {
                self.u32(111);
                self.label(*fail);
                self.freg(*a);
                self.freg(*b);
                self.freg(*dst);
            }
            Instruction::Fdiv { fail, a, b, dst } => {
                self.u32(112);
                self.label(*fail);
                self.freg(*a);
                self.freg(*b);
                self.freg(*dst);
            }
            Instruction::Fnegate { fail, src, dst } => {
                self.u32(113);
                self.label(*fail);
                self.freg(*src);
                self.freg(*dst);
            }
            Instruction::IsNeExact { fail, a, b } => {
                self.u32(114);
                self.label(*fail);
                self.operand(a)?;
                self.operand(b)?;
            }
            Instruction::IsEq { fail, a, b } => {
                self.u32(115);
                self.label(*fail);
                self.operand(a)?;
                self.operand(b)?;
            }
            Instruction::IsNe { fail, a, b } => {
                self.u32(116);
                self.label(*fail);
                self.operand(a)?;
                self.operand(b)?;
            }
            Instruction::IsFloat { fail, src } => {
                self.u32(117);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsNumber { fail, src } => {
                self.u32(118);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsReference { fail, src } => {
                self.u32(119);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsPort { fail, src } => {
                self.u32(120);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsBinary { fail, src } => {
                self.u32(121);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsFunction { fail, src } => {
                self.u32(122);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::IsFunction2 { fail, src, arity } => {
                self.u32(123);
                self.label(*fail);
                self.operand(src)?;
                self.operand(arity)?;
            }
            Instruction::IsBoolean { fail, src } => {
                self.u32(124);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::Badmatch { src } => {
                self.u32(125);
                self.operand(src)?;
            }
            Instruction::RawRaise => self.u32(126),
            Instruction::BuildStacktrace => self.u32(127),
            Instruction::IsBitstring { fail, src } => {
                self.u32(128);
                self.label(*fail);
                self.operand(src)?;
            }
            Instruction::TryCaseEnd { src } => {
                self.u32(129);
                self.operand(src)?;
            }
            Instruction::IfEnd => self.u32(130),
        }
        Ok(())
    }

    fn operands(&mut self, operands: &[Operand]) -> Result<(), RelocatableCodecError> {
        self.count(operands.len())?;
        for operand in operands {
            self.operand(operand)?;
        }
        Ok(())
    }

    fn operand_pairs(&mut self, pairs: &[(Operand, Operand)]) -> Result<(), RelocatableCodecError> {
        self.count(pairs.len())?;
        for (left, right) in pairs {
            self.operand(left)?;
            self.operand(right)?;
        }
        Ok(())
    }

    fn bs_match_command(&mut self, command: &BsMatchCommand) -> Result<(), RelocatableCodecError> {
        match command {
            BsMatchCommand::NeverMatches => self.u32(11),
            BsMatchCommand::EnsureAtLeast { size, unit } => {
                self.u32(1);
                self.u64(*size);
                self.u32(*unit);
            }
            BsMatchCommand::EnsureExactly { stride } => {
                self.u32(2);
                self.u64(*stride);
            }
            BsMatchCommand::Integer {
                live,
                flags,
                size,
                unit,
                dst,
            } => {
                self.u32(3);
                self.u32(*live);
                self.flags(*flags);
                self.u64(*size);
                self.u32(*unit);
                self.register(*dst);
            }
            BsMatchCommand::Binary {
                live,
                flags,
                size,
                unit,
                dst,
            } => {
                self.u32(4);
                self.u32(*live);
                self.flags(*flags);
                self.bool(size.is_some());
                if let Some(size) = size {
                    self.u64(*size);
                }
                self.u32(*unit);
                self.register(*dst);
            }
            BsMatchCommand::Eq { bits, value } => {
                self.u32(5);
                self.u64(*bits);
                self.i64(*value);
            }
            BsMatchCommand::Skip { stride } => {
                self.u32(6);
                self.u64(*stride);
            }
            BsMatchCommand::GetTail { live, unit, dst } => {
                self.u32(7);
                self.u32(*live);
                self.u32(*unit);
                self.register(*dst);
            }
            BsMatchCommand::Utf8 { live, flags, dst } => {
                self.u32(8);
                self.u32(*live);
                self.flags(*flags);
                self.register(*dst);
            }
            BsMatchCommand::Utf16 { live, flags, dst } => {
                self.u32(9);
                self.u32(*live);
                self.flags(*flags);
                self.register(*dst);
            }
            BsMatchCommand::Utf32 { live, flags, dst } => {
                self.u32(10);
                self.u32(*live);
                self.flags(*flags);
                self.register(*dst);
            }
        }
        Ok(())
    }

    fn bs_construct_segment(
        &mut self,
        segment: &BsConstructSegment,
    ) -> Result<(), RelocatableCodecError> {
        match segment {
            BsConstructSegment::Integer {
                seg,
                flags,
                size,
                unit,
                value,
            } => {
                self.u32(1);
                self.u32(*seg);
                self.flags(*flags);
                self.operand(size)?;
                self.u32(*unit);
                self.operand(value)?;
            }
            BsConstructSegment::Binary {
                seg,
                size,
                unit,
                value,
            } => {
                self.u32(2);
                self.u32(*seg);
                self.bool(size.is_some());
                if let Some(size) = size {
                    self.operand(size)?;
                }
                self.u32(*unit);
                self.operand(value)?;
            }
            BsConstructSegment::Utf8 { seg, value } => {
                self.u32(3);
                self.u32(*seg);
                self.operand(value)?;
            }
            BsConstructSegment::Utf16 { seg, flags, value } => {
                self.u32(4);
                self.u32(*seg);
                self.flags(*flags);
                self.operand(value)?;
            }
            BsConstructSegment::Utf32 { seg, flags, value } => {
                self.u32(5);
                self.u32(*seg);
                self.flags(*flags);
                self.operand(value)?;
            }
            BsConstructSegment::Float {
                seg,
                flags,
                size,
                unit,
                value,
            } => {
                self.u32(6);
                self.u32(*seg);
                self.flags(*flags);
                self.operand(size)?;
                self.u32(*unit);
                self.operand(value)?;
            }
            BsConstructSegment::String { seg, bytes } => {
                self.u32(7);
                self.u32(*seg);
                self.raw_bytes(bytes)?;
            }
            BsConstructSegment::Append {
                seg,
                value,
                unit,
                private,
            } => {
                self.u32(8);
                self.u32(*seg);
                self.operand(value)?;
                self.u32(*unit);
                self.bool(*private);
            }
        }
        Ok(())
    }
}

struct Decoder<'a, A, B> {
    bytes: &'a [u8],
    pos: usize,
    atom_lowerer: &'a A,
    bifs: &'a B,
    limits: RelocatableDecodeLimits,
    atoms: Vec<AtomIndex>,
    atoms_by_name: HashMap<Atom, AtomIndex>,
    local_fun_rows: Vec<LocalFunDeclaration>,
    local_fun_canonical: Vec<CanonicalLocalFunProjection>,
    local_fun_capture_shapes: Vec<(u32, u32, u32)>,
    local_fun_owner_starts: Vec<usize>,
    local_fun_storage_prepared: bool,
}

type LocalFunDecodeStorage = (
    Vec<LocalFunDeclaration>,
    Vec<CanonicalLocalFunProjection>,
    Vec<(u32, u32, u32)>,
    Vec<usize>,
);

fn reserve_local_fun_storage(
    count: usize,
    function_count: usize,
) -> Result<LocalFunDecodeStorage, RelocatableCodecError> {
    let mut rows = Vec::new();
    let mut canonical = Vec::new();
    let mut capture_shapes = Vec::new();
    let mut owner_starts = Vec::new();
    rows.try_reserve_exact(count)
        .map_err(|_| RelocatableCodecError::Storage("local-fun declarations"))?;
    canonical
        .try_reserve_exact(count)
        .map_err(|_| RelocatableCodecError::Storage("local-fun canonical projection"))?;
    capture_shapes
        .try_reserve_exact(count)
        .map_err(|_| RelocatableCodecError::Storage("local-fun capture shapes"))?;
    owner_starts
        .try_reserve_exact(function_count)
        .map_err(|_| RelocatableCodecError::Storage("local-fun function-owner ranges"))?;
    Ok((rows, canonical, capture_shapes, owner_starts))
}

impl<'a, A: AtomLowerer, B: BifResolver> Decoder<'a, A, B> {
    fn new(
        bytes: &'a [u8],
        atom_lowerer: &'a A,
        bifs: &'a B,
        limits: RelocatableDecodeLimits,
    ) -> Self {
        Self {
            bytes,
            pos: 0,
            atom_lowerer,
            bifs,
            limits,
            atoms: Vec::new(),
            atoms_by_name: HashMap::new(),
            local_fun_rows: Vec::new(),
            local_fun_canonical: Vec::new(),
            local_fun_capture_shapes: Vec::new(),
            local_fun_owner_starts: Vec::new(),
            local_fun_storage_prepared: false,
        }
    }

    fn new_at_with_local_fun_storage(
        bytes: &'a [u8],
        pos: usize,
        atom_lowerer: &'a A,
        bifs: &'a B,
        limits: RelocatableDecodeLimits,
        local_fun_storage: LocalFunDecodeStorage,
    ) -> Self {
        let (local_fun_rows, local_fun_canonical, local_fun_capture_shapes, local_fun_owner_starts) =
            local_fun_storage;
        Self {
            bytes,
            pos,
            atom_lowerer,
            bifs,
            limits,
            atoms: Vec::new(),
            atoms_by_name: HashMap::new(),
            local_fun_rows,
            local_fun_canonical,
            local_fun_capture_shapes,
            local_fun_owner_starts,
            local_fun_storage_prepared: true,
        }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.pos
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], RelocatableCodecError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(RelocatableCodecError::Truncated)?;
        if end > self.bytes.len() {
            return Err(RelocatableCodecError::Truncated);
        }
        let out = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn u8(&mut self) -> Result<u8, RelocatableCodecError> {
        Ok(self.take(1)?[0])
    }

    fn bool(&mut self) -> Result<bool, RelocatableCodecError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(RelocatableCodecError::InvalidBool(other)),
        }
    }

    fn u16(&mut self) -> Result<u16, RelocatableCodecError> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("two bytes"),
        ))
    }

    fn u32(&mut self) -> Result<u32, RelocatableCodecError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("four bytes"),
        ))
    }

    fn i32(&mut self) -> Result<i32, RelocatableCodecError> {
        Ok(i32::from_le_bytes(
            self.take(4)?.try_into().expect("four bytes"),
        ))
    }

    fn u64(&mut self) -> Result<u64, RelocatableCodecError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("eight bytes"),
        ))
    }

    fn i64(&mut self) -> Result<i64, RelocatableCodecError> {
        Ok(i64::from_le_bytes(
            self.take(8)?.try_into().expect("eight bytes"),
        ))
    }

    fn bounded_count(
        &mut self,
        what: &'static str,
        limit: usize,
    ) -> Result<usize, RelocatableCodecError> {
        let count = self.u64()?;
        if count > limit as u64 {
            return Err(RelocatableCodecError::Limit {
                what,
                actual: count,
                limit,
            });
        }
        usize::try_from(count).map_err(|_| RelocatableCodecError::HostSize(what))
    }

    fn raw_bytes(
        &mut self,
        what: &'static str,
        limit: usize,
    ) -> Result<&'a [u8], RelocatableCodecError> {
        let len = self.bounded_count(what, limit)?;
        self.take(len)
    }

    fn string(&mut self, what: &'static str) -> Result<String, RelocatableCodecError> {
        let bytes = self.raw_bytes(what, self.limits.max_string_bytes)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| RelocatableCodecError::InvalidUtf8(what))
    }

    fn atom_plan(&mut self) -> Result<AtomAdmissionPlan, RelocatableCodecError> {
        let count = self.bounded_count("atom count", self.limits.max_atoms)?;
        let mut atoms = Vec::with_capacity(count);
        for _ in 0..count {
            let name = self.string("atom name")?;
            let atom =
                Atom::from_utf8(name.as_bytes()).map_err(|_| RelocatableCodecError::InvalidAtom)?;
            atoms.push(atom);
        }
        AtomAdmissionPlan::new(atoms)
    }

    fn bind_plan(&mut self, plan: &AtomAdmissionPlan) -> Result<(), RelocatableCodecError> {
        self.atoms.reserve(plan.len());
        self.atoms_by_name.reserve(plan.len());
        for atom in plan.atoms() {
            let bound = self.atom_lowerer.try_lower_atom(atom).map_err(|err| {
                RelocatableCodecError::AtomBinding {
                    atom: atom.as_str().to_owned(),
                    reason: err.to_string(),
                }
            })?;
            self.atoms_by_name.insert(atom.clone(), bound.clone());
            self.atoms.push(bound);
        }
        Ok(())
    }

    fn atom(&mut self) -> Result<AtomIndex, RelocatableCodecError> {
        let id = self.u32()?;
        self.atoms
            .get(id as usize)
            .cloned()
            .ok_or(RelocatableCodecError::AtomIndex(id))
    }

    fn bif(&mut self) -> Result<BifRef, RelocatableCodecError> {
        let module = self.atom()?;
        let function = self.atom()?;
        let arity = self.u32()?;
        self.bifs
            .resolve_bif(module.atom(), function.atom(), arity)
            .ok_or_else(|| {
                RelocatableCodecError::BifBinding(Mfa::new(
                    module.atom().clone(),
                    function.atom().clone(),
                    arity,
                ))
            })
    }

    fn term(&mut self) -> Result<OffHeapTerm, RelocatableCodecError> {
        let bytes = self.raw_bytes("ETF term bytes", self.limits.max_term_bytes)?;
        let Some((&131, body)) = bytes.split_first() else {
            return Err(RelocatableCodecError::Etf(
                "missing ETF version byte".to_owned(),
            ));
        };
        let (etf, tail) = erly_etf::decode_term(body)
            .map_err(|err| RelocatableCodecError::Etf(err.to_string()))?;
        if !tail.is_empty() {
            return Err(RelocatableCodecError::Etf(
                "trailing bytes inside ETF term".to_owned(),
            ));
        }
        let missing = std::cell::RefCell::new(None::<String>);
        let term = dreamvm_etf::etf_to_dream_with_atom(&etf, &|atom| {
            self.atoms_by_name.get(atom).cloned().ok_or_else(|| {
                *missing.borrow_mut() = Some(atom.as_str().to_owned());
                dreamvm_etf::EtfError::UnsupportedTermShape {
                    reason: "ETF atom is absent from relocatable admission plan",
                }
            })
        })
        .map_err(|err| match missing.into_inner() {
            Some(atom) => RelocatableCodecError::AtomNotInPlan(atom),
            None => RelocatableCodecError::Etf(err.to_string()),
        })?;
        Ok(OffHeapTerm::detach(&term))
    }

    fn optional_term(&mut self) -> Result<Option<OffHeapTerm>, RelocatableCodecError> {
        self.bool()?.then(|| self.term()).transpose()
    }

    fn register(&mut self) -> Result<Register, RelocatableCodecError> {
        let tag = self.u8()?;
        let index = self.u16()?;
        match tag {
            0 => Ok(Register::X(index)),
            1 => Ok(Register::Y(index)),
            tag => Err(RelocatableCodecError::UnknownTag {
                kind: "register",
                tag: u32::from(tag),
            }),
        }
    }

    fn freg(&mut self) -> Result<FReg, RelocatableCodecError> {
        Ok(FReg(self.u32()?))
    }

    fn label(&mut self) -> Result<Label, RelocatableCodecError> {
        Ok(Label(self.u32()?))
    }

    fn bs_start_mode(&mut self) -> Result<BsStartMode, RelocatableCodecError> {
        match self.u8()? {
            0 => Ok(BsStartMode::Branch(self.label()?)),
            1 => Ok(BsStartMode::NoFail),
            2 => Ok(BsStartMode::Resume),
            tag => Err(RelocatableCodecError::UnknownTag {
                kind: "binary start mode",
                tag: u32::from(tag),
            }),
        }
    }

    fn flags(&mut self) -> Result<BsFieldFlags, RelocatableCodecError> {
        Ok(BsFieldFlags {
            little: self.bool()?,
            signed: self.bool()?,
            native: self.bool()?,
        })
    }

    fn operand(&mut self) -> Result<Operand, RelocatableCodecError> {
        match self.u8()? {
            0 => Ok(Operand::Literal(self.term()?)),
            1 => Ok(Operand::Register(self.register()?)),
            tag => Err(RelocatableCodecError::UnknownTag {
                kind: "operand",
                tag: u32::from(tag),
            }),
        }
    }

    fn ext_func(&mut self) -> Result<ExtFunc, RelocatableCodecError> {
        let module = self.atom()?;
        let function = self.atom()?;
        let arity = self.u32()?;
        let mut ext = ExtFunc::new(module.clone(), function.clone(), arity);
        if let Some(bif) = self
            .bifs
            .resolve_static_bif(module.atom(), function.atom(), arity)
        {
            ext.set_bif_ref(bif);
        } else if let Some(index) =
            self.bifs
                .resolve_process_bif_index(module.atom(), function.atom(), arity)
        {
            ext.set_process_bif(index);
        }
        Ok(ext)
    }

    fn module(
        &mut self,
        source_identity: BeamSourceIdentity,
        keep_type_facts: bool,
    ) -> Result<DreamModule, RelocatableCodecError> {
        let name = self.atom()?;
        let function_count =
            self.bounded_count("function count", self.limits.max_collection_entries)?;
        let mut functions = Vec::with_capacity(function_count);
        for _ in 0..function_count {
            functions.push(FunctionIr {
                name: self.atom()?,
                arity: self.u32()?,
                entry: self.label()?,
            });
        }

        let instruction_count =
            self.bounded_count("instruction count", self.limits.max_instructions)?;
        let mut instructions = Vec::with_capacity(instruction_count);
        for _ in 0..instruction_count {
            instructions.push(self.instruction()?);
        }

        let export_count =
            self.bounded_count("export count", self.limits.max_collection_entries)?;
        let mut exports = Vec::with_capacity(export_count);
        for _ in 0..export_count {
            exports.push((self.atom()?, self.u32()?));
        }
        let import_count =
            self.bounded_count("import count", self.limits.max_collection_entries)?;
        let mut imports = Vec::with_capacity(import_count);
        for _ in 0..import_count {
            imports.push((self.atom()?, self.atom()?, self.u32()?));
        }
        let attributes = self.optional_term()?;
        let compile = self.optional_term()?;
        let mut md5 = [0; 16];
        md5.copy_from_slice(self.take(16)?);
        let local_fun_count = self.bounded_count(
            "local-fun declaration count",
            self.limits.max_collection_entries,
        )?;
        if self.local_fun_storage_prepared {
            assert!(
                self.local_fun_rows.capacity() >= local_fun_count
                    && self.local_fun_canonical.capacity() >= local_fun_count
                    && self.local_fun_capture_shapes.capacity() >= local_fun_count
                    && (local_fun_count == 0
                        || self.local_fun_owner_starts.capacity() >= functions.len()),
                "prepared local-fun storage must match the symbolically validated payload"
            );
        } else if self.local_fun_rows.capacity() < local_fun_count
            || self.local_fun_canonical.capacity() < local_fun_count
            || self.local_fun_capture_shapes.capacity() < local_fun_count
            || (local_fun_count != 0 && self.local_fun_owner_starts.capacity() < functions.len())
        {
            let (rows, canonical, capture_shapes, owner_starts) =
                reserve_local_fun_storage(local_fun_count, functions.len())?;
            self.local_fun_rows = rows;
            self.local_fun_canonical = canonical;
            self.local_fun_capture_shapes = capture_shapes;
            self.local_fun_owner_starts = owner_starts;
        }
        let mut local_fun_rows = std::mem::take(&mut self.local_fun_rows);
        for ordinal in 0..local_fun_count {
            let declared_function = self.atom()?;
            let total_arity = self.u32()?;
            let callable_arity = self.u32()?;
            let fun_label = self.u32()?;
            let index = self.u32()?;
            let old_index = self.i32()?;
            let num_free = self.u32()?;
            let old_uniq = self.u32()?;
            if old_index
                != i32::try_from(ordinal)
                    .map_err(|_| RelocatableCodecError::HostSize("local-fun declaration ordinal"))?
            {
                return Err(RelocatableCodecError::InvalidModule(
                    "local-fun old_index does not equal source order".to_owned(),
                ));
            }
            if total_arity.checked_sub(num_free) != Some(callable_arity)
                || u8::try_from(callable_arity).is_err()
            {
                return Err(RelocatableCodecError::InvalidModule(
                    "local-fun callable arity is not canonical".to_owned(),
                ));
            }
            local_fun_rows.push(LocalFunDeclaration {
                declared_function: declared_function.clone(),
                function: declared_function.clone(),
                total_arity,
                callable_arity,
                fun_label,
                index,
                old_index,
                num_free,
                old_uniq,
            });
        }
        self.local_fun_capture_shapes.clear();
        self.local_fun_capture_shapes
            .extend(local_fun_rows.iter().map(|row| (row.fun_label, 0, 0)));
        self.local_fun_capture_shapes.sort_unstable();
        if self
            .local_fun_capture_shapes
            .windows(2)
            .any(|rows| rows[0].0 == rows[1].0)
        {
            return Err(RelocatableCodecError::InvalidModule(
                "multiple local-fun declarations name one target label".to_owned(),
            ));
        }
        self.local_fun_capture_shapes.clear();

        let file_count =
            self.bounded_count("line file count", self.limits.max_collection_entries)?;
        let mut files = Vec::with_capacity(file_count);
        let mut seen_files = HashSet::with_capacity(file_count);
        for _ in 0..file_count {
            let file = self.string("line file")?;
            if !seen_files.insert(file.clone()) {
                return Err(RelocatableCodecError::InvalidModule(
                    "duplicate line-map file".to_owned(),
                ));
            }
            files.push(file);
        }
        let line_count =
            self.bounded_count("line entry count", self.limits.max_collection_entries)?;
        let mut line_entries = Vec::with_capacity(line_count);
        let mut prior_ip = None;
        for _ in 0..line_count {
            let ip = self.u64()?;
            let ip_index = usize::try_from(ip)
                .map_err(|_| RelocatableCodecError::HostSize("line-map offset"))?;
            if ip_index >= instruction_count {
                return Err(RelocatableCodecError::InstructionOffset {
                    what: "line-map",
                    ip,
                    instructions: instruction_count,
                });
            }
            if prior_ip.is_some_and(|prior| ip < prior) {
                return Err(RelocatableCodecError::InvalidModule(
                    "line-map offsets are not canonical".to_owned(),
                ));
            }
            prior_ip = Some(ip);
            let file = self.u32()?;
            if file as usize >= files.len() {
                return Err(RelocatableCodecError::LineFileIndex(file));
            }
            line_entries.push((ip_index, file, self.u32()?));
        }
        let line_map = LineMap {
            files,
            entries: line_entries,
        };

        let breakpoint_count = self.bounded_count(
            "breakpoint line entry count",
            self.limits.max_collection_entries,
        )?;
        let mut breakpoint_lines = BreakpointLineTable::default();
        for _ in 0..breakpoint_count {
            let function = self.u32()?;
            if function as usize >= functions.len() {
                return Err(RelocatableCodecError::InvalidModule(format!(
                    "breakpoint-line function index {function} out of range \
                     ({} functions)",
                    functions.len()
                )));
            }
            breakpoint_lines.push(function, self.u32()?);
        }

        let fact_count =
            self.bounded_count("type fact count", self.limits.max_collection_entries)?;
        let mut operand_type_facts = OperandTypeFacts::default();
        let mut seen_facts = HashSet::with_capacity(fact_count);
        let mut prior_fact = None;
        for _ in 0..fact_count {
            let ip = self.u32()?;
            if ip as usize >= instruction_count {
                return Err(RelocatableCodecError::InstructionOffset {
                    what: "type-fact",
                    ip: u64::from(ip),
                    instructions: instruction_count,
                });
            }
            let role = decode_operand_role(self.u8()?)?;
            let order = (ip, operand_role_tag(role));
            if prior_fact.is_some_and(|prior| order <= prior) {
                return Err(RelocatableCodecError::InvalidModule(
                    "type facts are duplicated or not canonical".to_owned(),
                ));
            }
            prior_fact = Some(order);
            if !seen_facts.insert(order) {
                return Err(RelocatableCodecError::InvalidModule(
                    "duplicate type fact".to_owned(),
                ));
            }
            let fact = OperandTypeFact {
                kind: decode_type_fact_kind(self.u8()?)?,
                low: self.fact_bound()?,
                high: self.fact_bound()?,
            };
            if keep_type_facts {
                operand_type_facts.record(ip as usize, role, fact);
            }
        }

        let record_count =
            self.bounded_count("record count", self.limits.max_collection_entries)?;
        let mut records = Vec::with_capacity(record_count);
        for _ in 0..record_count {
            let record_name = self.atom()?;
            let is_exported = self.bool()?;
            let field_count =
                self.bounded_count("record field count", self.limits.max_collection_entries)?;
            let mut fields = Vec::with_capacity(field_count);
            let mut seen = HashSet::with_capacity(field_count);
            for _ in 0..field_count {
                let field_name = self.atom()?;
                if !seen.insert(field_name.atom().as_str().to_owned()) {
                    return Err(RelocatableCodecError::InvalidModule(
                        "duplicate native-record field".to_owned(),
                    ));
                }
                fields.push(RecordFieldDef {
                    name: field_name,
                    default: self.optional_term()?,
                });
            }
            records.push(RecordDef {
                name: record_name,
                is_exported,
                fields,
            });
        }

        let provenance_count = self.bounded_count(
            "atomic tail-call provenance count",
            self.limits.max_collection_entries,
        )?;
        let mut lowering_provenance = LoweringProvenance::default();
        let mut prior_deallocate = None;
        for _ in 0..provenance_count {
            let deallocate_raw = self.u64()?;
            let tail_call_raw = self.u64()?;
            let deallocate = usize::try_from(deallocate_raw).map_err(|_| {
                RelocatableCodecError::HostSize("atomic tail-call deallocate offset")
            })?;
            let tail_call = usize::try_from(tail_call_raw)
                .map_err(|_| RelocatableCodecError::HostSize("atomic tail-call target offset"))?;
            if prior_deallocate.is_some_and(|prior| prior >= deallocate) {
                return Err(RelocatableCodecError::InvalidModule(
                    "atomic tail-call provenance is not canonical".to_owned(),
                ));
            }
            if tail_call != deallocate.saturating_add(1)
                || !matches!(
                    instructions.get(deallocate),
                    Some(Instruction::Deallocate { .. })
                )
                || !matches!(
                    instructions.get(tail_call),
                    Some(Instruction::CallOnly { .. } | Instruction::CallExtOnly { .. })
                )
            {
                return Err(RelocatableCodecError::InvalidModule(
                    "atomic tail-call provenance does not name an adjacent lowered tail call"
                        .to_owned(),
                ));
            }
            prior_deallocate = Some(deallocate);
            lowering_provenance.record_atomic_tail_call(deallocate, tail_call);
        }

        let mut label_offsets = LabelOffsets::new();
        let mut seen_labels = HashSet::new();
        for (ip, instruction) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instruction {
                if !seen_labels.insert(*n) {
                    return Err(RelocatableCodecError::InvalidModule(format!(
                        "duplicate label {n}"
                    )));
                }
                label_offsets.insert(Label(*n), ip);
            }
        }
        if !local_fun_rows.is_empty() {
            function_owner_starts(
                &name,
                &functions,
                &instructions,
                &label_offsets,
                &mut self.local_fun_owner_starts,
            )?;
            for row in &mut local_fun_rows {
                if !seen_labels.contains(&row.fun_label) {
                    return Err(RelocatableCodecError::InvalidModule(format!(
                        "local-fun target label {} is absent",
                        row.fun_label
                    )));
                }
                let owner = function_owner_for_label(
                    &self.local_fun_owner_starts,
                    instructions.len(),
                    &label_offsets,
                    row.fun_label,
                )
                .ok_or_else(|| {
                    RelocatableCodecError::InvalidModule(
                        "local-fun target label has no function owner".to_owned(),
                    )
                })?;
                row.function = functions[owner].name.clone();
            }
        }
        let canonical_storage = std::mem::take(&mut self.local_fun_canonical);
        let local_funs = LocalFunDeclarations::from_validated_rows_with_storage(
            local_fun_rows,
            canonical_storage,
        );
        let mut local_fun_capture_shapes = std::mem::take(&mut self.local_fun_capture_shapes);
        local_fun_capture_shapes.extend(
            local_funs
                .rows()
                .iter()
                .map(|row| (row.index, row.callable_arity, row.num_free)),
        );
        local_fun_capture_shapes.sort_unstable();
        local_fun_capture_shapes.dedup();
        for instruction in &instructions {
            let Instruction::MakeFun3(args) = instruction else {
                continue;
            };
            let (first, last) = local_funs
                .canonical_projection(args.index, args.arity)
                .ok_or_else(|| {
                    RelocatableCodecError::InvalidModule(
                        "make_fun3 key is absent from local-fun declarations".to_owned(),
                    )
                })?;
            if args.module != name
                || args.function != last.function
                || args.fun_label != last.fun_label
                || args.old_index != first.old_index
                || args.old_uniq != first.old_uniq
                || args.env.len() != args.num_free as usize
                || local_fun_capture_shapes
                    .binary_search(&(args.index, args.arity, args.num_free))
                    .is_err()
            {
                return Err(RelocatableCodecError::InvalidModule(
                    "make_fun3 does not match its canonical local-fun declaration".to_owned(),
                ));
            }
        }
        self.local_fun_capture_shapes = local_fun_capture_shapes;
        let function_entries = function_entry_offsets(&functions, &label_offsets)?;
        for (index, function) in functions.iter().enumerate() {
            let start = function_entries[index];
            let end = function_entries
                .get(index + 1)
                .copied()
                .unwrap_or(instructions.len());
            let Some(body) = first_body_instruction_index(&instructions, start, end) else {
                continue;
            };
            if matches!(instructions[body], Instruction::NifStart) {
                instructions[body] = match self.bifs.resolve_nif_intercept(
                    name.atom(),
                    function.name.atom(),
                    function.arity,
                ) {
                    Some(bif) => Instruction::NifStartBifIntercept {
                        bif,
                        arity: function.arity,
                    },
                    None => Instruction::NifStart,
                };
            }
        }
        crate::lower::check_label_refs(&instructions, &label_offsets)
            .map_err(|err| RelocatableCodecError::InvalidModule(err.to_string()))?;
        let (select_val_index_slots, select_val_indices) =
            crate::build_select_val_indices(&instructions);

        Ok(DreamModule {
            name,
            imports,
            functions,
            instructions,
            label_offsets,
            metadata: ModuleMetadata {
                source_identity,
                synthetic_generation: crate::SyntheticModuleGeneration::for_source_identity(
                    source_identity,
                ),
                exports,
                attributes,
                compile,
                md5,
                local_funs,
            },
            line_map,
            breakpoint_lines,
            operand_type_facts,
            lowering_provenance,
            function_index: std::sync::OnceLock::new(),
            select_val_index_slots,
            select_val_indices,
            exported_function_index: std::sync::OnceLock::new(),
            entry_ip_index: std::sync::OnceLock::new(),
            export_call_cache: std::sync::OnceLock::new(),
            jit_skip: std::sync::OnceLock::new(),
            records,
        })
    }

    fn fact_bound(&mut self) -> Result<FactBound, RelocatableCodecError> {
        match self.u8()? {
            0 => Ok(FactBound::Open),
            1 => Ok(FactBound::Finite(self.i64()?)),
            tag => Err(RelocatableCodecError::UnknownTag {
                kind: "type fact bound",
                tag: u32::from(tag),
            }),
        }
    }

    fn operands(&mut self) -> Result<Vec<Operand>, RelocatableCodecError> {
        let count = self.bounded_count("operand count", self.limits.max_collection_entries)?;
        (0..count).map(|_| self.operand()).collect()
    }

    fn operand_pairs(&mut self) -> Result<Vec<(Operand, Operand)>, RelocatableCodecError> {
        let count = self.bounded_count("operand-pair count", self.limits.max_collection_entries)?;
        (0..count)
            .map(|_| Ok((self.operand()?, self.operand()?)))
            .collect()
    }

    #[allow(clippy::too_many_lines)]
    fn instruction(&mut self) -> Result<Instruction, RelocatableCodecError> {
        let instruction = match self.u32()? {
            1 => Instruction::FuncInfo {
                module: self.atom()?,
                function: self.atom()?,
                arity: self.u32()?,
            },
            2 => Instruction::Label { n: self.u32()? },
            3 => Instruction::Line { index: self.u32()? },
            // The containing function MFA reconstructs either the live
            // intercept or this ordinary marker after function boundaries are
            // validated. Schema 2 has no producer-coverage-specific tag.
            4 => Instruction::NifStart,
            6 => Instruction::OnLoad,
            7 => Instruction::Move {
                src: self.operand()?,
                dst: self.register()?,
            },
            8 => Instruction::Allocate {
                stack_need: self.u16()?,
                live: self.u16()?,
            },
            9 => Instruction::AllocateHeap {
                stack_need: self.u16()?,
                heap_need: self.u32()?,
                live: self.u16()?,
            },
            10 => Instruction::Deallocate { n: self.u16()? },
            11 => Instruction::Return,
            12 => Instruction::Call {
                arity: self.u32()?,
                label: self.label()?,
            },
            13 => Instruction::CallOnly {
                arity: self.u32()?,
                label: self.label()?,
            },
            14 => Instruction::CallExt {
                arity: self.u32()?,
                dest: self.ext_func()?,
            },
            15 => Instruction::CallExtOnly {
                arity: self.u32()?,
                dest: self.ext_func()?,
            },
            16 => Instruction::IsEqExact {
                fail: self.label()?,
                a: self.operand()?,
                b: self.operand()?,
            },
            17 => Instruction::IsGe {
                fail: self.label()?,
                a: self.operand()?,
                b: self.operand()?,
            },
            18 => Instruction::IsLt {
                fail: self.label()?,
                a: self.operand()?,
                b: self.operand()?,
            },
            19 => Instruction::IsInteger {
                fail: self.label()?,
                src: self.operand()?,
            },
            20 => Instruction::IsAtom {
                fail: self.label()?,
                src: self.operand()?,
            },
            21 => Instruction::GcBif2 {
                fail: self.label()?,
                live: self.u32()?,
                bif: self.bif()?,
                a: self.operand()?,
                b: self.operand()?,
                dst: self.register()?,
            },
            22 => Instruction::GcBif1 {
                fail: self.label()?,
                live: self.u32()?,
                bif: self.bif()?,
                a: self.operand()?,
                dst: self.register()?,
            },
            23 => Instruction::GcBif3 {
                fail: self.label()?,
                live: self.u32()?,
                bif: self.bif()?,
                a: self.operand()?,
                b: self.operand()?,
                c: self.operand()?,
                dst: self.register()?,
            },
            24 => Instruction::Bif2 {
                fail: self.label()?,
                bif: self.bif()?,
                a: self.operand()?,
                b: self.operand()?,
                dst: self.register()?,
            },
            25 => Instruction::Bif1 {
                fail: self.label()?,
                bif: self.bif()?,
                a: self.operand()?,
                dst: self.register()?,
            },
            26 => Instruction::Bif3 {
                fail: self.label()?,
                bif: self.bif()?,
                a: self.operand()?,
                b: self.operand()?,
                c: self.operand()?,
                dst: self.register()?,
            },
            27 => Instruction::Bif0 {
                dest: self.ext_func()?,
                dst: self.register()?,
            },
            28 => {
                let src = self.operand()?;
                let fail = self.label()?;
                let count = self
                    .bounded_count("select-val case count", self.limits.max_collection_entries)?;
                let cases = (0..count)
                    .map(|_| Ok((self.term()?, self.label()?)))
                    .collect::<Result<_, _>>()?;
                Instruction::SelectVal { src, fail, cases }
            }
            29 => Instruction::PutList {
                head: self.operand()?,
                tail: self.operand()?,
                dst: self.register()?,
            },
            30 => Instruction::PutTuple {
                dst: self.register()?,
                elements: self.operands()?,
            },
            31 => Instruction::GetTupleElement {
                src: self.operand()?,
                index: self.u32()?,
                dst: self.register()?,
            },
            32 => Instruction::IsTaggedTuple {
                fail: self.label()?,
                src: self.operand()?,
                arity: self.u32()?,
                tag: self.atom()?,
            },
            33 => Instruction::IsPid {
                fail: self.label()?,
                src: self.operand()?,
            },
            34 => Instruction::IsList {
                fail: self.label()?,
                src: self.operand()?,
            },
            35 => Instruction::IsNil {
                fail: self.label()?,
                src: self.operand()?,
            },
            36 => Instruction::IsAnyNativeRecord {
                fail: self.label()?,
                src: self.operand()?,
            },
            37 => Instruction::IsNativeRecord {
                fail: self.label()?,
                rec: self.operand()?,
                module: self.operand()?,
                name: self.operand()?,
            },
            38 => {
                let fail = self.label()?;
                let rec = self.operand()?;
                let count =
                    self.bounded_count("record element count", self.limits.max_collection_entries)?;
                let elements = (0..count)
                    .map(|_| Ok((self.operand()?, self.register()?)))
                    .collect::<Result<_, _>>()?;
                Instruction::GetRecordElements {
                    fail,
                    rec,
                    elements,
                }
            }
            39 => Instruction::IsRecordAccessible {
                fail: self.label()?,
                rec: self.operand()?,
                scope: self.operand()?,
            },
            40 => Instruction::GetRecordField {
                fail: self.label()?,
                rec: self.operand()?,
                id: self.operand()?,
                field: self.operand()?,
                dst: self.register()?,
            },
            41 => Instruction::PutRecord {
                fail: self.label()?,
                id: self.operand()?,
                src: self.operand()?,
                dst: self.register()?,
                live: self.u32()?,
                updates: self.operand_pairs()?,
            },
            42 => Instruction::Swap {
                a: self.register()?,
                b: self.register()?,
            },
            43 => Instruction::TestHeap {
                heap_need: self.u32()?,
                live: self.u32()?,
            },
            44 => {
                let count =
                    self.bounded_count("y-register count", self.limits.max_collection_entries)?;
                Instruction::InitYregs {
                    regs: (0..count).map(|_| self.u16()).collect::<Result<_, _>>()?,
                }
            }
            45 => Instruction::Send,
            46 => Instruction::LoopRec {
                fail: self.label()?,
                dst: self.register()?,
            },
            47 => Instruction::LoopRecEnd {
                start: self.label()?,
            },
            48 => Instruction::RemoveMessage,
            49 => Instruction::Wait {
                start: self.label()?,
            },
            50 => Instruction::Jump {
                label: self.label()?,
            },
            51 => Instruction::CaseEnd {
                src: self.operand()?,
            },
            52 => Instruction::GetHd {
                src: self.operand()?,
                dst: self.register()?,
            },
            53 => Instruction::GetTl {
                src: self.operand()?,
                dst: self.register()?,
            },
            54 => Instruction::GetList {
                src: self.operand()?,
                hd: self.register()?,
                tl: self.register()?,
            },
            55 => {
                let fail = self.label()?;
                let src = self.operand()?;
                let count =
                    self.bounded_count("map element count", self.limits.max_collection_entries)?;
                let pairs = (0..count)
                    .map(|_| Ok((self.operand()?, self.register()?)))
                    .collect::<Result<_, _>>()?;
                Instruction::GetMapElements { fail, src, pairs }
            }
            56 => Instruction::HasMapFields {
                fail: self.label()?,
                src: self.operand()?,
                keys: self.operands()?,
            },
            57 => Instruction::PutMapAssoc {
                fail: self.label()?,
                src: self.operand()?,
                dst: self.register()?,
                live: self.u32()?,
                pairs: self.operand_pairs()?,
            },
            58 => Instruction::PutMapExact {
                fail: self.label()?,
                src: self.operand()?,
                dst: self.register()?,
                live: self.u32()?,
                pairs: self.operand_pairs()?,
            },
            59 => Instruction::IsMap {
                fail: self.label()?,
                src: self.operand()?,
            },
            60 => Instruction::IsTuple {
                fail: self.label()?,
                src: self.operand()?,
            },
            61 => {
                let src = self.operand()?;
                let fail = self.label()?;
                let count = self
                    .bounded_count("tuple-arity case count", self.limits.max_collection_entries)?;
                let cases = (0..count)
                    .map(|_| Ok((self.u32()?, self.label()?)))
                    .collect::<Result<_, _>>()?;
                Instruction::SelectTupleArity { src, fail, cases }
            }
            62 => Instruction::Trim {
                words: self.u16()?,
                remaining: self.u16()?,
            },
            63 => {
                let size = self.u32()?;
                let src = self.operand()?;
                let dst = self.register()?;
                let count =
                    self.bounded_count("record update count", self.limits.max_collection_entries)?;
                let updates = (0..count)
                    .map(|_| Ok((self.u32()?, self.operand()?)))
                    .collect::<Result<_, _>>()?;
                Instruction::UpdateRecord {
                    size,
                    src,
                    dst,
                    updates,
                }
            }
            64 => Instruction::WaitTimeout {
                start: self.label()?,
                timeout: self.operand()?,
            },
            65 => Instruction::Timeout,
            66 => Instruction::IsNonemptyList {
                fail: self.label()?,
                src: self.operand()?,
            },
            67 => Instruction::BadRecord {
                src: self.operand()?,
            },
            68 => Instruction::Catch {
                y: self.u16()?,
                fail: self.label()?,
            },
            69 => Instruction::CatchEnd { y: self.u16()? },
            70 => Instruction::Try {
                y: self.u16()?,
                fail: self.label()?,
            },
            71 => Instruction::TryCase { y: self.u16()? },
            72 => Instruction::TryEnd { y: self.u16()? },
            73 => Instruction::Raise {
                trace: self.operand()?,
                reason: self.operand()?,
            },
            74 => Instruction::MakeFun3(Box::new(MakeFun3Args {
                module: self.atom()?,
                function: self.atom()?,
                arity: self.u32()?,
                fun_label: self.u32()?,
                num_free: self.u32()?,
                dst: self.register()?,
                env: self.operands()?,
                index: self.u32()?,
                old_index: self.i32()?,
                old_uniq: self.u32()?,
            })),
            75 => Instruction::CallFun { arity: self.u32()? },
            76 => Instruction::CallFun2 {
                arity: self.u32()?,
                fun_reg: self.register()?,
            },
            77 => Instruction::CallFunLast {
                arity: self.u32()?,
                dealloc: self.u16()?,
            },
            78 => Instruction::CallFun2Last {
                arity: self.u32()?,
                fun_reg: self.register()?,
                dealloc: self.u16()?,
            },
            79 => Instruction::Apply { arity: self.u32()? },
            80 => Instruction::ApplyLast {
                arity: self.u32()?,
                dealloc: self.u16()?,
            },
            81 => Instruction::TestArity {
                fail: self.label()?,
                src: self.operand()?,
                arity: self.u32()?,
            },
            82 => Instruction::RecvMarkerReserve {
                dst: self.register()?,
            },
            83 => Instruction::RecvMarkerBind {
                marker: self.register()?,
                reference: self.register()?,
            },
            84 => Instruction::RecvMarkerClear {
                reference: self.register()?,
            },
            85 => Instruction::RecvMarkerUse {
                reference: self.register()?,
            },
            86 => Instruction::BsStartMatch4 {
                mode: self.bs_start_mode()?,
                live: self.u32()?,
                src: self.operand()?,
                dst: self.register()?,
            },
            87 => Instruction::BsGetTail {
                src: self.operand()?,
                dst: self.register()?,
                live: self.u32()?,
            },
            88 => {
                let fail = self.label()?;
                let ctx = self.operand()?;
                let count = self.bounded_count(
                    "bit-match command count",
                    self.limits.max_collection_entries,
                )?;
                let commands = (0..count)
                    .map(|_| self.bs_match_command())
                    .collect::<Result<_, _>>()?;
                Instruction::BsMatch {
                    fail,
                    ctx,
                    commands,
                }
            }
            89 => Instruction::BsSkipBits2 {
                fail: self.label()?,
                ms: self.operand()?,
                size: self.operand()?,
                unit: self.u32()?,
            },
            90 => Instruction::BsTestTail2 {
                fail: self.label()?,
                ms: self.operand()?,
                bits: self.u64()?,
            },
            91 => Instruction::BsMatchString {
                fail: self.label()?,
                ms: self.operand()?,
                bits: self.u32()?,
                string: self
                    .raw_bytes("bit-match string", self.limits.max_term_bytes)?
                    .to_vec(),
            },
            92 => Instruction::BsGetInteger2 {
                fail: self.label()?,
                ms: self.operand()?,
                live: self.u32()?,
                size: self.operand()?,
                unit: self.u32()?,
                flags: self.flags()?,
                dst: self.register()?,
            },
            93 => Instruction::BsGetFloat2 {
                fail: self.label()?,
                ms: self.operand()?,
                live: self.u32()?,
                size: self.operand()?,
                unit: self.u32()?,
                flags: self.flags()?,
                dst: self.register()?,
            },
            94 => Instruction::BsGetBinary2 {
                fail: self.label()?,
                ms: self.operand()?,
                live: self.u32()?,
                size: self.operand()?,
                size_all: self.bool()?,
                unit: self.u32()?,
                flags: self.flags()?,
                dst: self.register()?,
            },
            95 => Instruction::BsStartMatch3 {
                mode: self.bs_start_mode()?,
                src: self.operand()?,
                live: self.u32()?,
                dst: self.register()?,
            },
            96 => Instruction::BsGetPosition {
                ctx: self.operand()?,
                dst: self.register()?,
                live: self.u32()?,
            },
            97 => Instruction::BsSetPosition {
                ctx: self.operand()?,
                pos: self.operand()?,
            },
            98 => {
                let fail = self.label()?;
                let alloc = self.u32()?;
                let live = self.u32()?;
                let unit = self.u32()?;
                let dst = self.register()?;
                let count = self.bounded_count(
                    "bit-construction segment count",
                    self.limits.max_collection_entries,
                )?;
                let segments = (0..count)
                    .map(|_| self.bs_construct_segment())
                    .collect::<Result<_, _>>()?;
                Instruction::BsCreateBin {
                    fail,
                    alloc,
                    live,
                    unit,
                    dst,
                    segments,
                }
            }
            99 => Instruction::BsGetUtf8 {
                fail: self.label()?,
                ms: self.operand()?,
                dst: self.register()?,
            },
            100 => Instruction::BsGetUtf16 {
                fail: self.label()?,
                ms: self.operand()?,
                flags: self.flags()?,
                dst: self.register()?,
            },
            101 => Instruction::BsGetUtf32 {
                fail: self.label()?,
                ms: self.operand()?,
                flags: self.flags()?,
                dst: self.register()?,
            },
            102 => Instruction::BsSkipUtf8 {
                fail: self.label()?,
                ms: self.operand()?,
            },
            103 => Instruction::BsSkipUtf16 {
                fail: self.label()?,
                ms: self.operand()?,
                flags: self.flags()?,
            },
            104 => Instruction::BsSkipUtf32 {
                fail: self.label()?,
                ms: self.operand()?,
                flags: self.flags()?,
            },
            105 => Instruction::BsInitWritable,
            106 => Instruction::Fconv {
                src: self.operand()?,
                dst: self.freg()?,
            },
            107 => Instruction::FmoveToFReg {
                src: self.operand()?,
                dst: self.freg()?,
            },
            108 => Instruction::FmoveFromFReg {
                src: self.freg()?,
                dst: self.register()?,
            },
            109 => Instruction::Fadd {
                fail: self.label()?,
                a: self.freg()?,
                b: self.freg()?,
                dst: self.freg()?,
            },
            110 => Instruction::Fsub {
                fail: self.label()?,
                a: self.freg()?,
                b: self.freg()?,
                dst: self.freg()?,
            },
            111 => Instruction::Fmul {
                fail: self.label()?,
                a: self.freg()?,
                b: self.freg()?,
                dst: self.freg()?,
            },
            112 => Instruction::Fdiv {
                fail: self.label()?,
                a: self.freg()?,
                b: self.freg()?,
                dst: self.freg()?,
            },
            113 => Instruction::Fnegate {
                fail: self.label()?,
                src: self.freg()?,
                dst: self.freg()?,
            },
            114 => Instruction::IsNeExact {
                fail: self.label()?,
                a: self.operand()?,
                b: self.operand()?,
            },
            115 => Instruction::IsEq {
                fail: self.label()?,
                a: self.operand()?,
                b: self.operand()?,
            },
            116 => Instruction::IsNe {
                fail: self.label()?,
                a: self.operand()?,
                b: self.operand()?,
            },
            117 => Instruction::IsFloat {
                fail: self.label()?,
                src: self.operand()?,
            },
            118 => Instruction::IsNumber {
                fail: self.label()?,
                src: self.operand()?,
            },
            119 => Instruction::IsReference {
                fail: self.label()?,
                src: self.operand()?,
            },
            120 => Instruction::IsPort {
                fail: self.label()?,
                src: self.operand()?,
            },
            121 => Instruction::IsBinary {
                fail: self.label()?,
                src: self.operand()?,
            },
            122 => Instruction::IsFunction {
                fail: self.label()?,
                src: self.operand()?,
            },
            123 => Instruction::IsFunction2 {
                fail: self.label()?,
                src: self.operand()?,
                arity: self.operand()?,
            },
            124 => Instruction::IsBoolean {
                fail: self.label()?,
                src: self.operand()?,
            },
            125 => Instruction::Badmatch {
                src: self.operand()?,
            },
            126 => Instruction::RawRaise,
            127 => Instruction::BuildStacktrace,
            128 => Instruction::IsBitstring {
                fail: self.label()?,
                src: self.operand()?,
            },
            129 => Instruction::TryCaseEnd {
                src: self.operand()?,
            },
            130 => Instruction::IfEnd,
            tag => {
                return Err(RelocatableCodecError::UnknownTag {
                    kind: "instruction",
                    tag,
                });
            }
        };
        Ok(instruction)
    }

    fn bs_match_command(&mut self) -> Result<BsMatchCommand, RelocatableCodecError> {
        let command = match self.u32()? {
            1 => BsMatchCommand::EnsureAtLeast {
                size: self.u64()?,
                unit: self.u32()?,
            },
            2 => BsMatchCommand::EnsureExactly {
                stride: self.u64()?,
            },
            3 => BsMatchCommand::Integer {
                live: self.u32()?,
                flags: self.flags()?,
                size: self.u64()?,
                unit: self.u32()?,
                dst: self.register()?,
            },
            4 => {
                let live = self.u32()?;
                let flags = self.flags()?;
                let size = self.bool()?.then(|| self.u64()).transpose()?;
                BsMatchCommand::Binary {
                    live,
                    flags,
                    size,
                    unit: self.u32()?,
                    dst: self.register()?,
                }
            }
            5 => BsMatchCommand::Eq {
                bits: self.u64()?,
                value: self.i64()?,
            },
            6 => BsMatchCommand::Skip {
                stride: self.u64()?,
            },
            7 => BsMatchCommand::GetTail {
                live: self.u32()?,
                unit: self.u32()?,
                dst: self.register()?,
            },
            8 => BsMatchCommand::Utf8 {
                live: self.u32()?,
                flags: self.flags()?,
                dst: self.register()?,
            },
            9 => BsMatchCommand::Utf16 {
                live: self.u32()?,
                flags: self.flags()?,
                dst: self.register()?,
            },
            10 => BsMatchCommand::Utf32 {
                live: self.u32()?,
                flags: self.flags()?,
                dst: self.register()?,
            },
            11 => BsMatchCommand::NeverMatches,
            tag => {
                return Err(RelocatableCodecError::UnknownTag {
                    kind: "bit-match command",
                    tag,
                });
            }
        };
        Ok(command)
    }

    fn bs_construct_segment(&mut self) -> Result<BsConstructSegment, RelocatableCodecError> {
        let segment = match self.u32()? {
            1 => BsConstructSegment::Integer {
                seg: self.u32()?,
                flags: self.flags()?,
                size: self.operand()?,
                unit: self.u32()?,
                value: self.operand()?,
            },
            2 => {
                let seg = self.u32()?;
                let size = self.bool()?.then(|| self.operand()).transpose()?;
                BsConstructSegment::Binary {
                    seg,
                    size,
                    unit: self.u32()?,
                    value: self.operand()?,
                }
            }
            3 => BsConstructSegment::Utf8 {
                seg: self.u32()?,
                value: self.operand()?,
            },
            4 => BsConstructSegment::Utf16 {
                seg: self.u32()?,
                flags: self.flags()?,
                value: self.operand()?,
            },
            5 => BsConstructSegment::Utf32 {
                seg: self.u32()?,
                flags: self.flags()?,
                value: self.operand()?,
            },
            6 => BsConstructSegment::Float {
                seg: self.u32()?,
                flags: self.flags()?,
                size: self.operand()?,
                unit: self.u32()?,
                value: self.operand()?,
            },
            7 => BsConstructSegment::String {
                seg: self.u32()?,
                bytes: self
                    .raw_bytes("bit-construction string", self.limits.max_term_bytes)?
                    .to_vec(),
            },
            8 => BsConstructSegment::Append {
                seg: self.u32()?,
                value: self.operand()?,
                unit: self.u32()?,
                private: self.bool()?,
            },
            tag => {
                return Err(RelocatableCodecError::UnknownTag {
                    kind: "bit-construction segment",
                    tag,
                });
            }
        };
        Ok(segment)
    }
}

fn operand_role_tag(role: OperandRole) -> u8 {
    match role {
        OperandRole::A => 0,
        OperandRole::B => 1,
        OperandRole::C => 2,
        OperandRole::Src => 3,
        OperandRole::Dst => 4,
    }
}

fn decode_operand_role(tag: u8) -> Result<OperandRole, RelocatableCodecError> {
    match tag {
        0 => Ok(OperandRole::A),
        1 => Ok(OperandRole::B),
        2 => Ok(OperandRole::C),
        3 => Ok(OperandRole::Src),
        4 => Ok(OperandRole::Dst),
        tag => Err(RelocatableCodecError::UnknownTag {
            kind: "operand role",
            tag: u32::from(tag),
        }),
    }
}

fn type_fact_kind_tag(kind: TypeFactKind) -> u8 {
    match kind {
        TypeFactKind::SmallInteger => 0,
        TypeFactKind::Integer => 1,
        TypeFactKind::Float => 2,
    }
}

fn decode_type_fact_kind(tag: u8) -> Result<TypeFactKind, RelocatableCodecError> {
    match tag {
        0 => Ok(TypeFactKind::SmallInteger),
        1 => Ok(TypeFactKind::Integer),
        2 => Ok(TypeFactKind::Float),
        tag => Err(RelocatableCodecError::UnknownTag {
            kind: "type fact kind",
            tag: u32::from(tag),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use dreamvm_term::Term;

    use super::*;

    struct NoBifs;

    impl BifResolver for NoBifs {
        fn resolve_bif(&self, _module: &Atom, _function: &Atom, _arity: u32) -> Option<BifRef> {
            None
        }
    }

    impl BifSymbolizer for NoBifs {
        fn symbolize_bif(&self, _bif: BifRef) -> Option<Mfa> {
            None
        }
    }

    struct SymbolizeOnlyBif;

    impl BifResolver for SymbolizeOnlyBif {
        fn resolve_bif(&self, _module: &Atom, _function: &Atom, _arity: u32) -> Option<BifRef> {
            None
        }
    }

    impl BifSymbolizer for SymbolizeOnlyBif {
        fn symbolize_bif(&self, bif: BifRef) -> Option<Mfa> {
            (bif == BifRef::new(7)).then(|| Mfa::new(atom("erlang"), atom("+"), 2))
        }
    }

    struct NifCoverage;

    impl BifResolver for NifCoverage {
        fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
            (module.as_str() == "sample" && function.as_str() == "run" && arity == 0)
                .then(|| BifRef::new(42))
        }
    }

    #[derive(Default)]
    struct CountingLowerer {
        attempts: AtomicU32,
    }

    impl CountingLowerer {
        fn with_start(start: u32) -> Self {
            Self {
                attempts: AtomicU32::new(start),
            }
        }

        fn attempts(&self) -> u32 {
            self.attempts.load(Ordering::SeqCst)
        }
    }

    impl AtomLowerer for CountingLowerer {
        fn lower_atom(&self, atom: &Atom) -> AtomIndex {
            let index = self.attempts.fetch_add(1, Ordering::SeqCst);
            AtomIndex::pack(atom.clone(), index, 0)
        }
    }

    fn atom(name: &str) -> Atom {
        Atom::from_utf8(name.as_bytes()).expect("valid test atom")
    }

    fn indexed(name: &str, index: u32) -> AtomIndex {
        AtomIndex::pack(atom(name), index, 0)
    }

    fn simple_module() -> DreamModule {
        let instructions = vec![Instruction::Label { n: 1 }, Instruction::Return];
        let mut label_offsets = LabelOffsets::new();
        label_offsets.insert(Label(1), 0);
        let (select_val_index_slots, select_val_indices) =
            crate::build_select_val_indices(&instructions);
        DreamModule {
            name: indexed("sample", 0),
            imports: Vec::new(),
            functions: vec![FunctionIr {
                name: indexed("run", 1),
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
            metadata: ModuleMetadata::default(),
            line_map: LineMap::default(),
            breakpoint_lines: BreakpointLineTable::default(),
            operand_type_facts: OperandTypeFacts::default(),
            lowering_provenance: LoweringProvenance::default(),
            function_index: std::sync::OnceLock::new(),
            select_val_index_slots,
            select_val_indices,
            exported_function_index: std::sync::OnceLock::new(),
            entry_ip_index: std::sync::OnceLock::new(),
            export_call_cache: std::sync::OnceLock::new(),
            jit_skip: std::sync::OnceLock::new(),
            records: Vec::new(),
        }
    }

    fn encoded_simple() -> (Vec<u8>, AtomAdmissionPlan) {
        let plan = AtomAdmissionPlan::new(vec![atom("sample"), atom("run")]).unwrap();
        let bytes = encode_relocatable_module(&simple_module(), &plan, &NoBifs).unwrap();
        (bytes, plan)
    }

    fn one_local_fun_module() -> DreamModule {
        let mut module = simple_module();
        module.functions[0].entry = Label(2);
        module.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: indexed("sample", 0),
                function: indexed("run", 1),
                arity: 0,
            },
            Instruction::Label { n: 2 },
            Instruction::Return,
        ];
        module.label_offsets = [(Label(1), 0), (Label(2), 2)].into_iter().collect();
        let rows = vec![LocalFunDeclaration {
            declared_function: indexed("declared", 2),
            function: indexed("run", 1),
            total_arity: 1,
            callable_arity: 0,
            fun_label: 2,
            index: 37,
            old_index: 0,
            num_free: 1,
            old_uniq: 11,
        }];
        let (_, canonical, _, _) = reserve_local_fun_storage(1, 1).unwrap();
        module.metadata.local_funs =
            LocalFunDeclarations::from_validated_rows_with_storage(rows, canonical);
        module
    }

    fn two_local_fun_module() -> DreamModule {
        let mut module = one_local_fun_module();
        module.instructions.insert(3, Instruction::Label { n: 3 });
        module.label_offsets = [(Label(1), 0), (Label(2), 2), (Label(3), 3)]
            .into_iter()
            .collect();
        let rows = vec![
            LocalFunDeclaration {
                declared_function: indexed("declared", 2),
                function: indexed("run", 1),
                total_arity: 1,
                callable_arity: 0,
                fun_label: 2,
                index: 37,
                old_index: 0,
                num_free: 1,
                old_uniq: 11,
            },
            LocalFunDeclaration {
                declared_function: indexed("declared", 2),
                function: indexed("run", 1),
                total_arity: 1,
                callable_arity: 0,
                fun_label: 3,
                index: 91,
                old_index: 1,
                num_free: 1,
                old_uniq: 12,
            },
        ];
        let (_, canonical, _, _) = reserve_local_fun_storage(2, 1).unwrap();
        module.metadata.local_funs =
            LocalFunDeclarations::from_validated_rows_with_storage(rows, canonical);
        module
    }

    fn module_offset(bytes: &[u8]) -> usize {
        let mut cursor = PlanDecoder::new(bytes, RelocatableDecodeLimits::default());
        cursor.header_and_atom_plan().unwrap();
        cursor.pos
    }

    #[test]
    fn valid_payload_replays_plan_only_after_validation() {
        let (bytes, plan) = encoded_simple();
        let lowerer = CountingLowerer::default();
        let decoded = decode_relocatable_module(
            &bytes,
            &lowerer,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();

        assert_eq!(lowerer.attempts(), plan.len() as u32);
        assert_eq!(decoded.atom_plan, plan);
        assert_eq!(decoded.module.instructions, simple_module().instructions);
    }

    #[test]
    fn prepared_local_fun_storage_rebinds_one_live_row_without_symbolic_aliases() {
        let module = one_local_fun_module();
        assert!(
            module.resolve_wire_lambda(37, 0, [0; 16]).is_none(),
            "synthetic provenance must not wire-resolve an identical zero digest"
        );
        let plan =
            AtomAdmissionPlan::new(vec![atom("sample"), atom("run"), atom("declared")]).unwrap();
        let bytes = encode_relocatable_module(&module, &plan, &NoBifs).unwrap();
        let lowerer = CountingLowerer::with_start(41);
        let decoded = prepare_relocatable_module(
            &bytes,
            &NoBifs,
            BeamSourceIdentity::RawBeam(dreamvm_loader::RawBeamSha256::new([7; 32])),
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap()
        .bind(&lowerer, &NoBifs)
        .unwrap();

        assert_eq!(decoded.module.metadata.local_funs.rows().len(), 1);
        let resolution = decoded.module.resolve_wire_lambda(37, 0, [0; 16]).unwrap();
        assert_eq!(resolution.function.atom().as_str(), "run");
        assert_eq!(resolution.function.index(), 42);
        assert_eq!(resolution.fun_label, 2);
        assert_eq!(resolution.old_index, 0);
        assert_eq!(resolution.old_uniq, 11);
        assert!(decoded.module.resolve_wire_lambda(37, 0, [1; 16]).is_none());
        assert!(decoded.module.resolve_wire_lambda(38, 0, [0; 16]).is_none());
        assert!(decoded.module.resolve_wire_lambda(37, 1, [0; 16]).is_none());
    }

    #[test]
    fn local_fun_capacity_overflow_is_storage_not_artifact_corruption() {
        assert!(matches!(
            reserve_local_fun_storage(usize::MAX, 0),
            Err(RelocatableCodecError::Storage("local-fun declarations"))
        ));
    }

    #[test]
    fn duplicate_local_fun_target_is_rejected_by_encoder_and_symbolic_prepare() {
        let plan =
            AtomAdmissionPlan::new(vec![atom("sample"), atom("run"), atom("declared")]).unwrap();
        let mut duplicate = two_local_fun_module();
        duplicate.metadata.local_funs.rows[1].fun_label = 2;
        assert!(matches!(
            encode_relocatable_module(&duplicate, &plan, &NoBifs),
            Err(RelocatableCodecError::InvalidModule(message))
                if message == "multiple local-fun declarations name one target label"
        ));

        let mut bytes = encode_relocatable_module(&two_local_fun_module(), &plan, &NoBifs).unwrap();
        let row = [2_u32, 1, 0, 3, 91, 1, 1, 12]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        let matches = bytes
            .windows(row.len())
            .enumerate()
            .filter_map(|(offset, window)| (window == row).then_some(offset))
            .collect::<Vec<_>>();
        assert_eq!(
            matches.len(),
            1,
            "second declaration encoding must be unique"
        );
        let fun_label = matches[0] + 12;
        bytes[fun_label..fun_label + 4].copy_from_slice(&2_u32.to_le_bytes());
        let lowerer = CountingLowerer::default();
        assert!(matches!(
            decode_relocatable_module(
                &bytes,
                &lowerer,
                &NoBifs,
                BeamSourceIdentity::Synthetic,
                true,
                RelocatableDecodeLimits::default(),
            ),
            Err(RelocatableCodecError::InvalidModule(message))
                if message == "multiple local-fun declarations name one target label"
        ));
        assert_eq!(lowerer.attempts(), 0);
    }

    #[test]
    fn function_owner_ranges_include_pre_func_info_labels_and_reject_stale_preludes() {
        let module = indexed("sample", 0);
        let function = indexed("run", 1);
        let functions = vec![FunctionIr {
            name: function.clone(),
            arity: 0,
            entry: Label(26),
        }];
        let instructions = vec![
            Instruction::Label { n: 25 },
            Instruction::Line { index: 0 },
            Instruction::FuncInfo {
                module: module.clone(),
                function: function.clone(),
                arity: 0,
            },
            Instruction::Label { n: 26 },
            Instruction::Return,
        ];
        let labels = [(Label(25), 0), (Label(26), 3)].into_iter().collect();
        let mut starts = Vec::new();
        starts.try_reserve_exact(1).unwrap();
        function_owner_starts(&module, &functions, &instructions, &labels, &mut starts).unwrap();
        assert_eq!(starts, vec![0]);
        assert_eq!(
            function_owner_for_label(&starts, instructions.len(), &labels, 25),
            Some(0)
        );

        let stale_functions = vec![
            functions[0].clone(),
            FunctionIr {
                name: indexed("next", 2),
                arity: 0,
                entry: Label(27),
            },
        ];
        let stale_instructions = vec![
            Instruction::Label { n: 25 },
            Instruction::FuncInfo {
                module: module.clone(),
                function,
                arity: 0,
            },
            Instruction::Label { n: 26 },
            Instruction::Return,
            Instruction::FuncInfo {
                module: module.clone(),
                function: indexed("next", 2),
                arity: 0,
            },
            Instruction::Label { n: 27 },
            Instruction::Return,
        ];
        let stale_labels = [(Label(25), 0), (Label(26), 2), (Label(27), 5)]
            .into_iter()
            .collect();
        let mut stale_starts = Vec::new();
        stale_starts.try_reserve_exact(2).unwrap();
        let stale_error = function_owner_starts(
            &module,
            &stale_functions,
            &stale_instructions,
            &stale_labels,
            &mut stale_starts,
        )
        .unwrap_err();
        assert!(matches!(
            stale_error,
            RelocatableCodecError::InvalidModule(message)
                if message == "local-fun function has no pre-FuncInfo label"
        ));
    }

    #[test]
    fn empty_local_fun_table_reserves_no_owner_scratch() {
        let (bytes, _) = encoded_simple();
        let prepared = prepare_relocatable_module(
            &bytes,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert_eq!(prepared.local_fun_storage.0.capacity(), 0);
        assert_eq!(prepared.local_fun_storage.1.capacity(), 0);
        assert_eq!(prepared.local_fun_storage.2.capacity(), 0);
        assert_eq!(prepared.local_fun_storage.3.capacity(), 0);
    }

    #[test]
    fn late_unknown_instruction_tag_does_not_admit_atoms() {
        let (mut bytes, _) = encoded_simple();
        let module = module_offset(&bytes);
        // module atom + function count + one function + instruction count +
        // first `Label { tag, n }` leaves the second instruction tag here.
        let second_instruction = module + 4 + 8 + 12 + 8 + 8;
        bytes[second_instruction..second_instruction + 4].copy_from_slice(&999_u32.to_le_bytes());
        let lowerer = CountingLowerer::default();

        let error = decode_relocatable_module(
            &bytes,
            &lowerer,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            RelocatableCodecError::UnknownTag {
                kind: "instruction",
                tag: 999
            }
        ));
        assert_eq!(lowerer.attempts(), 0);
    }

    #[test]
    fn trailing_byte_does_not_admit_atoms() {
        let (mut bytes, _) = encoded_simple();
        bytes.push(0xff);
        let lowerer = CountingLowerer::default();

        let error = decode_relocatable_module(
            &bytes,
            &lowerer,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap_err();

        assert!(matches!(error, RelocatableCodecError::TrailingBytes(1)));
        assert_eq!(lowerer.attempts(), 0);
    }

    #[test]
    fn schema_two_is_rejected_before_atom_admission() {
        let (mut bytes, _) = encoded_simple();
        bytes[8..12].copy_from_slice(&2_u32.to_le_bytes());
        let lowerer = CountingLowerer::default();

        let error = decode_relocatable_module(
            &bytes,
            &lowerer,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap_err();

        assert!(matches!(
            error,
            RelocatableCodecError::UnsupportedVersion(2)
        ));
        assert_eq!(lowerer.attempts(), 0);
    }

    #[test]
    fn import_count_limit_and_truncation_precede_atom_admission() {
        let (bytes, _) = encoded_simple();
        let import_count = module_offset(&bytes) + 4 + 8 + 12 + 8 + 12 + 8;

        let mut over_limit = bytes.clone();
        over_limit[import_count..import_count + 8].copy_from_slice(&2_u64.to_le_bytes());
        let lowerer = CountingLowerer::default();
        let error = decode_relocatable_module(
            &over_limit,
            &lowerer,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits {
                max_collection_entries: 1,
                ..RelocatableDecodeLimits::default()
            },
        )
        .unwrap_err();
        assert!(matches!(
            error,
            RelocatableCodecError::Limit {
                what: "import count",
                ..
            }
        ));
        assert_eq!(lowerer.attempts(), 0);

        let truncated = &bytes[..import_count + 4];
        let lowerer = CountingLowerer::default();
        assert!(matches!(
            decode_relocatable_module(
                truncated,
                &lowerer,
                &NoBifs,
                BeamSourceIdentity::Synthetic,
                true,
                RelocatableDecodeLimits::default(),
            ),
            Err(RelocatableCodecError::Truncated)
        ));
        assert_eq!(lowerer.attempts(), 0);
    }

    #[test]
    fn payload_and_atom_limits_are_checked_before_admission() {
        let (bytes, _) = encoded_simple();
        let lowerer = CountingLowerer::default();
        let limits = RelocatableDecodeLimits {
            max_payload_bytes: bytes.len() - 1,
            ..RelocatableDecodeLimits::default()
        };
        let error = decode_relocatable_module(
            &bytes,
            &lowerer,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            limits,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            RelocatableCodecError::Limit {
                what: "payload bytes",
                ..
            }
        ));
        assert_eq!(lowerer.attempts(), 0);

        let limits = RelocatableDecodeLimits {
            max_atoms: 1,
            ..RelocatableDecodeLimits::default()
        };
        let error = decode_relocatable_module(
            &bytes,
            &lowerer,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            limits,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            RelocatableCodecError::Limit {
                what: "atom count",
                ..
            }
        ));
        assert_eq!(lowerer.attempts(), 0);
    }

    #[test]
    fn non_atom_allocation_limits_and_truncation_precede_admission() {
        let (bytes, _) = encoded_simple();
        for limits in [
            RelocatableDecodeLimits {
                max_instructions: 1,
                ..RelocatableDecodeLimits::default()
            },
            RelocatableDecodeLimits {
                max_collection_entries: 0,
                ..RelocatableDecodeLimits::default()
            },
        ] {
            let lowerer = CountingLowerer::default();
            assert!(matches!(
                decode_relocatable_module(
                    &bytes,
                    &lowerer,
                    &NoBifs,
                    BeamSourceIdentity::Synthetic,
                    true,
                    limits,
                ),
                Err(RelocatableCodecError::Limit { .. })
            ));
            assert_eq!(lowerer.attempts(), 0);
        }

        let plan = AtomAdmissionPlan::new(vec![atom("sample"), atom("run")]).unwrap();
        let mut string_module = simple_module();
        string_module.line_map.push(0, "too-long.erl", 1);
        let string_bytes = encode_relocatable_module(&string_module, &plan, &NoBifs).unwrap();
        let lowerer = CountingLowerer::default();
        let error = decode_relocatable_module(
            &string_bytes,
            &lowerer,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits {
                max_string_bytes: 6,
                ..RelocatableDecodeLimits::default()
            },
        )
        .unwrap_err();
        assert!(matches!(
            error,
            RelocatableCodecError::Limit {
                what: "line file",
                ..
            }
        ));
        assert_eq!(lowerer.attempts(), 0);

        let mut term_module = simple_module();
        term_module.metadata.attributes = Some(OffHeapTerm::detach(&Term::from(1_i64)));
        let term_bytes = encode_relocatable_module(&term_module, &plan, &NoBifs).unwrap();
        let lowerer = CountingLowerer::default();
        let error = decode_relocatable_module(
            &term_bytes,
            &lowerer,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits {
                max_term_bytes: 1,
                ..RelocatableDecodeLimits::default()
            },
        )
        .unwrap_err();
        assert!(matches!(
            error,
            RelocatableCodecError::Limit {
                what: "ETF term bytes",
                ..
            }
        ));
        assert_eq!(lowerer.attempts(), 0);

        let mut truncated = bytes;
        truncated.pop();
        let lowerer = CountingLowerer::default();
        assert!(matches!(
            decode_relocatable_module(
                &truncated,
                &lowerer,
                &NoBifs,
                BeamSourceIdentity::Synthetic,
                true,
                RelocatableDecodeLimits::default(),
            ),
            Err(RelocatableCodecError::Truncated)
        ));
        assert_eq!(lowerer.attempts(), 0);
    }

    #[test]
    fn unknown_secondary_tags_precede_admission() {
        let plan = AtomAdmissionPlan::new(vec![atom("sample"), atom("run")]).unwrap();
        let mut match_module = simple_module();
        match_module.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::BsMatch {
                fail: Label(1),
                ctx: Operand::Register(Register::X(0)),
                commands: vec![BsMatchCommand::EnsureExactly { stride: 8 }],
            },
        ];
        let mut match_bytes = encode_relocatable_module(&match_module, &plan, &NoBifs).unwrap();
        let second_instruction = module_offset(&match_bytes) + 4 + 8 + 12 + 8 + 8;
        let command_tag = second_instruction + 4 + 4 + 4 + 8;
        match_bytes[command_tag..command_tag + 4].copy_from_slice(&999_u32.to_le_bytes());
        let lowerer = CountingLowerer::default();
        assert!(matches!(
            decode_relocatable_module(
                &match_bytes,
                &lowerer,
                &NoBifs,
                BeamSourceIdentity::Synthetic,
                true,
                RelocatableDecodeLimits::default(),
            ),
            Err(RelocatableCodecError::UnknownTag {
                kind: "bit-match command",
                tag: 999
            })
        ));
        assert_eq!(lowerer.attempts(), 0);

        let mut construct_module = simple_module();
        construct_module.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::BsCreateBin {
                fail: Label(1),
                alloc: 0,
                live: 0,
                unit: 8,
                dst: Register::X(0),
                segments: vec![BsConstructSegment::String {
                    seg: 1,
                    bytes: vec![1],
                }],
            },
        ];
        let mut construct_bytes =
            encode_relocatable_module(&construct_module, &plan, &NoBifs).unwrap();
        let second_instruction = module_offset(&construct_bytes) + 4 + 8 + 12 + 8 + 8;
        let segment_tag = second_instruction + 4 + 4 + 4 + 4 + 4 + 3 + 8;
        construct_bytes[segment_tag..segment_tag + 4].copy_from_slice(&999_u32.to_le_bytes());
        let lowerer = CountingLowerer::default();
        assert!(matches!(
            decode_relocatable_module(
                &construct_bytes,
                &lowerer,
                &NoBifs,
                BeamSourceIdentity::Synthetic,
                true,
                RelocatableDecodeLimits::default(),
            ),
            Err(RelocatableCodecError::UnknownTag {
                kind: "bit-construction segment",
                tag: 999
            })
        ));
        assert_eq!(lowerer.attempts(), 0);
    }

    #[test]
    fn invalid_function_entry_label_does_not_admit_atoms() {
        let (mut bytes, _) = encoded_simple();
        let module = module_offset(&bytes);
        let function_entry = module + 4 + 8 + 4 + 4;
        bytes[function_entry..function_entry + 4].copy_from_slice(&99_u32.to_le_bytes());
        let lowerer = CountingLowerer::default();

        let error = decode_relocatable_module(
            &bytes,
            &lowerer,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap_err();

        assert!(matches!(error, RelocatableCodecError::InvalidModule(_)));
        assert_eq!(lowerer.attempts(), 0);
    }

    #[test]
    fn late_missing_required_bif_does_not_admit_atoms() {
        let mut module = simple_module();
        module.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::Bif2 {
                fail: Label::NO_FAIL,
                bif: BifRef::new(7),
                a: Operand::Register(Register::X(0)),
                b: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ];
        let plan =
            AtomAdmissionPlan::new(vec![atom("sample"), atom("run"), atom("erlang"), atom("+")])
                .unwrap();
        let bytes = encode_relocatable_module(&module, &plan, &SymbolizeOnlyBif).unwrap();
        let lowerer = CountingLowerer::default();

        let error = decode_relocatable_module(
            &bytes,
            &lowerer,
            &SymbolizeOnlyBif,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap_err();

        assert!(matches!(error, RelocatableCodecError::BifBinding(_)));
        assert_eq!(lowerer.attempts(), 0);
    }

    #[test]
    fn nif_start_wire_marker_rebinds_from_the_current_containing_mfa() {
        let mut plain = simple_module();
        plain.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::NifStart,
            Instruction::Return,
        ];
        let mut intercepted = simple_module();
        intercepted.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::NifStartBifIntercept {
                bif: BifRef::new(7),
                arity: 0,
            },
            Instruction::Return,
        ];
        let plan = AtomAdmissionPlan::new(vec![atom("sample"), atom("run")]).unwrap();
        let bytes = encode_relocatable_module(&plain, &plan, &NoBifs).unwrap();
        assert_eq!(
            encode_relocatable_module(&intercepted, &plan, &NoBifs).unwrap(),
            bytes,
            "producer-side native coverage must not change persistent bytes",
        );

        let covered_atoms = CountingLowerer::default();
        let covered = decode_relocatable_module(
            &bytes,
            &covered_atoms,
            &NifCoverage,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert!(matches!(
            covered.module.instructions[1],
            Instruction::NifStartBifIntercept {
                bif,
                arity: 0
            } if bif == BifRef::new(42)
        ));
        assert_eq!(
            encode_relocatable_module(&covered.module, &covered.atom_plan, &NoBifs).unwrap(),
            bytes,
        );

        let uncovered_atoms = CountingLowerer::default();
        let uncovered = decode_relocatable_module(
            &bytes,
            &uncovered_atoms,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert!(matches!(
            uncovered.module.instructions[1],
            Instruction::NifStart
        ));
        let uncovered_bytes =
            encode_relocatable_module(&uncovered.module, &uncovered.atom_plan, &NoBifs).unwrap();
        let rebound_uncovered = decode_relocatable_module(
            &uncovered_bytes,
            &CountingLowerer::default(),
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert!(matches!(
            rebound_uncovered.module.instructions[1],
            Instruction::NifStart
        ));
    }

    #[test]
    fn nif_start_wire_marker_rebinds_process_resolver_sentinel() {
        use dreamvm_bif_erlang::BifTable;

        let mut module = simple_module();
        module.name = indexed("erlang", 0);
        module.functions[0].name = indexed("spawn_link", 1);
        module.functions[0].arity = 1;
        module.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::NifStart,
            Instruction::Return,
        ];
        let plan = AtomAdmissionPlan::new(vec![atom("erlang"), atom("spawn_link")]).unwrap();
        let bytes = encode_relocatable_module(&module, &plan, &NoBifs).unwrap();

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let module_atom = atom("erlang");
        let function_atom = atom("spawn_link");
        assert_eq!(bifs.lookup_nif_intercept("erlang", "spawn_link", 1), None);
        assert_eq!(
            bifs.resolve_static_bif(&module_atom, &function_atom, 1),
            None
        );
        let sentinel = bifs
            .resolve_bif(&module_atom, &function_atom, 1)
            .expect("spawn_link/1 process sentinel");
        assert_eq!(
            bifs.resolve_nif_intercept(&module_atom, &function_atom, 1),
            Some(sentinel),
        );

        let decoded = decode_relocatable_module(
            &bytes,
            &CountingLowerer::default(),
            &bifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert!(matches!(
            decoded.module.instructions[1],
            Instruction::NifStartBifIntercept { bif, arity: 1 } if bif == sentinel
        ));
        assert!(bifs.process_bif_index(sentinel).is_some());
        assert_eq!(
            encode_relocatable_module(&decoded.module, &decoded.atom_plan, &NoBifs).unwrap(),
            bytes,
            "the VM-local process sentinel must remain absent from persistent bytes",
        );
    }

    #[test]
    fn intercept_layout_is_validated_and_non_head_plain_marker_is_preserved() {
        let plan = AtomAdmissionPlan::new(vec![atom("sample"), atom("run")]).unwrap();

        let mut wrong_arity = simple_module();
        wrong_arity.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::NifStartBifIntercept {
                bif: BifRef::new(7),
                arity: 1,
            },
            Instruction::Return,
        ];
        assert!(matches!(
            encode_relocatable_module(&wrong_arity, &plan, &NoBifs),
            Err(RelocatableCodecError::InvalidModule(detail))
                if detail.contains("intercept arity")
        ));

        let mut late_intercept = simple_module();
        late_intercept.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::Return,
            Instruction::NifStartBifIntercept {
                bif: BifRef::new(7),
                arity: 0,
            },
        ];
        assert!(matches!(
            encode_relocatable_module(&late_intercept, &plan, &NoBifs),
            Err(RelocatableCodecError::InvalidModule(detail))
                if detail.contains("first body instruction")
        ));

        let mut late_marker = simple_module();
        late_marker.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::Return,
            Instruction::NifStart,
        ];
        let bytes = encode_relocatable_module(&late_marker, &plan, &NoBifs).unwrap();
        let lowerer = CountingLowerer::default();
        let decoded = decode_relocatable_module(
            &bytes,
            &lowerer,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert!(matches!(
            decoded.module.instructions[2],
            Instruction::NifStart
        ));
    }

    #[test]
    fn prior_relocatable_schema_eight_is_rejected_before_live_admission() {
        let (mut bytes, _) = encoded_simple();
        bytes[MAGIC.len()..MAGIC.len() + 4].copy_from_slice(&8_u32.to_le_bytes());
        let lowerer = CountingLowerer::default();

        assert!(matches!(
            decode_relocatable_module(
                &bytes,
                &lowerer,
                &NoBifs,
                BeamSourceIdentity::Synthetic,
                true,
                RelocatableDecodeLimits::default(),
            ),
            Err(RelocatableCodecError::UnsupportedVersion(8))
        ));
        assert_eq!(lowerer.attempts(), 0);
    }
}
