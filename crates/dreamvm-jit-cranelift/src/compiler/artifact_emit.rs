//! Static artifact emission: object buffer, ELF inspection, manifest derivation, and budget observation.

use super::*;

/// One deterministic, self-describing artifact for an exact BEAM module.
///
/// Object bytes and manifest are produced together from the same closed plan,
/// lowering inventory, and final ELF inspection. Neither half is accepted as
/// an independent proof of the other.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub struct StaticModuleArtifact {
    pub(super) object: Vec<u8>,
    pub(super) manifest: ArtifactManifest,
}

/// Typed build-time reason one BEAM entry remains bytecode-only.
///
/// This is diagnostic projection data, not persistent manifest vocabulary.
/// The runtime manifest continues to retain only rejected entry labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticEntryRejection {
    phase: NativeRejectionPhase,
    reason: NativeRejectionReason,
    detail: String,
    source: Option<NativeSourceLocation>,
    dependency_entry_label: Option<u32>,
}

impl StaticEntryRejection {
    /// Compiler phase that rejected the source entry.
    pub const fn phase(&self) -> NativeRejectionPhase {
        self.phase
    }

    /// Stable rejection family.
    pub const fn reason(&self) -> NativeRejectionReason {
        self.reason
    }

    /// Exact compiler-owned explanation of the rejected shape.
    pub fn detail(&self) -> &str {
        &self.detail
    }

    /// Nearest BEAM instruction known at the rejection boundary.
    pub const fn source(&self) -> Option<NativeSourceLocation> {
        self.source
    }

    /// Rejected local entry whose availability this entry depended on.
    pub const fn dependency_entry_label(&self) -> Option<u32> {
        self.dependency_entry_label
    }
}

/// Offline AOT outcome for one source-level BEAM entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaticSourceEntryAdmission {
    /// The entry maps to this callable generated definition.
    Admitted(NativeFunctionIdentity),
    /// The entry remains bytecode-only for the recorded reason.
    Rejected(StaticEntryRejection),
}

/// One source-level function accounted for by an offline AOT projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticSourceEntryProjection {
    entry_label: u32,
    function: String,
    arity: u32,
    admission: StaticSourceEntryAdmission,
}

impl StaticSourceEntryProjection {
    /// BEAM entry label within the exact module generation.
    pub const fn entry_label(&self) -> u32 {
        self.entry_label
    }

    /// Function atom spelling retained for maintainer navigation.
    pub fn function(&self) -> &str {
        &self.function
    }

    /// Source function arity.
    pub const fn arity(&self) -> u32 {
        self.arity
    }

    /// Exact admitted or rejected outcome.
    pub const fn admission(&self) -> &StaticSourceEntryAdmission {
        &self.admission
    }
}

/// One generated definition in an offline AOT projection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticDefinitionProjection {
    identity: NativeFunctionIdentity,
    catalog_ordinal: Option<u32>,
    code_size: u64,
    local_contexts: Vec<NativeFunctionIdentity>,
    materials: Vec<ArtifactMaterial>,
}

impl StaticDefinitionProjection {
    /// Stable entry-label and role identity.
    pub const fn identity(&self) -> NativeFunctionIdentity {
        self.identity
    }

    /// Callable catalog ordinal, absent for an internal body.
    pub const fn catalog_ordinal(&self) -> Option<u32> {
        self.catalog_ordinal
    }

    /// Exact final object symbol size.
    pub const fn code_size(&self) -> u64 {
        self.code_size
    }

    /// Ordered generated-code context targets.
    pub fn local_contexts(&self) -> &[NativeFunctionIdentity] {
        &self.local_contexts
    }

    /// Ordered typed serialized material identities.
    pub fn materials(&self) -> &[ArtifactMaterial] {
        &self.materials
    }
}

/// Value-only diagnostic projection of current AOT coverage for one module.
///
/// Construction may transiently emit an object so final inspected sizes and
/// relocations are authoritative. No object bytes, registration descriptor,
/// executable pointer, runtime binding, or loader publication escapes in this
/// value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticModuleAotProjection {
    module: String,
    raw_beam: dreamvm_loader::RawBeamSha256,
    artifact: ArtifactKeyDigest,
    object_identity: Option<ArtifactObjectIdentity>,
    source_entries: Vec<StaticSourceEntryProjection>,
    definitions: Vec<StaticDefinitionProjection>,
    relocations: Vec<ArtifactRelocation>,
}

impl StaticModuleAotProjection {
    /// Module atom spelling retained for maintainer navigation.
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Exact raw BEAM generation covered by the projection.
    pub const fn raw_beam(&self) -> dreamvm_loader::RawBeamSha256 {
        self.raw_beam
    }

    /// Complete persistent artifact-key digest used for the projection.
    pub const fn artifact(&self) -> ArtifactKeyDigest {
        self.artifact
    }

    /// Exact transient object identity, absent when no entry was admitted.
    pub const fn object_identity(&self) -> Option<ArtifactObjectIdentity> {
        self.object_identity
    }

    /// Every source-level function in canonical entry-label order.
    pub fn source_entries(&self) -> &[StaticSourceEntryProjection] {
        &self.source_entries
    }

    /// Every emitted definition in stable native-identity order.
    pub fn definitions(&self) -> &[StaticDefinitionProjection] {
        &self.definitions
    }

    /// Every inspected artifact-local relocation in canonical order.
    pub fn relocations(&self) -> &[ArtifactRelocation] {
        &self.relocations
    }
}

impl StaticModuleArtifact {
    /// Exact relocatable object bytes validated by [`Self::manifest`].
    pub fn object(&self) -> &[u8] {
        &self.object
    }

    /// Complete manifest derived from the same plan and final ELF inspection.
    pub const fn manifest(&self) -> &ArtifactManifest {
        &self.manifest
    }

    /// Consume the product without separating either half during emission.
    pub fn into_parts(self) -> (Vec<u8>, ArtifactManifest) {
        (self.object, self.manifest)
    }
}

/// Opaque failure from exact static module emission.
///
/// The display text preserves the precise planning, consumer, lowering,
/// object, or manifest rejection. Internal plan and backend types remain
/// private so generated-project assembly depends only on this narrow
/// production boundary.
#[derive(Debug)]
pub struct StaticArtifactEmissionError {
    pub(super) inner: StaticArtifactEmissionErrorInner,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum StaticArtifactEmissionErrorInner {
    #[error("artifact planning failed: {0}")]
    Plan(#[from] ArtifactPlanError),
    #[error("artifact consumer projection failed: {0}")]
    Consumer(#[from] ArtifactConsumerError),
    #[error("artifact build preparation failed: {0}")]
    Preparation(#[from] PreparedTextArtifactBuildError),
    #[error("artifact object emission failed: {0}")]
    Object(#[from] ArtifactObjectError),
}

impl std::fmt::Display for StaticArtifactEmissionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(formatter)
    }
}

impl std::error::Error for StaticArtifactEmissionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.inner)
    }
}

