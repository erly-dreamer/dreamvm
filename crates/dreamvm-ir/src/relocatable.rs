//! Versioned relocatable encoding for one lowered module.
//!
//! The wire form is deliberately independent of Rust enum layout and VM-local
//! dispatch identities. Every enum receives an explicit tag; the module's own
//! portable atom image is written once and occurrences name it by ordinal;
//! BIFs are written as MFAs; ETF carries portable image roots; and every
//! derived runtime cache is rebuilt. Decoding needs no destination atom table:
//! the payload is complete on its own.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use dreamvm_loader::{BeamSourceIdentity, LoadedModuleInfo};
use dreamvm_term::{BifRef, BifResolver, BifSymbolizer};
use erly_symbols::{Atom, Mfa};

use crate::{
    BreakpointLineTable, BsConstructSegment, BsFieldFlags, BsMatchCommand, BsStartMode,
    CanonicalLocalFunProjection, DreamModule, ExtFunc, FReg, FactBound, FunctionIr, Instruction,
    Label, LabelOffsets, LineMap, LocalFunDeclaration, LocalFunDeclarations, LoweringProvenance,
    MakeFun3Args, ModuleAtomIndex, ModuleMetadata, ModuleTermIndex, ModuleValue, Operand,
    OperandRole, OperandTypeFact, OperandTypeFacts, PortableLocalFun, PortableModuleAtomImage,
    PortableModuleTerm, PortableModuleTermImage, PortableTermImageId, RecordDef, RecordFieldDef,
    Register, TypeFactKind,
};

const MAGIC: &[u8; 8] = b"DREAMIR\0";
/// Exact version of the relocatable one-module wire schema.
pub const RELOCATABLE_IR_SCHEMA_VERSION: u32 = 12;

/// Canonical atoms of one module image, in image order, without its identity.
///
/// A boot-image directory records this beside each payload so admission can
/// compare the atoms a payload will introduce against the directory's own
/// claim before decoding it. It is deliberately identity-free: two independent
/// images holding the same names compare equal here, while their loci do not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AtomAdmissionPlan {
    atoms: Arc<[Atom]>,
}

impl AtomAdmissionPlan {
    /// Construct a plan, rejecting duplicate canonical names.
    ///
    /// # Errors
    ///
    /// Returns [`RelocatableCodecError::DuplicateAtom`] when two entries share
    /// a canonical name. Image order is the plan's meaning, so a repeat would
    /// make an ordinal ambiguous rather than merely redundant.
    pub fn new(atoms: Vec<Atom>) -> Result<Self, RelocatableCodecError> {
        let mut seen = HashSet::with_capacity(atoms.len());
        for atom in &atoms {
            if !seen.insert(atom.as_str()) {
                return Err(RelocatableCodecError::DuplicateAtom(
                    atom.as_str().to_owned(),
                ));
            }
        }
        Ok(Self {
            atoms: atoms.into(),
        })
    }

    /// The plan carried by one module's portable atom image.
    ///
    /// The image already rejected duplicates and already owns its names, so
    /// this shares that storage rather than copying it.
    #[must_use]
    pub fn for_image(image: &PortableModuleAtomImage) -> Self {
        Self {
            atoms: image.shared_atoms(),
        }
    }

    /// Borrow the canonical atoms in image order.
    pub fn atoms(&self) -> &[Atom] {
        &self.atoms
    }

    /// Number of distinct atoms in the plan.
    pub fn len(&self) -> usize {
        self.atoms.len()
    }

    /// Whether the plan is empty.
    pub fn is_empty(&self) -> bool {
        self.atoms.is_empty()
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

/// One relocatable payload that passed complete symbolic validation.
///
/// Preparation decodes the payload's own portable atom image and constructs a
/// complete module against placeholder BIF handles, so every fallible format
/// and structural check happens without retaining live BIF handles. The
/// supplied resolver may be consulted to prove required MFAs, but preparation
/// mutates no VM owner. The prepared value carries that exact image, its
/// admission plan, and the provenance summary into one binding pass without
/// repeating validation.
pub struct PreparedRelocatableModule<'a> {
    bytes: &'a [u8],
    module_offset: usize,
    atom_image: PortableModuleAtomImage,
    atom_plan: AtomAdmissionPlan,
    loaded: LoadedModuleInfo,
    source_identity: BeamSourceIdentity,
    keep_type_facts: bool,
    limits: RelocatableDecodeLimits,
    local_fun_storage: LocalFunDecodeStorage,
}

impl PreparedRelocatableModule<'_> {
    /// Canonical atom names the payload's own image carries, in image order.
    pub const fn atom_plan(&self) -> &AtomAdmissionPlan {
        &self.atom_plan
    }

    /// Module name, OTP MD5, and compiler-emitted `on_load` identity proved by
    /// the symbolic payload.
    pub const fn loaded_info(&self) -> &LoadedModuleInfo {
        &self.loaded
    }

    /// Bind the already-validated payload's BIF handles into this VM.
    ///
    /// The resulting module retains the exact atom image validation decoded,
    /// so every occurrence keeps the locus preparation proved in range.
    ///
    /// # Errors
    ///
    /// Returns [`RelocatableCodecError::BifBinding`] when a canonical MFA the
    /// payload needs is not registered in this VM. The payload's own shape and
    /// local-fun storage were already validated and reserved by
    /// [`prepare_relocatable_module`], so a failure here is about the target
    /// VM rather than the artifact.
    pub fn bind(self, bifs: &impl BifResolver) -> Result<DreamModule, RelocatableCodecError> {
        self.bind_dyn(bifs)
    }