impl From<StaticArtifactEmissionErrorInner> for StaticArtifactEmissionError {
    fn from(inner: StaticArtifactEmissionErrorInner) -> Self {
        Self { inner }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InspectedArtifactDefinition {
    code_size: u64,
    materials: Vec<ArtifactMaterial>,
    section: String,
    section_offset: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct InspectedArtifactObject {
    definitions: BTreeMap<NativeFunctionIdentity, InspectedArtifactDefinition>,
    pub(super) relocations: Vec<ArtifactRelocation>,
}

#[derive(Debug, Clone, Copy)]
enum ArtifactObjectOutputMode {
    Production,
    BudgetDiagnostic { max_bytes: Option<usize> },
}

struct ArtifactModuleEmission {
    artifact: StaticModuleArtifact,
    object_reservation: Option<TextArtifactObjectReservationObservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BoundedObjectBufferTerminal {
    AwaitingReservation,
    Accepted,
    RejectedByLimit,
    AllocationFailed,
    ProtocolViolation,
}

/// Diagnostic-only object buffer which observes the dependency's exact size
/// callback before attempting output allocation.
pub(super) struct BoundedObjectBuffer {
    pub(super) max_bytes: Option<usize>,
    pub(super) bytes: Vec<u8>,
    pub(super) exact_size: Option<usize>,
    pub(super) allocation_attempted_before_exact_size: bool,
    pub(super) allocation_attempted_after_exact_size: bool,
    pub(super) terminal: BoundedObjectBufferTerminal,
}

impl BoundedObjectBuffer {
    pub(super) fn new(max_bytes: Option<usize>) -> Self {
        Self {
            max_bytes,
            bytes: Vec::new(),
            exact_size: None,
            allocation_attempted_before_exact_size: false,
            allocation_attempted_after_exact_size: false,
            terminal: BoundedObjectBufferTerminal::AwaitingReservation,
        }
    }

    fn record_protocol_violation(&mut self) {
        if matches!(
            self.terminal,
            BoundedObjectBufferTerminal::AwaitingReservation
                | BoundedObjectBufferTerminal::Accepted
        ) {
            self.terminal = BoundedObjectBufferTerminal::ProtocolViolation;
        }
    }

    fn record_pre_reservation_operation(&mut self) {
        self.allocation_attempted_before_exact_size = true;
        self.record_protocol_violation();
    }

    fn observation(&self) -> TextArtifactObjectReservationObservation {
        let exact_serialized_bytes = self.exact_size.map(|exact_size| {
            u64::try_from(exact_size).expect("usize fits u64 on supported Rust targets")
        });
        let diagnostic_limit_bytes = self
            .max_bytes
            .map(|limit| u64::try_from(limit).expect("usize fits u64 on supported Rust targets"));
        let terminal = match self.terminal {
            BoundedObjectBufferTerminal::Accepted => {
                TextArtifactObjectReservationTerminal::Accepted
            }
            BoundedObjectBufferTerminal::RejectedByLimit => {
                TextArtifactObjectReservationTerminal::RejectedByLimit
            }
            BoundedObjectBufferTerminal::AllocationFailed => {
                TextArtifactObjectReservationTerminal::AllocationFailed
            }
            BoundedObjectBufferTerminal::ProtocolViolation
            | BoundedObjectBufferTerminal::AwaitingReservation => {
                TextArtifactObjectReservationTerminal::ProtocolViolation
            }
        };
        TextArtifactObjectReservationObservation {
            exact_serialized_bytes,
            diagnostic_limit_bytes,
            allocation_attempted_before_exact_size: self.allocation_attempted_before_exact_size,
            allocation_attempted_after_exact_size: self.allocation_attempted_after_exact_size,
            terminal,
        }
    }

    pub(super) fn finish(
        mut self,
        emission: Result<(), object::write::Error>,
    ) -> Result<(Vec<u8>, TextArtifactObjectReservationObservation), ArtifactObjectError> {
        if self.terminal == BoundedObjectBufferTerminal::AwaitingReservation
            || (self.terminal == BoundedObjectBufferTerminal::Accepted && self.exact_size.is_none())
        {
            self.record_protocol_violation();
        }
        let observation = self.observation();
        match observation.terminal {
            TextArtifactObjectReservationTerminal::RejectedByLimit => {
                return Err(ArtifactObjectError::DiagnosticObjectLimit { observation });
            }
            TextArtifactObjectReservationTerminal::AllocationFailed => {
                return Err(ArtifactObjectError::DiagnosticObjectAllocation { observation });
            }
            TextArtifactObjectReservationTerminal::ProtocolViolation => {
                return Err(ArtifactObjectError::DiagnosticObjectProtocol {
                    detail: "object writer violated its exact reservation",
                    observation,
                });
            }
            TextArtifactObjectReservationTerminal::Accepted => {}
        }
        emission?;
        if self.bytes.len()
            != self
                .exact_size
                .expect("accepted reservation has exact size")
        {
            self.record_protocol_violation();
            return Err(ArtifactObjectError::DiagnosticObjectProtocol {
                detail: "object writer emitted a byte count different from its reservation",
                observation: self.observation(),
            });
        }
        Ok((self.bytes, observation))
    }
}

impl object::write::WritableBuffer for BoundedObjectBuffer {
    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn reserve(&mut self, size: usize) -> Result<(), ()> {
        if self.terminal != BoundedObjectBufferTerminal::AwaitingReservation
            || self.exact_size.is_some()
        {
            self.record_protocol_violation();
            return Err(());
        }
        self.exact_size = Some(size);
        if self.max_bytes.is_some_and(|limit| size > limit) {
            self.terminal = BoundedObjectBufferTerminal::RejectedByLimit;
            return Err(());
        }
        self.allocation_attempted_after_exact_size = true;
        if self.bytes.try_reserve_exact(size).is_err() {
            self.terminal = BoundedObjectBufferTerminal::AllocationFailed;
            return Err(());
        }
        self.terminal = BoundedObjectBufferTerminal::Accepted;
        Ok(())
    }

    fn resize(&mut self, new_len: usize) {
        let Some(exact_size) = self.exact_size else {
            self.record_pre_reservation_operation();
            return;
        };
        if self.terminal != BoundedObjectBufferTerminal::Accepted {
            self.record_protocol_violation();
            return;
        }
        if new_len < self.bytes.len() || new_len > exact_size {
            self.record_protocol_violation();
            return;
        }
        self.bytes.resize(new_len, 0);
    }

    fn write_bytes(&mut self, value: &[u8]) {
        let Some(exact_size) = self.exact_size else {
            self.record_pre_reservation_operation();
            return;
        };
        if self.terminal != BoundedObjectBufferTerminal::Accepted {
            self.record_protocol_violation();
            return;
        }
        let Some(new_len) = self.bytes.len().checked_add(value.len()) else {
            self.record_protocol_violation();
            return;
        };
        if new_len > exact_size {
            self.record_protocol_violation();
            return;
        }
        self.bytes.extend_from_slice(value);
    }
}

#[derive(Debug, thiserror::Error)]
#[cfg_attr(not(test), allow(dead_code))]
pub(super) enum ArtifactObjectError {
    #[error("synthetic digest-only plans cannot emit persistent objects")]
    NonPersistentPlan,
    #[error("artifact key BEAM identity does not match the module's exact raw source")]
    SourceMismatch,
    #[error("artifact consumer digest does not match the complete persistent key")]
    ArtifactIdentityMismatch,
    #[error("artifact build preparation failed: {0}")]
    Preparation(#[from] PreparedTextArtifactBuildError),
    #[error("artifact key differs from the current provider at {kind:?}")]
    DimensionMismatch { kind: ArtifactDimensionKind },
    #[error(transparent)]
    InvalidBifInventory(#[from] crate::static_catalog::StaticBifInventoryError),
    #[error("artifact compiler identity is not the accepted Cranelift {expected} baseline")]
    UnsupportedCompiler { expected: &'static str },
    #[error("artifact code-generation policy is not the initial static-object policy")]
    UnsupportedCodegenPolicy,
    #[error(transparent)]
    UnsupportedTarget(#[from] UnsupportedTarget),
    #[error("artifact consumer does not contain definition {definition:?}")]
    UnknownDefinition { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} does not have a canonical linker symbol")]
    NonCanonicalSymbol { definition: NativeFunctionIdentity },
    #[error("artifact definition {definition:?} has an incompatible recipe: {reason}")]
    IncompatibleRecipe {
        definition: NativeFunctionIdentity,
        reason: &'static str,
    },
    #[error("artifact recipe for {definition:?} names missing entry label {entry_label}")]
    MissingRecipeEntry {
        definition: NativeFunctionIdentity,
        entry_label: u32,
    },
    #[error("artifact definition {definition:?} repeats local entry binding {entry_label}")]
    DuplicateLocalEntryBinding {
        definition: NativeFunctionIdentity,
        entry_label: u32,
    },
    #[error("artifact object backend configuration failed: {0}")]
    BackendConfiguration(String),
    #[error("artifact target lookup failed: {0}")]
    TargetLookup(#[from] cranelift_codegen::isa::LookupError),
    #[error("artifact ISA construction failed: {0}")]
    Isa(#[from] cranelift_codegen::CodegenError),
    #[error("artifact consumer binding failed: {0}")]
    Consumer(#[from] ArtifactConsumerError),
    #[error("artifact lowering failed: {0}")]
    Lowering(#[from] JitError),
    #[error(
        "artifact definition {definition:?} material ordinal {ordinal} cannot be serialized: {source}"
    )]
    MaterialSerialization {
        definition: NativeFunctionIdentity,
        ordinal: usize,
        #[source]
        source: ArtifactMaterialEncodingError,
    },
    #[error("artifact definition {definition:?} has too many runtime materials")]
    TooManyMaterials { definition: NativeFunctionIdentity },
    #[error("artifact object module failed: {0}")]
    Module(#[from] cranelift_module::ModuleError),
    #[error("artifact object write failed: {0}")]
    Write(#[from] object::write::Error),
    #[error("artifact object output exceeded its diagnostic limit: {observation:?}")]
    DiagnosticObjectLimit {
        observation: TextArtifactObjectReservationObservation,
    },
    #[error("artifact output allocation failed after exact reservation: {observation:?}")]
    DiagnosticObjectAllocation {
        observation: TextArtifactObjectReservationObservation,
    },
    #[error("artifact output reservation protocol failed: {detail}: {observation:?}")]
    DiagnosticObjectProtocol {
        detail: &'static str,
        observation: TextArtifactObjectReservationObservation,
    },
    #[error("artifact object inspection failed: {0}")]
    Read(#[from] object::Error),
    #[error("artifact object has incompatible normalized fields: {actual}")]
    IncompatibleObject { actual: String },
    #[error("artifact object does not define exact symbol {symbol}")]
    MissingDefinition { symbol: String },
    #[error("artifact object symbol {symbol} has incompatible definition or linkage")]
    IncompatibleDefinition { symbol: String },
    #[error("artifact object defines unexpected text symbol {symbol}")]
    UnexpectedTextDefinition { symbol: String },
    #[error("artifact object does not define exact material symbol {symbol}")]
    MissingMaterial { symbol: String },
    #[error("artifact object material symbol {symbol} has incompatible bytes or linkage")]
    IncompatibleMaterial { symbol: String },
    #[error("artifact object defines unexpected material symbol {symbol}")]
    UnexpectedMaterial { symbol: String },
    #[error("artifact object contains undefined symbol {symbol}")]
    UndefinedSymbol { symbol: String },
    #[error("artifact object contains relocation in unknown definition section {section}")]
    UnknownRelocationSource { section: String },
    #[error(
        "artifact object definition {definition:?} contains relocation to unsupported target {target}"
    )]
    UnsupportedRelocationTarget {
        definition: NativeFunctionIdentity,
        target: String,
    },
    #[error(
        "artifact object definition {definition:?} relocates to unbound local target {target:?}"
    )]
    UnboundLocalRelocation {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
    },
    #[error(
        "artifact object definition {definition:?} has incompatible relocation to {target:?}: {actual}"
    )]
    IncompatibleLocalRelocation {
        definition: NativeFunctionIdentity,
        target: NativeFunctionIdentity,
        actual: String,
    },
    #[error("artifact manifest construction failed: {0}")]
    Manifest(#[from] ArtifactManifestError),
}

pub(super) fn baseline_object_module(
    key: &PersistentArtifactKey,
) -> Result<ObjectModule, ArtifactObjectError> {
    let dimensions = key.dimensions();
    dimensions.target.support()?;
    if dimensions.compiler.backend != "cranelift"
        || dimensions.compiler.version != cranelift_object::VERSION
        || !dimensions.compiler.shared_flags.is_empty()
    {
        return Err(ArtifactObjectError::UnsupportedCompiler {
            expected: cranelift_object::VERSION,
        });
    }
    if dimensions.codegen != CodegenPolicy::initial_static_object() {
        return Err(ArtifactObjectError::UnsupportedCodegenPolicy);
    }

    let mut flags = settings::builder();
    for (name, value) in [
        ("opt_level", "speed"),
        ("is_pic", "true"),
        ("use_colocated_libcalls", "false"),
        ("preserve_frame_pointers", "true"),
        ("unwind_info", "false"),
    ] {
        flags.set(name, value).map_err(|error| {
            ArtifactObjectError::BackendConfiguration(format!("{name}={value}: {error}"))
        })?;
    }
    let isa = cranelift_codegen::isa::lookup_by_name(&dimensions.target.triple)?
        .finish(settings::Flags::new(flags))?;
    if isa.default_call_conv() != CallConv::SystemV {
        return Err(ArtifactObjectError::BackendConfiguration(format!(
            "target default call convention is {:?}, expected system_v",
            isa.default_call_conv()
        )));
    }

    let object_name = format!("dreamvm-{}.o", key.digest());
    let mut builder = ObjectBuilder::new(isa, object_name, default_libcall_names())?;
    builder.per_function_section(true);
    Ok(ObjectModule::new(builder))
}

fn validate_current_static_artifact_key(
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
) -> Result<(), ArtifactObjectError> {
    let mut runtime = key.dimensions().runtime.clone();
    runtime.helper_abi = dreamvm_native_code::helper_abi_fingerprint();
    runtime.bif_abi = crate::static_catalog::static_bif_abi_fingerprint(bif_table)?;
    let provider = current_static_artifact_provider(runtime);
    if let Some(kind) = key.dimensions().first_mismatch(provider.dimensions()) {
        return Err(ArtifactObjectError::DimensionMismatch { kind });
    }
    Ok(())
}

type SerializedArtifactInventory =
    BTreeMap<NativeFunctionIdentity, Vec<SerializedArtifactMaterial>>;

/// One fully lowered definition waiting for its backend definition phase.
///
/// The current object adapter consumes each value immediately to preserve its
/// established data/text definition order. A fresh per-artifact backend may
/// instead retain the complete closed-graph inventory before defining and
/// finalizing it. This stage owns no executable pointer or runtime binding.
struct LoweredArtifactDefinition {
    identity: NativeFunctionIdentity,
    context: Context,
    materials: Vec<SerializedArtifactMaterial>,
    diagnostics: Option<DiagnosticDefinitionCapture>,
}

fn define_artifact_materials(
    module_backend: &mut impl Module,
    artifact: ArtifactKeyDigest,
    definition: NativeFunctionIdentity,
    materials: &[SerializedArtifactMaterial],
) -> Result<(), ArtifactObjectError> {
    for (ordinal, material) in materials.iter().enumerate() {
        let ordinal = u32::try_from(ordinal)
            .map_err(|_| ArtifactObjectError::TooManyMaterials { definition })?;
        let symbol = material
            .identity()
            .linker_name(artifact, definition, ordinal);
        let data_id = module_backend.declare_data(&symbol, Linkage::Export, false, false)?;
        let mut description = DataDescription::new();
        description.define(material.bytes().to_vec().into_boxed_slice());
        description.set_align(1);
        module_backend.define_data(data_id, &description)?;
    }
    Ok(())
}

pub(super) fn inspect_artifact_module_object(
    bytes: &[u8],
    plan: &ArtifactConsumerPlan,
    expected_materials: &SerializedArtifactInventory,
) -> Result<InspectedArtifactObject, ArtifactObjectError> {
    let file = object::File::parse(bytes)?;
    if file.format() != object::BinaryFormat::Elf
        || file.architecture() != object::Architecture::X86_64
        || !file.is_little_endian()
        || !file.is_64()
        || file.kind() != object::ObjectKind::Relocatable
    {
        return Err(ArtifactObjectError::IncompatibleObject {
            actual: format!(
                "{:?}/{:?}/{:?}/{}-bit/{:?}",
                file.format(),
                file.architecture(),
                file.endianness(),
                if file.is_64() { 64 } else { 32 },
                file.kind()
            ),
        });
    }

    let expected_symbols: BTreeMap<&str, &ArtifactConsumerDefinition> = plan
        .definitions
        .values()
        .map(|definition| (definition.symbol.as_str(), definition))
        .collect();
    let artifact = plan.artifact_key.digest();
    let expected_material_symbols = expected_materials
        .iter()
        .flat_map(|(&definition, materials)| {
            materials
                .iter()
                .enumerate()
                .map(move |(ordinal, material)| {
                    material.identity().linker_name(
                        artifact,
                        definition,
                        u32::try_from(ordinal).expect("serialized material ordinal fits u32"),
                    )
                })
        })
        .collect::<BTreeSet<_>>();
    let mut definitions_by_symbol = HashMap::<SymbolIndex, NativeFunctionIdentity>::new();
    let mut definitions_by_section =
        HashMap::<SectionIndex, (NativeFunctionIdentity, u64, u64)>::new();
    let mut definitions = BTreeMap::new();

    for symbol in file.symbols() {
        let name = symbol.name()?;
        if symbol.is_undefined() && !name.is_empty() {
            return Err(ArtifactObjectError::UndefinedSymbol {
                symbol: name.to_owned(),
            });
        }
        if symbol.kind() == SymbolKind::Text
            && symbol.is_definition()
            && !expected_symbols.contains_key(name)
        {
            return Err(ArtifactObjectError::UnexpectedTextDefinition {
                symbol: name.to_owned(),
            });
        }
        if symbol.kind() == SymbolKind::Data
            && symbol.is_definition()
            && name.starts_with("dream_aot_m")
            && !expected_material_symbols.contains(name)
        {
            return Err(ArtifactObjectError::UnexpectedMaterial {
                symbol: name.to_owned(),
            });
        }
    }

    for definition in plan.definitions.values() {
        let symbol = file.symbol_by_name(&definition.symbol).ok_or_else(|| {
            ArtifactObjectError::MissingDefinition {
                symbol: definition.symbol.clone(),
            }
        })?;
        let expected_linkage = match definition.linkage {
            ArtifactConsumerLinkage::CatalogEntry => {
                symbol.scope() == SymbolScope::Dynamic && symbol.is_global()
            }
            ArtifactConsumerLinkage::InternalBody => {
                symbol.scope() == SymbolScope::Compilation && symbol.is_local()
            }
        };
        let text_section = symbol
            .section_index()
            .map(|index| file.section_by_index(index))
            .transpose()?;
        if !symbol.is_definition()
            || symbol.kind() != SymbolKind::Text
            || symbol.is_weak()
            || symbol.size() == 0
            || !expected_linkage
            || text_section
                .as_ref()
                .is_none_or(|section| section.kind() != SectionKind::Text)
        {
            return Err(ArtifactObjectError::IncompatibleDefinition {
                symbol: definition.symbol.clone(),
            });
        }
        let section = symbol
            .section_index()
            .expect("a validated text definition has a section");
        let text_section = text_section.expect("validated text definition has a section");
        let section_name = text_section.name()?.to_owned();
        let section_offset = symbol
            .address()
            .checked_sub(text_section.address())
            .ok_or_else(|| ArtifactObjectError::IncompatibleDefinition {
                symbol: definition.symbol.clone(),
            })?;
        if definitions_by_section
            .insert(
                section,
                (definition.identity, symbol.address(), symbol.size()),
            )
            .is_some()
        {
            return Err(ArtifactObjectError::IncompatibleDefinition {
                symbol: definition.symbol.clone(),
            });
        }
        definitions_by_symbol.insert(symbol.index(), definition.identity);
        definitions.insert(
            definition.identity,
            InspectedArtifactDefinition {
                code_size: symbol.size(),
                materials: Vec::new(),
                section: section_name,
                section_offset,
            },
        );
    }

    for (&definition, materials) in expected_materials {
        let inspected_definition = definitions
            .get_mut(&definition)
            .ok_or(ArtifactObjectError::UnknownDefinition { definition })?;
        for (ordinal, material) in materials.iter().enumerate() {
            let ordinal = u32::try_from(ordinal)
                .map_err(|_| ArtifactObjectError::TooManyMaterials { definition })?;
            let name = material
                .identity()
                .linker_name(artifact, definition, ordinal);
            let symbol =
                file.symbol_by_name(&name)
                    .ok_or_else(|| ArtifactObjectError::MissingMaterial {
                        symbol: name.clone(),
                    })?;
            let section = symbol
                .section_index()
                .map(|index| file.section_by_index(index))
                .transpose()?;
            if !symbol.is_definition()
                || symbol.kind() != SymbolKind::Data
                || symbol.is_weak()
                || !symbol.is_global()
                || symbol.scope() != SymbolScope::Dynamic
                || symbol.size() != material.bytes().len() as u64
                || section
                    .as_ref()
                    .is_none_or(|section| section.kind() != SectionKind::ReadOnlyData)
            {
                return Err(ArtifactObjectError::IncompatibleMaterial { symbol: name });
            }
            let section = section.expect("validated material has a data section");
            let offset = symbol
                .address()
                .checked_sub(section.address())
                .and_then(|value| usize::try_from(value).ok())
                .ok_or_else(|| ArtifactObjectError::IncompatibleMaterial {
                    symbol: name.clone(),
                })?;
            let size = usize::try_from(symbol.size()).map_err(|_| {
                ArtifactObjectError::IncompatibleMaterial {
                    symbol: name.clone(),
                }
            })?;
            let actual = section
                .data()?
                .get(offset..offset.saturating_add(size))
                .ok_or_else(|| ArtifactObjectError::IncompatibleMaterial {
                    symbol: name.clone(),
                })?;
            if actual != material.bytes() {
                return Err(ArtifactObjectError::IncompatibleMaterial { symbol: name });
            }
            let identity = ArtifactMaterial::from_bytes(material.kind(), actual);
            identity.validate_bytes(actual)?;
            inspected_definition.materials.push(identity);
        }
    }

    let mut relocations = Vec::new();
    for section in file.sections() {
        let section_name = section.name()?.to_owned();
        for (section_offset, relocation) in section.relocations() {
            let Some(&(definition_identity, definition_address, definition_size)) =
                definitions_by_section.get(&section.index())
            else {
                return Err(ArtifactObjectError::UnknownRelocationSource {
                    section: section_name,
                });
            };
            let definition_end = definition_address.checked_add(definition_size).ok_or(
                ArtifactObjectError::IncompatibleDefinition {
                    symbol: plan.definitions[&definition_identity].symbol.clone(),
                },
            )?;
            if section_offset < definition_address || section_offset >= definition_end {
                return Err(ArtifactObjectError::IncompatibleDefinition {
                    symbol: plan.definitions[&definition_identity].symbol.clone(),
                });
            }
            let RelocationTarget::Symbol(target_index) = relocation.target() else {
                return Err(ArtifactObjectError::UnsupportedRelocationTarget {
                    definition: definition_identity,
                    target: format!("{:?}/{:?}", relocation.kind(), relocation.target()),
                });
            };
            let target = file.symbol_by_index(target_index)?;
            let target_name = target.name()?;
            let Some(&target_identity) = definitions_by_symbol.get(&target_index) else {
                return Err(ArtifactObjectError::UnsupportedRelocationTarget {
                    definition: definition_identity,
                    target: format!("{:?}/{target_name}", relocation.kind()),
                });
            };
            let definition = &plan.definitions[&definition_identity];
            if !definition
                .local_bindings
                .iter()
                .any(|binding| binding.target == target_identity)
            {
                return Err(ArtifactObjectError::UnboundLocalRelocation {
                    definition: definition_identity,
                    target: target_identity,
                });
            }

            if relocation.kind() != RelocationKind::PltRelative
                || relocation.encoding() != RelocationEncoding::X86Branch
                || relocation.size() != 32
                || relocation.addend() != -4
                || relocation.has_implicit_addend()
            {
                return Err(ArtifactObjectError::IncompatibleLocalRelocation {
                    definition: definition_identity,
                    target: target_identity,
                    actual: format!(
                        "{:?}/{:?}/{}-bit/addend={}/implicit={}",
                        relocation.kind(),
                        relocation.encoding(),
                        relocation.size(),
                        relocation.addend(),
                        relocation.has_implicit_addend()
                    ),
                });
            }
            relocations.push(ArtifactRelocation::new(
                definition_identity,
                section_offset - definition_address,
                target_identity,
                ArtifactRelocationKind::PltRelative,
                ManifestRelocationEncoding::X86Branch,
                32,
                -4,
            ));
        }
    }
    relocations.sort_unstable();
    Ok(InspectedArtifactObject {
        definitions,
        relocations,
    })
}

fn artifact_native_map(
    definition: NativeFunctionIdentity,
    bound: &BoundArtifactDefinition,
    excluded: &BTreeSet<NativeFunctionIdentity>,
) -> Result<NativeMap, ArtifactObjectError> {
    let mut native_map = NativeMap::new();
    for &(ordinal, identity, func_id) in &bound.local_bindings {
        if excluded.contains(&identity) {
            continue;
        }
        let entry_label = identity.entry_label();
        if native_map
            .insert(
                entry_label,
                NativeCalleeEdge {
                    func_id,
                    context_ordinal: ordinal as usize,
                },
            )
            .is_some()
        {
            return Err(ArtifactObjectError::DuplicateLocalEntryBinding {
                definition,
                entry_label,
            });
        }
    }
    Ok(native_map)
}

fn artifact_recipe_members(
    definition: NativeFunctionIdentity,
    member_labels: &[u32],
    cache_guarded_x_operands: bool,
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    bif_table: &BifTable,
) -> Result<Vec<SccMember>, ArtifactObjectError> {
    if member_labels.is_empty()
        || member_labels.len() > RECURSION_SCC_MAX
        || !member_labels.windows(2).all(|pair| pair[0] < pair[1])
    {
        return Err(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "SCC members are not a nonempty canonical label set",
        });
    }

    let mut functions = Vec::with_capacity(member_labels.len());
    for &entry_label in member_labels {
        let function = label_map.get(&entry_label).copied().ok_or(
            ArtifactObjectError::MissingRecipeEntry {
                definition,
                entry_label,
            },
        )?;
        functions.push(function);
    }
    let member_set: HashSet<(u32, u32)> = functions
        .iter()
        .map(|function| (function.entry.0, function.arity))
        .collect();

    functions
        .into_iter()
        .map(|function| {
            let (start, end) = function_instruction_range(module, function);
            let y_depth = recursion_admit(
                module,
                &module.instructions[start..end],
                &member_set,
                bif_table,
            )
            .map_err(|name| JitError::UnsupportedOpcode { name })?;
            Ok(SccMember {
                func_ir: function.clone(),
                y_depth,
                cache_guarded_x_operands,
            })
        })
        .collect::<Result<Vec<_>, JitError>>()
        .map_err(ArtifactObjectError::Lowering)
}

fn artifact_bound_local(
    definition: NativeFunctionIdentity,
    bound: &BoundArtifactDefinition,
    target: NativeFunctionIdentity,
) -> Result<(u32, FuncId), ArtifactObjectError> {
    bound
        .local_bindings
        .iter()
        .find_map(|&(ordinal, candidate, func_id)| {
            (candidate == target).then_some((ordinal, func_id))
        })
        .ok_or(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "recipe target is not an exact local binding",
        })
}

fn artifact_wrapper_target(
    definition: NativeFunctionIdentity,
    bound: &BoundArtifactDefinition,
    target: NativeFunctionIdentity,
) -> Result<FuncId, ArtifactObjectError> {
    let [(ordinal, candidate, func_id)] = bound.local_bindings.as_slice() else {
        return Err(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "wrapper does not have exactly one local binding",
        });
    };
    if *ordinal != 0 || *candidate != target {
        return Err(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "wrapper binding does not match its recipe target",
        });
    }
    Ok(*func_id)
}

fn artifact_member_index(
    definition: NativeFunctionIdentity,
    members: &[SccMember],
    selected_entry: u32,
) -> Result<usize, ArtifactObjectError> {
    members
        .iter()
        .position(|member| member.func_ir.entry.0 == selected_entry)
        .ok_or(ArtifactObjectError::IncompatibleRecipe {
            definition,
            reason: "selected entry is not an SCC recipe member",
        })
}

#[allow(clippy::too_many_lines)]
fn lower_artifact_definition(
    module_backend: &mut impl Module,
    arena: &ArtifactModuleBindingArena,
    definition_identity: NativeFunctionIdentity,
    definition: &ArtifactConsumerDefinition,
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    bif_table: &BifTable,
    diagnostics: Option<&mut DiagnosticDefinitionCapture>,
) -> Result<(Context, MaterializationStore), ArtifactObjectError> {
    let bound = arena.definitions.get(&definition_identity).ok_or(
        ArtifactObjectError::UnknownDefinition {
            definition: definition_identity,
        },
    )?;
    let standard = definition.calling_convention == ArtifactCallConvention::Standard;

    match &definition.recipe {
        #[cfg(feature = "canonical-run-jit")]
        ArtifactEmissionRecipe::CanonicalRunEntry { .. } => {
            Err(ArtifactObjectError::IncompatibleRecipe {
                definition: definition_identity,
                reason: "canonical run requires its verified completed Context",
            })
        }
        #[cfg(feature = "scoped-transaction-jit")]
        ArtifactEmissionRecipe::TransactionEntry { .. }
        | ArtifactEmissionRecipe::TransactionBody { .. }
        | ArtifactEmissionRecipe::TransactionThunk { .. } => {
            Err(ArtifactObjectError::IncompatibleRecipe {
                definition: definition_identity,
                reason: "selected native recipes require their sealed prepared Context and packet",
            })
        }
        ArtifactEmissionRecipe::TermEntry { .. }
        | ArtifactEmissionRecipe::TermBody { .. }
        | ArtifactEmissionRecipe::TermThunk { .. }
        | ArtifactEmissionRecipe::IntegerBody { .. }
        | ArtifactEmissionRecipe::IntegerEntryWrapper { .. } => {
            Err(ArtifactObjectError::IncompatibleRecipe {
                definition: definition_identity,
                reason: "selected native recipes require their sealed prepared Context and packet",
            })
        }
        ArtifactEmissionRecipe::Ordinary { entry_label } => {
            if definition_identity
                != NativeFunctionIdentity::new(*entry_label, NativeFunctionRole::Entry)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "ordinary identity or calling convention does not match",
                });
            }
            let function = label_map.get(entry_label).copied().ok_or(
                ArtifactObjectError::MissingRecipeEntry {
                    definition: definition_identity,
                    entry_label: *entry_label,
                },
            )?;
            let (start, end) = function_instruction_range(module, function);
            let instructions = &module.instructions[start..end];
            let y_depth = leaf_y_depth(module, instructions)
                .map_err(|name| JitError::UnsupportedOpcode { name })?;
            let source_ips: Vec<usize> = (start..end).collect();
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                module_backend,
                module,
                function,
                instructions,
                &native_map,
                None,
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
                diagnostics.map(|capture| &mut capture.lowering),
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::ListFilterRemNeZero {
            entry_label,
            cost_pack,
        } => {
            if definition_identity
                != NativeFunctionIdentity::new(*entry_label, NativeFunctionRole::Entry)
                || !standard
                || !bound.local_bindings.is_empty()
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "list-filter identity, convention, or bindings do not match",
                });
            }
            if !label_map.contains_key(entry_label) {
                return Err(ArtifactObjectError::MissingRecipeEntry {
                    definition: definition_identity,
                    entry_label: *entry_label,
                });
            }
            Ok((
                lower_list_filter_rem_ne_zero(
                    module_backend,
                    bound.func_id,
                    ListFilterRemNeZeroPlan {
                        cost_pack: *cost_pack,
                    },
                ),
                MaterializationStore::default(),
            ))
        }
        ArtifactEmissionRecipe::RecursionBody {
            members,
            selected_entry,
            calling_convention,
        } => {
            if definition.calling_convention != *calling_convention {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "recursion recipe and declaration conventions differ",
                });
            }
            let tail = *calling_convention == ArtifactCallConvention::Tail;
            let expected_role = if tail {
                NativeFunctionRole::TailBody
            } else {
                NativeFunctionRole::Entry
            };
            if definition_identity != NativeFunctionIdentity::new(*selected_entry, expected_role) {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "recursion body identity does not match its selected entry",
                });
            }
            let members = artifact_recipe_members(
                definition_identity,
                members,
                tail,
                module,
                label_map,
                bif_table,
            )?;
            let selected = artifact_member_index(definition_identity, &members, *selected_entry)?;
            let member_identities: BTreeSet<_> = members
                .iter()
                .map(|member| NativeFunctionIdentity::new(member.func_ir.entry.0, expected_role))
                .collect();
            let native_map = artifact_native_map(definition_identity, bound, &member_identities)?;
            let mut member_map = HashMap::new();
            for member in &members {
                let target = NativeFunctionIdentity::new(member.func_ir.entry.0, expected_role);
                let (ordinal, func_id) = artifact_bound_local(definition_identity, bound, target)?;
                member_map.insert(
                    member.func_ir.entry.0,
                    (func_id, member.func_ir.arity, ordinal as usize),
                );
            }
            let member = &members[selected];
            let (start, end) = function_instruction_range(module, &member.func_ir);
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: start,
                cache_guarded_x_operands: member.cache_guarded_x_operands,
                tail_return_calls: tail,
                fused_tail_labels: Arc::new(HashSet::new()),
                fused_call_labels: Arc::new(HashSet::new()),
                fused_entry_labels: Arc::new(Vec::new()),
                typed_hot_state: false,
            };
            let (state, context) = lower_body(
                module_backend,
                module,
                &member.func_ir,
                &module.instructions[start..end],
                &native_map,
                Some(rec),
                &member.y_depth,
                bound.func_id,
                bif_table,
                tail.then_some(CallConv::Tail),
                None,
                false,
                None,
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::TailEntryWrapper { body } => {
            if definition_identity.role() != NativeFunctionRole::TailEntry
                || definition_identity.entry_label() != body.entry_label()
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "tail wrapper identity or convention does not match",
                });
            }
            let body_id = artifact_wrapper_target(definition_identity, bound, *body)?;
            Ok((
                lower_main_wrapper(module_backend, bound.func_id, body_id),
                MaterializationStore::default(),
            ))
        }
        ArtifactEmissionRecipe::FusedCall {
            members,
            selected_entry,
        } => {
            if definition_identity
                != NativeFunctionIdentity::new(*selected_entry, NativeFunctionRole::FusedCall)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "fused-call identity or convention does not match",
                });
            }
            let members = artifact_recipe_members(
                definition_identity,
                members,
                false,
                module,
                label_map,
                bif_table,
            )?;
            let selected = artifact_member_index(definition_identity, &members, *selected_entry)?;
            let mut member_map = HashMap::new();
            for (member_index, member) in members.iter().enumerate() {
                let identity = NativeFunctionIdentity::new(
                    member.func_ir.entry.0,
                    NativeFunctionRole::FusedCall,
                );
                let func_id = arena
                    .definitions
                    .get(&identity)
                    .ok_or(ArtifactObjectError::IncompatibleRecipe {
                        definition: definition_identity,
                        reason: "fused-call recipe member has no declared definition",
                    })?
                    .func_id;
                member_map.insert(
                    member.func_ir.entry.0,
                    (func_id, member.func_ir.arity, member_index),
                );
            }
            let fused_labels: HashSet<u32> = members
                .iter()
                .map(|member| member.func_ir.entry.0)
                .collect();
            let typed_hot_state = fused_non_tail_typed_hot_admitted(module, &members, bif_table);
            let (instructions, source_ips, y_depth) =
                fused_non_tail_entry_body_inputs(module, &members, selected);
            let member = &members[selected];
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: source_ips.first().copied().unwrap_or(0),
                cache_guarded_x_operands: member.cache_guarded_x_operands,
                tail_return_calls: false,
                fused_tail_labels: Arc::new(HashSet::new()),
                fused_call_labels: Arc::new(fused_labels),
                fused_entry_labels: Arc::new(Vec::new()),
                typed_hot_state,
            };
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                module_backend,
                module,
                &member.func_ir,
                &instructions,
                &native_map,
                Some(rec),
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
                None,
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::FusedSharedBody { members } => {
            let members = artifact_recipe_members(
                definition_identity,
                members,
                false,
                module,
                label_map,
                bif_table,
            )?;
            let expected = NativeFunctionIdentity::new(
                members[0].func_ir.entry.0,
                NativeFunctionRole::FusedBody,
            );
            if definition_identity != expected || !standard {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "shared fused-body identity or convention does not match",
                });
            }
            let entry_labels: Vec<u32> = members
                .iter()
                .map(|member| member.func_ir.entry.0)
                .collect();
            let fused_labels: HashSet<u32> = entry_labels.iter().copied().collect();
            let member_map = members
                .iter()
                .enumerate()
                .map(|(member_index, member)| {
                    (
                        member.func_ir.entry.0,
                        (bound.func_id, member.func_ir.arity, member_index),
                    )
                })
                .collect();
            let typed_hot_state = fused_non_tail_typed_hot_admitted(module, &members, bif_table);
            let (instructions, source_ips, y_depth) =
                fused_non_tail_shared_body_inputs(module, &members);
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: source_ips.first().copied().unwrap_or(0),
                cache_guarded_x_operands: members[0].cache_guarded_x_operands,
                tail_return_calls: false,
                fused_tail_labels: Arc::new(HashSet::new()),
                fused_call_labels: Arc::new(fused_labels),
                fused_entry_labels: Arc::new(entry_labels),
                typed_hot_state,
            };
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                module_backend,
                module,
                &members[0].func_ir,
                &instructions,
                &native_map,
                Some(rec),
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
                None,
            )?;
            Ok((context, state.materials))
        }
        ArtifactEmissionRecipe::FusedEntryWrapper { entry_label, body } => {
            if definition_identity
                != NativeFunctionIdentity::new(*entry_label, NativeFunctionRole::FusedEntry)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "fused entry-wrapper identity or convention does not match",
                });
            }
            let body_id = artifact_wrapper_target(definition_identity, bound, *body)?;
            Ok((
                lower_entry_label_wrapper(module_backend, bound.func_id, body_id, *entry_label),
                MaterializationStore::default(),
            ))
        }
        ArtifactEmissionRecipe::FusedTail {
            members,
            selected_entry,
        } => {
            if definition_identity
                != NativeFunctionIdentity::new(*selected_entry, NativeFunctionRole::FusedTail)
                || !standard
            {
                return Err(ArtifactObjectError::IncompatibleRecipe {
                    definition: definition_identity,
                    reason: "fused-tail identity or convention does not match",
                });
            }
            let members = artifact_recipe_members(
                definition_identity,
                members,
                true,
                module,
                label_map,
                bif_table,
            )?;
            let selected = artifact_member_index(definition_identity, &members, *selected_entry)?;
            let mut member_map = HashMap::new();
            for (member_index, member) in members.iter().enumerate() {
                let identity = NativeFunctionIdentity::new(
                    member.func_ir.entry.0,
                    NativeFunctionRole::FusedTail,
                );
                let func_id = arena
                    .definitions
                    .get(&identity)
                    .ok_or(ArtifactObjectError::IncompatibleRecipe {
                        definition: definition_identity,
                        reason: "fused-tail recipe member has no declared definition",
                    })?
                    .func_id;
                member_map.insert(
                    member.func_ir.entry.0,
                    (func_id, member.func_ir.arity, member_index),
                );
            }
            let fused_labels: HashSet<u32> = members
                .iter()
                .map(|member| member.func_ir.entry.0)
                .collect();
            let (instructions, source_ips, y_depth) =
                fused_tail_body_inputs(module, &members, selected);
            let member = &members[selected];
            let rec = RecursionCtx {
                members: Arc::new(member_map),
                base_ip: source_ips.first().copied().unwrap_or(0),
                cache_guarded_x_operands: member.cache_guarded_x_operands,
                tail_return_calls: false,
                fused_tail_labels: Arc::new(fused_labels),
                fused_call_labels: Arc::new(HashSet::new()),
                fused_entry_labels: Arc::new(Vec::new()),
                typed_hot_state: false,
            };
            let native_map = artifact_native_map(definition_identity, bound, &BTreeSet::new())?;
            let (state, context) = lower_body(
                module_backend,
                module,
                &member.func_ir,
                &instructions,
                &native_map,
                Some(rec),
                &y_depth,
                bound.func_id,
                bif_table,
                None,
                Some(&source_ips),
                false,
                None,
            )?;
            Ok((context, state.materials))
        }
    }
}