    fn bind_dyn(self, bifs: &dyn BifResolver) -> Result<DreamModule, RelocatableCodecError> {
        let mut dec = Decoder::new_at_with_local_fun_storage(
            self.bytes,
            self.module_offset,
            self.atom_image,
            bifs,
            self.limits,
            self.local_fun_storage,
        );
        let module = dec.module(self.source_identity, self.keep_type_facts)?;
        debug_assert_eq!(dec.remaining(), 0);
        Ok(module)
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
    /// An encoded field referenced an atom absent from the module's image.
    #[error("atom {0:?} is absent from the module atom image")]
    AtomNotInImage(String),
    /// An encoded occurrence named an ordinal outside the module's image.
    #[error("module atom image ordinal {0} is out of range")]
    AtomOrdinal(u32),
    /// The decoded atom image violates its own construction law.
    #[error("invalid module atom image: {0}")]
    InvalidAtomImage(crate::IrError),
    /// A module field held an atom locus another image minted.
    #[error("atom locus {0} does not belong to this module's atom image")]
    ForeignAtomLocus(u32),
    /// A module field held a term locus another image minted.
    #[error("term locus does not belong to this module's portable term image")]
    ForeignTermLocus,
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
/// The module's own portable atom image is the payload's atom namespace. Every
/// executable atom occurrence must name that image, including atoms nested in
/// ETF roots, so the result names no VM and needs none to decode.
///
/// # Errors
///
/// Returns [`RelocatableCodecError::AtomNotInImage`] when a live BIF handle
/// symbolizes to an MFA the module's image never admitted,
/// [`RelocatableCodecError::BifSymbolization`] when `bifs` cannot give a live
/// BIF handle a canonical MFA, and [`RelocatableCodecError::Etf`] when a
/// literal will not encode. Runtime-generated native process-entry catalogs
/// return [`RelocatableCodecError::InvalidModule`]; their origin is admitted
/// by the original constructor when each VM regenerates its catalog.
pub fn encode_relocatable_module(
    module: &DreamModule,
    bifs: &impl BifSymbolizer,
) -> Result<Vec<u8>, RelocatableCodecError> {
    if module.is_native_process_entry() {
        return Err(RelocatableCodecError::InvalidModule(
            "runtime-generated native process entries must be regenerated".to_owned(),
        ));
    }
    validate_local_fun_module(module)?;
    validate_portable_term_image(module)?;
    let mut enc = Encoder::new(&module.atom_image, &module.literal_image, bifs)?;
    enc.bytes.extend_from_slice(MAGIC);
    enc.u32(RELOCATABLE_IR_SCHEMA_VERSION);
    enc.u32(0);
    enc.atom_image()?;
    enc.u32(module.label_count);
    enc.module(module)?;
    Ok(enc.bytes)
}

fn validate_local_fun_module(module: &DreamModule) -> Result<(), RelocatableCodecError> {
    let rows = module.metadata.local_funs.rows();
    let mut shapes = Vec::new();
    shapes
        .try_reserve_exact(rows.len())
        .map_err(|_| RelocatableCodecError::Storage("local-fun validation shapes"))?;
    reject_duplicate_local_fun_targets(rows, &mut shapes)?;
    if !rows.is_empty() {
        let mut owner_starts = Vec::new();
        owner_starts
            .try_reserve_exact(module.functions.len())
            .map_err(|_| RelocatableCodecError::Storage("local-fun function-owner ranges"))?;
        function_owner_starts(
            module.name,
            &module.functions,
            &module.instructions,
            &module.label_offsets,
            &mut owner_starts,
        )?;
        for (ordinal, row) in rows.iter().enumerate() {
            check_local_fun_row_canonical(
                ordinal,
                row.old_index,
                row.total_arity,
                row.num_free,
                row.callable_arity,
            )?;
            let owner = local_fun_owner(
                &owner_starts,
                module.instructions.len(),
                &module.label_offsets,
                row.fun_label,
            )?;
            if module.functions[owner].name != row.function {
                return Err(RelocatableCodecError::InvalidModule(
                    "local-fun target function does not own its label".to_owned(),
                ));
            }
        }
    }
    validate_make_fun3_declarations(
        module.name,
        &module.instructions,
        &module.metadata.local_funs,
        &mut shapes,
    )
}

/// Reject two `FunT` rows that name one entry label. `scratch` is left empty.
fn reject_duplicate_local_fun_targets(
    rows: &[LocalFunDeclaration],
    scratch: &mut Vec<(u32, u32, u32)>,
) -> Result<(), RelocatableCodecError> {
    scratch.clear();
    scratch.extend(rows.iter().map(|row| (row.fun_label, 0, 0)));
    scratch.sort_unstable();
    let duplicate = scratch.windows(2).any(|rows| rows[0].0 == rows[1].0);
    scratch.clear();
    if duplicate {
        return Err(RelocatableCodecError::InvalidModule(
            "multiple local-fun declarations name one target label".to_owned(),
        ));
    }
    Ok(())
}

/// A `FunT` row's legacy index is its source ordinal and its arities split
/// total = callable + free with a callable arity that fits one byte.
fn check_local_fun_row_canonical(
    ordinal: usize,
    old_index: i32,
    total_arity: u32,
    num_free: u32,
    callable_arity: u32,
) -> Result<(), RelocatableCodecError> {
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
    Ok(())
}

fn local_fun_owner(
    owner_starts: &[usize],
    instruction_count: usize,
    label_offsets: &LabelOffsets,
    fun_label: u32,
) -> Result<usize, RelocatableCodecError> {
    function_owner_for_label(owner_starts, instruction_count, label_offsets, fun_label).ok_or_else(
        || {
            RelocatableCodecError::InvalidModule(
                "local-fun target label has no function owner".to_owned(),
            )
        },
    )
}

/// Every `make_fun3` must name a declared local fun and agree with its
/// canonical rows. `scratch` is overwritten with the declared capture shapes.
fn validate_make_fun3_declarations(
    module_name: ModuleAtomIndex,
    instructions: &[Instruction],
    local_funs: &LocalFunDeclarations,
    scratch: &mut Vec<(u32, u32, u32)>,
) -> Result<(), RelocatableCodecError> {
    scratch.clear();
    scratch.extend(
        local_funs
            .rows()
            .iter()
            .map(|row| (row.index, row.callable_arity, row.num_free)),
    );
    scratch.sort_unstable();
    scratch.dedup();
    for instruction in instructions {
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
        if args.module != module_name
            || args.function != last.function
            || args.fun_label != last.fun_label
            || args.old_index != first.old_index
            || args.old_uniq != first.old_uniq
            || args.env.len() != args.num_free as usize
            || scratch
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

fn validate_portable_term_image(module: &DreamModule) -> Result<(), RelocatableCodecError> {
    let mut image_atoms = HashSet::new();
    image_atoms
        .try_reserve(module.atom_image.len())
        .map_err(|_| RelocatableCodecError::Storage("portable atom closure"))?;
    image_atoms.extend(module.atom_image.iter());

    for (selector, name) in [
        (module.metadata.attributes, "attributes"),
        (module.metadata.compile, "compile info"),
        (module.breakpoint_lines.debug_info(), "debug info"),
    ] {
        let Some(index) = selector else {
            continue;
        };
        if !matches!(
            module.literal_image.get(index),
            Some(crate::PortableModuleTermRef::Etf(_))
        ) {
            return Err(RelocatableCodecError::InvalidModule(format!(
                "module {name} selector does not name an ETF root"
            )));
        }
    }

    let rows = module.metadata.local_funs.rows();
    let mut seen = Vec::new();
    seen.try_reserve_exact(rows.len())
        .map_err(|_| RelocatableCodecError::Storage("portable local-fun validation"))?;
    seen.resize(rows.len(), false);
    let expected_new_uniq = match module.metadata.source_identity {
        BeamSourceIdentity::RawBeam(_) => Some(module.metadata.md5),
        BeamSourceIdentity::Synthetic => None,
    };

    for entry in module.literal_image.iter() {
        let fun = match entry {
            crate::PortableModuleTermRef::Etf(term) => {
                validate_etf_atom_closure(&image_atoms, term)?;
                continue;
            }
            crate::PortableModuleTermRef::LocalFun(fun) => fun,
        };
        require_image_atom(&image_atoms, &fun.module)?;
        require_image_atom(&image_atoms, &fun.function)?;
        let ordinal = usize::try_from(fun.old_index).map_err(|_| {
            RelocatableCodecError::InvalidModule(
                "portable local-fun root has a negative source ordinal".to_owned(),
            )
        })?;
        let Some(row) = rows.get(ordinal) else {
            return Err(RelocatableCodecError::InvalidModule(
                "portable local-fun root names an absent declaration".to_owned(),
            ));
        };
        let Some(row_function) = module.atom(row.function) else {
            return Err(RelocatableCodecError::InvalidModule(
                "local-fun declaration names an absent atom locus".to_owned(),
            ));
        };
        let Some(module_name) = module.atom(module.name) else {
            return Err(RelocatableCodecError::InvalidModule(
                "module name names an absent atom locus".to_owned(),
            ));
        };
        if row.num_free != 0
            || fun.module != *module_name
            || fun.function != *row_function
            || fun.arity != row.callable_arity
            || fun.fun_label != row.fun_label
            || fun.index != row.index
            || fun.old_index != row.old_index
            || fun.old_uniq != row.old_uniq
            || fun.new_uniq != expected_new_uniq
        {
            return Err(RelocatableCodecError::InvalidModule(
                "portable local-fun root disagrees with its exact declaration".to_owned(),
            ));
        }
        if std::mem::replace(&mut seen[ordinal], true) {
            return Err(RelocatableCodecError::InvalidModule(
                "portable local-fun declaration has more than one root".to_owned(),
            ));
        }
    }
    if rows
        .iter()
        .enumerate()
        .any(|(ordinal, row)| (row.num_free == 0) != seen[ordinal])
    {
        return Err(RelocatableCodecError::InvalidModule(
            "portable local-fun roots do not cover exactly the zero-environment declarations"
                .to_owned(),
        ));
    }
    Ok(())
}

fn require_image_atom(
    image_atoms: &HashSet<&Atom>,
    atom: &Atom,
) -> Result<(), RelocatableCodecError> {
    image_atoms
        .contains(atom)
        .then_some(())
        .ok_or_else(|| RelocatableCodecError::AtomNotInImage(atom.as_str().to_owned()))
}

fn validate_etf_atom_closure(
    image_atoms: &HashSet<&Atom>,
    term: &erly_etf::Term,
) -> Result<(), RelocatableCodecError> {
    match term {
        erly_etf::Term::Atom(atom) => require_image_atom(image_atoms, atom)?,
        erly_etf::Term::Tuple(elements) => {
            for element in elements {
                validate_etf_atom_closure(image_atoms, element)?;
            }
        }
        erly_etf::Term::List { elements, tail } => {
            for element in elements {
                validate_etf_atom_closure(image_atoms, element)?;
            }
            validate_etf_atom_closure(image_atoms, tail)?;
        }
        erly_etf::Term::Map(pairs) => {
            for (key, value) in pairs {
                validate_etf_atom_closure(image_atoms, key)?;
                validate_etf_atom_closure(image_atoms, value)?;
            }
        }
        erly_etf::Term::Export(export) => {
            require_image_atom(image_atoms, &export.module)?;
            require_image_atom(image_atoms, &export.function)?;
        }
        erly_etf::Term::NativeRecord(record) => {
            require_image_atom(image_atoms, &record.module)?;
            require_image_atom(image_atoms, &record.name)?;
            for (field, value) in &record.fields {
                require_image_atom(image_atoms, field)?;
                validate_etf_atom_closure(image_atoms, value)?;
            }
        }
        erly_etf::Term::NewFun(fun) => {
            require_image_atom(image_atoms, &fun.module)?;
            require_image_atom(image_atoms, fun.pid.node())?;
            for value in &fun.free_vars {
                validate_etf_atom_closure(image_atoms, value)?;
            }
        }
        erly_etf::Term::Pid(pid) => require_image_atom(image_atoms, pid.node())?,
        erly_etf::Term::Port(port) => require_image_atom(image_atoms, port.node())?,
        erly_etf::Term::Reference(reference) => {
            require_image_atom(image_atoms, reference.node())?;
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

/// Validate one relocatable module without a destination atom table or VM-owner
/// mutation.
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
/// the decoded module fails structural validation. Preparation may consult the
/// read-only live BIF registry to prove required MFAs, but it retains no live
/// handles and mutates no VM owner. Structural failures are artifact-retry
/// signals; storage failure is a host-resource fallback, not payload
/// corruption.
pub fn prepare_relocatable_module<'a>(
    bytes: &'a [u8],
    bifs: &impl BifResolver,
    source_identity: BeamSourceIdentity,
    keep_type_facts: bool,
    limits: RelocatableDecodeLimits,
) -> Result<PreparedRelocatableModule<'a>, RelocatableCodecError> {
    prepare_relocatable_module_dyn(bytes, bifs, source_identity, keep_type_facts, limits)
}

fn prepare_relocatable_module_dyn<'a>(
    bytes: &'a [u8],
    bifs: &dyn BifResolver,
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
    // Validate the complete payload without retaining live BIF handles. This
    // first pass decodes the module's own atom image and structurally validates
    // a module against it, including ETF atoms, instruction tags, label
    // references, and the absence of trailing bytes. It may consult the
    // supplied resolver to prove required MFAs, but its BifRef values are
    // deliberately local placeholders.
    let validation_bifs = ValidationBifResolver(bifs);
    let mut validation = Decoder::new(bytes, &validation_bifs, limits);
    let atom_image = validation.header_and_atom_image()?;
    let atom_plan = AtomAdmissionPlan::for_image(&atom_image);
    let module_offset = validation.pos;
    let symbolic_module = validation.module(source_identity, keep_type_facts)?;
    if validation.remaining() != 0 {
        return Err(RelocatableCodecError::TrailingBytes(validation.remaining()));
    }
    let loaded = symbolic_module.loaded_info();
    let (rows, canonical) = symbolic_module.metadata.local_funs.into_storage();
    let mut local_fun_storage = LocalFunDecodeStorage {
        rows,
        canonical,
        capture_shapes: std::mem::take(&mut validation.local_fun.capture_shapes),
        owner_starts: std::mem::take(&mut validation.local_fun.owner_starts),
    };
    let local_fun_count = local_fun_storage.rows.len();
    if local_fun_storage.capture_shapes.capacity() < local_fun_count {
        local_fun_storage
            .capture_shapes
            .try_reserve_exact(local_fun_count - local_fun_storage.capture_shapes.len())
            .map_err(|_| RelocatableCodecError::Storage("local-fun capture shapes"))?;
    }
    local_fun_storage.clear();

    Ok(PreparedRelocatableModule {
        bytes,
        module_offset,
        atom_image,
        atom_plan,
        loaded,
        source_identity,
        keep_type_facts,
        limits,
        local_fun_storage,
    })
}

/// Decode and bind one relocatable module through the prepared boundary.
///
/// # Errors
///
/// Returns whatever [`prepare_relocatable_module`] or
/// [`PreparedRelocatableModule::bind`] returns. Binding only resolves portable
/// BIF MFAs and does not mutate atom state, so callers may fall back to the
/// selected raw BEAM on either kind of failure.
pub fn decode_relocatable_module(
    bytes: &[u8],
    bifs: &impl BifResolver,
    source_identity: BeamSourceIdentity,
    keep_type_facts: bool,
    limits: RelocatableDecodeLimits,
) -> Result<DreamModule, RelocatableCodecError> {
    prepare_relocatable_module_dyn(bytes, bifs, source_identity, keep_type_facts, limits)?
        .bind_dyn(bifs)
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
    module: ModuleAtomIndex,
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
                *owner_module == module && function == &expected.name && arity == &expected.arity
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
            Instruction::Line { .. } | Instruction::DebugLine { .. } => {}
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
                Instruction::Label { .. }
                    | Instruction::Line { .. }
                    | Instruction::DebugLine { .. }
                    | Instruction::FuncInfo { .. }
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
                let name = module.atom(function.name).ok_or_else(|| {
                    RelocatableCodecError::InvalidModule(
                        "function name names an absent atom locus".to_owned(),
                    )
                })?;
                return Err(RelocatableCodecError::InvalidModule(format!(
                    "nif_start intercept arity {} disagrees with containing function {}/{}",
                    arity, name, function.arity,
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

struct ValidationBifResolver<'a>(&'a dyn BifResolver);

impl BifResolver for ValidationBifResolver<'_> {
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

impl<'a> Decoder<'a> {
    fn header_and_atom_image(&mut self) -> Result<PortableModuleAtomImage, RelocatableCodecError> {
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
        let image = self.atom_image()?;
        self.atom_image = Some(image.clone());
        self.label_count = self.u32()?;
        Ok(image)
    }
}

struct Encoder<'a, B> {
    bytes: Vec<u8>,
    image: &'a PortableModuleAtomImage,
    term_image: &'a PortableModuleTermImage,
    atom_ids: HashMap<&'a Atom, u32>,
    bifs: &'a B,
}

impl<'a, B: BifSymbolizer> Encoder<'a, B> {
    fn new(
        image: &'a PortableModuleAtomImage,
        term_image: &'a PortableModuleTermImage,
        bifs: &'a B,
    ) -> Result<Self, RelocatableCodecError> {
        // An occurrence writes its own ordinal, so this map exists only for the
        // reverse direction: a symbolized BIF MFA arrives as canonical atoms
        // and has to find the loci the module already admitted for it.
        let mut atom_ids = HashMap::with_capacity(image.len());
        for (id, atom) in image.iter().enumerate() {
            let id = u32::try_from(id).map_err(|_| RelocatableCodecError::HostSize("atom id"))?;
            if atom_ids.insert(atom, id).is_some() {
                return Err(RelocatableCodecError::DuplicateAtom(
                    atom.as_str().to_owned(),
                ));
            }
        }
        Ok(Self {
            bytes: Vec::new(),
            image,
            term_image,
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

    fn atom_image(&mut self) -> Result<(), RelocatableCodecError> {
        let image = self.image;
        self.count(image.len())?;
        for atom in image.iter() {
            self.string(atom.as_str())?;
        }
        Ok(())
    }

    fn atom(&mut self, atom: ModuleAtomIndex) -> Result<(), RelocatableCodecError> {
        // An occurrence is written as its own ordinal, so a locus belonging to
        // some other image would serialize as a plausible entry of this one.
        if self.image.get(atom).is_none() {
            return Err(RelocatableCodecError::ForeignAtomLocus(atom.ordinal()));
        }
        self.u32(atom.ordinal());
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
            .ok_or_else(|| RelocatableCodecError::AtomNotInImage(atom.as_str().to_owned()))?;
        self.u32(id);
        Ok(())
    }

    fn etf_term(&mut self, term: &erly_etf::Term) -> Result<(), RelocatableCodecError> {
        let length_pos = self.bytes.len();
        self.u64(0);
        let start_pos = self.bytes.len();
        self.bytes.push(131);
        erly_etf::encode_term(term, &mut self.bytes);
        let payload_len = self.bytes.len() - start_pos;
        let count = u64::try_from(payload_len)
            .map_err(|_| RelocatableCodecError::HostSize("etf payload"))?;
        self.bytes[length_pos..length_pos + 8].copy_from_slice(&count.to_le_bytes());
        Ok(())
    }

    fn module_term_index(&mut self, index: ModuleTermIndex) -> Result<(), RelocatableCodecError> {
        if self.term_image.get(index).is_none() {
            return Err(RelocatableCodecError::ForeignTermLocus);
        }
        self.u32(index.ordinal());
        Ok(())
    }

    fn module_value(&mut self, value: &ModuleValue) -> Result<(), RelocatableCodecError> {
        match value {
            ModuleValue::Small(value) => {
                self.u8(0);
                self.i64(*value);
            }
            ModuleValue::Atom(atom) => {
                self.u8(1);
                self.atom(*atom)?;
            }
            ModuleValue::Nil => self.u8(2),
            ModuleValue::Image(index) => {
                self.u8(3);
                self.module_term_index(*index)?;
            }
        }
        Ok(())
    }

    fn optional_module_value(
        &mut self,
        value: Option<&ModuleValue>,
    ) -> Result<(), RelocatableCodecError> {
        self.bool(value.is_some());
        if let Some(value) = value {
            self.module_value(value)?;
        }
        Ok(())
    }

    fn optional_module_term_index(
        &mut self,
        index: Option<ModuleTermIndex>,
    ) -> Result<(), RelocatableCodecError> {
        self.bool(index.is_some());
        if let Some(index) = index {
            self.module_term_index(index)?;
        }
        Ok(())
    }

    fn portable_term_image(
        &mut self,
        image: &PortableModuleTermImage,
    ) -> Result<(), RelocatableCodecError> {
        self.count(image.source_literals.len())?;
        for term in image.source_literals.iter() {
            self.etf_term(term)?;
        }
        self.count(image.appended.len())?;
        for entry in &image.appended {
            match entry {
                PortableModuleTerm::Etf(term) => {
                    self.u8(0);
                    self.etf_term(term)?;
                }
                PortableModuleTerm::LocalFun(local_fun) => {
                    self.u8(1);
                    self.atom_name(&local_fun.module)?;
                    self.atom_name(&local_fun.function)?;
                    self.u32(local_fun.arity);
                    self.u32(local_fun.fun_label);
                    self.u32(local_fun.index);
                    self.i32(local_fun.old_index);
                    self.u32(local_fun.old_uniq);
                    self.bool(local_fun.new_uniq.is_some());
                    if let Some(new_uniq) = local_fun.new_uniq {
                        self.bytes.extend_from_slice(&new_uniq);
                    }
                }
            }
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
                self.module_value(term)?;
            }
            Operand::Register(register) => {
                self.u8(1);
                self.register(*register);
            }
        }
        Ok(())
    }

    fn ext_func(&mut self, ext: &ExtFunc) -> Result<(), RelocatableCodecError> {
        self.atom(ext.module)?;
        self.atom(ext.function)?;
        self.u32(ext.arity);
        Ok(())
    }

    fn module(&mut self, module: &DreamModule) -> Result<(), RelocatableCodecError> {
        validate_nif_start_layout(module)?;
        self.atom(module.name)?;
        self.count(module.functions.len())?;
        for function in &module.functions {
            self.atom(function.name)?;
            self.u32(function.arity);
            self.label(function.entry);
        }

        self.portable_term_image(&module.literal_image)?;

        self.count(module.instructions.len())?;
        for instruction in &module.instructions {
            self.instruction(instruction)?;
        }

        self.count(module.metadata.exports.len())?;
        for (name, arity) in &module.metadata.exports {
            self.atom(*name)?;
            self.u32(*arity);
        }
        self.count(module.imports.len())?;
        for (import_module, function, arity) in &module.imports {
            self.atom(*import_module)?;
            self.atom(*function)?;
            self.u32(*arity);
        }
        self.optional_module_term_index(module.metadata.attributes)?;
        self.optional_module_term_index(module.metadata.compile)?;
        self.bytes.extend_from_slice(&module.metadata.md5);
        self.count(module.metadata.local_funs.rows().len())?;
        for row in module.metadata.local_funs.rows() {
            self.atom(row.declared_function)?;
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

        self.count(module.breakpoint_lines.entries.len())?;
        for (function, line) in module.breakpoint_lines.entries() {
            self.u32(function);
            self.u32(line);
        }
        self.optional_module_term_index(module.breakpoint_lines.debug_info)?;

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
            self.atom(record.name)?;
            self.bool(record.is_exported);
            self.count(record.fields.len())?;
            for field in &record.fields {
                self.atom(field.name)?;
                self.optional_module_value(field.default.as_ref())?;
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
                self.atom(*module)?;
                self.atom(*function)?;
                self.u32(*arity);
            }
            Instruction::Label { n } => {
                self.u32(2);
                self.u32(*n);
            }
            Instruction::DebugLine { index, live } => {
                self.u32(131);
                self.u32(*index);
                self.u32(*live);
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
                    self.module_value(term)?;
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
                self.atom(*tag)?;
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
                self.atom(args.module)?;
                self.atom(args.function)?;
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

struct Decoder<'a> {
    bytes: &'a [u8],
    pos: usize,
    bifs: &'a dyn BifResolver,
    limits: RelocatableDecodeLimits,
    atom_image: Option<PortableModuleAtomImage>,
    /// Label count declared by the source `Code` header; read after the atom
    /// image and bounds every label definition.
    label_count: u32,
    module_term_image: Option<(PortableTermImageId, usize)>,
    local_fun: LocalFunDecodeStorage,
}

/// Buffers the decoder fills while reading `FunT` rows. Preparation sizes them
/// during validation and hands them to the binding pass so it does not
/// allocate again.
#[derive(Default)]
struct LocalFunDecodeStorage {
    rows: Vec<LocalFunDeclaration>,
    canonical: Vec<CanonicalLocalFunProjection>,
    capture_shapes: Vec<(u32, u32, u32)>,
    owner_starts: Vec<usize>,
}

impl LocalFunDecodeStorage {
    fn reserve(count: usize, function_count: usize) -> Result<Self, RelocatableCodecError> {
        let mut storage = Self::default();
        storage
            .rows
            .try_reserve_exact(count)
            .map_err(|_| RelocatableCodecError::Storage("local-fun declarations"))?;
        storage
            .canonical
            .try_reserve_exact(count)
            .map_err(|_| RelocatableCodecError::Storage("local-fun canonical projection"))?;
        storage
            .capture_shapes
            .try_reserve_exact(count)
            .map_err(|_| RelocatableCodecError::Storage("local-fun capture shapes"))?;
        storage
            .owner_starts
            .try_reserve_exact(function_count)
            .map_err(|_| RelocatableCodecError::Storage("local-fun function-owner ranges"))?;
        Ok(storage)
    }

    /// Reserve for `count` rows over `function_count` functions unless the
    /// buffers already hold that much (the prepared, bind-time case).
    fn ensure_capacity(
        &mut self,
        count: usize,
        function_count: usize,
    ) -> Result<(), RelocatableCodecError> {
        if count != 0
            && (self.rows.capacity() < count
                || self.canonical.capacity() < count
                || self.capture_shapes.capacity() < count
                || self.owner_starts.capacity() < function_count)
        {
            *self = Self::reserve(count, function_count)?;
        }
        Ok(())
    }

    fn clear(&mut self) {
        self.rows.clear();
        self.canonical.clear();
        self.capture_shapes.clear();
        self.owner_starts.clear();
    }
}

impl<'a> Decoder<'a> {
    fn new(bytes: &'a [u8], bifs: &'a dyn BifResolver, limits: RelocatableDecodeLimits) -> Self {
        Self {
            bytes,
            pos: 0,
            bifs,
            limits,
            atom_image: None,
            label_count: 0,
            module_term_image: None,
            local_fun: LocalFunDecodeStorage::default(),
        }
    }

    fn new_at_with_local_fun_storage(
        bytes: &'a [u8],
        pos: usize,
        atom_image: PortableModuleAtomImage,
        bifs: &'a dyn BifResolver,
        limits: RelocatableDecodeLimits,
        local_fun_storage: LocalFunDecodeStorage,
    ) -> Self {
        Self {
            bytes,
            pos,
            bifs,
            limits,
            atom_image: Some(atom_image),
            // The header word just before `pos`, already validated by preparation.
            label_count: pos
                .checked_sub(4)
                .and_then(|start| bytes.get(start..pos))
                .and_then(|word| <[u8; 4]>::try_from(word).ok())
                .map_or(0, u32::from_le_bytes),
            module_term_image: None,
            local_fun: local_fun_storage,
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

    fn borrowed_string(&mut self, what: &'static str) -> Result<&'a str, RelocatableCodecError> {
        let bytes = self.raw_bytes(what, self.limits.max_string_bytes)?;
        std::str::from_utf8(bytes).map_err(|_| RelocatableCodecError::InvalidUtf8(what))
    }

    fn atom_image(&mut self) -> Result<PortableModuleAtomImage, RelocatableCodecError> {
        let count = self.bounded_count("atom count", self.limits.max_atoms)?;
        let mut atoms = Vec::with_capacity(count);
        for _ in 0..count {
            let name = self.borrowed_string("atom name")?;
            let atom =
                Atom::from_utf8(name.as_bytes()).map_err(|_| RelocatableCodecError::InvalidAtom)?;
            atoms.push(atom);
        }
        PortableModuleAtomImage::new(atoms).map_err(|error| match error {
            crate::IrError::DuplicateModuleAtom(name) => RelocatableCodecError::DuplicateAtom(name),
            other => RelocatableCodecError::InvalidAtomImage(other),
        })
    }

    fn atom(&mut self) -> Result<ModuleAtomIndex, RelocatableCodecError> {
        let id = self.u32()?;
        self.atom_image
            .as_ref()
            .and_then(|image| image.locus_at(id))
            .ok_or(RelocatableCodecError::AtomOrdinal(id))
    }

    fn atom_value(&mut self) -> Result<Atom, RelocatableCodecError> {
        let locus = self.atom()?;
        Ok(self.resolved(locus).clone())
    }

    /// Resolve a locus this decoder's own image minted.
    ///
    /// Every caller obtained the locus from [`Self::atom`], which bounds-checks
    /// against that image, so an absent entry is a broken decoder invariant.
    fn resolved(&self, locus: ModuleAtomIndex) -> &Atom {
        self.own_atom_image()
            .get(locus)
            .expect("a locus this image minted resolves in it")
    }

    /// The payload's atom image.
    ///
    /// The header is always decoded before the module body, or the image is
    /// supplied by the prepared payload, so an absent image is a broken
    /// decoder sequence rather than a malformed artifact.
    fn own_atom_image(&self) -> &PortableModuleAtomImage {
        self.atom_image
            .as_ref()
            .expect("the payload's atom image is decoded before its module")
    }

    fn bif(&mut self) -> Result<BifRef, RelocatableCodecError> {
        let module_locus = self.atom()?;
        let function_locus = self.atom()?;
        let arity = self.u32()?;
        let module = self.resolved(module_locus);
        let function = self.resolved(function_locus);
        self.bifs
            .resolve_bif(module, function, arity)
            .ok_or_else(|| {
                RelocatableCodecError::BifBinding(Mfa::new(module.clone(), function.clone(), arity))
            })
    }

    fn etf_term(&mut self) -> Result<erly_etf::Term, RelocatableCodecError> {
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
        Ok(etf)
    }

    fn module_term_index(&mut self) -> Result<ModuleTermIndex, RelocatableCodecError> {
        let ordinal = self.u32()?;
        let (image, image_len) = self.module_term_image.ok_or_else(|| {
            RelocatableCodecError::InvalidModule(
                "portable term index decoded before its image".to_owned(),
            )
        })?;
        if ordinal as usize >= image_len {
            return Err(RelocatableCodecError::InvalidModule(format!(
                "portable term index {ordinal} is outside {image_len} image entries"
            )));
        }
        Ok(ModuleTermIndex { image, ordinal })
    }

    fn module_value(&mut self) -> Result<ModuleValue, RelocatableCodecError> {
        match self.u8()? {
            0 => Ok(ModuleValue::Small(self.i64()?)),
            1 => Ok(ModuleValue::Atom(self.atom()?)),
            2 => Ok(ModuleValue::Nil),
            3 => Ok(ModuleValue::Image(self.module_term_index()?)),
            tag => Err(RelocatableCodecError::UnknownTag {
                kind: "module value",
                tag: u32::from(tag),
            }),
        }
    }

    fn optional_module_value(&mut self) -> Result<Option<ModuleValue>, RelocatableCodecError> {
        self.bool()?.then(|| self.module_value()).transpose()
    }

    fn optional_module_term_index(
        &mut self,
    ) -> Result<Option<ModuleTermIndex>, RelocatableCodecError> {
        self.bool()?.then(|| self.module_term_index()).transpose()
    }

    fn portable_term_image(&mut self) -> Result<PortableModuleTermImage, RelocatableCodecError> {
        let source_count =
            self.bounded_count("source literal count", self.limits.max_collection_entries)?;
        let mut source_literals = Vec::with_capacity(source_count);
        for _ in 0..source_count {
            source_literals.push(self.etf_term()?);
        }
        let appended_count =
            self.bounded_count("appended term count", self.limits.max_collection_entries)?;
        let image_len =
            source_count
                .checked_add(appended_count)
                .ok_or(RelocatableCodecError::HostSize(
                    "portable module term image count",
                ))?;
        if image_len > u32::MAX as usize + 1 {
            return Err(RelocatableCodecError::Limit {
                what: "portable module term image count",
                actual: image_len as u64,
                limit: u32::MAX as usize + 1,
            });
        }
        let image = PortableTermImageId::mint();
        self.module_term_image = Some((image, image_len));
        let mut appended = Vec::with_capacity(appended_count);
        for _ in 0..appended_count {
            let entry = match self.u8()? {
                0 => PortableModuleTerm::Etf(self.etf_term()?),
                1 => {
                    let module = self.atom_value()?;
                    let function = self.atom_value()?;
                    let arity = self.u32()?;
                    let fun_label = self.u32()?;
                    let index = self.u32()?;
                    let old_index = self.i32()?;
                    let old_uniq = self.u32()?;
                    let new_uniq = if self.bool()? {
                        let mut digest = [0; 16];
                        digest.copy_from_slice(self.take(16)?);
                        Some(digest)
                    } else {
                        None
                    };
                    PortableModuleTerm::LocalFun(PortableLocalFun {
                        module,
                        function,
                        arity,
                        fun_label,
                        index,
                        old_index,
                        old_uniq,
                        new_uniq,
                    })
                }
                tag => {
                    return Err(RelocatableCodecError::UnknownTag {
                        kind: "portable module term",
                        tag: u32::from(tag),
                    });
                }
            };
            appended.push(entry);
        }
        Ok(PortableModuleTermImage::from_parts_with_id(
            image,
            dreamvm_loader::PortableModuleLiteralImage::new(source_literals),
            appended,
        ))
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
            0 => Ok(Operand::Literal(Box::new(self.module_value()?))),
            1 => Ok(Operand::Register(self.register()?)),
            tag => Err(RelocatableCodecError::UnknownTag {
                kind: "operand",
                tag: u32::from(tag),
            }),
        }
    }

    fn ext_func(&mut self) -> Result<ExtFunc, RelocatableCodecError> {
        let module_locus = self.atom()?;
        let function_locus = self.atom()?;
        let arity = self.u32()?;
        let module = self.resolved(module_locus);
        let function = self.resolved(function_locus);
        let mut ext = ExtFunc::new(module_locus, function_locus, arity);
        if let Some(bif) = self.bifs.resolve_static_bif(module, function, arity) {
            ext.set_bif_ref(bif);
        } else if let Some(index) = self.bifs.resolve_process_bif_index(module, function, arity) {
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
        let label_count = self.label_count;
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

        let literal_image = self.portable_term_image()?;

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
        let attributes = self.optional_module_term_index()?;
        let compile = self.optional_module_term_index()?;
        let mut md5 = [0; 16];
        md5.copy_from_slice(self.take(16)?);
        let local_fun_count = self.bounded_count(
            "local-fun declaration count",
            self.limits.max_collection_entries,
        )?;
        self.local_fun
            .ensure_capacity(local_fun_count, functions.len())?;
        let mut local_fun_rows = std::mem::take(&mut self.local_fun.rows);
        for ordinal in 0..local_fun_count {
            let declared_function = self.atom()?;
            let total_arity = self.u32()?;
            let callable_arity = self.u32()?;
            let fun_label = self.u32()?;
            let index = self.u32()?;
            let old_index = self.i32()?;
            let num_free = self.u32()?;
            let old_uniq = self.u32()?;
            check_local_fun_row_canonical(
                ordinal,
                old_index,
                total_arity,
                num_free,
                callable_arity,
            )?;
            local_fun_rows.push(LocalFunDeclaration {
                declared_function,
                function: declared_function,
                total_arity,
                callable_arity,
                fun_label,
                index,
                old_index,
                num_free,
                old_uniq,
            });
        }
        reject_duplicate_local_fun_targets(&local_fun_rows, &mut self.local_fun.capture_shapes)?;

        let file_count =
            self.bounded_count("line file count", self.limits.max_collection_entries)?;
        let mut files = Vec::with_capacity(file_count);
        let mut seen_files = HashSet::with_capacity(file_count);
        for _ in 0..file_count {
            let file = self.borrowed_string("line file")?;
            if !seen_files.insert(file) {
                return Err(RelocatableCodecError::InvalidModule(
                    "duplicate line-map file".to_owned(),
                ));
            }
            files.push(file.to_owned());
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
        breakpoint_lines.set_debug_info(self.optional_module_term_index()?);

        let fact_count =
            self.bounded_count("type fact count", self.limits.max_collection_entries)?;
        let mut operand_type_facts = OperandTypeFacts::default();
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
                if !seen.insert(field_name) {
                    return Err(RelocatableCodecError::InvalidModule(
                        "duplicate native-record field".to_owned(),
                    ));
                }
                fields.push(RecordFieldDef {
                    name: field_name,
                    default: self.optional_module_value()?,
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
        for (ip, instruction) in instructions.iter().enumerate() {
            if let Instruction::Label { n } = instruction {
                if *n == 0 || *n >= label_count {
                    return Err(RelocatableCodecError::InvalidModule(format!(
                        "label {n} is outside the declared label count {label_count}"
                    )));
                }
                if label_offsets.contains_key(&Label(*n)) {
                    return Err(RelocatableCodecError::InvalidModule(format!(
                        "duplicate label {n}"
                    )));
                }
                label_offsets.insert(Label(*n), ip);
            }
        }
        if !local_fun_rows.is_empty() {
            function_owner_starts(
                name,
                &functions,
                &instructions,
                &label_offsets,
                &mut self.local_fun.owner_starts,
            )?;
            for row in &mut local_fun_rows {
                if !label_offsets.contains_key(&Label(row.fun_label)) {
                    return Err(RelocatableCodecError::InvalidModule(format!(
                        "local-fun target label {} is absent",
                        row.fun_label
                    )));
                }
                let owner = local_fun_owner(
                    &self.local_fun.owner_starts,
                    instructions.len(),
                    &label_offsets,
                    row.fun_label,
                )?;
                row.function = functions[owner].name;
            }
        }
        let canonical_storage = std::mem::take(&mut self.local_fun.canonical);
        let local_funs = LocalFunDeclarations::from_validated_rows_with_storage(
            local_fun_rows,
            canonical_storage,
        );
        validate_make_fun3_declarations(
            name,
            &instructions,
            &local_funs,
            &mut self.local_fun.capture_shapes,
        )?;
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
                let module_name = self.resolved(name);
                let function_name = self.resolved(function.name);
                instructions[body] = match self.bifs.resolve_nif_intercept(
                    module_name,
                    function_name,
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

        crate::module::bind_call_imports(&mut instructions);
        let module = DreamModule {
            atom_image: self.own_atom_image().clone(),
            name,
            imports,
            functions,
            instructions,
            literal_image,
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
            native_process_entry: false,
            function_index: std::sync::OnceLock::new(),
            select_val_index_slots,
            select_val_indices,
            label_count,
            exported_function_index: std::sync::OnceLock::new(),
            entry_ip_index: std::sync::OnceLock::new(),
            jit_skip: std::sync::OnceLock::new(),
            records,
            coverage_table: crate::ModuleCoverageTable::default(),
        };
        validate_portable_term_image(&module)?;
        Ok(module)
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
                    .map(|_| Ok((self.module_value()?, self.label()?)))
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
            131 => Instruction::DebugLine {
                index: self.u32()?,
                live: self.u32()?,
            },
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

    fn atom(name: &str) -> Atom {
        Atom::from_utf8(name.as_bytes()).expect("valid test atom")
    }

    fn test_atom_image() -> PortableModuleAtomImage {
        static IMAGE: std::sync::OnceLock<PortableModuleAtomImage> = std::sync::OnceLock::new();
        IMAGE
            .get_or_init(|| {
                PortableModuleAtomImage::new(
                    [
                        "sample",
                        "run",
                        "declared",
                        "next",
                        "erlang",
                        "spawn_link",
                        "+",
                    ]
                    .into_iter()
                    .map(atom)
                    .collect(),
                )
                .unwrap()
            })
            .clone()
    }

    fn indexed(name: &str, _index: u32) -> ModuleAtomIndex {
        test_atom_image().locus_of(&atom(name)).unwrap()
    }

    fn simple_module() -> DreamModule {
        let instructions = vec![Instruction::Label { n: 1 }, Instruction::Return];
        let mut label_offsets = LabelOffsets::new();
        label_offsets.insert(Label(1), 0);
        let (select_val_index_slots, select_val_indices) =
            crate::build_select_val_indices(&instructions);
        DreamModule {
            atom_image: test_atom_image(),
            name: indexed("sample", 0),
            imports: Vec::new(),
            functions: vec![FunctionIr {
                name: indexed("run", 1),
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            literal_image: PortableModuleTermImage::empty(),
            label_count: 2,
            label_offsets,
            metadata: ModuleMetadata::default(),
            line_map: LineMap::default(),
            breakpoint_lines: BreakpointLineTable::default(),
            operand_type_facts: OperandTypeFacts::default(),
            lowering_provenance: LoweringProvenance::default(),
            native_process_entry: false,
            function_index: std::sync::OnceLock::new(),
            select_val_index_slots,
            select_val_indices,
            exported_function_index: std::sync::OnceLock::new(),
            entry_ip_index: std::sync::OnceLock::new(),
            jit_skip: std::sync::OnceLock::new(),
            records: Vec::new(),
            coverage_table: crate::ModuleCoverageTable::default(),
        }
    }

    fn encoded_simple() -> (Vec<u8>, AtomAdmissionPlan) {
        let module = simple_module();
        let plan = AtomAdmissionPlan::for_image(&module.atom_image);
        let bytes = encode_relocatable_module(&module, &NoBifs).unwrap();
        (bytes, plan)
    }

    #[test]
    fn native_process_entry_origin_cannot_be_lost_through_encoding() {
        let module = atom("native_entry_origin");
        let entry = DreamModule::native_entry_module(
            &module,
            vec![Mfa::new(module.clone(), atom("target"), 0)],
        )
        .unwrap();
        assert!(matches!(
            encode_relocatable_module(&entry, &NoBifs),
            Err(RelocatableCodecError::InvalidModule(message))
                if message == "runtime-generated native process entries must be regenerated"
        ));
        assert!(encode_relocatable_module(&simple_module(), &NoBifs).is_ok());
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
        module.label_count = 3;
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
        let canonical = LocalFunDecodeStorage::reserve(1, 1).unwrap().canonical;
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
        module.label_count = 4;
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
        let canonical = LocalFunDecodeStorage::reserve(2, 1).unwrap().canonical;
        module.metadata.local_funs =
            LocalFunDeclarations::from_validated_rows_with_storage(rows, canonical);
        module
    }

    fn module_offset(bytes: &[u8]) -> usize {
        let mut cursor = Decoder::new(bytes, &NoBifs, RelocatableDecodeLimits::default());
        cursor.header_and_atom_image().unwrap();
        cursor.pos
    }

    #[test]
    fn debug_line_codec_preserves_location_and_live_register_extent() {
        let image = test_atom_image();
        let terms = PortableModuleTermImage::empty();
        let mut encoder = Encoder::new(&image, &terms, &NoBifs).unwrap();
        encoder
            .instruction(&Instruction::DebugLine { index: 37, live: 5 })
            .unwrap();
        let mut decoder = Decoder::new(&encoder.bytes, &NoBifs, RelocatableDecodeLimits::default());
        assert!(matches!(
            decoder.instruction().unwrap(),
            Instruction::DebugLine { index: 37, live: 5 }
        ));
        assert_eq!(decoder.pos, encoder.bytes.len());
    }

    #[test]
    fn valid_payload_retains_its_atom_plan_after_validation() {
        let (bytes, plan) = encoded_simple();
        let prepared = prepare_relocatable_module(
            &bytes,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert_eq!(prepared.atom_plan(), &plan);
        let decoded = prepared.bind(&NoBifs).unwrap();

        assert_eq!(decoded.instructions, simple_module().instructions);
    }

    /// A payload is as untrusted as a `.beam`: a label at or past its declared
    /// count (including one sized to exhaust memory in the dense table) is a
    /// typed rejection, not an allocation.
    #[test]
    fn labels_outside_the_declared_count_are_rejected_before_the_table_is_built() {
        for label in [0, 1, u32::MAX] {
            let mut module = simple_module();
            module.label_count = 1;
            module
                .instructions
                .insert(1, Instruction::Label { n: label });
            let bytes = encode_relocatable_module(&module, &NoBifs).unwrap();
            let error = prepare_relocatable_module(
                &bytes,
                &NoBifs,
                BeamSourceIdentity::Synthetic,
                true,
                RelocatableDecodeLimits::default(),
            )
            .err()
            .unwrap_or_else(|| panic!("label {label} must be rejected"));
            assert!(
                matches!(error, RelocatableCodecError::InvalidModule(_)),
                "label {label} reported {error:?}"
            );
        }
    }

    #[test]
    fn prepared_local_fun_storage_rebinds_one_live_row_without_symbolic_aliases() {
        let module = one_local_fun_module();
        assert!(
            module.resolve_wire_lambda(37, 0, [0; 16]).is_none(),
            "synthetic provenance must not wire-resolve an identical zero digest"
        );
        let bytes = encode_relocatable_module(&module, &NoBifs).unwrap();
        let decoded = prepare_relocatable_module(
            &bytes,
            &NoBifs,
            BeamSourceIdentity::RawBeam(dreamvm_loader::RawBeamSha256::new([7; 32])),
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap()
        .bind(&NoBifs)
        .unwrap();

        assert_eq!(decoded.metadata.local_funs.rows().len(), 1);
        let resolution = decoded.resolve_wire_lambda(37, 0, [0; 16]).unwrap();
        assert_eq!(decoded.atom(resolution.function).unwrap().as_str(), "run");
        assert_eq!(resolution.fun_label, 2);
        assert_eq!(resolution.old_index, 0);
        assert_eq!(resolution.old_uniq, 11);
        assert!(decoded.resolve_wire_lambda(37, 0, [1; 16]).is_none());
        assert!(decoded.resolve_wire_lambda(38, 0, [0; 16]).is_none());
        assert!(decoded.resolve_wire_lambda(37, 1, [0; 16]).is_none());
    }

    #[test]
    fn local_fun_capacity_overflow_is_storage_not_artifact_corruption() {
        assert!(matches!(
            LocalFunDecodeStorage::reserve(usize::MAX, 0).map(|_| ()),
            Err(RelocatableCodecError::Storage("local-fun declarations"))
        ));
    }

    #[test]
    fn duplicate_local_fun_target_is_rejected_by_encoder_and_symbolic_prepare() {
        let mut duplicate = two_local_fun_module();
        duplicate.metadata.local_funs.rows[1].fun_label = 2;
        assert!(matches!(
            encode_relocatable_module(&duplicate, &NoBifs),
            Err(RelocatableCodecError::InvalidModule(message))
                if message == "multiple local-fun declarations name one target label"
        ));

        let mut bytes = encode_relocatable_module(&two_local_fun_module(), &NoBifs).unwrap();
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
        assert!(matches!(
            decode_relocatable_module(
                &bytes,
                &NoBifs,
                BeamSourceIdentity::Synthetic,
                true,
                RelocatableDecodeLimits::default(),
            ),
            Err(RelocatableCodecError::InvalidModule(message))
                if message == "multiple local-fun declarations name one target label"
        ));
    }

    #[test]
    fn non_canonical_local_fun_rows_name_the_violated_rule_on_encode() {
        let mut misordered = two_local_fun_module();
        misordered.metadata.local_funs.rows[1].old_index = 7;
        assert!(matches!(
            encode_relocatable_module(&misordered, &NoBifs),
            Err(RelocatableCodecError::InvalidModule(message))
                if message == "local-fun old_index does not equal source order"
        ));

        let mut mis_arity = two_local_fun_module();
        mis_arity.metadata.local_funs.rows[1].callable_arity += 1;
        assert!(matches!(
            encode_relocatable_module(&mis_arity, &NoBifs),
            Err(RelocatableCodecError::InvalidModule(message))
                if message == "local-fun callable arity is not canonical"
        ));
    }

    #[test]
    fn function_owner_ranges_include_pre_func_info_labels_and_reject_stale_preludes() {
        let module = indexed("sample", 0);
        let function = indexed("run", 1);
        let functions = vec![FunctionIr {
            name: function,
            arity: 0,
            entry: Label(26),
        }];
        let instructions = vec![
            Instruction::Label { n: 25 },
            Instruction::Line { index: 0 },
            Instruction::FuncInfo {
                module,
                function,
                arity: 0,
            },
            Instruction::Label { n: 26 },
            Instruction::Return,
        ];
        let labels = [(Label(25), 0), (Label(26), 3)].into_iter().collect();
        let mut starts = Vec::new();
        starts.try_reserve_exact(1).unwrap();
        function_owner_starts(module, &functions, &instructions, &labels, &mut starts).unwrap();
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
                module,
                function,
                arity: 0,
            },
            Instruction::Label { n: 26 },
            Instruction::Return,
            Instruction::FuncInfo {
                module,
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
            module,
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
        assert_eq!(prepared.local_fun_storage.rows.capacity(), 0);
        assert_eq!(prepared.local_fun_storage.canonical.capacity(), 0);
        assert_eq!(prepared.local_fun_storage.capture_shapes.capacity(), 0);
        assert_eq!(prepared.local_fun_storage.owner_starts.capacity(), 0);
    }

    #[test]
    fn late_unknown_instruction_tag_is_rejected() {
        let (mut bytes, _) = encoded_simple();
        let module = module_offset(&bytes);
        // Module atom + function count + one function + the two empty portable
        // image counts + instruction count + first `Label { tag, n }` leaves
        // the second instruction tag here.
        let second_instruction = module + 4 + 8 + 12 + 16 + 8 + 8;
        bytes[second_instruction..second_instruction + 4].copy_from_slice(&999_u32.to_le_bytes());
        let error = decode_relocatable_module(
            &bytes,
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
    }

    #[test]
    fn trailing_byte_is_rejected() {
        let (mut bytes, _) = encoded_simple();
        bytes.push(0xff);
        let error = decode_relocatable_module(
            &bytes,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap_err();

        assert!(matches!(error, RelocatableCodecError::TrailingBytes(1)));
    }

    #[test]
    fn schema_two_is_rejected() {
        let (mut bytes, _) = encoded_simple();
        bytes[8..12].copy_from_slice(&2_u32.to_le_bytes());
        let error = decode_relocatable_module(
            &bytes,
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
    }

    #[test]
    fn import_count_limit_and_truncation_are_reported() {
        let (bytes, _) = encoded_simple();
        let import_count = module_offset(&bytes) + 4 + 8 + 12 + 16 + 8 + 12 + 8;

        let mut over_limit = bytes.clone();
        over_limit[import_count..import_count + 8].copy_from_slice(&2_u64.to_le_bytes());
        let error = decode_relocatable_module(
            &over_limit,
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

        let truncated = &bytes[..import_count + 4];
        assert!(matches!(
            decode_relocatable_module(
                truncated,
                &NoBifs,
                BeamSourceIdentity::Synthetic,
                true,
                RelocatableDecodeLimits::default(),
            ),
            Err(RelocatableCodecError::Truncated)
        ));
    }

    #[test]
    fn payload_and_atom_limits_are_checked() {
        let (bytes, _) = encoded_simple();
        let limits = RelocatableDecodeLimits {
            max_payload_bytes: bytes.len() - 1,
            ..RelocatableDecodeLimits::default()
        };
        let error =
            decode_relocatable_module(&bytes, &NoBifs, BeamSourceIdentity::Synthetic, true, limits)
                .unwrap_err();
        assert!(matches!(
            error,
            RelocatableCodecError::Limit {
                what: "payload bytes",
                ..
            }
        ));

        let limits = RelocatableDecodeLimits {
            max_atoms: 1,
            ..RelocatableDecodeLimits::default()
        };
        let error =
            decode_relocatable_module(&bytes, &NoBifs, BeamSourceIdentity::Synthetic, true, limits)
                .unwrap_err();
        assert!(matches!(
            error,
            RelocatableCodecError::Limit {
                what: "atom count",
                ..
            }
        ));
    }

    #[test]
    fn non_atom_allocation_limits_and_truncation_are_reported() {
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
            assert!(matches!(
                decode_relocatable_module(
                    &bytes,
                    &NoBifs,
                    BeamSourceIdentity::Synthetic,
                    true,
                    limits,
                ),
                Err(RelocatableCodecError::Limit { .. })
            ));
        }

        let mut string_module = simple_module();
        string_module.line_map.push(0, "too-long.erl", 1);
        let string_bytes = encode_relocatable_module(&string_module, &NoBifs).unwrap();
        let error = decode_relocatable_module(
            &string_bytes,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits {
                max_string_bytes: 10,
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

        let mut term_module = simple_module();
        term_module.literal_image = PortableModuleTermImage::from_parts(
            dreamvm_loader::PortableModuleLiteralImage::new(vec![erly_etf::Term::SmallInteger(1)]),
            Vec::new(),
        );
        let term_bytes = encode_relocatable_module(&term_module, &NoBifs).unwrap();
        let error = decode_relocatable_module(
            &term_bytes,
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

        let mut truncated = bytes;
        truncated.pop();
        assert!(matches!(
            decode_relocatable_module(
                &truncated,
                &NoBifs,
                BeamSourceIdentity::Synthetic,
                true,
                RelocatableDecodeLimits::default(),
            ),
            Err(RelocatableCodecError::Truncated)
        ));
    }

    #[test]
    fn unknown_secondary_tags_are_rejected() {
        let mut match_module = simple_module();
        match_module.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::BsMatch {
                fail: Label(1),
                ctx: Operand::Register(Register::X(0)),
                commands: vec![BsMatchCommand::EnsureExactly { stride: 8 }],
            },
        ];
        let mut match_bytes = encode_relocatable_module(&match_module, &NoBifs).unwrap();
        let second_instruction = module_offset(&match_bytes) + 4 + 8 + 12 + 16 + 8 + 8;
        let command_tag = second_instruction + 4 + 4 + 4 + 8;
        match_bytes[command_tag..command_tag + 4].copy_from_slice(&999_u32.to_le_bytes());
        assert!(matches!(
            decode_relocatable_module(
                &match_bytes,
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
        let mut construct_bytes = encode_relocatable_module(&construct_module, &NoBifs).unwrap();
        let second_instruction = module_offset(&construct_bytes) + 4 + 8 + 12 + 16 + 8 + 8;
        let segment_tag = second_instruction + 4 + 4 + 4 + 4 + 4 + 3 + 8;
        construct_bytes[segment_tag..segment_tag + 4].copy_from_slice(&999_u32.to_le_bytes());
        assert!(matches!(
            decode_relocatable_module(
                &construct_bytes,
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
    }

    #[test]
    fn invalid_function_entry_label_is_rejected() {
        let (mut bytes, _) = encoded_simple();
        let module = module_offset(&bytes);
        let function_entry = module + 4 + 8 + 4 + 4;
        bytes[function_entry..function_entry + 4].copy_from_slice(&99_u32.to_le_bytes());
        let error = decode_relocatable_module(
            &bytes,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap_err();

        assert!(matches!(error, RelocatableCodecError::InvalidModule(_)));
    }

    #[test]
    fn late_missing_required_bif_is_reported() {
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
        let bytes = encode_relocatable_module(&module, &SymbolizeOnlyBif).unwrap();

        let error = decode_relocatable_module(
            &bytes,
            &SymbolizeOnlyBif,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap_err();

        assert!(matches!(error, RelocatableCodecError::BifBinding(_)));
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
        let bytes = encode_relocatable_module(&plain, &NoBifs).unwrap();
        assert_eq!(
            encode_relocatable_module(&intercepted, &NoBifs).unwrap(),
            bytes,
            "producer-side native coverage must not change persistent bytes",
        );

        let covered = decode_relocatable_module(
            &bytes,
            &NifCoverage,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert!(matches!(
            covered.instructions[1],
            Instruction::NifStartBifIntercept {
                bif,
                arity: 0
            } if bif == BifRef::new(42)
        ));
        assert_eq!(encode_relocatable_module(&covered, &NoBifs).unwrap(), bytes,);

        let uncovered = decode_relocatable_module(
            &bytes,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert!(matches!(uncovered.instructions[1], Instruction::NifStart));
        let uncovered_bytes = encode_relocatable_module(&uncovered, &NoBifs).unwrap();
        let rebound_uncovered = decode_relocatable_module(
            &uncovered_bytes,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert!(matches!(
            rebound_uncovered.instructions[1],
            Instruction::NifStart
        ));
    }

    #[test]
    fn nif_start_wire_marker_rebinds_process_resolver_sentinel() {
        use dreamvm_bif_erlang::BifTable;

        let mut module = simple_module();
        module.name = indexed("erlang", 0);
        module.functions[0].name = indexed("spawn_link", 3);
        module.functions[0].arity = 3;
        module.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::NifStart,
            Instruction::Return,
        ];
        let bytes = encode_relocatable_module(&module, &NoBifs).unwrap();

        let mut bifs = BifTable::new();
        bifs.extend_process_bif_resolver();
        let module_atom = atom("erlang");
        let function_atom = atom("spawn_link");
        assert_eq!(bifs.lookup_nif_intercept("erlang", "spawn_link", 3), None);
        assert_eq!(
            bifs.resolve_static_bif(&module_atom, &function_atom, 3),
            None
        );
        let sentinel = bifs
            .resolve_bif(&module_atom, &function_atom, 3)
            .expect("spawn_link/3 process sentinel");
        assert_eq!(
            bifs.resolve_nif_intercept(&module_atom, &function_atom, 3),
            Some(sentinel),
        );

        let decoded = decode_relocatable_module(
            &bytes,
            &bifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert!(matches!(
            decoded.instructions[1],
            Instruction::NifStartBifIntercept { bif, arity: 3 } if bif == sentinel
        ));
        assert!(bifs.process_bif_index(sentinel).is_some());
        assert_eq!(
            encode_relocatable_module(&decoded, &NoBifs).unwrap(),
            bytes,
            "the VM-local process sentinel must remain absent from persistent bytes",
        );
    }

    #[test]
    fn intercept_layout_is_validated_and_non_head_plain_marker_is_preserved() {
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
            encode_relocatable_module(&wrong_arity, &NoBifs),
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
            encode_relocatable_module(&late_intercept, &NoBifs),
            Err(RelocatableCodecError::InvalidModule(detail))
                if detail.contains("first body instruction")
        ));

        let mut late_marker = simple_module();
        late_marker.instructions = vec![
            Instruction::Label { n: 1 },
            Instruction::Return,
            Instruction::NifStart,
        ];
        let bytes = encode_relocatable_module(&late_marker, &NoBifs).unwrap();
        let decoded = decode_relocatable_module(
            &bytes,
            &NoBifs,
            BeamSourceIdentity::Synthetic,
            true,
            RelocatableDecodeLimits::default(),
        )
        .unwrap();
        assert!(matches!(decoded.instructions[2], Instruction::NifStart));
    }

    #[test]
    fn prior_relocatable_schemas_are_rejected() {
        for version in [9_u32, 10_u32] {
            let (mut bytes, _) = encoded_simple();
            bytes[MAGIC.len()..MAGIC.len() + 4].copy_from_slice(&version.to_le_bytes());
            assert!(matches!(
                decode_relocatable_module(
                    &bytes,
                    &NoBifs,
                    BeamSourceIdentity::Synthetic,
                    true,
                    RelocatableDecodeLimits::default(),
                ),
                Err(RelocatableCodecError::UnsupportedVersion(found)) if found == version
            ));
        }
    }
}