fn stage_artifact_definition(
    module_backend: &mut impl Module,
    arena: &ArtifactModuleBindingArena,
    definition_identity: NativeFunctionIdentity,
    definition: &ArtifactConsumerDefinition,
    module: &DreamModule,
    label_map: &HashMap<u32, &FunctionIr>,
    bif_table: &BifTable,
    mut diagnostics: Option<DiagnosticDefinitionCapture>,
) -> Result<LoweredArtifactDefinition, ArtifactObjectError> {
    let (context, materials) = lower_artifact_definition(
        module_backend,
        arena,
        definition_identity,
        definition,
        module,
        label_map,
        bif_table,
        diagnostics.as_mut(),
    )?;
    let materials =
        materials
            .serialize_artifact_materials(module)
            .map_err(
                |(ordinal, source)| ArtifactObjectError::MaterialSerialization {
                    definition: definition_identity,
                    ordinal,
                    source,
                },
            )?;
    Ok(LoweredArtifactDefinition {
        identity: definition_identity,
        context,
        materials,
        diagnostics,
    })
}

pub(super) fn current_static_artifact_dimensions(runtime: RuntimeIdentity) -> ArtifactDimensions {
    ArtifactDimensions {
        product: NativeExecutionProduct::LegacyOwningAbi12,
        schemas: ArtifactSchemaVersions::new(
            ARTIFACT_MANIFEST_ENCODING_VERSION,
            3,
            1,
            1,
            2,
            1,
            1,
            1,
        ),
        compiler: CompilerIdentity {
            backend: "cranelift".to_owned(),
            version: cranelift_object::VERSION.to_owned(),
            shared_flags: BTreeMap::new(),
        },
        target: TargetSpec::baseline_x86_64_linux(),
        codegen: CodegenPolicy::initial_static_object(),
        runtime,
    }
}

pub(crate) fn current_static_artifact_provider(runtime: RuntimeIdentity) -> StaticArtifactProvider {
    let product = NativeExecutionProduct::LegacyOwningAbi12;
    StaticArtifactProvider::new(
        current_static_artifact_dimensions(runtime),
        AbiHeader::new(
            AbiKind::RUNTIME_CTX,
            product.abi_version(),
            AbiLayout::of::<crate::legacy_layout::LegacyRuntimeLayout>(),
        ),
        AbiHeader::new(
            AbiKind::CODE_CTX,
            product.abi_version(),
            AbiLayout::of::<crate::legacy_layout::LegacyCodeLayout>(),
        ),
        AbiHeader::new(
            AbiKind::NATIVE_FRAME,
            product.abi_version(),
            AbiLayout::of::<crate::legacy_layout::LegacyFrameLayout>(),
        ),
        HELPER_CATALOG_VERSION,
        u32::try_from(NativeHelper::COUNT).expect("native helper count fits its ABI field"),
    )
}

fn artifact_abi_requirements(
    key: &PersistentArtifactKey,
) -> Result<ArtifactAbiRequirements, ArtifactObjectError> {
    Ok(match key.dimensions().product {
        NativeExecutionProduct::LegacyOwningAbi12 => {
            current_static_artifact_provider(key.dimensions().runtime.clone()).requirements()
        }
        crate::execution_word_lowering::entry_adapter::INTEGER_EXECUTION_PRODUCT => {
            crate::execution_word_lowering::entry_adapter::integer_provider_requirements()
        }
        NativeExecutionProduct::ScopedTermControlAbi30 => {
            crate::execution_word_lowering::term_entry_adapter::term_provider_requirements()
        }
        NativeExecutionProduct::CanonicalRunAbi36 => {
            #[cfg(feature = "canonical-run-jit")]
            {
                crate::execution_word_lowering::canonical_run_entry_adapter::canonical_run_provider_requirements()
            }
            #[cfg(not(feature = "canonical-run-jit"))]
            {
                return Err(ArtifactObjectError::NonPersistentPlan);
            }
        }
        NativeExecutionProduct::ScopedTransactionAbi35 => {
            #[cfg(feature = "scoped-transaction-jit")]
            {
                crate::execution_word_lowering::transaction_entry_adapter::transaction_provider_requirements()
            }
            #[cfg(not(feature = "scoped-transaction-jit"))]
            {
                return Err(ArtifactObjectError::NonPersistentPlan);
            }
        }
    })
}

pub(super) fn artifact_manifest_from_inspection(
    key: &PersistentArtifactKey,
    bytes: &[u8],
    plan: &ArtifactConsumerPlan,
    inspected: &InspectedArtifactObject,
) -> Result<ArtifactManifest, ArtifactObjectError> {
    let definitions = plan
        .definitions
        .values()
        .map(|definition| {
            let inspected = inspected.definitions.get(&definition.identity).ok_or(
                ArtifactObjectError::UnknownDefinition {
                    definition: definition.identity,
                },
            )?;
            let linkage = match definition.linkage {
                ArtifactConsumerLinkage::CatalogEntry => ArtifactDefinitionLinkage::CatalogEntry,
                ArtifactConsumerLinkage::InternalBody => ArtifactDefinitionLinkage::InternalBody,
            };
            let calling_convention = match definition.calling_convention {
                ArtifactCallConvention::Standard => ManifestCallConvention::SystemV,
                ArtifactCallConvention::Tail => ManifestCallConvention::Tail,
            };
            Ok(ArtifactDefinition::new(
                definition.identity,
                linkage,
                calling_convention,
                inspected.code_size,
                definition
                    .local_bindings
                    .iter()
                    .map(|binding| binding.target)
                    .collect(),
                inspected.materials.clone(),
            ))
        })
        .collect::<Result<Vec<_>, ArtifactObjectError>>()?;
    let manifest = ArtifactManifest::try_new(
        key.clone(),
        ArtifactObjectIdentity::from_bytes(bytes),
        artifact_abi_requirements(key)?,
        definitions,
        plan.rejected_entries.iter().copied().collect(),
        inspected.relocations.clone(),
    )?;
    manifest.validate_object(bytes)?;
    Ok(manifest)
}

/// Emit one baseline object and complete manifest from one prepared build.
///
/// The prepared value is consumed exactly once. This function does not rerun
/// graph planning or consumer projection, select a subset, introduce JIT
/// namespaces, or accept a lowering inventory that cannot be represented
/// exactly.
pub(super) fn emit_prepared_artifact_module_product(
    prepared: PreparedTextArtifactBuild,
    module: &DreamModule,
    bif_table: &BifTable,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    let plan = prepared.into_persistent_consumer()?;
    #[cfg(not(test))]
    let ArtifactPlanKey::Persistent(key) = &plan.artifact_key;
    #[cfg(test)]
    let key = match &plan.artifact_key {
        ArtifactPlanKey::Persistent(key) => key,
        ArtifactPlanKey::TestDigest(_) => {
            return Err(ArtifactObjectError::NonPersistentPlan);
        }
    };
    if module.metadata.source_identity != dreamvm_ir::BeamSourceIdentity::RawBeam(key.beam()) {
        return Err(ArtifactObjectError::SourceMismatch);
    }
    emit_artifact_module_product_from_plan(&plan, module, bif_table, key, None)
}

fn emit_prepared_artifact_module_product_for_budget(
    prepared: PreparedTextArtifactBuild,
    module: &DreamModule,
    bif_table: &BifTable,
    max_object_bytes: Option<usize>,
) -> Result<ArtifactModuleEmission, ArtifactObjectError> {
    let plan = prepared.into_persistent_consumer()?;
    #[cfg(not(test))]
    let ArtifactPlanKey::Persistent(key) = &plan.artifact_key;
    #[cfg(test)]
    let key = match &plan.artifact_key {
        ArtifactPlanKey::Persistent(key) => key,
        ArtifactPlanKey::TestDigest(_) => {
            return Err(ArtifactObjectError::NonPersistentPlan);
        }
    };
    if module.metadata.source_identity != dreamvm_ir::BeamSourceIdentity::RawBeam(key.beam()) {
        return Err(ArtifactObjectError::SourceMismatch);
    }
    emit_artifact_module_product_from_plan_for_budget(
        &plan,
        module,
        bif_table,
        key,
        max_object_bytes,
    )
}

#[cfg(test)]
pub(super) fn emit_artifact_module_product(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    let key = match &plan.artifact_key {
        ArtifactPlanKey::Persistent(key) => key,
        ArtifactPlanKey::TestDigest(_) => {
            return Err(ArtifactObjectError::NonPersistentPlan);
        }
    };
    if module.metadata.source_identity != dreamvm_ir::BeamSourceIdentity::RawBeam(key.beam()) {
        return Err(ArtifactObjectError::SourceMismatch);
    }
    let prepared = PreparedTextArtifactBuild::try_new(plan.clone())?;
    emit_prepared_artifact_module_product(prepared, module, bif_table)
}

#[cfg(test)]
pub(super) fn emit_artifact_module_product_with_key(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
    key: &PersistentArtifactKey,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    if plan.artifact_key.digest() != key.digest() {
        return Err(ArtifactObjectError::ArtifactIdentityMismatch);
    }
    let prepared = PreparedTextArtifactBuild::try_new_for_key(plan.clone(), key)?;
    emit_prepared_artifact_module_product_with_key_and_diagnostics(
        prepared, module, bif_table, key, None,
    )
}

fn emit_prepared_artifact_module_product_with_key_and_diagnostics(
    prepared: PreparedTextArtifactBuild,
    module: &DreamModule,
    bif_table: &BifTable,
    key: &PersistentArtifactKey,
    diagnostics: Option<&mut NativeDiagnosticBatch>,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    if prepared.consumer.artifact_key.digest() != key.digest() {
        return Err(ArtifactObjectError::ArtifactIdentityMismatch);
    }
    let plan = prepared.into_consumer_for_key(key)?;
    emit_artifact_module_product_from_plan(&plan, module, bif_table, key, diagnostics)
}

fn emit_artifact_module_product_from_plan(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
    key: &PersistentArtifactKey,
    diagnostics: Option<&mut NativeDiagnosticBatch>,
) -> Result<StaticModuleArtifact, ArtifactObjectError> {
    let emission = emit_artifact_module_product_from_plan_with_output(
        plan,
        module,
        bif_table,
        key,
        diagnostics,
        ArtifactObjectOutputMode::Production,
    )?;
    debug_assert!(emission.object_reservation.is_none());
    Ok(emission.artifact)
}

fn emit_artifact_module_product_from_plan_for_budget(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
    key: &PersistentArtifactKey,
    max_object_bytes: Option<usize>,
) -> Result<ArtifactModuleEmission, ArtifactObjectError> {
    let emission = emit_artifact_module_product_from_plan_with_output(
        plan,
        module,
        bif_table,
        key,
        None,
        ArtifactObjectOutputMode::BudgetDiagnostic {
            max_bytes: max_object_bytes,
        },
    )?;
    debug_assert!(emission.object_reservation.is_some());
    Ok(emission)
}

fn emit_artifact_module_product_from_plan_with_output(
    plan: &ArtifactConsumerPlan,
    module: &DreamModule,
    bif_table: &BifTable,
    key: &PersistentArtifactKey,
    diagnostics: Option<&mut NativeDiagnosticBatch>,
    output_mode: ArtifactObjectOutputMode,
) -> Result<ArtifactModuleEmission, ArtifactObjectError> {
    validate_current_static_artifact_key(key, bif_table)?;
    let mut object_module = baseline_object_module(key)?;
    let producer = diagnostics
        .as_ref()
        .map(|batch| {
            diagnostic_producer(
                &batch.comparison,
                object_module.isa(),
                CpuProfile::Baseline,
                true,
            )
        })
        .transpose()
        .map_err(ArtifactObjectError::Lowering)?;
    let arena = ArtifactModuleBindingArena::declare(&mut object_module, plan)?;
    let label_map: HashMap<u32, &FunctionIr> = module
        .functions
        .iter()
        .map(|function| (function.entry.0, function))
        .collect();
    let artifact = plan.artifact_key.digest();
    let mut serialized_materials = SerializedArtifactInventory::new();
    let catalog_entries: BTreeMap<NativeFunctionIdentity, u32> = plan
        .definitions
        .values()
        .filter(|definition| definition.linkage == ArtifactConsumerLinkage::CatalogEntry)
        .enumerate()
        .map(|(ordinal, definition)| {
            (
                definition.identity,
                u32::try_from(ordinal).expect("artifact catalog fits u32"),
            )
        })
        .collect();
    let mut diagnostic_captures = Vec::new();

    for (&definition_identity, definition) in &plan.definitions {
        let canonical_symbol =
            ArtifactFunctionSymbol::new(artifact, definition_identity).linker_name();
        if definition.identity != definition_identity || definition.symbol != canonical_symbol {
            return Err(ArtifactObjectError::NonCanonicalSymbol {
                definition: definition_identity,
            });
        }
        let bound = &arena.definitions[&definition_identity];
        let capture = if diagnostics
            .as_ref()
            .is_some_and(|batch| batch.wants(module.metadata.source_identity, definition_identity))
        {
            match &definition.recipe {
                ArtifactEmissionRecipe::Ordinary { entry_label } => {
                    let function = label_map.get(entry_label).copied().ok_or(
                        ArtifactObjectError::MissingRecipeEntry {
                            definition: definition_identity,
                            entry_label: *entry_label,
                        },
                    )?;
                    let (start, end) = function_instruction_range(module, function);
                    Some(DiagnosticDefinitionCapture::static_artifact(
                        module,
                        function,
                        definition_identity,
                        artifact,
                        producer
                            .clone()
                            .expect("observed artifact retains producer identity"),
                        diagnostics
                            .as_ref()
                            .expect("observed artifact retains batch")
                            .comparison
                            .clone(),
                        NativeEmissionRecipe::Ordinary {
                            entry_label: *entry_label,
                        },
                        definition.symbol.clone(),
                        catalog_entries.get(&definition_identity).copied(),
                        &(start..end).collect::<Vec<_>>(),
                        arena
                            .identities_by_func_id
                            .iter()
                            .map(|(func_id, identity)| (func_id.as_u32(), *identity))
                            .collect(),
                    )?)
                }
                _ => None,
            }
        } else {
            None
        };
        let LoweredArtifactDefinition {
            identity,
            mut context,
            materials,
            diagnostics: mut capture,
        } = stage_artifact_definition(
            &mut object_module,
            &arena,
            definition_identity,
            definition,
            module,
            &label_map,
            bif_table,
            capture,
        )?;
        define_artifact_materials(&mut object_module, artifact, identity, &materials)?;
        if !materials.is_empty() {
            serialized_materials.insert(identity, materials);
        }
        arena.validate_completed_clif(identity, &context.func)?;
        define_shared_clif(
            &mut object_module,
            bound.func_id,
            &mut context,
            capture.as_mut(),
        )?;
        if let Some(capture) = capture {
            diagnostic_captures.push(capture);
        }
    }

    let product = object_module.finish();
    let (object, object_reservation) = match output_mode {
        ArtifactObjectOutputMode::Production => (product.emit()?, None),
        ArtifactObjectOutputMode::BudgetDiagnostic { max_bytes } => {
            let mut buffer = BoundedObjectBuffer::new(max_bytes);
            let emission = product.object.emit(&mut buffer);
            let (object, observation) = buffer.finish(emission)?;
            (object, Some(observation))
        }
    };
    let inspected = inspect_artifact_module_object(&object, plan, &serialized_materials)?;
    if let Some(batch) = diagnostics {
        let file = object::File::parse(object.as_slice())?;
        for mut capture in diagnostic_captures {
            let definition = inspected
                .definitions
                .get(&capture.definition.shared().function())
                .ok_or(ArtifactObjectError::UnknownDefinition {
                    definition: capture.definition.shared().function(),
                })?;
            let machine_code = capture
                .pending_evidence
                .as_ref()
                .ok_or_else(|| JitError::DiagnosticCapture {
                    message: "static placement join has no compiled machine bytes".to_owned(),
                })?
                .machine_code
                .value();
            if machine_code.len() as u64 != definition.code_size {
                return Err(JitError::DiagnosticCapture {
                    message: format!(
                        "static placement size {} differs from compiled byte length {}",
                        definition.code_size,
                        machine_code.len()
                    ),
                }
                .into());
            }
            let section = file.section_by_name(&definition.section).ok_or_else(|| {
                JitError::DiagnosticCapture {
                    message: format!(
                        "inspected static placement section {} is absent",
                        definition.section
                    ),
                }
            })?;
            let start = usize::try_from(definition.section_offset).map_err(|_| {
                JitError::DiagnosticCapture {
                    message: "static placement offset does not fit usize".to_owned(),
                }
            })?;
            let end = start.checked_add(machine_code.len()).ok_or_else(|| {
                JitError::DiagnosticCapture {
                    message: "static placement byte range overflows usize".to_owned(),
                }
            })?;
            let placed =
                section
                    .data()?
                    .get(start..end)
                    .ok_or_else(|| JitError::DiagnosticCapture {
                        message: "static placement byte range exceeds its section".to_owned(),
                    })?;
            if placed != machine_code {
                return Err(JitError::DiagnosticCapture {
                    message: "final static section bytes differ from compiled evidence".to_owned(),
                }
                .into());
            }
            capture.placement = Some(NativeCodePlacement::ObjectSection {
                section: definition.section.clone(),
                offset: definition.section_offset,
            });
            batch.push(capture)?;
        }
    }
    let manifest = artifact_manifest_from_inspection(key, &object, plan, &inspected)?;
    debug_assert_eq!(manifest.artifact(), artifact);
    Ok(ArtifactModuleEmission {
        artifact: StaticModuleArtifact { object, manifest },
        object_reservation,
    })
}

fn budget_declared_slack(
    declaration: TextArtifactBudgetDeclaredBytes,
    actual: u64,
    dimension: &'static str,
) -> Result<TextArtifactBudgetDeclaredBytes, &'static str> {
    match declaration {
        TextArtifactBudgetDeclaredBytes::Exact(declared) => declared
            .checked_sub(actual)
            .map(TextArtifactBudgetDeclaredBytes::Exact)
            .ok_or(dimension),
        TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection => {
            Ok(TextArtifactBudgetDeclaredBytes::UnavailableBeforeObjectInspection)
        }
    }
}

fn budget_slack(
    declarations: TextArtifactBudgetDeclarations,
    actuals: crate::text_artifact_observation::TextArtifactBudgetActuals,
) -> Result<TextArtifactBudgetSlack, &'static str> {
    Ok(TextArtifactBudgetSlack {
        object_bytes: budget_declared_slack(
            declarations.object_bytes,
            actuals.object_bytes,
            "object bytes",
        )?,
        text_mapped_bytes: budget_declared_slack(
            declarations.text_mapped_bytes,
            actuals.text.mapped_bytes,
            "text mapped bytes",
        )?,
        material_mapped_bytes: budget_declared_slack(
            declarations.material_mapped_bytes,
            actuals.material.map_or(0, |material| material.mapped_bytes),
            "material mapped bytes",
        )?,
        sealed_metadata_bytes: budget_declared_slack(
            declarations.sealed_metadata_bytes,
            actuals.metadata.retained_heap_bytes,
            "sealed metadata bytes",
        )?,
        retained_requested_bytes: budget_declared_slack(
            declarations.retained_requested_bytes,
            actuals.retained_requested_bytes,
            "retained requested bytes",
        )?,
        transient_build_bytes: budget_declared_slack(
            declarations.transient_build_bytes,
            actuals.transient_peak_bytes,
            "transient build bytes",
        )?,
    })
}

pub(super) fn budget_object_failure_observation(
    error: &ArtifactObjectError,
) -> (
    TextArtifactBudgetFailureStage,
    Option<TextArtifactObjectReservationObservation>,
) {
    match error {
        ArtifactObjectError::DiagnosticObjectLimit { observation } => (
            TextArtifactBudgetFailureStage::ObjectOutputReservation,
            Some(*observation),
        ),
        ArtifactObjectError::DiagnosticObjectAllocation { observation } => (
            TextArtifactBudgetFailureStage::ObjectOutputReservation,
            Some(*observation),
        ),
        ArtifactObjectError::DiagnosticObjectProtocol { observation, .. } => (
            TextArtifactBudgetFailureStage::ObjectOutputReservation,
            Some(*observation),
        ),
        _ => (TextArtifactBudgetFailureStage::ObjectEmission, None),
    }
}

/// Observe one exact prepared build through emission, P1 load, P2 seal, and
/// final owner drop without exposing the artifact or changing production
/// compilation.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn observe_text_artifact_budget(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
    max_object_bytes: Option<usize>,
) -> TextArtifactBudgetObservation {
    let artifact = key.digest();
    let source_entry_count = match u64::try_from(module.functions.len()) {
        Ok(count) => count,
        Err(_) => {
            return TextArtifactBudgetObservation::rejected(
                artifact,
                u64::MAX,
                None,
                None,
                None,
                TextArtifactBudgetFailureStage::Planning,
                "source entry count does not fit u64",
            );
        }
    };
    if let Err(error) = validate_current_static_artifact_key(key, bif_table) {
        return TextArtifactBudgetObservation::rejected(
            artifact,
            source_entry_count,
            None,
            None,
            None,
            TextArtifactBudgetFailureStage::KeyValidation,
            error.to_string(),
        );
    }
    let graph = match ArtifactModulePlan::new(module, key, bif_table) {
        Ok(graph) => graph,
        Err(error) => {
            return TextArtifactBudgetObservation::rejected(
                artifact,
                source_entry_count,
                None,
                None,
                None,
                TextArtifactBudgetFailureStage::Planning,
                error.to_string(),
            );
        }
    };
    if graph.definitions.is_empty() {
        let rejected_entry_count = u64::try_from(graph.rejected_entries.len()).unwrap_or(u64::MAX);
        return TextArtifactBudgetObservation {
            artifact,
            source_entry_count,
            declarations: None,
            object_reservation: None,
            actuals: None,
            slack: None,
            accounting_while_live: None,
            accounting_after_drop: None,
            failure_witness: None,
            terminal: TextArtifactBudgetTerminal::NoDefinitions {
                rejected_entry_count,
            },
        };
    }
    let consumer = match ArtifactConsumerPlan::from_plan(&graph) {
        Ok(consumer) => consumer,
        Err(error) => {
            return TextArtifactBudgetObservation::rejected(
                artifact,
                source_entry_count,
                None,
                None,
                None,
                TextArtifactBudgetFailureStage::ConsumerProjection,
                error.to_string(),
            );
        }
    };
    let prepared = match PreparedTextArtifactBuild::try_new(consumer) {
        Ok(prepared) => prepared,
        Err(error) => {
            return TextArtifactBudgetObservation::rejected(
                artifact,
                source_entry_count,
                None,
                None,
                None,
                TextArtifactBudgetFailureStage::Preparation,
                error.to_string(),
            );
        }
    };
    let declarations = prepared.declarations.budget_observation();
    if declarations.source_entry_count != source_entry_count {
        return TextArtifactBudgetObservation::rejected(
            artifact,
            source_entry_count,
            Some(declarations),
            None,
            None,
            TextArtifactBudgetFailureStage::ObservationJoin,
            "prepared source-entry count differs from the exact module",
        );
    }
    let emission = match emit_prepared_artifact_module_product_for_budget(
        prepared,
        module,
        bif_table,
        max_object_bytes,
    ) {
        Ok(emission) => emission,
        Err(error) => {
            let (stage, object_reservation) = budget_object_failure_observation(&error);
            return TextArtifactBudgetObservation::rejected(
                artifact,
                source_entry_count,
                Some(declarations),
                object_reservation,
                None,
                stage,
                error.to_string(),
            );
        }
    };
    let object_reservation = emission
        .object_reservation
        .expect("budget emission records one output reservation");
    let loader =
        crate::safe_artifact_loader::observe_static_module_artifact_budget(emission.artifact);
    if let Some(failure) = loader.failure {
        return TextArtifactBudgetObservation {
            artifact,
            source_entry_count,
            declarations: Some(declarations),
            object_reservation: Some(object_reservation),
            actuals: None,
            slack: None,
            accounting_while_live: None,
            accounting_after_drop: Some(loader.accounting_after_drop),
            failure_witness: loader.failure_witness,
            terminal: TextArtifactBudgetTerminal::Rejected(failure),
        };
    }
    let actuals = loader
        .actuals
        .expect("successful loader observation retains exact actuals");
    if object_reservation.exact_serialized_bytes != Some(actuals.object_bytes) {
        return TextArtifactBudgetObservation {
            artifact,
            source_entry_count,
            declarations: Some(declarations),
            object_reservation: Some(object_reservation),
            actuals: Some(actuals),
            slack: None,
            accounting_while_live: loader.accounting_while_live,
            accounting_after_drop: Some(loader.accounting_after_drop),
            failure_witness: None,
            terminal: TextArtifactBudgetTerminal::Rejected(
                crate::text_artifact_observation::TextArtifactBudgetFailure {
                    stage: TextArtifactBudgetFailureStage::ObservationJoin,
                    detail: "output reservation differs from the P1 temporary object extent"
                        .to_owned(),
                },
            ),
        };
    }
    let slack = match budget_slack(declarations, actuals) {
        Ok(slack) => slack,
        Err(dimension) => {
            return TextArtifactBudgetObservation {
                artifact,
                source_entry_count,
                declarations: Some(declarations),
                object_reservation: Some(object_reservation),
                actuals: Some(actuals),
                slack: None,
                accounting_while_live: loader.accounting_while_live,
                accounting_after_drop: Some(loader.accounting_after_drop),
                failure_witness: None,
                terminal: TextArtifactBudgetTerminal::Rejected(
                    crate::text_artifact_observation::TextArtifactBudgetFailure {
                        stage: TextArtifactBudgetFailureStage::ObservationJoin,
                        detail: format!("actual {dimension} exceeds its prepared declaration"),
                    },
                ),
            };
        }
    };
    TextArtifactBudgetObservation {
        artifact,
        source_entry_count,
        declarations: Some(declarations),
        object_reservation: Some(object_reservation),
        actuals: Some(actuals),
        slack: Some(slack),
        accounting_while_live: loader.accounting_while_live,
        accounting_after_drop: Some(loader.accounting_after_drop),
        failure_witness: None,
        terminal: TextArtifactBudgetTerminal::Completed,
    }
}

/// Project one exact module's current static admission and emitted shape.
///
/// This maintainer and test seam accounts for every source function exactly
/// once and exposes final inspected definition sizes and relocations. It may
/// transiently emit an object, but the returned value deliberately omits its
/// bytes and every runtime registration or publication capability.
///
/// # Errors
///
/// Returns a fail-closed error when planning, consumer projection, lowering,
/// object emission, final inspection, or manifest validation rejects the
/// module.
///
/// # Panics
///
/// Panics when the private planner, emitted manifest, and source-function
/// inventory disagree. Such disagreement is a compiler invariant violation,
/// not an unsupported input shape.
pub fn project_static_module_aot(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
) -> Result<StaticModuleAotProjection, StaticArtifactEmissionError> {
    validate_current_static_artifact_key(key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    let graph = ArtifactModulePlan::new(module, key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    let product = if graph.definitions.is_empty() {
        None
    } else {
        let plan = ArtifactConsumerPlan::from_plan(&graph)
            .map_err(StaticArtifactEmissionErrorInner::from)?;
        let prepared = PreparedTextArtifactBuild::try_new(plan)
            .map_err(StaticArtifactEmissionErrorInner::from)?;
        Some(
            emit_prepared_artifact_module_product(prepared, module, bif_table)
                .map_err(StaticArtifactEmissionErrorInner::from)?,
        )
    };

    let (object_identity, definitions, relocations) = match product {
        Some(product) => {
            let manifest = product.manifest();
            assert_eq!(
                manifest.rejected_entries(),
                graph.rejected_entries.iter().copied().collect::<Vec<_>>(),
                "offline projection and emitted manifest must agree on rejected labels"
            );
            assert_eq!(
                manifest
                    .definitions()
                    .iter()
                    .map(ArtifactDefinition::identity)
                    .collect::<Vec<_>>(),
                graph.definitions.keys().copied().collect::<Vec<_>>(),
                "offline projection and emitted manifest must agree on definitions"
            );
            let definitions = manifest
                .definitions()
                .iter()
                .map(|definition| StaticDefinitionProjection {
                    identity: definition.identity(),
                    catalog_ordinal: definition.entry_ordinal().map(|ordinal| ordinal.get()),
                    code_size: definition.code_size(),
                    local_contexts: definition.local_contexts().to_vec(),
                    materials: definition.materials().to_vec(),
                })
                .collect();
            (
                Some(manifest.object()),
                definitions,
                manifest.relocations().to_vec(),
            )
        }
        None => {
            assert!(
                graph.catalog_identities.is_empty(),
                "an empty artifact plan cannot retain admitted catalog entries"
            );
            (None, Vec::new(), Vec::new())
        }
    };

    let mut functions: Vec<_> = module.functions.iter().collect();
    functions.sort_by_key(|function| function.entry.0);
    let source_entries = functions
        .into_iter()
        .map(|function| {
            let entry_label = function.entry.0;
            let admission = match (
                graph.catalog_identities.get(&entry_label),
                graph.rejection_provenance.get(&entry_label),
            ) {
                (Some(identity), None) => StaticSourceEntryAdmission::Admitted(*identity),
                (None, Some(rejection)) => StaticSourceEntryAdmission::Rejected(rejection.clone()),
                _ => panic!("source entry {entry_label} must be admitted or rejected exactly once"),
            };
            StaticSourceEntryProjection {
                entry_label,
                function: module
                    .atom(function.name)
                    .expect("an artifact function belongs to its module image")
                    .as_str()
                    .to_owned(),
                arity: function.arity,
                admission,
            }
        })
        .collect();

    Ok(StaticModuleAotProjection {
        module: module.module_name().as_str().to_owned(),
        raw_beam: key.beam(),
        artifact: key.digest(),
        object_identity,
        source_entries,
        definitions,
        relocations,
    })
}

/// Emit one deterministic, self-describing artifact for an exact BEAM module.
///
/// The caller supplies a complete persistent key rather than loose dimensions.
/// The emitter verifies that key against the lowered module's raw BEAM identity,
/// plans the complete admitted definition graph, rejects incompatible imports,
/// and derives both returned halves from final ELF inspection. A valid module
/// with no admitted native definitions returns `Ok(None)` and remains
/// interpreter-only; no empty object or manifest is fabricated.
///
/// The product is not executable by itself. Static linking, descriptor
/// retention, runtime materialization, registration, and generation binding
/// remain separate assembly steps.
///
/// # Errors
///
/// Returns a fail-closed error when planning, consumer projection, lowering,
/// object emission, final inspection, or manifest validation rejects the
/// module.
pub fn emit_static_module_artifact(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
) -> Result<Option<StaticModuleArtifact>, StaticArtifactEmissionError> {
    validate_current_static_artifact_key(key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    let graph = ArtifactModulePlan::new(module, key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    if graph.definitions.is_empty() {
        return Ok(None);
    }
    let plan =
        ArtifactConsumerPlan::from_plan(&graph).map_err(StaticArtifactEmissionErrorInner::from)?;
    let prepared =
        PreparedTextArtifactBuild::try_new(plan).map_err(StaticArtifactEmissionErrorInner::from)?;
    emit_prepared_artifact_module_product(prepared, module, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)
        .map_err(StaticArtifactEmissionError::from)
        .map(Some)
}

/// Emit one static module artifact while collecting an opt-in diagnostic for
/// one exact admitted definition.
///
/// The diagnostic is joined to its final object section only after the same
/// object inspection that constructs the manifest. Existing static emission
/// remains on the `None` path.
///
/// # Errors
///
/// Returns the same fail-closed errors as [`emit_static_module_artifact`], plus
/// a lowering error if complete schema-versioned evidence cannot be retained.
#[cfg_attr(not(test), allow(dead_code))]
pub fn emit_static_module_artifact_with_diagnostics(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    bif_table: &BifTable,
    diagnostics: &mut NativeDiagnosticBatch,
) -> Result<Option<StaticModuleArtifact>, StaticArtifactEmissionError> {
    validate_current_static_artifact_key(key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    let graph = ArtifactModulePlan::new(module, key, bif_table)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    record_selected_static_rejection(module, key, &graph, diagnostics)
        .map_err(StaticArtifactEmissionErrorInner::from)?;
    if graph.definitions.is_empty() {
        return Ok(None);
    }
    let plan =
        ArtifactConsumerPlan::from_plan(&graph).map_err(StaticArtifactEmissionErrorInner::from)?;
    let prepared =
        PreparedTextArtifactBuild::try_new(plan).map_err(StaticArtifactEmissionErrorInner::from)?;
    emit_prepared_artifact_module_product_with_key_and_diagnostics(
        prepared,
        module,
        bif_table,
        key,
        Some(diagnostics),
    )
    .map_err(StaticArtifactEmissionErrorInner::from)
    .map_err(StaticArtifactEmissionError::from)
    .map(Some)
}

fn record_selected_static_rejection(
    module: &DreamModule,
    key: &PersistentArtifactKey,
    graph: &ArtifactModulePlan,
    diagnostics: &mut NativeDiagnosticBatch,
) -> Result<(), ArtifactObjectError> {
    let selected = diagnostics.selected();
    if selected.role() != NativeFunctionRole::Entry
        || !graph.rejected_entries.contains(&selected.entry_label())
        || !diagnostics.wants(module.metadata.source_identity, selected)
    {
        return Ok(());
    }
    let function = module
        .functions
        .iter()
        .find(|function| function.entry.0 == selected.entry_label())
        .ok_or(ArtifactObjectError::MissingRecipeEntry {
            definition: selected,
            entry_label: selected.entry_label(),
        })?;
    let rejection = graph
        .rejection_provenance
        .get(&selected.entry_label())
        .expect("every rejected artifact entry retains typed provenance");
    let dreamvm_ir::BeamSourceIdentity::RawBeam(raw_beam) = module.metadata.source_identity else {
        return Err(ArtifactObjectError::Lowering(JitError::DiagnosticCapture {
            message: "static rejection diagnostic source is synthetic".to_owned(),
        }));
    };
    let object_module = baseline_object_module(key)?;
    let record = NativeDiagnosticRecord::Rejection(NativeRejectionDiagnostic {
        raw_beam,
        producer: diagnostic_producer(
            diagnostics.comparison_artifact(),
            object_module.isa(),
            CpuProfile::Baseline,
            true,
        )
        .map_err(ArtifactObjectError::Lowering)?,
        comparison_artifact: Some(diagnostics.comparison.clone()),
        backend: NativeDiagnosticBackend::Cranelift,
        product: NativeDiagnosticProduct::StaticArtifact(key.digest()),
        entry_label: selected.entry_label(),
        navigation: diagnostic_navigation(module, function),
        phase: rejection.phase,
        reason: rejection.reason,
        detail: rejection.detail.clone(),
        source: rejection.source,
    });
    diagnostics
        .push_record(record)
        .map_err(ArtifactObjectError::Lowering)
}

/// Construct the exact persistent key accepted by the static Cranelift
/// emitter for one runtime identity.
///
/// This keeps backend version and lowering-policy dimensions with the backend
/// that owns them. Assembly supplies only the raw module identity and the
/// exact runtime provenance against which the object is compiled.
///
/// # Errors
///
/// Returns [`PersistentArtifactError`] when `source` is synthetic and has no
/// canonical BEAM byte identity.
pub fn static_artifact_key(
    source: dreamvm_ir::BeamSourceIdentity,
    runtime: RuntimeIdentity,
) -> Result<PersistentArtifactKey, PersistentArtifactError> {
    PersistentArtifactKey::try_new(source, current_static_artifact_dimensions(runtime))
}

pub(super) fn static_external_call_rejection(
    module: &DreamModule,
    instructions: &[Instruction],
    start: usize,
) -> Option<StaticEntryRejection> {
    instructions
        .iter()
        .enumerate()
        .find_map(|(index, instruction)| match instruction {
            Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. }
                if !is_static_append_call_ext(module, instruction)
                    && !is_never_returning_error_call(module, instruction) =>
            {
                Some(StaticEntryRejection {
                    phase: NativeRejectionPhase::Admission,
                    reason: NativeRejectionReason::UnsupportedOpcode,
                    detail: format!(
                        "external call to {}:{}/{} is outside static artifact admission",
                        module
                            .atom(dest.module)
                            .map(Atom::as_str)
                            .unwrap_or("<foreign-module-locus>"),
                        module
                            .atom(dest.function)
                            .map(Atom::as_str)
                            .unwrap_or("<foreign-function-locus>"),
                        dest.arity
                    ),
                    source: Some(NativeSourceLocation::BeamInstruction {
                        offset: (start + index) as u64,
                    }),
                    dependency_entry_label: None,
                })
            }
            _ => None,
        })
}

pub(super) fn admission_rejection(
    detail: &'static str,
    source: Option<NativeSourceLocation>,
) -> StaticEntryRejection {
    let reason = match detail {
        "Call-inline-budget" => NativeRejectionReason::ResourceLimit,
        "Call-unresolved-callee"
        | "Call-recursive-inline"
        | "CallOnly"
        | "CallOnly-unresolved-callee"
        | "CallOnly-arity-mismatch"
        | "CallOnly-recursive-tail" => NativeRejectionReason::UnsupportedShape,
        _ => NativeRejectionReason::UnsupportedOpcode,
    };
    StaticEntryRejection {
        phase: NativeRejectionPhase::Admission,
        reason,
        detail: detail.to_owned(),
        source,
        dependency_entry_label: None,
    }
}

pub(super) fn planning_rejection(
    detail: impl Into<String>,
    dependency_entry_label: Option<u32>,
) -> StaticEntryRejection {
    StaticEntryRejection {
        phase: NativeRejectionPhase::Planning,
        reason: NativeRejectionReason::UnsupportedShape,
        detail: detail.into(),
        source: None,
        dependency_entry_label,
    }
}
